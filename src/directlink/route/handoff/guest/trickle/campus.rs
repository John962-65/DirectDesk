//! Supplemental ICE candidates from a read-only, on-link router lookup.
//! The authenticated ID stream carries two optional messages. A peer only
//! receives a private WAN address after both sides advertise matching /16s.
//! The prefix is a routing hint. ICE integrity and desktop identity are still
//! checked on every new path.

use directlink_platform::network::{public_v4, Network};
use hbb_common::{
    config::{Config, LocalConfig},
    tokio::{
        self,
        sync::mpsc,
        time::{sleep, timeout},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    future::{pending, Future},
    net::{Ipv4Addr, SocketAddrV4},
    pin::Pin,
    time::Duration,
};

const OPTION: &str = "enable-directdesk-id-campus";
const MAX_PORTS: usize = 2;
type Router = (Ipv4Addr, Ipv4Addr, Network);
type Lookup = Pin<Box<dyn Future<Output = Option<Router>> + Send>>;

fn eligible(ip: Ipv4Addr, network: &Network) -> bool {
    let [a, b, _, d] = ip.octets();
    (ip.is_private() || (a == 100 && (64..=127).contains(&b)))
        && !matches!(d, 0 | 255)
        && !network.links.iter().any(|(_, net)| net.contains(&ip))
}

async fn discover() -> Option<Router> {
    // Fast direct routes avoid IGD entirely. A slow or missing IGD never
    // blocks the independent ICE candidates or the user's relay.
    sleep(Duration::from_millis(180)).await;
    let router = timeout(
        Duration::from_secs(4),
        tokio::task::spawn_blocking(|| {
            if LocalConfig::get_option_from_file(OPTION) == "N"
                || !Config::get_bool_option("enable-lan-discovery")
                || !super::super::enabled()
            {
                return None;
            }
            directlink_core::id_router_address()
        }),
    )
    .await
    .ok()?
    .ok()??;
    if public_v4(router.0) {
        // Never disclose a physical public address using LAN consent alone.
        #[cfg(any(windows, target_os = "linux"))]
        if LocalConfig::get_option_from_file("allow-directdesk-id-uplink") == "Y"
            && super::super::enabled()
            && crate::directlink::proxy::ice_uplink().await.is_some()
        {
            return Some(router);
        }
        return None;
    }
    Some(router)
}

#[derive(Serialize, Deserialize)]
enum Hint {
    #[serde(rename = "dd-campus-prefix")]
    Prefix([u8; 2]),
    #[serde(rename = "dd-campus-ip")]
    Address {
        wan: Ipv4Addr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_port: Option<u16>,
    },
}

// The LAN address stays local. The wire hint can only reference a port
// that was already signaled on the gateway-facing ICE host candidate.
pub(super) enum Announcement {
    Prefix([u8; 2]),
    Router { wan: Ipv4Addr, lan: Ipv4Addr },
}

impl Announcement {
    pub(super) fn encode(&self, sent: &[SocketAddrV4]) -> Option<String> {
        let hint = match self {
            Self::Prefix(scope) => Hint::Prefix(*scope),
            Self::Router { wan, lan } => {
                let host_port = sent.iter().find(|a| a.ip() == lan).map(SocketAddrV4::port);
                if public_v4(*wan) {
                    // A port-preserving router may work without STUN. Use an
                    // ordinary ICE candidate so existing guests can check it.
                    return Some(router_candidate("ddwan", *wan, host_port?));
                }
                Hint::Address {
                    wan: *wan,
                    host_port,
                }
            }
        };
        serde_json::to_string(&hint).ok()
    }
}

fn router_candidate(foundation: &str, ip: Ipv4Addr, port: u16) -> String {
    serde_json::json!({
        "candidate":format!("candidate:{foundation} 1 udp 16777215 {ip} {port} typ srflx raddr 0.0.0.0 rport {port}"),
        "sdpMid":"0", "sdpMLineIndex":0
    }).to_string()
}

fn prefix(ip: Ipv4Addr) -> [u8; 2] {
    let [a, b, ..] = ip.octets();
    [a, b]
}

// On a second layer of NAT, the external mapper can rewrite the public
// port even if the first router preserves the socket's port. Use only the
// base port (rport) of a peer's already advertised UDP srflx candidate.
// This fallback also works when host candidates have been suppressed.
fn base_port(candidate: &str) -> Option<u16> {
    let fields: Vec<_> = candidate.split_ascii_whitespace().collect();
    let ip: Ipv4Addr = fields.get(4)?.parse().ok()?;
    let port: u16 = fields.get(5)?.parse().ok()?;
    let related = fields.get(8..)?.chunks_exact(2).find(|p| p[0] == "rport")?[1]
        .parse::<u16>()
        .ok()?;
    (public_v4(ip) && port >= 1024 && related >= 2048 && fields[7] == "srflx").then_some(related)
}

pub(super) struct Routes {
    tx: mpsc::Sender<Announcement>,
    host_ports: Vec<u16>,
    host_port: Option<u16>,
    lookup: Lookup,
    local: Option<Router>,
    scope: Option<[u8; 2]>,
    peer: Option<Ipv4Addr>,
    disclosed: bool,
    ports: Vec<u16>,
    submitted: usize,
}

impl Routes {
    pub(super) fn new(tx: mpsc::Sender<Announcement>) -> Self {
        Self {
            tx,
            host_ports: Vec::new(),
            host_port: None,
            lookup: Box::pin(discover()),
            local: None,
            scope: None,
            peer: None,
            disclosed: false,
            ports: Vec::new(),
            submitted: 0,
        }
    }

    pub(super) async fn resolve(&mut self) {
        let result = (&mut self.lookup).await;
        self.lookup = Box::pin(pending());
        if let Some((ip, lan, net)) = result {
            if public_v4(ip) && !net.links.iter().any(|(_, n)| n.contains(&ip)) {
                let _ = self.tx.try_send(Announcement::Router { wan: ip, lan });
            } else if eligible(ip, &net) {
                self.local = Some((ip, lan, net));
                let _ = self.tx.try_send(Announcement::Prefix(prefix(ip)));
                self.confirm();
            }
        }
    }

    fn confirm(&mut self) {
        if let Some((wan, lan, _)) = self.local.as_ref() {
            if !self.disclosed && self.scope == Some(prefix(*wan)) {
                self.disclosed = self
                    .tx
                    .try_send(Announcement::Router {
                        wan: *wan,
                        lan: *lan,
                    })
                    .is_ok();
            }
        }
    }

    pub(super) fn advertised_host(&mut self, endpoint: SocketAddrV4) {
        self.host_ports.push(endpoint.port());
    }

    pub(super) fn hint(&mut self, json: &str) {
        match serde_json::from_str(json) {
            Ok(Hint::Prefix(scope)) if self.scope.is_none() => {
                self.scope = Some(scope);
                self.confirm();
            }
            Ok(Hint::Address { wan, host_port }) if self.disclosed && self.peer.is_none() => {
                if let Some((own, _, net)) = self.local.as_ref() {
                    if wan != *own && prefix(wan) == prefix(*own) && eligible(wan, net) {
                        self.peer = Some(wan);
                        self.host_port = host_port.filter(|p| self.host_ports.contains(p));
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn mapped(&mut self, json: &str) {
        if self.ports.len() >= MAX_PORTS {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
            return;
        };
        if let Some(port) = value["candidate"].as_str().and_then(base_port) {
            if !self.ports.contains(&port) {
                self.ports.push(port);
            }
        }
    }

    pub(super) fn next(&mut self) -> Option<String> {
        let ip = self.peer?;
        // A gateway-facing host socket can work even with no STUN replies.
        let port = if let Some(port) = self.host_port.take() {
            port
        } else {
            let port = *self.ports.get(self.submitted)?;
            self.submitted += 1;
            port
        };
        // This is only another remote address. The original UDP socket
        // remains responsible for STUN, ICE checks and the DTLS handshake.
        Some(router_candidate("7", ip, port))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LAN: Ipv4Addr = Ipv4Addr::new(10, 23, 3, 8);
    const CANDIDATE: &str = r#"{"candidate":"candidate:1 1 udp 123 192.0.2.1 17000 typ srflx raddr 0.0.0.0 rport 17000"}"#;

    #[test]
    fn public_hint_can_only_reuse_an_announced_gateway_socket() {
        let router = Announcement::Router {
            wan: Ipv4Addr::new(192, 0, 2, 42),
            lan: LAN,
        };
        assert!(router.encode(&[]).is_none());
        assert!(router
            .encode(&["10.23.3.9:45678".parse().unwrap()])
            .is_none());
        let json = router.encode(&[SocketAddrV4::new(LAN, 48000)]).unwrap();
        assert!(json.contains("192.0.2.42 48000 typ srflx"));
        assert!(!json.contains(&LAN.to_string()));
        assert_eq!(super::super::candidate(&json), Some(false));
        assert!(super::super::parse_candidate(&json)
            .unwrap()
            .local_v4()
            .is_none());
    }

    #[tokio::test]
    async fn router_alias_never_reflects_onto_a_connected_subnet() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut routes = Routes::new(tx);
        let mut net = Network::default();
        net.links.push((1, "192.0.2.9/24".parse().unwrap()));
        routes.lookup = Box::pin(async move { Some((Ipv4Addr::new(192, 0, 2, 12), LAN, net)) });
        routes.resolve().await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn scope_first_and_mapping_first_converge_without_duplicate_or_arbitrary_ports() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut routes = Routes::new(tx);
        let mut net = Network::default();
        net.links.push((1, "10.23.3.8/24".parse().unwrap()));
        routes.lookup = Box::pin(async move { Some((Ipv4Addr::new(10, 23, 5, 7), LAN, net)) });
        routes.hint(r#"{"dd-campus-prefix":[10,23]}"#);
        routes.hint(r#"{"dd-campus-ip":{"wan":"10.23.8.8"}}"#);
        routes.mapped(&CANDIDATE.replace("rport 17000", "rport 22"));
        assert!(routes.ports.is_empty());
        routes.mapped(CANDIDATE);
        routes.mapped(CANDIDATE);
        assert!(routes.next().is_none());
        routes.resolve().await;
        assert!(rx.try_recv().is_ok() && rx.try_recv().is_ok());
        for ip in [
            "10.23.5.7",
            "10.23.3.9",
            "10.24.6.8",
            "127.0.0.1",
            "192.0.2.2",
            "10.23.2.255",
        ] {
            routes.hint(&serde_json::json!({"dd-campus-ip":{"wan":ip}}).to_string());
            assert!(routes.next().is_none());
        }
        routes.hint(r#"{"dd-campus-ip":{"wan":"10.23.8.8","host_port":29999}}"#);
        assert!(routes.next().unwrap().contains("10.23.8.8 17000 typ srflx"));
        assert!(routes.next().is_none());
        routes.mapped(&CANDIDATE.replace("17000", "18000"));
        routes.mapped(&CANDIDATE.replace("17000", "19000"));
        assert!(routes.next().unwrap().contains(" 18000 "));
        assert!(routes.next().is_none());
    }
    #[tokio::test]
    async fn only_an_already_signaled_gateway_socket_can_work_without_stun() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut routes = Routes::new(tx);
        routes.lookup =
            Box::pin(async { Some((Ipv4Addr::new(10, 23, 5, 7), LAN, Network::default())) });
        routes.resolve().await;
        routes.hint(r#"{"dd-campus-prefix":[10,23]}"#);
        let _ = rx.try_recv().unwrap();
        let announce = rx.try_recv().unwrap();
        assert!(!announce.encode(&[]).unwrap().contains("host_port"));
        let socket = super::super::parse_candidate(
            r#"{"candidate":"candidate:1 1 udp 50 10.23.3.8 35002 typ host"}"#,
        )
        .unwrap()
        .local_v4()
        .unwrap();
        let hint = announce.encode(&[socket]).unwrap();
        assert!(!hint.contains("10.23.3.8"));
        routes.advertised_host(socket);
        routes.hint(&hint.replace("10.23.5.7", "10.23.4.9"));
        assert!(routes.next().unwrap().contains("10.23.4.9 35002 typ srflx"));
        assert!(routes.next().is_none());
    }

    #[test]
    fn outer_nat_rewrite_preserves_inner_candidate_and_filters_invalid_ports() {
        let v = serde_json::from_str::<serde_json::Value>(CANDIDATE).unwrap();
        let s = v["candidate"].as_str().unwrap();
        assert_eq!(
            base_port(&s.replace("rport 17000", "rport 24567")),
            Some(24567)
        );
        for invalid in [
            s.replace("192.0.2.1", "10.23.1.2"),
            s.replace("srflx", "host"),
            s.replace("rport 17000", "rport 22"),
            s.replace("rport 17000", "rport 65536"),
            s.replace("rport 17000", ""),
        ] {
            assert_eq!(base_port(&invalid), None);
        }
    }

    #[tokio::test]
    async fn mismatched_scope_never_receives_wan_address() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut routes = Routes::new(tx);
        routes.lookup =
            Box::pin(async { Some((Ipv4Addr::new(100, 95, 5, 7), LAN, Network::default())) });
        routes.resolve().await;
        assert!(rx.try_recv().is_ok());
        routes.hint(r#"{"dd-campus-prefix":[100,96]}"#);
        routes.hint(r#"{"dd-campus-prefix":[100,95]}"#);
        assert!(rx.try_recv().is_err());
        assert!(!routes.disclosed);
    }
}
