//! Bounded decode work per display. One notification drains a batch. Decoder
//! resets and recording commands close the batch so they stay in wire order.
use super::VideoFrame;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_LIVE_FRAMES: usize = 8;
const LIVE_BUDGET: Duration = Duration::from_millis(130);
const RECORD_LIMIT: usize = 120;
const RETRY: Duration = Duration::from_secs(1);

// A live queue can overflow in 67 ms at 120 FPS, well before the next
// one-second decoder sample. Throttle the sender while we can still decode
// every reference frame. The rate applies to the whole session.
#[cfg(feature = "native")]
#[derive(Default)]
pub(super) struct DecodePressure {
    reduced_at: Option<Instant>,
}

#[cfg(feature = "native")]
impl DecodePressure {
    pub(super) fn slow_down(
        &mut self,
        current: usize,
        target: usize,
        capacity: Option<usize>,
        now: Instant,
    ) -> Option<usize> {
        // Give in-flight frames time to arrive before reducing again. Let the
        // regular decoder and network controllers handle rates below 30 FPS.
        if current <= 30
            // The initial keyframe and a burst on a fast decoder are transient.
            || capacity.is_none_or(|fps| fps >= target * 5 / 4)
            || self
                .reduced_at
                .is_some_and(|at| now.duration_since(at) < Duration::from_millis(750))
        {
            return None;
        }
        self.reduced_at = Some(now);
        Some((current * 4 / 5).max(30))
    }

    pub(super) fn recover(
        &mut self,
        current: usize,
        proposed: usize,
        target: usize,
        now: Instant,
    ) -> usize {
        let Some(at) = self.reduced_at else {
            return proposed;
        };
        if proposed <= current {
            return proposed;
        }
        if now.duration_since(at) < Duration::from_secs(1) {
            return current;
        }
        // Called by the periodic controller only after healthy samples.
        let next = proposed.min(current + 10).min(target);
        if next >= target {
            self.reduced_at = None;
        }
        next
    }
}

struct Pending {
    batch: u64,
    arrived: Instant,
    recording: bool,
    frame: VideoFrame,
}

#[derive(Default)]
pub struct DecodeQueue {
    pending: VecDeque<Pending>,
    batch: u64,
    waiting_since: Option<Instant>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Enqueue {
    Notify(u64),
    #[cfg(feature = "native")]
    Backlogged,
    Refresh,
    Quiet,
}

pub(super) enum Dequeue {
    Frame(VideoFrame, Instant, bool),
    Refresh,
    Done,
}

impl DecodeQueue {
    pub(super) fn len(&self) -> usize {
        self.pending.len()
    }

    pub(super) fn seal(&mut self) {
        self.batch = self.batch.wrapping_add(1);
    }

    pub(super) fn invalidate(&mut self, now: Instant) {
        self.seal();
        self.pending.clear();
        self.waiting_since = Some(now);
    }

    #[cfg(feature = "native")]
    fn backlogged(&self, now: Instant) -> bool {
        // Coalesced packets can briefly arrive in a burst on an idle link.
        // Reserve room for the frames already in flight after a rate change.
        self.len() >= 3
            && self.pending.front().is_some_and(|first| {
                let age = now.duration_since(first.arrived);
                age >= Duration::from_millis(16)
                    || (self.len() >= 6 && age >= Duration::from_millis(6))
            })
    }

    fn live_full(&self, _arrival: &VideoFrame, _now: Instant) -> bool {
        if self.len() < MAX_LIVE_FRAMES {
            return false;
        }
        // A short network stall can deliver 13 frames together at 120 FPS.
        // Allow up to eight extra small packets (2 MiB total) only while a
        // fresh H.26x batch can catch up by skipping readbacks.
        #[cfg(all(feature = "native", feature = "hwcodec"))]
        if self.len() < 2 * MAX_LIVE_FRAMES
            && self.pending.front().is_some_and(|head| {
                head.batch == self.batch
                    && _now.duration_since(head.arrived) < Duration::from_millis(45)
            })
        {
            use base::message_proto::video_frame::Union;
            use hbb_common::protobuf::Message as _;
            if let Some(Union::H264s(group) | Union::H265s(group)) = &_arrival.union {
                if matches!(group.frames.as_slice(), [f] if !f.key && !f.data.is_empty())
                    && _arrival.compute_size() <= 256 * 1024
                {
                    return false;
                }
            }
        }
        true
    }

    fn expired(&self, now: Instant) -> bool {
        self.pending
            .front()
            .is_some_and(|first| now.duration_since(first.arrived) >= LIVE_BUDGET)
    }

    pub(super) fn push(
        &mut self,
        frame: VideoFrame,
        key: bool,
        recording: bool,
        now: Instant,
    ) -> Enqueue {
        let notify = self
            .pending
            .back()
            .is_none_or(|last| last.batch != self.batch);
        // Keep dependencies of recorded frames even across the stop command.
        let live = !recording && !self.pending.iter().any(|f| f.recording);
        if key {
            self.waiting_since = None;
            if live || self.len() >= RECORD_LIMIT {
                self.pending.clear();
            }
        } else if let Some(start) = self.waiting_since {
            if now.duration_since(start) < RETRY {
                return Enqueue::Quiet;
            }
            self.waiting_since = Some(now);
            return Enqueue::Refresh;
        } else if self.len() >= RECORD_LIMIT
            || (live && (self.live_full(&frame, now) || self.expired(now)))
        {
            // A predicted frame depends on the whole group after its keyframe.
            self.invalidate(now);
            return Enqueue::Refresh;
        }
        self.pending.push_back(Pending {
            batch: self.batch,
            arrived: now,
            recording,
            frame,
        });
        if notify {
            return Enqueue::Notify(self.batch);
        }
        #[cfg(feature = "native")]
        if live && self.backlogged(now) {
            return Enqueue::Backlogged;
        }
        Enqueue::Quiet
    }

    pub(super) fn take(&mut self, batch: u64, now: Instant) -> Dequeue {
        if self.pending.front().is_none_or(|f| f.batch != batch) {
            return Dequeue::Done;
        }
        // Even a single frame may have aged while the decoder was busy.
        // Never discard a later batch across a reset or recording boundary.
        if batch == self.batch && self.expired(now) && !self.pending.iter().any(|f| f.recording) {
            self.invalidate(now);
            return Dequeue::Refresh;
        }
        let pending = self.pending.pop_front().unwrap();
        if self.pending.is_empty() {
            self.seal();
        }
        // Only skip a readback when an unrecorded successor is ready in
        // this same batch. The last picture of an idle screen must be shown.
        let stale = cfg!(all(feature = "native", feature = "hwcodec"))
            && !pending.recording
            && (self.len() >= 2 || now.duration_since(pending.arrived) >= Duration::from_millis(7))
            && self
                .pending
                .front()
                .is_some_and(|next| next.batch == batch && !next.recording);
        Dequeue::Frame(pending.frame, pending.arrived, stale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "native")]
    #[test]
    fn only_live_backlogs_reduce_the_rate() {
        let now = Instant::now();
        let mut queue = DecodeQueue::default();
        let push = |queue: &mut DecodeQueue, recording, ms| {
            queue.push(
                VideoFrame::new(),
                false,
                recording,
                now + Duration::from_millis(ms),
            )
        };
        assert_eq!(push(&mut queue, false, 0), Enqueue::Notify(0));
        assert_eq!(push(&mut queue, false, 8), Enqueue::Quiet);
        assert_eq!(push(&mut queue, false, 16), Enqueue::Backlogged);
        assert_eq!(queue.len(), 3);
        queue.seal();
        assert_eq!(push(&mut queue, true, 16), Enqueue::Notify(1));
        assert_eq!(push(&mut queue, true, 17), Enqueue::Quiet);
        queue.seal();
        assert_eq!(push(&mut queue, false, 18), Enqueue::Notify(2));
        assert_eq!(push(&mut queue, false, 19), Enqueue::Quiet);
        let mut burst = DecodeQueue::default();
        for _ in 0..4 {
            assert_ne!(push(&mut burst, false, 0), Enqueue::Backlogged);
        }
        assert_eq!(push(&mut burst, false, 0), Enqueue::Quiet);
        assert_eq!(push(&mut burst, false, 6), Enqueue::Backlogged);
    }

    #[cfg(all(feature = "native", feature = "hwcodec"))]
    #[test]
    fn late_readback_requires_a_live_successor_in_the_same_batch() {
        for (boundary, recording, wait, expected) in [
            (false, false, 6, false),
            (false, false, 7, true),
            (true, false, 25, false),
            (false, true, 25, false),
        ] {
            let now = Instant::now();
            let mut queue = DecodeQueue::default();
            queue.push(VideoFrame::new(), false, recording, now);
            if boundary {
                queue.seal();
            }
            queue.push(VideoFrame::new(), false, recording, now);
            let now = now + Duration::from_millis(wait);
            assert!(matches!(queue.take(0, now), Dequeue::Frame(_, _, skip) if skip == expected));
            assert!(matches!(
                queue.take(u64::from(boundary), now),
                Dequeue::Frame(_, _, false)
            ));
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn pressure_ignores_startup_and_fast_decoders_then_recovers_in_steps() {
        let now = Instant::now();
        let mut pressure = DecodePressure::default();
        for (fps, sample) in [
            (120, None),
            (120, Some(150)),
            (30, Some(25)),
            (15, Some(15)),
        ] {
            assert_eq!(pressure.slow_down(fps, fps, sample, now), None);
        }
        assert_eq!(pressure.slow_down(120, 120, Some(118), now), Some(96));
        assert_eq!(
            pressure.slow_down(96, 120, Some(118), now + Duration::from_millis(749)),
            None
        );
        assert_eq!(pressure.recover(96, 120, 120, now), 96);
        assert_eq!(pressure.recover(96, 60, 120, now), 60);
        let later = now + Duration::from_secs(1);
        assert_eq!(pressure.recover(96, 120, 120, later), 106);
        assert_eq!(pressure.recover(116, 120, 120, later), 120);
        assert_eq!(pressure.recover(60, 120, 120, later), 120);
        assert_eq!(pressure.slow_down(35, 35, Some(39), later), Some(30));
    }

    #[cfg(all(feature = "native", feature = "hwcodec"))]
    #[test]
    fn short_hardware_bursts_have_a_bounded_reference_reserve() {
        use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};
        let predicted = |size| {
            let mut frame = VideoFrame::new();
            frame.set_h265s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame {
                    data: vec![7; size].into(),
                    ..Default::default()
                }],
                ..Default::default()
            });
            frame
        };
        let now = Instant::now();
        for (size, age, limit, expected) in [
            (48, 1, 16, Enqueue::Quiet),
            (48, 6, 16, Enqueue::Backlogged),
            (48, 44, 16, Enqueue::Backlogged),
            (256 * 1024, 1, 8, Enqueue::Refresh),
            (48, 45, 8, Enqueue::Refresh),
        ] {
            let mut queue = DecodeQueue::default();
            for _ in 0..8 {
                queue.push(predicted(48), false, false, now);
            }
            let at = now + Duration::from_millis(age);
            for _ in 8..limit {
                assert_eq!(queue.push(predicted(size), false, false, at), expected);
            }
            assert_eq!(queue.len(), limit);
            assert_eq!(
                queue.push(predicted(size), false, false, at),
                Enqueue::Refresh
            );
            assert_eq!(queue.len(), 0);
            assert_eq!(queue.push(predicted(48), false, false, at), Enqueue::Quiet);
        }
    }

    #[test]
    fn one_wakeup_for_a_burst_of_replacement_keyframes() {
        let mut queue = DecodeQueue::default();
        let now = Instant::now();
        assert_eq!(
            queue.push(VideoFrame::new(), true, false, now),
            Enqueue::Notify(0)
        );
        for display in 1..=500 {
            let mut frame = VideoFrame::new();
            frame.display = display;
            assert_eq!(queue.push(frame, true, false, now), Enqueue::Quiet);
        }
        assert_eq!(queue.len(), 1);
        assert!(
            matches!(queue.take(0, now), Dequeue::Frame(f, at, false) if f.display == 500 && at == now)
        );
        assert_eq!(
            queue.push(VideoFrame::new(), false, false, now),
            Enqueue::Notify(1)
        );
        assert!(matches!(queue.take(0, now), Dequeue::Done));
        assert!(matches!(queue.take(1, now), Dequeue::Frame(..)));
    }

    #[test]
    fn decoder_commands_and_invalidated_batches_order_new_frames() {
        let mut queue = DecodeQueue::default();
        let now = Instant::now();
        queue.push(VideoFrame::new(), true, false, now);
        queue.seal();
        assert_eq!(
            queue.push(VideoFrame::new(), false, true, now),
            Enqueue::Notify(1)
        );
        assert!(matches!(queue.take(0, now), Dequeue::Frame(..)));
        assert!(matches!(queue.take(0, now), Dequeue::Done));
        queue.invalidate(now);
        assert_eq!(
            queue.push(VideoFrame::new(), false, false, now),
            Enqueue::Quiet
        );
        assert_eq!(
            queue.push(VideoFrame::new(), true, false, now),
            Enqueue::Notify(2)
        );
        assert!(matches!(queue.take(1, now), Dequeue::Done));
        assert!(matches!(queue.take(2, now), Dequeue::Frame(..)));
    }

    #[test]
    fn backlog_requests_one_keyframe_then_retries_and_resumes() {
        let mut queue = DecodeQueue::default();
        let now = Instant::now();
        for _ in 0..MAX_LIVE_FRAMES {
            queue.push(VideoFrame::new(), false, false, now);
        }
        assert_eq!(
            queue.push(VideoFrame::new(), false, false, now),
            Enqueue::Refresh
        );
        assert_eq!(queue.len(), 0);
        assert_eq!(
            queue.push(VideoFrame::new(), false, false, now),
            Enqueue::Quiet
        );
        assert_eq!(
            queue.push(VideoFrame::new(), false, false, now + RETRY),
            Enqueue::Refresh
        );
        assert_eq!(
            queue.push(VideoFrame::new(), true, false, now + RETRY),
            Enqueue::Notify(1)
        );
        assert_eq!(
            queue.push(VideoFrame::new(), false, false, now + RETRY),
            Enqueue::Quiet
        );
        for _ in 0..2 {
            assert!(matches!(queue.take(1, now + RETRY), Dequeue::Frame(..)));
        }
        assert!(matches!(queue.take(1, now + RETRY), Dequeue::Done));
    }

    #[test]
    fn recording_keeps_complete_groups_and_live_queue_expires_by_age() {
        let now = Instant::now();
        for recording in [false, true] {
            let mut queue = DecodeQueue::default();
            queue.push(VideoFrame::new(), true, recording, now);
            let result = queue.push(VideoFrame::new(), false, recording, now + LIVE_BUDGET);
            if recording {
                assert_eq!(result, Enqueue::Quiet);
                queue.seal();
                queue.push(VideoFrame::new(), true, false, now + LIVE_BUDGET);
                assert_eq!(queue.len(), 3);
                for _ in 0..2 {
                    assert!(matches!(
                        queue.take(0, now + LIVE_BUDGET),
                        Dequeue::Frame(..)
                    ));
                }
            } else {
                assert_eq!(result, Enqueue::Refresh);
            }
        }
    }

    #[test]
    fn stalled_decoder_discards_old_work_even_without_new_arrivals() {
        let mut queue = DecodeQueue::default();
        let now = Instant::now();
        queue.push(VideoFrame::new(), false, false, now);
        assert!(matches!(queue.take(0, now + LIVE_BUDGET), Dequeue::Refresh));
        assert!(matches!(queue.take(0, now + LIVE_BUDGET), Dequeue::Done));
        assert_eq!(queue.len(), 0);
    }
}
