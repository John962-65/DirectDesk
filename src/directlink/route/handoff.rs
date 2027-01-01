//! Promote an authenticated relay desktop without creating a second login.
//! The old channel orders the two barriers. The trial channel carries a copy
//! of a fresh keyframe and only becomes the transport of the same Connection.
use super::{advertise, desktop, lookup, resolve, verify_target, Target, HINT_SIZE};
use base::message_proto::{message, video_frame, Hash, Message};
use hbb_common::{
    anyhow::{bail, ensure, Context},
    log,
    protobuf::Message as _,
    tokio::{
        sync::oneshot,
        time::{sleep, timeout, Instant},
    },
    ResultType, Stream,
};
use std::{
    collections::HashMap,
    future::{pending, Future},
    pin::Pin,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use uuid::Uuid;

mod guest;
mod recovery;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use guest::nat_fixture;
#[cfg(test)]
mod tests;

pub(crate) use guest::{capability as guest_capability, session as guest_session};

pub(super) const HELLO: &[u8] = b"DirectDesk live v1";
const OFFER_WAIT: Duration = Duration::from_secs(5);
const PREVIEW_WAIT: Duration = Duration::from_secs(5);
const MAX_PROBE: Duration = Duration::from_secs(4);
const FINAL_WAIT: Duration = Duration::from_millis(750);

fn is_keyframe(msg: &Message) -> bool {
    use video_frame::Union::*;
    let Some(message::Union::VideoFrame(frame)) = &msg.union else {
        return false;
    };
    match &frame.union {
        Some(Vp8s(v) | Vp9s(v) | Av1s(v) | H264s(v) | H265s(v)) => {
            v.frames.iter().any(|p| p.key && !p.data.is_empty())
        }
        _ => false,
    }
}

// A missing or sub-millisecond heartbeat is common immediately after login.
fn acceptable(relay_ms: u32, trial_ms: u32) -> bool {
    let limit = match relay_ms {
        0 => 75,
        ms => ms.saturating_add(20.max(ms / 4)),
    };
    trial_ms <= limit.min(300)
}

// A tiny echo can succeed on a path that queues entire video frames.
// Measure one encoded keyframe and its acknowledgement, excluding capture time.
fn frame_budget(rtt: u32) -> Duration {
    Duration::from_millis(750 + 2 * u64::from(rtt.min(300)))
}

// Keep guest trials separate from private desktop exposure. Each path
// must remain permitted through both the preview and final commit.
#[derive(Clone)]
enum Binding {
    Private(Vec<u8>),
    Guest(Uuid),
}

impl Binding {
    fn session(&self) -> Option<Uuid> {
        match self {
            Self::Private(tag) if tag.len() == HINT_SIZE => Uuid::from_slice(&tag[..16]).ok(),
            Self::Private(_) => None,
            Self::Guest(session) => Some(*session),
        }
    }

    async fn allowed(&self) -> bool {
        match self {
            Self::Private(tag) => {
                tag.len() == HINT_SIZE
                    && super::display_device()
                        .await
                        .is_some_and(|id| super::hint(id, &tag[..16]) == *tag)
            }
            Self::Guest(_) => guest::enabled(),
        }
    }
}

async fn packet(stream: &mut Stream) -> ResultType<bytes::BytesMut> {
    stream
        .next()
        .await
        .context("desktop path closed")?
        .map_err(Into::into)
}

async fn read_nonce(stream: &mut Stream) -> ResultType<Uuid> {
    let nonce = Uuid::from_slice(&packet(stream).await?)?;
    ensure!(!nonce.is_nil(), "empty path nonce");
    Ok(nonce)
}

async fn send_nonce(stream: &mut Stream, nonce: Uuid) -> ResultType<()> {
    stream.send_raw(nonce.as_bytes().to_vec()).await
}

// The service may accept the new TCP socket on a different runtime from the
// display server. Only the owning native session can claim a pending offer.
// Entries are limited by RustDesk's unauthenticated admission guard.
type OfferKey = (Uuid, Uuid, bool);
struct Offer {
    rtt: u32,
    start: oneshot::Sender<Decision>,
}
static OFFERS: LazyLock<Mutex<HashMap<OfferKey, Offer>>> = LazyLock::new(Default::default);

struct Registration(OfferKey);
impl Drop for Registration {
    fn drop(&mut self) {
        OFFERS.lock().unwrap().remove(&self.0);
    }
}

enum Decision {
    Preview(Trial),
    Slow(u32),
}

struct Trial {
    rtt: u32,
    binding: Binding,
    frame: oneshot::Receiver<Arc<Message>>,
    receipt: Uuid,
    ready: oneshot::Sender<Stream>,
}

async fn register(
    stream: &mut Stream,
    guest: Option<Uuid>,
) -> ResultType<(Registration, oneshot::Receiver<Decision>)> {
    ensure!(stream.is_secured(), "authenticated channel required");
    stream.set_max_packet_length(128);
    if guest.is_none() {
        let current = advertise(true).await;
        ensure!(current.len() == HINT_SIZE, "private desktop disabled");
        stream.send_raw(current).await?;
    }
    let session = read_nonce(stream).await?;
    ensure!(
        guest.is_none_or(|expected| expected == session),
        "different guest session"
    );
    let mut samples = [0u32; 3];
    for sample in &mut samples {
        let challenge = Uuid::new_v4();
        let start = Instant::now();
        send_nonce(stream, challenge).await?;
        ensure!(
            read_nonce(stream).await? == challenge,
            "invalid path response"
        );
        *sample = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
    }
    samples.sort_unstable();
    log::info!("DirectDesk probe RTT ms={samples:?}");
    let ticket = Uuid::new_v4();
    let registration = Registration((session, ticket, guest.is_some()));
    let (start, trial) = oneshot::channel();
    OFFERS.lock().unwrap().insert(
        registration.0,
        Offer {
            rtt: samples[1],
            start,
        },
    );
    send_nonce(stream, ticket).await?;
    Ok((registration, trial))
}

pub(crate) async fn offer(stream: Stream) -> ResultType<()> {
    serve_trial(stream, None).await
}

// A successful SCTP write only queues bytes. Dropping the last stream
// immediately can close DTLS before the slow-path notice reaches the viewer.
// Wait for an acknowledgement or an older viewer closing its trial socket.
async fn decline(stream: &mut Stream, ms: u32) -> ResultType<()> {
    let mut notice = Message::new();
    notice.set_directdesk_slow_ms(ms);
    stream.send(&notice).await?;
    if matches!(stream, Stream::WebRTC(_)) {
        let _ = timeout(Duration::from_millis(1500), packet(stream)).await;
    }
    Ok(())
}

async fn serve_trial(mut stream: Stream, guest: Option<Uuid>) -> ResultType<()> {
    let (guard, start) = timeout(MAX_PROBE, register(&mut stream, guest)).await??;
    let decision = timeout(OFFER_WAIT, start).await??;
    drop(guard);
    timeout(PREVIEW_WAIT, async {
        let trial = match decision {
            Decision::Slow(rtt) => return decline(&mut stream, rtt).await,
            Decision::Preview(trial) => trial,
        };
        let capture = Instant::now();
        let frame = trial.frame.await?;
        log::info!(
            "DirectDesk preview captured wait_ms={} bytes={}",
            capture.elapsed().as_millis(),
            frame.compute_size()
        );
        #[cfg(all(test, target_os = "linux"))]
        crate::directlink::tests::wait_for_preview().await;
        ensure!(trial.binding.allowed().await, "direct trial disabled");
        let started = Instant::now();
        stream.send(frame.as_ref()).await?;
        send_nonce(&mut stream, trial.receipt).await?;
        ensure!(
            read_nonce(&mut stream).await? == trial.receipt,
            "wrong frame receipt"
        );
        let delivery = started.elapsed();
        let budget = frame_budget(trial.rtt);
        log::info!(
            "DirectDesk preview ack_ms={} budget_ms={}",
            delivery.as_millis(),
            budget.as_millis()
        );
        if delivery > budget {
            return decline(&mut stream, delivery.as_millis() as u32).await;
        }
        // A complete round trip on the private socket precedes the old-path
        // barrier. Until this acknowledgement, ordinary input stays on the relay.
        send_nonce(&mut stream, trial.receipt).await?;
        stream.set_max_packet_length(usize::MAX);
        trial
            .ready
            .send(stream)
            .map_err(|_| hbb_common::anyhow::anyhow!("session closed"))
    })
    .await?
}

struct Pending {
    binding: Binding,
    send: Option<oneshot::Sender<Arc<Message>>>,
    receipt: Uuid,
    ready: oneshot::Receiver<Stream>,
    expires: Instant,
}

#[derive(Default)]
pub(crate) struct Host {
    guest: guest::Responder,
    recovery: recovery::Standby,
    pending: Option<Pending>,
    relay_samples: [u32; 3],
    resume_video: Option<ResumeVideo>,
}

// A switch preserves input reliability, but the new route must never start
// with a delta referencing frames that were discarded on the old route.
struct ResumeVideo {
    since: Instant,
    ready: std::collections::HashSet<i32>,
}

pub(crate) enum Outcome {
    Ordinary,
    Preview,
    Declined,
    Switched,
}

impl Host {
    // Treat both transports symmetrically. One delayed heartbeat while a
    // frame is being encoded must not make a slower route look attractive.
    pub(crate) fn heartbeat(&mut self, delay_ms: u32) {
        self.recovery.sample(delay_ms);
        self.relay_samples.rotate_left(1);
        self.relay_samples[2] = delay_ms;
    }

    fn relay_rtt(&self) -> u32 {
        let mut samples = self.relay_samples;
        samples.sort_unstable();
        samples[1]
    }

    pub(crate) fn expire(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.expires <= Instant::now())
        {
            self.pending = None;
        }
    }

    pub(crate) fn begin_resume(&mut self) -> bool {
        if !self.recovery.active() {
            return false;
        }
        self.resume_video = Some(ResumeVideo {
            since: Instant::now(),
            ready: Default::default(),
        });
        true
    }

    pub(crate) fn skip_stale_frame(&mut self, queued: Instant, msg: &Message) -> bool {
        let (Some(resume), Some(message::Union::VideoFrame(frame))) =
            (&mut self.resume_video, &msg.union)
        else {
            return false;
        };
        if queued < resume.since {
            return true;
        }
        if resume.ready.contains(&frame.display) {
            return false;
        }
        if is_keyframe(msg) {
            resume.ready.insert(frame.display);
            return false;
        }
        true
    }

    pub(crate) async fn recover(&mut self, stream: &mut Stream) -> bool {
        if !self.recovery.restore(stream).await {
            return false;
        }
        self.relay_samples = [0; 3];
        true
    }

    pub(crate) fn answer(
        &mut self,
        data: &[u8],
        hash: &Hash,
        reply: impl FnMut(Message) + Send + 'static,
    ) {
        if self.pending.is_none() {
            self.guest.answer(
                data,
                &hash.directdesk_guest,
                hash.directdesk_recovery,
                reply,
            );
        }
    }

    fn prepare(&mut self, binding: Binding, ticket: &[u8], relay_ms: u32) -> Option<()> {
        self.expire();
        if self.pending.is_some() {
            return None;
        }
        let session = binding.session()?;
        let ticket = Uuid::from_slice(ticket).ok()?;
        let guest = matches!(binding, Binding::Guest(_));
        let offer = OFFERS.lock().unwrap().remove(&(session, ticket, guest))?;
        let accepted = acceptable(relay_ms, offer.rtt);
        log::info!(
            "DirectDesk trial guest={guest} relay_ms={relay_ms} direct_ms={} accepted={accepted}",
            offer.rtt
        );
        if !accepted {
            if guest {
                self.guest.candidates.rejected();
            }
            let _ = offer.start.send(Decision::Slow(offer.rtt));
            return None;
        }
        let (send, frame) = oneshot::channel();
        let (ready, receive) = oneshot::channel();
        let receipt = Uuid::new_v4();
        offer
            .start
            .send(Decision::Preview(Trial {
                rtt: offer.rtt,
                binding: binding.clone(),
                frame,
                receipt,
                ready,
            }))
            .ok()?;
        self.pending = Some(Pending {
            binding,
            send: Some(send),
            receipt,
            ready: receive,
            expires: Instant::now() + PREVIEW_WAIT,
        });
        Some(())
    }

    pub(crate) fn preview(&mut self, frame: &Arc<Message>) {
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        if pending.send.is_some() && is_keyframe(frame) {
            if let Some(send) = pending.send.take() {
                if send.send(frame.clone()).is_err() {
                    self.pending = None;
                }
            }
        }
    }

    async fn commit(&mut self, receipt: &[u8]) -> Option<(Stream, Binding)> {
        self.expire();
        let pending = self.pending.take()?;
        if pending.send.is_some() || receipt != pending.receipt.as_bytes() {
            return None;
        }
        Some((
            timeout(FINAL_WAIT, pending.ready).await.ok()?.ok()?,
            pending.binding,
        ))
    }

    pub(crate) async fn handle(
        &mut self,
        msg: &Message,
        hash: &Hash,
        original: &mut Stream,
        send_timeout: u64,
    ) -> Outcome {
        match &msg.union {
            Some(
                message::Union::DirectdeskPrepare(ticket)
                | message::Union::DirectdeskGuestPrepare(ticket),
            ) => {
                let binding = if msg.has_directdesk_guest_prepare() {
                    guest_session(&hash.directdesk_guest)
                        .filter(|_| guest::enabled())
                        .map(Binding::Guest)
                } else {
                    Some(Binding::Private(hash.directdesk_route.to_vec()))
                };
                if original.is_secured()
                    && binding
                        .and_then(|path| self.prepare(path, ticket, self.relay_rtt()))
                        .is_some()
                {
                    Outcome::Preview
                } else {
                    Outcome::Declined
                }
            }
            Some(message::Union::DirectdeskCommit(receipt)) if original.is_secured() => {
                let next = match self.commit(receipt).await {
                    Some((stream, binding)) if binding.allowed().await => {
                        Some((stream, matches!(binding, Binding::Guest(_))))
                    }
                    _ => None,
                };
                let mut marker = Message::new();
                marker.set_directdesk_switched(if next.is_some() {
                    receipt.clone()
                } else {
                    Default::default()
                });
                if original.send(&marker).await.is_err() {
                    return Outcome::Declined;
                }
                let Some((mut next, guest)) = next else {
                    return Outcome::Declined;
                };
                self.guest = guest::Responder::default();
                next.set_send_timeout(send_timeout);
                self.recovery.install(original, next, true, guest).await;
                log::info!("DirectDesk host switched authenticated desktop");
                Outcome::Switched
            }
            _ => Outcome::Ordinary,
        }
    }
}

struct Path {
    device: Option<Uuid>,
    stream: Stream,
    nonce: Uuid,
}

async fn probe(target: &Target, device: Uuid) -> ResultType<Path> {
    let mut stream = desktop::connect(device).await?;
    stream.set_max_packet_length(65536);
    stream.send_bytes(HELLO.into()).await?;
    verify_target(&target.id, target.key, &mut stream).await?;
    let fresh = packet(&mut stream).await?;
    ensure!(
        fresh.len() == HINT_SIZE && resolve(&fresh).await == Some(device),
        "different private desktop"
    );
    let session = Uuid::from_slice(&target.tag[..16])?;
    measure(stream, Some(device), session).await
}

async fn measure(mut stream: Stream, device: Option<Uuid>, session: Uuid) -> ResultType<Path> {
    send_nonce(&mut stream, session).await?;
    for _ in 0..3 {
        let challenge = read_nonce(&mut stream).await?;
        send_nonce(&mut stream, challenge).await?;
    }
    let nonce = read_nonce(&mut stream).await?;
    Ok(Path {
        device,
        stream,
        nonce,
    })
}

impl Path {
    async fn acknowledge_decline(&mut self) {
        if matches!(self.stream, Stream::WebRTC(_)) {
            let _ = timeout(FINAL_WAIT, send_nonce(&mut self.stream, self.nonce)).await;
        }
    }

    async fn verify_frame(mut self, target: &Target) -> ResultType<Step> {
        self.stream.set_max_packet_length(16 * 1024 * 1024);
        let preview = Message::parse_from_bytes(&packet(&mut self.stream).await?)?;
        if let Some(message::Union::DirectdeskSlowMs(ms)) = preview.union {
            self.acknowledge_decline().await;
            return Ok(Step::Slow(ms));
        }
        ensure!(is_keyframe(&preview), "missing video keyframe");
        self.stream.set_max_packet_length(128);
        self.nonce = read_nonce(&mut self.stream).await?;
        send_nonce(&mut self.stream, self.nonce).await?;
        let acknowledgement = packet(&mut self.stream).await?;
        if acknowledgement.as_ref() != self.nonce.as_bytes() {
            // A refusal uses the bounded protobuf notice, never a receipt.
            ensure!(acknowledgement.len() < 16, "invalid frame acknowledgement");
            let notice = Message::parse_from_bytes(&acknowledgement)?;
            if let Some(message::Union::DirectdeskSlowMs(ms)) = notice.union {
                self.acknowledge_decline().await;
                return Ok(Step::SlowFrame(ms));
            }
            bail!("missing frame acknowledgement");
        }
        if let Some(device) = self.device {
            ensure!(
                resolve(&target.tag).await == Some(device),
                "private route changed"
            );
        } else {
            ensure!(
                guest::enabled() && target.guest.is_some(),
                "guest path disabled"
            );
        }
        self.stream.set_max_packet_length(usize::MAX);
        Ok(Step::Verified(self))
    }

    // Dispatch outstanding desktop messages before the viewer seals TCP.
    // A queued delay probe can still generate a reply after Commit.
    async fn switch(
        self,
        old: &mut Stream,
        mut dispatch: impl AsyncFnMut(&[u8], &mut Stream) -> bool,
    ) -> ResultType<Option<Self>> {
        let mut commit = Message::new();
        commit.set_directdesk_commit(self.nonce.as_bytes().to_vec().into());
        old.send(&commit).await?;
        loop {
            let bytes = packet(old).await?;
            if bytes.len() <= 64 {
                if let Some(message::Union::DirectdeskSwitched(receipt)) =
                    Message::parse_from_bytes(&bytes).ok().and_then(|m| m.union)
                {
                    if receipt.is_empty() {
                        return Ok(None);
                    }
                    ensure!(
                        receipt.as_ref() == self.nonce.as_bytes(),
                        "mismatched switch receipt"
                    );
                    return Ok(Some(self));
                }
            }
            if !dispatch(&bytes, old).await {
                bail!("desktop closed");
            }
        }
    }
}

pub(crate) struct Progress(Option<Step>);

enum Step {
    Offer(Box<guest::Offer>),
    Signal(Message),
    GuestUnavailable(guest::Failure),
    Candidate(Path),
    Verified(Path),
    Slow(u32),
    SlowFrame(u32),
    PreviewFailed(PreviewFailure),
    Inactive,
}

#[derive(Clone, Copy)]
enum PreviewFailure {
    Timeout,
    Interrupted,
    Declined,
}

enum Status {
    Ice,
    Mapped,
    PreviewFailed(PreviewFailure),
    IceFailed(guest::Failure),
    Waiting,
    Probing,
    Verifying,
    Slow(u32),
    SlowFrame(u32),
    Retry,
    Clear,
}

impl Target {
    fn report(&self, status: Status) {
        let (label, ms) = match status {
            Status::Ice => ("ice", None),
            Status::Mapped => ("ice_mapped", None),
            Status::PreviewFailed(PreviewFailure::Timeout) => ("preview_timeout", None),
            Status::PreviewFailed(PreviewFailure::Interrupted) => ("preview_interrupted", None),
            Status::PreviewFailed(PreviewFailure::Declined) => ("commit_declined", None),
            Status::IceFailed(reason) => (reason.label(), None),
            Status::Waiting => ("waiting", None),
            Status::Probing => ("probing", None),
            Status::Verifying => ("verifying", None),
            Status::Slow(ms) => ("slow", Some(ms)),
            Status::SlowFrame(ms) => ("slow_frame", Some(ms)),
            Status::Retry => ("retry", None),
            Status::Clear => ("", None),
        };
        report(&self.id, label, ms);
    }
}

pub(super) fn report(id: &str, label: &'static str, ms: Option<u32>) {
    use crate::flutter::sessions::get_session_by_peer_id;
    use hbb_common::rendezvous_proto::ConnType;

    log::info!("DirectDesk viewer trial stage={label} ms={ms:?}");
    let Some(session) = get_session_by_peer_id(id.to_owned(), ConnType::DEFAULT_CONN) else {
        return;
    };
    let delay = ms.map(|v| v.to_string()).unwrap_or_default();
    session.push_event(
        "update_quality_status",
        &[
            ("directdesk_trial", label),
            ("directdesk_rtt", delay.as_str()),
        ],
        &[],
    );
}

// Keep the future inside the session. Other select! branches can win any
// number of times, and dropping the session also releases an in-flight lease.
type Work = Pin<Box<dyn Future<Output = Progress> + Send>>;

#[derive(Default)]
pub(crate) struct Client {
    target: Option<Arc<Target>>,
    recovery: recovery::Standby,
    outages: u32,
    direct_since: Option<Instant>,
    work: Option<Work>,
    exchange: Option<guest::Exchange>,
    candidates: guest::Candidates,
    last_offer: Option<Instant>,
    guest_trial: bool,
    failures: usize,
}

fn retry_delay(failures: usize) -> Duration {
    const SECONDS: [u64; 6] = [2, 5, 10, 20, 40, 60];
    Duration::from_secs(SECONDS[failures.min(SECONDS.len() - 1)])
}

impl Client {
    pub(super) fn watch(&mut self, target: Target, paused: bool) {
        let target = Arc::new(target);
        self.target = Some(target.clone());
        if !paused {
            self.schedule(target, Duration::ZERO);
        }
    }

    // Only the local UI can send this event. The IO loop also requires the
    // original encrypted relay and its first authenticated video frame.
    #[cfg(feature = "native")]
    pub(crate) fn restore_automatic_route(&mut self, client: &impl crate::client::Interface) {
        let Some(target) = self.target.clone() else {
            return;
        };
        if self.work.is_some() || !client.get_switch_code().is_empty() {
            return;
        }
        if let Some(reason) = super::transport_restriction() {
            report(&target.id, reason, None);
            return;
        }
        let config = client.get_lch();
        let mut lc = config.write().unwrap();
        if lc.get_id() != target.id || lc.relay_once || !lc.peer_relay {
            return;
        }
        if hbb_common::config::PeerConfig::restore_automatic_route(&target.id).is_err() {
            drop(lc);
            report(&target.id, "relay_save_failed", None);
            return;
        }
        lc.refresh_relay_policy(false);
        let blocked = lc.force_relay;
        drop(lc);
        if blocked {
            report(
                &target.id,
                super::transport_restriction().unwrap_or("relay_save_failed"),
                None,
            );
            return;
        }
        target.report(Status::Probing);
        self.schedule(target, Duration::ZERO);
    }

    fn schedule(&mut self, target: Arc<Target>, after: Duration) {
        self.exchange = None;
        let candidates = self.candidates.begin();
        let last_offer = self.last_offer;
        self.work = Some(Box::pin(async move {
            sleep(after).await;
            let try_guest = target.guest.is_some() && guest::enabled();
            let mut interval = Duration::from_millis(400);
            loop {
                let found = if target.tag.len() == HINT_SIZE {
                    lookup(&target.tag).await
                } else {
                    Ok(None)
                };
                if let Ok(Some(device)) = found {
                    target.report(Status::Probing);
                    let path = timeout(MAX_PROBE, probe(&target, device)).await;
                    if let Ok(Ok(path)) = path {
                        return Progress(Some(Step::Candidate(path)));
                    }
                    if !try_guest {
                        return Progress(None);
                    }
                }
                if try_guest {
                    // Match the responder's offer throttle. An early request
                    // would be silently ignored for the full signaling timeout.
                    if let Some(sent) = last_offer {
                        sleep(guest::MIN_RETRY.saturating_sub(sent.elapsed())).await;
                    }
                    target.report(if candidates == guest::DirectCandidates::MappedIpv4 {
                        Status::Mapped
                    } else {
                        Status::Ice
                    });
                    let offer = timeout(
                        MAX_PROBE,
                        guest::Offer::start(target.trickle, candidates, target.recovery),
                    )
                    .await;
                    return Progress(Some(match offer {
                        Ok(Ok(offer)) => Step::Offer(Box::new(offer)),
                        _ => Step::GuestUnavailable(guest::Failure::Setup),
                    }));
                }
                if target.tag.len() != HINT_SIZE || found.is_err() {
                    return Progress(Some(Step::Inactive));
                }
                if interval == Duration::from_millis(400) {
                    target.report(Status::Waiting);
                }
                sleep(interval).await;
                interval = (interval * 2).min(Duration::from_secs(4));
            }
        }));
    }

    pub(crate) async fn install(&mut self, peer: &mut Stream, next: Stream) {
        if self
            .recovery
            .install(peer, next, false, self.guest_trial)
            .await
        {
            self.direct_since = Some(Instant::now());
        } else {
            self.target = None;
        }
    }

    fn retry_after_outage(&mut self) -> Duration {
        // A long, healthy connection ends the previous flapping episode.
        if self
            .direct_since
            .take()
            .is_some_and(|since| since.elapsed() >= Duration::from_secs(60))
        {
            self.outages = 0;
        }
        let pause = Duration::from_secs(2 << self.outages.min(4));
        self.outages = self.outages.saturating_add(1);
        pause
    }

    pub(crate) async fn recover(&mut self, peer: &mut Stream) -> bool {
        if !self.recovery.restore(peer).await {
            return false;
        }
        if let Some(target) = self.target.clone() {
            // Revalidate identity, RTT and a fresh keyframe on each attempt.
            // A flapping path gets a progressively longer cooling interval.
            self.candidates = guest::Candidates::default();
            self.failures = 0;
            let pause = self.retry_after_outage();
            target.report(Status::Retry);
            self.schedule(target, pause);
        }
        true
    }

    fn rejected(&mut self) {
        if self.guest_trial {
            self.candidates.rejected();
        }
    }

    pub(crate) fn receive(&mut self, bytes: &[u8]) -> bool {
        if self.exchange.is_none() || bytes.len() > 32 * 1024 + 16 {
            return false;
        }
        let Some(message::Union::DirectdeskIce(data)) = Message::parse_from_bytes(bytes)
            .ok()
            .and_then(|msg| msg.union)
        else {
            return false;
        };
        if let Some(exchange) = &mut self.exchange {
            exchange.receive(&data);
        }
        true
    }

    pub(crate) fn cancel(&mut self) {
        self.work = None;
        self.exchange = None;
        if let Some(target) = self.target.take() {
            target.report(Status::Clear);
        }
    }

    pub(crate) async fn next(&mut self) -> Progress {
        let Some(work) = &mut self.work else {
            return pending().await;
        };
        let Some(exchange) = &mut self.exchange else {
            return work.await;
        };
        hbb_common::tokio::select! {
            progress = work => progress,
            signal = exchange.next() => Progress(Some(Step::Signal(signal))),
        }
    }

    pub(crate) async fn advance(
        &mut self,
        step: Progress,
        old: &mut Stream,
        dispatch: impl AsyncFnMut(&[u8], &mut Stream) -> bool,
    ) -> ResultType<Option<(Option<Uuid>, Stream)>> {
        if !matches!(step.0, Some(Step::Signal(_))) {
            self.work = None;
            self.exchange = None;
        }
        let Some(target) = self.target.clone() else {
            return Ok(None);
        };
        match step.0 {
            Some(Step::Offer(mut offer)) => {
                old.send(&std::mem::take(&mut offer.request)).await?;
                self.last_offer = Some(Instant::now());
                let (exchange, trial) = offer.exchange(target);
                self.exchange = Some(exchange);
                self.work = Some(Box::pin(async move {
                    Progress(Some(match trial.await {
                        Ok(path) => Step::Candidate(path),
                        Err(reason) => Step::GuestUnavailable(reason),
                    }))
                }));
                return Ok(None);
            }
            Some(Step::Signal(signal)) => {
                old.send(&signal).await?;
                return Ok(None);
            }
            Some(Step::GuestUnavailable(reason)) => {
                self.candidates.failed(reason);
                target.report(Status::IceFailed(reason));
                if self.failures == 0 && reason.retry_promptly() {
                    // Keep the responder's minimum offer interval and the
                    // normal backoff after this one early retry.
                    self.failures = 1;
                    self.schedule(target, Duration::from_millis(500));
                    return Ok(None);
                }
                self.failures = self.failures.max(1);
            }
            Some(Step::Candidate(path)) => {
                self.guest_trial = path.device.is_none();
                let mut request = Message::new();
                let nonce = path.nonce.as_bytes().to_vec().into();
                if path.device.is_some() {
                    request.set_directdesk_prepare(nonce);
                } else {
                    request.set_directdesk_guest_prepare(nonce);
                }
                old.send(&request).await?;
                target.report(Status::Verifying);
                self.work = Some(Box::pin(async move {
                    let next = match timeout(PREVIEW_WAIT, path.verify_frame(&target)).await {
                        Ok(Ok(step)) => step,
                        Ok(Err(_)) => Step::PreviewFailed(PreviewFailure::Interrupted),
                        Err(_) => Step::PreviewFailed(PreviewFailure::Timeout),
                    };
                    Progress(Some(next))
                }));
                return Ok(None);
            }
            Some(Step::Verified(path)) => {
                // Only the original, authenticated transport is involved now.
                // Keep its normal timeout instead of aborting it on a trial deadline.
                if let Some(next) =
                    timeout(crate::client::SEC30, path.switch(old, dispatch)).await??
                {
                    target.report(Status::Clear);
                    log::info!("DirectDesk viewer switched authenticated desktop");
                    return Ok(Some((next.device, next.stream)));
                }
                target.report(Status::PreviewFailed(PreviewFailure::Declined));
            }
            Some(Step::Inactive) => {
                self.target = None;
                let reason = if target.guest.is_some() && !crate::get_webrtc_enabled() {
                    "relay_webrtc_off"
                } else {
                    "relay_no_offer"
                };
                report(&target.id, reason, None);
                return Ok(None);
            }
            Some(Step::Slow(ms)) => {
                self.rejected();
                target.report(Status::Slow(ms));
            }
            Some(Step::SlowFrame(ms)) => {
                self.rejected();
                target.report(Status::SlowFrame(ms));
                // Let the rejected preview expire before asking for another.
                self.failures = self.failures.max(1);
            }
            Some(Step::PreviewFailed(reason)) => {
                self.rejected();
                target.report(Status::PreviewFailed(reason));
            }
            None => target.report(Status::Retry),
        }
        self.schedule(target, retry_delay(self.failures));
        self.failures = self.failures.saturating_add(1);
        Ok(None)
    }
}
