//! Clipboard consent belongs to a single pinned pair. All data and capability
//! messages go through the same authenticated Noise channel as the pointer.
#[cfg(feature = "native")]
pub(crate) mod desktop;
#[cfg(target_os = "linux")]
mod incr;
mod transport;
mod worker;
#[cfg(target_os = "linux")]
mod x11;

use super::{
    files::{self, Files},
    wire::Frame,
    APPROVE_FOR,
};
use base::config::keys;
use hbb_common::{anyhow::ensure, ResultType};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{sync::mpsc::TryRecvError, time::Instant};
use transport::{Format, Transport};
use uuid::Uuid;
use worker::{Paste, Update, Worker};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Message {
    Chunk {
        id: Uuid,
        format: Format,
        size: usize,
        offset: usize,
        data: String,
    },
    Ack {
        id: Uuid,
        received: usize,
    },
}

pub fn allowed() -> bool {
    crate::server::Connection::is_permission_enabled_locally(keys::OPTION_ENABLE_CLIPBOARD)
}

// A v1 peer rejects unknown frame variants. Reserve the nil transfer ID for
// capability negotiation. v1 disallows nil offers and ignores unmatched progress.
// Values 0 and 1 advertise support with the local switch off or on respectively.
pub fn advertise(enabled: bool) -> Frame {
    Frame::Files(files::Message::Progress {
        id: Uuid::nil(),
        received: u64::from(enabled),
    })
}

#[derive(Default)]
pub struct Share {
    peer: Option<bool>,
    prompt: Option<(Uuid, Instant)>,
    worker: Option<Worker>,
    ready: bool,
    failed: bool,
    notice: Option<&'static str>,
    transport: Transport,
}

impl Share {
    pub fn snapshot(&self, enabled: bool) -> Value {
        json!({
            "enabled":enabled,
            "allowed":allowed(),
            "peer":self.peer,
            "active":self.ready,
            "prompt":self.prompt.map(|p|p.0),
            "notice":self.notice,
        })
    }

    pub fn begin(&mut self) -> ResultType<()> {
        ensure!(
            self.prompt.is_none() && self.peer.is_some() && allowed(),
            "clipboard unavailable"
        );
        self.prompt = Some((Uuid::new_v4(), Instant::now()));
        Ok(())
    }

    pub fn confirm(&mut self, ticket: Uuid) -> ResultType<()> {
        ensure!(
            self.prompt
                .is_some_and(|(id, at)| ticket == id && at.elapsed() < APPROVE_FOR),
            "expired prompt"
        );
        self.prompt = None;
        Ok(())
    }

    pub fn block_input(&self) -> bool {
        self.prompt.is_some()
    }

    pub fn active(&self) -> bool {
        self.ready && self.peer == Some(true) && allowed()
    }

    pub fn set_peer(&mut self, enabled: bool, files: &mut Files) {
        self.peer = Some(enabled);
        if !enabled {
            self.stop(files);
        }
    }

    pub fn stop(&mut self, files: &mut Files) {
        self.ready = false;
        self.worker = None;
        self.failed = false;
        self.notice = None;
        self.transport = Transport::default();
        files.stop_clipboard();
    }

    pub fn maintain(&mut self, enabled: bool, files: &mut Files) {
        if self
            .prompt
            .is_some_and(|(_, at)| at.elapsed() >= APPROVE_FOR)
            || !allowed()
        {
            self.prompt = None;
        }
        if !enabled || self.peer != Some(true) {
            if self.worker.is_some() || self.failed {
                self.stop(files);
            }
            return;
        }
        if self.worker.is_none() && !self.failed {
            self.worker = Worker::start().ok();
            self.failed = self.worker.is_none();
            if self.failed {
                self.notice = Some("failed");
            }
        }
        self.transport.maintain();
    }

    pub fn poll(&mut self, files: &mut Files) {
        let Some(worker) = &self.worker else { return };
        match worker.changes.try_recv() {
            Ok(Update::Ready) => self.ready = true,
            Ok(Update::Copy(content)) => {
                files.discard_copy();
                self.notice = None;
                self.transport.send(content);
            }
            Ok(Update::Files(paths)) => {
                files.discard_copy();
                self.transport = Transport::default();
                self.notice = None;
                if !files.can_send || !files::allowed() {
                    self.notice = Some("denied");
                } else if files.review_copy(paths).is_err() {
                    self.notice = Some("files");
                }
            }
            Ok(value @ (Update::Skipped | Update::Private)) => {
                files.discard_copy();
                self.transport = Transport::default();
                self.notice = matches!(value, Update::Skipped).then_some("skipped");
            }
            Ok(Update::Failed) => self.notice = Some("failed"),
            Ok(Update::Pasted) => self.notice = Some("pasted"),
            Err(TryRecvError::Empty) => (),
            Err(TryRecvError::Disconnected) => {
                self.stop(files);
                self.failed = true;
                self.notice = Some("failed");
                return;
            }
        }
        if let Some(bundle) = files.take_clipboard() {
            if files::allowed() {
                self.paste(Paste::Files(bundle));
            }
        }
    }

    fn paste(&mut self, data: Paste) {
        if let Some(worker) = self.worker.as_ref() {
            if worker.paste.try_send(data).is_err() {
                self.notice = Some("failed");
            }
        }
    }

    pub fn inbound(&mut self, message: Message) {
        if self.worker.is_some() && allowed() {
            if let Some(content) = self.transport.inbound(message) {
                self.paste(Paste::Copy(content));
            }
        }
    }

    pub fn pending(&self) -> bool {
        self.transport.pending()
    }

    pub fn outbound(&mut self) -> Option<Frame> {
        self.transport.outbound()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_peer_ignores_advertisement_and_no_unilateral_sync() -> ResultType<()> {
        let mut files = Files::new(Uuid::new_v4());
        let mut share = Share::default();
        for flag in [true, false] {
            let Frame::Files(msg) = advertise(flag) else {
                panic!()
            };
            files.inbound(msg)?;
            assert!(!files.pending());
            share.set_peer(flag, &mut files);
            share.maintain(!flag, &mut files);
            assert!(!share.active() && share.worker.is_none());
        }
        Ok(())
    }

    #[test]
    fn consent_requires_a_live_local_prompt_and_blocks_shared_mouse() {
        let mut share = Share::default();
        let ticket = Uuid::new_v4();
        share.prompt = Some((ticket, Instant::now()));
        assert!(share.block_input());
        assert!(share.confirm(Uuid::new_v4()).is_err());
        assert!(share.confirm(ticket).is_ok());
        assert!(!share.block_input());
        assert!(share.confirm(ticket).is_err());
        share.prompt = Some((ticket, Instant::now() - APPROVE_FOR));
        assert!(share.confirm(ticket).is_err());
    }
}
