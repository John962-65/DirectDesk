//! Infer allocation from local STUN transactions. Filtering is a separate
//! property, so every candidate still has to pass ICE and session checks.
use super::DirectSchedule;
use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

pub(super) struct MappingProfile {
    first: SocketAddr,
    local_port: u16,
    observations: Vec<u16>,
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
    /// Reorder only candidates already allowed by the ICE filters. Keep
    /// one address from each of up to three public IPv6 /64s near the front.
    pub fn order_interfaces(&self, ips: &mut [IpAddr], v4: Option<IpAddr>, v6: Option<IpAddr>) {
        let mut next = 0;
        if let Some(index) = ips.iter().position(|ip| ip.is_ipv4() && Some(*ip) == v4) {
            ips.swap(0, index);
            next += 1;
        }
        let mut prefixes = Vec::new();
        let mut preferred = v6;
        while prefixes.len() < 3 {
            let index = ips[next..]
                .iter()
                .enumerate()
                .filter_map(|(index, &ip)| {
                    let IpAddr::V6(addr) = ip else { return None };
                    let prefix = u128::from(addr) >> 64;
                    (prefix >> 61 == 1 && !prefixes.contains(&prefix)).then_some((
                        Some(ip) != preferred,
                        index,
                        prefix,
                    ))
                })
                .min();
            let Some((_, index, prefix)) = index else {
                break;
            };
            ips.swap(next, next + index);
            next += 1;
            prefixes.push(prefix);
            preferred = None;
        }
    }

    pub fn needs_profile(&self) -> bool {
        self.profile.get().is_none()
    }

    pub fn observe_mappings(&self, base: u16, samples: [SocketAddr; 3]) -> &'static str {
        let [a, b, c] = samples;
        if !a.is_ipv4() || a.ip() != b.ip() || b.ip() != c.ip() {
            return "multi-egress";
        }
        self.classify(base, a, c, &[a, b, c], b.port() >= 2048 && a != c, false)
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
        self.classify(base, a, b, &[x, y, a, b], distinct, missed)
    }

    fn classify(
        &self,
        base: u16,
        first: SocketAddr,
        last: SocketAddr,
        samples: &[SocketAddr],
        independent: bool,
        missed: bool,
    ) -> &'static str {
        let a = step(samples[0], samples[1]);
        let b = step(samples[samples.len() - 2], last);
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
            // A tiny pool can move less than 64 ports. Exclude a duplicated
            // observation or nearly sequential allocations in the same direction.
            let variable = a != 0 && b != 0 && (a.signum() != b.signum() || (a - b).abs() > 3);
            if eligible && independent && (variable || a.abs() > 64 && b.abs() > 64) {
                offer = Some((true, rand::random()));
            }
            "irregular"
        };
        let _ = self.profile.set(MappingProfile {
            first,
            local_port: base,
            observations: samples.iter().map(SocketAddr::port).collect(),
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

    // Use the local observations alone to budget any extra sockets.
    // Both the gateway and the port allocation can change on the next trial.
    pub fn mapping_pool(&self) -> (&'static str, usize) {
        let Some(profile) = self.profile.get() else {
            return ("unknown", 128);
        };
        if !matches!(profile.offer, Some((true, _))) {
            return ("unknown", 128);
        }
        let mut ports = profile.observations.clone();
        if let Ok(local) = self.local.lock() {
            ports.extend(
                local
                    .iter()
                    .filter(|addr| addr.ip() == profile.first.ip())
                    .map(SocketAddr::port),
            );
        }
        ports.sort_unstable();
        ports.dedup();
        if ports.len() < 5 {
            return ("unknown", 128);
        }
        // Only local observations justify a longer pass. A compact pool
        // with a large observed span needs more than one 448-slot bitmap.
        // Both endpoints still target a single agreed UDP destination.
        const SPAN: u16 = 1024;
        let budget = |width: u16| if width >= 320 { 960 } else { 448 };
        let last = ports.len() - 1;
        if ports[last] - ports[0] < SPAN {
            return ("compact", budget(ports[last] - ports[0]));
        }
        // Require two populated clusters, not a single distant outlier.
        for split in 2..last {
            if ports[split] - ports[split - 1] >= SPAN
                && ports[split - 1] - ports[0] < SPAN
                && ports[last] - ports[split] < SPAN
            {
                let width = ports[split - 1] - ports[0] + (ports[last] - ports[split]);
                return ("segmented", budget(width));
            }
        }
        ("wide", 48)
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
