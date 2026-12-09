use super::*;
use flutter_rust_bridge::StreamSink;
use hbb_common::{
    config::Config,
    log,
    tokio::sync::{mpsc, oneshot},
};
use std::{fs::OpenOptions, sync::Mutex, thread};

enum Work {
    Execute(Command, std::sync::mpsc::Sender<ResultType<Value>>),
    Forward(Uuid, oneshot::Sender<ResultType<SocketAddrV4>>),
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
    let exe = std::env::current_exe()?;
    let bins = exe
        .parent()
        .context("missing application directory")?
        .join("sidecar");
    launch(&Config::path("DirectDesk"), bins)
}

pub(super) fn launch(home: &Path, bins: PathBuf) -> ResultType<()> {
    let mut owner = OWNER.lock().map_err(|_| unavailable())?;
    if owner.is_some() {
        return Ok(());
    }
    #[cfg(not(windows))]
    ensure!(
        *HOOK.get_or_init(|| shutdown_hooks::add_shutdown_hook(shutdown)),
        "could not register desktop cleanup"
    );
    let backend = Backend::new(home, bins)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("directdesk.lock"))?;
    lock.try_lock()
        .context("another DirectDesk window owns this profile")?;
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (tx, rx) = mpsc::channel(32);
    let join = thread::Builder::new()
        .name("directdesk-network".into())
        .spawn(move || {
            let _lease = lock;
            executor.block_on(run(backend, rx));
        })?;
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
    if let Ok(mut owner) = OWNER.lock() {
        if let Some(worker) = owner.take() {
            // Drop the last sender even if the queue is full. The owner drains and stops.
            let _ = worker.tx.try_send(Work::Exit);
            drop(worker.tx);
            let _ = worker.join.join();
        }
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
    let command =
        serde_json::from_str(&input).map_err(|_| anyhow!("invalid DirectLink request"))?;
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
pub(super) fn release_session(peer: Uuid) -> ResultType<()> {
    let (tx, _rx) = std::sync::mpsc::channel();
    sender()?
        .try_send(Work::Execute(
            Command::Release {
                peer,
                service: SERVICE.into(),
            },
            tx,
        ))
        .map_err(|_| unavailable())
}
pub(super) async fn forward(peer: Uuid) -> ResultType<SocketAddrV4> {
    let (tx, rx) = oneshot::channel();
    sender()?
        .send(Work::Forward(peer, tx))
        .await
        .map_err(|_| unavailable())?;
    rx.await
        .map_err(|_| unavailable())?
        .map_err(|_| anyhow!("DirectLink peer unavailable"))
}

async fn run(mut backend: Backend, mut rx: mpsc::Receiver<Work>) {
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
                Some(Work::Forward(peer, tx)) => {
                    let _ = tx.send(backend.net.ensure_forward(peer, SERVICE.into()).await);
                    continue;
                }
                Some(Work::Subscribe(new)) => {
                    if let Some(old) = sink.replace(new) { old.close(); }
                }
                Some(Work::Exit) | None => break,
            }
        }
        if let Some(s) = &sink {
            let snapshot = json!({"runtime": &*watch.borrow_and_update(),
                "controlled": backend.listener.as_ref().is_some_and(listener::Listener::enabled)});
            if !s.add(snapshot.to_string()) {
                sink = None;
            }
        }
    }
    // A native exit hook may run after VM teardown. Let the sink go out of scope
    // without posting a close message to Dart.
    if backend.stop().await.is_err() {
        log::warn!("DirectLink profile cleanup requires attention");
    }
}
