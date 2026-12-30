//! Switch a verified native ID connection to a matching private desktop.
pub(crate) mod handoff;
use super::{
    channel, desktop,
    service::{self, Native, Wire},
    worker,
};
use crate::{
    client::{Client, Interface},
    kcp_stream::KcpStream,
};
use base::message_proto::{message, Message, Misc};
use bytes::BytesMut;
use directlink_bridge::{Phase, RuntimeStatus};
use hbb_common::{
    anyhow::{ensure, Context},
    protobuf::Message as _,
    rendezvous_proto::ConnType,
    sha2::{Digest, Sha256},
    sodiumoxide::crypto::sign,
    tokio, ResultType, Stream,
};
use std::{future::Future, time::Duration};
use uuid::Uuid;

const HELLO: &[u8] = b"DirectDesk ID v1";
const HINT_SIZE: usize = 48;

// The registered ID key, not this locator, authenticates the target. Use a
// fresh nonce so unrelated callers cannot correlate private network profiles.
fn hint(device: Uuid, nonce: &[u8]) -> Vec<u8> {
    let mut digest = Sha256::new();
    digest.update(HELLO);
    digest.update(nonce);
    digest.update(device.as_bytes());
    [nonce, &digest.finalize()[..]].concat()
}

async fn display_device() -> Option<Uuid> {
    let lookup = async {
        if channel::on_overlay() {
            channel::display_request(Native::DisplayDevice).await
        } else if worker::running() {
            worker::native(Native::DisplayDevice).await.ok()
        } else {
            service::rpc(Wire::Native(Native::DisplayDevice)).await.ok()
        }
    };
    tokio::time::timeout(Duration::from_millis(350), lookup)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<Uuid>(v).ok())
        .filter(|d| !d.is_nil())
}

pub(crate) async fn advertise(eligible: bool) -> Vec<u8> {
    if !eligible {
        return Vec::new();
    }
    display_device()
        .await
        .map(|d| hint(d, Uuid::new_v4().as_bytes()))
        .unwrap_or_default()
}

pub(super) fn candidate(status: &RuntimeStatus, tag: &[u8]) -> Option<Uuid> {
    if status.phase != Phase::Online || tag.len() != HINT_SIZE {
        return None;
    }
    let mut matches = status
        .peers
        .iter()
        .filter(|p| !p.device.is_nil() && hint(p.device, &tag[..16]) == tag);
    let peer = matches.next()?;
    (matches.next().is_none() && peer.link.direct()).then_some(peer.device)
}

// Existing private clients wait for Hash. Only an ID upgrade starts with a
// framed preface asking the listener for RustDesk's signed identity exchange.
#[derive(PartialEq, Eq)]
pub(crate) enum Preface {
    Standard,
    Login,
    Live,
}

pub(crate) async fn preface(stream: &mut Stream) -> ResultType<Preface> {
    if !channel::on_overlay() {
        return Ok(Preface::Standard);
    }
    // The private listener can accept locally before the preface crosses
    // EasyTier. Modern card clients send an empty packet immediately. Only
    // a legacy client that waits for our challenge uses the entire budget.
    match tokio::time::timeout(Duration::from_millis(600), stream.next()).await {
        Err(_) => Ok(Preface::Standard),
        Ok(data) => {
            let data = data.context("desktop socket closed")??;
            if data.is_empty() {
                return Ok(Preface::Standard);
            }
            match data.as_ref() {
                HELLO => Ok(Preface::Login),
                handoff::HELLO => Ok(Preface::Live),
                _ => hbb_common::anyhow::bail!("invalid desktop preface"),
            }
        }
    }
}

fn challenge(data: &[u8]) -> Option<base::message_proto::Hash> {
    if data.len() > 4096 {
        return None;
    }
    let Some(message::Union::Hash(hash)) = Message::parse_from_bytes(data).ok()?.union else {
        return None;
    };
    ((hash.directdesk_route.len() == HINT_SIZE
        || handoff::guest_session(&hash.directdesk_guest).is_some())
        && !hash.challenge.is_empty()
        && !hash.salt.is_empty())
    .then_some(hash)
}

tokio::task_local! { static LOGIN: (String, Uuid); }

pub(super) fn login_peer(id: &str) -> Option<Uuid> {
    LOGIN
        .try_with(|(target, peer)| (id == target).then_some(*peer))
        .ok()
        .flatten()
}

pub(crate) struct Route {
    pub peer: Uuid,
    target: Option<String>,
}
pub(crate) async fn dispatch<T>(route: Option<&mut Route>, handling: impl Future<Output = T>) -> T {
    match route.and_then(|r| r.target.take().map(|id| (id, r.peer))) {
        Some(login) => LOGIN.scope(login, handling).await,
        None => handling.await,
    }
}

/// Start the backup only after a head start for the direct path, or immediately
/// on a definite punch failure. The original punch timeout remains available
/// when the relay is down. Dropping this future cancels both attempts.
pub(crate) async fn race_directory_relay<T>(
    direct: impl Future<Output = ResultType<T>>,
    relay: impl Future<Output = ResultType<T>>,
    delay_ms: u64,
) -> ResultType<T> {
    tokio::pin!(direct, relay);
    match tokio::time::timeout(Duration::from_millis(delay_ms), &mut direct).await {
        Ok(Ok(path)) => return Ok(path),
        Ok(Err(_)) => return relay.await,
        Err(_) => {}
    }
    tokio::select! {
        biased;
        result = &mut direct => match result {
            Ok(path) => Ok(path),
            Err(_) => relay.await,
        },
        result = &mut relay => match result {
            Ok(path) => Ok(path),
            Err(error) => direct.await.or(Err(error)),
        },
    }
}

// Both native punch attempts run the normal signed ID handshake. The first
// relay is already usable, so only a direct path proving the same host may
// displace it. In particular, a legacy plaintext fallback can carry a key
// from the directory even when the endpoint itself failed authentication.
type NativeAttempt = (
    (
        Stream,
        bool,
        Option<Vec<u8>>,
        Option<KcpStream>,
        &'static str,
    ),
    (i32, String),
    bool,
);

pub(crate) async fn prefer_native_direct(
    first: NativeAttempt,
    other: impl Future<Output = ResultType<NativeAttempt>>,
    delay_ms: u64,
) -> NativeAttempt {
    let ((relay, false, Some(key), ..), ..) = &first else {
        return first;
    };
    if !relay.is_secured() || key.len() != sign::PUBLICKEYBYTES {
        return first;
    }
    // Bound the extra wait after a relay is ready, including the handshake.
    let budget = Duration::from_millis(delay_ms.min(400));
    if let Ok(Ok(candidate)) = tokio::time::timeout(budget, other).await {
        if let ((direct, true, Some(identity), ..), ..) = &candidate {
            if direct.is_secured() && identity == key {
                return candidate;
            }
        }
    }
    first
}

pub(crate) async fn retire(stream: &mut Stream, kcp: Option<KcpStream>) {
    stream.close_webrtc();
    if kcp.is_some() {
        let mut misc = Misc::new();
        misc.set_close_reason("kcp".to_owned());
        let mut msg = Message::new();
        msg.set_misc(misc);
        let _ = tokio::time::timeout(Duration::from_millis(150), stream.send(&msg)).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn lookup(tag: &[u8]) -> ResultType<Option<Uuid>> {
    let value = worker::native(Native::DirectPeer { hint: tag.to_vec() }).await?;
    Ok(serde_json::from_value(value)?)
}

async fn resolve(tag: &[u8]) -> Option<Uuid> {
    lookup(tag).await.ok().flatten()
}

async fn verify_target(id: &str, key: sign::PublicKey, stream: &mut Stream) -> ResultType<()> {
    Client::authenticate_peer(id, key, stream).await?;
    // The native client can continue in plaintext after a signature mismatch.
    // An ID upgrade always requires a fresh encrypted host proof.
    ensure!(stream.is_secured(), "unverified private endpoint");
    Ok(())
}

async fn connect(id: &str, key: sign::PublicKey, tag: &[u8]) -> Option<(Route, Stream, BytesMut)> {
    let peer = resolve(tag).await?;
    let mut stream = desktop::connect(peer).await.ok()?;
    stream.set_max_packet_length(65536);
    stream.send_bytes(HELLO.into()).await.ok()?;
    verify_target(id, key, &mut stream).await.ok()?;
    let first = stream.next().await?.ok()?;
    let proof = challenge(&first)?;
    if resolve(&proof.directdesk_route).await? != peer {
        return None;
    }
    stream.set_max_packet_length(usize::MAX);
    let route = Route {
        peer,
        target: Some(id.into()),
    };
    Some((route, stream, first))
}

pub(super) struct Target {
    id: String,
    key: sign::PublicKey,
    tag: Vec<u8>,
    guest: Option<Uuid>,
    trickle: bool,
    recovery: bool,
}

// A click-only login must stay on the original channel. The guest offer
// can run after authorization and the first video frame. Never retain a
// private hint for either a pre-login switch or a later private upgrade.
fn private_hint(hash: &base::message_proto::Hash, approval: bool) -> Vec<u8> {
    if approval || hash.directdesk_route.len() != HINT_SIZE {
        return Vec::new();
    }
    hash.directdesk_route.to_vec()
}

fn transport_restriction() -> Option<&'static str> {
    if hbb_common::config::Config::is_proxy() {
        Some("relay_proxy")
    } else if hbb_common::config::use_ws() {
        Some("relay_websocket")
    } else {
        None
    }
}

pub(crate) async fn upgrade(
    client: &impl Interface,
    pk: Option<&[u8]>,
    stream: &Stream,
    first: &[u8],
    relay: bool,
    live: &mut handoff::Client,
) -> Option<(Route, Stream, BytesMut)> {
    let (id, approval, saved_relay) = {
        let config = client.get_lch();
        let lc = config.read().ok()?;
        if lc.conn_type != ConnType::DEFAULT_CONN
            || lc.other_server.is_some()
            || lc.get_id().starts_with("directlink-")
        {
            return None;
        }
        #[cfg(feature = "native")]
        let saved = lc.peer_relay && !lc.relay_once;
        #[cfg(not(feature = "native"))]
        let saved = false;
        (lc.get_id().to_owned(), lc.skips_saved_password(), saved)
    };
    let blocked = |reason| {
        if relay {
            handoff::report(&id, reason, None);
        }
        None
    };
    if let Some(reason) = transport_restriction() {
        return blocked(reason);
    }
    if client.is_force_relay() && !saved_relay {
        return blocked("relay_session");
    }
    if !client.get_switch_code().is_empty() {
        return blocked("relay_restricted");
    }
    let Some(key) = pk
        .and_then(sign::PublicKey::from_slice)
        .filter(|_| stream.is_secured())
    else {
        return blocked("relay_unverified");
    };
    let Some(hash) = challenge(first) else {
        return blocked("relay_no_offer");
    };
    let tag = private_hint(&hash, approval);
    // A saved relay may retain a verified offer for an explicit change of
    // mind. Do not resolve the hint, allocate sockets or signal before then.
    let connected = if !saved_relay && tag.len() == HINT_SIZE {
        tokio::time::timeout(Duration::from_secs(3), connect(&id, key, &tag))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    if connected.is_some() || !relay {
        return connected;
    }
    let guest = handoff::guest_session(&hash.directdesk_guest);
    if !hash.directdesk_handoff || (tag.is_empty() && guest.is_none()) {
        return blocked("relay_no_offer");
    }
    if saved_relay {
        handoff::report(&id, "relay_forced", None);
    }
    live.watch(
        Target {
            id,
            key,
            tag,
            guest,
            trickle: hash.directdesk_trickle,
            recovery: hash.directdesk_trickle
                && hash.directdesk_recovery
                && matches!(stream, Stream::Tcp(_)),
        },
        saved_relay,
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::{Hash, SignedId};
    use directlink_bridge::{Link, PeerStatus};
    use hbb_common::rendezvous_proto::IdPk;

    #[cfg(feature = "native")]
    #[test]
    fn relay_retry_expires_and_never_becomes_a_saved_choice() {
        use crate::client::LoginConfigHandler;
        use base::message_proto::PeerInfo;
        use hbb_common::config::PeerConfig;

        let id = format!("route-once-{}", Uuid::new_v4());
        let mut login = LoginConfigHandler::default();
        login.initialize(
            id.clone(),
            ConnType::DEFAULT_CONN,
            None,
            true,
            None,
            None,
            None,
            "",
        );
        assert!(login.peer_relay && login.force_relay && login.relay_once);
        login.handle_peer_info(&PeerInfo::default());
        login.refresh_relay_policy(false);
        let stored = PeerConfig::load(&id);
        PeerConfig::remove(&id);
        assert!(!stored.options.contains_key("force-always-relay"));
        assert!(!login.peer_relay && !login.relay_once);
    }

    #[cfg(feature = "native")]
    #[test]
    fn restore_retains_trust_and_updates_only_the_requested_route() -> ResultType<()> {
        use hbb_common::config::PeerConfig;

        let id = format!("route-choice-{}", Uuid::new_v4());
        let mut config = PeerConfig::default();
        config
            .options
            .insert("force-always-relay".into(), "Y".into());
        config.options.insert("alias".into(), "fixture".into());
        config.direct_failures = 1;
        config.store(&id);
        PeerConfig::set_trusted_device_v2(&id, "fixture".into(), Default::default())?;
        PeerConfig::restore_automatic_route(&id)?;
        PeerConfig::restore_automatic_route(&id)?;
        let stored = PeerConfig::load(&id);
        let trust = PeerConfig::get_trusted_device_v2(&id)?;
        PeerConfig::remove(&id);
        assert!(!stored.options.contains_key("force-always-relay"));
        assert_eq!(stored.direct_failures, 0);
        assert_eq!(
            stored.options.get("alias").map(String::as_str),
            Some("fixture")
        );
        assert_eq!(trust, "fixture");
        Ok(())
    }

    #[test]
    fn approval_discards_the_private_hint_but_keeps_the_signed_guest_offer() -> ResultType<()> {
        let guest = Uuid::new_v4();
        let tag = hint(Uuid::new_v4(), Uuid::new_v4().as_bytes());
        let mut msg = Message::new();
        msg.set_hash(Hash {
            salt: "salt".into(),
            challenge: "challenge".into(),
            directdesk_handoff: true,
            directdesk_route: tag.clone().into(),
            directdesk_guest: guest.as_bytes().to_vec().into(),
            ..Default::default()
        });
        let hash = challenge(&msg.write_to_bytes()?).unwrap();
        assert_eq!(private_hint(&hash, false), tag);
        assert!(private_hint(&hash, true).is_empty());
        assert_eq!(handoff::guest_session(&hash.directdesk_guest), Some(guest));
        Ok(())
    }

    #[tokio::test]
    async fn quick_punch_never_contacts_the_backup() -> ResultType<()> {
        let relay = async { panic!("unexpected relay request") };
        let path = race_directory_relay(async { Ok("direct") }, relay, 1_000).await?;
        assert_eq!(path, "direct");
        Ok(())
    }

    #[tokio::test]
    async fn relay_rescues_both_failed_and_stalled_punches() -> ResultType<()> {
        let failed = async { hbb_common::anyhow::bail!("no route") };
        for attempt in [
            race_directory_relay(failed, async { Ok("relay") }, 18_000).await?,
            race_directory_relay(std::future::pending(), async { Ok("relay") }, 1).await?,
        ] {
            assert_eq!(attempt, "relay");
        }
        Ok(())
    }

    #[tokio::test]
    async fn direct_can_win_after_the_backup_starts() -> ResultType<()> {
        let (started, ready) = tokio::sync::oneshot::channel();
        let direct = async {
            ready.await?;
            Ok("direct")
        };
        let relay = async {
            started.send(()).unwrap();
            std::future::pending().await
        };
        let path = race_directory_relay(direct, relay, 1).await?;
        assert_eq!(path, "direct");
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_relay_does_not_cancel_a_slow_direct_path() -> ResultType<()> {
        let (ready, signal) = tokio::sync::oneshot::channel();
        let direct = async {
            signal.await?;
            Ok("direct")
        };
        let relay = async {
            ready.send(()).unwrap();
            hbb_common::anyhow::bail!("relay unreachable")
        };
        let path = race_directory_relay(direct, relay, 1).await?;
        assert_eq!(path, "direct");
        Ok(())
    }

    async fn attempt(
        direct: bool,
        key: &sign::PublicKey,
        secure: bool,
    ) -> ResultType<NativeAttempt> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let socket = tokio::net::TcpStream::connect(addr).await?;
        let mut stream = Stream::from(socket, addr);
        if secure {
            stream.set_key(hbb_common::sodiumoxide::crypto::secretbox::gen_key());
        }
        let path = if direct { "TCP" } else { "Relay" };
        Ok((
            (stream, direct, Some(key.0.to_vec()), None, path),
            (0, String::new()),
            direct,
        ))
    }

    #[tokio::test]
    async fn native_direct_wins_in_either_order_without_waiting_on_a_ready_direct() -> ResultType<()>
    {
        let key = sign::gen_keypair().0;
        let direct = attempt(true, &key, true).await?;
        let result =
            prefer_native_direct(direct, async { panic!("polled losing relay") }, 400).await;
        assert!(result.0 .1);
        let relay = attempt(false, &key, true).await?;
        let result = prefer_native_direct(relay, attempt(true, &key, true), 400).await;
        assert!(result.0 .1);
        assert!(result.2);
        Ok(())
    }

    #[tokio::test]
    async fn native_relay_survives_wrong_identity_plaintext_and_another_relay() -> ResultType<()> {
        let key = sign::gen_keypair().0;
        let other = sign::gen_keypair().0;
        for candidate in [
            attempt(true, &other, true).await?,
            attempt(true, &key, false).await?,
            attempt(false, &key, true).await?,
        ] {
            let mut relay = attempt(false, &key, true).await?;
            relay.1 .0 = 42;
            let result = prefer_native_direct(relay, std::future::ready(Ok(candidate)), 400).await;
            assert!(!result.0 .1);
            assert_eq!(result.1 .0, 42);
        }
        Ok(())
    }

    #[tokio::test]
    async fn native_relay_survives_failed_or_stalled_punch() -> ResultType<()> {
        let key = sign::gen_keypair().0;
        let relay = attempt(false, &key, true).await?;
        let failed = async { hbb_common::anyhow::bail!("punch failed") };
        assert!(!prefer_native_direct(relay, failed, 400).await.0 .1);
        let relay = attempt(false, &key, true).await?;
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            prefer_native_direct(relay, std::future::pending(), 60_000),
        )
        .await?;
        assert!(!result.0 .1);
        Ok(())
    }

    #[test]
    fn only_one_online_direct_peer_can_match_a_fresh_hint() -> ResultType<()> {
        let device = Uuid::new_v4();
        let tag = hint(device, Uuid::new_v4().as_bytes());
        assert_ne!(tag, hint(device, Uuid::new_v4().as_bytes()));
        let peer = PeerStatus {
            device,
            link: Link::P2p,
            carrier: None,
            latency_ms: None,
            loss_percent: None,
        };
        let mut status = RuntimeStatus {
            phase: Phase::Online,
            peers: vec![peer.clone()],
            proxy: None,
        };
        assert_eq!(candidate(&status, &tag), Some(device));
        assert!(candidate(&status, &tag[1..]).is_none());
        assert!(candidate(&status, &hint(Uuid::new_v4(), &tag[..16])).is_none());
        status.peers.push(peer);
        assert!(candidate(&status, &tag).is_none());
        status.peers.pop();
        for link in [Link::Local, Link::Relay, Link::Pending, Link::Unknown] {
            status.peers[0].link = link;
            assert!(candidate(&status, &tag).is_none());
        }
        status.peers[0].link = Link::Lan;
        assert_eq!(candidate(&status, &tag), Some(device));
        status.phase = Phase::Unavailable;
        assert!(candidate(&status, &tag).is_none());
        let mut legacy = Message::new();
        legacy.set_hash(Hash {
            salt: "salt".into(),
            challenge: "challenge".into(),
            ..Default::default()
        });
        assert!(challenge(&legacy.write_to_bytes()?).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn private_handshake_rejects_both_id_and_signing_key_substitution() -> ResultType<()> {
        let (expected, correct) = sign::gen_keypair();
        let (_, wrong) = sign::gen_keypair();
        for (id, signer) in [("123456789", wrong), ("987654321", correct)] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
            let addr = listener.local_addr()?;
            let socket = tokio::net::TcpStream::connect(addr).await?;
            let mut client = Stream::from(socket, addr);
            let mut impostor = Stream::from(listener.accept().await?.0, addr);
            let identity = IdPk {
                id: id.into(),
                pk: hbb_common::sodiumoxide::crypto::box_::gen_keypair()
                    .0
                     .0
                    .to_vec()
                    .into(),
                ..Default::default()
            };
            let mut packet = Message::new();
            packet.set_signed_id(SignedId {
                id: sign::sign(&identity.write_to_bytes()?, &signer).into(),
                ..Default::default()
            });
            impostor.send(&packet).await?;
            assert!(verify_target("123456789", expected, &mut client)
                .await
                .is_err());
            assert!(!client.is_secured());
            assert!(login_peer("123456789").is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn login_authority_is_local_to_one_verified_id_and_task() {
        let device = Uuid::new_v4();
        LOGIN
            .scope(("123456789".into(), device), async {
                assert_eq!(login_peer("123456789"), Some(device));
                assert_eq!(login_peer("987654321"), None);
                assert_eq!(
                    tokio::spawn(async { login_peer("123456789") })
                        .await
                        .unwrap(),
                    None
                );
            })
            .await;
        assert_eq!(login_peer("123456789"), None);
        assert!(advertise(false).await.is_empty());
    }
}
