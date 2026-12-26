//! Coordinate a bounded part of the ordinary ICE checklist. Relative times
//! are measured at the authenticated desktop inbox, before local queuing.
//! Neither host needs the other's wall clock, address or system uptime.
use hbb_common::{
    tokio::{sync::mpsc, time::timeout_at},
    webrtc::DirectClock,
};
use serde::{Deserialize, Serialize};
use std::{
    future::pending,
    time::{Duration, Instant},
};

const SAMPLES: usize = 3;
// Once we have one usable reply, finish before the ordinary ICE
// schedule starts taking the reserved IPv4 pairs.
const SAMPLE_BUDGET: Duration = Duration::from_millis(320);
const MAX_LEAD: Duration = Duration::from_millis(1500);
const PREFIX: &str = r#"{"dd-sync":"#;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "dd-sync", content = "v", rename_all = "lowercase")]
enum Frame {
    Probe(usize),
    Reply(usize, u32, u32),
    Start(u32),
}

pub(super) struct Input {
    tx: mpsc::Sender<(Frame, Instant)>,
    remaining: usize,
}

impl Input {
    pub fn accept(&mut self, json: &str) -> bool {
        if !json.starts_with(PREFIX) {
            return false;
        }
        if self.remaining > 0 && json.len() <= 80 {
            self.remaining -= 1;
            let received = Instant::now();
            if let Ok(frame) = serde_json::from_str(json) {
                let _ = self.tx.try_send((frame, received));
            }
        }
        true
    }
}

// Bounds on the local instant when the peer received probe zero.
// Forward and return queues can be shortest on different exchanges.
#[derive(Clone, Copy)]
struct Bounds {
    earliest: Instant,
    latest: Instant,
}

impl Bounds {
    fn intersect(self, other: Self) -> Option<Self> {
        let earliest = self.earliest.max(other.earliest);
        let latest = self.latest.min(other.latest);
        (earliest <= latest).then_some(Self { earliest, latest })
    }
}

pub(super) struct Clock {
    initiator: bool,
    rx: mpsc::Receiver<(Frame, Instant)>,
    stamps: Vec<Instant>,
    bounds: Option<Bounds>,
}

pub(super) fn channel(initiator: bool) -> (Input, Clock) {
    let remaining = SAMPLES + 1;
    let (tx, rx) = mpsc::channel(remaining);
    (
        Input { tx, remaining },
        Clock {
            initiator,
            rx,
            stamps: Vec::new(),
            bounds: None,
        },
    )
}

impl Clock {
    fn probe(&mut self, now: Instant) -> Frame {
        let index = self.stamps.len();
        self.stamps.push(now);
        Frame::Probe(index)
    }

    fn receive(
        &mut self,
        frame: Frame,
        received: Instant,
        now: Instant,
        timing: &DirectClock,
    ) -> Option<Frame> {
        if timing.epoch.get().is_some() {
            return None;
        }
        match frame {
            Frame::Probe(index)
                if !self.initiator && index == self.stamps.len() && index < SAMPLES =>
            {
                self.stamps.push(received);
                let since_first = received.checked_duration_since(self.stamps[0])?;
                let queued = now.checked_duration_since(received)?;
                Some(Frame::Reply(
                    index,
                    since_first.as_micros().try_into().ok()?,
                    queued.as_micros().try_into().ok()?,
                ))
            }
            Frame::Reply(index, since_first_us, queued_us)
                if self.initiator && Some(index) == self.stamps.len().checked_sub(1) =>
            {
                let sent = self.stamps[index];
                let since_first = Duration::from_micros(since_first_us.into());
                let queued = Duration::from_micros(queued_us.into());
                let elapsed = received.checked_duration_since(sent)?;
                if elapsed > MAX_LEAD
                    || queued > elapsed
                    || since_first > received.checked_duration_since(self.stamps[0])?
                    || (index == 0 && since_first_us != 0)
                {
                    return None;
                }
                // Subtract only peer-reported relative intervals. The peer's
                // clock origin and any wall-clock changes stay out of the wire.
                let sample = Bounds {
                    earliest: sent.checked_sub(since_first)?,
                    latest: received.checked_sub(queued + since_first)?,
                };
                let bounds = match self.bounds {
                    Some(previous) => previous.intersect(sample)?,
                    None => sample,
                };
                self.bounds = Some(bounds);
                if self.stamps.len() < SAMPLES && now.duration_since(self.stamps[0]) < SAMPLE_BUDGET
                {
                    return Some(self.probe(now));
                }
                self.start(now, timing)
            }
            Frame::Start(after_us) if !self.initiator => {
                let start = *self.stamps.first()? + Duration::from_micros(after_us.into());
                if start > now && start - now <= MAX_LEAD {
                    let _ = timing.epoch.set(start);
                }
                None
            }
            _ => None,
        }
    }

    fn start(&mut self, now: Instant, timing: &DirectClock) -> Option<Frame> {
        let bounds = self.bounds.take()?;
        let width = bounds.latest - bounds.earliest;
        let midpoint = bounds.earliest + width / 2;
        let lead = (width + Duration::from_millis(150)).min(MAX_LEAD);
        let start = now + lead;
        let after = start.checked_duration_since(midpoint)?;
        let micros = after.as_micros().try_into().ok()?;
        timing.epoch.set(start).ok()?;
        Some(Frame::Start(micros))
    }

    pub async fn next(&mut self, timing: Option<&DirectClock>) -> String {
        let Some(timing) = timing else {
            return pending().await;
        };
        if self.initiator && self.stamps.is_empty() {
            return serde_json::to_string(&self.probe(Instant::now())).unwrap();
        }
        loop {
            // Reuse the deadline after any select! cancellation. A delayed
            // follow-up must not discard a valid earlier sample.
            let message = if self.bounds.is_some() {
                let deadline = self.stamps[0] + SAMPLE_BUDGET;
                timeout_at(deadline.into(), self.rx.recv())
                    .await
                    .ok()
                    .flatten()
            } else {
                self.rx.recv().await
            };
            let response = match message {
                Some((frame, received)) => self.receive(frame, received, Instant::now(), timing),
                None if self.bounds.is_some() => self.start(Instant::now(), timing),
                None => return pending().await,
            };
            if let Some(response) = response {
                return serde_json::to_string(&response).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio;

    #[test]
    fn agrees_despite_queueing_and_independent_clocks() {
        let (_, mut controller) = channel(true);
        let (_, mut host) = channel(false);
        let local = DirectClock::default();
        let remote = DirectClock::default();
        let mut now = Instant::now();
        let skew = Duration::from_secs(23);
        let mut frame = controller.probe(now);
        for (out, back) in [(60, 20), (20, 32), (40, 50)] {
            let received = now + skew + Duration::from_millis(out);
            let sent = received + Duration::from_millis(30);
            let response = host.receive(frame, received, sent, &remote).unwrap();
            now = sent - skew + Duration::from_millis(back);
            frame = controller.receive(response, now, now, &local).unwrap();
        }
        assert!(matches!(frame, Frame::Start(_)));
        let received = now + skew + Duration::from_millis(40);
        assert!(host.receive(frame, received, received, &remote).is_none());
        assert_eq!(
            remote.epoch.get(),
            Some(&(*local.epoch.get().unwrap() + skew))
        );
    }

    #[test]
    fn ignores_stale_replayed_and_out_of_bounds_timing() {
        let (_, mut host) = channel(false);
        let now = Instant::now();
        let timing = DirectClock::default();
        for frame in [Frame::Probe(1), Frame::Reply(0, 0, 0), Frame::Start(5000)] {
            assert!(host.receive(frame, now, now, &timing).is_none());
        }
        assert_eq!(
            host.receive(Frame::Probe(0), now, now, &timing),
            Some(Frame::Reply(0, 0, 0))
        );
        for frame in [
            Frame::Probe(0),
            Frame::Start(0),
            Frame::Start(2_000_000),
            Frame::Start(u32::MAX),
        ] {
            assert!(host.receive(frame, now, now, &timing).is_none());
        }
        assert!(timing.epoch.get().is_none());
        host.receive(Frame::Start(250_000), now, now, &timing);
        host.receive(Frame::Start(900_000), now, now, &timing);
        assert_eq!(
            timing.epoch.get(),
            Some(&(now + Duration::from_millis(250)))
        );
    }

    #[test]
    fn malformed_samples_never_delay_ordinary_ice() {
        let (_, mut clock) = channel(true);
        let now = Instant::now();
        let timing = DirectClock::default();
        clock.probe(now);
        for frame in [
            Frame::Reply(1, 0, 0),
            Frame::Reply(0, 0, u32::MAX),
            Frame::Reply(0, 1, 0),
            Frame::Start(100),
        ] {
            assert!(clock.receive(frame, now, now, &timing).is_none());
        }
        let late = now + Duration::from_secs(8);
        assert!(clock
            .receive(Frame::Reply(0, 0, 0), late, late, &timing)
            .is_none());
        assert!(timing.epoch.get().is_none());
    }

    #[test]
    fn inconsistent_samples_leave_the_trial_unscheduled() {
        let (_, mut clock) = channel(true);
        let now = Instant::now();
        let timing = DirectClock::default();
        clock.probe(now);
        let later = now + Duration::from_millis(40);
        assert_eq!(
            clock.receive(Frame::Reply(0, 0, 0), later, later, &timing),
            Some(Frame::Probe(1))
        );
        let return_at = later + Duration::from_millis(90);
        // This reported queue time puts probe zero outside the first interval.
        assert!(clock
            .receive(
                Frame::Reply(1, 100_000, 90_000),
                return_at,
                return_at,
                &timing
            )
            .is_none());
        assert!(timing.epoch.get().is_none());
    }

    #[tokio::test]
    async fn lost_followup_uses_valid_sample_once() {
        let (_inbox, mut clock) = channel(true);
        let timing = DirectClock::default();
        let now = Instant::now() - SAMPLE_BUDGET - Duration::from_millis(20);
        clock.probe(now);
        let reply = now + Duration::from_millis(40);
        assert_eq!(
            clock.receive(Frame::Reply(0, 0, 0), reply, reply, &timing),
            Some(Frame::Probe(1))
        );
        let message = tokio::time::timeout(Duration::from_millis(100), clock.next(Some(&timing)))
            .await
            .unwrap();
        assert!(matches!(
            serde_json::from_str(&message),
            Ok(Frame::Start(_))
        ));
        assert!(timing.epoch.get().is_some());
        assert!(clock.start(Instant::now(), &timing).is_none());
    }

    #[test]
    fn timing_frames_have_a_separate_small_budget() {
        let (mut input, mut clock) = channel(false);
        assert!(!input.accept(r#"{"candidate":"invalid"}"#));
        let frame = serde_json::to_string(&Frame::Probe(0)).unwrap();
        for _ in 0..32 {
            assert!(input.accept(&frame));
        }
        assert_eq!(input.remaining, 0);
        for _ in 0..=SAMPLES {
            assert_eq!(clock.rx.try_recv().unwrap().0, Frame::Probe(0));
        }
        assert!(clock.rx.try_recv().is_err());
    }
}
