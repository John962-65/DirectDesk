//! Retry direct ICE over an authenticated ID desktop. The existing stream
//! carries SDP, never credentials for a private network or a second login.
use super::{measure, serve_trial, verify_target, Path, Target};
use base::message_proto::Message;
use hbb_common::{
    anyhow::{ensure, Context},
    config::{use_ws, Config},
    tokio::{
        self,
        time::{timeout, Instant},
    },
    webrtc::WebRTCStream,
    ResultType, Stream,
};
use std::time::Duration;
use uuid::Uuid;

const GATHER: Duration = Duration::from_millis(1800);
const CONNECT_MS: u64 = 9000;
const SIGNAL_LIMIT: usize = 32 * 1024;
const TRIAL_TIMEOUT: Duration = Duration::from_secs(24);
const MIN_RETRY: Duration = Duration::from_secs(5);

pub(super) fn enabled() -> bool {
    !Config::is_proxy() && !use_ws() && crate::get_webrtc_enabled()
}

pub(crate) fn capability(eligible: bool) -> bytes::Bytes {
    if eligible && enabled() {
        Uuid::new_v4().as_bytes().to_vec().into()
    } else {
        bytes::Bytes::new()
    }
}

pub(crate) fn session(data: &[u8]) -> Option<Uuid> {
    Uuid::from_slice(data).ok().filter(|id| !id.is_nil())
}

fn endpoint(data: &[u8]) -> Option<(Uuid, &str)> {
    if !(17..=SIGNAL_LIMIT).contains(&data.len()) {
        return None;
    }
    let id = session(&data[..16])?;
    let description = std::str::from_utf8(&data[16..]).ok()?;
    WebRTCStream::endpoint_declares_all_ice(description).then_some((id, description))
}

fn signal(id: Uuid, description: &str) -> ResultType<Message> {
    ensure!(
        description.len() + 16 <= SIGNAL_LIMIT,
        "oversize ICE description"
    );
    let mut msg = Message::new();
    msg.set_directdesk_ice(
        [id.as_bytes().as_slice(), description.as_bytes()]
            .concat()
            .into(),
    );
    Ok(msg)
}

async fn direct_stream(remote: &str) -> ResultType<WebRTCStream> {
    #[cfg(target_os = "linux")]
    let uplink = crate::directlink::proxy::ice_uplink().await;
    #[cfg(not(target_os = "linux"))]
    let uplink = None;
    ensure!(enabled(), "direct trial disabled");
    WebRTCStream::new_direct(remote, CONNECT_MS, uplink).await
}

async fn gather(rtc: &WebRTCStream) -> ResultType<String> {
    match timeout(GATHER, rtc.get_local_endpoint()).await {
        Ok(result) => result,
        Err(_) => rtc.endpoint_snapshot().await,
    }
}

fn rtc(stream: &mut Stream) -> ResultType<&mut WebRTCStream> {
    match stream {
        Stream::WebRTC(rtc) => Ok(rtc),
        _ => hbb_common::anyhow::bail!("ICE stream required"),
    }
}

async fn connected(stream: &mut Stream) -> ResultType<()> {
    let rtc = rtc(stream)?;
    rtc.wait_connected(CONNECT_MS).await?;
    ensure!(rtc.is_relayed().await == Some(false), "no direct pair");
    stream.set_max_packet_length(65536);
    Ok(())
}

pub(super) struct Offer {
    id: Uuid,
    stream: Stream,
    pub request: Message,
}
impl Offer {
    pub async fn start() -> ResultType<Self> {
        let id = Uuid::new_v4();
        let mut stream = Stream::WebRTC(direct_stream("").await?);
        let request = signal(id, &gather(rtc(&mut stream)?).await?)?;
        Ok(Self {
            id,
            stream,
            request,
        })
    }

    pub fn matches(&self, data: &[u8]) -> bool {
        data.get(..16) == Some(self.id.as_bytes())
    }

    pub async fn finish(mut self, data: &[u8], target: &Target) -> ResultType<Path> {
        let (id, answer) = endpoint(data).context("invalid answer")?;
        ensure!(self.id == id && enabled(), "expired trial");
        let session = target.guest.context("missing guest session")?;
        rtc(&mut self.stream)?.set_remote_endpoint(answer).await?;
        connected(&mut self.stream).await?;
        verify_target(&target.id, target.key, &mut self.stream).await?;
        measure(self.stream, None, session).await
    }
}

// One responder and a bounded task per authorized desktop. A dropped
// session aborts the task and Stream's Drop tears down its ICE resources.
#[derive(Default)]
pub(super) struct Responder {
    task: Option<tokio::task::JoinHandle<()>>,
    last: Option<Instant>,
}

impl Drop for Responder {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Responder {
    pub fn answer(
        &mut self,
        data: &[u8],
        nonce: &[u8],
        reply: impl FnOnce(Message) + Send + 'static,
    ) {
        let Some(session) = session(nonce) else {
            return;
        };
        if self.task.as_ref().is_some_and(|t| !t.is_finished())
            || self.last.is_some_and(|at| at.elapsed() < MIN_RETRY)
            || !enabled()
        {
            return;
        }
        let Some((trial, description)) = endpoint(data) else {
            return;
        };
        let offer = description.to_owned();
        self.last = Some(Instant::now());
        self.task = Some(tokio::spawn(async move {
            let _ = timeout(TRIAL_TIMEOUT, respond(session, trial, offer, reply)).await;
        }));
    }
}

async fn respond(
    session: Uuid,
    trial: Uuid,
    offer: String,
    reply: impl FnOnce(Message),
) -> ResultType<()> {
    let mut stream = Stream::WebRTC(direct_stream(&offer).await?);
    let answer = gather(rtc(&mut stream)?).await?;
    reply(signal(trial, &answer)?);
    connected(&mut stream).await?;
    crate::server::identity_handshake(&mut stream, true).await?;
    ensure!(
        stream.is_secured() && enabled(),
        "unverified guest endpoint"
    );
    serve_trial(stream, Some(session)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_nonces_and_ice_messages_are_bounded() {
        assert!(session(&[0; 16]).is_none());
        assert!(session(&[1; 17]).is_none());
        let id = Uuid::new_v4();
        assert_eq!(session(id.as_bytes()), Some(id));
        assert!(endpoint(id.as_bytes()).is_none());
        assert!(endpoint(&[1; SIGNAL_LIMIT + 1]).is_none());
        assert!(endpoint(&[255; 18]).is_none());
        assert!(endpoint(&[1; 32]).is_none());
        assert!(signal(id, &"A".repeat(SIGNAL_LIMIT)).is_err());
        assert!(capability(false).is_empty());
    }
}

// The test harness exchanges only the offer/answer over its isolated Unix
// sockets. A fresh pair of native processes must actually reach each other
// through two port-restricted routers before exchanging the nonce.
#[cfg(all(test, target_os = "linux"))]
pub(crate) async fn nat_fixture(
    state: &mut Option<Stream>,
    request: &serde_json::Value,
) -> ResultType<serde_json::Value> {
    use hbb_common::config::LocalConfig;
    use serde_json::json;
    let stage = request["stage"].as_str().context("trial stage")?;
    let result = match stage {
        "offer" | "answer" => {
            LocalConfig::set_option("enable-webrtc".into(), "Y".into());
            let stun = request["stun"].as_str().context("isolated STUN")?;
            Config::set_option("ice-servers".into(), format!("stun:{stun}:3478"));
            let remote = request["endpoint"].as_str().unwrap_or_default();
            let mut stream = Stream::WebRTC(direct_stream(remote).await?);
            let endpoint = gather(rtc(&mut stream)?).await?;
            *state = Some(stream);
            json!(endpoint)
        }
        "connect" => {
            let stream = state.as_mut().context("no ICE offer")?;
            let endpoint = request["endpoint"].as_str().context("answer")?;
            rtc(stream)?.set_remote_endpoint(endpoint).await?;
            connected(stream).await?;
            let challenge = Uuid::new_v4();
            super::send_nonce(stream, challenge).await?;
            ensure!(
                super::read_nonce(stream).await? == challenge,
                "wrong response"
            );
            *state = None;
            json!(true)
        }
        "echo" => {
            let mut stream = state.take().context("no ICE answer")?;
            connected(&mut stream).await?;
            let challenge = super::read_nonce(&mut stream).await?;
            super::send_nonce(&mut stream, challenge).await?;
            *state = Some(stream);
            json!(true)
        }
        "close" => {
            *state = None;
            json!(true)
        }
        _ => hbb_common::anyhow::bail!("invalid test stage"),
    };
    Ok(result)
}
