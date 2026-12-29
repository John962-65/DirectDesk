//! Outbound simultaneous opens for an authenticated guest trial.
//! One advertised global IPv6 host may precede the IPv4 base port.
//! When the directory observes translation, the peers can retry IPv4
//! once on the original public IP. No attempt creates a listener.
use hbb_common::{
    config::Config,
    log,
    rendezvous_proto::{rendezvous_message, RendezvousMessage, TestNatRequest},
    sodiumoxide::crypto::auth,
    tokio::{
        self,
        io::{AsyncReadExt, AsyncWriteExt},
        net::{lookup_host, TcpSocket, TcpStream},
        sync::oneshot,
        time::{sleep, sleep_until, timeout},
    },
    webrtc::DirectClock,
    ResultType, Stream,
};
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    time::{Duration, Instant},
};
use uuid::Uuid;

type Bound = (TcpSocket, Ipv4Addr);

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
struct Observation {
    port: u16,
    translated: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Notice {
    dd_tcp_observed: Observation,
}

pub(super) struct Local {
    ipv6: Option<oneshot::Sender<TcpSocket>>,
    offer: Option<oneshot::Sender<Bound>>,
    notice: Option<oneshot::Receiver<Observation>>,
}
pub(super) struct Peer {
    ipv6: Option<oneshot::Sender<SocketAddrV6>>,
    offer: Option<oneshot::Sender<(SocketAddrV4, bool)>>,
    notice: Option<oneshot::Sender<Observation>>,
}
pub(super) struct Dial {
    local_v6: oneshot::Receiver<TcpSocket>,
    peer_v6: oneshot::Receiver<SocketAddrV6>,
    local: oneshot::Receiver<Bound>,
    peer: oneshot::Receiver<(SocketAddrV4, bool)>,
    outgoing: oneshot::Sender<Observation>,
    incoming: oneshot::Receiver<Observation>,
}

pub(super) fn channel() -> (Local, Peer, Dial) {
    let (offer_v6, local_v6) = oneshot::channel();
    let (incoming_v6, peer_v6) = oneshot::channel();
    let (offer, local) = oneshot::channel();
    let (incoming, peer) = oneshot::channel();
    let (outgoing, notice) = oneshot::channel();
    let (remote, observed) = oneshot::channel();
    (
        Local {
            ipv6: Some(offer_v6),
            offer: Some(offer),
            notice: Some(notice),
        },
        Peer {
            ipv6: Some(incoming_v6),
            offer: Some(incoming),
            notice: Some(remote),
        },
        Dial {
            local_v6,
            peer_v6,
            local,
            peer,
            outgoing,
            incoming: observed,
        },
    )
}

fn allowed() -> bool {
    super::enabled() && crate::get_tcp_punch_enabled()
}

impl Local {
    pub fn annotate_ipv6(&mut self, json: &str, endpoint: SocketAddrV6) -> Option<String> {
        self.ipv6.as_ref()?;
        if !allowed() {
            return None;
        }
        let socket = TcpSocket::new_v6().ok()?;
        socket.bind(endpoint.into()).ok()?;
        let mut value = serde_json::from_str::<serde_json::Value>(json).ok()?;
        value["dd_tcp6"] = true.into();
        let body = value.to_string();
        if body.len() > super::trickle::ENTRY_SIZE {
            return None;
        }
        self.ipv6.take()?.send(socket).ok()?;
        Some(body)
    }

    pub fn annotate(&mut self, json: &str, endpoint: SocketAddrV4) -> Option<String> {
        self.offer.as_ref()?;
        if !allowed() {
            return None;
        }
        let socket = TcpSocket::new_v4().ok()?;
        socket
            .bind((Ipv4Addr::UNSPECIFIED, endpoint.port()).into())
            .ok()?;
        let mut value = serde_json::from_str::<serde_json::Value>(json).ok()?;
        value["dd_tcp1"] = true.into();
        value["dd_tcp2"] = true.into();
        let body = value.to_string();
        if body.len() > super::trickle::ENTRY_SIZE {
            return None;
        }
        self.offer.take()?.send((socket, *endpoint.ip())).ok()?;
        Some(body)
    }

    // A losing select must keep the receiver available on the next poll.
    pub async fn notice(local: &mut Option<Self>) -> Option<String> {
        let rx = &mut local.as_mut()?.notice;
        let observed = rx.as_mut()?.await;
        *rx = None;
        let dd_tcp_observed = observed.ok()?;
        serde_json::to_string(&Notice { dd_tcp_observed }).ok()
    }
}

impl Peer {
    pub fn offer_ipv6(&mut self, peer: SocketAddrV6) {
        if let Some(tx) = self.ipv6.take() {
            let _ = tx.send(peer);
        }
    }

    pub fn offer(&mut self, peer: SocketAddrV4, observed: bool) {
        if let Some(tx) = self.offer.take() {
            if !observed {
                self.notice = None;
            }
            let _ = tx.send((peer, observed));
        }
    }

    pub fn observe(&mut self, json: &str) {
        if self.offer.is_some() || json.len() > 96 {
            return;
        }
        if let Ok(Notice { dd_tcp_observed }) = serde_json::from_str(json) {
            if dd_tcp_observed.port >= 32768 {
                if let Some(tx) = self.notice.take() {
                    let _ = tx.send(dd_tcp_observed);
                }
            }
        }
    }
}

// Resolve the locally configured directory once. The peer can neither
// supply an observer nor replace the IP on its original ICE candidate.
async fn observer_address(server: &str) -> Option<SocketAddrV4> {
    let SocketAddr::V4(mut address) = lookup_host(server).await.ok()?.find(SocketAddr::is_ipv4)?
    else {
        return None;
    };
    if address.port() < 2 || !directlink_platform::network::public_v4(*address.ip()) {
        return None;
    }
    address.set_port(address.port() - 1);
    Some(address)
}

// Both sockets are outbound and share the source tuple. On BSD platforms
// SO_REUSEPORT is also needed for a second bind to that tuple.
fn reuse_socket(local: SocketAddr) -> Option<TcpSocket> {
    let socket = TcpSocket::new_v4().ok()?;
    #[cfg(target_os = "macos")]
    socket.set_reuseport(true).ok()?;
    socket.set_reuseaddr(true).ok()?;
    socket.bind(local).ok()?;
    Some(socket)
}

async fn observe(address: SocketAddrV4) -> Option<(TcpSocket, Observation, Stream)> {
    for _ in 0..2 {
        let probe = reuse_socket((Ipv4Addr::UNSPECIFIED, 0).into())?;
        let stream = probe.connect(address.into()).await.ok()?;
        let local = stream.local_addr().ok()?;
        let mut observer = Stream::from(stream, local);
        observer.set_max_packet_length(4096);
        let mut request = RendezvousMessage::new();
        request.set_test_nat_request(TestNatRequest::default());
        observer.send(&request).await.ok()?;
        let response = crate::common::get_next_nonkeyexchange_msg(&mut observer, Some(900)).await?;
        let rendezvous_message::Union::TestNatResponse(response) = response.union? else {
            return None;
        };
        let port = u16::try_from(response.port).ok()?;
        if port == 0 {
            return None;
        }
        if port < 32768 {
            // A NAT can allocate both low and high external ports. Allow
            // one new local source, never advertise a low destination.
            continue;
        }
        let socket = reuse_socket(local)?;
        let mapping = Observation {
            port,
            translated: port != local.port(),
        };
        return Some((socket, mapping, observer));
    }
    None
}

async fn connect_at(socket: TcpSocket, peer: SocketAddr, at: Instant) -> Option<TcpStream> {
    if Instant::now() > at + Duration::from_millis(200) {
        return None;
    }
    sleep_until(at.into()).await;
    if !allowed() {
        return None;
    }
    let socket = timeout(Duration::from_millis(2600), socket.connect(peer))
        .await
        .ok()?
        .ok()?;
    socket.set_nodelay(true).ok()?;
    Some(socket)
}

impl Dial {
    pub async fn race(
        self,
        clock: Option<DirectClock>,
        session: Uuid,
        trial: Uuid,
        viewer: bool,
        ice: impl Future<Output = ResultType<()>>,
    ) -> ResultType<Option<Stream>> {
        let open = async {
            let socket = self.open(clock?).await?;
            allowed().then_some(socket)
        };
        let Some(socket) = choose(ice, open, session, trial, viewer).await? else {
            return Ok(None);
        };
        hbb_common::anyhow::ensure!(allowed(), "TCP trial disabled");
        let addr = socket.local_addr()?;
        let mut stream = Stream::from(socket, addr);
        stream.set_max_packet_length(65536);
        log::info!("DirectDesk TCP simultaneous open verified");
        Ok(Some(stream))
    }

    async fn open(self, clock: DirectClock) -> Option<TcpStream> {
        // Use the same relative clock as staggered UDP checks. Wait for
        // fast paths to finish, including a router lease on a local IGD.
        let until = Instant::now() + Duration::from_millis(1900);
        let epoch = loop {
            if let Some(&epoch) = clock.epoch.get() {
                break epoch;
            }
            if Instant::now() >= until {
                return None;
            }
            sleep(Duration::from_millis(25)).await;
        };
        // The IPv6 slot uses exactly one global host pair. Finish it
        // before IPv4 to avoid selecting different simultaneous opens.
        let v6_at = epoch + Duration::from_millis(650);
        let v6_pair = async {
            let socket = self.local_v6.await.ok()?;
            let peer = self.peer_v6.await.ok()?;
            if socket.local_addr().ok()?.ip() == *peer.ip() {
                return None;
            }
            Some((socket, peer))
        };
        if let Ok(Some((socket, peer))) = tokio::time::timeout_at(v6_at.into(), v6_pair).await {
            let until = epoch + Duration::from_millis(1550);
            let attempt = connect_at(socket, peer.into(), v6_at);
            if let Ok(Some(stream)) = tokio::time::timeout_at(until.into(), attempt).await {
                return Some(stream);
            }
        }

        let (socket, ip) = self.local.await.ok()?;
        let (peer, supported) = self.peer.await.ok()?;
        if *peer.ip() == ip {
            return None;
        }
        if !supported {
            // Keep the original epoch for dd_tcp1 peers.
            return connect_at(socket, peer.into(), epoch + Duration::from_millis(2550)).await;
        }

        let primary = epoch + Duration::from_millis(1650);
        let fallback = epoch + Duration::from_millis(3350);
        let prepare = async {
            sleep_until((epoch + Duration::from_millis(850)).into()).await;
            if !allowed() {
                return None;
            }
            let observe_local = async {
                let address = observer_address(&Config::get_rendezvous_server()).await?;
                observe(address).await
            };
            let (socket, local, observer) = timeout(Duration::from_millis(1800), observe_local)
                .await
                .ok()??;
            self.outgoing.send(local).ok()?;
            let remote = self.incoming.await.ok()?;
            if !remote.translated && !local.translated {
                return None;
            }
            let target = SocketAddrV4::new(*peer.ip(), remote.port);
            Some((socket, target, observer))
        };
        // Resolve and exchange the observed ports while the first dial
        // runs. Only a complete pair can shorten its retransmission window.
        let second = async {
            let pair = tokio::time::timeout_at(fallback.into(), prepare)
                .await
                .ok()??;
            sleep_until(fallback.into()).await;
            Some(pair)
        };
        let (socket, target, _observer) = {
            let first = connect_at(socket, peer.into(), primary);
            tokio::pin!(first, second);
            tokio::select! {
                biased;
                result = &mut first => {
                    if result.is_some() {
                        return result;
                    }
                    second.await?
                }
                candidate = &mut second => match candidate {
                    Some(pair) => pair,
                    None => return first.await,
                }
            }
        };
        connect_at(socket, target.into(), fallback).await
    }
}

const HOST: &[u8] = b"DirectDesk simultaneous TCP v1 server";
const VIEWER: &[u8] = b"DirectDesk simultaneous TCP v1 viewer";
const PROOF_TIMEOUT: Duration = Duration::from_millis(900);

async fn verify(socket: &mut TcpStream, role: &[u8], key: &auth::Key) -> Option<()> {
    let mut tag = [0; auth::TAGBYTES];
    socket.read_exact(&mut tag).await.ok()?;
    auth::verify(&auth::Tag(tag), role, key).then_some(())
}

// Only the original encrypted desktop knows the two random trial nonces.
// The host offers TCP first. Once it writes its proof it must wait for
// the viewer's decision, even if its own ICE stream becomes ready. The
// viewer may still choose ICE by closing TCP before replying. Thus both
// endpoints select the same stream on a near-simultaneous completion.
async fn choose(
    ice: impl Future<Output = ResultType<()>>,
    open: impl Future<Output = Option<TcpStream>>,
    session: Uuid,
    trial: Uuid,
    viewer: bool,
) -> ResultType<Option<TcpStream>> {
    let mut key = auth::Key([0; auth::KEYBYTES]);
    key.0[..16].copy_from_slice(session.as_bytes());
    key.0[16..].copy_from_slice(trial.as_bytes());
    let offer = async {
        let mut socket = open.await?;
        if viewer {
            timeout(PROOF_TIMEOUT, verify(&mut socket, HOST, &key))
                .await
                .ok()??;
        }
        Some(socket)
    };
    tokio::pin!(ice);
    let socket = tokio::select! {
        biased;
        result = &mut ice => return result.map(|()| None),
        socket = offer => socket,
    };
    if let Some(mut socket) = socket {
        let confirm = async {
            let proof = auth::authenticate(if viewer { VIEWER } else { HOST }, &key);
            socket.write_all(proof.as_ref()).await.ok()?;
            if !viewer {
                verify(&mut socket, VIEWER, &key).await?;
            }
            Some(())
        };
        if let Ok(Some(())) = timeout(PROOF_TIMEOUT, confirm).await {
            return Ok(Some(socket));
        }
    }
    ice.await.map(|()| None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio::net::TcpListener;
    use std::future::{pending, ready};

    #[tokio::test]
    async fn observation_is_scoped_to_the_local_public_directory() {
        assert_eq!(
            observer_address("192.0.2.1:21116").await,
            Some("192.0.2.1:21115".parse().unwrap())
        );
        for invalid in [
            "127.0.0.1:21116",
            "10.0.0.2:21116",
            "100.64.0.2:21116",
            "192.0.2.1:0",
            "192.0.2.1:1",
            "[::1]:21116",
        ] {
            assert!(observer_address(invalid).await.is_none());
        }
    }

    #[tokio::test]
    async fn observed_tcp_reuses_the_source_and_only_retries_a_low_port_once() {
        use hbb_common::{protobuf::Message as _, rendezvous_proto::TestNatResponse};
        for ports in [
            vec![0],
            vec![-1],
            vec![65536],
            vec![1024, 2048],
            vec![20000, 50001],
            vec![49152],
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let SocketAddr::V4(address) = listener.local_addr().unwrap() else {
                unreachable!()
            };
            let directory = async {
                let mut last = None;
                for &port in &ports {
                    let (stream, source) = listener.accept().await.unwrap();
                    let mut stream = Stream::from(stream, address.into());
                    let bytes = stream.next_timeout(1500).await.unwrap().unwrap();
                    assert!(matches!(
                        RendezvousMessage::parse_from_bytes(&bytes).unwrap().union,
                        Some(rendezvous_message::Union::TestNatRequest(_))
                    ));
                    let mut response = RendezvousMessage::new();
                    response.set_test_nat_response(TestNatResponse {
                        port,
                        ..Default::default()
                    });
                    stream.send(&response).await.unwrap();
                    last = Some((source, stream));
                }
                last.unwrap()
            };
            let pair = async { tokio::join!(directory, observe(address)) };
            let ((source, _directory), observed) =
                timeout(Duration::from_secs(5), pair).await.unwrap();
            if let Some((socket, mapping, _probe)) = observed {
                assert_eq!(i32::from(mapping.port), *ports.last().unwrap());
                assert!(mapping.port >= 32768);
                assert_eq!(mapping.translated, mapping.port != source.port());
                let peer = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
                let _direct = socket.connect(peer.local_addr().unwrap()).await.unwrap();
                assert_eq!(peer.accept().await.unwrap().1, source);
            } else {
                assert!(!(32768..=65535).contains(ports.last().unwrap()));
            }
        }
    }

    #[tokio::test]
    async fn observations_require_negotiation_high_ports_and_one_valid_message() {
        let allowed = r#"{"dd_tcp_observed":{"port":45000,"translated":true}}"#;
        for support in [false, true] {
            let (_local, mut peer, mut dial) = channel();
            peer.observe(allowed);
            peer.offer("192.0.2.1:42000".parse().unwrap(), support);
            if !support {
                peer.observe(allowed);
                assert!(dial.incoming.await.is_err());
                continue;
            }
            for bad in [
                "22",
                "32767",
                "65536",
                "-1",
                "null",
                "false",
                r#"62000,"ip":"192.0.2.8""#,
            ] {
                peer.observe(&allowed.replace("45000", bad));
            }
            assert!(matches!(
                dial.incoming.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
            peer.observe(allowed);
            peer.observe(&allowed.replace("45000", "44000"));
            assert_eq!(dial.incoming.await.unwrap().port, 45000);
        }
    }

    #[tokio::test]
    async fn observed_offer_survives_cancellation_and_cannot_repeat() {
        let (local, _peer, dial) = channel();
        let mut local = Some(local);
        tokio::select! {
            biased;
            _ = Local::notice(&mut local) => panic!("notice before observation"),
            _ = ready(()) => {}
        }
        assert!(dial
            .outgoing
            .send(Observation {
                port: 49000,
                translated: false
            })
            .is_ok());
        let json = Local::notice(&mut local).await.unwrap();
        assert!(json.len() <= 96);
        assert_eq!(
            serde_json::from_str::<Notice>(&json)
                .unwrap()
                .dd_tcp_observed
                .port,
            49000
        );
        assert!(Local::notice(&mut local).await.is_none());
    }

    async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        (client, server)
    }

    #[tokio::test]
    async fn requires_opposite_roles_on_the_same_encrypted_session_and_trial() {
        let session = Uuid::new_v4();
        let trial = Uuid::new_v4();
        for (other, id, role, ok) in [
            (session, trial, false, true),
            (session, trial, true, false),
            (session, Uuid::new_v4(), false, false),
            (Uuid::new_v4(), trial, false, false),
        ] {
            let (client, server) = pair().await;
            let ice = || async {
                sleep(Duration::from_millis(120)).await;
                Ok(())
            };
            let (a, b) = tokio::join!(
                choose(ice(), ready(Some(client)), session, trial, true),
                choose(ice(), ready(Some(server)), other, id, role)
            );
            assert_eq!((a.unwrap().is_some(), b.unwrap().is_some()), (ok, ok));
        }
    }

    #[tokio::test]
    async fn server_honors_viewer_choice_when_ice_becomes_ready_during_tcp_proof() {
        let session = Uuid::new_v4();
        let trial = Uuid::new_v4();
        for prefer_ice in [false, true] {
            let (client, server) = pair().await;
            let (tx, rx) = oneshot::channel();
            let host = choose(
                async {
                    rx.await?;
                    Ok(())
                },
                ready(Some(server)),
                session,
                trial,
                false,
            );
            let viewer = async {
                // The host has already offered TCP when ICE completes.
                client.readable().await.unwrap();
                tx.send(()).unwrap();
                tokio::task::yield_now().await;
                let ice = async {
                    if !prefer_ice {
                        pending::<()>().await;
                    }
                    Ok(())
                };
                choose(ice, ready(Some(client)), session, trial, true).await
            };
            let (a, b) = tokio::join!(host, viewer);
            assert_eq!(
                (a.unwrap().is_none(), b.unwrap().is_none()),
                (prefer_ice, prefer_ice)
            );
        }
    }
}
