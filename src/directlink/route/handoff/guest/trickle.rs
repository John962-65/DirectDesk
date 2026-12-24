//! Incremental candidates travel over the already authorized desktop.
//! An older endpoint still gets the original complete SDP exchange.
use super::{session, signal, Message, ResultType, Uuid, WebRTCStream};
use hbb_common::tokio::sync::mpsc;
use std::{future::pending, net::IpAddr};

pub(super) const PREFIX: &str = "trickle:";
const LIMIT: usize = 24;
const ENTRY_SIZE: usize = 1024;

fn candidate_kind(value: &str) -> Option<&str> {
    let mut fields = value.strip_prefix("candidate:")?.split_ascii_whitespace();
    fields.next()?;
    if fields.next()? != "1" || !fields.next()?.eq_ignore_ascii_case("udp") {
        return None;
    }
    fields.next()?.parse::<u32>().ok()?;
    let address = fields.next()?.parse::<IpAddr>().ok()?;
    let port = fields.next()?.parse::<u16>().ok()?;
    if address.is_loopback()
        || address.is_multicast()
        || address.is_unspecified()
        || matches!(address, IpAddr::V4(v4) if v4.is_broadcast() || v4.is_link_local())
        || matches!(address, IpAddr::V6(v6) if v6.is_unicast_link_local() || v6.to_ipv4_mapped().is_some())
        || port < 1024
        || fields.next()? != "typ"
    {
        return None;
    }
    fields
        .next()
        .filter(|kind| matches!(*kind, "host" | "srflx"))
}

pub(super) fn candidate(json: &str) -> Option<bool> {
    if json.len() > ENTRY_SIZE {
        return None;
    }
    let value = serde_json::from_str::<serde_json::Value>(json).ok()?;
    Some(candidate_kind(value.get("candidate")?.as_str()?)? == "srflx")
}

// Only the session loop writes the original stream. Losing a select! race
// must leave the next candidate queued and the connection attempt alive.
pub(super) struct Local {
    id: Uuid,
    rx: Option<mpsc::UnboundedReceiver<String>>,
    remaining: usize,
    hosts: usize,
}

impl Local {
    pub fn new(id: Uuid, rtc: &WebRTCStream) -> Self {
        Self {
            id,
            rx: rtc.take_local_ice_rx(),
            remaining: LIMIT,
            hosts: 0,
        }
    }

    pub async fn next(&mut self) -> Message {
        if let Some(rx) = self.rx.as_mut() {
            while self.remaining > 0 {
                let Some(json) = rx.recv().await else { break };
                // Reserve space for late STUN mappings on machines with many
                // local adapters. The host list often arrives in one burst.
                match candidate(&json) {
                    Some(false) if self.hosts < LIMIT - 8 => self.hosts += 1,
                    Some(true) => {}
                    _ => continue,
                }
                if let Ok(message) = signal(self.id, &json) {
                    self.remaining -= 1;
                    return message;
                }
            }
        }
        pending().await
    }
}

pub(super) struct Inbox {
    id: Uuid,
    tx: mpsc::Sender<String>,
    remaining: usize,
}

pub(super) struct Remote {
    rx: mpsc::Receiver<String>,
    pub mapped: bool,
}

pub(super) fn channel(id: Uuid) -> (Inbox, Remote) {
    let (tx, rx) = mpsc::channel(LIMIT);
    (
        Inbox {
            id,
            tx,
            remaining: LIMIT,
        },
        Remote { rx, mapped: false },
    )
}

impl Inbox {
    pub fn accept(&mut self, data: &[u8]) {
        if self.remaining == 0
            || !(17..=16 + ENTRY_SIZE).contains(&data.len())
            || session(&data[..16]) != Some(self.id)
        {
            return;
        }
        if let Ok(json) = std::str::from_utf8(&data[16..]) {
            if json.starts_with('{') {
                self.remaining -= 1;
                let _ = self.tx.try_send(json.to_owned());
            }
        }
    }
}

impl Remote {
    pub async fn add(&mut self, rtc: &WebRTCStream) -> ResultType<()> {
        if let Some(json) = self.rx.recv().await {
            if let Some(mapped) = candidate(&json) {
                rtc.add_remote_ice_candidate(&json).await?;
                self.mapped |= mapped;
            }
            return Ok(());
        }
        pending().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio;

    #[tokio::test]
    async fn late_mappings_survive_a_burst_of_host_candidates() {
        use base::message_proto::message;
        let (tx, rx) = mpsc::unbounded_channel();
        let id = Uuid::new_v4();
        let mut local = Local {
            id,
            rx: Some(rx),
            remaining: LIMIT,
            hosts: 0,
        };
        for i in 0..LIMIT + 8 {
            let kind = if i < LIMIT { "host" } else { "srflx" };
            let port = 40000 + i;
            tx.send(format!(
                r#"{{"candidate":"candidate:1 1 udp 100 192.0.2.1 {port} typ {kind}"}}"#
            ))
            .unwrap();
        }
        drop(tx);
        let mut mappings = 0;
        while local.remaining > 0 {
            let msg =
                hbb_common::tokio::time::timeout(std::time::Duration::from_secs(1), local.next())
                    .await
                    .unwrap();
            let Some(message::Union::DirectdeskIce(data)) = msg.union else {
                panic!("expected ICE signal")
            };
            assert_eq!(session(&data[..16]), Some(id));
            mappings += usize::from(candidate(std::str::from_utf8(&data[16..]).unwrap()).unwrap());
        }
        assert_eq!(mappings, 8);
    }

    #[test]
    fn trickle_is_bounded_and_scoped_to_one_trial() {
        let id = Uuid::new_v4();
        let (mut inbox, mut remote) = channel(id);
        let json = r#"{"candidate":"candidate:1 1 udp 100 192.0.2.1 40000 typ srflx raddr 0.0.0.0 rport 40000"}"#;
        let frame = |trial: Uuid, s: &str| [trial.as_bytes().as_slice(), s.as_bytes()].concat();
        inbox.accept(&frame(Uuid::new_v4(), json));
        inbox.accept(&frame(id, &format!("{}{}", json, " ".repeat(ENTRY_SIZE))));
        assert!(remote.rx.try_recv().is_err());
        for _ in 0..LIMIT + 2 {
            inbox.accept(&frame(id, json));
            let _ = remote.rx.try_recv();
        }
        inbox.accept(&frame(id, json));
        assert!(remote.rx.try_recv().is_err());
        assert_eq!(candidate(json), Some(true));
        assert_eq!(candidate(&json.replace("srflx", "host")), Some(false));
        for invalid in ["relay", "prflx"] {
            assert_eq!(candidate(&json.replace("srflx", invalid)), None);
        }
        for invalid in [
            "127.0.0.1",
            "224.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "test.local",
        ] {
            assert_eq!(candidate(&json.replace("192.0.2.1", invalid)), None);
        }
    }
}
