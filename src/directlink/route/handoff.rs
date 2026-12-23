//! Promote an authenticated relay desktop without creating a second login.
//! The old channel orders the two barriers. The trial channel carries a copy
//! of a fresh keyframe and only becomes the transport of the same Connection.
use super::{advertise, desktop, lookup, resolve, verify_target, Target, HINT_SIZE};
use base::message_proto::{message, video_frame, Hash, Message};
use hbb_common::{
    anyhow::{bail, ensure, Context},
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

#[cfg(test)]
mod tests;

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

// The controlled user can withdraw exposure or switch profiles during the trial.
async fn still_allowed(tag: &[u8]) -> bool {
    tag.len() == HINT_SIZE
        && super::display_device()
            .await
            .is_some_and(|id| super::hint(id, &tag[..16]) == tag)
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
type OfferKey = (Uuid, Uuid);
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
    tag: Vec<u8>,
    frame: oneshot::Receiver<Arc<Message>>,
    receipt: Uuid,
    ready: oneshot::Sender<Stream>,
}

async fn register(stream: &mut Stream) -> ResultType<(Registration, oneshot::Receiver<Decision>)> {
    ensure!(stream.is_secured(), "private channel required");
    stream.set_max_packet_length(128);
    let current = advertise(true).await;
    ensure!(current.len() == HINT_SIZE, "private desktop disabled");
    stream.send_raw(current).await?;
    let session = read_nonce(stream).await?;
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
    let ticket = Uuid::new_v4();
    let registration = Registration((session, ticket));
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

pub(crate) async fn offer(mut stream: Stream) -> ResultType<()> {
    let (guard, start) = timeout(MAX_PROBE, register(&mut stream)).await??;
    let decision = timeout(OFFER_WAIT, start).await??;
    drop(guard);
    timeout(PREVIEW_WAIT, async {
        let trial = match decision {
            Decision::Slow(rtt) => {
                let mut notice = Message::new();
                notice.set_directdesk_slow_ms(rtt);
                return stream.send(&notice).await;
            }
            Decision::Preview(trial) => trial,
        };
        let frame = trial.frame.await?;
        #[cfg(all(test, target_os = "linux"))]
        crate::directlink::tests::wait_for_preview().await;
        ensure!(still_allowed(&trial.tag).await, "private desktop disabled");
        let started = Instant::now();
        stream.send(frame.as_ref()).await?;
        send_nonce(&mut stream, trial.receipt).await?;
        ensure!(
            read_nonce(&mut stream).await? == trial.receipt,
            "wrong frame receipt"
        );
        let delivery = started.elapsed();
        if delivery > frame_budget(trial.rtt) {
            let mut notice = Message::new();
            notice.set_directdesk_slow_ms(delivery.as_millis() as u32);
            return stream.send(&notice).await;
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
    send: Option<oneshot::Sender<Arc<Message>>>,
    receipt: Uuid,
    ready: oneshot::Receiver<Stream>,
    expires: Instant,
}

#[derive(Default)]
pub(crate) struct Host {
    pending: Option<Pending>,
    relay_samples: [u32; 3],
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

    fn prepare(&mut self, tag: &[u8], ticket: &[u8], relay_ms: u32) -> Option<()> {
        self.expire();
        if self.pending.is_some() || tag.len() != HINT_SIZE {
            return None;
        }
        let session = Uuid::from_slice(&tag[..16]).ok()?;
        let ticket = Uuid::from_slice(ticket).ok()?;
        let offer = OFFERS.lock().unwrap().remove(&(session, ticket))?;
        if !acceptable(relay_ms, offer.rtt) {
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
                tag: tag.into(),
                frame,
                receipt,
                ready,
            }))
            .ok()?;
        self.pending = Some(Pending {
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

    async fn commit(&mut self, receipt: &[u8]) -> Option<Stream> {
        self.expire();
        let pending = self.pending.take()?;
        if pending.send.is_some() || receipt != pending.receipt.as_bytes() {
            return None;
        }
        timeout(FINAL_WAIT, pending.ready).await.ok()?.ok()
    }

    pub(crate) async fn handle(
        &mut self,
        msg: &Message,
        hash: &Hash,
        original: &mut Stream,
        send_timeout: u64,
    ) -> Outcome {
        match &msg.union {
            Some(message::Union::DirectdeskPrepare(ticket)) => {
                if original.is_secured()
                    && self
                        .prepare(&hash.directdesk_route, ticket, self.relay_rtt())
                        .is_some()
                {
                    Outcome::Preview
                } else {
                    Outcome::Declined
                }
            }
            Some(message::Union::DirectdeskCommit(receipt)) if original.is_secured() => {
                let mut next = self.commit(receipt).await;
                if next.is_some() && !still_allowed(&hash.directdesk_route).await {
                    next = None;
                }
                let mut marker = Message::new();
                marker.set_directdesk_switched(if next.is_some() {
                    receipt.clone()
                } else {
                    Default::default()
                });
                if original.send(&marker).await.is_err() {
                    return Outcome::Declined;
                }
                let Some(mut next) = next else {
                    return Outcome::Declined;
                };
                next.set_send_timeout(send_timeout);
                *original = next;
                Outcome::Switched
            }
            _ => Outcome::Ordinary,
        }
    }
}

struct Path {
    device: Uuid,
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
    async fn verify_frame(mut self, target: &Target) -> ResultType<Step> {
        self.stream.set_max_packet_length(16 * 1024 * 1024);
        let preview = Message::parse_from_bytes(&packet(&mut self.stream).await?)?;
        if let Some(message::Union::DirectdeskSlowMs(ms)) = preview.union {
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
                return Ok(Step::SlowFrame(ms));
            }
            bail!("missing frame acknowledgement");
        }
        ensure!(
            resolve(&target.tag).await == Some(self.device),
            "private route changed"
        );
        self.stream.set_max_packet_length(usize::MAX);
        Ok(Step::Verified(self))
    }

    // The last controller packet on the old stream is Commit. Drain messages
    // already queued there before handing input and display over to the new one.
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
    Candidate(Path),
    Verified(Path),
    Slow(u32),
    SlowFrame(u32),
    Inactive,
}

enum Status {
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
        use crate::flutter::sessions::get_session_by_peer_id;
        use hbb_common::rendezvous_proto::ConnType;
        let Some(session) = get_session_by_peer_id(self.id.clone(), ConnType::DEFAULT_CONN) else {
            return;
        };
        let (label, ms) = match status {
            Status::Waiting => ("waiting", None),
            Status::Probing => ("probing", None),
            Status::Verifying => ("verifying", None),
            Status::Slow(ms) => ("slow", Some(ms)),
            Status::SlowFrame(ms) => ("slow_frame", Some(ms)),
            Status::Retry => ("retry", None),
            Status::Clear => ("", None),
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
}

// Keep the future inside the session. Other select! branches can win any
// number of times, and dropping the session also releases an in-flight lease.
type Work = Pin<Box<dyn Future<Output = Progress> + Send>>;

#[derive(Default)]
pub(crate) struct Client {
    target: Option<Arc<Target>>,
    work: Option<Work>,
    failures: usize,
}

fn retry_delay(failures: usize) -> Duration {
    const SECONDS: [u64; 6] = [2, 5, 10, 20, 40, 60];
    Duration::from_secs(SECONDS[failures.min(SECONDS.len() - 1)])
}

impl Client {
    pub(super) fn watch(&mut self, target: Target) {
        let target = Arc::new(target);
        self.target = Some(target.clone());
        self.schedule(target, Duration::ZERO);
    }

    fn schedule(&mut self, target: Arc<Target>, after: Duration) {
        self.work = Some(Box::pin(async move {
            sleep(after).await;
            // An absent route is a local snapshot miss, not a failed dial.
            // Keep checking while the existing EasyTier tunnel converges.
            let mut interval = Duration::from_millis(400);
            let device = loop {
                match lookup(&target.tag).await {
                    Ok(Some(id)) => break id,
                    Ok(None) if interval == Duration::from_millis(400) => {
                        target.report(Status::Waiting)
                    }
                    Ok(None) => {}
                    Err(_) => return Progress(Some(Step::Inactive)),
                }
                sleep(interval).await;
                interval = (interval * 2).min(Duration::from_secs(4));
            };
            target.report(Status::Probing);
            let path = timeout(MAX_PROBE, probe(&target, device)).await;
            Progress(path.ok().and_then(Result::ok).map(Step::Candidate))
        }));
    }

    pub(crate) fn cancel(&mut self) {
        self.work = None;
        if let Some(target) = self.target.take() {
            target.report(Status::Clear);
        }
    }

    pub(crate) async fn next(&mut self) -> Progress {
        match &mut self.work {
            Some(future) => future.await,
            None => pending().await,
        }
    }

    pub(crate) async fn advance(
        &mut self,
        step: Progress,
        old: &mut Stream,
        dispatch: impl AsyncFnMut(&[u8], &mut Stream) -> bool,
    ) -> ResultType<Option<(Uuid, Stream)>> {
        self.work = None;
        let Some(target) = self.target.clone() else {
            return Ok(None);
        };
        match step.0 {
            Some(Step::Candidate(path)) => {
                let mut request = Message::new();
                request.set_directdesk_prepare(path.nonce.as_bytes().to_vec().into());
                old.send(&request).await?;
                target.report(Status::Verifying);
                self.work = Some(Box::pin(async move {
                    let next = timeout(PREVIEW_WAIT, path.verify_frame(&target)).await;
                    Progress(next.ok().and_then(Result::ok))
                }));
                return Ok(None);
            }
            Some(Step::Verified(path)) => {
                // Only the original, authenticated transport is involved now.
                // Keep its normal timeout instead of aborting it on a trial deadline.
                if let Some(next) =
                    timeout(crate::client::SEC30, path.switch(old, dispatch)).await??
                {
                    self.target = None;
                    return Ok(Some((next.device, next.stream)));
                }
                target.report(Status::Retry);
            }
            Some(Step::Inactive) => {
                self.cancel();
                return Ok(None);
            }
            Some(Step::Slow(ms)) => target.report(Status::Slow(ms)),
            Some(Step::SlowFrame(ms)) => {
                target.report(Status::SlowFrame(ms));
                // Let the rejected preview expire before asking for another.
                self.failures = self.failures.max(1);
            }
            None => target.report(Status::Retry),
        }
        self.schedule(target, retry_delay(self.failures));
        self.failures = self.failures.saturating_add(1);
        Ok(None)
    }
}
