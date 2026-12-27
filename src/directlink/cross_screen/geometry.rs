use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(in crate::directlink) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(in crate::directlink) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub(super) type Point = (i32, i32);
pub(super) const DWELL: Duration = Duration::from_millis(180);

impl Rect {
    pub fn valid(self) -> bool {
        (64..=131072).contains(&self.width)
            && (64..=131072).contains(&self.height)
            && self.x.unsigned_abs() <= 131072
            && self.y.unsigned_abs() <= 131072
    }

    pub fn clamp(self, (x, y): Point) -> Point {
        (
            x.clamp(self.x, self.x + self.width - 1),
            y.clamp(self.y, self.y + self.height - 1),
        )
    }
}

impl Edge {
    fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    fn reverse(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    // Signed distance from this edge, plus the position and span along it.
    fn coordinates(self, area: Rect, (x, y): Point) -> (i32, i32, i32) {
        let x = x - area.x;
        let y = y - area.y;
        match self {
            Self::Left => (x, y, area.height),
            Self::Right => (area.width - 1 - x, y, area.height),
            Self::Top => (y, x, area.width),
            Self::Bottom => (area.height - 1 - y, x, area.width),
        }
    }

    pub fn crossing(self, from: Rect, to: Rect, at: Point) -> Point {
        let (_, offset, length) = self.coordinates(from, at);
        let span = if self.horizontal() {
            to.height
        } else {
            to.width
        };
        // Truncating both ways slides the pointer along the seam on every
        // round trip between displays with different pixel densities.
        let range = i64::from(length - 1);
        let mapped = ((i64::from(offset) * i64::from(span - 1) + range / 2) / range) as i32;
        // Land a little inwards to absorb residual movement and avoid a bounce.
        let inset = 12;
        let (x, y) = match self {
            Self::Left => (to.width - 1 - inset, mapped),
            Self::Right => (inset, mapped),
            Self::Top => (mapped, to.height - 1 - inset),
            Self::Bottom => (mapped, inset),
        };
        to.clamp((x + to.x, y + to.y))
    }

    pub fn home(self, remote: Rect, local: Rect, at: Point) -> Point {
        self.reverse().crossing(remote, local, at)
    }

    pub fn returning(self, remote: Rect, at: Point) -> bool {
        self.reverse().coordinates(remote, at).0 < 0
    }
}

#[derive(Default)]
pub(super) struct Dwell {
    since: Option<Instant>,
    armed: bool,
}

impl Dwell {
    pub fn ready(
        &mut self,
        edge: Edge,
        local: Rect,
        pos: Point,
        blocked: bool,
        now: Instant,
        delay: Duration,
    ) -> bool {
        let (distance, offset, span) = edge.coordinates(local, pos);
        if distance > 4 {
            self.armed = true;
        }
        if blocked {
            self.armed = false;
        }
        if !self.armed || distance != 0 || offset < 24 || offset >= span - 24 {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < delay {
            return false;
        }
        *self = Self::default();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: Rect = Rect {
        x: -1920,
        y: 0,
        width: 1920,
        height: 1080,
    };
    const REMOTE: Rect = Rect {
        x: 100,
        y: -1440,
        width: 2560,
        height: 1440,
    };

    #[test]
    fn four_edges_map_different_displays_and_only_return_through_the_seam() {
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            let start = edge.crossing(LOCAL, REMOTE, (-960, 540));
            let (distance, offset, span) = edge.reverse().coordinates(REMOTE, start);
            assert_eq!(distance, 12);
            assert!((offset - span / 2).abs() <= 1);
            assert!(!edge.returning(REMOTE, start));
            let (x, y) = start;
            let past = match edge {
                Edge::Left => (x + 13, y),
                Edge::Right => (x - 13, y),
                Edge::Top => (x, y + 13),
                Edge::Bottom => (x, y - 13),
            };
            assert!(edge.returning(REMOTE, past));
            assert!(!edge.reverse().returning(REMOTE, past));
            let home = edge.home(REMOTE, LOCAL, start);
            let (distance, offset, span) = edge.coordinates(LOCAL, home);
            assert_eq!(distance, 12);
            assert!((offset - span / 2).abs() <= 1);
        }
    }

    #[test]
    fn repeated_crossings_do_not_drift_along_the_seam() {
        let local = Rect {
            x: 0,
            y: 0,
            width: 1000,
            height: 760,
        };
        let remote = Rect {
            x: -640,
            y: 0,
            width: 640,
            height: 480,
        };
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            for (from, to) in [(local, remote), (remote, local)] {
                let span = if edge.horizontal() {
                    from.height
                } else {
                    from.width
                };
                for offset in 24..span - 24 {
                    let start = from.clamp((from.x + offset, from.y + offset));
                    let there = edge.crossing(from, to, start);
                    let back = edge.home(to, from, there);
                    let (_, returned, _) = edge.coordinates(from, back);
                    assert!(returned.abs_diff(offset) <= 1);
                    assert_eq!(edge.crossing(from, to, back), there);
                }
            }
        }
    }

    #[test]
    fn corners_drag_and_passing_the_edge_do_not_steal_the_pointer() {
        let mut dwell = Dwell::default();
        let now = Instant::now();
        let mut ready = |ms, x, y, held| {
            dwell.ready(
                Edge::Right,
                LOCAL,
                (x, y),
                held,
                now + Duration::from_millis(ms),
                DWELL,
            )
        };
        assert!(!ready(0, -50, 50, false));
        assert!(!ready(10, -1, 0, false));
        assert!(!ready(220, -1, 0, false));
        assert!(!ready(260, -1, 50, true));
        assert!(!ready(500, -1, 50, false));
        assert!(!ready(750, -1, 50, false));
        assert!(!ready(760, -20, 50, false));
        assert!(!ready(780, -1, 50, false));
        assert!(!ready(850, -1, 50, false));
        assert!(ready(960, -1, 50, false));
        assert!(!ready(1200, -1, 50, false));
    }
}
