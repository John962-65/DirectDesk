//! Incremental candidates travel over the already authorized desktop.
//! An older endpoint still gets the original complete SDP exchange.
use super::{session, signal, Message, ResultType, Uuid, WebRTCStream};
use hbb_common::tokio::sync::mpsc;
use std::net::{IpAddr, SocketAddr, SocketAddrV4};

mod campus;
mod clock;

pub(super) const PREFIX: &str = "trickle:";
const LIMIT: usize = 24;
// Four normal mappings, two passes over four blocks, a campus prefix
// and address, a lease, a STUN base-port alternative and a prediction.
const RESERVED: usize = 4 + 2 * 4 + 5;
const ENTRY_SIZE: usize = 1024;

struct Candidate {
    ip: IpAddr,
    port: u16,
    host: bool,
    mapped: bool,
    base_port: Option<u16>,
}

impl Candidate {
    fn record(&self, timing: Option<&hbb_common::webrtc::DirectClock>, local: bool) {
        if self.mapped && self.ip.is_ipv4() {
            if let Some(timing) = timing {
                timing.record(local, SocketAddr::new(self.ip, self.port));
            }
        }
    }

    fn predicted(&self, clock: Option<&hbb_common::webrtc::DirectClock>) -> Option<String> {
        let IpAddr::V4(ip) = self.ip else { return None };
        let port = clock?.prediction(SocketAddr::new(self.ip, self.port), self.base_port?)?;
        Some(campus::router_candidate("ddnext", ip, port))
    }

    fn local_v4(&self) -> Option<SocketAddrV4> {
        match self.ip {
            IpAddr::V4(ip) if self.host && self.port >= 2048 => {
                Some(SocketAddrV4::new(ip, self.port))
            }
            _ => None,
        }
    }
}

fn parse_candidate(json: &str) -> Option<Candidate> {
    if json.len() > ENTRY_SIZE {
        return None;
    }
    let envelope = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let value = envelope.get("candidate")?.as_str()?;
    let mut fields = value.strip_prefix("candidate:")?.split_ascii_whitespace();
    let foundation = fields.next()?;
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
    let kind = fields.next()?;
    if !matches!(kind, "host" | "srflx") {
        return None;
    }
    // Only actual STUN observations take part in coordinated checks.
    let mapped =
        kind == "srflx" && !matches!(foundation, "ddwan" | "ddlease" | "ddbase" | "ddnext");
    let mut base_port = None;
    if mapped && matches!(address, IpAddr::V4(ip) if directlink_platform::network::public_v4(ip)) {
        while let (Some(key), Some(value)) = (fields.next(), fields.next()) {
            if key == "rport" {
                base_port = value.parse().ok().filter(|port| *port >= 2048);
                break;
            }
        }
    }
    Some(Candidate {
        ip: address,
        port,
        host: kind == "host",
        mapped,
        base_port,
    })
}

#[cfg(test)]
pub(super) fn candidate(json: &str) -> Option<bool> {
    parse_candidate(json).map(|entry| entry.mapped)
}

// Only the session loop writes the original stream. Losing a select! race
// must leave the next candidate queued and the connection attempt alive.
pub(super) struct Local {
    id: Uuid,
    rx: mpsc::UnboundedReceiver<String>,
    remaining: usize,
    clock: clock::Clock,
    timing: Option<hbb_common::webrtc::DirectClock>,
    hosts: usize,
    hints: mpsc::Receiver<campus::Announcement>,
    sent_hosts: Vec<SocketAddrV4>,
    waiting: Option<campus::Announcement>,
    prediction: Option<String>,
    base: Option<String>,
    base_sent: bool,
}

impl Local {
    pub fn new(id: Uuid, rtc: &WebRTCStream, remote: &mut Remote) -> Self {
        Self {
            id,
            rx: rtc
                .take_local_ice_rx()
                .unwrap_or_else(|| mpsc::unbounded_channel().1),
            remaining: LIMIT,
            clock: remote.clock.take().expect("one ICE sender per trial"),
            timing: rtc.direct_clock.clone(),
            hosts: 0,
            hints: remote.hints.take().unwrap_or_else(|| mpsc::channel(2).1),
            sent_hosts: Vec::new(),
            waiting: None,
            prediction: None,
            base: None,
            base_sent: false,
        }
    }

    pub async fn next(&mut self) -> Message {
        loop {
            if self.remaining > 0 {
                if let Some(json) = self.prediction.take() {
                    if let Ok(message) = signal(self.id, &json) {
                        self.remaining -= 1;
                        return message;
                    }
                }
                if let Some(json) = self.base.take() {
                    if let Ok(message) = signal(self.id, &json) {
                        self.remaining -= 1;
                        self.base_sent = true;
                        return message;
                    }
                }
            }
            // The router can answer before ICE emits its gateway-facing
            // host. Send the real host first, then its optional public alias.
            if let Some(json) = self
                .waiting
                .as_ref()
                .filter(|_| self.remaining > 0)
                .and_then(|hint| hint.encode(&self.sent_hosts))
            {
                self.waiting = None;
                if let Ok(message) = signal(self.id, &json) {
                    self.remaining -= 1;
                    return message;
                }
            }
            let json = hbb_common::tokio::select! {
                json = self.clock.next(self.timing.as_ref()) => {
                    if let Ok(message) = signal(self.id, &json) {
                        return message;
                    }
                    continue;
                }
                Some(hint) = self.hints.recv(), if self.remaining > 0 && self.waiting.is_none() => {
                    self.waiting = Some(hint);
                    continue;
                }
                Some(json) = self.rx.recv(), if self.remaining > 0 => json,
            };
            let Some(entry) = parse_candidate(&json) else {
                continue;
            };
            if entry.host && self.hosts >= LIMIT - RESERVED {
                continue;
            }
            self.hosts += usize::from(entry.host);
            if let Ok(message) = signal(self.id, &json) {
                if let Some(host) = entry.local_v4() {
                    self.sent_hosts.push(host);
                    if let Some(clock) = &self.timing {
                        clock.announce_host(SocketAddr::V4(host));
                    }
                }
                // Some NATs translate only the STUN path. Announce at most
                // one existing local socket at its own verified public IP.
                // Never generate extra destinations from remote input.
                self.prediction = entry.predicted(self.timing.as_ref());
                if !self.base_sent {
                    self.base = campus::base_alias(&entry);
                }
                entry.record(self.timing.as_ref(), true);
                self.remaining -= 1;
                return message;
            }
        }
    }
}

pub(super) struct Inbox {
    id: Uuid,
    tx: mpsc::Sender<String>,
    timing: clock::Input,
    remaining: usize,
}

pub(super) struct Remote {
    rx: mpsc::Receiver<String>,
    clock: Option<clock::Clock>,
    pub mapped: bool,
    pub ipv6: bool,
    campus: campus::Routes,
    hints: Option<mpsc::Receiver<campus::Announcement>>,
}

pub(super) fn channel(id: Uuid, initiator: bool) -> (Inbox, Remote) {
    let (timing, clock) = clock::channel(initiator);
    let (tx, rx) = mpsc::channel(LIMIT);
    let (sender, hints) = mpsc::channel(3);
    (
        Inbox {
            id,
            tx,
            timing,
            remaining: LIMIT,
        },
        Remote {
            rx,
            clock: Some(clock),
            mapped: false,
            ipv6: false,
            campus: campus::Routes::new(sender),
            hints: Some(hints),
        },
    )
}

impl Inbox {
    pub fn accept(&mut self, data: &[u8]) {
        if !(17..=16 + ENTRY_SIZE).contains(&data.len()) || session(&data[..16]) != Some(self.id) {
            return;
        }
        if let Ok(json) = std::str::from_utf8(&data[16..]) {
            if self.timing.accept(json) {
                return;
            }
            if self.remaining > 0 && json.starts_with('{') {
                self.remaining -= 1;
                let _ = self.tx.try_send(json.to_owned());
            }
        }
    }
}

impl Remote {
    pub async fn add(&mut self, rtc: &WebRTCStream) -> ResultType<()> {
        hbb_common::tokio::select! {
            Some(json) = self.rx.recv() => {
                if let Some(entry) = parse_candidate(&json) {
                    entry.record(rtc.direct_clock.as_ref(), false);
                    rtc.add_remote_ice_candidate(&json).await?;
                    self.ipv6 |= entry.ip.is_ipv6();
                    if entry.mapped {
                        self.mapped = true;
                        self.campus.mapped(entry.base_port);
                    } else if let Some(host) = entry.local_v4() {
                        self.campus.advertised_host(host);
                    }
                } else {
                    self.campus.hint(&json);
                }
            }
            () = self.campus.resolve(rtc.direct_clock.as_ref()) => {}
        }
        while let Some(extra) = self.campus.next() {
            // Supplemental hints cannot interrupt ordinary trickle ICE.
            let _ = rtc.add_remote_ice_candidate(&extra).await;
        }
        Ok(())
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
            rx,
            remaining: LIMIT,
            clock: clock::channel(false).1,
            timing: None,
            hosts: 0,
            hints: mpsc::channel(2).1,
            sent_hosts: Vec::new(),
            waiting: None,
            prediction: None,
            base: None,
            base_sent: false,
        };
        for i in 0..LIMIT + RESERVED {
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
        assert_eq!(mappings, RESERVED);
    }

    #[tokio::test]
    async fn at_most_one_extra_base_port_uses_the_trial_budget() {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut local = Local {
            id: Uuid::new_v4(),
            rx,
            remaining: LIMIT,
            clock: clock::channel(false).1,
            timing: None,
            hosts: 0,
            hints: mpsc::channel(2).1,
            sent_hosts: Vec::new(),
            waiting: None,
            prediction: None,
            base: None,
            base_sent: false,
        };
        for port in [42000, 42001] {
            tx.send(format!(r#"{{"candidate":"candidate:1 1 udp 123 192.0.2.1 45000 typ srflx raddr 0.0.0.0 rport {port}"}}"#)).unwrap();
        }
        for mapped in [true, false, true] {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(1), local.next())
                .await
                .unwrap();
            let json = std::str::from_utf8(&msg.directdesk_ice()[16..]).unwrap();
            assert_eq!(candidate(json), Some(mapped));
            if !mapped {
                assert!(json.contains("ddbase"));
                assert!(json.contains("192.0.2.1 42000"));
            }
        }
        assert!(local.base.is_none());
        assert_eq!(local.remaining, LIMIT - 3);
    }

    #[tokio::test]
    async fn early_router_response_waits_for_its_host_and_counts_against_limit() {
        let id = Uuid::new_v4();
        let (tx, rx) = mpsc::unbounded_channel();
        let (hints, inbox) = mpsc::channel(2);
        let mut local = Local {
            id,
            rx,
            remaining: LIMIT,
            clock: clock::channel(false).1,
            timing: None,
            hosts: 0,
            hints: inbox,
            sent_hosts: Vec::new(),
            waiting: None,
            prediction: None,
            base: None,
            base_sent: false,
        };
        hints
            .try_send(campus::Announcement::Router {
                wan: "192.0.2.20".parse().unwrap(),
                lan: "10.23.0.2".parse().unwrap(),
            })
            .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), local.next())
                .await
                .is_err()
        );
        tx.send(r#"{"candidate":"candidate:1 1 udp 100 10.23.0.2 43210 typ host"}"#.into())
            .unwrap();
        for value in ["10.23.0.2 43210 typ host", "192.0.2.20 43210 typ srflx"] {
            let signal = tokio::time::timeout(std::time::Duration::from_secs(1), local.next())
                .await
                .unwrap();
            assert!(std::str::from_utf8(&signal.directdesk_ice()[16..])
                .unwrap()
                .contains(value));
        }
        assert_eq!(local.remaining, LIMIT - 2);
    }

    #[test]
    fn only_consistent_same_socket_mappings_predict_one_adjacent_allocation() {
        use hbb_common::webrtc::DirectClock;
        for (ports, class, expected) in [
            ([5800, 5800, 5800], "preserved", None),
            ([4000, 4000, 4000], "stable", None),
            ([4000, 4003, 4006], "ascending", Some(4009)),
            ([4006, 4004, 4002], "descending", Some(4000)),
            ([4000, 4010, 4019], "irregular", None),
            ([4000, 4100, 4200], "irregular", None),
            ([65533, 65534, 65535], "ascending", None),
            ([2052, 2050, 2048], "descending", None),
        ] {
            let timing = DirectClock::default();
            let samples = ports.map(|p| SocketAddr::from(([192, 0, 2, 1], p)));
            assert_eq!(timing.observe_mappings(5800, samples), class);
            assert_eq!(timing.prediction(samples[0], 5800), expected);
            assert!(timing.prediction(samples[0], 5801).is_none());
            let json = format!(
                r#"{{"candidate":"candidate:1 1 udp 100 192.0.2.1 {} typ srflx raddr 0.0.0.0 rport 5800"}}"#,
                ports[0]
            );
            let extra = parse_candidate(&json).unwrap().predicted(Some(&timing));
            assert_eq!(
                extra.as_deref().and_then(parse_candidate).map(|c| c.port),
                expected
            );
            if let Some(json) = extra {
                assert_eq!(candidate(&json), Some(false));
            }
        }
        let timing = DirectClock::default();
        let mappings = [1, 2, 1].map(|x| SocketAddr::from(([192, 0, 2, x], 5800)));
        assert_eq!(timing.observe_mappings(5800, mappings), "multi-egress");
        assert!(timing.prediction(mappings[0], 5800).is_none());
    }

    #[test]
    fn late_lower_ports_do_not_renumber_coordinated_checks() {
        use hbb_common::webrtc::DirectClock;
        let a = DirectClock::default();
        let b = DirectClock::default();
        let first = "192.0.2.1:61000".parse().unwrap();
        let second = "192.0.2.1:20000".parse().unwrap();
        let x = "192.0.2.2:50000".parse().unwrap();
        let y = "192.0.2.2:40000".parse().unwrap();
        for addr in [first, first, second] {
            a.record(true, addr);
            b.record(false, addr);
        }
        a.record(false, x);
        b.record(true, x);
        b.record(true, y);
        assert_eq!(a.rank(true, first, x), Some((0, 0, false)));
        assert_eq!(a.rank(true, first, x), b.rank(false, x, first));
        assert!(a.rank(true, first, y).is_none());
        a.record(false, y);
        for (left, right) in [(first, y), (second, x), (second, y)] {
            assert_eq!(a.rank(true, left, right), b.rank(false, right, left));
        }
        assert!(a.rank(true, first, x) < a.rank(true, second, y));
        assert_ne!(a.rank(true, first, y), a.rank(true, second, x));
    }

    #[test]
    fn trickle_is_bounded_and_scoped_to_one_trial() {
        let id = Uuid::new_v4();
        let (mut inbox, mut remote) = channel(id, true);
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
