use super::*;
#[cfg(feature = "native")]
use crate::native::StreamSink;
#[cfg(not(feature = "native"))]
use flutter_rust_bridge::StreamSink;
use hbb_common::{
    config::Config,
    log,
    tokio::sync::{mpsc, oneshot},
};
use std::{fs::OpenOptions, sync::Mutex, thread};

enum Work {
    Execute(Command, std::sync::mpsc::Sender<ResultType<Value>>),
    Native(service::Native, oneshot::Sender<ResultType<Value>>),
    Desktop(
        Uuid,
        Option<service::Peer>,
        oneshot::Sender<ResultType<(SocketAddrV4, desktop::Lease)>>,
    ),
    ServiceRequest(
        service::Peer,
        service::Wire,
        oneshot::Sender<ResultType<Value>>,
    ),
    Subscribe(StreamSink<String>),
    Exit,
}
struct Worker {
    tx: mpsc::Sender<Work>,
    join: thread::JoinHandle<()>,
}
#[cfg(not(windows))]
use std::sync::OnceLock;

static OWNER: Mutex<Option<Worker>> = Mutex::new(None);
#[cfg(not(windows))]
static HOOK: OnceLock<bool> = OnceLock::new();

fn unavailable() -> hbb_common::anyhow::Error {
    anyhow!("DirectLink desktop runtime unavailable")
}

pub(crate) fn startup() -> ResultType<()> {
    // A native ID server, a private network and a LAN screen pair have
    // independent lifecycles. Resume even if the DirectLink service is down.
    if cross_screen::lan::request(cross_screen::lan::Request::Status).is_err() {
        log::warn!("LAN screen profile unavailable");
    }
    let (home, bins) = paths()?;
    // The FFI entry can be called from a Tokio thread. Perform the one-shot probe on its own runtime.
    let attach = service::installed_owner()
        || thread::spawn(|| -> ResultType<bool> {
            Ok(tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(service::present()))
        })
        .join()
        .map_err(|_| unavailable())??;
    if attach {
        attached(home)
    } else {
        own(&home, bins, false)
    }
}
pub(super) fn paths() -> ResultType<(PathBuf, PathBuf)> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("missing application directory")?;
    #[cfg(target_os = "macos")]
    let dir = dir
        .parent()
        .context("missing app bundle")?
        .join("Resources");
    let bins = dir.join("sidecar");
    Ok((Config::path("DirectDesk"), bins))
}
#[cfg(test)]
pub(super) fn launch(home: &Path, bins: PathBuf) -> ResultType<()> {
    own(home, bins, false)
}
pub(super) fn own(home: &Path, bins: PathBuf, managed: bool) -> ResultType<()> {
    spawn_worker(move || {
        let mut backend = Backend::new(home, bins)?;
        backend.managed = managed;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(home.join("directdesk.lock"))?;
        lock.try_lock().context("profile already owned")?;
        Ok(move |executor: tokio::runtime::Runtime, rx| {
            let _lease = lock;
            executor.block_on(run(backend, rx));
        })
    })
}
pub(super) fn attached(home: PathBuf) -> ResultType<()> {
    spawn_worker(|| {
        Ok(move |executor: tokio::runtime::Runtime, rx| executor.block_on(run_attached(home, rx)))
    })
}
fn spawn_worker<F: FnOnce(tokio::runtime::Runtime, mpsc::Receiver<Work>) + Send + 'static>(
    prepare: impl FnOnce() -> ResultType<F>,
) -> ResultType<()> {
    let mut owner = OWNER.lock().map_err(|_| unavailable())?;
    if owner.is_some() {
        return Ok(());
    }
    #[cfg(not(windows))]
    ensure!(
        *HOOK.get_or_init(|| shutdown_hooks::add_shutdown_hook(shutdown)),
        "could not register desktop cleanup"
    );
    let run = prepare()?;
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (tx, rx) = mpsc::channel(32);
    let join = thread::Builder::new()
        .name("directdesk-network".into())
        .spawn(move || run(executor, rx))?;
    *owner = Some(Worker { tx, join });
    Ok(())
}

// Joining here during Windows DLL_PROCESS_DETACH can deadlock under the loader lock.
#[cfg(windows)]
#[no_mangle]
pub extern "C" fn directdesk_shutdown() {
    shutdown();
}

pub(crate) extern "C" fn shutdown() {
    cross_screen::shutdown();
    let worker = OWNER.lock().ok().and_then(|mut owner| owner.take());
    if let Some(worker) = worker {
        let _ = worker.tx.try_send(Work::Exit);
        drop(worker.tx);
        let _ = worker.join.join();
    }
}

fn sender() -> ResultType<mpsc::Sender<Work>> {
    OWNER
        .lock()
        .map_err(|_| unavailable())?
        .as_ref()
        .map(|w| w.tx.clone())
        .ok_or_else(unavailable)
}

pub(crate) fn request(input: String) -> ResultType<String> {
    ensure!(input.len() <= 65536, "DirectLink request too large");
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum Request {
        Network(Command),
        Pointer {
            cross_screen: cross_screen::Request,
        },
        Lan {
            lan_screen: cross_screen::lan::Request,
        },
    }
    let command =
        match serde_json::from_str(&input).map_err(|_| anyhow!("invalid DirectLink request"))? {
            Request::Pointer { cross_screen } => return cross_screen::handle(cross_screen),
            Request::Lan { lan_screen } => return cross_screen::lan::request(lan_screen),
            Request::Network(command) => command,
        };
    if matches!(command, Command::Shutdown) {
        cross_screen::shutdown();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    sender()?
        .try_send(Work::Execute(command, tx))
        .map_err(|_| unavailable())?;
    // Core failures may contain local paths, relay names or user input. Keep the FFI error bounded.
    let result = rx.recv().map_err(|_| unavailable())??;
    Ok(serde_json::to_string(&result)?)
}
pub(crate) fn events(s: StreamSink<String>) -> ResultType<()> {
    sender()?
        .try_send(Work::Subscribe(s))
        .map_err(|_| unavailable())
}
pub(super) fn running() -> bool {
    sender().is_ok()
}

pub(super) async fn desktop(
    device: Uuid,
    caller: Option<service::Peer>,
) -> ResultType<(SocketAddrV4, desktop::Lease)> {
    let (tx, rx) = oneshot::channel();
    sender()?
        .send(Work::Desktop(device, caller, tx))
        .await
        .map_err(|_| unavailable())?;
    rx.await.map_err(|_| unavailable())?
}

#[cfg(test)]
pub(super) async fn forward(peer: Uuid) -> ResultType<SocketAddrV4> {
    Ok(serde_json::from_value(
        native(service::Native::Forward {
            peer,
            service: SERVICE.into(),
        })
        .await?,
    )?)
}
pub(super) async fn native(op: service::Native) -> ResultType<Value> {
    let (tx, rx) = oneshot::channel();
    sender()?
        .send(Work::Native(op, tx))
        .await
        .map_err(|_| unavailable())?;
    rx.await.map_err(|_| unavailable())?
}
pub(super) async fn service_request(peer: service::Peer, wire: service::Wire) -> ResultType<Value> {
    let (tx, rx) = oneshot::channel();
    sender()?
        .send(Work::ServiceRequest(peer, wire, tx))
        .await
        .map_err(|_| unavailable())?;
    rx.await.map_err(|_| unavailable())?
}
async fn run_attached(home: PathBuf, mut rx: mpsc::Receiver<Work>) {
    tokio::spawn(super::proxy::watch());
    let mut ui = attached::Attached::new(home);
    let mut sink: Option<StreamSink<String>> = None;
    let mut timer = tokio::time::interval(std::time::Duration::from_secs(2));
    loop {
        tokio::select! {
            _=timer.tick(), if sink.is_some()=> {
                if let Ok(status)=service::rpc(service::Wire::Command(Command::Status)).await {
                    if !sink.as_ref().is_some_and(|s|s.add(status.to_string())){sink=None;}
                }
            }
            work=rx.recv()=>match work {
                Some(Work::Execute(cmd,reply))=>{
                    let done=matches!(cmd,Command::Shutdown);
                    let result=ui.execute(cmd).await.map_err(|_|anyhow!("DirectDesk service operation failed"));
                    let _=reply.send(result);
                    if done {return}
                }
                Some(Work::Desktop(device,None,mut reply))=>{
                    tokio::select! {
                        result=desktop::attached(device)=>{let _=reply.send(result);}
                        _=reply.closed()=>{}
                    }
                }
                Some(Work::Desktop(_,Some(_),reply))=>{let _=reply.send(Err(unavailable()));}
                Some(Work::Native(op,reply))=>{let _=reply.send(service::rpc(service::Wire::Native(op)).await);}
                Some(Work::Subscribe(next))=>{if let Some(old)=sink.replace(next){old.close();}}
                Some(Work::ServiceRequest(_,_,reply))=>{let _=reply.send(Err(unavailable()));}
                Some(Work::Exit)|None=>return,
            }
        }
    }
}

async fn run(mut backend: Backend, mut rx: mpsc::Receiver<Work>) {
    if !backend.managed {
        tokio::spawn(super::proxy::watch());
    }
    let mut watch = backend.net.subscribe();
    let mut sink: Option<StreamSink<String>> = None;
    if backend.paired().unwrap_or(false) && backend.start().await.is_err() {
        log::warn!("DirectLink profile could not start");
    }
    loop {
        tokio::select! {
            event = watch.changed() => {
                if event.is_err() { break; }
            }
            work = rx.recv() => match work {
                Some(Work::Execute(command, reply)) => {
                    let shutdown = matches!(command, Command::Shutdown);
                    let label = match &command {
                        Command::SetControlled { enabled:true } => "could not enable control; check RustDesk policy and loopback port availability",
                        Command::Ssh { .. } => "SSH client or peer unavailable",
                        Command::PairJoin { .. } => "could not join; check invite, credentials and profile",
                        Command::PairCreate { .. } => "could not create network; check settings, credentials and profile",
                        Command::ExportDiagnostics { .. } => "could not export report; select a new JSON or Markdown file",
                        _ => "DirectLink operation failed",
                    };
                    let _ = reply.send(backend.execute(command).await.map_err(|_| anyhow!(label)));
                    if shutdown {
                        // The main window awaits this reply before destroying its Flutter engine.
                        return;
                    }
                }
                Some(Work::Desktop(device,caller,reply)) => {
                    if !reply.is_closed() {
                        let _ = reply.send(backend.desktop(device,caller).await);
                    }
                }
                Some(Work::ServiceRequest(peer,wire,reply)) => { let _=reply.send(backend.execute_service(&peer, wire).await); }
                Some(Work::Native(op, tx)) => {
                    let _ = tx.send(backend.native(op).await);
                    continue;
                }
                Some(Work::Subscribe(new)) => {
                    if let Some(old) = sink.replace(new) { old.close(); }
                }
                Some(Work::Exit) | None => break,
            }
        }
        if let Some(s) = &sink {
            let snapshot = json!({"managed":backend.managed,"runtime": &*watch.borrow_and_update(),
                "controlled": backend.listener.as_ref().is_some_and(listener::Listener::enabled)});
            if !s.add(snapshot.to_string()) {
                sink = None;
            }
        }
    }
    // A native exit hook may run after VM teardown. Let the sink go out of scope
    // without posting a close message to Dart.
    if backend.owner_exit().await.is_err() {
        log::warn!("DirectLink profile cleanup requires attention");
    }
}
