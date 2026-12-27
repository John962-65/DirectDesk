//! On-link IPv4 discovery. Advertisements supply no dial address or port.
//! A paired receiver emits a changing rendezvous hint only while disconnected.
use super::profile::{Device, Pair, Settings};
use hbb_common::{
    anyhow::{anyhow, ensure},
    futures::future::select_all,
    tokio::net::{TcpListener, TcpSocket, TcpStream, UdpSocket},
    ResultType,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use uuid::Uuid;

const PORT: u16 = 45471;
const MAGIC: &[u8] = b"DD-MOUSE/1 ";
const MAX_PACKET: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    pub ip: Ipv4Addr,
    mask: u32,
}

impl Link {
    fn new(ip: Ipv4Addr, prefix: u8) -> Option<Self> {
        if !(ip.is_private() || ip.is_link_local()) || !(8..=30).contains(&prefix) {
            return None;
        }
        let mask = u32::MAX << (32 - prefix);
        let link = Self { ip, mask };
        link.host(ip).then_some(link)
    }

    fn broadcast(self) -> Ipv4Addr {
        (u32::from(self.ip) | !self.mask).into()
    }

    fn host(self, ip: Ipv4Addr) -> bool {
        let network = u32::from(self.ip) & self.mask;
        (ip.is_private() || ip.is_link_local())
            && (u32::from(ip) & self.mask) == network
            && u32::from(ip) != network
            && ip != self.broadcast()
    }

    fn locate(links: &[Self], peer: Ipv4Addr) -> Option<Self> {
        if links.iter().any(|link| link.ip == peer) {
            return None;
        }
        links
            .iter()
            .copied()
            .filter(|link| link.host(peer))
            .max_by_key(|link| link.mask)
    }
}

pub fn links() -> Vec<Link> {
    let mut links = Vec::new();
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        if matches!(
            interface.oper_status,
            if_addrs::IfOperStatus::Down | if_addrs::IfOperStatus::LowerLayerDown
        ) {
            continue;
        }
        let if_addrs::IfAddr::V4(addr) = interface.addr else {
            continue;
        };
        let name = interface.name.to_ascii_lowercase();
        if addr.broadcast.is_none()
            || [
                "tun",
                "utun",
                "tap",
                "wg",
                "tailscale",
                "docker",
                "veth",
                "virbr",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        if let Some(link) = Link::new(addr.ip, addr.prefixlen) {
            links.push(link);
        }
    }
    links.sort_unstable();
    links.dedup();
    links
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Beacon {
    Pair(Device),
    Resume { nonce: Uuid, hint: [u8; 16] },
}

fn hint(pair: Pair, nonce: Uuid) -> [u8; 16] {
    // A matching hint only saves needless connection attempts. Both peers
    // must still authenticate the other end's pinned Noise static key.
    let hash = Sha256::new()
        .chain_update(MAGIC)
        .chain_update(pair.link.as_bytes())
        .chain_update(nonce.as_bytes())
        .finalize();
    hash[..16].try_into().unwrap()
}

impl Beacon {
    fn encode(settings: Settings) -> Option<Vec<u8>> {
        let beacon = match settings.pair {
            Some(pair) if pair.edge.is_some() => return None,
            Some(pair) => {
                let nonce = Uuid::new_v4();
                Self::Resume {
                    nonce,
                    hint: hint(pair, nonce),
                }
            }
            None => Self::Pair(settings.local()?),
        };
        let mut packet = MAGIC.to_vec();
        serde_json::to_writer(&mut packet, &beacon).ok()?;
        Some(packet)
    }

    fn decode(packet: &[u8], settings: Settings) -> Option<Device> {
        if packet.len() > MAX_PACKET {
            return None;
        }
        let beacon = serde_json::from_slice(packet.strip_prefix(MAGIC)?).ok()?;
        match (beacon, settings.pair) {
            (Self::Pair(peer), None) if !peer.id.is_nil() && Some(peer.id) != settings.id => {
                Some(peer)
            }
            (Self::Resume { nonce, hint: value }, Some(pair))
                if pair.edge.is_some() && hint(pair, nonce) == value =>
            {
                Some(pair.peer)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Endpoint {
    pub local: Link,
    pub peer: Ipv4Addr,
}

impl Endpoint {
    pub async fn connect(self) -> ResultType<TcpStream> {
        let socket = TcpSocket::new_v4()?;
        socket.bind(SocketAddrV4::new(self.local.ip, 0).into())?;
        socket2::SockRef::from(&socket).set_ttl_v4(1)?;
        Ok(socket
            .connect(SocketAddrV4::new(self.peer, PORT).into())
            .await?)
    }
}

pub struct Discovery {
    pub links: Vec<Link>,
    listeners: Vec<TcpListener>,
    senders: Vec<(UdpSocket, Ipv4Addr)>,
    receiver: Option<UdpSocket>,
}

impl Discovery {
    pub async fn open(links: Vec<Link>, settings: Settings) -> ResultType<Self> {
        let initiator = settings.pair.map(|pair| pair.edge.is_some());
        let mut listeners = Vec::new();
        let mut senders = Vec::new();
        if initiator != Some(true) {
            for link in &links {
                let Ok(listener) = TcpListener::bind((link.ip, PORT)).await else {
                    continue;
                };
                listener.set_ttl(1)?;
                let socket = UdpSocket::bind((link.ip, 0)).await?;
                socket.set_ttl(1)?;
                socket.set_broadcast(true)?;
                senders.push((socket, link.broadcast()));
                listeners.push(listener);
            }
            ensure!(!listeners.is_empty(), "LAN port unavailable");
        }
        let receiver = if initiator == Some(false) {
            None
        } else {
            Some(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)).await?)
        };
        Ok(Self {
            links,
            senders,
            listeners,
            receiver,
        })
    }

    pub async fn announce(&self, settings: Settings) {
        if let Some(bytes) = Beacon::encode(settings) {
            for (tx, target) in &self.senders {
                let _ = tx.send_to(&bytes, (*target, PORT)).await;
            }
        }
    }

    pub async fn receive(&self, settings: Settings) -> ResultType<Option<(Device, Endpoint)>> {
        let Some(socket) = &self.receiver else {
            return std::future::pending().await;
        };
        let mut packet = [0u8; MAX_PACKET + 1];
        let (size, source) = socket.recv_from(&mut packet).await?;
        let SocketAddr::V4(source) = source else {
            return Ok(None);
        };
        let Some(local) = Link::locate(&self.links, *source.ip()) else {
            return Ok(None);
        };
        Ok(Beacon::decode(&packet[..size], settings).map(|device| {
            (
                device,
                Endpoint {
                    local,
                    peer: *source.ip(),
                },
            )
        }))
    }

    pub async fn accept(&self) -> ResultType<Option<(TcpStream, Endpoint)>> {
        if self.listeners.is_empty() {
            return std::future::pending().await;
        }
        let (connection, _, _) =
            select_all(self.listeners.iter().map(|s| Box::pin(s.accept()))).await;
        let (stream, peer) = connection?;
        let SocketAddr::V4(peer) = peer else {
            return Ok(None);
        };
        let Some(local) = Link::locate(&self.links, *peer.ip()) else {
            return Ok(None);
        };
        let local_addr = stream.local_addr().map_err(|_| anyhow!("no interface"))?;
        if local_addr.ip() != local.ip {
            return Ok(None);
        }
        stream.set_ttl(1)?;
        Ok(Some((
            stream,
            Endpoint {
                local,
                peer: *peer.ip(),
            },
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::super::profile::Os;
    use super::super::Edge;
    use super::*;

    #[test]
    fn discovery_never_dials_out_of_subnet_or_an_address_in_the_payload() {
        let link = Link::new([192, 168, 42, 7].into(), 24).unwrap();
        let other = Link::new([192, 168, 42, 8].into(), 24).unwrap();
        for ip in [
            [192, 168, 42, 0],
            [192, 168, 42, 255],
            [192, 168, 42, 7],
            [192, 168, 42, 8],
            [192, 168, 43, 9],
            [127, 0, 0, 1],
            [203, 0, 113, 5],
        ] {
            assert!(Link::locate(&[link, other], ip.into()).is_none());
        }
        assert_eq!(Link::locate(&[link], [192, 168, 42, 10].into()), Some(link));
        assert!(Link::new([203, 0, 113, 1].into(), 24).is_none());
        assert!(Link::new([192, 168, 42, 7].into(), 32).is_none());
        assert!(Link::new([192, 168, 42, 7].into(), 0).is_none());
    }

    #[test]
    fn pairing_is_explicit_and_reconnect_beacons_do_not_identify_the_user() {
        let peer = Device {
            id: Uuid::new_v4(),
            os: Os::current(),
        };
        let mut receiver = Settings {
            id: Some(peer.id),
            ..Default::default()
        };
        let mut client = Settings {
            id: Some(Uuid::new_v4()),
            ..Default::default()
        };
        let hello = Beacon::encode(receiver).unwrap();
        assert_eq!(Beacon::decode(&hello, client), Some(peer));
        assert_eq!(Beacon::decode(&hello, receiver), None);
        let pair = Pair {
            peer,
            fingerprint: [1; 32],
            edge: Some(Edge::Top),
            link: Uuid::new_v4(),
        };
        client.pair = Some(pair);
        receiver.pair = Some(Pair {
            edge: None,
            peer: client.local().unwrap(),
            ..pair
        });
        let beacon = Beacon::encode(receiver).unwrap();
        assert_ne!(beacon, Beacon::encode(receiver).unwrap());
        assert!(!String::from_utf8_lossy(&beacon).contains(&peer.id.to_string()));
        assert_eq!(Beacon::decode(&hello, client), None);
        assert_eq!(Beacon::decode(&beacon, client), Some(peer));
        client.pair.as_mut().unwrap().link = Uuid::new_v4();
        assert_eq!(Beacon::decode(&beacon, client), None);
        assert_eq!(Beacon::decode(&beacon, Settings::default()), None);
    }
}
