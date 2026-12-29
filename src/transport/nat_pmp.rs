//! RFC 6886 UDP leases, only after explicit PCP version negotiation.
use super::{renewal_delay, Result};
use anyhow::{bail, ensure};
use directlink_platform::network::public_v4;
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::{Duration, Instant},
};

pub(super) fn unsupported(bytes: &[u8]) -> bool {
    // RFC 6886 section 3.5. The response uses opcode zero.
    matches!(bytes, [0, 0, 0, 1, _, _, _, _])
}

pub(super) struct Lease {
    internal: u16,
    external: u16,
    address: Option<Ipv4Addr>,
    sent: bool,
}

fn exchange<T>(
    socket: &UdpSocket,
    request: &[u8],
    active: &impl Fn() -> bool,
    parse: impl Fn(&[u8]) -> Option<T>,
) -> Result<T> {
    let mut bytes = [0; 17];
    for delay in [250, 500, 1000] {
        ensure!(active(), "trial ended");
        socket.send(request)?;
        let deadline = Instant::now() + Duration::from_millis(delay);
        for _ in 0..8 {
            ensure!(active(), "trial ended");
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            socket.set_read_timeout(Some(remaining.min(Duration::from_millis(250))))?;
            match socket.recv(&mut bytes) {
                Ok(n) => {
                    let reply = &bytes[..n];
                    if n >= 4 && reply[0] == 0 && reply[1] == request[1] | 128 {
                        ensure!(reply[2..4] == [0, 0], "gateway refused NAT-PMP");
                        if let Some(value) = parse(reply) {
                            return Ok(value);
                        }
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    bail!("no matching NAT-PMP reply")
}

impl Lease {
    pub(super) fn new(internal: u16) -> Result<Self> {
        ensure!(internal >= 2048, "invalid NAT-PMP port");
        Ok(Self {
            internal,
            external: 0,
            address: None,
            sent: false,
        })
    }

    fn request(&self, lifetime: u32) -> [u8; 12] {
        let mut request = [0; 12];
        request[1] = 1;
        request[4..6].copy_from_slice(&self.internal.to_be_bytes());
        if lifetime > 0 {
            request[6..8].copy_from_slice(&self.external.to_be_bytes());
            request[8..12].copy_from_slice(&lifetime.to_be_bytes());
        }
        request
    }

    fn mapping(&self, reply: &[u8]) -> Option<(u16, u32)> {
        if reply.len() != 16
            || reply[..4] != [0, 129, 0, 0]
            || reply[8..10] != self.internal.to_be_bytes()
        {
            return None;
        }
        Some((
            u16::from_be_bytes(reply[10..12].try_into().ok()?),
            u32::from_be_bytes(reply[12..16].try_into().ok()?),
        ))
    }

    pub(super) fn renew(
        &mut self,
        socket: &UdpSocket,
        seconds: u32,
        active: impl Fn() -> bool,
    ) -> Result<(SocketAddrV4, Duration)> {
        let wan = exchange(socket, &[0, 0], &active, super::super::igd::pmp_response)?;
        ensure!(
            public_v4(wan) && self.address.is_none_or(|previous| previous == wan),
            "unusable NAT-PMP address"
        );
        ensure!(
            active() && (30..=180).contains(&seconds),
            "invalid NAT-PMP lease"
        );
        self.sent = true;
        let (port, granted) = exchange(socket, &self.request(seconds), &active, |reply| {
            self.mapping(reply)
        })?;
        let endpoint = SocketAddrV4::new(wan, port);
        let delay = renewal_delay(endpoint, granted, seconds)?;
        ensure!(
            self.external == 0 || self.external == port,
            "NAT-PMP port changed"
        );
        self.external = port;
        self.address = Some(wan);
        Ok((endpoint, delay))
    }

    pub(super) fn release(&self, socket: &UdpSocket) {
        if self.sent {
            // A zero internal port deletes every mapping. Our ICE socket is
            // still held, and its checked nonzero port is always specified.
            let _ = socket.send(&self.request(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downgrade_requires_the_exact_version_error() {
        let response = [0, 0, 0, 1, 0, 0, 0, 2];
        assert!(unsupported(&response));
        for index in 0..4 {
            let mut wrong = response;
            wrong[index] ^= 1;
            assert!(!unsupported(&wrong));
        }
        assert!(!unsupported(&response[..7]));
    }

    #[test]
    fn udp_renewal_and_deletion_are_scoped_to_one_socket() {
        assert!(Lease::new(0).is_err());
        let mut lease = Lease::new(0x8123).unwrap();
        assert_eq!(
            lease.request(180),
            [0, 1, 0, 0, 129, 35, 0, 0, 0, 0, 0, 180]
        );
        let mut reply = [0, 129, 0, 0, 0, 0, 0, 10, 129, 35, 200, 0, 0, 0, 0, 60];
        assert_eq!(lease.mapping(&reply), Some((51200, 60)));
        reply[9] ^= 1;
        assert!(lease.mapping(&reply).is_none());
        assert!(lease.mapping(&reply[..12]).is_none());
        lease.external = 51200;
        assert_eq!(
            lease.request(180),
            [0, 1, 0, 0, 129, 35, 200, 0, 0, 0, 0, 180]
        );
        assert_eq!(lease.request(0), [0, 1, 0, 0, 129, 35, 0, 0, 0, 0, 0, 0]);
    }
}
