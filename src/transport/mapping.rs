//! Infer allocation from local STUN transactions. Filtering is a separate
//! property, so every candidate still has to pass ICE and session checks.
use super::DirectSchedule;
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

pub(super) struct MappingProfile {
    first: SocketAddr,
    local_port: u16,
    predictions: Vec<u16>,
    offer: Option<(bool, [u8; 16])>,
    started: Instant,
}

// With two responding destinations, require the same behavior on two
// independently bound sockets. Never subtract ports from different sockets.
pub(super) struct MappingPair {
    servers: [SocketAddr; 2],
    base: u16,
    observed: [SocketAddr; 2],
}

fn step(a: SocketAddr, b: SocketAddr) -> i32 {
    i32::from(b.port()) - i32::from(a.port())
}

fn predictions(last: u16, base: u16, stride: i32, missed: bool) -> Vec<u16> {
    // Even a binding with a lost reply may have consumed an allocation.
    let last = i32::from(last);
    let next = last + stride * if missed { 2 } else { 1 };
    let mut ports = Vec::new();
    for value in [next, next + stride, next + 1, next - 1] {
        if !(2048..=65535).contains(&value) || (value - last).signum() != stride.signum() {
            continue;
        }
        let port = value as u16;
        if port != base && !ports.contains(&port) {
            ports.push(port);
        }
    }
    ports
}

impl DirectSchedule {
    pub fn needs_profile(&self) -> bool {
        self.profile.get().is_none()
    }

    pub fn observe_mappings(&self, base: u16, samples: [SocketAddr; 3]) -> &'static str {
        let [a, b, c] = samples;
        if !a.is_ipv4() || a.ip() != b.ip() || b.ip() != c.ip() {
            return "multi-egress";
        }
        self.classify(
            base,
            a,
            c,
            [step(a, b), step(b, c)],
            b.port() >= 2048 && a != c,
            false,
        )
    }

    // Repeat the same ordered observation on the next low-block socket.
    // Neither the remote SDP nor its signaled candidates supply observers.
    pub fn prioritize_observers(&self, targets: &mut [SocketAddr]) {
        if let Some(pair) = self.partial.get() {
            targets
                .sort_by_key(|server| pair.servers.iter().position(|s| s == server).unwrap_or(2));
        }
    }

    pub fn observe_pair(
        &self,
        base: u16,
        servers: [SocketAddr; 2],
        observed: [SocketAddr; 2],
        missed: bool,
    ) -> &'static str {
        let [a, b] = observed;
        if servers[0].ip() == servers[1].ip()
            || !servers.iter().all(SocketAddr::is_ipv4)
            || !a.is_ipv4()
            || a.ip() != b.ip()
            || base < 2048
            || a.port() < 2048
            || b.port() < 2048
        {
            return "incomplete";
        }
        let pair = MappingPair {
            servers,
            base,
            observed,
        };
        if self.partial.set(pair).is_ok() {
            return "incomplete";
        }
        let prior = self.partial.get().expect("first pair is immutable");
        if prior.servers != servers || prior.base == base || prior.observed[0].ip() != a.ip() {
            return "incomplete";
        }
        let [x, y] = prior.observed;
        let distinct = x != a && x != b && y != a && y != b;
        self.classify(base, a, b, [step(x, y), step(a, b)], distinct, missed)
    }

    fn classify(
        &self,
        base: u16,
        first: SocketAddr,
        last: SocketAddr,
        steps: [i32; 2],
        independent: bool,
        missed: bool,
    ) -> &'static str {
        let [a, b] = steps;
        let eligible = first.port() >= 2048 && last.port() >= 2048;
        let mut ports = Vec::new();
        let mut offer = None;
        let class = if a == 0 && b == 0 {
            if eligible {
                offer = Some((false, rand::random()));
            }
            if first.port() == base {
                "preserved"
            } else {
                "stable"
            }
        } else if eligible && independent && a == b && (1..=64).contains(&a.abs()) {
            ports = predictions(last.port(), base, a, missed);
            if a > 0 {
                "ascending"
            } else {
                "descending"
            }
        } else {
            if eligible && independent && a.abs() > 64 && b.abs() > 64 {
                offer = Some((true, rand::random()));
            }
            "irregular"
        };
        let _ = self.profile.set(MappingProfile {
            first,
            local_port: base,
            predictions: ports,
            offer,
            started: Instant::now(),
        });
        class
    }

    fn for_socket(&self, mapped: SocketAddr, base: u16) -> Option<&MappingProfile> {
        self.profile
            .get()
            .filter(|p| p.first == mapped && p.local_port == base)
    }

    pub fn mapping_offer(&self, mapped: SocketAddr, base: u16) -> Option<(bool, [u8; 16])> {
        self.for_socket(mapped, base)?.offer
    }

    pub fn predictions(&self, mapped: SocketAddr, base: u16) -> &[u16] {
        self.for_socket(mapped, base)
            .map_or(&[], |p| p.predictions.as_slice())
    }

    pub fn reserve_prediction(&self, mapped: SocketAddr, base: u16) -> bool {
        self.for_socket(mapped, base).is_some_and(|p| {
            !p.predictions.is_empty() && p.started.elapsed() < Duration::from_millis(750)
        })
    }
}
