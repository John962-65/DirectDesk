//! File clipboard for an authenticated desktop. A paste publishes a private
//! temporary selection. A copy requests only the next file selection produced
//! by the remote copy keystroke. Neither peer can supply a source path.
use super::{
    files::{self, Files},
    worker::{self, Paste, Update, Worker},
    Frame,
};
use crate::{client::Data, flutter::sessions::get_session_by_session_id};
use base::{config::keys, message_proto::Message};
use hbb_common::{
    anyhow::{anyhow, ensure},
    tokio, ResultType,
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{mpsc::TryRecvError, Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The general X11 watcher re-registers after each notification. A copy
/// during that interval can be missed, especially just after a remote paste.
/// Keep our existing XFixes subscription until the last session unsubscribes.
#[cfg(target_os = "linux")]
pub(crate) fn watch_x11<H: clipboard_master::ClipboardHandler>(
) -> Option<impl FnOnce(H, std::sync::mpsc::Receiver<()>)> {
    use clipboard_master::CallbackResult;
    use std::sync::mpsc::RecvTimeoutError;
    if !worker::native_x11() {
        return None;
    }
    let mut changes = super::x11::Changes::new().ok()?;
    Some(
        move |mut handler: H, cancelled: std::sync::mpsc::Receiver<()>| {
            let mut generation = 0;
            handler.on_clipboard_ready();
            while let Err(RecvTimeoutError::Timeout) =
                cancelled.recv_timeout(Duration::from_millis(16))
            {
                match changes.generation() {
                    Ok(next) if next != generation => {
                        generation = next;
                        if !matches!(handler.on_clipboard_change(), CallbackResult::Next) {
                            break;
                        }
                    }
                    Ok(_) => (),
                    Err(error) => {
                        let _ = handler.on_clipboard_error(std::io::Error::other(error));
                        break;
                    }
                }
            }
        },
    )
}

/// X11 applications can request the same bitmap as both PNG and RGBA. Use
/// a single PNG and fall back to ICCCM INCR above the server's request size.
/// Returns true when this worker has already served the selection.
#[cfg(target_os = "linux")]
pub(crate) fn serve_image(
    data: &mut Vec<arboard::ClipboardData>,
    current: impl Fn() -> bool,
) -> ResultType<bool> {
    use arboard::{ClipboardData::Image, ImageData};
    let bitmap = |item: &arboard::ClipboardData| {
        matches!(item, Image(ImageData::Png(_) | ImageData::Rgba(_)))
    };
    let Some(index) = data
        .iter()
        .position(|c| matches!(c, Image(ImageData::Png(_))))
        .or_else(|| data.iter().position(bitmap))
    else {
        return Ok(false);
    };
    if !worker::native_x11() {
        return Ok(false);
    }
    let mut changes = super::x11::Changes::new()?;
    let image = data.remove(index);
    data.retain(|c| !bitmap(c));
    match changes.prepare(image, current)? {
        Some(small) => {
            data.push(small);
            Ok(false)
        }
        None => {
            changes.serve()?;
            Ok(true)
        }
    }
}

// Some X11 owners return the selection even for unadvertised targets.
// Query TARGETS before trying any private or file format.
pub(crate) fn shareable_selection(
    read: impl FnOnce(&[arboard::ClipboardFormat]) -> ResultType<Vec<arboard::ClipboardData>>,
) -> ResultType<bool> {
    #[cfg(target_os = "linux")]
    if worker::native_x11() {
        use super::x11::{target, Target};
        return Ok(matches!(target(), Ok(Target::Text | Target::Png)));
    }
    Ok(read(worker::PRIVATE)?.is_empty())
}

pub(crate) fn protected_text(data: &[arboard::ClipboardData]) -> bool {
    data.iter().any(
        |item| matches!(item, arboard::ClipboardData::Text(text) if !worker::text_allowed(text)),
    )
}

const COPY_TIMEOUT: Duration = Duration::from_secs(3);
const OPEN_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MESSAGE: usize = 50 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClipboardState {
    #[default]
    Off,
    Opening,
    Ready,
    Sending(u8),
    Receiving(u8),
    Pasted,
    Copied,
    Failed,
    Unavailable,
}

impl ClipboardState {
    pub fn active(self) -> bool {
        !matches!(self, Self::Off | Self::Unavailable)
    }

    pub fn busy(self) -> bool {
        matches!(self, Self::Opening | Self::Sending(_) | Self::Receiving(_))
    }
}

type Status = Arc<Mutex<ClipboardState>>;

#[derive(Clone)]
pub enum Command {
    Open(Status),
    Close,
    Copy,
    Paste(Vec<String>),
}

#[derive(Default)]
pub struct FileClipboard {
    state: Status,
}

impl FileClipboard {
    pub fn state(&self) -> ClipboardState {
        *self.state.lock().unwrap()
    }

    pub fn enable(&mut self, id: Uuid, enabled: bool) {
        if enabled {
            self.state = Arc::new(Mutex::new(ClipboardState::Opening));
            self.send(id, Command::Open(self.state.clone()));
        } else if self.state().active() {
            self.send(id, Command::Close);
            self.state = Status::default();
        }
    }

    pub fn copy(&self, id: Uuid) {
        if self.state().active() && !self.state().busy() {
            self.send(id, Command::Copy);
        }
    }

    pub fn paste(&self, id: Uuid) -> bool {
        if !self.state().active() {
            return false;
        }
        let Ok(mut board) = arboard::Clipboard::new() else {
            return false;
        };
        let Ok(Some(Update::Files(paths))) = worker::read(&mut board, true) else {
            return false;
        };
        if !self.state().busy() {
            *self.state.lock().unwrap() = ClipboardState::Sending(0);
            self.send(id, Command::Paste(paths));
        }
        true
    }

    pub fn take_paste(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if *state != ClipboardState::Pasted {
            return false;
        }
        *state = ClipboardState::Ready;
        true
    }

    fn send(&self, id: Uuid, command: Command) {
        let sent = get_session_by_session_id(&id).is_some_and(|session| {
            session
                .sender
                .read()
                .unwrap()
                .as_ref()
                .is_some_and(|tx| tx.send(Data::DesktopFiles(command)).is_ok())
        });
        if !sent {
            *self.state.lock().unwrap() = ClipboardState::Unavailable;
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Packet {
    Open,
    Ready,
    Close,
    Copy,
    File(files::Message),
    Published,
    Failed,
}

fn wrap(packet: Packet) -> Option<Message> {
    let data = serde_json::to_vec(&packet).ok()?;
    if data.len() > MAX_MESSAGE {
        return None;
    }
    let mut message = Message::new();
    message.set_directdesk_files(data.into());
    Some(message)
}

fn allowed() -> bool {
    super::allowed()
        && files::allowed()
        && crate::get_builtin_option(keys::OPTION_ONE_WAY_CLIPBOARD_REDIRECTION) != "Y"
        && crate::get_builtin_option(keys::OPTION_ONE_WAY_FILE_TRANSFER) != "Y"
}

#[derive(Default)]
pub(crate) struct Bridge {
    session: Option<Session>,
    next: Option<Instant>,
}

struct Session {
    viewer: Option<Status>,
    worker: Worker,
    files: Files,
    opening: Instant,
    local_ready: bool,
    remote_ready: bool,
    copy: Option<Instant>,
    publishing: bool,
    sent: Option<Instant>,
}

impl Session {
    fn new(viewer: Option<Status>) -> ResultType<Self> {
        let mut files = Files::new(Uuid::new_v4());
        files.can_send = true;
        Ok(Self {
            remote_ready: viewer.is_none(),
            viewer,
            worker: Worker::listen(true)?,
            files,
            opening: Instant::now(),
            local_ready: false,
            copy: None,
            publishing: false,
            sent: None,
        })
    }

    fn report(&self, state: ClipboardState) {
        if let Some(status) = &self.viewer {
            *status.lock().unwrap() = state;
        }
    }

    fn ready(&self) -> bool {
        self.local_ready && self.remote_ready
    }

    fn idle(&self) -> bool {
        self.ready() && !self.files.copy_active() && !self.publishing && self.sent.is_none()
    }

    fn receive(&mut self, packet: Packet) -> ResultType<()> {
        match packet {
            Packet::Ready if self.viewer.is_some() && !self.remote_ready => {
                self.remote_ready = true;
                if self.ready() {
                    self.report(ClipboardState::Ready);
                }
            }
            Packet::Copy if self.viewer.is_none() && self.idle() => {
                self.copy = None;
                if self.worker.arm().is_ok() {
                    self.copy = Some(Instant::now());
                }
            }
            Packet::File(message) if self.ready() => {
                if matches!(message, files::Message::Offer { .. }) {
                    ensure!(self.idle(), "clipboard busy");
                    if self.viewer.is_some() {
                        ensure!(
                            self.copy.take().is_some_and(|t| t.elapsed() < OPEN_TIMEOUT),
                            "unsolicited clipboard"
                        );
                        self.report(ClipboardState::Receiving(0));
                    } else {
                        self.copy = None;
                    }
                }
                let sent =
                    matches!(message, files::Message::Received(_)) && self.files.copy_active();
                let cancel = matches!(message, files::Message::Cancel(_));
                self.files.receive_copy(message, MAX_BYTES)?;
                if let Some((receiving, progress)) = self.files.copy_progress() {
                    self.report(if receiving {
                        ClipboardState::Receiving(progress)
                    } else {
                        ClipboardState::Sending(progress)
                    });
                }
                if sent && !self.files.copy_active() {
                    self.sent = Some(Instant::now());
                }
                if cancel && !self.files.copy_active() {
                    self.report(ClipboardState::Failed);
                }
                if let Some(bundle) = self.files.take_clipboard() {
                    self.worker
                        .paste
                        .try_send(Paste::Files(bundle))
                        .map_err(|_| anyhow!("clipboard busy"))?;
                    self.publishing = true;
                }
            }
            Packet::Published if self.sent.is_some() => {
                self.sent = None;
                self.report(ClipboardState::Pasted);
            }
            Packet::Failed => {
                self.copy = None;
                self.sent = None;
                self.files.stop_clipboard();
                self.report(ClipboardState::Failed);
            }
            _ => return Err(anyhow!("unexpected file clipboard state")),
        }
        Ok(())
    }

    fn poll(&mut self) -> ResultType<Option<Packet>> {
        ensure!(
            self.ready() || self.opening.elapsed() < OPEN_TIMEOUT,
            "clipboard handshake"
        );
        ensure!(
            !self.sent.is_some_and(|t| t.elapsed() > OPEN_TIMEOUT),
            "missing receipt"
        );
        self.files.maintain();
        if let Some(Frame::Files(message)) = self.files.outbound() {
            if matches!(message, files::Message::Cancel(_)) {
                self.report(ClipboardState::Failed);
            }
            return Ok(Some(Packet::File(message)));
        }
        match self.worker.changes.try_recv() {
            Ok(Update::Ready) => {
                self.local_ready = true;
                if self.viewer.is_none() {
                    return Ok(Some(Packet::Ready));
                }
                if self.ready() {
                    self.report(ClipboardState::Ready);
                }
            }
            Ok(Update::Files(paths))
                if self.viewer.is_none()
                    && self.idle()
                    && self
                        .copy
                        .take()
                        .is_some_and(|at| at.elapsed() < COPY_TIMEOUT) =>
            {
                if self.files.send_copy(paths, MAX_BYTES).is_err() {
                    return Ok(Some(Packet::Failed));
                }
            }
            Ok(Update::Pasted) if self.publishing => {
                self.publishing = false;
                self.report(ClipboardState::Copied);
                return Ok(Some(Packet::Published));
            }
            Ok(Update::Failed) if self.publishing => {
                self.publishing = false;
                self.report(ClipboardState::Failed);
                return Ok(Some(Packet::Failed));
            }
            Ok(_) if self.viewer.is_none() => self.copy = None,
            Err(TryRecvError::Disconnected) => return Err(anyhow!("clipboard unavailable")),
            _ => {}
        }
        Ok(None)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.report(ClipboardState::Unavailable);
    }
}

impl Bridge {
    fn close(&mut self) -> Option<Message> {
        self.session = None;
        self.next = None;
        wrap(Packet::Close)
    }

    pub(crate) fn command(&mut self, command: Command, permitted: bool) -> Option<Message> {
        if !permitted || !allowed() {
            if let Command::Open(status) = command {
                *status.lock().unwrap() = ClipboardState::Unavailable;
            }
            return self.close();
        }
        self.next = Some(Instant::now());
        match command {
            Command::Open(status) => {
                self.session = Session::new(Some(status.clone())).ok();
                if self.session.is_none() {
                    *status.lock().unwrap() = ClipboardState::Unavailable;
                    return self.close();
                }
                wrap(Packet::Open)
            }
            Command::Close => self.close(),
            Command::Copy => {
                let session = self.session.as_mut().filter(|s| s.idle())?;
                session.copy = Some(Instant::now());
                wrap(Packet::Copy)
            }
            Command::Paste(paths) => {
                let session = self.session.as_mut()?;
                session.copy = None;
                if !session.idle() || session.files.send_copy(paths, MAX_BYTES).is_err() {
                    session.report(ClipboardState::Failed);
                }
                None
            }
        }
    }

    pub(crate) fn receive(&mut self, data: &[u8], permitted: bool, host: bool) -> Option<Message> {
        if data.len() > MAX_MESSAGE {
            return self.close();
        }
        let Ok(packet) = serde_json::from_slice(data) else {
            return self.close();
        };
        if matches!(packet, Packet::Close) {
            self.session = None;
            self.next = None;
            return None;
        }
        if !permitted || !allowed() {
            return self.close();
        }
        self.next = Some(Instant::now());
        if host && matches!(packet, Packet::Open) && self.session.is_none() {
            self.session = Session::new(None).ok();
            if self.session.is_some() {
                return None;
            }
        }
        if let Some(session) = &mut self.session {
            if session.receive(packet).is_ok() {
                return None;
            }
        }
        self.close()
    }

    pub(crate) async fn wait(&mut self) {
        if let Some(next) = self.next {
            tokio::time::sleep_until(next.into()).await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    pub(crate) fn tick(&mut self, permitted: bool) -> Option<Message> {
        let Some(session) = self.session.as_mut() else {
            self.next = None;
            return None;
        };
        if !permitted || !allowed() {
            return self.close();
        }
        let Ok(packet) = session.poll() else {
            return self.close();
        };
        let wait = if session.files.pending() { 1 } else { 30 };
        self.next = Some(Instant::now() + Duration::from_millis(wait));
        wrap(packet?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_and_refused_without_desktop_permissions() {
        let clipboard = FileClipboard::default();
        assert!(!clipboard.state().active());
        assert!(!clipboard.paste(Uuid::nil()));
        assert!(!clipboard.take_paste());
        let status = Arc::new(Mutex::new(ClipboardState::Opening));
        let mut bridge = Bridge::default();
        bridge.command(Command::Open(status.clone()), false);
        assert_eq!(*status.lock().unwrap(), ClipboardState::Unavailable);
        assert!(bridge.session.is_none());
        for invalid in [
            b"invalid".to_vec(),
            vec![0; MAX_MESSAGE + 1],
            serde_json::to_vec(&Packet::Published).unwrap(),
        ] {
            let reply = bridge.receive(&invalid, true, false).unwrap();
            assert!(matches!(
                serde_json::from_slice(reply.directdesk_files()),
                Ok(Packet::Close)
            ));
            assert!(bridge.session.is_none());
        }
    }

    #[test]
    fn file_copy_limits_apply_to_both_directions_before_any_file_is_published() -> ResultType<()> {
        let folder = tempfile::tempdir()?;
        let source = folder.path().join("one.bin");
        std::fs::write(&source, b"1234")?;
        let sources = vec![source.to_string_lossy().into_owned()];
        let mut local = Files::new(Uuid::new_v4());
        local.can_send = true;
        assert!(local.send_copy(sources.clone(), 3).is_err());
        assert!(!local.copy_active() && !local.pending());
        local.send_copy(sources, 4)?;
        let Some(Frame::Files(offer)) = local.outbound() else {
            panic!()
        };
        let wire = serde_json::to_string(&offer)?;
        assert!(!wire.contains(folder.path().to_string_lossy().as_ref()));
        let mut remote = Files::new(Uuid::new_v4());
        assert!(remote.receive_copy(offer, 3).is_err());
        assert!(!remote.copy_active() && remote.take_clipboard().is_none());
        Ok(())
    }
}
