use super::*;
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{sodiumoxide::crypto::secretbox, tokio};

fn video(key: bool, data: &'static [u8]) -> Arc<Message> {
    let mut frame = VideoFrame::new();
    frame.set_vp9s(EncodedVideoFrames {
        frames: vec![EncodedVideoFrame {
            key,
            data: data.into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    let mut msg = Message::new();
    msg.set_video_frame(frame);
    Arc::new(msg)
}

fn register_test_offer(rtt: u32) -> (Registration, Vec<u8>, oneshot::Receiver<Decision>) {
    let guard = Registration((Uuid::new_v4(), Uuid::new_v4(), false));
    let tag = super::super::hint(Uuid::new_v4(), guard.0 .0.as_bytes());
    let (start, rx) = oneshot::channel();
    OFFERS.lock().unwrap().insert(guard.0, Offer { rtt, start });
    (guard, tag, rx)
}

async fn sockets() -> ResultType<(Stream, Stream)> {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let socket = tokio::net::TcpStream::connect(addr).await?;
    let mut left = Stream::from(socket, addr);
    let mut right = Stream::from(listener.accept().await?.0, addr);
    let key = secretbox::gen_key();
    left.set_key(key.clone());
    right.set_key(key);
    Ok((left, right))
}

#[test]
fn software_recovery_produces_a_fresh_keyframe_once() {
    use scrap::{
        aom::AomEncoderConfig,
        codec::{Encoder, EncoderCfg},
        vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
        EncodeInput,
    };
    let vpx = |codec| {
        EncoderCfg::VPX(VpxEncoderConfig {
            width: 128,
            height: 128,
            quality: 1.0,
            codec,
            keyframe_interval: None,
        })
    };
    let av1 = EncoderCfg::AOM(AomEncoderConfig {
        width: 128,
        height: 128,
        quality: 1.0,
        keyframe_interval: None,
    });
    for config in [vpx(VpxVideoCodecId::VP8), vpx(VpxVideoCodecId::VP9), av1] {
        let mut encoder = Encoder::new(config.clone(), false).unwrap();
        let pixels = vec![128; 128 * 128 * 3 / 2];
        for i in 0..4 {
            if i == 2 {
                assert!(encoder.request_keyframe());
            }
            let frame = encoder
                .encode_to_message(EncodeInput::YUV(&pixels), i * 33)
                .unwrap();
            let mut message = Message::new();
            message.set_video_frame(frame);
            assert_eq!(
                is_keyframe(&message),
                i == 0 || i == 2,
                "{config:?} frame {i}"
            );
        }
    }
}

#[test]
fn latency_has_a_small_margin_and_a_hard_cap() {
    for (relay, limit) in [(0, 75), (10, 30), (100, 125), (280, 300), (u32::MAX, 300)] {
        assert!(acceptable(relay, limit));
        assert!(!acceptable(relay, limit + 1));
    }
    assert_eq!(frame_budget(0), Duration::from_millis(750));
    assert_eq!(frame_budget(80), Duration::from_millis(910));
    assert_eq!(frame_budget(u32::MAX), Duration::from_millis(1350));
    assert_eq!(
        [0, 1, 2, 3, 4, 5, usize::MAX].map(|n| retry_delay(n).as_secs()),
        [2, 5, 10, 20, 40, 60, 60]
    );
}

#[test]
fn only_consecutive_outages_extend_the_direct_retry_delay() {
    let mut client = Client::default();
    for seconds in [2, 4, 8, 16, 32, 32] {
        client.direct_since = Some(Instant::now());
        assert_eq!(client.retry_after_outage(), Duration::from_secs(seconds));
    }
    client.direct_since = Some(Instant::now() - Duration::from_secs(61));
    assert_eq!(client.retry_after_outage(), Duration::from_secs(2));
}

#[test]
fn isolated_relay_delay_spikes_do_not_trigger_a_bad_switch() {
    let mut host = Host::default();
    for ms in [1, 2, 240] {
        host.heartbeat(ms);
    }
    assert_eq!(host.relay_rtt(), 2);
    assert!(!acceptable(host.relay_rtt(), 120));
    host.heartbeat(200);
    assert_eq!(host.relay_rtt(), 200);
    assert!(acceptable(host.relay_rtt(), 120));
}

#[tokio::test]
async fn delayed_preface_still_requests_the_signed_live_handshake() -> ResultType<()> {
    let (mut client, mut server) = sockets().await?;
    let send = async {
        sleep(Duration::from_millis(220)).await;
        client.send_raw(HELLO.to_vec()).await
    };
    let incoming = crate::directlink::channel::scope(false, super::super::preface(&mut server));
    let ((), mode) = tokio::try_join!(send, incoming)?;
    assert!(mode == super::super::Preface::Live);
    client.send_raw(Vec::new()).await?;
    let empty = crate::directlink::channel::scope(false, super::super::preface(&mut server));
    assert!(timeout(Duration::from_millis(150), empty).await?? == super::super::Preface::Standard);
    Ok(())
}

#[test]
fn resumed_video_requires_a_fresh_keyframe_for_each_display() {
    let started = Instant::now();
    let mut host = Host::default();
    let key = video(true, b"k");
    let delta = video(false, b"p");
    assert!(!host.skip_stale_frame(started, &delta));
    host.resume_video = Some(ResumeVideo {
        since: started,
        ready: Default::default(),
    });
    assert!(host.skip_stale_frame(started - Duration::from_millis(1), &key));
    assert!(!host.skip_stale_frame(started, &Message::new()));
    assert!(host.skip_stale_frame(started, &delta));
    assert!(!host.skip_stale_frame(started, &key));
    assert!(!host.skip_stale_frame(started, &delta));
    let mut other = (*delta).clone();
    other.mut_video_frame().display = 1;
    assert!(host.skip_stale_frame(started, &other));
    let mut second = (*key).clone();
    second.mut_video_frame().display = 1;
    assert!(!host.skip_stale_frame(started, &second));
    assert!(!host.skip_stale_frame(started, &other));
}

#[test]
fn preview_requires_real_encoded_keyframe_bytes() {
    assert!(!is_keyframe(&Message::new()));
    assert!(!is_keyframe(&video(false, b"delta")));
    assert!(!is_keyframe(&video(true, b"")));
    let key = video(true, b"intra");
    assert!(is_keyframe(&key));
    let frame = key.video_frame().vp9s().clone();
    use video_frame::Union::*;
    for codec in [Vp8s, Vp9s, Av1s, H264s, H265s] {
        let mut msg = Message::new();
        msg.set_video_frame(VideoFrame {
            union: Some(codec(frame.clone())),
            ..Default::default()
        });
        assert!(is_keyframe(&msg));
    }
}

#[tokio::test]
async fn only_its_own_desktop_can_claim_a_ticket_once() -> ResultType<()> {
    let (guard, tag, rx) = register_test_offer(9);
    let ticket = guard.0 .1;
    let mut host = Host::default();
    let mut different = tag.clone();
    different[0] ^= 1;
    assert!(host
        .prepare(Binding::Private(different), ticket.as_bytes(), 10)
        .is_none());
    assert!(host
        .prepare(Binding::Private(tag.clone()), &[0; 15], 10)
        .is_none());
    assert!(host
        .prepare(Binding::Private(tag.clone()), ticket.as_bytes(), 10)
        .is_some());
    assert!(Host::default()
        .prepare(Binding::Private(tag.clone()), ticket.as_bytes(), 10)
        .is_none());
    let Decision::Preview(mut trial) = rx.await? else {
        panic!("expected trial")
    };
    host.preview(&video(false, b"delta"));
    assert!(matches!(
        trial.frame.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    let intra = video(true, b"intra");
    host.preview(&intra);
    assert!(Arc::ptr_eq(&trial.frame.await?, &intra));
    let (candidate, _client) = sockets().await?;
    assert!(trial.ready.send(candidate).is_ok());
    assert!(host.commit(trial.receipt.as_bytes()).await.is_some());
    assert!(host.commit(trial.receipt.as_bytes()).await.is_none());
    Ok(())
}

#[tokio::test]
async fn slow_and_abandoned_offers_never_request_video() -> ResultType<()> {
    let (guard, tag, rx) = register_test_offer(125);
    let mut host = Host::default();
    assert!(host
        .prepare(Binding::Private(tag.clone()), guard.0 .1.as_bytes(), 20)
        .is_none());
    assert!(matches!(rx.await?, Decision::Slow(125)));
    assert!(host.pending.is_none());
    let (guard, tag, rx) = register_test_offer(2);
    let ticket = guard.0 .1;
    drop(guard);
    assert!(rx.await.is_err());
    assert!(host
        .prepare(Binding::Private(tag.clone()), ticket.as_bytes(), 10)
        .is_none());
    Ok(())
}

#[tokio::test]
async fn saved_relay_keeps_the_offer_dormant_until_the_viewer_opts_in() {
    let mut live = Client::default();
    live.watch(
        Target {
            id: "test-peer".into(),
            key: hbb_common::sodiumoxide::crypto::sign::gen_keypair().0,
            tag: Vec::new(),
            guest: Some(Uuid::new_v4()),
            trickle: true,
            recovery: true,
        },
        true,
    );
    assert!(live.target.is_some());
    assert!(live.work.is_none() && live.exchange.is_none());
    assert!(timeout(Duration::from_millis(25), live.next())
        .await
        .is_err());
    assert!(live.last_offer.is_none());
    live.cancel();
    assert!(live.target.is_none());
}

#[tokio::test]
async fn incomplete_expired_or_mismatched_receipts_cannot_switch() -> ResultType<()> {
    for case in ["early", "expired", "wrong", "closed"] {
        let (guard, tag, rx) = register_test_offer(2);
        let mut host = Host::default();
        assert!(host
            .prepare(Binding::Private(tag.clone()), guard.0 .1.as_bytes(), 10)
            .is_some());
        let Decision::Preview(trial) = rx.await? else {
            panic!("expected trial")
        };
        if case != "early" {
            host.preview(&video(true, b"intra"));
        }
        if case == "expired" {
            host.pending.as_mut().unwrap().expires = Instant::now();
        }
        if case == "closed" {
            drop(trial.ready);
        } else {
            let (candidate, _client) = sockets().await?;
            assert!(trial.ready.send(candidate).is_ok());
        }
        let receipt = if case == "wrong" {
            Uuid::new_v4()
        } else {
            trial.receipt
        };
        assert!(host.commit(receipt.as_bytes()).await.is_none(), "{case}");
        assert!(host.pending.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn rejected_commit_drains_queued_video_and_keeps_the_original_transport() -> ResultType<()> {
    let (mut client, mut server) = sockets().await?;
    let (stream, _candidate) = sockets().await?;
    let path = Path {
        stream,
        device: Some(Uuid::new_v4()),
        nonce: Uuid::new_v4(),
    };
    let mut drained = false;
    let initiator = path.switch(&mut client, async |bytes, _| {
        drained = is_keyframe(&Message::parse_from_bytes(bytes).unwrap());
        true
    });
    let receiver = async {
        let commit = Message::parse_from_bytes(&packet(&mut server).await?)?;
        server.send(video(true, b"queued").as_ref()).await?;
        let outcome = Host::default()
            .handle(&commit, &Hash::new(), &mut server, 1000)
            .await;
        assert!(matches!(outcome, Outcome::Declined));
        Ok::<_, hbb_common::anyhow::Error>(())
    };
    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::try_join!(initiator, receiver)
    })
    .await??;
    assert!(result.is_none() && drained);
    server.send_raw(b"still live".to_vec()).await?;
    assert_eq!(packet(&mut client).await?.as_ref(), b"still live");
    Ok(())
}

#[tokio::test]
async fn guest_ticket_cannot_cross_profile_or_connection() -> ResultType<()> {
    let session = Uuid::new_v4();
    let ticket = Uuid::new_v4();
    let entry = Registration((session, ticket, true));
    let (start, result) = oneshot::channel();
    OFFERS
        .lock()
        .unwrap()
        .insert(entry.0, Offer { rtt: 8, start });
    let mut host = Host::default();
    let tag = super::super::hint(Uuid::new_v4(), session.as_bytes());
    assert!(host
        .prepare(Binding::Private(tag), ticket.as_bytes(), 20)
        .is_none());
    assert!(host
        .prepare(Binding::Guest(Uuid::new_v4()), ticket.as_bytes(), 20)
        .is_none());
    assert!(host
        .prepare(Binding::Guest(session), ticket.as_bytes(), 20)
        .is_some());
    assert!(Host::default()
        .prepare(Binding::Guest(session), ticket.as_bytes(), 20)
        .is_none());
    assert!(matches!(result.await?, Decision::Preview(_)));
    Ok(())
}

#[tokio::test]
async fn guest_trial_requires_an_encrypted_channel_and_the_original_nonce() -> ResultType<()> {
    let (mut viewer, mut host) = sockets().await?;
    send_nonce(&mut viewer, Uuid::new_v4()).await?;
    assert!(register(&mut host, Some(Uuid::new_v4())).await.is_err());
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let client = tokio::net::TcpStream::connect(addr).await?;
    let mut unverified = Stream::from(client, addr);
    assert!(register(&mut unverified, Some(Uuid::new_v4()))
        .await
        .is_err());
    Ok(())
}
