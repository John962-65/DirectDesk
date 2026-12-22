//! Bind the metadata authorization to the two ephemeral keys on this native desktop stream.
use super::{
    peer_alias,
    service::{self, Native, Wire},
    worker,
};
use base::message_proto::{message, misc, Message};
use hbb_common::{
    anyhow::{anyhow, ensure},
    protobuf::Message as _,
    sodiumoxide::crypto::{box_, scalarmult::curve25519, sealedbox, secretbox},
    tcp::KxTranscript,
    tokio, ResultType, Stream,
};
use std::{cell::RefCell, future::Future};
use uuid::Uuid;

struct Display {
    managed: bool,
    keys: RefCell<Option<(box_::PublicKey, box_::SecretKey)>>,
}
tokio::task_local! { static DISPLAY: Display; }
pub(super) async fn scope<T>(managed: bool, f: impl Future<Output = T>) -> T {
    DISPLAY
        .scope(
            Display {
                managed,
                keys: RefCell::default(),
            },
            f,
        )
        .await
}
pub(crate) fn on_overlay() -> bool {
    DISPLAY.try_with(|_| ()).is_ok()
}
pub(super) async fn display_request(op: Native) -> Option<serde_json::Value> {
    if DISPLAY.try_with(|s| s.managed).ok()? {
        service::rpc(Wire::Native(op)).await.ok()
    } else {
        worker::native(op).await.ok()
    }
}
pub(crate) async fn challenge() -> Vec<u8> {
    if DISPLAY.try_with(|_| ()).is_err() {
        return Vec::new();
    }
    let (pk, sk) = box_::gen_keypair();
    let Some(id) = display_request(Native::Challenge { host: pk.0 })
        .await
        .and_then(|v| serde_json::from_value::<Uuid>(v).ok())
    else {
        return vec![];
    };
    DISPLAY.with(|s| s.keys.replace(Some((pk, sk))));
    [id.as_bytes().as_slice(), &pk.0].concat()
}

pub(crate) struct Channel {
    key: secretbox::Key,
    client: box_::PublicKey,
    host: box_::PublicKey,
}
impl Channel {
    fn binding(&self) -> directlink_core::trust::DesktopChannel {
        directlink_core::trust::DesktopChannel {
            client: self.client.0,
            host: self.host.0,
        }
    }
    fn new(
        sk: &box_::SecretKey,
        remote: box_::PublicKey,
        client: box_::PublicKey,
        host: box_::PublicKey,
    ) -> Option<Self> {
        let shared = curve25519::scalarmult(
            &curve25519::Scalar(sk.0),
            &curve25519::GroupElement(remote.0),
        )
        .ok()?;
        Some(Self {
            key: secretbox::Key(shared.0),
            client,
            host,
        })
    }
    pub(crate) async fn send_offer(
        self,
        stream: &mut Stream,
        login: &Message,
        challenge: &[u8],
    ) -> ResultType<()> {
        stream.send(login).await?;
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            // RustDesk sends one delay probe at a time. Its first probe can
            // precede the channel-ready marker. Defer the reply until the
            // stream switches keys so the host can resume normal heartbeats.
            let mut pending_probe = None;
            for _ in 0..32 {
                let bytes = stream
                    .next()
                    .await
                    .ok_or_else(|| anyhow!("desktop stream closed"))??;
                let msg = Message::parse_from_bytes(&bytes)?;
                if msg.union.is_none() && msg.directdesk_channel_ready.as_ref() == challenge {
                    self.secure(stream, true)?;
                    if let Some(probe) = pending_probe {
                        crate::client::handle_test_delay(probe, stream).await;
                    }
                    return Ok(());
                }
                // Initial permissions are re-announced under the authenticated traffic keys.
                let allowed = match msg.union {
                    Some(message::Union::TestDelay(probe)) => {
                        if !probe.from_client {
                            pending_probe = Some(probe);
                        }
                        true
                    }
                    Some(message::Union::Misc(m)) => {
                        matches!(m.union, Some(misc::Union::PermissionInfo(_)))
                    }
                    _ => false,
                };
                ensure!(allowed, "unexpected desktop negotiation message");
            }
            Err(anyhow!("desktop negotiation exceeded message limit"))
        })
        .await?
    }
    fn secure(self, stream: &mut Stream, initiator: bool) -> ResultType<()> {
        stream.set_negotiated_key(
            self.key,
            initiator,
            &KxTranscript {
                initiator_pk: &self.client.0,
                responder_pk: &self.host.0,
                advertised: 1,
                picked: 1,
            },
        )
    }
}
pub(crate) async fn offer(id: &str, challenge: &[u8]) -> Option<(Vec<u8>, Channel)> {
    let peer = peer_alias(id).or_else(|| super::route::login_peer(id))?;
    if challenge.len() != 48 {
        return None;
    }
    let session = Uuid::from_slice(&challenge[..16]).ok()?;
    let host = box_::PublicKey::from_slice(&challenge[16..])?;
    let (client, sk) = box_::gen_keypair();
    let channel = Channel::new(&sk, host, client, host)?;
    let result = worker::native(Native::Grant {
        peer,
        challenge: session,
        channel: channel.binding(),
    })
    .await
    .ok()?;
    let grant = serde_json::from_value::<Uuid>(result).ok()?;
    let sealed = sealedbox::seal(grant.as_bytes(), &host);
    Some(([client.as_ref(), sealed.as_slice()].concat(), channel))
}
pub(crate) async fn redeem(
    challenge: &[u8],
    offered: &[u8],
    stream: &mut Stream,
) -> ResultType<bool> {
    ensure!(
        challenge.len() == 48 && offered.len() == 32 + 16 + sealedbox::SEALBYTES,
        "invalid desktop grant"
    );
    let client =
        box_::PublicKey::from_slice(&offered[..32]).ok_or_else(|| anyhow!("invalid client key"))?;
    let (host, sk) = DISPLAY
        .try_with(|s| s.keys.take())
        .ok()
        .flatten()
        .ok_or_else(|| anyhow!("no desktop challenge"))?;
    ensure!(
        host.as_ref() == &challenge[16..],
        "desktop challenge mismatch"
    );
    let channel =
        Channel::new(&sk, client, client, host).ok_or_else(|| anyhow!("invalid native channel"))?;
    let binding = channel.binding();
    stream
        .send(&Message {
            directdesk_channel_ready: challenge.to_vec().into(),
            ..Default::default()
        })
        .await?;
    channel.secure(stream, false)?;
    let opened =
        sealedbox::open(&offered[32..], &host, &sk).map_err(|_| anyhow!("invalid sealed grant"))?;
    let result = display_request(Native::Redeem {
        challenge: Uuid::from_slice(&challenge[..16])?,
        grant: Uuid::from_slice(&opened)?,
        channel: binding,
    })
    .await;
    Ok(result.and_then(|v| v.as_bool()) == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::TestDelay;

    #[tokio::test]
    async fn first_delay_probe_is_answered_after_the_channel_is_ready() -> ResultType<()> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let client = tokio::net::TcpStream::connect(addr).await?;
        let (server, _) = listener.accept().await?;
        let mut client = Stream::from(client, addr);
        let mut server = Stream::from(server, addr);
        let (client_pk, client_sk) = box_::gen_keypair();
        let (host_pk, host_sk) = box_::gen_keypair();
        let initiator = Channel::new(&client_sk, host_pk, client_pk, host_pk).unwrap();
        let responder = Channel::new(&host_sk, client_pk, client_pk, host_pk).unwrap();

        let challenge = Uuid::new_v4();
        let mut probe = Message::new();
        probe.set_test_delay(TestDelay {
            time: 123,
            ..Default::default()
        });
        server.send(&probe).await?;
        server
            .send(&Message {
                directdesk_channel_ready: challenge.as_bytes().to_vec().into(),
                ..Default::default()
            })
            .await?;
        let mut login = Message::new();
        login.set_login_request(Default::default());
        initiator
            .send_offer(&mut client, &login, challenge.as_bytes())
            .await?;
        let received = server.next_timeout(2000).await.expect("missing login")?;
        assert_eq!(Message::parse_from_bytes(&received)?, login);

        // Reading the echo on the upgraded channel also rejects a plaintext reply.
        responder.secure(&mut server, false)?;
        let echo = server
            .next_timeout(2000)
            .await
            .expect("missing first heartbeat")?;
        assert_eq!(Message::parse_from_bytes(&echo)?, probe);
        Ok(())
    }
}
