//! Local, consent-based input sharing. Only the interactive desktop
//! can configure this actor. Its commands are never forwarded to the service.
mod clipboard;
#[cfg(feature = "native")]
pub(crate) use clipboard::desktop as file_clipboard;
mod discovery;
mod files;
mod input;
#[cfg(target_os = "linux")]
mod portal;
mod profile;
mod session;
mod startup;
mod wire;

use super::{Edge, Rect};
use discovery::Endpoint;
use hbb_common::{
    anyhow::{anyhow, ensure},
    tokio::{self, sync::mpsc},
    ResultType,
};
use profile::{Device, Pair, Settings, Store};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{mpsc::SyncSender, Mutex},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const DISCOVER_FOR: Duration = Duration::from_secs(120);
const APPROVE_FOR: Duration = Duration::from_secs(60);
const PEER_TTL: Duration = Duration::from_secs(7);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::directlink) enum Request {
    Status,
    AutoLaunch,
    Enable {
        enabled: bool,
    },
    Login {
        enabled: bool,
    },
    Discover,
    Pair {
        device: Uuid,
        edge: Edge,
    },
    Confirm {
        ticket: Uuid,
        accept: bool,
        login: bool,
    },
    Direction {
        edge: Edge,
    },
    Keyboard {
        session: Option<Uuid>,
        enabled: bool,
    },
    ConfirmKeyboard {
        session: Uuid,
        ticket: Uuid,
        accept: bool,
    },
    Clipboard {
        session: Uuid,
        enabled: bool,
    },
    ConfirmClipboard {
        session: Uuid,
        ticket: Uuid,
        accept: bool,
    },
    AcceptClipboardFiles {
        session: Uuid,
        id: Uuid,
    },
    BeginSelection {
        session: Uuid,
    },
    EndSelection {
        session: Uuid,
        ticket: Uuid,
    },
    SendFiles {
        session: Uuid,
        ticket: Uuid,
        selected: Vec<files::Selection>,
    },
    AcceptFiles {
        session: Uuid,
        id: Uuid,
        directory: Option<std::path::PathBuf>,
    },
    CancelFiles {
        session: Uuid,
        id: Uuid,
    },
    Retry,
    Forget,
}

struct Nearby {
    device: Device,
    endpoint: Endpoint,
    seen: Instant,
}

struct Pending {
    ticket: Uuid,
    code: String,
    pair: Pair,
    until: Instant,
    decision: Option<bool>,
    login: bool,
}

impl Pending {
    fn decide(&mut self, ticket: Uuid, accept: bool) -> ResultType<()> {
        ensure!(
            ticket == self.ticket && self.until > Instant::now() && self.decision != Some(false),
            "expired pairing"
        );
        self.decision = Some(accept);
        Ok(())
    }
}

#[derive(Default)]
struct Keyboard {
    peer: Option<bool>,
    prompt: Option<(Uuid, Instant)>,
}

impl Keyboard {
    fn active(&self, local: bool) -> bool {
        local && self.peer == Some(true)
    }

    fn confirm(&mut self, ticket: Uuid) -> ResultType<()> {
        ensure!(
            self.prompt
                .is_some_and(|(id, until)| id == ticket && Instant::now() < until),
            "expired keyboard consent"
        );
        self.prompt = None;
        Ok(())
    }
}

#[derive(Default)]
struct View {
    phase: &'static str,
    issue: Option<&'static str>,
    discover_until: Option<Instant>,
    nearby: Vec<Nearby>,
    dial: Option<(Device, Endpoint, Edge)>,
    pending: Option<Pending>,
    active: bool,
    files: files::Files,
    clipboard: clipboard::Share,
    keyboard: Keyboard,
}

impl View {
    fn reset(&mut self) {
        self.nearby.clear();
        self.dial = None;
        self.pending = None;
        self.active = false;
        self.files = files::Files::default();
        self.clipboard = clipboard::Share::default();
        self.keyboard = Keyboard::default();
    }

    fn block_input(&self) -> bool {
        self.files.block_input() || self.clipboard.block_input() || self.keyboard.prompt.is_some()
    }

    fn discovering(&self) -> bool {
        self.discover_until.is_some_and(|end| Instant::now() < end)
    }

    fn visible(&mut self, device: Device, endpoint: Endpoint) {
        let record = Nearby {
            device,
            endpoint,
            seen: Instant::now(),
        };
        if let Some(slot) = self
            .nearby
            .iter_mut()
            .find(|entry| entry.device.id == device.id)
        {
            *slot = record;
        } else if self.nearby.len() < 32 {
            self.nearby.push(record);
        }
    }

    fn snapshot(&self, settings: Settings) -> Value {
        let remaining = |end: Instant| end.saturating_duration_since(Instant::now()).as_secs() + 1;
        let pair = settings.pair;
        let nearby: Vec<_> = self
            .nearby
            .iter()
            .filter(|e| e.seen.elapsed() < PEER_TTL)
            .map(|e| json!({"id":e.device.id,"name":e.device.label()}))
            .collect();
        json!({
            "enabled":settings.enabled, "login":settings.login,
            "local":settings.local().map(Device::label), "peer":pair.map(|p|p.peer.label()),
            "edge":pair.and_then(|p|p.edge), "phase":self.phase,
            "issue":self.issue, "active":self.active,
            "discovery":self.discover_until.filter(|_|self.discovering()).map(remaining),
            "nearby":nearby,
            "files":self.files.snapshot(),
            "clipboard":self.clipboard.snapshot(settings.clipboard),
            "keyboard":{
                "enabled":settings.keyboard, "peer":self.keyboard.peer,
                "active":self.phase == "online" && self.keyboard.active(settings.keyboard),
                "prompt":self.keyboard.prompt.map(|p|p.0),
            },
            "pending":self.pending.as_ref().map(|p|json!({
                "ticket":p.ticket,"code":p.code,"name":p.pair.peer.label(),
                "edge":p.pair.edge,"seconds":remaining(p.until),"approved":p.decision==Some(true),
            })),
        })
    }
}

struct Model {
    store: Store,
    view: View,
}

type Shared = Rc<RefCell<Model>>;

impl Model {
    fn apply(&mut self, request: Request) -> ResultType<bool> {
        let mut settings = self.store.settings;
        let view = &mut self.view;
        let mut restart = false;
        match request {
            Request::Status | Request::AutoLaunch => {}
            Request::Enable { enabled } => {
                if enabled {
                    settings.id.get_or_insert_with(Uuid::new_v4);
                }
                settings.enabled = enabled;
                if !enabled {
                    settings.login = false;
                    settings.keyboard = false;
                    settings.clipboard = false;
                }
                self.store.save(settings)?;
                if enabled && settings.pair.is_none() {
                    view.discover_until = Some(Instant::now() + DISCOVER_FOR);
                } else {
                    view.discover_until = None;
                }
                restart = true;
            }
            Request::Login { enabled } => {
                ensure!(
                    !enabled || (settings.enabled && settings.pair.is_some()),
                    "not paired"
                );
                settings.login = enabled;
                self.store.save(settings)?;
            }
            Request::Discover => {
                ensure!(
                    settings.enabled && settings.pair.is_none() && view.pending.is_none(),
                    "discovery unavailable"
                );
                view.discover_until = Some(Instant::now() + DISCOVER_FOR);
                restart = true;
            }
            Request::Pair { device, edge } => {
                ensure!(
                    settings.enabled
                        && settings.pair.is_none()
                        && view.discovering()
                        && view.pending.is_none()
                        && view.dial.is_none()
                        && view.phase == "discovering",
                    "pairing unavailable"
                );
                let candidate = view
                    .nearby
                    .iter()
                    .find(|e| e.device.id == device && e.seen.elapsed() < PEER_TTL)
                    .ok_or_else(|| anyhow!("device disappeared"))?;
                view.dial = Some((candidate.device, candidate.endpoint, edge));
                view.phase = "connecting";
                view.issue = None;
            }
            Request::Confirm {
                ticket,
                accept,
                login,
            } => {
                let pending = view
                    .pending
                    .as_mut()
                    .ok_or_else(|| anyhow!("expired pairing"))?;
                pending.decide(ticket, accept)?;
                pending.login = login;
            }
            Request::Direction { edge } => {
                let pair = settings
                    .pair
                    .as_mut()
                    .filter(|p| p.edge.is_some())
                    .ok_or_else(|| anyhow!("not controller"))?;
                pair.edge = Some(edge);
                self.store.save(settings)?;
                restart = true;
            }
            Request::Keyboard { session, enabled } => {
                ensure!(settings.enabled && settings.pair.is_some(), "not paired");
                if enabled {
                    ensure!(
                        !settings.keyboard
                            && session.is_some()
                            && view.files.session == session
                            && view.phase == "online"
                            && view.keyboard.peer.is_some()
                            && !view.block_input(),
                        "keyboard unavailable"
                    );
                    view.keyboard.prompt = Some((Uuid::new_v4(), Instant::now() + APPROVE_FOR));
                } else {
                    view.keyboard.prompt = None;
                    self.store.settings.keyboard = false;
                    settings.keyboard = false;
                    if self.store.save(settings).is_err() {
                        view.issue = Some("storage");
                        return Err(anyhow!("keyboard preference could not be saved"));
                    }
                    #[cfg(target_os = "linux")]
                    if input::wayland() && settings.pair.is_some_and(|pair| pair.edge.is_none()) {
                        restart = true;
                    }
                }
            }
            Request::ConfirmKeyboard {
                session,
                ticket,
                accept,
            } => {
                ensure!(
                    view.files.session == Some(session)
                        && settings.enabled
                        && settings.pair.is_some()
                        && view.phase == "online"
                        && view.keyboard.peer.is_some(),
                    "expired keyboard connection"
                );
                view.keyboard.confirm(ticket)?;
                if accept {
                    settings.keyboard = true;
                    self.store.save(settings)?;
                    // Wayland's receiving portal cannot add a device to an existing grant.
                    #[cfg(target_os = "linux")]
                    if input::wayland() && settings.pair.is_some_and(|pair| pair.edge.is_none()) {
                        restart = true;
                    }
                }
            }
            Request::Clipboard { session, enabled } => {
                ensure!(
                    view.files.session == Some(session) && settings.pair.is_some(),
                    "expired connection"
                );
                if enabled {
                    ensure!(!settings.clipboard && !view.block_input(), "clipboard busy");
                    view.clipboard.begin()?;
                } else {
                    view.clipboard.stop(&mut view.files);
                    // A failed disk write must not restart clipboard sharing on the next tick.
                    self.store.settings.clipboard = false;
                    settings.clipboard = false;
                    if self.store.save(settings).is_err() {
                        view.issue = Some("storage");
                        return Err(anyhow!("clipboard preference could not be saved"));
                    }
                }
            }
            Request::ConfirmClipboard {
                session,
                ticket,
                accept,
            } => {
                ensure!(
                    view.files.session == Some(session) && settings.pair.is_some(),
                    "expired connection"
                );
                view.clipboard.confirm(ticket)?;
                if accept {
                    ensure!(clipboard::allowed(), "clipboard disabled");
                    settings.clipboard = true;
                    self.store.save(settings)?;
                }
            }
            Request::AcceptClipboardFiles { session, id } => {
                ensure!(
                    settings.clipboard && view.clipboard.active(),
                    "clipboard unavailable"
                );
                view.files.accept_to_clipboard(session, id)?;
            }
            Request::BeginSelection { session } => {
                ensure!(
                    !view.clipboard.block_input() && view.keyboard.prompt.is_none(),
                    "pending consent"
                );
                view.files.begin_selection(session)?;
            }
            Request::EndSelection { session, ticket } => view.files.end_selection(session, ticket),
            Request::SendFiles {
                session,
                ticket,
                selected,
            } => view.files.send(session, ticket, selected)?,
            Request::AcceptFiles {
                session,
                id,
                directory,
            } => view.files.accept(session, id, directory)?,
            Request::CancelFiles { session, id } => view.files.cancel(session, id)?,
            Request::Retry => {
                ensure!(settings.enabled, "disabled");
                restart = true;
            }
            Request::Forget => {
                self.store.forget()?;
                view.discover_until = None;
                restart = true;
            }
        }
        if restart {
            view.reset();
            view.issue = None;
            view.phase = if self.store.settings.enabled {
                "starting"
            } else {
                "off"
            };
        }
        Ok(restart)
    }
}

type Work = (Request, SyncSender<ResultType<String>>);
struct Worker {
    tx: mpsc::Sender<Work>,
    join: thread::JoinHandle<()>,
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);

fn unavailable() -> hbb_common::anyhow::Error {
    anyhow!("LAN screen sharing unavailable")
}

pub(in crate::directlink) fn request(request: Request) -> ResultType<String> {
    if matches!(request, Request::AutoLaunch) {
        return Ok(std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == startup::FLAG)
            .to_string());
    }
    let mut worker = WORKER.lock().map_err(|_| unavailable())?;
    if worker.is_none() {
        if matches!(request, Request::Status) && !Store::configured() {
            return Ok(json!({"enabled":false,"login":false,"phase":"off"}).to_string());
        }
        let store = Store::open().map_err(|_| unavailable())?;
        let (tx, rx) = mpsc::channel(8);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| unavailable())?;
        let join = thread::Builder::new()
            .name("lan-screen".into())
            .spawn(move || {
                rt.block_on(run(store, rx));
                rt.shutdown_timeout(Duration::from_secs(1));
            })
            .map_err(|_| unavailable())?;
        *worker = Some(Worker { tx, join });
    }
    let (reply, rx) = std::sync::mpsc::sync_channel(1);
    worker
        .as_ref()
        .ok_or_else(unavailable)?
        .tx
        .try_send((request, reply))
        .map_err(|_| unavailable())?;
    drop(worker);
    rx.recv_timeout(Duration::from_secs(6))
        .map_err(|_| unavailable())?
}

pub(super) fn shutdown() {
    if let Some(Worker { tx, join }) = WORKER.lock().unwrap().take() {
        drop(tx);
        let _ = join.join();
    }
}

async fn run(store: Store, mut rx: mpsc::Receiver<Work>) {
    let state = Rc::new(RefCell::new(Model {
        store,
        view: View::default(),
    }));
    loop {
        let mut task = Box::pin(session::serve(&state));
        loop {
            tokio::select! {
                biased;
                work=rx.recv()=>{
                    let Some((request,reply))=work else {return};
                    let revoke=matches!(request,Request::Forget | Request::Enable{enabled:false});
                    let mut model=state.borrow_mut();
                    let result=model.apply(request);
                    if revoke && result.is_err() {
                        model.store.settings.enabled = false;
                        model.view=View {phase:"off", issue:Some("storage"), ..Default::default()};
                    }
                    let restart=revoke || result.as_ref().is_ok_and(|restart|*restart);
                    let snapshot=result.map(|_|model.view.snapshot(model.store.settings).to_string()).map_err(|_|unavailable());
                    drop(model);
                    if restart {
                        // Drop the socket, pointer lease and pending authorization before acknowledging revocation.
                        drop(task);
                        let _=reply.send(snapshot);
                        break;
                    }
                    let _=reply.send(snapshot);
                }
                _=&mut task=>break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keyboard_requires_mutual_consent_and_resets_on_disconnect() {
        let mut view = View::default();
        assert!(!view.keyboard.active(true));
        view.keyboard.peer = Some(false);
        assert!(!view.keyboard.active(true));
        view.keyboard.peer = Some(true);
        assert!(!view.keyboard.active(false));
        let token = Uuid::new_v4();
        view.keyboard.prompt = Some((token, Instant::now() + APPROVE_FOR));
        assert!(view.block_input());
        assert!(view.keyboard.confirm(Uuid::new_v4()).is_err());
        assert!(view.keyboard.confirm(token).is_ok());
        assert!(!view.block_input());
        assert!(view.keyboard.confirm(token).is_err());
        assert!(view.keyboard.active(true));
        view.keyboard.prompt = Some((token, Instant::now()));
        assert!(view.keyboard.confirm(token).is_err());
        view.reset();
        assert!(!view.keyboard.active(true) && !view.block_input());
    }

    #[test]
    fn confirmation_is_bound_to_one_live_request_and_can_be_cancelled() {
        let ticket = Uuid::new_v4();
        let mut pending = Pending {
            ticket,
            code: String::new(),
            pair: Pair {
                peer: Device {
                    id: Uuid::new_v4(),
                    os: profile::Os::current(),
                },
                fingerprint: [8; 32],
                edge: None,
                link: Uuid::new_v4(),
            },
            until: Instant::now() + APPROVE_FOR,
            decision: None,
            login: false,
        };
        assert!(pending.decide(Uuid::new_v4(), true).is_err());
        pending.decide(ticket, true).unwrap();
        pending.decide(ticket, false).unwrap();
        assert!(pending.decide(ticket, true).is_err());
        pending.decision = None;
        pending.until = Instant::now();
        assert!(pending.decide(ticket, true).is_err());
    }
}
