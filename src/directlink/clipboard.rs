use directlink_bridge::PairingCode;
use directlink_platform::clipboard::{InviteClipboard, LIFETIME};
use hbb_common::{anyhow::Context, ResultType};
use std::{
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

pub(super) struct Lease {
    cancel: mpsc::Sender<()>,
    join: Option<JoinHandle<()>>,
}

impl Lease {
    pub(super) fn copy(invite: PairingCode) -> ResultType<Self> {
        let (cancel, timeout) = mpsc::channel();
        let (ready, result) = mpsc::sync_channel(1);
        // Clipboard expiry must run even while the network worker is busy diagnosing a relay.
        let join = thread::Builder::new()
            .name("directdesk-invite".into())
            .spawn(move || {
                let clipboard = InviteClipboard::copy(invite.expose().to_owned().into());
                drop(invite);
                match clipboard {
                    Ok(mut clipboard) => {
                        let _ = ready.send(Ok(()));
                        let _ = timeout.recv_timeout(LIFETIME);
                        // A clipboard manager may briefly hold the Windows clipboard open.
                        for _ in 0..5 {
                            if clipboard.expire(true).is_ok() {
                                return;
                            }
                            thread::sleep(Duration::from_millis(100));
                        }
                        hbb_common::log::warn!("Invite clipboard cleanup unavailable");
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                }
            })?;
        let lease = Self {
            cancel,
            join: Some(join),
        };
        result.recv().context("clipboard worker unavailable")??;
        Ok(lease)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.cancel.send(());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
