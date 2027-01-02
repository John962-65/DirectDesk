//! Preserve the already authenticated TCP path while the desktop uses ICE.
//! SCTP orders the desktop records in each direction. Both sides stop reading
//! SCTP at a TCP barrier and exchange the number of records actually delivered.
//! Only unacknowledged reliable records cross the barrier. Video starts again
//! with a fresh keyframe. Neither endpoint repeats login or changes authority.
use bytes::{Buf, BufMut, Bytes, BytesMut};
use hbb_common::{
    anyhow::{bail, ensure, Context},
    futures::{stream::FuturesUnordered, SinkExt, StreamExt},
    log,
    tokio::{
        self,
        sync::{mpsc, oneshot},
        task::JoinHandle,
        time::{interval, timeout, timeout_at, Instant, MissedTickBehavior},
    },
    ResultType, Stream,
};
use std::{collections::VecDeque, time::Duration};

// Leave time for the two authenticated replay barriers and the first
// keyframe on a backup path with a 100 ms round trip.
const PULSE: Duration = Duration::from_millis(30);
// A legacy peer echoes this standby challenge unchanged.
const HEALTH: u64 = 1 << 63;
const RECEIVING: u64 = 1 << 62;
// A legacy viewer simply echoes this ordinary probe. Only a host sending
// it on an authenticated standby can opt into a bounded RETURN payload.
const INPUT_BARRIER: u64 = 1 << 61;
const MAX_BARRIER_PAYLOAD: usize = 4096;
// A sudden one-way delay increase can postpone every heartbeat that was
// about to arrive. Even an immediate standby echo only describes the other
// direction. Allow one 135 ms queue step and the next pulse before moving.
const QUICK_GAP: Duration = Duration::from_millis(180);
// A 12 FPS software stream needs 250 ms for four changed frames. Keep
// the separate freshness test so a recent animation cannot arm an idle link.
const VIDEO_WINDOW: Duration = Duration::from_millis(340);
const MOTION_SAMPLES: usize = 4;
const STALL: Duration = Duration::from_millis(900);
// Allow a one-second burst plus a low-RTT SCTP retry and a missed pulse.
// Use a deadline independent of the pulse to bound hard-outage recovery.
// Explicit EOF and failed writes still go directly to the recovery barrier.
const SILENCE: Duration = Duration::from_millis(1450);
const RESUME_LIMIT: Duration = Duration::from_secs(5);
const MAX_RECORDS: usize = 1024;
const MAX_REPLAY: usize = 2 * 1024 * 1024;
// One compressed screenshot can exceed the normal journal budget. Reserve
// space only for clipboard records so key and pointer events remain replayable.
const MAX_CLIPBOARD_REPLAY: usize = 8 * 1024 * 1024;
const RECORD: u8 = 1;
const HEARTBEAT: u8 = 2;
const RETURN: u8 = 3;
const PROBE: u8 = 4;
const REPLY: u8 = 5;
const READY: &[u8] = b"DD standby 1";

struct Liveness {
    received: Instant,
    byte_progress: Option<u64>,
    challenge: u64,
    pending: bool,
    asymmetric: bool,
    pending_input: Option<u64>,
    motion_bytes: usize,
    recent_video: VecDeque<Instant>,
    established: bool,
}

impl Liveness {
    fn new(now: Instant) -> Self {
        Self {
            received: now,
            byte_progress: None,
            challenge: HEALTH,
            pending: false,
            asymmetric: false,
            pending_input: None,
            motion_bytes: 0,
            recent_video: VecDeque::with_capacity(MOTION_SAMPLES),
            established: false,
        }
    }

    fn progress(&mut self, now: Instant) {
        self.received = now;
        self.pending = false;
        self.asymmetric = false;
        self.motion_bytes = 0;
        self.established = true;
    }

    // A keyframe can span multiple heartbeat intervals. Inspect partial
    // reads before processing either a timeout or a standby reply.
    fn observe_bytes(&mut self, current: Option<u64>, now: Instant) -> bool {
        if self.byte_progress == current {
            return false;
        }
        self.byte_progress = current;
        self.progress(now);
        true
    }

    // Track both viewing and sending. If the last ACK was lost, the
    // producer can stop before any more frames reach the send queue.
    fn observe_video(&mut self, data: &[u8], now: Instant) {
        if data.len() < 384 || data.first() != Some(&0x32) {
            return;
        }
        if self.recent_video.len() == MOTION_SAMPLES {
            self.recent_video.pop_front();
        }
        self.recent_video.push_back(now);
    }

    fn moving(&self) -> bool {
        self.recent_video.len() == MOTION_SAMPLES
            && self
                .received
                .saturating_duration_since(self.recent_video[0])
                <= VIDEO_WINDOW
            && self
                .received
                .saturating_duration_since(self.recent_video[MOTION_SAMPLES - 1])
                <= 2 * PULSE
    }

    fn sent(&mut self, data: &[u8], sequence: u64, now: Instant) {
        self.observe_video(data, now);
        // Mouse (10), key (15), touch (26). The encoder keeps refreshing
        // an idle screen even when both directions are temporarily silent.
        let input = reliable_input(data) || matches!(data, [0xda, 0x02, ..]);
        // A changing desktop also needs fast recovery during a complete
        // outage. Count new media only after two missed heartbeats, keeping
        // the longer grace period for idle links with a frame in flight.
        if data.first() == Some(&0x32) && self.age(now) >= 2 * PULSE {
            // The encoder can send ten tiny repeats on an idle desktop.
            // Budget their bytes separately from a real burst of motion.
            self.motion_bytes = self.motion_bytes.saturating_add(data.len());
        }
        // A heartbeat or a late fragment of an earlier frame proves receive
        // progress, but it cannot acknowledge a key pressed during the cut.
        // Keep the short deadline until the last input sequence is covered.
        if input {
            self.pending_input = Some(sequence);
        }
    }

    fn acknowledge(&mut self, through: u64) {
        if self
            .pending_input
            .is_some_and(|sequence| sequence <= through)
        {
            self.pending_input = None;
        }
    }

    fn age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.received)
    }

    fn probe(&mut self, now: Instant) -> Option<u64> {
        if !self.established || self.pending || self.age(now) < 2 * PULSE {
            return None;
        }
        self.pending = true;
        self.challenge += 1;
        Some(self.challenge)
    }

    // A delayed standby probe can cross a video burst that has already
    // reached its destination. Only its originator can tell whether the
    // receive gap is still open. Its challenge expires on byte progress.
    fn answer(&self, seq: u64, now: Instant) -> u64 {
        if seq & HEALTH != 0 && self.established && self.age(now) < 2 * PULSE {
            seq | RECEIVING
        } else {
            seq
        }
    }

    fn reply(&mut self, seq: u64) {
        if self.pending && seq == (self.challenge | RECEIVING) {
            self.asymmetric = true;
        }
    }

    fn stall_deadline(&self) -> Option<Instant> {
        if !self.established {
            return None;
        }
        if self.moving()
            || self.asymmetric
            || self.pending_input.is_some()
            || self.motion_bytes >= 8 * 1024
        {
            Some(self.received + QUICK_GAP)
        } else {
            None
        }
    }

    fn stalled(&self, now: Instant) -> bool {
        self.stall_deadline().is_some_and(|at| now >= at)
    }

    // A heartbeat is paced by writes. Detect losses relative to the last
    // received byte instead, without waiting for another heartbeat tick.
    fn next_check(&self, silence: Instant) -> Instant {
        if self.established && !self.pending {
            silence.min(self.received + 2 * PULSE)
        } else {
            self.stall_deadline().map_or(silence, |at| at.min(silence))
        }
    }
}

#[derive(Default)]
pub(super) struct Standby {
    worker: Option<JoinHandle<ResultType<Stream>>>,
    samples: Option<mpsc::Sender<u32>>,
}

impl Drop for Standby {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

impl Standby {
    pub fn active(&self) -> bool {
        self.worker.is_some()
    }

    pub fn sample(&self, delay_ms: u32) {
        if let Some(tx) = &self.samples {
            // A stale measurement loses its value when the worker is busy.
            let _ = tx.try_send(delay_ms);
        }
    }

    pub async fn install(
        &mut self,
        original: &mut Stream,
        next: Stream,
        host: bool,
        guest: bool,
    ) -> bool {
        let relay = std::mem::replace(original, next);
        if !original.is_secured() || !relay.is_secured() || !matches!(relay, Stream::Tcp(_)) {
            return false;
        }
        let (to_network, outgoing) = mpsc::channel(8);
        let (incoming, to_desktop) = mpsc::channel(8);
        let direct = match original {
            Stream::WebRTC(rtc) if rtc.recovery => {
                let direct = Stream::WebRTC(rtc.clone());
                rtc.attach_desktop(to_network, to_desktop);
                direct
            }
            Stream::Tcp(_) if guest => {
                let Some(direct) = original.take_desktop_tcp(to_network, to_desktop) else {
                    return false;
                };
                direct
            }
            _ => return false,
        };
        let (tx, samples) = mpsc::channel(1);
        self.samples = host.then_some(tx);
        let (started, confirmed) = oneshot::channel();
        self.worker = Some(tokio::spawn(run(
            direct,
            relay,
            outgoing,
            incoming,
            samples,
            (!host).then_some(started),
        )));
        // The first validated envelope from the host also acknowledges the
        // switch. Keep the viewer's busy state until then, with a short cap
        // so a failed handoff can still reach the desktop recovery loop.
        if !host {
            let _ = timeout(STALL, confirmed).await;
        }
        true
    }

    // next() is cancelled by other desktop events. EOF is the single
    // irreversible hand-off point, after all queued deliveries were read.
    pub async fn restore(&mut self, stream: &mut Stream) -> bool {
        let Some(mut worker) = self.worker.take() else {
            return false;
        };
        self.samples = None;
        match stream {
            Stream::WebRTC(rtc) => rtc.detach_desktop(),
            Stream::Desktop(queue) => queue.detach(),
            _ => return false,
        }
        match timeout(RESUME_LIMIT, &mut worker).await {
            Ok(Ok(Ok(relay))) => {
                *stream = relay;
                log::info!("DirectDesk resumed authenticated relay");
                true
            }
            _ => {
                worker.abort();
                false
            }
        }
    }
}

#[derive(Default)]
struct Journal {
    sent: u64,
    delivered: u64,
    acknowledged: u64,
    bytes: usize,
    clipboard_bytes: usize,
    pending: VecDeque<(u64, Bytes)>,
}

// The protobuf Message oneof uses length-delimited fields 6 and 11 for
// video and audio. Keep input, clipboard, file and session state ordered.
fn ephemeral(data: &[u8]) -> bool {
    // A v2 key-up snapshot is safe to replay across a handoff. A held
    // stick, button, or key must be renewed by a fresh viewer sample.
    matches!(data, [0x32 | 0x5a, ..] | [0xda, 0x02, ..]) && !mapped_release(data)
}

fn mapped_release(data: &[u8]) -> bool {
    matches!(data, [0xda, 0x02, 5, 2, 0, 0, 0, 0])
}

fn reliable_input(data: &[u8]) -> bool {
    matches!(data, [0x52 | 0x7a, ..] | [0xd2, 0x01, ..]) || mapped_release(data)
}

fn clipboard(data: &[u8]) -> bool {
    // Message.clipboard (16) and multi_clipboards (28), length-delimited.
    matches!(data, [0x82 | 0xe2, 0x01, ..])
}

fn envelope(kind: u8, delivered: u64, data: &[u8]) -> Bytes {
    let mut buf = BytesMut::with_capacity(9 + data.len());
    buf.put_u8(kind);
    buf.put_u64(delivered);
    buf.extend_from_slice(data);
    buf.freeze()
}

impl Journal {
    fn clear_pending(&mut self) {
        self.pending.clear();
        self.bytes = 0;
        self.clipboard_bytes = 0;
    }

    fn record(&mut self, data: Bytes, protected: bool) -> Option<Bytes> {
        // Controller reports are complete snapshots. Never replay a stale
        // stick position or button press after a transport switch.
        let retain = protected && !ephemeral(&data);
        if retain {
            let available = if clipboard(&data) {
                MAX_CLIPBOARD_REPLAY - self.clipboard_bytes
            } else {
                MAX_REPLAY - self.bytes
            };
            if data.len() > available || self.pending.len() >= MAX_RECORDS {
                return None;
            }
        }
        let frame = envelope(RECORD, self.delivered, &data);
        self.sent += 1;
        if retain {
            if clipboard(&data) {
                self.clipboard_bytes += data.len();
            } else {
                self.bytes += data.len();
            }
            self.pending.push_back((self.sent, data));
        }
        Some(frame)
    }

    // Send a prefix of the journal with the viewer's barrier. Keep it in the
    // journal until the host confirms delivery. On crossed barriers, the host
    // has already sent its final count and the ordinary replay wins instead.
    fn return_packet(&self, allow_input: bool) -> Bytes {
        let mut payload = BytesMut::new();
        let mut has_input = false;
        if allow_input {
            for (seq, record) in &self.pending {
                if record.is_empty() || payload.len() + 10 + record.len() > MAX_BARRIER_PAYLOAD {
                    break;
                }
                payload.put_u64(*seq);
                payload.put_u16(record.len() as u16);
                payload.extend_from_slice(record);
                has_input |= reliable_input(record);
            }
        }
        envelope(
            RETURN,
            self.delivered,
            if has_input { &payload } else { &[] },
        )
    }

    // Direct reads stop at RETURN. A missing ACK can leave an event in both
    // transports. Advance the receipt only for newly queued records, so a busy
    // desktop still receives the remaining suffix via normal replay.
    fn accept_prefix(
        &mut self,
        mut payload: BytesMut,
        incoming: &mpsc::Sender<BytesMut>,
    ) -> ResultType<()> {
        let mut previous = 0;
        while !payload.is_empty() {
            ensure!(payload.len() >= 10, "truncated recovery prefix");
            let sequence = payload.get_u64();
            let len = usize::from(payload.get_u16());
            ensure!(
                sequence > previous && len > 0 && len <= payload.len(),
                "invalid recovery prefix"
            );
            previous = sequence;
            let data = payload.split_to(len);
            ensure!(!ephemeral(&data), "unexpected media in recovery prefix");
            if sequence > self.delivered {
                if incoming.try_send(data).is_err() {
                    break;
                }
                self.delivered = sequence;
            }
        }
        Ok(())
    }

    fn acknowledge(&mut self, count: u64) -> ResultType<()> {
        ensure!(
            (self.acknowledged..=self.sent).contains(&count),
            "invalid desktop acknowledgement"
        );
        self.acknowledged = count;
        while self
            .pending
            .front()
            .is_some_and(|(sequence, _)| *sequence <= count)
        {
            let (_, data) = self.pending.pop_front().unwrap();
            if clipboard(&data) {
                self.clipboard_bytes -= data.len();
            } else {
                self.bytes -= data.len();
            }
        }
        Ok(())
    }

    fn receive(&mut self, mut data: BytesMut) -> ResultType<Option<BytesMut>> {
        ensure!(data.len() >= 9, "short desktop record");
        let kind = data.get_u8();
        self.acknowledge(data.get_u64())?;
        match kind {
            RECORD => {
                self.delivered += 1;
                Ok(Some(data))
            }
            HEARTBEAT if data.is_empty() => Ok(None),
            _ => bail!("unexpected desktop record"),
        }
    }
}

// Only the host supplies samples, one per native TestDelay response.
// A healthy direct path needs no extra probes on the paid relay.
#[derive(Default)]
struct Quality {
    sequence: u64,
    pending: Option<(Instant, u32)>,
    faster: u8,
}

impl Quality {
    fn probe(&mut self, direct_ms: u32, now: Instant) -> Option<u64> {
        if self.pending.take().is_some() || direct_ms < 180 {
            self.faster = 0;
        }
        if direct_ms < 180 {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.pending = Some((now, direct_ms));
        Some(self.sequence)
    }

    fn reply(&mut self, sequence: u64, now: Instant) -> bool {
        if sequence != self.sequence {
            return false;
        }
        let Some((sent, direct_ms)) = self.pending.take() else {
            return false;
        };
        let relay = now.saturating_duration_since(sent).as_millis();
        let margin = (direct_ms / 4).max(60);
        if relay + u128::from(margin) < u128::from(direct_ms) {
            self.faster += 1;
        } else {
            self.faster = 0;
        }
        self.faster >= 3
    }
}

// The viewer can still answer an in-flight TestDelay on TCP while it
// drains the switch receipt. Deliver these replies before the first
// WebRTC record. READY ends that prelude, even when there are no replies.
async fn seal(relay: &mut Stream, incoming: &mpsc::Sender<BytesMut>, host: bool) -> ResultType<()> {
    if !host {
        return relay.send_raw(READY.to_vec()).await;
    }
    loop {
        let data = super::packet(relay).await?;
        if data == READY {
            return Ok(());
        }
        incoming.send(data).await?;
    }
}

// READY follows any final TCP replies, but can be lost with the relay.
// An authenticated SCTP record proves the viewer already crossed the
// barrier. Hold that record while draining the older replies and bound
// this last wait independently of the (longer) relay recovery timeout.
async fn start_paths(
    relay: &mut Stream,
    incoming: &mpsc::Sender<BytesMut>,
    host: bool,
    first: impl std::future::Future<Output = Option<std::io::Result<BytesMut>>>,
) -> (bool, Option<BytesMut>) {
    let limit = if host { RESUME_LIMIT } else { STALL };
    let prelude = timeout(limit, seal(relay, incoming, host));
    tokio::pin!(prelude);
    tokio::select! {
        biased;
        ready = &mut prelude => (matches!(ready, Ok(Ok(()))), None),
        Some(Ok(data)) = first, if host => {
            let ready = matches!(timeout(STALL, prelude).await, Ok(Ok(Ok(()))));
            (ready, Some(data))
        }
    }
}

async fn control(relay: &mut Stream) -> ResultType<(u8, u64, BytesMut)> {
    let mut record = super::packet(relay).await?;
    ensure!(
        record.len() == 9
            || ((10..=9 + MAX_BARRIER_PAYLOAD).contains(&record.len()) && record[0] == RETURN),
        "invalid standby packet"
    );
    Ok((record.get_u8(), record.get_u64(), record))
}

async fn read_barrier(relay: &mut Stream) -> ResultType<u64> {
    loop {
        // Our final delivery count is already on the wire. Discard any
        // crossed prefix: the peer will replay past the count we sent.
        let (kind, value, _) = control(relay).await?;
        match kind {
            RETURN => return Ok(value),
            PROBE | REPLY => continue,
            _ => bail!("invalid recovery barrier"),
        }
    }
}

async fn send_control(relay: &mut Stream, kind: u8, value: u64) -> bool {
    let bytes = envelope(kind, value, &[]).to_vec();
    matches!(timeout(STALL, relay.send_raw(bytes)).await, Ok(Ok(())))
}

enum DirectEvent {
    Packet(Option<std::io::Result<BytesMut>>),
    Flushed,
    WriteFailed,
}

// Keep TCP's framed reader and writer together. The existing codec owns
// partially received packets and partially written frames across select!
// cancellations. Queue exactly one frame before polling both directions.
async fn direct_event(stream: &mut Stream, flush_by: Option<Instant>) -> DirectEvent {
    use std::{
        future::{poll_fn, Future},
        pin::pin,
        task::Poll,
    };
    if let (Stream::Tcp(tcp), Some(deadline)) = (&mut *stream, flush_by) {
        let event = poll_fn(|cx| {
            // A busy reverse channel may always have a packet ready. Enforce
            // the original send deadline even when timeout_at polls I/O first.
            if Instant::now() >= deadline {
                return Poll::Ready(DirectEvent::WriteFailed);
            }
            match tcp.0.poll_flush_unpin(cx) {
                Poll::Ready(Ok(())) => Poll::Ready(DirectEvent::Flushed),
                Poll::Ready(Err(_)) => Poll::Ready(DirectEvent::WriteFailed),
                Poll::Pending => pin!(tcp.next()).poll(cx).map(DirectEvent::Packet),
            }
        });
        return timeout_at(deadline, event)
            .await
            .unwrap_or(DirectEvent::WriteFailed);
    }
    DirectEvent::Packet(stream.next().await)
}

fn receive_progress(stream: &Stream) -> Option<u64> {
    match stream {
        // A single TCP video frame can take longer than a heartbeat. The
        // framed reader appends to this buffer until it has a full record.
        Stream::Tcp(tcp) => Some(tcp.read_buffer().len() as u64),
        _ => stream.rx_progress(),
    }
}

async fn run(
    mut direct: Stream,
    mut relay: Stream,
    mut outgoing: mpsc::Receiver<Bytes>,
    incoming: mpsc::Sender<BytesMut>,
    mut samples: mpsc::Receiver<u32>,
    mut started: Option<oneshot::Sender<()>>,
) -> ResultType<Stream> {
    let host = started.is_none();
    let (mut backup, first) = start_paths(&mut relay, &incoming, host, direct.next()).await;
    if host && backup {
        backup = send_control(&mut relay, PROBE, INPUT_BARRIER).await;
    }
    let mut allow_input = false;
    let mut health = Liveness::new(Instant::now());
    let mut quality = Quality::default();
    let mut journal = Journal::default();
    if let Some(data) = first {
        health.progress(Instant::now());
        if let Some(message) = journal.receive(data)? {
            timeout(RESUME_LIMIT, incoming.send(message)).await??;
        }
    }
    let mut tick = interval(PULSE);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_keep = Instant::now();
    // The marker on the relay can take longer than a direct round trip.
    let mut deadline = Instant::now() + Duration::from_secs(4);
    health.byte_progress = receive_progress(&direct);
    let mut oversized = None;
    let mut peer_return = None;
    direct.set_send_timeout(SILENCE.as_millis() as u64);
    // Only one frame at a time may own either transport's send gate.
    let mut writes = FuturesUnordered::new();
    let mut flush_by = None;
    let mut last_write = None;
    let cause = loop {
        let writable = writes.is_empty() && flush_by.is_none();
        let send = tokio::select! {
            _ = incoming.closed() => bail!("desktop closed"),
            Some(result) = writes.next(), if !writes.is_empty() => {
                if ResultType::<()>::is_err(&result) {
                    break "write_failed";
                }
                last_write = Some(Instant::now());
                continue;
            }
            result = control(&mut relay), if backup => {
                match result {
                    Ok((RETURN, ack, prefix)) => {
                        journal.acknowledge(ack)?;
                        ensure!(host || prefix.is_empty(), "unexpected recovery prefix");
                        journal.accept_prefix(prefix, &incoming)?;
                        peer_return = Some(ack);
                        break "peer_requested";
                    }
                    Ok((PROBE, seq, _)) => {
                        if !host && seq == INPUT_BARRIER {
                            allow_input = true;
                            continue;
                        }
                        let answer = health.answer(seq, Instant::now());
                        backup = send_control(&mut relay, REPLY, answer).await;
                    }
                    Ok((REPLY, seq, _)) => {
                        let now = Instant::now();
                        if health.observe_bytes(receive_progress(&direct), now) {
                            deadline = now + SILENCE;
                        }
                        health.reply(seq);
                        if health.stalled(now) {
                            break "interactive_stall";
                        }
                        if quality.reply(seq, now) {
                            break "faster_relay";
                        }
                    }
                    _ => backup = false,
                }
                if !backup {
                    log::info!("DirectDesk standby unavailable, keeping direct stream");
                    journal.clear_pending();
                }
                continue;
            }
            Some(delay_ms) = samples.recv(), if backup && host => {
                if let Some(seq) = quality.probe(delay_ms, Instant::now()) {
                    backup = send_control(&mut relay, PROBE, seq).await;
                    if !backup {
                        journal.clear_pending();
                    }
                    last_keep = Instant::now();
                }
                continue;
            }
            event = direct_event(&mut direct, flush_by) => {
                let data = match event {
                    DirectEvent::Packet(Some(Ok(data))) => data,
                    DirectEvent::Packet(Some(Err(_))) => break "read_failed",
                    DirectEvent::Packet(None) => break "closed",
                    DirectEvent::WriteFailed => break "write_failed",
                    DirectEvent::Flushed => {
                        last_write = Some(Instant::now());
                        flush_by = None;
                        continue;
                    }
                };
                if let Some(message) = journal.receive(data)? {
                    health.observe_video(&message, Instant::now());
                    timeout(RESUME_LIMIT, incoming.send(message)).await??;
                }
                health.acknowledge(journal.acknowledged);
                health.progress(Instant::now());
                if let Some(started) = started.take() {
                    let _ = started.send(());
                }
                health.byte_progress = receive_progress(&direct);
                deadline = Instant::now() + SILENCE;
                continue;
            }
            msg = outgoing.recv(), if writable => {
                let data = msg.context("desktop closed")?;
                let Some(frame) = journal.record(data.clone(), backup) else {
                    oversized = Some(data);
                    break "journal_full";
                };
                health.sent(&data, journal.sent, Instant::now());
                frame
            }
            _ = tokio::time::sleep_until(health.next_check(deadline)), if backup => {
                let now = Instant::now();
                if health.observe_bytes(receive_progress(&direct), now) {
                    deadline = now + SILENCE;
                } else if now >= deadline {
                    break "no_progress";
                } else if health.stalled(now) {
                    break "interactive_stall";
                } else if let Some(seq) = health.probe(now) {
                    backup = send_control(&mut relay, PROBE, seq).await;
                    if !backup {
                        journal.clear_pending();
                    }
                    last_keep = now;
                }
                continue;
            }
            _ = tick.tick() => {
                let now = Instant::now();
                if health.observe_bytes(receive_progress(&direct), now) {
                    deadline = now + SILENCE;
                }
                if !writable {
                    continue;
                }
                if backup && last_keep.elapsed() >= Duration::from_secs(12) {
                    if !send_control(&mut relay, PROBE, 0).await {
                        backup = false;
                        journal.clear_pending();
                    }
                    last_keep = Instant::now();
                }
                if last_write.is_some_and(|at: Instant| at.elapsed() < PULSE / 2) {
                    continue;
                }
                envelope(HEARTBEAT, journal.delivered, &[])
            }
        };
        match &mut direct {
            Stream::WebRTC(rtc) => {
                let mut writer = rtc.clone();
                writes.push(async move { writer.send_bytes(send).await });
            }
            Stream::Tcp(tcp) => {
                // The previous frame has already flushed. Feed encodes once
                // without waiting for the peer's receive window to reopen.
                if tcp.queue_desktop_frame(&send).await.is_err() {
                    break "write_failed";
                }
                flush_by = Some(Instant::now() + SILENCE);
            }
            _ => bail!("unexpected direct transport"),
        }
    };
    drop(writes);
    drop(direct);
    log::info!("DirectDesk direct path ended cause={cause} standby={backup}");
    ensure!(backup, "both desktop paths unavailable");
    // Every direct delivery has been queued. Let the session drain them
    // and start a fresh capture while both barriers are still in flight.
    // The real relay stays here until both sides confirm their counters.
    drop(incoming);
    timeout(RESUME_LIMIT, async {
        relay
            .send_raw(
                journal
                    .return_packet(allow_input && peer_return.is_none())
                    .to_vec(),
            )
            .await?;
        let ack = match peer_return {
            Some(ack) => ack,
            None => read_barrier(&mut relay).await?,
        };
        journal.acknowledge(ack)?;
        for (_, record) in journal.pending {
            relay.send_raw(record.to_vec()).await?;
        }
        if let Some(record) = oversized {
            relay.send_raw(record.to_vec()).await?;
        }
        while let Some(data) = outgoing.recv().await {
            if !ephemeral(&data) {
                relay.send_raw(data.to_vec()).await?;
            }
        }
        Ok(relay)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_timer_follows_receive_progress_and_sleeps_after_probing_idle_paths() {
        let start = Instant::now();
        let mut path = Liveness::new(start);
        let silence = start + SILENCE;
        assert_eq!(path.next_check(silence), silence);
        let last = start + Duration::from_millis(16);
        path.progress(last);
        let probe = last + 2 * PULSE;
        assert_eq!(path.next_check(silence), probe);
        assert!(path.probe(probe).is_some());
        assert_eq!(path.next_check(silence), silence);
        path.sent(&[0x7a], 1, probe);
        assert_eq!(path.next_check(silence), last + QUICK_GAP);
        path.progress(probe);
        assert_eq!(path.next_check(silence), probe + 2 * PULSE);
        assert_eq!(path.next_check(probe + PULSE), probe + PULSE);
    }

    #[test]
    fn fast_barrier_requires_stalled_input_or_a_fresh_asymmetric_reply() {
        let now = Instant::now();
        let mut rx = Liveness::new(now);
        let gap = now + QUICK_GAP;
        assert_eq!(rx.probe(gap), None);
        rx.progress(now);
        assert_eq!(rx.probe(now + PULSE), None);
        let seq = rx.probe(gap).unwrap();
        assert_eq!(rx.probe(gap), None);
        rx.reply(seq);
        rx.sent(&[0x32], 1, now);
        assert!(!rx.stalled(now + Duration::from_secs(1)));
        rx.progress(gap);
        let next = rx.probe(gap + QUICK_GAP).unwrap();
        rx.reply(seq | RECEIVING);
        assert!(!rx.stalled(gap + QUICK_GAP));
        let mut peer = Liveness::new(now);
        peer.progress(gap + QUICK_GAP);
        rx.reply(peer.answer(next, gap + QUICK_GAP));
        assert!(rx.stalled(gap + QUICK_GAP));
        for event in [&[0x52][..], &[0x7a], &[0xd2, 1]] {
            rx.progress(now);
            rx.sent(event, 2, now);
            assert!(!rx.stalled(gap - Duration::from_millis(1)));
            assert!(rx.stalled(gap));
            rx.acknowledge(2);
            rx.progress(gap);
            assert!(!rx.stalled(gap + QUICK_GAP));
        }
    }

    #[test]
    fn late_progress_does_not_retire_newer_input_during_a_duplex_cut() {
        let now = Instant::now();
        let mut path = Liveness::new(now);
        path.progress(now);
        path.sent(&[0x52], 3, now);
        path.sent(&[0x7a], 4, now + PULSE);
        path.acknowledge(3);
        let last_byte = now + 2 * PULSE;
        path.progress(now + PULSE);
        path.progress(last_byte);
        let probe = last_byte + 2 * PULSE;
        assert!(path.probe(probe).is_some());
        let due = last_byte + QUICK_GAP;
        assert_eq!(path.next_check(now + SILENCE), due);
        assert!(!path.stalled(due - Duration::from_millis(1)));
        assert!(path.stalled(due));
        path.acknowledge(4);
        path.progress(due);
        assert!(!path.stalled(due + QUICK_GAP));
    }

    #[test]
    fn duplex_outage_only_accelerates_after_a_new_frame_or_input() {
        let now = Instant::now();
        let mut path = Liveness::new(now);
        path.progress(now);
        path.sent(&[0x32], 1, now + PULSE);
        path.sent(&[0x5a], 2, now + QUICK_GAP);
        assert!(!path.stalled(now + QUICK_GAP));
        for sequence in 3..=12 {
            path.sent(&[0x32; 128], sequence, now + QUICK_GAP);
        }
        assert!(!path.stalled(now + QUICK_GAP));
        path.sent(&[0x32; 8192], 13, now + QUICK_GAP);
        assert!(path.stalled(now + QUICK_GAP));
        path.progress(now + QUICK_GAP);
        assert!(!path.stalled(now + 2 * QUICK_GAP));
    }

    #[test]
    fn continuous_motion_survives_a_blocked_producer_but_not_an_idle_gap() {
        let now = Instant::now();
        let mut path = Liveness::new(now);
        let frame = [0x32; 512];
        for i in 0..4 {
            let at = now + i * PULSE;
            path.progress(at);
            path.observe_video(&frame, at);
        }
        let last = now + 3 * PULSE;
        assert!(!path.stalled(last + 2 * PULSE));
        assert!(path.stalled(last + QUICK_GAP));
        path.progress(last + 3 * PULSE);
        assert!(!path.stalled(last + 3 * PULSE + QUICK_GAP));
        for i in 1..=10 {
            path.progress(last + i * PULSE);
            path.observe_video(&[0x32; 150], last + i * PULSE);
        }
        assert!(!path.stalled(last + Duration::from_secs(1)));
    }

    #[test]
    fn slow_video_uses_the_fast_barrier_only_while_frames_are_fresh() {
        let now = Instant::now();
        let mut path = Liveness::new(now);
        for i in 0..4 {
            let at = now + Duration::from_millis(85 * i);
            path.observe_video(&[0x32; 512], at);
            path.progress(at);
        }
        let last = now + Duration::from_millis(255);
        assert!(!path.stalled(last + 2 * PULSE));
        assert!(path.stalled(last + QUICK_GAP));
        path.progress(last + Duration::from_millis(70));
        assert!(!path.stalled(last + Duration::from_millis(300)));
    }

    #[test]
    fn a_fast_standby_does_not_mistake_a_latency_step_for_an_outage() {
        let start = Instant::now();
        for (moving, input) in [(false, false), (true, false), (false, true)] {
            let mut path = Liveness::new(start);
            for i in 0..4 {
                let at = start + i * PULSE;
                path.progress(at);
                if moving {
                    path.observe_video(&[0x32; 1200], at);
                }
            }
            let last = path.received;
            if input {
                path.sent(&[0x7a], 1, last);
            }
            let seq = path.probe(last + 2 * PULSE).unwrap();
            path.reply(seq | RECEIVING);
            // A heartbeat in flight moves behind a newly queued 135 ms delay.
            let arrived = last + PULSE + Duration::from_millis(135);
            assert!(!path.stalled(arrived));
            assert!(path.stalled(last + Duration::from_millis(200)));
            path.progress(arrived);
            path.acknowledge(1);
            assert!(!path.stalled(last + Duration::from_millis(200)));
        }
    }

    #[test]
    fn delayed_standby_probe_cannot_retire_a_busy_video_path() {
        let start = Instant::now();
        let mut viewer = Liveness::new(start);
        let mut host = Liveness::new(start);
        viewer.progress(start);
        host.progress(start);
        let seq = viewer.probe(start + 2 * PULSE).unwrap();
        host.sent(&[0x32; 1024], 5, start);
        let later = start + 3 * PULSE;
        host.progress(later);
        assert_eq!(host.answer(7, later), 7);
        let answer = host.answer(seq, later);
        assert_eq!(answer, seq | RECEIVING);
        assert_eq!(host.answer(seq, later + 2 * PULSE), seq);

        // The delayed video arrives before its older standby reply.
        assert!(viewer.observe_bytes(Some(128), later));
        assert!(!viewer.observe_bytes(Some(128), later + PULSE));
        viewer.reply(answer);
        assert!(!viewer.stalled(later + QUICK_GAP));

        // With a fresh unanswered gap the same signal confirms a one-way cut.
        let probe_at = later + 2 * PULSE;
        let next = viewer.probe(probe_at).unwrap();
        host.progress(probe_at);
        viewer.reply(host.answer(next, probe_at));
        assert!(viewer.stalled(later + QUICK_GAP));
    }

    async fn tcp_pair() -> (Stream, Stream) {
        use tokio::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).await.unwrap();
        let (server, peer) = listener.accept().await.unwrap();
        (Stream::from(client, addr), Stream::from(server, peer))
    }

    fn encrypted_duplex() -> (hbb_common::tcp::FramedStream, hbb_common::tcp::FramedStream) {
        use hbb_common::{sodiumoxide::crypto::secretbox, tcp::FramedStream};
        let address = (std::net::Ipv4Addr::LOCALHOST, 0).into();
        let (a, b) = tokio::io::duplex(256);
        let mut producer = FramedStream::from(a, address);
        let mut viewer = FramedStream::from(b, address);
        let key = secretbox::gen_key();
        producer.set_key(key.clone());
        viewer.set_key(key);
        (producer, viewer)
    }

    #[tokio::test]
    async fn ready_reverse_input_cannot_extend_a_blocked_video_deadline() {
        let (mut producer, mut viewer) = encrypted_duplex();
        let video = vec![0x32; 65536];
        producer.queue_desktop_frame(&video).await.unwrap();
        assert!(producer.queue_desktop_frame(&video).await.is_err());
        let mut stream = Stream::Tcp(producer);
        viewer.send_raw(vec![1]).await.unwrap();
        viewer.send_raw(vec![2]).await.unwrap();
        assert!(matches!(
            direct_event(&mut stream, Some(Instant::now() + STALL)).await,
            DirectEvent::Packet(Some(Ok(data))) if data[..] == [1]
        ));
        assert!(matches!(
            direct_event(&mut stream, Some(Instant::now())).await,
            DirectEvent::WriteFailed
        ));
    }

    #[tokio::test]
    async fn tcp_video_backpressure_keeps_encrypted_input_and_frame_order() {
        use hbb_common::futures::FutureExt;
        let (mut producer, mut viewer) = encrypted_duplex();
        // Retain the existing stream's framing and counters across the upgrade.
        viewer.send_raw(b"preview".to_vec()).await.unwrap();
        assert_eq!(producer.next().await.unwrap().unwrap(), b"preview"[..]);
        let (mut standby, relay) = tcp_pair().await;
        standby.send_raw(READY.to_vec()).await.unwrap();
        let (tx, outgoing) = mpsc::channel(2);
        let (incoming, mut rx) = mpsc::channel(2);
        let (_samples, samples) = mpsc::channel(1);
        let frame = Bytes::from(vec![0x32; 65536]);
        tx.send(frame.clone()).await.unwrap();
        let worker = tokio::spawn(run(
            Stream::Tcp(producer),
            relay,
            outgoing,
            incoming,
            samples,
            None,
        ));

        // Stop reading midway through the large frame. Its final bytes cannot
        // fit until the viewer actively drains this 256-byte channel again.
        timeout(STALL, async {
            while viewer.read_buffer().is_empty() {
                if let Some(data) = viewer.next().now_or_never() {
                    assert_eq!(data.unwrap().unwrap()[0], HEARTBEAT);
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        for event in [b"down".as_slice(), b"up"] {
            viewer
                .send_raw(envelope(RECORD, 0, event).to_vec())
                .await
                .unwrap();
            let received = timeout(Duration::from_millis(300), rx.recv())
                .await
                .expect("input blocked behind a TCP video write")
                .unwrap();
            assert_eq!(received, event);
        }
        let video = timeout(STALL, viewer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(video[0], RECORD);
        assert_eq!(&video[9..], frame.as_ref());
        tx.send(Bytes::from_static(b"next")).await.unwrap();
        timeout(STALL, async {
            loop {
                let data = viewer.next().await.unwrap().unwrap();
                if data[0] == RECORD {
                    assert_eq!(&data[9..], b"next");
                    break;
                }
                assert_eq!(data[0], HEARTBEAT);
            }
        })
        .await
        .unwrap();
        drop(rx);
        assert!(timeout(STALL, worker).await.unwrap().unwrap().is_err());
    }

    #[tokio::test]
    async fn lost_standby_marker_cannot_stall_the_first_direct_input() {
        let (mut viewer, mut host) = tcp_pair().await;
        let (tx, mut rx) = mpsc::channel(2);
        viewer.send_raw(b"late reply".to_vec()).await.unwrap();
        // Leave TCP open, with no EOF, reset or READY. The old 5s wait
        // exceeded the viewer's first recovery deadline.
        let first = async { Some(Ok(envelope(RECORD, 0, b"click").into())) };
        let (backup, data) = timeout(STALL * 2, start_paths(&mut host, &tx, true, first))
            .await
            .expect("healthy direct path blocked on a silent relay");
        assert!(!backup);
        assert_eq!(rx.try_recv().unwrap(), b"late reply"[..]);
        assert!(rx.try_recv().is_err());
        let mut journal = Journal::default();
        assert_eq!(
            journal.receive(data.unwrap()).unwrap().unwrap(),
            b"click"[..]
        );
        assert_eq!(journal.delivered, 1);
        drop(viewer);
    }

    #[tokio::test]
    async fn early_direct_input_waits_for_crossed_replies_without_losing_standby() {
        let (mut viewer, mut host) = tcp_pair().await;
        let (tx, mut rx) = mpsc::channel(2);
        let first = async {
            viewer.send_raw(b"last reply".to_vec()).await.unwrap();
            viewer.send_raw(READY.to_vec()).await.unwrap();
            Some(Ok(envelope(RECORD, 0, b"key").into()))
        };
        let (backup, data) = start_paths(&mut host, &tx, true, first).await;
        assert!(backup);
        assert_eq!(rx.try_recv().unwrap(), b"last reply"[..]);
        assert_eq!(data.unwrap(), envelope(RECORD, 0, b"key"));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn crossed_reply_precedes_standby_controls_and_survives_the_switch() {
        let (mut viewer, mut host) = tcp_pair().await;
        let (tx, mut rx) = mpsc::channel(2);

        // The viewer answers an earlier heartbeat after Commit. Another
        // probe response crosses the request to return to TCP.
        viewer.send_raw(b"late reply".to_vec()).await.unwrap();
        seal(&mut viewer, &tx, false).await.unwrap();
        assert!(send_control(&mut viewer, REPLY, 4).await);
        assert!(send_control(&mut viewer, RETURN, 7).await);
        seal(&mut host, &tx, true).await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), b"late reply"[..]);
        assert_eq!(read_barrier(&mut host).await.unwrap(), 7);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn degraded_direct_requires_three_consecutive_faster_relay_probes() {
        let mut quality = Quality::default();
        let now = Instant::now();
        let fast = now + Duration::from_millis(110);
        assert!(quality.probe(100, now).is_none());
        let first = quality.probe(235, now).unwrap();
        assert!(!quality.reply(first, fast));
        assert!(!quality.reply(first, fast));
        assert!(quality.probe(120, now).is_none());
        assert_eq!(quality.faster, 0);
        let second = quality.probe(210, now).unwrap();
        assert!(!quality.reply(second, now + Duration::from_millis(160)));
        assert_eq!(quality.faster, 0);
        let stale = quality.probe(260, now).unwrap();
        for index in 1..=3 {
            let current = quality.probe(260, now).unwrap();
            assert!(!quality.reply(stale, fast));
            assert_eq!(quality.reply(current, fast), index == 3);
        }
    }

    #[test]
    fn early_input_ack_is_exactly_the_prefix_delivered_to_the_desktop() {
        let mut viewer = Journal::default();
        for data in [
            b"\x7adown".as_slice(),
            b"\x5aaudio",
            b"\x7aup",
            b"\x52click",
        ] {
            viewer.record(Bytes::from_static(data), true).unwrap();
        }
        // A direct key-down already arrived, but its ACK was lost.
        let mut host = Journal {
            delivered: 1,
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(1);
        assert_eq!(viewer.return_packet(false).len(), 9);
        let mut batch = BytesMut::from(viewer.return_packet(true).as_ref());
        batch.advance(9);
        host.accept_prefix(batch, &tx).unwrap();
        assert_eq!(rx.try_recv().unwrap(), b"\x7aup"[..]);
        assert_eq!(host.delivered, 3);
        viewer.acknowledge(host.delivered).unwrap();
        // The queue filled. The subsequent click is still replayed normally.
        assert_eq!(viewer.pending.len(), 1);
        assert_eq!(viewer.pending[0].1.as_ref(), b"\x52click");
    }

    #[tokio::test]
    async fn simultaneous_return_replays_from_the_original_final_count() {
        let (mut viewer, mut host) = tcp_pair().await;
        let mut journal = Journal::default();
        journal
            .record(Bytes::from_static(b"\x7akey"), true)
            .unwrap();
        host.send_raw(envelope(RETURN, 0, &[]).to_vec())
            .await
            .unwrap();
        viewer
            .send_raw(journal.return_packet(true).to_vec())
            .await
            .unwrap();
        assert_eq!(read_barrier(&mut host).await.unwrap(), 0);
        journal
            .acknowledge(read_barrier(&mut viewer).await.unwrap())
            .unwrap();
        assert_eq!(journal.pending.len(), 1);
    }

    #[test]
    fn recovery_prefix_is_bounded_and_cannot_skip_a_large_clipboard() {
        let mut viewer = Journal::default();
        let mut data = vec![0x82; MAX_BARRIER_PAYLOAD];
        data[1] = 1;
        viewer.record(Bytes::from(data), true).unwrap();
        viewer
            .record(Bytes::from_static(b"\x52mouse"), true)
            .unwrap();
        assert_eq!(viewer.return_packet(true).len(), 9);
        viewer.acknowledge(1).unwrap();
        assert!(viewer.return_packet(true).len() > 9);
        let mut host = Journal::default();
        let (tx, _rx) = mpsc::channel(1);
        assert!(host
            .accept_prefix(BytesMut::from(&b"short"[..]), &tx)
            .is_err());
        assert_eq!(host.delivered, 0);
    }

    #[test]
    fn old_controller_state_is_not_replayed_after_a_handoff() {
        let mut journal = Journal::default();
        assert!(journal
            .record(Bytes::from_static(&[0xda, 0x02, 0x0d]), true)
            .is_some());
        assert!(journal.pending.is_empty());
        assert_eq!(journal.sent, 1);
        let held = Bytes::from_static(&[0xda, 0x02, 5, 2, 1, 0, 0, 0]);
        let released = Bytes::from_static(&[0xda, 0x02, 5, 2, 0, 0, 0, 0]);
        journal.record(held, true).unwrap();
        journal.record(released.clone(), true).unwrap();
        assert_eq!(journal.pending.len(), 1);
        assert_eq!(journal.pending[0], (3, released));
        assert!(journal.return_packet(true).len() > 9);
    }

    #[test]
    fn replay_retains_unconfirmed_input_and_discards_old_media() {
        let mut journal = Journal::default();
        for data in [0x52, 0x32, 0x5a, 0x7a, 0x52] {
            assert!(journal.record(vec![data, 1].into(), true).is_some());
        }
        assert_eq!(journal.pending.len(), 3);
        assert_eq!(journal.bytes, 6);
        journal.acknowledge(3).unwrap();
        assert_eq!(journal.pending.front().unwrap().0, 4);
        assert!(journal.acknowledge(2).is_err());
        assert!(journal.acknowledge(6).is_err());
        journal.acknowledge(4).unwrap();
        assert_eq!(journal.pending.len(), 1);
        journal.acknowledge(5).unwrap();
        assert_eq!(journal.bytes, 0);
    }

    #[test]
    fn screenshot_has_a_separate_bounded_budget_and_does_not_evict_input() {
        let mut journal = Journal::default();
        for tag in [0x82, 0xe2] {
            let mut image = vec![0; MAX_REPLAY + 1];
            image[..2].copy_from_slice(&[tag, 1]);
            assert!(journal.record(image.into(), true).is_some());
        }
        assert!(journal.record(Bytes::from_static(b"key"), true).is_some());
        let mut too_big = vec![0; MAX_CLIPBOARD_REPLAY / 2];
        too_big[..2].copy_from_slice(&[0x82, 1]);
        assert!(journal.record(too_big.into(), true).is_none());
        assert_eq!(journal.sent, 3);
        journal.acknowledge(2).unwrap();
        assert_eq!(journal.clipboard_bytes, 0);
        assert_eq!(journal.bytes, 3);
        journal.clear_pending();
        assert_eq!(journal.bytes, 0);
    }

    #[test]
    fn replay_is_bounded_and_heartbeats_are_never_desktop_events() {
        let mut journal = Journal::default();
        assert!(journal
            .record(vec![0; MAX_REPLAY + 1].into(), true)
            .is_none());
        for _ in 0..MAX_RECORDS {
            journal.record(Bytes::from_static(b"key"), true).unwrap();
        }
        assert!(journal.record(Bytes::new(), true).is_none());
        assert!(journal.receive(BytesMut::from(&[0; 8][..])).is_err());
        assert!(journal.receive(envelope(RETURN, 0, &[]).into()).is_err());
        assert!(journal
            .receive(envelope(HEARTBEAT, 0, &[]).into())
            .unwrap()
            .is_none());
        let input = journal
            .receive(envelope(RECORD, 0, b"key").into())
            .unwrap()
            .unwrap();
        assert_eq!(input, b"key"[..]);
        assert_eq!(journal.delivered, 1);
    }
}
