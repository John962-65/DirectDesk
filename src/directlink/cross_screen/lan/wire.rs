//! Noise XX with device keys held in the desktop keyring. All metadata,
//! including the requested role, is inside the authenticated transport.
use super::{
    profile::{Device, Pair, Settings},
    Edge, Rect,
};
use hbb_common::{
    anyhow::{anyhow, ensure},
    bytes::Bytes,
    futures::{SinkExt, StreamExt},
    tokio::{
        io::{AsyncRead, AsyncWrite},
        net::TcpStream,
        time::timeout,
    },
    tokio_util::codec::{Framed, LengthDelimitedCodec},
    ResultType,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

const PROTOCOL: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
const DOMAIN: &[u8] = b"DirectDesk LAN pointer v1";
const LIMIT: usize = 56 * 1024;

// Old peers ignore progress for unknown transfers. Reserve a non-v4 UUID
// distinct from the nil clipboard announcement so rc.20 stays interoperable.
pub const KEYBOARD_ID: Uuid = Uuid::from_u128(1);

pub fn keyboard_offer(enabled: bool) -> Frame {
    Frame::Files(super::files::Message::Progress {
        id: KEYBOARD_ID,
        received: u64::from(enabled),
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Frame {
    Hello {
        device: Device,
        controller: bool,
        resume: Option<Uuid>,
    },
    Confirm,
    Screen(Rect),
    Alive {
        files: bool,
    },
    Files(super::files::Message),
    Clipboard(super::clipboard::Message),
    Leave,
    Key {
        usage: u8,
        down: bool,
    },
    Mouse {
        mask: i32,
        x: i32,
        y: i32,
    },
}

pub struct Channel<T = TcpStream> {
    socket: Framed<T, LengthDelimitedCodec>,
    noise: snow::TransportState,
    buffer: Vec<u8>,
}

pub struct Auth {
    fingerprint: [u8; 32],
    transcript: [u8; 32],
}

impl Auth {
    pub fn code(&self) -> String {
        let value = u64::from_be_bytes(self.transcript[..8].try_into().unwrap()) % 10_000_000_000;
        format!("{:05} {:05}", value / 100_000, value % 100_000)
    }

    fn validate(
        &self,
        peer: Device,
        edge: Option<Edge>,
        known: Option<Pair>,
        resume: Option<Uuid>,
    ) -> ResultType<Pair> {
        if let Some(pair) = known {
            ensure!(
                peer == pair.peer
                    && pair.edge == edge
                    && pair.fingerprint == self.fingerprint
                    && resume == Some(pair.link),
                "identity changed"
            );
            return Ok(pair);
        }
        ensure!(resume.is_none(), "unknown link");
        Ok(Pair {
            peer,
            fingerprint: self.fingerprint,
            link: Uuid::from_bytes(self.transcript[16..].try_into().unwrap()),
            edge,
        })
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> Channel<T> {
    async fn handshake(stream: T, key: &[u8], initiator: bool) -> ResultType<(Self, Auth)> {
        let mut socket = LengthDelimitedCodec::builder()
            .length_field_length(2)
            .max_frame_length(LIMIT)
            .new_framed(stream);
        let builder = snow::Builder::new(PROTOCOL.parse()?)
            .prologue(DOMAIN)?
            .local_private_key(key)?;
        let mut state = if initiator {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        let mut buffer = [0; 2048];
        while !state.is_handshake_finished() {
            if state.is_my_turn() {
                let len = state.write_message(&[], &mut buffer)?;
                socket.send(Bytes::copy_from_slice(&buffer[..len])).await?;
            } else {
                let packet = socket
                    .next()
                    .await
                    .ok_or_else(|| anyhow!("handshake closed"))??;
                ensure!(
                    state.read_message(&packet, &mut buffer)? == 0,
                    "unexpected payload"
                );
            }
        }
        let auth = Auth {
            fingerprint: Sha256::digest(
                state
                    .get_remote_static()
                    .ok_or_else(|| anyhow!("no device key"))?,
            )
            .into(),
            transcript: state.get_handshake_hash().try_into()?,
        };
        Ok((
            Self {
                socket,
                noise: state.into_transport_mode()?,
                buffer: vec![0; LIMIT],
            },
            auth,
        ))
    }

    pub async fn establish(
        stream: T,
        key: &[u8],
        settings: Settings,
        target: Option<(Device, Edge)>,
    ) -> ResultType<(Self, Pair, Auth)> {
        let controller = target.is_some();
        let local = settings.local().ok_or_else(|| anyhow!("no identity"))?;
        let (mut channel, auth) = Self::handshake(stream, key, controller).await?;
        if let Some(pair) = settings.pair {
            ensure!(
                pair.fingerprint == auth.fingerprint && pair.edge.is_some() == controller,
                "unexpected peer"
            );
        }
        channel
            .send(Frame::Hello {
                device: local,
                controller,
                resume: settings.pair.map(|p| p.link),
            })
            .await?;
        let Frame::Hello {
            device,
            controller: other,
            resume,
        } = channel.read().await?
        else {
            return Err(anyhow!("unexpected handshake"));
        };
        ensure!(
            !device.id.is_nil()
                && device.id != local.id
                && other != controller
                && target.is_none_or(|(expected, _)| expected == device),
            "unexpected role or device"
        );
        let pair = auth.validate(device, target.map(|(_, edge)| edge), settings.pair, resume)?;
        Ok((channel, pair, auth))
    }

    pub async fn send(&mut self, frame: Frame) -> ResultType<()> {
        let n = self
            .noise
            .write_message(&serde_json::to_vec(&frame)?, &mut self.buffer)?;
        timeout(
            Duration::from_secs(1),
            self.socket.send(Bytes::copy_from_slice(&self.buffer[..n])),
        )
        .await??;
        Ok(())
    }

    // Framed retains partial reads if select! chooses a heartbeat or mouse event.
    pub async fn read(&mut self) -> ResultType<Frame> {
        let packet = self
            .socket
            .next()
            .await
            .ok_or_else(|| anyhow!("disconnected"))??;
        let n = self.noise.read_message(&packet, &mut self.buffer)?;
        Ok(serde_json::from_slice(&self.buffer[..n])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio::{self, io::duplex};

    fn test_identity() -> (Settings, Vec<u8>) {
        let settings = Settings {
            id: Some(Uuid::new_v4()),
            enabled: true,
            ..Settings::default()
        };
        let pair = snow::Builder::new(PROTOCOL.parse().unwrap())
            .generate_keypair()
            .unwrap();
        (settings, pair.private)
    }

    #[tokio::test]
    async fn peers_see_same_fresh_code_and_pin_both_identities_for_a_new_transport(
    ) -> ResultType<()> {
        let (mut a, key_a) = test_identity();
        let (mut b, key_b) = test_identity();
        let target = Some((b.local().unwrap(), Edge::Left));
        let (left, right) = duplex(4096);
        let ((_, pair_a, auth_a), (_, pair_b, auth_b)) = tokio::try_join!(
            Channel::establish(left, &key_a, a, target),
            Channel::establish(right, &key_b, b, None)
        )?;
        assert_eq!(auth_a.code(), auth_b.code());
        assert_eq!(pair_a.link, pair_b.link);
        assert_eq!(pair_b.edge, None);
        assert_ne!(pair_a.fingerprint, pair_b.fingerprint);
        a.pair = Some(pair_a);
        b.pair = Some(pair_b);
        let (left, right) = duplex(4096);
        let ((mut sender, _, new_auth), (mut receiver, _, _)) = tokio::try_join!(
            Channel::establish(left, &key_a, a, target),
            Channel::establish(right, &key_b, b, None)
        )?;
        assert_ne!(auth_a.transcript, new_auth.transcript);
        sender
            .send(Frame::Mouse {
                mask: 0,
                x: 11,
                y: 22,
            })
            .await?;
        assert!(matches!(
            receiver.read().await?,
            Frame::Mouse {
                mask: 0,
                x: 11,
                y: 22
            }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn wrong_target_key_role_or_forgotten_peer_cannot_resume() -> ResultType<()> {
        let (mut a, key_a) = test_identity();
        let (mut b, key_b) = test_identity();
        let target = Some((b.local().unwrap(), Edge::Right));
        let (left, right) = duplex(4096);
        let ((_, pair_a, _), (_, pair_b, _)) = tokio::try_join!(
            Channel::establish(left, &key_a, a, target),
            Channel::establish(right, &key_b, b, None)
        )?;
        a.pair = Some(pair_a);
        b.pair = Some(pair_b);
        let (_, wrong) = test_identity();
        for (key, settings, dir) in [
            (&wrong, b, target),
            (&key_b, Settings { pair: None, ..b }, target),
            (&key_b, b, Some((b.local().unwrap(), Edge::Bottom))),
            (
                &key_b,
                b,
                Some((test_identity().0.local().unwrap(), Edge::Right)),
            ),
        ] {
            let (left, right) = duplex(4096);
            let result = tokio::try_join!(
                Channel::establish(left, &key_a, a, dir),
                Channel::establish(right, key, settings, None)
            );
            assert!(result.is_err());
        }
        Ok(())
    }
}
