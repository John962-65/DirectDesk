//! A single outbound simultaneous open for an authenticated guest trial.
//! No TCP listener or network-wide discovery. A peer can only offer a high
//! base port on a public STUN candidate or an opted-in gateway alias.
use hbb_common::{
    log,
    sodiumoxide::crypto::auth,
    tokio::{
        self,
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpSocket, TcpStream},
        sync::oneshot,
        time::{sleep, sleep_until, timeout},
    },
    webrtc::DirectClock,
    ResultType, Stream,
};
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddrV4},
    time::{Duration, Instant},
};
use uuid::Uuid;

type Bound = (TcpSocket, Ipv4Addr);

pub(super) struct Local(Option<oneshot::Sender<Bound>>);
pub(super) struct Peer(Option<oneshot::Sender<SocketAddrV4>>);
pub(super) struct Dial {
    local: oneshot::Receiver<Bound>,
    peer: oneshot::Receiver<SocketAddrV4>,
}

pub(super) fn channel() -> (Local, Peer, Dial) {
    let (offer, local) = oneshot::channel();
    let (incoming, peer) = oneshot::channel();
    (
        Local(Some(offer)),
        Peer(Some(incoming)),
        Dial { local, peer },
    )
}

fn allowed() -> bool {
    super::enabled() && crate::get_tcp_punch_enabled()
}

impl Local {
    pub fn annotate(&mut self, json: &str, endpoint: SocketAddrV4) -> Option<String> {
        self.0.as_ref()?;
        if !allowed() {
            return None;
        }
        let socket = TcpSocket::new_v4().ok()?;
        socket
            .bind((Ipv4Addr::UNSPECIFIED, endpoint.port()).into())
            .ok()?;
        let mut value = serde_json::from_str::<serde_json::Value>(json).ok()?;
        value["dd_tcp1"] = true.into();
        let body = value.to_string();
        if body.len() > super::trickle::ENTRY_SIZE {
            return None;
        }
        self.0.take()?.send((socket, *endpoint.ip())).ok()?;
        Some(body)
    }
}

impl Peer {
    pub fn offer(&mut self, peer: SocketAddrV4) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(peer);
        }
    }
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
        let (socket, ip) = self.local.await.ok()?;
        let peer = self.peer.await.ok()?;
        if *peer.ip() == ip {
            return None;
        }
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
        let at = epoch + Duration::from_millis(2550);
        if Instant::now() > at + Duration::from_millis(200) {
            return None;
        }
        sleep_until(at.into()).await;
        if !allowed() {
            return None;
        }
        let socket = timeout(Duration::from_millis(2600), socket.connect(peer.into()))
            .await
            .ok()?
            .ok()?;
        socket.set_nodelay(true).ok()?;
        Some(socket)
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
