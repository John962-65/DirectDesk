//! Loss repair for negotiated desktop SCTP datagrams, inside DTLS.
//! Original datagrams always leave immediately. A gap that survives the
//! reordering window requests one recent packet. Subsequent bursts can use
//! one XOR parity datagram per eight packets. SCTP remains authoritative.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const HEADER: usize = 4;
// 1191 SCTP + 4 repair + 37 DTLS + 8 UDP + 40 IPv6 = 1280.
pub const MAX_PAYLOAD: usize = 1191;
const DATA: u16 = 0;
const RETRANSMIT: u16 = 1;
const REQUEST: u16 = 0x4000;
const TAIL: u16 = 0x4001;
const TAIL_DELAY: Duration = Duration::from_millis(24);
const PARITY: u16 = 0x8000;
const GROUP: u16 = 8;
// A 120 Mbit/s stream can pass 1,600 packets before a NACK returns
// over a 120 ms link. Age out idle traffic and cap the payload history
// at 2.34 MiB per direction even on a faster path.
const CACHE: usize = 2048;
const BLOCKS: usize = CACHE / GROUP as usize;
const REORDER: Duration = Duration::from_millis(8);
const LIFETIME: Duration = Duration::from_millis(240);
const WEAK: Duration = Duration::from_secs(3);

fn packet(kind: u16, seq: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[derive(Default)]
struct Parity {
    data: Vec<u8>,
    length: u16,
}

impl Parity {
    fn add(&mut self, data: &[u8]) {
        self.length ^= data.len() as u16;
        if data.len() > self.data.len() {
            self.data.resize(data.len(), 0);
        }
        for (dst, src) in self.data.iter_mut().zip(data) {
            *dst ^= *src;
        }
    }
}

struct Cached {
    sent: Instant,
    wire: Vec<u8>,
}

#[derive(Default)]
pub struct Sender {
    seq: u16,
    cache: VecDeque<Cached>,
    credit: usize,
    weak_until: Option<Instant>,
    pub tail: Option<Instant>,
    parity: Parity,
    group_size: usize,
    pub resent: u64,
    pub parity_sent: u64,
}

impl Sender {
    pub fn encode(&mut self, data: &[u8], now: Instant) -> (Vec<u8>, Option<Vec<u8>>) {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let wire = packet(DATA, seq, data);
        while self.cache.len() >= CACHE
            || self
                .cache
                .front()
                .is_some_and(|old| now.duration_since(old.sent) > LIFETIME)
        {
            self.cache.pop_front();
        }
        self.cache.push_back(Cached {
            sent: now,
            wire: wire.clone(),
        });
        // Parity, retransmits and tail probes share a fifth of original
        // record bytes with a three-packet burst limit.
        self.credit = (self.credit + wire.len() / 5).min(3 * (HEADER + MAX_PAYLOAD));
        self.tail = self
            .weak_until
            .filter(|&end| now < end)
            .map(|_| now + TAIL_DELAY);
        if seq % GROUP == 0 {
            self.parity = Parity::default();
            self.group_size = 0;
        }
        self.parity.add(data);
        self.group_size += data.len();
        let extra = if self.seq % GROUP == 0
            && self.weak_until.is_some_and(|end| now < end)
            && self.group_size >= 5 * self.parity.data.len()
            && self.credit >= HEADER + self.parity.data.len()
        {
            let parity = packet(PARITY | self.parity.length, seq / GROUP, &self.parity.data);
            self.credit -= parity.len();
            self.parity_sent += 1;
            Some(parity)
        } else {
            None
        };
        (wire, extra)
    }

    // Tell an idle peer where the burst ended so a lost final segment
    // can be requested before SCTP's retransmission timer. One marker per
    // burst on recently lossy paths, with no reply when delivery is complete.
    pub fn tail_probe(&mut self, now: Instant) -> Option<Vec<u8>> {
        let due = self.tail?;
        if now < due {
            return None;
        }
        self.tail = None;
        if now.duration_since(due) >= LIFETIME - TAIL_DELAY {
            return None;
        }
        // Reserve space for the outer IPv6, UDP and DTLS headers too.
        self.credit = self.credit.checked_sub(HEADER + 85)?;
        Some(packet(TAIL, self.seq, &[]))
    }

    pub fn retry(&mut self, seq: u16, now: Instant) -> Option<Vec<u8>> {
        let last_sent = self.cache.back()?.sent;
        // Original records are contiguous, including spent retry slots.
        // Index from the next sequence number to handle u16 wrap in O(1).
        let distance = usize::from(self.seq.wrapping_sub(seq));
        let index = self.cache.len().checked_sub(distance)?;
        let record = self.cache.get_mut(index)?;
        if record.wire.is_empty() || now.duration_since(record.sent) > LIFETIME {
            return None;
        }
        // A first NACK can arrive after the whole burst was sent. Arm
        // its tail here as well, so the final packet can still be recovered
        // without waiting for more application data.
        if self.weak_until.is_none_or(|until| now >= until) {
            self.tail = Some(last_sent + TAIL_DELAY);
        }
        self.weak_until = Some(now + WEAK);
        self.credit = self.credit.checked_sub(record.wire.len())?;
        let mut wire = std::mem::take(&mut record.wire);
        wire[..2].copy_from_slice(&RETRANSMIT.to_be_bytes());
        self.resent += 1;
        Some(wire)
    }
}

struct Block {
    id: u16,
    mask: u8,
    parity: Parity,
    received_parity: bool,
}

impl Block {
    fn recover(&mut self) -> Option<(u16, Vec<u8>)> {
        if !self.received_parity || self.mask.count_zeros() != 1 {
            return None;
        }
        let missing = self.mask.trailing_ones() as u16;
        let length = usize::from(self.parity.length);
        if length == 0 || length > self.parity.data.len() {
            return None;
        }
        let mut data = std::mem::take(&mut self.parity.data);
        data.truncate(length);
        self.mask = u8::MAX;
        Some((self.id * GROUP + missing, data))
    }
}

#[derive(Default)]
pub struct Receiver {
    next: u16,
    blocks: Vec<Option<Block>>,
    missing: VecDeque<(u16, Instant)>,
    ready: VecDeque<Vec<u8>>,
    pub retransmitted: u64,
    pub recovered: u64,
    pub requested: u64,
}

impl Receiver {
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        self.ready.pop_front()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.missing.front().map(|pair| pair.1)
    }

    pub fn request(&mut self, now: Instant) -> Option<Vec<u8>> {
        while self.deadline().is_some_and(|due| due <= now) {
            let (seq, due) = self.missing.pop_front()?;
            if now.duration_since(due) < LIFETIME {
                self.requested += 1;
                return Some(packet(REQUEST, seq, &[]));
            }
        }
        None
    }

    fn observe_gap(&mut self, seq: u16, now: Instant) {
        let gap = seq.wrapping_sub(self.next);
        if gap < 0x8000 {
            if gap <= GROUP {
                for offset in 0..gap {
                    if self.missing.len() >= GROUP as usize {
                        break;
                    }
                    self.missing
                        .push_back((self.next.wrapping_add(offset), now + REORDER));
                }
            }
            self.next = seq;
        }
    }

    fn observe(&mut self, seq: u16, now: Instant) {
        self.observe_gap(seq, now);
        if seq == self.next {
            self.next = seq.wrapping_add(1);
        }
        self.missing.retain(|(missing, _)| *missing != seq);
    }

    // The caller drains ready before reading the next record, so at most
    // one original and one reconstructed datagram can be waiting.
    pub fn receive(&mut self, wire: &[u8], now: Instant) -> Option<u16> {
        if !(HEADER..=HEADER + MAX_PAYLOAD).contains(&wire.len()) {
            return None;
        }
        let kind = u16::from_be_bytes([wire[0], wire[1]]);
        let seq = u16::from_be_bytes([wire[2], wire[3]]);
        let data = &wire[HEADER..];
        if kind == REQUEST && data.is_empty() {
            return Some(seq);
        }
        if data.is_empty() {
            if kind == TAIL && seq.wrapping_sub(self.next) <= GROUP {
                self.observe_gap(seq, now);
            }
            return None;
        }
        let id = match kind {
            DATA | RETRANSMIT => seq / GROUP,
            k if k & 0xf800 == PARITY && seq <= u16::MAX / GROUP => seq,
            _ => return None,
        };
        // Keep masks through a full sender retry window. A late original
        // and its retransmission must still be recognized as one packet.
        let slot = usize::from(id) % BLOCKS;
        if slot >= self.blocks.len() {
            self.blocks.resize_with(slot + 1, || None);
        }
        let cell = &mut self.blocks[slot];
        // A late retry or parity packet from the previous turn of the ring
        // must not evict a newer group and make it eligible for delivery twice.
        let anchor = self.next.wrapping_sub(1);
        if cell.as_ref().is_some_and(|block| {
            block.id != id
                && usize::from(anchor.wrapping_sub(block.id * GROUP)) < CACHE
                && (CACHE..0x8000).contains(&usize::from(anchor.wrapping_sub(id * GROUP)))
        }) {
            return None;
        }
        if cell.as_ref().is_none_or(|block| block.id != id) {
            *cell = Some(Block {
                id,
                mask: 0,
                parity: Parity::default(),
                received_parity: false,
            });
        }
        let block = cell.as_mut()?;
        if matches!(kind, DATA | RETRANSMIT) {
            let bit = 1 << (seq % GROUP);
            if block.mask & bit != 0 {
                return None;
            }
            block.mask |= bit;
            if kind == RETRANSMIT {
                self.retransmitted += 1;
            }
            self.ready.push_back(data.to_vec());
            block.parity.add(data);
        } else {
            if block.received_parity {
                return None;
            }
            block.received_parity = true;
            block.parity.add(data);
            // XOR the original lengths rather than the parity packet size.
            block.parity.length ^= data.len() as u16 ^ (kind & 0x07ff);
        }
        let restored = block.recover();
        if matches!(kind, DATA | RETRANSMIT) {
            self.observe(seq, now);
        }
        if let Some((missing, payload)) = restored {
            self.observe(missing, now);
            self.recovered += 1;
            self.ready.push_back(payload);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(index: u16) -> Vec<u8> {
        vec![index as u8; MAX_PAYLOAD - (index % GROUP) as usize * 17]
    }

    fn group(tx: &mut Sender, now: Instant) -> (Vec<Vec<u8>>, Vec<u8>) {
        tx.weak_until = Some(now + WEAK);
        let mut originals = vec![];
        for index in 0..GROUP {
            let (wire, parity) = tx.encode(&payload(index), now);
            originals.push(wire);
            if let Some(parity) = parity {
                assert_eq!(index + 1, GROUP);
                return (originals, parity);
            }
        }
        panic!("missing parity");
    }

    #[test]
    fn healthy_path_delivers_immediately_even_across_wrap() {
        let now = Instant::now();
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        for index in 0..=u16::MAX as usize + 32 {
            let bytes = index.to_be_bytes();
            let (data, parity) = tx.encode(&bytes, now);
            assert!(parity.is_none());
            assert!(rx.receive(&data, now).is_none());
            assert_eq!(rx.pop().unwrap(), bytes);
            assert!(rx.pop().is_none() && rx.deadline().is_none());
        }
        assert_eq!(tx.cache.len(), CACHE);
        assert_eq!(rx.blocks.len(), CACHE / usize::from(GROUP));
    }

    #[test]
    fn high_rate_nack_survives_a_round_trip_and_sequence_wrap() {
        let start = Instant::now();
        // 1,191 bytes every 80 us, with a 120 ms RTT and 8 ms reordering.
        let mut tx = Sender {
            seq: u16::MAX - 10,
            ..Sender::default()
        };
        let mut rx = Receiver {
            next: tx.seq,
            ..Receiver::default()
        };
        let missing = tx.seq;
        let original = tx.encode(&payload(missing), start).0;
        let packet_time = Duration::from_micros(80);
        let transit = Duration::from_millis(60);
        let mut requested = None;
        for i in 1..=1601 {
            let sent = start + packet_time * i;
            let (wire, _) = tx.encode(&payload(tx.seq), sent);
            rx.receive(&wire, sent + transit);
            assert!(rx.pop().is_some());
            if let Some(request) = rx.request(sent + transit) {
                assert!(requested.is_none());
                requested = Receiver::default().receive(&request, sent + transit);
            }
        }
        assert_eq!(requested, Some(missing));
        let now = start + packet_time * 1601;
        assert!(tx.retry(tx.seq, now).is_none());
        let retry = tx.retry(missing, now).unwrap();
        assert!(tx.retry(missing, now).is_none());
        rx.receive(&retry, now + transit);
        rx.receive(&original, now + transit);
        assert_eq!(rx.pop(), Some(payload(missing)));
        assert!(rx.pop().is_none());
        assert_eq!(rx.retransmitted, 1);
    }

    #[test]
    fn stale_or_evicted_nacks_cannot_resend_the_current_record() {
        let now = Instant::now();
        let mut tx = Sender::default();
        for seq in 0..=CACHE {
            tx.encode(&payload(seq as u16), now);
        }
        assert!(tx.retry(0, now).is_none());
        assert!(tx.retry(1, now).is_some());
        let later = now + LIFETIME + REORDER;
        tx.encode(&payload(tx.seq), later);
        assert_eq!(tx.cache.len(), 1);
        assert!(tx.retry(CACHE as u16, later).is_none());
        assert!(tx.retry(tx.seq.wrapping_add(1), later).is_none());
    }

    #[test]
    fn stale_packet_cannot_replace_a_newer_group_in_the_same_slot() {
        let now = Instant::now();
        let mut rx = Receiver::default();
        let newest = packet(DATA, CACHE as u16, b"new");
        rx.receive(&newest, now);
        assert_eq!(rx.pop().unwrap(), b"new");
        rx.receive(&packet(RETRANSMIT, 0, b"old"), now);
        rx.receive(&packet(PARITY, 0, b"old"), now);
        rx.receive(&newest, now);
        assert!(rx.pop().is_none());
    }

    #[test]
    fn small_reordering_cancels_the_request() {
        let now = Instant::now();
        let mut rx = Receiver::default();
        rx.receive(&packet(DATA, 1, b"second"), now);
        assert_eq!(rx.pop().unwrap(), b"second");
        assert!(rx.request(now + REORDER / 2).is_none());
        rx.receive(&packet(DATA, 0, b"first"), now + REORDER / 2);
        assert_eq!(rx.pop().unwrap(), b"first");
        assert!(rx.request(now + REORDER).is_none());
        assert_eq!(rx.requested, 0);
    }

    #[test]
    fn one_delayed_request_restores_the_missing_packet_only_once() {
        let now = Instant::now();
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let mut missing = vec![];
        for index in 0..8 {
            let (data, parity) = tx.encode(&payload(index), now);
            assert!(parity.is_none());
            if index == 4 {
                missing = data;
                continue;
            }
            rx.receive(&data, now);
            assert_eq!(rx.pop().unwrap(), payload(index));
        }
        let due = now + REORDER;
        let request = rx.request(due).unwrap();
        let index = Receiver::default().receive(&request, due).unwrap();
        assert_eq!(index, 4);
        assert!(rx.request(due).is_none());
        let retry = tx.retry(index, due).unwrap();
        assert!(tx.retry(index, due).is_none());
        rx.receive(&retry, due);
        rx.receive(&missing, due);
        rx.receive(&retry, due);
        assert_eq!(rx.pop().unwrap(), payload(index));
        assert!(rx.pop().is_none());
        assert_eq!((rx.requested, tx.resent, rx.retransmitted), (1, 1, 1));
        assert!(tx.retry(5, now + LIFETIME + REORDER).is_none());
        assert!(tx.retry(9, due).is_none());
        for _ in 0..GROUP {
            assert!(tx.encode(&payload(0), now + WEAK + REORDER).1.is_none());
        }
    }

    #[test]
    fn parity_repairs_every_position_and_length_even_if_it_arrives_first() {
        let now = Instant::now();
        for lost in 0..GROUP {
            for early in [true, false] {
                let mut tx = Sender::default();
                let mut rx = Receiver::default();
                let (data, parity) = group(&mut tx, now);
                if early {
                    rx.receive(&parity, now);
                }
                for (index, original) in data.iter().enumerate() {
                    if index != usize::from(lost) {
                        rx.receive(original, now);
                        rx.receive(original, now);
                        assert_eq!(rx.pop().unwrap(), payload(index as u16));
                    }
                }
                rx.receive(&parity, now);
                rx.receive(&parity, now);
                rx.receive(&data[usize::from(lost)], now);
                assert_eq!(rx.pop().unwrap(), payload(lost));
                assert!(rx.pop().is_none());
                assert_eq!((tx.parity_sent, rx.recovered), (1, 1));
                assert!(rx.request(now + REORDER).is_none());
            }
        }
    }

    #[test]
    fn burst_needs_a_retry_before_parity_can_repair_the_other_loss() {
        let now = Instant::now();
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        let (data, parity) = group(&mut tx, now);
        for i in [0, 1, 4, 5, 6, 7] {
            rx.receive(&data[i], now);
            assert!(rx.pop().is_some());
        }
        rx.receive(&parity, now);
        assert!(rx.pop().is_none());
        let due = now + REORDER;
        assert_eq!(rx.request(due).unwrap(), packet(REQUEST, 2, &[]));
        // Additional original bytes fund the repair without exceeding the budget.
        for _ in 0..4 {
            tx.encode(&payload(0), due);
        }
        rx.receive(&tx.retry(2, due).unwrap(), due);
        assert_eq!(rx.pop().unwrap(), payload(2));
        assert_eq!(rx.pop().unwrap(), payload(3));
        assert!(rx.request(due).is_none());
        assert_eq!((rx.recovered, rx.retransmitted), (1, 1));
    }

    #[test]
    fn tail_loss_has_one_probe_and_one_request_without_any_later_data() {
        let now = Instant::now();
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        for index in 0..6 {
            let (data, _) = tx.encode(&payload(index), now);
            rx.receive(&data, now);
            rx.pop();
        }
        assert!(tx.tail.is_none());
        assert!(tx.retry(0, now).is_some());
        let (lost, _) = tx.encode(&payload(6), now);
        let due = now + TAIL_DELAY;
        assert!(tx.tail_probe(due - Duration::from_millis(1)).is_none());
        assert!(rx.request(due).is_none());
        let hint = tx.tail_probe(due).unwrap();
        assert!(tx.tail_probe(due).is_none());
        rx.receive(&hint, due);
        rx.receive(&hint, due);
        let when = due + REORDER;
        assert_eq!(rx.request(when).unwrap(), packet(REQUEST, 6, &[]));
        assert!(rx.request(when).is_none());
        rx.receive(&lost, when);
        assert_eq!(rx.pop().unwrap(), payload(6));
        let (next, _) = tx.encode(&payload(7), when);
        rx.receive(&next, when);
        rx.receive(&hint, when);
        assert_eq!(rx.pop().unwrap(), payload(7));
        assert!(rx.deadline().is_none());
        assert!(tx.tail_probe(when + LIFETIME).is_none());
    }

    #[test]
    fn initial_burst_recovers_both_a_gap_and_its_final_packet() {
        let now = Instant::now();
        let mut tx = Sender::default();
        let mut rx = Receiver::default();
        for index in 0..14 {
            let (data, parity) = tx.encode(&payload(index), now);
            assert!(parity.is_none());
            if index != 9 && index != 13 {
                rx.receive(&data, now);
                assert_eq!(rx.pop().unwrap(), payload(index));
            }
        }
        assert!(tx.tail.is_none());
        let first = now + REORDER;
        assert_eq!(rx.request(first).unwrap(), packet(REQUEST, 9, &[]));
        rx.receive(&tx.retry(9, first).unwrap(), first);
        assert_eq!(rx.pop().unwrap(), payload(9));
        let due = now + TAIL_DELAY;
        rx.receive(&tx.tail_probe(due).unwrap(), due);
        let last = due + REORDER;
        assert_eq!(rx.request(last).unwrap(), packet(REQUEST, 13, &[]));
        rx.receive(&tx.retry(13, last).unwrap(), last);
        assert_eq!(rx.pop().unwrap(), payload(13));
        assert!(tx.tail_probe(last + TAIL_DELAY).is_none());
        assert!(rx.request(last + REORDER).is_none());
        assert_eq!((rx.requested, tx.resent, rx.retransmitted), (2, 2, 2));
    }

    #[test]
    fn retry_and_parity_share_a_byte_budget_and_bounded_history() {
        let now = Instant::now();
        let mut tx = Sender::default();
        let mut original = 0;
        let mut repair = 0;
        for index in 0..4096 {
            let (wire, extra) = tx.encode(&payload(index), now);
            original += wire.len();
            repair += extra.map_or(0, |bytes| bytes.len());
            if index % 16 < 4 {
                repair += tx.retry(index, now).map_or(0, |bytes| bytes.len());
            }
            assert!(repair <= original / 5);
        }
        assert!(tx.retry(0, now).is_none());
        assert!(tx.resent > 0 && tx.parity_sent > 0);
        assert_eq!(tx.cache.len(), CACHE);
    }

    #[test]
    fn malformed_controls_and_stale_gaps_do_not_create_work() {
        let now = Instant::now();
        let mut rx = Receiver::default();
        for invalid in [
            vec![0; HEADER - 1],
            vec![0; MAX_PAYLOAD + HEADER + 1],
            packet(REQUEST, 1, b"nested"),
            packet(PARITY, u16::MAX, b"invalid"),
            packet(0xffff, 1, b"unknown"),
            packet(DATA, 2, &[]),
        ] {
            assert!(rx.receive(&invalid, now).is_none());
        }
        assert!(rx.pop().is_none() && rx.blocks.is_empty() && rx.deadline().is_none());
        rx.receive(&packet(DATA, 5000, b"x"), now);
        assert!(rx.deadline().is_none());
        for index in (5002..5050).step_by(2) {
            rx.receive(&packet(DATA, index, b"x"), now);
            rx.pop();
        }
        assert_eq!(rx.missing.len(), GROUP as usize);
        assert!(rx.request(now + LIFETIME + REORDER).is_none());
        assert!(rx.deadline().is_none());
    }
}
