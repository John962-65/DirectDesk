//! Retry direct ICE over an authenticated ID desktop. The existing stream
//! carries SDP, never credentials for a private network or a second login.
use super::{measure, serve_trial, verify_target, Path, Target};
use base::message_proto::Message;
use hbb_common::{
    anyhow::ensure,
    config::{use_ws, Config},
    log,
    tokio::{
        self,
        sync::oneshot,
        time::{timeout, Instant},
    },
    webrtc::WebRTCStream,
    ResultType, Stream,
};
use std::time::Duration;
use uuid::Uuid;

mod trickle;

const GATHER: Duration = Duration::from_millis(1800);
const CONNECT_MS: u64 = 9000;
const SIGNAL_LIMIT: usize = 32 * 1024;
const TRIAL_TIMEOUT: Duration = Duration::from_secs(24);
pub(super) const MIN_RETRY: Duration = Duration::from_secs(5);

// A host pair (including a virtual adapter) can win ICE nomination every
// time even if a different UDP socket reaches the same peer faster. Give
// STUN one independent attempt after a bad pair, then restore all candidates.
#[derive(Default)]
pub(super) struct Candidates {
    mapped: bool,
    retry_mapped: bool,
}

impl Candidates {
    pub fn begin(&mut self) -> bool {
        self.mapped = std::mem::take(&mut self.retry_mapped);
        self.mapped
    }

    pub fn rejected(&mut self) {
        self.retry_mapped = !self.mapped;
    }
}

pub(super) fn enabled() -> bool {
    !Config::is_proxy() && !use_ws() && crate::get_webrtc_enabled()
}

pub(crate) fn capability(eligible: bool) -> bytes::Bytes {
    if eligible && enabled() {
        Uuid::new_v4().as_bytes().to_vec().into()
    } else {
        bytes::Bytes::new()
    }
}

pub(crate) fn session(data: &[u8]) -> Option<Uuid> {
    Uuid::from_slice(data).ok().filter(|id| !id.is_nil())
}

fn endpoint(data: &[u8]) -> Option<(Uuid, &str)> {
    let (id, description, trickle) = parse_offer(data)?;
    (!trickle).then_some((id, description))
}

fn signal(id: Uuid, description: &str) -> ResultType<Message> {
    ensure!(
        description.len() + 16 <= SIGNAL_LIMIT,
        "oversize ICE description"
    );
    let mut msg = Message::new();
    msg.set_directdesk_ice(
        [id.as_bytes().as_slice(), description.as_bytes()]
            .concat()
            .into(),
    );
    Ok(msg)
}

async fn direct_stream(remote: &str, trickle: bool, mapped_only: bool) -> ResultType<WebRTCStream> {
    #[cfg(any(windows, target_os = "linux"))]
    let uplink = crate::directlink::proxy::ice_uplink().await;
    #[cfg(not(any(windows, target_os = "linux")))]
    let uplink = None;
    ensure!(enabled(), "direct trial disabled");
    log::info!(
        "DirectDesk ICE start responder={} mapped_only={} uplink_bound={}",
        !remote.is_empty(),
        mapped_only,
        uplink.is_some()
    );
    WebRTCStream::new_direct(remote, CONNECT_MS, uplink, trickle, mapped_only).await
}

async fn gather(rtc: &WebRTCStream) -> ResultType<String> {
    match timeout(GATHER, rtc.get_local_endpoint()).await {
        Ok(result) => result,
        Err(_) => rtc.endpoint_snapshot().await,
    }
}

fn rtc(stream: &mut Stream) -> ResultType<&mut WebRTCStream> {
    match stream {
        Stream::WebRTC(rtc) => Ok(rtc),
        _ => hbb_common::anyhow::bail!("ICE stream required"),
    }
}

async fn connected(stream: &mut Stream) -> ResultType<()> {
    let rtc = rtc(stream)?;
    rtc.wait_connected(CONNECT_MS).await?;
    ensure!(rtc.is_relayed().await == Some(false), "no direct pair");
    log::info!("DirectDesk ICE ready ipv6={:?}", rtc.is_remote_ipv6().await);
    stream.set_max_packet_length(65536);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    Setup,
    Signaling,
    LocalMapping,
    PeerMapping,
    BothMappings,
    Unreachable,
    Handshake,
    Identity,
}

impl Failure {
    pub fn label(self) -> &'static str {
        match self {
            Self::Setup => "ice_failed",
            Self::Signaling => "ice_signal",
            Self::LocalMapping => "ice_local_mapping",
            Self::PeerMapping => "ice_peer_mapping",
            Self::BothMappings => "ice_no_mapping",
            Self::Unreachable => "ice_unreachable",
            Self::Handshake => "ice_handshake",
            Self::Identity => "ice_identity",
        }
    }

    fn connectivity(local: bool, peer: bool) -> Self {
        match (local, peer) {
            (true, true) => Self::Unreachable,
            (false, true) => Self::LocalMapping,
            (true, false) => Self::PeerMapping,
            (false, false) => Self::BothMappings,
        }
    }
}

pub(super) struct Offer {
    id: Uuid,
    stream: Stream,
    pub request: Message,
}

// One answer and a bounded number of candidates. Only the desktop loop may
// send on its current relay. The trial future owns and drops the new stream.
pub(super) struct Exchange {
    id: Uuid,
    answer: Option<oneshot::Sender<String>>,
    incoming: Option<trickle::Inbox>,
    outgoing: Option<trickle::Local>,
}

impl Exchange {
    pub fn receive(&mut self, data: &[u8]) {
        if data.get(..16) != Some(self.id.as_bytes()) {
            return;
        }
        if let Some((_, answer)) = endpoint(data) {
            if let Some(tx) = self.answer.take() {
                let _ = tx.send(answer.to_owned());
            }
        } else if let Some(incoming) = &mut self.incoming {
            incoming.accept(data);
        }
    }

    pub async fn next(&mut self) -> Message {
        match &mut self.outgoing {
            Some(local) => local.next().await,
            None => std::future::pending().await,
        }
    }
}

impl Offer {
    pub async fn start(trickle: bool, mapped_only: bool) -> ResultType<Self> {
        let id = Uuid::new_v4();
        let mut stream = Stream::WebRTC(direct_stream("", trickle, mapped_only).await?);
        let rtc = rtc(&mut stream)?;
        let description = if trickle {
            format!("{}{}", trickle::PREFIX, rtc.local_endpoint())
        } else {
            gather(rtc).await?
        };
        let request = signal(id, &description)?;
        Ok(Self {
            id,
            stream,
            request,
        })
    }

    pub fn exchange(
        mut self,
        target: std::sync::Arc<Target>,
    ) -> (
        Exchange,
        impl std::future::Future<Output = Result<Path, Failure>> + Send,
    ) {
        let (tx, rx) = oneshot::channel();
        let mut exchange = Exchange {
            id: self.id,
            answer: Some(tx),
            incoming: None,
            outgoing: None,
        };
        let mut remote = None;
        if target.trickle {
            if let Stream::WebRTC(rtc) = &mut self.stream {
                let (inbox, mut received) = trickle::channel(self.id);
                exchange.incoming = Some(inbox);
                exchange.outgoing = Some(trickle::Local::new(self.id, rtc, &mut received));
                remote = Some(received);
            }
        }
        (exchange, async move {
            let answer = timeout(Duration::from_secs(9), rx)
                .await
                .map_err(|_| Failure::Signaling)?
                .map_err(|_| Failure::Signaling)?;
            timeout(
                Duration::from_secs(14),
                self.finish(&answer, &target, remote),
            )
            .await
            .map_err(|_| Failure::Handshake)?
        })
    }

    async fn finish(
        mut self,
        answer: &str,
        target: &Target,
        remote: Option<trickle::Remote>,
    ) -> Result<Path, Failure> {
        let session = target.guest.filter(|_| enabled()).ok_or(Failure::Setup)?;
        let rtc = rtc(&mut self.stream).map_err(|_| Failure::Setup)?;
        rtc.set_remote_endpoint(answer)
            .await
            .map_err(|_| Failure::Signaling)?;
        if let Some(mut remote) = remote {
            let receiver = rtc.clone();
            let wait = connected(&mut self.stream);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    result = &mut wait => {
                        if result.is_err() {
                            if receiver.has_direct_pair().await {
                                return Err(Failure::Handshake);
                            }
                            return Err(Failure::connectivity(receiver.has_stun_mapping().await, remote.mapped));
                        }
                        break;
                    }
                    result = remote.add(&receiver) => result.map_err(|_| Failure::Signaling)?,
                }
            }
        } else {
            connected(&mut self.stream)
                .await
                .map_err(|_| Failure::Setup)?;
        }
        verify_target(&target.id, target.key, &mut self.stream)
            .await
            .map_err(|_| Failure::Identity)?;
        measure(self.stream, None, session)
            .await
            .map_err(|_| Failure::Handshake)
    }
}

// One responder and a bounded task per authorized desktop. A dropped
// session aborts the task and Stream's Drop tears down its ICE resources.
#[derive(Default)]
pub(super) struct Responder {
    pub(super) candidates: Candidates,
    task: Option<tokio::task::JoinHandle<()>>,
    last: Option<Instant>,
    incoming: Option<trickle::Inbox>,
}

impl Drop for Responder {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Responder {
    pub fn answer(
        &mut self,
        data: &[u8],
        nonce: &[u8],
        reply: impl FnMut(Message) + Send + 'static,
    ) {
        let Some(session) = session(nonce) else {
            return;
        };
        if data.get(16) == Some(&b'{') {
            if let Some(inbox) = &mut self.incoming {
                inbox.accept(data);
            }
            return;
        }
        if self.task.as_ref().is_some_and(|t| !t.is_finished())
            || self.last.is_some_and(|at| at.elapsed() < MIN_RETRY)
            || !enabled()
        {
            return;
        }
        let Some((trial, offer, trickle)) = parse_offer(data) else {
            return;
        };
        let remote = if trickle {
            let (incoming, remote) = trickle::channel(trial);
            self.incoming = Some(incoming);
            Some(remote)
        } else {
            self.incoming = None;
            None
        };
        let offer = offer.to_owned();
        self.last = Some(Instant::now());
        let mapped_only = self.candidates.begin();
        self.task = Some(tokio::spawn(async move {
            let response = respond(session, trial, offer, remote, mapped_only, reply);
            match timeout(TRIAL_TIMEOUT, response).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => log::info!("DirectDesk ICE responder stopped before handoff"),
                Err(_) => log::info!("DirectDesk ICE responder timeout"),
            }
        }));
    }
}

fn parse_offer(data: &[u8]) -> Option<(Uuid, &str, bool)> {
    if !(17..=SIGNAL_LIMIT).contains(&data.len()) {
        return None;
    }
    let id = session(&data[..16])?;
    let body = std::str::from_utf8(&data[16..]).ok()?;
    let offer = body.strip_prefix(trickle::PREFIX);
    let description = offer.unwrap_or(body);
    WebRTCStream::endpoint_declares_all_ice(description).then_some((
        id,
        description,
        offer.is_some(),
    ))
}

async fn respond(
    session: Uuid,
    trial: Uuid,
    offer: String,
    remote: Option<trickle::Remote>,
    mapped_only: bool,
    mut reply: impl FnMut(Message),
) -> ResultType<()> {
    let mut stream = Stream::WebRTC(direct_stream(&offer, remote.is_some(), mapped_only).await?);
    if let Some(mut remote) = remote {
        let receiver = rtc(&mut stream)?.clone();
        let mut local = trickle::Local::new(trial, &receiver, &mut remote);
        reply(signal(trial, receiver.local_endpoint())?);
        // Keep ingestion pinned while sending local candidates. Adding a
        // remote candidate can yield after the inbox has already consumed it.
        let receive = async {
            loop {
                if let Err(error) = remote.add(&receiver).await {
                    break error;
                }
            }
        };
        let wait = connected(&mut stream);
        tokio::pin!(wait, receive);
        loop {
            tokio::select! {
                result = &mut wait => break result?,
                error = &mut receive => return Err(error),
                candidate = local.next() => reply(candidate),
            }
        }
    } else {
        let answer = gather(rtc(&mut stream)?).await?;
        reply(signal(trial, &answer)?);
        connected(&mut stream).await?;
    }
    crate::server::identity_handshake(&mut stream, true).await?;
    ensure!(
        stream.is_secured() && enabled(),
        "unverified guest endpoint"
    );
    log::info!("DirectDesk ICE identity confirmed");
    serve_trial(stream, Some(session)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_nomination_tries_a_mapping_once_and_restores_all_candidates() {
        let mut candidates = Candidates::default();
        assert!(!candidates.begin());
        assert!(!candidates.begin());
        candidates.rejected();
        assert!(candidates.begin());
        candidates.rejected();
        assert!(!candidates.begin());
        candidates.rejected();
        assert!(candidates.begin());
        // No mapping available, so host and IPv6 routes must come back.
        assert!(!candidates.begin());
    }

    #[test]
    fn reports_connectivity_separately_from_missing_mappings() {
        assert_eq!(Failure::connectivity(true, true), Failure::Unreachable);
        assert_eq!(Failure::connectivity(false, true), Failure::LocalMapping);
        assert_eq!(Failure::connectivity(true, false), Failure::PeerMapping);
        assert_eq!(Failure::connectivity(false, false), Failure::BothMappings);
    }

    #[test]
    fn guest_nonces_and_ice_messages_are_bounded() {
        assert!(session(&[0; 16]).is_none());
        assert!(session(&[1; 17]).is_none());
        let id = Uuid::new_v4();
        assert_eq!(session(id.as_bytes()), Some(id));
        assert!(endpoint(id.as_bytes()).is_none());
        assert!(endpoint(&[1; SIGNAL_LIMIT + 1]).is_none());
        assert!(endpoint(&[255; 18]).is_none());
        assert!(endpoint(&[1; 32]).is_none());
        assert!(signal(id, &"A".repeat(SIGNAL_LIMIT)).is_err());
        assert!(capability(false).is_empty());
    }
}

// The test harness exchanges only the offer/answer over its isolated Unix
// sockets. A fresh pair of native processes must actually reach each other
// through two port-restricted routers before exchanging the nonce.
#[cfg(all(test, target_os = "linux"))]
pub(crate) async fn nat_fixture(
    state: &mut Option<Stream>,
    request: &serde_json::Value,
) -> ResultType<serde_json::Value> {
    use hbb_common::{anyhow::Context, config::LocalConfig};
    use serde_json::json;
    let stage = request["stage"].as_str().context("trial stage")?;
    let result = match stage {
        "offer" | "answer" => {
            LocalConfig::set_option("enable-webrtc".into(), "Y".into());
            let stun = request["stun"].as_str().context("isolated STUN")?;
            Config::set_option("ice-servers".into(), format!("stun:{stun}:3478"));
            let remote = request["endpoint"].as_str().unwrap_or_default();
            let trickle = request["trickle"] == true;
            let mut stream = Stream::WebRTC(direct_stream(remote, trickle, false).await?);
            let rtc = rtc(&mut stream)?;
            let endpoint = if trickle {
                rtc.local_endpoint().to_owned()
            } else {
                gather(rtc).await?
            };
            *state = Some(stream);
            json!(endpoint)
        }
        "late_mapping" => {
            let stream = state.as_mut().context("no trial")?;
            let mut candidates = rtc(stream)?
                .take_local_ice_rx()
                .context("missing candidates")?;
            let mut first = None;
            loop {
                let json = candidates.recv().await.context("no replacement mapping")?;
                if trickle::candidate(&json) != Some(true) {
                    continue;
                }
                if let Some(initial) = &first {
                    ensure!(initial != &json, "repeated mapping");
                    break json!(json);
                }
                first = Some(json);
            }
        }
        "connect" => {
            let stream = state.as_mut().context("no ICE offer")?;
            let endpoint = request["endpoint"].as_str().context("answer")?;
            rtc(stream)?.set_remote_endpoint(endpoint).await?;
            if let Some(candidate) = request["candidate"].as_str() {
                rtc(stream)?.add_remote_ice_candidate(candidate).await?;
            }
            connected(stream).await?;
            let challenge = Uuid::new_v4();
            super::send_nonce(stream, challenge).await?;
            ensure!(
                super::read_nonce(stream).await? == challenge,
                "wrong response"
            );
            *state = None;
            json!(true)
        }
        "echo" => {
            let mut stream = state.take().context("no ICE answer")?;
            if let Some(candidate) = request["candidate"].as_str() {
                rtc(&mut stream)?
                    .add_remote_ice_candidate(candidate)
                    .await?;
            }
            connected(&mut stream).await?;
            let challenge = super::read_nonce(&mut stream).await?;
            super::send_nonce(&mut stream, challenge).await?;
            *state = Some(stream);
            json!(true)
        }
        "close" => {
            *state = None;
            json!(true)
        }
        _ => hbb_common::anyhow::bail!("invalid test stage"),
    };
    Ok(result)
}
