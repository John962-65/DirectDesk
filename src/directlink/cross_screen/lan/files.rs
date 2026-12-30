//! One explicit file offer at a time, on the live authenticated LAN channel.
//! The origin opens local handles. A receiver supplies only a local directory.
use super::wire::Frame;
use base::config::keys;
use hbb_common::{
    anyhow::{anyhow, ensure},
    base64::{engine::general_purpose::STANDARD, Engine},
    ResultType,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

// Keep the shared TCP queue short. A kernel send buffer can otherwise
// accumulate seconds of file data ahead of a mouse-up or heartbeat.
const CHUNK: usize = 12 * 1024;
const WINDOW: u64 = 2 * CHUNK as u64;
const DEADLINE: Duration = Duration::from_secs(90);

pub fn allowed() -> bool {
    crate::server::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_FILE_TRANSFER)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    name: String,
    size: u64,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::directlink) struct Selection {
    path: PathBuf,
    size: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Message {
    Offer { id: Uuid, items: Vec<Item> },
    Accept(Uuid),
    Chunk { id: Uuid, data: String },
    Progress { id: Uuid, received: u64 },
    End(Uuid),
    Received(Uuid),
    Cancel(Uuid),
}

fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "NUL" | "AUX" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|s| s.chars().count() == 1 && "123456789¹²³".contains(s))
    });
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with([' ', '.'])
        && !reserved
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

fn validate(items: &[Item]) -> ResultType<u64> {
    ensure!((1..=128).contains(&items.len()), "invalid file count");
    let mut names = HashSet::new();
    let mut total = 0_u64;
    for item in items {
        ensure!(
            safe_name(&item.name) && names.insert(item.name.to_lowercase()),
            "invalid file name"
        );
        total = total
            .checked_add(item.size)
            .ok_or_else(|| anyhow!("size overflow"))?;
    }
    ensure!(total <= i64::MAX as u64, "invalid size");
    Ok(total)
}

fn local(path: &Path) -> bool {
    let raw = path.as_os_str().to_string_lossy();
    path.is_absolute()
        && !raw.starts_with("//")
        && !raw.starts_with(r"\\")
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

struct Source {
    input: File,
    left: u64,
}

struct Output {
    file: NamedTempFile,
    path: PathBuf,
    left: u64,
}

// The desktop clipboard also crosses high-RTT links. Sample one cumulative
// acknowledgement per flight and expand only while the return delay stays
// close to the unloaded offer/accept round trip. A slow receiver or a path
// change must not fill the interactive channel with seconds of file data.
// The standalone LAN channel keeps its original two-chunk limit.
struct CopyWindow {
    limit: u64,
    min_rtt: Duration,
    sample: Option<(u64, Instant)>,
}

impl CopyWindow {
    const MAX: u64 = 16 * CHUNK as u64;

    fn new(rtt: Duration) -> Self {
        Self {
            limit: WINDOW,
            min_rtt: rtt,
            sample: None,
        }
    }

    fn sent(&mut self, end: u64, now: Instant) {
        self.sample.get_or_insert((end, now));
    }

    fn acknowledge(&mut self, received: u64, now: Instant) {
        let Some((end, sent)) = self.sample else {
            return;
        };
        if received < end {
            return;
        }
        self.sample = None;
        let rtt = now.saturating_duration_since(sent);
        self.min_rtt = self.min_rtt.min(rtt);
        let queued = rtt - self.min_rtt;
        if queued > Duration::from_millis(24) {
            self.limit = (self.limit / 2).max(WINDOW);
        } else if queued < Duration::from_millis(12) {
            self.limit = (self.limit + WINDOW).min(Self::MAX);
        }
    }
}

enum Stage {
    Offered(VecDeque<Source>),
    Receiving(VecDeque<Output>),
    Sending {
        sources: VecDeque<Source>,
        acknowledged: u64,
        flow: Option<CopyWindow>,
    },
    Incoming,
    Sent,
}

struct Transfer {
    id: Uuid,
    items: Vec<Item>,
    stage: Stage,
    total: u64,
    done: u64,
    last: Instant,
}

// These paths exist only on the receiving computer. Clipboard pastes always
// copy regular files from this private directory, never from a remote URI.
pub(super) struct ClipboardFiles {
    dir: tempfile::TempDir,
    names: Vec<String>,
}

impl ClipboardFiles {
    pub(super) fn new(names: Vec<String>) -> ResultType<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("DirectDesk-paste-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            dir: builder.tempdir()?,
            names,
        })
    }

    pub fn paths(&self) -> Vec<String> {
        self.names
            .iter()
            .map(|name| self.dir.path().join(name).to_string_lossy().into_owned())
            .collect()
    }
}

#[derive(Default)]
pub struct Files {
    pub session: Option<Uuid>,
    pub edge: bool,
    pub choose: bool,
    pub can_send: bool,
    // Local chooser and confirmation hold a short lease. A shared mouse may
    // open the picker but cannot select files or approve a transfer with it.
    selection: Option<(Uuid, Instant)>,
    copied: Option<Vec<Selection>>,
    // Close handles before dropping a temporary destination on disconnect.
    transfer: Option<Transfer>,
    sending_clipboard: Option<Uuid>,
    receiving_clipboard: Option<ClipboardFiles>,
    ready_clipboard: Option<ClipboardFiles>,
    next: Option<Message>,
    notice: Option<&'static str>,
}

impl Files {
    pub fn new(session: Uuid) -> Self {
        Self {
            session: Some(session),
            ..Self::default()
        }
    }

    pub fn snapshot(&self) -> Value {
        let available = self.can_send && self.selection.is_none() && self.transfer.is_none();
        json!({
            "session":self.session, "edge_drop":self.edge && available,
            "choose":self.choose && available,
            "selection":self.selection.map(|(ticket,_)|ticket),
            "copied":self.copied.as_ref().map(|items| items.iter().filter_map(|s|s.path.file_name()?.to_str()).collect::<Vec<_>>()),
            "allowed":self.can_send, "notice":self.notice,
            "transfer":self.transfer.as_ref().map(|t|json!({
                "id":t.id,"items":t.items,"done":t.done,"total":t.total,
                "stage":match t.stage {
                    Stage::Incoming=>"incoming", Stage::Offered(_)=>"offered",
                    Stage::Receiving(_)=>"receiving",Stage::Sending{..}|Stage::Sent=>"sending",
                }
            })),
        })
    }

    pub fn awaiting_local_approval(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(|t| matches!(t.stage, Stage::Incoming))
    }

    pub fn block_input(&self) -> bool {
        self.selection.is_some() || self.awaiting_local_approval()
    }

    pub fn begin_selection(&mut self, session: Uuid) -> ResultType<()> {
        ensure!(
            self.session == Some(session)
                && self.can_send
                && allowed()
                && self.selection.is_none()
                && self.transfer.is_none()
                && self.next.is_none(),
            "selection unavailable"
        );
        self.selection = Some((Uuid::new_v4(), Instant::now()));
        Ok(())
    }

    pub fn end_selection(&mut self, session: Uuid, ticket: Uuid) {
        if self.session == Some(session) && self.selection.is_some_and(|(id, _)| id == ticket) {
            self.selection = None;
            self.copied = None;
        }
    }

    pub fn send(
        &mut self,
        session: Uuid,
        ticket: Uuid,
        selected: Vec<Selection>,
    ) -> ResultType<()> {
        ensure!(
            self.session == Some(session)
                && self
                    .selection
                    .is_some_and(|(id, since)| id == ticket && since.elapsed() < DEADLINE)
                && self.can_send
                && allowed()
                && self.transfer.is_none()
                && self.next.is_none(),
            "file sharing inactive"
        );
        let selected = if let Some(copied) = &self.copied {
            ensure!(selected.is_empty(), "clipboard selection changed");
            copied.clone()
        } else {
            selected
        };
        ensure!((1..=128).contains(&selected.len()), "invalid selection");
        let mut sources = VecDeque::new();
        let mut items = Vec::new();
        for selection in selected {
            let path = selection.path;
            ensure!(
                local(&path) && path.symlink_metadata()?.is_file(),
                "local files required"
            );
            let name = path
                .file_name()
                .and_then(|v| v.to_str())
                .ok_or_else(|| anyhow!("invalid filename"))?;
            let mut options = File::options();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(hbb_common::libc::O_NOFOLLOW | hbb_common::libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(winapi::um::winbase::FILE_FLAG_OPEN_REPARSE_POINT);
            }
            let input = options.open(&path)?;
            let metadata = input.metadata()?;
            ensure!(
                metadata.is_file() && metadata.len() == selection.size,
                "file changed"
            );
            items.push(Item {
                name: name.to_owned(),
                size: selection.size,
            });
            sources.push_back(Source {
                input,
                left: selection.size,
            });
        }
        let id = Uuid::new_v4();
        let total = validate(&items)?;
        let offer = Message::Offer {
            id,
            items: items.clone(),
        };
        ensure!(
            serde_json::to_vec(&offer)?.len() < 48 * 1024,
            "file list too large"
        );
        self.selection = None;
        self.sending_clipboard = self.copied.take().map(|_| id);
        self.next = Some(offer);
        self.notice = None;
        self.transfer = Some(Transfer {
            id,
            items,
            stage: Stage::Offered(sources),
            total,
            done: 0,
            last: Instant::now(),
        });
        Ok(())
    }

    pub fn review_copy(&mut self, paths: Vec<String>) -> ResultType<()> {
        ensure!((1..=128).contains(&paths.len()), "invalid count");
        let mut items = Vec::new();
        for path in paths {
            let path = PathBuf::from(path);
            ensure!(
                local(&path)
                    && path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(safe_name),
                "local files required"
            );
            let meta = path.symlink_metadata()?;
            ensure!(meta.is_file(), "regular files required");
            items.push(Selection {
                path,
                size: meta.len(),
            });
        }
        self.begin_selection(self.session.ok_or_else(|| anyhow!("offline"))?)?;
        self.copied = Some(items);
        Ok(())
    }

    #[cfg(feature = "native")]
    pub(super) fn send_copy(&mut self, paths: Vec<String>, max_bytes: u64) -> ResultType<()> {
        self.review_copy(paths)?;
        let result = (|| {
            let size = self.copied.as_ref().and_then(|items| {
                items
                    .iter()
                    .try_fold(0u64, |total, item| total.checked_add(item.size))
            });
            ensure!(
                size.is_some_and(|n| n <= max_bytes),
                "clipboard payload too large"
            );
            let (ticket, _) = self.selection.ok_or_else(|| anyhow!("no selection"))?;
            let session = self.session.ok_or_else(|| anyhow!("offline"))?;
            self.send(session, ticket, Vec::new())
        })();
        self.discard_copy();
        result
    }

    #[cfg(feature = "native")]
    pub(super) fn receive_copy(&mut self, message: Message, max_bytes: u64) -> ResultType<()> {
        if let Message::Offer { id, items } = &message {
            let id = *id;
            ensure!(validate(items)? <= max_bytes, "clipboard payload too large");
            self.inbound(message)?;
            let session = self.session.ok_or_else(|| anyhow!("offline"))?;
            self.accept_to_clipboard(session, id)
        } else {
            self.inbound_with_flow(message, true)
        }
    }

    #[cfg(feature = "native")]
    pub(super) fn copy_progress(&self) -> Option<(bool, u8)> {
        let transfer = self.transfer.as_ref()?;
        let receiving = matches!(transfer.stage, Stage::Receiving(_));
        let bytes = match &transfer.stage {
            Stage::Sending { acknowledged, .. } => *acknowledged,
            _ => transfer.done,
        };
        let percent = bytes.saturating_mul(100) / transfer.total.max(1);
        Some((receiving, percent.min(100) as u8))
    }

    #[cfg(feature = "native")]
    pub(super) fn copy_active(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn accept_to_clipboard(&mut self, session: Uuid, id: Uuid) -> ResultType<()> {
        let transfer = self
            .transfer
            .as_ref()
            .filter(|t| t.id == id && matches!(t.stage, Stage::Incoming))
            .ok_or_else(|| anyhow!("expired offer"))?;
        let names = transfer
            .items
            .iter()
            .map(|item| item.name.clone())
            .collect();
        let files = ClipboardFiles::new(names)?;
        self.accept(session, id, Some(files.dir.path().to_owned()))?;
        self.receiving_clipboard = Some(files);
        Ok(())
    }

    pub fn take_clipboard(&mut self) -> Option<ClipboardFiles> {
        self.ready_clipboard.take()
    }

    pub fn discard_copy(&mut self) {
        if self.copied.take().is_some() {
            self.selection = None;
        }
    }

    pub fn stop_clipboard(&mut self) {
        self.discard_copy();
        let sending = self.sending_clipboard.take();
        if self.receiving_clipboard.is_some()
            || self
                .transfer
                .as_ref()
                .is_some_and(|t| Some(t.id) == sending)
        {
            self.abort("cancelled");
        }
        self.ready_clipboard = None;
    }

    pub fn accept(
        &mut self,
        session: Uuid,
        id: Uuid,
        directory: Option<PathBuf>,
    ) -> ResultType<()> {
        ensure!(
            self.session == Some(session) && allowed() && self.awaiting_local_approval(),
            "expired offer"
        );
        let dir = directory
            .or_else(dirs_next::download_dir)
            .ok_or_else(|| anyhow!("choose directory"))?;
        ensure!(
            local(&dir) && dir.symlink_metadata()?.is_dir(),
            "choose local directory"
        );
        let dir = dir.canonicalize()?;
        let t = self
            .transfer
            .as_mut()
            .filter(|t| t.id == id && t.last.elapsed() < DEADLINE)
            .ok_or_else(|| anyhow!("expired offer"))?;
        let mut outputs = VecDeque::new();
        for item in &t.items {
            let path = dir.join(&item.name);
            ensure!(!path.try_exists()?, "existing destination");
            outputs.push_back(Output {
                file: NamedTempFile::new_in(&dir)?,
                path,
                left: item.size,
            });
        }
        t.stage = Stage::Receiving(outputs);
        t.last = Instant::now();
        self.next = Some(Message::Accept(id));
        Ok(())
    }

    pub fn cancel(&mut self, session: Uuid, id: Uuid) -> ResultType<()> {
        ensure!(
            self.session == Some(session) && self.transfer.as_ref().is_some_and(|t| t.id == id),
            "expired offer"
        );
        self.abort("cancelled");
        Ok(())
    }

    fn abort(&mut self, notice: &'static str) {
        if let Some(t) = self.transfer.take() {
            self.next = Some(Message::Cancel(t.id));
            drop(t);
            self.receiving_clipboard = None;
            self.notice = Some(notice);
        }
    }

    pub fn maintain(&mut self) {
        if !allowed() {
            self.selection = None;
            self.copied = None;
            self.abort("denied");
        }
        if self
            .selection
            .is_some_and(|(_, since)| since.elapsed() >= DEADLINE)
        {
            self.selection = None;
            self.copied = None;
        }
        if self
            .transfer
            .as_ref()
            .is_some_and(|t| t.last.elapsed() >= DEADLINE)
        {
            self.abort("expired");
        }
    }

    pub fn pending(&self) -> bool {
        self.next.is_some() || self.transfer.as_ref().is_some_and(Transfer::ready)
    }

    pub fn outbound(&mut self) -> Option<Frame> {
        self.maintain();
        if let Some(message) = self.next.take() {
            return Some(Frame::Files(message));
        }
        let transfer = self.transfer.as_mut().filter(|t| t.ready())?;
        match transfer.read() {
            Ok(message) => Some(Frame::Files(message)),
            Err(_) => {
                self.abort("failed");
                None
            }
        }
    }

    pub fn inbound(&mut self, message: Message) -> ResultType<()> {
        self.inbound_with_flow(message, false)
    }

    fn inbound_with_flow(&mut self, message: Message, desktop: bool) -> ResultType<()> {
        if let Message::Offer { id, items } = message {
            ensure!(
                !id.is_nil() && id != super::wire::KEYBOARD_ID,
                "invalid offer"
            );
            let total = validate(&items)?;
            if self.transfer.is_some()
                || self.selection.is_some()
                || self.next.is_some()
                || !allowed()
            {
                ensure!(self.next.is_none(), "offer busy");
                self.next = Some(Message::Cancel(id));
            } else {
                self.notice = None;
                self.transfer = Some(Transfer {
                    id,
                    items,
                    stage: Stage::Incoming,
                    total,
                    done: 0,
                    last: Instant::now(),
                });
            }
            return Ok(());
        }
        let Some(t) = self.transfer.as_mut() else {
            return Ok(());
        };
        if t.last.elapsed() >= DEADLINE {
            self.abort("expired");
            return Ok(());
        }
        if !allowed() {
            self.abort("denied");
            return Ok(());
        }
        match message {
            Message::Accept(id) if id == t.id => {
                let Stage::Offered(files) = &mut t.stage else {
                    return Err(anyhow!("unexpected acceptance"));
                };
                t.stage = Stage::Sending {
                    sources: std::mem::take(files),
                    acknowledged: 0,
                    flow: desktop.then(|| CopyWindow::new(t.last.elapsed())),
                };
                t.last = Instant::now();
            }
            Message::Chunk { id, data } if t.id == id => {
                if t.write(&data).is_err() {
                    self.abort("failed");
                } else {
                    // Cumulative progress may replace an unsent earlier update.
                    self.next = Some(Message::Progress {
                        id,
                        received: t.done,
                    });
                }
            }
            Message::Progress { id, received } if t.id == id => {
                t.acknowledge(received)?;
            }
            Message::End(id) if id == t.id => {
                if t.finish().is_ok() {
                    self.transfer = None;
                    self.next = Some(Message::Received(id));
                    self.ready_clipboard = self.receiving_clipboard.take();
                    self.notice = Some(if self.ready_clipboard.is_some() {
                        "clipboard"
                    } else {
                        "received"
                    });
                } else {
                    self.abort("failed");
                }
            }
            Message::Received(id) if t.id == id && matches!(t.stage, Stage::Sent) => {
                self.transfer = None;
                self.notice = Some("sent");
            }
            Message::Cancel(id) if id == t.id => {
                self.transfer = None;
                self.receiving_clipboard = None;
                self.notice = Some("cancelled");
            }
            _ => {} // In-flight records from a previously cancelled operation.
        }
        Ok(())
    }
}

impl Transfer {
    fn ready(&self) -> bool {
        let Stage::Sending {
            acknowledged,
            ref flow,
            ..
        } = self.stage
        else {
            return false;
        };
        if self.done == self.total {
            return acknowledged == self.done;
        }
        self.done - acknowledged < flow.as_ref().map_or(WINDOW, |w| w.limit)
    }

    fn acknowledge(&mut self, received: u64) -> ResultType<()> {
        let Stage::Sending {
            acknowledged, flow, ..
        } = &mut self.stage
        else {
            return Err(anyhow!("unexpected progress"));
        };
        ensure!(
            received > *acknowledged && received <= self.done,
            "invalid progress"
        );
        *acknowledged = received;
        self.last = Instant::now();
        if let Some(flow) = flow {
            flow.acknowledge(received, self.last);
        }
        Ok(())
    }

    fn read(&mut self) -> ResultType<Message> {
        ensure!(self.ready(), "waiting for receiver");
        let Stage::Sending {
            sources,
            acknowledged,
            flow,
        } = &mut self.stage
        else {
            return Err(anyhow!("not sending"));
        };
        while sources.front().is_some_and(|source| source.left == 0) {
            sources.pop_front();
        }
        self.last = Instant::now();
        let Some(source) = sources.front_mut() else {
            self.stage = Stage::Sent;
            return Ok(Message::End(self.id));
        };
        let remaining = flow.as_ref().map_or(WINDOW, |w| w.limit) - (self.done - *acknowledged);
        let n = source.left.min(CHUNK as u64).min(remaining) as usize;
        let mut data = vec![0; n];
        source.input.read_exact(&mut data)?;
        source.left -= n as u64;
        self.done += n as u64;
        if let Some(flow) = flow {
            flow.sent(self.done, Instant::now());
        }
        Ok(Message::Chunk {
            id: self.id,
            data: STANDARD.encode(data),
        })
    }

    fn write(&mut self, data: &str) -> ResultType<()> {
        let Stage::Receiving(outputs) = &mut self.stage else {
            return Err(anyhow!("missing acceptance"));
        };
        let output = outputs
            .iter_mut()
            .find(|f| f.left > 0)
            .ok_or_else(|| anyhow!("unexpected data"))?;
        let bytes = STANDARD.decode(data)?;
        ensure!(
            !bytes.is_empty() && bytes.len() <= CHUNK && bytes.len() as u64 <= output.left,
            "invalid chunk"
        );
        output.file.write_all(&bytes)?;
        output.left -= bytes.len() as u64;
        self.done += bytes.len() as u64;
        self.last = Instant::now();
        Ok(())
    }

    fn finish(&mut self) -> ResultType<()> {
        let Stage::Receiving(outputs) = &mut self.stage else {
            return Err(anyhow!("not receiving"));
        };
        for output in outputs.iter() {
            ensure!(
                output.left == 0 && !output.path.try_exists()?,
                "incomplete transfer or existing file"
            );
            output.file.as_file().sync_all()?;
        }
        for output in outputs.drain(..) {
            output
                .file
                .persist_noclobber(&output.path)
                .map_err(|e| e.error)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn remote_names_cannot_escape_or_collide() {
        for name in [
            "",
            ".",
            "..",
            "../a",
            r"..\a",
            "/a",
            "a:b",
            "lpt1.txt",
            "CON",
            "aux.TXT",
            "a.",
            "a ",
            "b\u{202e}txt",
        ] {
            assert!(!safe_name(name));
        }
        assert!(safe_name("跨屏 123.txt"));
        let names = ["A", "a"].map(|name| Item {
            name: name.to_string(),
            size: 0,
        });
        assert!(validate(&names).is_err());
    }

    #[test]
    fn approval_is_local_and_bound_to_live_session_and_offer() -> ResultType<()> {
        let temp = tempfile::tempdir()?;
        let mut files = Files::new(Uuid::new_v4());
        let id = Uuid::new_v4();
        files.transfer = Some(Transfer {
            id,
            items: vec![Item {
                name: "a".into(),
                size: 2,
            }],
            stage: Stage::Incoming,
            total: 2,
            done: 0,
            last: Instant::now(),
        });
        let dir = Some(temp.path().to_owned());
        assert!(files.accept(Uuid::new_v4(), id, dir.clone()).is_err());
        assert!(files
            .accept(files.session.unwrap(), Uuid::new_v4(), dir)
            .is_err());
        let transfer = files.transfer.as_mut().unwrap();
        assert!(transfer.write("AQI=").is_err());
        assert!(transfer.finish().is_err());
        assert_eq!(temp.path().read_dir()?.count(), 0);
        Ok(())
    }

    #[test]
    fn selection_is_local_exclusive_and_expires_even_when_picker_stays_open() {
        let session = Uuid::new_v4();
        let mut files = Files::new(session);
        let ticket = Uuid::new_v4();
        files.selection = Some((ticket, Instant::now()));
        assert!(files.block_input());
        files.end_selection(session, Uuid::new_v4());
        files.end_selection(Uuid::new_v4(), ticket);
        assert!(files.block_input());
        files.end_selection(session, ticket);
        assert!(!files.block_input());
        files.selection = Some((ticket, Instant::now() - DEADLINE));
        files.maintain();
        assert!(!files.block_input());
    }

    #[test]
    fn clipboard_requires_confirmation_and_revocation_cleans_both_stages() -> ResultType<()> {
        let session = Uuid::new_v4();
        let mut files = Files::new(session);
        files.can_send = true;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("本机 #10%.txt");
        std::fs::write(&path, b"example")?;
        assert!(files
            .review_copy(vec![dir.path().to_string_lossy().into_owned()])
            .is_err());
        files.review_copy(vec![path.to_string_lossy().into_owned()])?;
        let ticket = files.selection.unwrap().0;
        assert!(files.block_input() && !files.pending());
        assert!(!files
            .snapshot()
            .to_string()
            .contains(dir.path().to_string_lossy().as_ref()));
        assert!(files.send(session, Uuid::new_v4(), vec![]).is_err());
        files.send(session, ticket, vec![])?;
        let Some(Frame::Files(offer)) = files.outbound() else {
            panic!()
        };
        let mut receiver = Files::new(session);
        receiver.inbound(offer)?;
        let id = receiver.transfer.as_ref().unwrap().id;
        assert!(receiver.accept_to_clipboard(Uuid::new_v4(), id).is_err());
        receiver.accept_to_clipboard(session, id)?;
        let staging = receiver
            .receiving_clipboard
            .as_ref()
            .unwrap()
            .dir
            .path()
            .to_owned();
        assert!(staging.exists());
        files.stop_clipboard();
        receiver.stop_clipboard();
        assert!(!staging.exists());
        assert!(files.transfer.is_none() && receiver.transfer.is_none());
        assert!(
            matches!(files.outbound(), Some(Frame::Files(Message::Cancel(cancelled))) if cancelled == id)
        );
        assert_eq!(std::fs::read(path)?, b"example");
        Ok(())
    }

    #[test]
    fn disconnect_during_an_approved_copy_removes_all_staging_files() -> ResultType<()> {
        let dir = tempfile::tempdir()?;
        let session = Uuid::new_v4();
        let id = Uuid::new_v4();
        let mut state = Files::new(session);
        let mut outputs = VecDeque::new();
        for name in ["one", "two"] {
            outputs.push_back(Output {
                file: NamedTempFile::new_in(dir.path())?,
                path: dir.path().join(name),
                left: 1,
            });
        }
        state.transfer = Some(Transfer {
            id,
            items: vec![],
            stage: Stage::Receiving(outputs),
            total: 2,
            done: 0,
            last: Instant::now(),
        });
        state.transfer.as_mut().unwrap().write("AQ==")?;
        assert_eq!(dir.path().read_dir()?.count(), 2);
        drop(state);
        assert_eq!(dir.path().read_dir()?.count(), 0);
        Ok(())
    }

    #[test]
    fn desktop_copy_grows_only_on_prompt_receipts_and_backs_off_on_delay() {
        let rtt = Duration::from_millis(40);
        let start = Instant::now();
        let mut flow = CopyWindow::new(rtt);
        assert_eq!(flow.limit, WINDOW);
        flow.sent(10, start);
        flow.sent(20, start + rtt);
        flow.acknowledge(5, start + rtt);
        assert_eq!(flow.limit, WINDOW);
        flow.acknowledge(20, start + rtt);
        assert_eq!(flow.limit, WINDOW * 2);
        for i in 1..=20 {
            flow.sent(20 + i, start);
            flow.acknowledge(20 + i, start + rtt);
        }
        assert_eq!(flow.limit, CopyWindow::MAX);
        flow.sent(41, start);
        flow.acknowledge(41, start + rtt + Duration::from_millis(16));
        assert_eq!(flow.limit, CopyWindow::MAX);
        flow.sent(42, start);
        flow.acknowledge(42, start + Duration::from_secs(1));
        assert_eq!(flow.limit, CopyWindow::MAX / 2);
        for i in 43..=48 {
            flow.sent(i, start);
            flow.acknowledge(i, start + Duration::from_millis(120));
        }
        assert_eq!(flow.limit, WINDOW);
    }

    #[test]
    fn slow_receiver_bounds_queued_file_data_and_drains_before_end() -> ResultType<()> {
        let mut file = tempfile::tempfile()?;
        let size = WINDOW + 7;
        file.set_len(size)?;
        use std::io::Seek;
        file.rewind()?;
        let mut transfer = Transfer {
            id: Uuid::new_v4(),
            items: vec![],
            stage: Stage::Sending {
                sources: [Source {
                    input: file,
                    left: size,
                }]
                .into(),
                acknowledged: 0,
                flow: None,
            },
            total: size,
            done: 0,
            last: Instant::now(),
        };
        for _ in 0..2 {
            assert!(matches!(transfer.read()?, Message::Chunk { .. }));
        }
        assert_eq!(transfer.done, WINDOW);
        assert!(!transfer.ready());
        assert!(transfer.read().is_err());
        assert!(transfer.acknowledge(size).is_err());
        transfer.acknowledge(3)?;
        assert!(transfer.acknowledge(3).is_err());
        assert!(transfer.acknowledge(1).is_err());
        assert!(matches!(transfer.read()?, Message::Chunk { .. }));
        assert_eq!(transfer.done, WINDOW + 3);
        assert!(!transfer.ready());
        transfer.acknowledge(WINDOW)?;
        assert!(matches!(transfer.read()?, Message::Chunk { .. }));
        assert!(!transfer.ready());
        transfer.acknowledge(size)?;
        assert!(matches!(transfer.read()?, Message::End(_)));
        assert!(!transfer.ready());
        Ok(())
    }

    #[test]
    fn partial_cancel_and_destination_race_never_overwrite() -> ResultType<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("dest");
        let output = Output {
            file: NamedTempFile::new_in(temp.path())?,
            path: path.clone(),
            left: 2,
        };
        let mut transfer = Transfer {
            id: Uuid::new_v4(),
            items: vec![],
            stage: Stage::Receiving([output].into()),
            total: 2,
            done: 0,
            last: Instant::now(),
        };
        transfer.write("AQ==")?;
        assert!(transfer.finish().is_err());
        assert!(transfer.write("AQI=").is_err());
        transfer.write("Ag==")?;
        fs::write(&path, b"existing")?;
        assert!(transfer.finish().is_err());
        drop(transfer);
        assert_eq!(fs::read(&path)?, b"existing");
        assert_eq!(temp.path().read_dir()?.count(), 1);
        Ok(())
    }
}
