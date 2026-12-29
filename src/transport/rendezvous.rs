//! Optional IPv4 base aliases for a logged-in desktop. A fixed mapping
//! can meet an unpredictable mapping at a real, short-lived base socket.
//! The encrypted session exchanges two trial salts and a bitmap. There is
//! no command to choose destination ports or supply additional addresses.
use super::{DirectSchedule, Net};
use crate::Conn;
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    sync::Notify,
    task::JoinSet,
    time::{interval, sleep, MissedTickBehavior},
};

type Socket = Arc<dyn Conn + Send + Sync>;
type Salt = [u8; 16];
type Packet = [u8; 20];
// One pass per process, with at least half the descriptor budget left
// to the desktop. A slow or constrained host can advertise a partial set.
const SLOTS: usize = 448;
const MASK: usize = SLOTS / 8;
const PACE: Duration = Duration::from_millis(5);
// Leave space for signaling, reciprocal indications and ICE within the
// trial even on systems whose timer resolution exceeds PACE.
const BIND_WINDOW: Duration = Duration::from_millis(2650);
const COOLDOWN: Duration = Duration::from_secs(30);
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Default)]
pub struct Rendezvous {
    // Exactly one advertised, profiled server-reflexive address per side.
    peer: OnceLock<(SocketAddr, bool, Salt, bool)>,
    peer_ready: Notify,
    bound: OnceLock<[u8; MASK]>,
    bound_ready: Notify,
    accepted: OnceLock<[u8; MASK]>,
    accepted_ready: Notify,
    winner: OnceLock<(SocketAddr, u16, SocketAddr)>,
}

impl Rendezvous {
    pub fn offer(&self, addr: SocketAddr, variable: bool, salt: Salt, dual: bool) {
        if self.peer.set((addr, variable, salt, dual)).is_ok() {
            self.peer_ready.notify_one();
        }
    }

    pub fn accept(&self, bits: &[u8]) {
        if !matches!(self.peer.get(), Some((_, true, _, _))) || bits.iter().all(|&byte| byte == 0) {
            return;
        }
        if let Ok(mask) = bits.try_into() {
            if self.accepted.set(mask).is_ok() {
                self.accepted_ready.notify_one();
            }
        }
    }

    pub async fn bound(&self) -> &[u8] {
        self.bound_ready.notified().await;
        self.bound.get().expect("published before notification")
    }

    pub fn matched(&self, local: SocketAddr, base: u16, remote: SocketAddr) -> bool {
        self.winner.get() == Some(&(local, base, remote))
    }
}

impl DirectSchedule {
    pub async fn meet(
        &self,
        net: &Net,
        sampled: &Socket,
        mapped: SocketAddr,
    ) -> Option<(SocketAddr, Socket)> {
        let (variable, salt) = self.mapping_offer(mapped, sampled.local_addr().ok()?.port())?;
        let race = &self.rendezvous;
        race.peer_ready.notified().await;
        let &(peer, other_variable, other_salt, dual) = race.peer.get()?;
        if variable == other_variable && !(dual && variable && salt != other_salt) {
            return None;
        }
        if peer.ip() == mapped.ip() || peer.port() < 2048 {
            return None;
        }
        // Give regular ICE, IPv6, leases and coordinated pairs first use.
        sleep(Duration::from_millis(850)).await;
        let consistent = || same_egress(&self.local, mapped) && same_egress(&self.remote, peer);
        if !consistent() || !claim() {
            return None;
        }
        if variable && other_variable {
            let mut plan = self.mapping_pool();
            // The later block samples can turn one remote-looking outlier
            // into a confirmed second cluster. Reuse those local results
            // without adding observers or extending the trial deadline.
            if matches!(plan.0, "unknown" | "wide") {
                sleep(Duration::from_millis(950)).await;
                if !consistent() {
                    return None;
                }
                plan = self.mapping_pool();
            }
            let (pool, budget) = plan;
            log::info!("DirectDesk reciprocal UDP trial pool={pool}");
            let base = sampled.local_addr().ok()?.port();
            let parity = (pool == "segmented").then_some(base & 1);
            let socket = reciprocal(net, peer, salt, other_salt, budget, parity).await?;
            if !consistent() {
                return None;
            }
            // Another ICE candidate already advertises the same mapping.
            // Only prioritize the socket that received the matching token.
            race.winner
                .set((mapped, socket.local_addr().ok()?.port(), peer))
                .ok()?;
            log::info!("DirectDesk reciprocal UDP socket reached its peer");
            return Some((mapped, socket));
        }
        let (fixed, changing) = if variable {
            (other_salt, salt)
        } else {
            (salt, other_salt)
        };
        let slots = aliases(fixed, changing);
        if variable {
            let (port, conn) = listen(net, peer, &slots, race).await?;
            if !consistent() {
                return None;
            }
            let local = SocketAddr::new(mapped.ip(), port);
            race.winner
                .set((local, conn.local_addr().ok()?.port(), peer))
                .ok()?;
            log::info!("DirectDesk verified a reciprocal UDP base alias");
            return Some((local, conn));
        }
        race.accepted_ready.notified().await;
        let mask = race.accepted.get()?;
        if !consistent() {
            return None;
        }
        let mut timer = pacer();
        for (i, (port, packet)) in slots.iter().enumerate() {
            if mask[i / 8] & (1 << (i % 8)) != 0 {
                timer.tick().await;
                let _ = sampled
                    .send_to(packet, SocketAddr::new(peer.ip(), *port))
                    .await;
            }
        }
        None
    }
}

fn claim() -> bool {
    let Ok(mut last) = LAST.lock() else {
        return false;
    };
    if last.is_some_and(|at| at.elapsed() < COOLDOWN) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

fn same_egress(list: &Mutex<Vec<SocketAddr>>, anchor: SocketAddr) -> bool {
    list.lock().is_ok_and(|addrs| {
        addrs.len() >= 2 && addrs.contains(&anchor) && addrs.iter().all(|a| a.ip() == anchor.ip())
    })
}

// A STUN Binding Indication has no response. The transaction ID serves
// only to correlate a live socket with one slot. ICE authenticates the
// winning pair independently before any application data is accepted.
fn indication(transaction: [u8; 12]) -> Packet {
    let mut packet = [0; 20];
    packet[..8].copy_from_slice(&[0, 0x11, 0, 0, 0x21, 0x12, 0xa4, 0x42]);
    packet[8..].copy_from_slice(&transaction);
    packet
}

fn aliases(fixed: Salt, changing: Salt) -> Vec<(u16, Packet)> {
    let mut seed = [0; 32];
    seed[..16].copy_from_slice(&fixed);
    seed[16..].copy_from_slice(&changing);
    // Both peers use the locked rand 0.8 stream. The wire marker versions
    // the sequence so an incompatible generator can opt out on upgrade.
    let mut rng = StdRng::from_seed(seed);
    let mut used = HashSet::with_capacity(SLOTS);
    let mut slots = Vec::with_capacity(SLOTS);
    // Bound generation independently of both salts and duplicate draws.
    for _ in 0..SLOTS * 2 {
        if slots.len() == SLOTS {
            break;
        }
        let port = rng.gen_range(32768u16..65535);
        if used.insert(port) {
            slots.push((port, indication(rng.gen())));
        }
    }
    slots
}

fn pacer() -> tokio::time::Interval {
    let mut timer = interval(PACE);
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    timer
}

#[cfg(unix)]
fn descriptor_limit() -> usize {
    use nix::sys::resource::{getrlimit, Resource};
    getrlimit(Resource::RLIMIT_NOFILE)
        .map(|(soft, _)| usize::try_from(soft).unwrap_or(usize::MAX))
        .unwrap_or(0)
}

#[cfg(not(unix))]
fn descriptor_limit() -> usize {
    usize::MAX
}

fn capacity(limit: usize) -> usize {
    (limit / 2).min(limit.saturating_sub(128))
}

#[cfg(unix)]
fn headroom(socket: &Socket, limit: usize) -> bool {
    use std::os::fd::AsRawFd;
    socket
        .as_any()
        .downcast_ref::<tokio::net::UdpSocket>()
        .is_some_and(|udp| udp.as_raw_fd() as usize + 96 < limit)
}

// Both endpoints aim only at the other endpoint's *one* announced
// mapping. Multiple local sockets can obtain that mapping for this peer on
// NATs that recycle a small pool across destinations. A wide pool is a
// poor bet, so give it just a short attempt. Never expand the destination.
async fn reciprocal(
    net: &Net,
    peer: SocketAddr,
    local: Salt,
    remote: Salt,
    budget: usize,
    parity: Option<u16>,
) -> Option<Socket> {
    let token = |first: Salt, second: Salt| {
        let mut seed = [0u8; 32];
        seed[..16].copy_from_slice(&first);
        seed[16..].copy_from_slice(&second);
        indication(StdRng::from_seed(seed).gen())
    };
    let send = token(local, remote);
    let expected = token(remote, local);
    let limit = descriptor_limit();
    // Leave one packet for confirmation. A larger pass spends its time
    // on more local sockets at the same rate, never another destination.
    let max_live = capacity(limit);
    let mut count = budget.saturating_sub(1);
    // A sufficiently large pool may need more attempts than there are
    // safe concurrent descriptors. Rotate only old, unconfirmed sockets.
    // Small desktop limits keep the original single batch.
    if max_live < 256 {
        count = count.min(max_live);
    }
    let mut oldest = VecDeque::<tokio::task::AbortHandle>::new();
    let window = if count > SLOTS {
        Duration::from_millis(5300)
    } else {
        BIND_WINDOW
    };
    let mut timer = pacer();
    let mut readers: JoinSet<Option<Socket>> = JoinSet::new();
    let start = Instant::now();
    let mut remaining = count;
    let mut used = HashSet::new();
    loop {
        tokio::select! {
            biased;
            Some(result) = readers.join_next(), if !readers.is_empty() => {
                if let Ok(Some(socket)) = result {
                    // The earlier datagram can have arrived before the remote
                    // filter opened. Confirm on the verified socket only.
                    socket.send_to(&send, peer).await.ok()?;
                    return Some(socket);
                }
            }
            _ = timer.tick(), if remaining > 0 && readers.len() < max_live => {
                remaining -= 1;
                if start.elapsed() >= window {
                    remaining = 0;
                    continue;
                }
                // Dual pools can follow the local port's parity. Bias a
                // majority of binds toward the profiled socket's parity.
                let port = match parity {
                    Some(bit) if remaining % 4 != 0 => rand::thread_rng().gen_range(16384u16..32767) * 2 + bit,
                    _ => 0,
                };
                let Ok(socket) = net.bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).await else {
                    continue;
                };
                if !used.insert(socket.local_addr().ok()?.port()) {
                    continue;
                }
                #[cfg(unix)]
                if !headroom(&socket, limit) {
                    remaining = 0;
                    continue;
                }
                if socket.send_to(&send, peer).await.is_err() {
                    continue;
                }
                let reader = readers.spawn(read_indication(socket, peer, expected));
                if count > max_live {
                    oldest.push_back(reader);
                    if oldest.len() == max_live && remaining > 0 {
                        // JoinSet observes cancellation before a replacement
                        // is bound. The last batch stays alive for replies.
                        oldest.pop_front()?.abort();
                    }
                }
            }
            else => return None,
        }
    }
}

async fn read_indication(socket: Socket, peer: SocketAddr, expected: Packet) -> Option<Socket> {
    let mut buf = [0u8; 21];
    for _ in 0..4 {
        if let Ok((20, source)) = socket.recv_from(&mut buf).await {
            if source == peer && buf[..20] == expected {
                return Some(socket);
            }
        }
    }
    None
}

async fn listen(
    net: &Net,
    peer: SocketAddr,
    slots: &[(u16, Packet)],
    race: &Rendezvous,
) -> Option<(u16, Socket)> {
    let mut mask = [0u8; MASK];
    let mut tokens = HashMap::new();
    let mut readers = JoinSet::new();
    let mut timer = pacer();
    let limit = descriptor_limit();
    let started = Instant::now();
    for (i, &(port, token)) in slots.iter().take(capacity(limit)).enumerate() {
        timer.tick().await;
        if started.elapsed() >= BIND_WINDOW {
            break;
        }
        let socket = match net
            .bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .await
        {
            Ok(socket) => socket,
            Err(_) => continue,
        };
        #[cfg(unix)]
        if !headroom(&socket, limit) {
            break;
        }
        if socket
            .send_to(&indication(rand::random()), peer)
            .await
            .is_err()
        {
            continue;
        }
        mask[i / 8] |= 1 << (i % 8);
        tokens.insert(token, port);
        // Do not deliver anything to ICE from these trial sockets until
        // both source and transaction match the same negotiation.
        readers.spawn(async move {
            let mut buf = [0u8; 21];
            for _ in 0..4 {
                let Ok((n, src)) = socket.recv_from(&mut buf).await else {
                    // A delayed ICMP unreachable can surface as a receive
                    // error on Windows. Retain the same bounded read budget.
                    continue;
                };
                if src == peer && n == 20 {
                    return Some((Packet::try_from(&buf[..n]).ok()?, socket));
                }
            }
            None
        });
    }
    if readers.is_empty() {
        return None;
    }
    race.bound.set(mask).ok()?;
    race.bound_ready.notify_one();
    while let Some(result) = readers.join_next().await {
        if let Ok(Some((packet, socket))) = result {
            if let Some(&port) = tokens.get(&packet) {
                return Some((port, socket));
            }
        }
    }
    None
}
