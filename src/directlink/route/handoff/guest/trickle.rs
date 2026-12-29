//! Incremental candidates travel over the already authorized desktop.
//! An older endpoint still gets the original complete SDP exchange.
use super::{session, signal, tcp, Message, ResultType, Uuid, WebRTCStream};
use hbb_common::{tokio::sync::mpsc, webrtc::DirectClock};
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6};

mod campus;
mod clock;

pub(super) const PREFIX: &str = "trickle:";
const LIMIT: usize = 24;
// Four normal mappings, two passes over four blocks, a campus prefix
// and address, a lease, a STUN base-port alternative, a prediction and
// one TCP observation.
// Share spare host slots with up to three alternatives on the sampled
// socket. Reserve room for the primary IPv4 and global IPv6 interfaces.
const RESERVED: usize = 4 + 2 * 4 + 6;
const MIN_HOSTS: usize = 4;
pub(super) const ENTRY_SIZE: usize = 1024;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    variable: bool,
    salt: [u8; 16],
}

// Keep the profile attached to its real srflx candidate. Older clients
// ignore the optional JSON member and continue checking that candidate.
fn announce_mapping(json: &str, entry: &Candidate, timing: Option<&DirectClock>) -> Option<String> {
    let (variable, salt) =
        timing?.mapping_offer(SocketAddr::new(entry.ip, entry.port), entry.base_port?)?;
    let mut message = serde_json::from_str::<serde_json::Value>(json).ok()?;
    message["dd_mapping1"] = serde_json::to_value(Mapping { variable, salt }).ok()?;
    if variable {
        // Outside the v1 object so strict older decoders retain one-sided trials.
        message["dd_dual1"] = serde_json::Value::Bool(true);
    }
    let data = message.to_string();
    (data.len() <= ENTRY_SIZE).then_some(data)
}

async fn bound_slots(timing: Option<&DirectClock>) -> String {
    let Some(clock) = timing else {
        return std::future::pending().await;
    };
    serde_json::json!({"dd_bound1": clock.rendezvous.bound().await}).to_string()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundSlots {
    dd_bound1: Vec<u8>,
}

struct Candidate {
    ip: IpAddr,
    port: u16,
    host: bool,
    mapped: bool,
    base_port: Option<u16>,
    mapping: Option<Mapping>,
    dual: bool,
    tcp: bool,
    tcp_observed: bool,
    tcp_ipv6: bool,
    gateway: bool,
}

impl Candidate {
    fn record(&self, timing: Option<&DirectClock>, local: bool) {
        if self.mapped && self.ip.is_ipv4() {
            if let Some(timing) = timing {
                timing.record(local, SocketAddr::new(self.ip, self.port));
            }
        }
    }

    fn predicted(&self, clock: Option<&DirectClock>, slots: usize) -> VecDeque<String> {
        let (IpAddr::V4(ip), Some(base), Some(clock)) = (self.ip, self.base_port, clock) else {
            return VecDeque::new();
        };
        clock
            .predictions(SocketAddr::new(self.ip, self.port), base)
            .iter()
            .take(slots)
            .map(|&port| campus::router_candidate("ddnext", ip, port))
            .collect()
    }

    fn tcp_host_v6(&self) -> Option<SocketAddrV6> {
        let IpAddr::V6(ip) = self.ip else { return None };
        // Native global unicast only. Exclude transition mechanisms
        // (6to4 and Teredo), embedded IPv4, ULA and scoped addresses.
        let [first, second, ..] = ip.segments();
        if !self.host
            || self.port < 32768
            || first >> 13 != 1
            || first == 0x2002
            || (first == 0x2001 && second == 0)
        {
            return None;
        }
        Some(SocketAddrV6::new(ip, self.port, 0, 0))
    }

    fn tcp_endpoint(&self) -> Option<SocketAddrV4> {
        let IpAddr::V4(ip) = self.ip else { return None };
        // No STUN is required on a port-preserving router when the
        // existing opt-in permits sharing the public gateway address.
        let port = if self.gateway {
            self.port
        } else {
            self.base_port?
        };
        if port < 32768 {
            return None;
        }
        Some(SocketAddrV4::new(ip, port))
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
    let mapping: Option<Mapping> = if base_port.is_some() && port >= 2048 {
        envelope
            .get("dd_mapping1")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    } else {
        None
    };
    Some(Candidate {
        ip: address,
        port,
        host: kind == "host",
        mapped,
        base_port,
        tcp: envelope["dd_tcp1"] == true,
        tcp_ipv6: envelope["dd_tcp6"] == true,
        tcp_observed: envelope["dd_tcp1"] == true && envelope["dd_tcp2"] == true,
        gateway: foundation == "ddwan"
            && kind == "srflx"
            && matches!(address, IpAddr::V4(ip) if directlink_platform::network::public_v4(ip)),
        dual: mapping.as_ref().is_some_and(|m| m.variable) && envelope["dd_dual1"] == true,
        mapping,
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
    timing: Option<DirectClock>,
    // Supplemental predictions share the unreserved host budget.
    host_slots_used: usize,
    hints: mpsc::Receiver<campus::Announcement>,
    sent_hosts: Vec<SocketAddrV4>,
    waiting: Option<campus::Announcement>,
    predictions: VecDeque<String>,
    base: Option<String>,
    base_sent: bool,
    tcp: Option<tcp::Local>,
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
            host_slots_used: 0,
            hints: remote.hints.take().unwrap_or_else(|| mpsc::channel(2).1),
            sent_hosts: Vec::new(),
            waiting: None,
            predictions: VecDeque::new(),
            base: None,
            base_sent: false,
            tcp: if rtc.recovery {
                remote.local_tcp.take()
            } else {
                None
            },
        }
    }

    fn with_tcp(&mut self, json: String, entry: &Candidate) -> String {
        self.tcp
            .as_mut()
            .and_then(|local| match entry.tcp_host_v6() {
                Some(addr) => local.annotate_ipv6(&json, addr),
                None => local.annotate(&json, entry.tcp_endpoint()?),
            })
            .unwrap_or(json)
    }

    pub async fn next(&mut self) -> Message {
        loop {
            if self.remaining > 0 {
                if let Some(json) = self.predictions.pop_front() {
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
                let json = match parse_candidate(&json) {
                    Some(entry) if entry.gateway => self.with_tcp(json, &entry),
                    _ => json,
                };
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
                json = bound_slots(self.timing.as_ref()), if self.remaining > 0 => {
                    if let Ok(message) = signal(self.id, &json) {
                        self.remaining -= 1;
                        return message;
                    }
                    continue;
                }
                Some(json) = tcp::Local::notice(&mut self.tcp), if self.remaining > 0 => {
                    if let Ok(message) = signal(self.id, &json) {
                        self.remaining -= 1;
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
            if entry.host && self.host_slots_used >= LIMIT - RESERVED {
                continue;
            }
            self.host_slots_used += usize::from(entry.host);
            let json = announce_mapping(&json, &entry, self.timing.as_ref()).unwrap_or(json);
            let json = self.with_tcp(json, &entry);
            if let Ok(message) = signal(self.id, &json) {
                if let Some(host) = entry.local_v4() {
                    self.sent_hosts.push(host);
                    if let Some(clock) = &self.timing {
                        clock.announce_host(SocketAddr::V4(host));
                    }
                }
                let spare = (LIMIT - RESERVED).saturating_sub(self.host_slots_used.max(MIN_HOSTS));
                self.predictions = entry.predicted(self.timing.as_ref(), 1 + spare);
                self.host_slots_used += self.predictions.len().saturating_sub(1);
                // Some NATs translate only the STUN path. Announce at most
                // one existing local socket at its own verified public IP.
                // Never generate extra destinations from remote input.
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
    local_tcp: Option<tcp::Local>,
    peer_tcp: tcp::Peer,
    pub dial: Option<tcp::Dial>,
}

pub(super) fn channel(id: Uuid, initiator: bool) -> (Inbox, Remote) {
    let (timing, clock) = clock::channel(initiator);
    let (local_tcp, peer_tcp, dial) = tcp::channel();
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
            local_tcp: Some(local_tcp),
            peer_tcp,
            dial: Some(dial),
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
                    if let (Some(clock), Some(profile)) = (&rtc.direct_clock, &entry.mapping) {
                        clock.rendezvous.offer(
                            SocketAddr::new(entry.ip, entry.port),
                            profile.variable,
                            profile.salt,
                            entry.dual,
                        );
                    }
                    if entry.tcp_ipv6 && rtc.recovery {
                        if let Some(peer) = entry.tcp_host_v6() {
                            self.peer_tcp.offer_ipv6(peer);
                        }
                    }
                    if entry.tcp && rtc.recovery
                        && (!entry.gateway || self.campus.has_host_port(entry.port))
                    {
                        if let Some(peer) = entry.tcp_endpoint() {
                            self.peer_tcp.offer(peer, entry.tcp_observed);
                        }
                    }
                    self.ipv6 |= entry.ip.is_ipv6();
                    if entry.mapped {
                        self.mapped = true;
                        self.campus.mapped(entry.base_port);
                    } else if let Some(host) = entry.local_v4() {
                        self.campus.advertised_host(host);
                    }
                } else if json.starts_with(r#"{"dd_tcp_observed":"#) {
                    self.peer_tcp.observe(&json);
                } else if json.starts_with(r#"{"dd_bound1":"#) {
                    if let (Some(clock), Ok(bound)) = (&rtc.direct_clock, serde_json::from_str::<BoundSlots>(&json)) {
                        clock.rendezvous.accept(&bound.dd_bound1);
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
            host_slots_used: 0,
            hints: mpsc::channel(2).1,
            sent_hosts: Vec::new(),
            waiting: None,
            predictions: VecDeque::new(),
            base: None,
            base_sent: false,
            tcp: None,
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
            host_slots_used: 0,
            hints: mpsc::channel(2).1,
            sent_hosts: Vec::new(),
            waiting: None,
            predictions: VecDeque::new(),
            base: None,
            base_sent: false,
            tcp: None,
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
            host_slots_used: 0,
            hints: inbox,
            sent_hosts: Vec::new(),
            waiting: None,
            predictions: VecDeque::new(),
            base: None,
            base_sent: false,
            tcp: None,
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
    fn consistent_same_socket_mappings_cover_stride_skip_and_small_displacement() {
        for (ports, class, expected) in [
            ([5800, 5800, 5800], "preserved", vec![]),
            ([4000, 4000, 4000], "stable", vec![]),
            (
                [4000, 4003, 4006],
                "ascending",
                vec![4009, 4012, 4010, 4008],
            ),
            (
                [4006, 4004, 4002],
                "descending",
                vec![4000, 3998, 4001, 3999],
            ),
            (
                [4000, 4030, 4060],
                "ascending",
                vec![4090, 4120, 4091, 4089],
            ),
            (
                [4060, 4040, 4020],
                "descending",
                vec![4000, 3980, 4001, 3999],
            ),
            ([4000, 4001, 4002], "ascending", vec![4003, 4004]),
            ([5797, 5798, 5799], "ascending", vec![5801]),
            ([4000, 4010, 4019], "irregular", vec![]),
            ([4000, 4100, 4200], "irregular", vec![]),
            ([65533, 65534, 65535], "ascending", vec![]),
            ([2052, 2050, 2048], "descending", vec![]),
        ] {
            let timing = DirectClock::default();
            let samples = ports.map(|p| SocketAddr::from(([192, 0, 2, 1], p)));
            assert_eq!(timing.observe_mappings(5800, samples), class);
            assert_eq!(timing.predictions(samples[0], 5800), expected);
            assert!(timing.predictions(samples[0], 5801).is_empty());
            let json = format!(
                r#"{{"candidate":"candidate:1 1 udp 100 192.0.2.1 {} typ srflx raddr 0.0.0.0 rport 5800"}}"#,
                ports[0]
            );
            let entry = parse_candidate(&json).unwrap();
            assert_eq!(
                entry.predicted(Some(&timing), 1).len(),
                expected.len().min(1)
            );
            let extra = entry.predicted(Some(&timing), 4);
            assert_eq!(extra.len(), expected.len());
            for (json, port) in extra.iter().zip(expected) {
                let candidate = parse_candidate(json).unwrap();
                assert_eq!(candidate.port, port);
                assert_eq!(candidate.ip, samples[0].ip());
                assert!(!candidate.mapped);
            }
        }
        let timing = DirectClock::default();
        let mappings = [1, 2, 1].map(|x| SocketAddr::from(([192, 0, 2, x], 5800)));
        assert_eq!(timing.observe_mappings(5800, mappings), "multi-egress");
        assert!(timing.predictions(mappings[0], 5800).is_empty());
    }

    #[test]
    fn two_observers_require_consistent_samples_on_independent_sockets() {
        let servers = [1, 2].map(|i| SocketAddr::from(([192, 0, 2, i], 3478)));
        let mapped = |port| SocketAddr::from(([192, 0, 2, 30], port));
        let first = [4000, 4030].map(mapped);
        let next = [6200, 6230].map(mapped);
        let clock = DirectClock::default();
        assert_eq!(clock.observe_pair(5000, servers, first, true), "incomplete");
        assert!(clock.needs_profile());
        assert!(clock.predictions(first[0], 5000).is_empty());
        let mut targets = [servers[1], mapped(3478), servers[0]];
        clock.prioritize_observers(&mut targets);
        assert_eq!(&targets[..2], &servers);
        let swapped = [servers[1], servers[0]];
        let different = [7000, 7030].map(|port| SocketAddr::from(([192, 0, 2, 31], port)));
        for (base, sources, observed) in [
            (5000, servers, next),
            (5001, swapped, next),
            (5001, servers, different),
            (5001, [servers[0]; 2], next),
            (5001, servers, [mapped(1024), next[1]]),
        ] {
            assert_eq!(
                clock.observe_pair(base, sources, observed, true),
                "incomplete"
            );
            assert!(clock.needs_profile());
        }
        assert_eq!(clock.observe_pair(5001, servers, next, true), "ascending");
        assert_eq!(clock.predictions(next[0], 5001), [6290, 6320, 6291, 6289]);
        assert!(clock.predictions(first[0], 5000).is_empty());
        assert!(clock.mapping_offer(next[0], 5001).is_none());
    }

    #[test]
    fn partial_bindings_only_offer_matching_behaviors() {
        let servers = [1, 2].map(|i| SocketAddr::from(([192, 0, 2, i], 3478)));
        let mapped = |port| SocketAddr::from(([192, 0, 2, 30], port));
        for (first, second, offer, expected) in [
            ([4000, 4000], [6000, 6000], Some(false), vec![]),
            ([4000, 4900], [6000, 4100], Some(true), vec![]),
            ([4000, 4000], [6000, 7200], None, vec![]),
            ([4000, 4900], [6000, 6000], None, vec![]),
            ([4000, 4900], [4000, 4900], None, vec![]),
            ([4000, 4003], [6000, 6002], None, vec![]),
            (
                [4000, 3997],
                [6000, 5997],
                None,
                vec![5994, 5991, 5995, 5993],
            ),
        ] {
            let clock = DirectClock::default();
            clock.observe_pair(5000, servers, first.map(mapped), false);
            assert!(clock.mapping_offer(mapped(first[0]), 5000).is_none());
            clock.observe_pair(5001, servers, second.map(mapped), false);
            assert_eq!(
                clock
                    .mapping_offer(mapped(second[0]), 5001)
                    .map(|info| info.0),
                offer
            );
            assert_eq!(clock.predictions(mapped(second[0]), 5001), expected);
        }
        let clock = DirectClock::default();
        clock.observe_pair(5000, servers, [4000, 4800].map(mapped), true);
        assert_eq!(
            clock.observe_mappings(5001, [6000, 6003, 6006].map(mapped)),
            "ascending"
        );
        assert_eq!(clock.predictions(mapped(6000), 5001)[0], 6009);
    }

    #[test]
    fn only_a_profiled_public_socket_can_offer_reciprocal_candidates() {
        let json = r#"{"candidate":"candidate:1 1 udp 100 192.0.2.1 4000 typ srflx raddr 0.0.0.0 rport 5800"}"#;
        for (ports, eligible) in [
            ([4000, 4000, 4000], Some(false)),
            ([4000, 5000, 30000], Some(true)),
            ([4000, 4003, 4006], None),
            ([4000, 4010, 4019], None),
            ([4000, 5000, 4000], None),
            ([4000, 5000, 2000], None),
        ] {
            let timing = DirectClock::default();
            let samples = ports.map(|port| SocketAddr::from(([192, 0, 2, 1], port)));
            timing.observe_mappings(5800, samples);
            let mut entry = parse_candidate(json).unwrap();
            let offer = announce_mapping(json, &entry, Some(&timing));
            assert_eq!(offer.is_some(), eligible.is_some());
            if let Some(extra) = offer {
                assert_eq!(candidate(&extra), Some(true));
                assert_eq!(
                    parse_candidate(&extra).unwrap().mapping.map(|p| p.variable),
                    eligible
                );
                assert!(extra.len() < ENTRY_SIZE);
            }
            entry.base_port = Some(5801);
            assert!(announce_mapping(json, &entry, Some(&timing)).is_none());
            entry.base_port = Some(5800);
            entry.port += 1;
            assert!(announce_mapping(json, &entry, Some(&timing)).is_none());
        }
        for ip in ["10.0.0.1", "100.64.1.1", "192.168.0.1"] {
            assert!(parse_candidate(&json.replace("192.0.2.1", ip))
                .unwrap()
                .base_port
                .is_none());
        }
    }

    #[test]
    fn ipv6_tcp_reuses_one_signaled_global_host_and_high_port() {
        let json =
            r#"{"candidate":"candidate:1 1 udp 10 2001:db8::2 41000 typ host","dd_tcp6":true}"#;
        let entry = parse_candidate(json).unwrap();
        assert!(entry.tcp_ipv6);
        assert_eq!(
            entry.tcp_host_v6(),
            Some("[2001:db8::2]:41000".parse().unwrap())
        );
        assert!(entry.tcp_endpoint().is_none());
        for invalid in [
            json.replace("41000", "20001"),
            json.replace("host", "srflx"),
            json.replace("2001:db8::2", "fd00::2"),
            json.replace("2001:db8::2", "2001::2"),
            json.replace("2001:db8::2", "2002:c000:0201::2"),
            json.replace("2001:db8::2", "64:ff9b::c000:201"),
            json.replace("2001:db8::2", "192.0.2.2"),
        ] {
            assert!(parse_candidate(&invalid).unwrap().tcp_host_v6().is_none());
        }
    }

    #[test]
    fn only_observed_public_mappings_can_negotiate_dual_and_tcp_trials() {
        let mut offer = serde_json::json!({
            "candidate": "candidate:1 1 udp 10 192.0.2.1 4000 typ srflx raddr 0.0.0.0 rport 42000",
            "dd_mapping1": {"variable": true, "salt": vec![3; 16]},
            "dd_dual1": true, "dd_tcp1": true
        });
        let json = offer.to_string();
        let entry = parse_candidate(&json).unwrap();
        assert!(entry.dual && entry.tcp && !entry.tcp_observed);
        let mut updated = offer.clone();
        updated["dd_tcp2"] = true.into();
        assert!(parse_candidate(&updated.to_string()).unwrap().tcp_observed);
        updated["dd_tcp1"] = false.into();
        assert!(!parse_candidate(&updated.to_string()).unwrap().tcp_observed);
        assert_eq!(entry.tcp_endpoint().unwrap().port(), 42000);
        for ineligible in [
            json.replace("192.0.2.1", "10.0.0.1"),
            json.replace("srflx", "host"),
            json.replace("candidate:1", "candidate:ddlease"),
            json.replace("42000", "22"),
        ] {
            let entry = parse_candidate(&ineligible).unwrap();
            assert!(entry.tcp_endpoint().is_none());
            assert!(!entry.dual);
        }
        assert!(parse_candidate(&json.replace("42000", "20000"))
            .unwrap()
            .tcp_endpoint()
            .is_none());
        let gateway = parse_candidate(&json.replace("candidate:1", "candidate:ddwan")).unwrap();
        assert_eq!(gateway.tcp_endpoint(), None);
        let gateway = parse_candidate(
            &json
                .replace("candidate:1", "candidate:ddwan")
                .replace("4000 typ", "42000 typ"),
        )
        .unwrap();
        assert!(gateway.gateway && !gateway.mapped && !gateway.dual);
        assert_eq!(gateway.tcp_endpoint().unwrap().port(), 42000);
        offer.as_object_mut().unwrap().remove("dd_dual1");
        assert!(!parse_candidate(&offer.to_string()).unwrap().dual);
    }

    #[test]
    fn variable_ports_require_evidence_before_increasing_the_budget() {
        let public = |port| SocketAddr::from(([192, 0, 2, 1], port));
        for (ports, expected) in [
            ([39012, 39039, 39017, 39033, 39080], ("compact", 448)),
            ([39012, 39039, 39017, 39782, 39801], ("compact", 960)),
            ([39012, 39039, 39017, 52033, 52080], ("segmented", 448)),
            ([39012, 39039, 39017, 39033, 52080], ("wide", 48)),
            ([44599, 5700, 61234, 20004, 42018], ("wide", 48)),
        ] {
            let clock = DirectClock::default();
            clock.observe_mappings(5400, [ports[0], ports[1], ports[2]].map(public));
            clock.record(false, public(ports[3]));
            clock.record(false, public(ports[4]));
            clock.record(true, SocketAddr::from(([192, 0, 2, 2], ports[3])));
            clock.record(true, public(ports[4]));
            assert_eq!(clock.mapping_pool(), ("unknown", 128));
            clock.record(true, public(ports[3]));
            assert_eq!(clock.mapping_pool(), expected);
        }
    }

    #[test]
    fn preferred_source_and_independent_ipv6_routes_survive_crowded_host_budget() {
        let clock = DirectClock::default();
        let mut ips = [
            "10.0.0.2",
            "2001:db8:3::1",
            "2001:db8:3::2",
            "2001:db8:3::3",
            "2001:db8:4::1",
            "192.0.2.2",
            "2001:db8:5::1",
        ]
        .map(|a| a.parse::<IpAddr>().unwrap());
        let original = ips;
        clock.order_interfaces(&mut ips, Some(original[5]), Some(original[3]));
        assert_eq!(
            &ips[..4],
            &[original[5], original[3], original[4], original[6]]
        );
        clock.order_interfaces(&mut ips, None, Some("2001:db8:6::1".parse().unwrap()));
        assert!(ips.iter().all(|a| original.contains(a)));
    }

    #[test]
    fn mapping_annotations_require_a_public_mapping_and_a_valid_version() {
        let value = serde_json::json!({
            "candidate": "candidate:1 1 udp 10 192.0.2.1 4000 typ srflx raddr 0.0.0.0 rport 4200",
            "dd_mapping1": {"variable": true, "salt": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}
        });
        let json = value.to_string();
        assert!(parse_candidate(&json).unwrap().mapping.is_some());
        for invalid in [
            json.replace("192.0.2.1", "10.0.0.1"),
            json.replace("dd_mapping1", "dd_mapping2"),
            json.replace("4000", "1024"),
            json.replace("srflx", "host"),
            json.replace("candidate:1", "candidate:ddnext"),
            json.replace("4200", "80"),
            json.replace("14,15]", "14]"),
        ] {
            assert!(parse_candidate(&invalid).unwrap().mapping.is_none());
        }
    }

    #[test]
    fn late_lower_ports_do_not_renumber_coordinated_checks() {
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
