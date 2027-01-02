use super::*;

#[test]
fn native_session_identity_never_contains_the_forward_port() {
    let id = Uuid::new_v4();
    let alias = format!("directlink-{id}");
    assert_eq!(peer_alias(&alias), Some(id));
    assert_eq!(login_target(alias), "127.0.0.1");
    assert_eq!(login_target("regular-peer".into()), "regular-peer");
    assert!(peer_alias("directlink-127.0.0.1:80").is_none());
}

#[test]
fn bridge_rejects_unknown_operations_and_untyped_forward_targets() {
    assert!(
        serde_json::from_value::<Command>(json!({"op":"connect","peer":"localhost:22"})).is_err()
    );
    assert!(serde_json::from_value::<Command>(
        json!({"op":"set_controlled","enabled":true,"address":"any"})
    )
    .is_err());
}

// Hold only the candidate video in the isolated receiver. The original
// desktop keeps sending inputs, ordinary frames and heartbeat packets.
#[cfg(target_os = "linux")]
static HOLD_PREVIEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
pub(super) async fn wait_for_preview() {
    while HOLD_PREVIEW.load(std::sync::atomic::Ordering::Relaxed) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[cfg(target_os = "linux")]
mod isolated {
    use super::*;
    use crate::client::Interface;
    use base::message_proto::{login_response, message, video_frame, Message, Misc, TestDelay};
    use hbb_common::tokio_util::sync::CancellationToken;
    use hbb_common::{protobuf::Message as _, rendezvous_proto::ConnType};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
    };
    use tokio::task::JoinSet;

    fn challenge(
        executor: &tokio::runtime::Runtime,
        peer: Uuid,
        password: Option<&str>,
        mode: &str,
        held: &mut Option<(hbb_common::Stream, Uuid)>,
    ) -> ResultType<Value> {
        let alias = format!("directlink-{peer}");
        let id = Uuid::new_v4();
        let session = crate::flutter::session_add(
            &id,
            &alias,
            false,
            false,
            false,
            false,
            false,
            "",
            false,
            String::new(),
            false,
            None,
            "",
        )?;
        let result = executor.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(18), async {
                let ((mut stream, direct, _, _, _), _) = crate::client::Client::start(
                    &alias,
                    "",
                    "",
                    ConnType::DEFAULT_CONN,
                    (*session).clone(),
                )
                .await?;
                ensure!(direct, "unexpected non-direct RustDesk transport");
                // Mirror the normal I/O loop before handling the login hash.
                session.update_direct(Some(direct));
                let bytes = stream.next().await.context("native session closed")??;
                let msg = Message::parse_from_bytes(&bytes)?;
                match msg.union {
                    Some(message::Union::Hash(hash))
                        if !hash.salt.is_empty() && !hash.challenge.is_empty() =>
                    {
                        if password.is_none() && mode == "challenge" {
                            return Ok(json!(true));
                        }
                        let password = password.unwrap_or_default();
                        let mut trust = Default::default();
                        ensure!(
                            session
                                .handle_hash(password, hash, &mut trust, &mut stream)
                                .await,
                            "native login send"
                        );
                        if require_hwcodec() {
                            let config = session.get_lch();
                            let config = config.read().unwrap();
                            ensure!(
                                *config.custom_fps.lock().unwrap() == Some(60),
                                "direct login frame rate"
                            );
                        }
                        if mode == "prompt" {
                            let verify = async {
                                loop {
                                    let data =
                                        stream.next().await.context("closed pending login")??;
                                    match Message::parse_from_bytes(&data)?.union {
                                        Some(message::Union::LoginResponse(login)) => match login
                                            .union
                                        {
                                            Some(login_response::Union::PeerInfo(_)) => {
                                                bail!("unexpected authorization")
                                            }
                                            Some(login_response::Union::Error(_)) => return Ok(()),
                                            _ => {}
                                        },
                                        Some(message::Union::VideoFrame(_)) => {
                                            bail!("frame before authorization")
                                        }
                                        _ => {}
                                    }
                                }
                            };
                            if let Ok(res) =
                                tokio::time::timeout(std::time::Duration::from_secs(2), verify)
                                    .await
                            {
                                res?;
                            }
                            return Ok(json!(true));
                        }
                        let mut authorized = false;
                        loop {
                            let data = stream
                                .next()
                                .await
                                .context("closed before captured frame")??;
                            match Message::parse_from_bytes(&data)?.union {
                                Some(message::Union::LoginResponse(login)) => match login.union {
                                    Some(login_response::Union::PeerInfo(_)) => authorized = true,
                                    Some(login_response::Union::Error(_)) => {
                                        bail!("native login rejected")
                                    }
                                    _ => {}
                                },
                                Some(message::Union::TestDelay(t)) => {
                                    crate::client::handle_test_delay(t, &mut stream).await;
                                }
                                Some(message::Union::VideoFrame(frame)) if authorized => {
                                    use video_frame::Union::*;
                                    if require_hwcodec() {
                                        ensure!(
                                            matches!(&frame.union, Some(H264s(_) | H265s(_))),
                                            "expected hardware H.264 or H.265"
                                        );
                                    }
                                    if let Some(Vp8s(v) | Vp9s(v) | Av1s(v) | H264s(v) | H265s(v)) =
                                        frame.union
                                    {
                                        if v.frames.iter().any(|packet| !packet.data.is_empty()) {
                                            if mode == "hold" {
                                                *held = Some((stream, id));
                                            }
                                            return Ok(json!(true));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => bail!("no native RustDesk login challenge"),
                }
            })
            .await
        });
        if held.as_ref().is_none_or(|(_, active)| *active != id) {
            crate::flutter::sessions::remove_session_by_session_id(&id);
        }
        result?
    }

    // Exercise the production capture, encoder, tunnel and decoder. Count only
    // decoded frames, including the time spent converting pixel buffers.
    async fn video_sample(stream: &mut hbb_common::Stream) -> ResultType<Value> {
        use base::message_proto::OptionMessage;
        use std::time::{Duration, Instant};
        let mut opts = OptionMessage::new();
        if std::env::var_os("DIRECTDESK_BENCH_AVC").is_some() {
            use base::message_proto::supported_decoding::PreferCodec;
            let mut dec = scrap::codec::Decoder::supported_decodings(None, false, None, &vec![]);
            dec.prefer = PreferCodec::H264.into();
            opts.supported_decoding = Some(dec).into();
        }
        let mut option = Message::new();
        if opts.supported_decoding.is_some() {
            let mut misc = Misc::new();
            misc.set_option(opts);
            option.set_misc(misc);
            stream.send(&option).await?;
        }
        // Login consumed the initial keyframe. Request a fresh decoding boundary.
        let mut refresh = Misc::new();
        refresh.set_refresh_video(true);
        option.set_misc(refresh);
        stream.send(&option).await?;
        let start = Instant::now() + Duration::from_secs(9);
        let mut buckets = [0u32; 20];
        let mut decoder = None;
        let mut size = (0, 0);
        let mut codec = String::new();
        let mut accelerator = Value::Null;
        let mut gaps = Vec::new();
        let mut last = start;
        let mut bytes = 0;
        let mut decode_times = Vec::new();
        let mut last_colors = None;
        let mut motion_frames = 0;
        while Instant::now() < start + Duration::from_secs(buckets.len() as _) {
            let packet = stream.next().await.context("benchmark stream closed")??;
            match Message::parse_from_bytes(&packet)?.union {
                Some(message::Union::TestDelay(t)) => {
                    crate::client::handle_test_delay(t, stream).await;
                }
                Some(message::Union::VideoFrame(frame)) => {
                    if decoder.is_none() {
                        use video_frame::Union::*;
                        let Some(H264s(frames) | H265s(frames)) = &frame.union else {
                            continue;
                        };
                        if !frames.frames.iter().any(|packet| packet.key) {
                            continue;
                        }
                    }
                    let format = scrap::CodecFormat::from(&frame);
                    let handler = decoder.get_or_insert_with(|| {
                        crate::client::VideoHandler::new(format, frame.display as usize)
                    });
                    let before = Instant::now();
                    let produced = handler
                        .handle_frame(frame, &mut true, &mut None)
                        .context("benchmark decode")?;
                    let now = Instant::now();
                    if now < start {
                        continue;
                    }
                    bytes += packet.len();
                    let Some(count) = buckets.get_mut((now - start).as_secs() as usize) else {
                        break;
                    };
                    if !produced {
                        continue;
                    }
                    let dimensions = (handler.rgb.w, handler.rgb.h);
                    if gaps.is_empty() {
                        size = dimensions;
                        codec = format!("{format:?}");
                        #[cfg(feature = "hwcodec")]
                        {
                            let dec = &handler.active_decoder().context("decoder missing")?.info;
                            accelerator = json!({
                                "decoder": dec.name,
                                "device":format!("{:?}", dec.hwdevice),
                            });
                        }
                    }
                    ensure!(
                        size == dimensions && codec == format!("{format:?}"),
                        "video format changed"
                    );
                    let rgb = &handler.rgb;
                    ensure!(rgb.w >= 256 && rgb.h >= 256, "short desktop frame");
                    let pitch = rgb.raw.len() / rgb.h;
                    let green = |x, y| rgb.raw[y * pitch + x * 4usize + 1usize];
                    ensure!(
                        green(32usize, 32usize) > 160 && green(rgb.w - 32, rgb.h - 32) < 96,
                        "desktop corner mismatch"
                    );
                    // Sample a moving color band without keeping any pixels in logs.
                    let colors: [u8; 128] =
                        std::array::from_fn(|i| green(i * rgb.w / 128, rgb.h / 3));
                    if last_colors.replace(colors) != Some(colors) {
                        motion_frames += 1;
                    }
                    *count += 1;
                    gaps.push(now.duration_since(last).as_micros() as u64);
                    last = now;
                    decode_times.push(now.duration_since(before).as_micros() as u64);
                }
                _ => {}
            }
        }
        ensure!(!gaps.is_empty(), "no decoded frames");
        gaps.sort_unstable();
        decode_times.sort_unstable();
        let p95 = (gaps.len() - 1) * 95 / 100;
        Ok(json!({
            "width":size.0, "height":size.1, "codec":codec, "fps":buckets,
            "accelerator": accelerator, "motion_frames": motion_frames,
            "average_fps":gaps.len() as f64 / buckets.len() as f64,
            "decode_p95_us":decode_times[p95], "gap_p95_us":gaps[p95],
            "mbps":bytes as f64 * 8.0 / buckets.len() as f64 / 1e6
        }))
    }

    // Model an idle viewer. Only reply to native heartbeats, with no input,
    // frame refresh requests or other application traffic to hide a timeout.
    async fn idle_viewer(stream: &mut hbb_common::Stream) -> ResultType<Value> {
        let until = tokio::time::Instant::now() + std::time::Duration::from_secs(34);
        let mut probes = 0;
        loop {
            let data = match tokio::time::timeout_at(until, stream.next()).await {
                Ok(data) => data.context("idle desktop closed")??,
                Err(_) => break,
            };
            if let Some(message::Union::TestDelay(t)) = Message::parse_from_bytes(&data)?.union {
                if !t.from_client {
                    crate::client::handle_test_delay(t, stream).await;
                    probes += 1;
                }
            }
        }
        ensure!(probes >= 2, "server heartbeat stalled");
        Ok(json!(probes))
    }

    // Prove both directions still work on the held stream after a route change.
    // Drain queued frames up to a unique echo before requesting a fresh frame.
    async fn fresh_frame(stream: &mut hbb_common::Stream) -> ResultType<Value> {
        use std::time::Instant;
        let marker = Uuid::new_v4().as_u128() as i64;
        let mut ping = Message::new();
        ping.set_test_delay(TestDelay {
            from_client: true,
            time: marker,
            ..Default::default()
        });
        let start = Instant::now();
        stream.send(&ping).await?;
        let mut rtt = None;
        let mut decoder = None;
        loop {
            let bytes = stream.next().await.context("held session closed")??;
            let msg = Message::parse_from_bytes(&bytes)?;
            match msg.union {
                Some(message::Union::TestDelay(t)) if t.from_client && t.time == marker => {
                    rtt = Some(start.elapsed());
                    let mut misc = Misc::new();
                    misc.set_refresh_video(true);
                    let mut refresh = Message::new();
                    refresh.set_misc(misc);
                    stream.send(&refresh).await?;
                }
                Some(message::Union::TestDelay(t)) if !t.from_client => {
                    let mut reply = Message::new();
                    reply.set_test_delay(t);
                    stream.send(&reply).await?;
                }
                Some(message::Union::VideoFrame(frame)) => {
                    let mut misc = Misc::new();
                    misc.set_video_received(true);
                    let mut ack = Message::new();
                    ack.set_misc(misc);
                    stream.send(&ack).await?;
                    if let Some(elapsed) = rtt {
                        use video_frame::Union::*;
                        let Some(Vp8s(v) | Vp9s(v) | Av1s(v) | H264s(v) | H265s(v)) = &frame.union
                        else {
                            continue;
                        };
                        // A queued interframe cannot prove the viewer has
                        // recovered. Start a fresh decoder at a keyframe.
                        if decoder.is_none()
                            && !v.frames.iter().any(|p| p.key && !p.data.is_empty())
                        {
                            continue;
                        }
                        let handler = decoder.get_or_insert_with(|| {
                            crate::client::VideoHandler::new(
                                scrap::CodecFormat::from(&frame),
                                frame.display as usize,
                            )
                        });
                        if handler.handle_frame(frame, &mut true, &mut None)? {
                            ensure!(
                                handler.rgb.w > 0 && handler.rgb.h > 0,
                                "empty decoded frame"
                            );
                            return Ok(json!({
                                "rtt_ms": elapsed.as_millis(),
                                "probe_to_frame_ms": start.elapsed().as_millis(),
                                "decoded": [handler.rgb.w, handler.rgb.h],
                            }));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // A real non-root listener at the expected private lab path must be rejected before any request.
    #[test]
    #[ignore = "scripts/service_e2e.py supplies an isolated Unix socket and account"]
    fn rejects_unprivileged_service() -> ResultType<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        assert_ne!(unsafe { hbb_common::libc::geteuid() }, 0);
        *hbb_common::config::APP_NAME.write().unwrap() = format!("fixture-{}", Uuid::new_v4());
        let dir = PathBuf::from(hbb_common::config::Config::ipc_path(crate::POSTFIX_SERVICE));
        std::fs::create_dir(dir.parent().unwrap())?;
        let _endpoint = std::os::unix::net::UnixListener::bind(&dir)?;
        ensure!(
            !rt.block_on(service::present()),
            "accepted a non-root service"
        );
        Ok(())
    }

    // Keep the last server handle on the fixture thread. Its destructor joins
    // capture and input threads, which must not block the sole Tokio worker.
    struct IdService {
        runtime: tokio::runtime::Runtime,
        stop_accepting: CancellationToken,
        listener: tokio::task::JoinHandle<ResultType<JoinSet<()>>>,
        server: crate::server::ServerPtr,
    }

    impl IdService {
        fn stop(self) -> ResultType<()> {
            self.stop_accepting.cancel();
            let sessions = self.runtime.block_on(self.listener)??;
            eprintln!("fixture shutdown: sessions");
            // Only desktop and camera connections subscribe to Server services.
            // File transfers have their own manager and can outlive the last drop.
            use crate::server::{AuthConnType, AUTHED_CONNS};
            self.server.write().unwrap().close_connections();
            let transfers: Vec<_> = AUTHED_CONNS
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.conn_type == AuthConnType::FileTransfer)
                .map(|c| c.conn_id)
                .collect();
            for id in transfers {
                crate::ui_cm_interface::close(id);
            }
            // AuthedConnID leaves AUTHED_CONNS before display restoration and
            // transport teardown. Keep the runtime live until the tasks return.
            self.runtime.block_on(drain_sessions(sessions))?;
            ensure!(
                AUTHED_CONNS.lock().unwrap().is_empty(),
                "fixture session survived shutdown"
            );
            eprintln!("fixture shutdown: transport");
            drop(self.runtime);
            eprintln!("fixture shutdown: capture");
            drop(self.server);
            Ok(())
        }
    }

    async fn drain_sessions(mut sessions: JoinSet<()>) -> ResultType<()> {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(done) = sessions.join_next().await {
                done?;
            }
            Ok(())
        })
        .await
        .context("fixture session did not drain")?
    }

    #[tokio::test(start_paused = true)]
    async fn fixture_waits_for_cleanup_after_session_removal() {
        use tokio::{sync::oneshot, time::Duration};

        let mut sessions = JoinSet::new();
        let (removed, unregistered) = oneshot::channel();
        let (finished, cleaned) = oneshot::channel();
        sessions.spawn(async move {
            removed.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
            finished.send(()).unwrap();
        });
        sessions.spawn(async {});
        unregistered.await.unwrap();
        let mut drain = Box::pin(drain_sessions(sessions));
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut drain)
            .await
            .is_err());
        drain.await.unwrap();
        cleaned.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn fixture_rejects_stuck_sessions() {
        let mut sessions = JoinSet::new();
        sessions.spawn(std::future::pending());
        assert!(drain_sessions(sessions).await.is_err());
    }

    // Exercise the real signed-ID exchange inside the private desktop fixture.
    // In the native race the relay connects first. Only then release
    // the other, signed TCP result from the same ID service.
    fn id_service(race: bool, nat: bool, override_relay: bool) -> ResultType<(Value, IdService)> {
        use hbb_common::{
            config::Config,
            rendezvous_proto::{IdPk, RelayResponse, RendezvousMessage},
            sodiumoxide::crypto::sign,
        };
        const TEST_ID: &str = "123456789";
        Config::set_id(TEST_ID);
        let (pk, sk) = sign::gen_keypair();
        let identity = IdPk {
            id: TEST_ID.into(),
            pk: Config::get_key_pair().1.into(),
            ..Default::default()
        };
        // The dual-NAT fixture has a TCP-only link for the ID service.
        let bind = if nat { "198.18.0.1" } else { "127.0.0.1" };
        let directory = std::net::TcpListener::bind((bind, 0))?;
        let relay = std::net::TcpListener::bind((bind, 0))?;
        let endpoint = relay.local_addr()?;
        let direct = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let direct_port = direct.local_addr()?.port();
        direct.set_nonblocking(true)?;
        let port = directory.local_addr()?.port();
        directory.set_nonblocking(true)?;
        relay.set_nonblocking(true)?;
        let mut response = RelayResponse {
            // The custom directory fixture must use its configured port.
            relay_server: if override_relay {
                format!("{bind}:1")
            } else {
                endpoint.to_string()
            },
            uuid: Uuid::new_v4().to_string(),
            ..Default::default()
        };
        response.set_pk(sign::sign(&identity.write_to_bytes()?, &sk).into());
        let mut reply = RendezvousMessage::new();
        reply.set_relay_response(response);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let server = {
            let _entered = runtime.enter();
            crate::server::new()
        };
        let stop_accepting = CancellationToken::new();
        let listener = runtime.spawn(serve_ids(
            stop_accepting.clone(),
            server.clone(),
            directory,
            relay,
            reply,
            race.then_some(direct),
        ));
        Ok((
            json!({"port":port, "relay":endpoint.port(), "direct": direct_port, "authority":crate::encode64(pk.0)}),
            IdService {
                runtime,
                stop_accepting,
                listener,
                server,
            },
        ))
    }

    async fn serve_ids(
        stop: CancellationToken,
        server: crate::server::ServerPtr,
        directory: std::net::TcpListener,
        relay: std::net::TcpListener,
        reply: hbb_common::rendezvous_proto::RendezvousMessage,
        direct: Option<std::net::TcpListener>,
    ) -> ResultType<JoinSet<()>> {
        use hbb_common::{
            rendezvous_proto::{
                rendezvous_message, PunchHoleResponse, RendezvousMessage, TestNatResponse,
            },
            AddrMangle, Stream,
        };
        let directory = tokio::net::TcpListener::from_std(directory)?;
        let relay = tokio::net::TcpListener::from_std(relay)?;
        let mut sessions = JoinSet::new();
        // Only the relay the host actually dialed can match the offered UUID.
        // A fallback to our alternate listener needs a new, coordinated UUID.
        let endpoint = relay.local_addr()?.to_string();
        let tickets = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let paired = reply.relay_response().relay_server == endpoint;
        let mut punch = None;
        let relay_started = Arc::new(tokio::sync::Notify::new());
        if let Some(direct) = direct {
            let nat = tokio::net::UdpSocket::bind(directory.local_addr()?).await?;
            let direct = tokio::net::TcpListener::from_std(direct)?;
            let mut answer = PunchHoleResponse {
                socket_addr: AddrMangle::encode(direct.local_addr()?).into(),
                pk: bytes::Bytes::copy_from_slice(reply.relay_response().pk()),
                ..Default::default()
            };
            answer.set_is_local(true);
            let mut msg = RendezvousMessage::new();
            msg.set_punch_hole_response(answer);
            punch = Some(msg);
            let display = server.clone();
            let nat_stop = stop.clone();
            sessions.spawn(async move {
                let mut buf = [0u8; 1024];
                while let Some(Ok((n, addr))) =
                    nat_stop.run_until_cancelled(nat.recv_from(&mut buf)).await
                {
                    if !matches!(
                        RendezvousMessage::parse_from_bytes(&buf[..n])
                            .ok()
                            .and_then(|m| m.union),
                        Some(rendezvous_message::Union::TestNatRequest(_))
                    ) {
                        continue;
                    }
                    let mut reply = RendezvousMessage::new();
                    reply.set_test_nat_response(TestNatResponse {
                        port: i32::from(addr.port()),
                        ..Default::default()
                    });
                    if let Ok(data) = reply.write_to_bytes() {
                        let _ = nat.send_to(&data, addr).await;
                    }
                }
            });
            let direct_stop = stop.clone();
            sessions.spawn(async move {
                if let Some(Ok((socket, addr))) =
                    direct_stop.run_until_cancelled(direct.accept()).await
                {
                    let _ = crate::server::create_tcp_connection(
                        display,
                        Stream::from(socket, addr),
                        addr,
                        true,
                        Default::default(),
                    )
                    .await;
                }
            });
        }
        loop {
            let (accepted, request_id) = tokio::select! {
                _ = stop.cancelled() => return Ok(sessions),
                Some(done) = sessions.join_next(), if !sessions.is_empty() => {
                    done?;
                    continue;
                }
                conn = directory.accept() => (conn?, true),
                conn = relay.accept() => (conn?, false),
            };
            let (socket, addr) = accepted;
            // Production relay clients use TCP_NODELAY on both legs.
            // Model that here so small frames do not wait for an ACK.
            socket.set_nodelay(true)?;
            let server = server.clone();
            let reply = reply.clone();
            let punch = punch.clone();
            let relay_started = relay_started.clone();
            let request_stop = stop.clone();
            let tickets = tickets.clone();
            let endpoint = endpoint.clone();
            sessions.spawn(async move {
                let mut conn = Stream::from(socket, addr);
                let Some(Some(Ok(bytes))) = request_stop
                    .run_until_cancelled(conn.next_timeout(5000))
                    .await
                else {
                    return;
                };
                let Ok(msg) = RendezvousMessage::parse_from_bytes(&bytes) else {
                    return;
                };
                match msg.union {
                    Some(rendezvous_message::Union::PunchHoleRequest(req))
                        if request_id && req.id == "123456789" =>
                    {
                        if let Some(punch) = punch.filter(|_| req.udp_port == 0 && !req.force_relay)
                        {
                            if tokio::time::timeout(
                                std::time::Duration::from_secs(3),
                                relay_started.notified(),
                            )
                            .await
                            .is_ok()
                            {
                                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                                let _ = conn.send(&punch).await;
                            }
                        } else {
                            let _ = conn.send(&reply).await;
                        }
                    }
                    Some(rendezvous_message::Union::RequestRelay(req))
                        if request_id
                            && req.id == "123456789"
                            && req.secure
                            && req.relay_server == endpoint
                            && req.uuid != reply.relay_response().uuid
                            && Uuid::parse_str(&req.uuid).is_ok() =>
                    {
                        tickets.lock().unwrap().insert(req.uuid);
                        let mut authorized = RendezvousMessage::new();
                        authorized.set_relay_response(Default::default());
                        let _ = conn.send(&authorized).await;
                    }
                    Some(rendezvous_message::Union::RequestRelay(req))
                        if !request_id
                            && req.id == "123456789"
                            && ((paired && req.uuid == reply.relay_response().uuid)
                                || tickets.lock().unwrap().remove(&req.uuid)) =>
                    {
                        relay_started.notify_one();
                        let _ = crate::server::create_tcp_connection(
                            server,
                            conn,
                            addr,
                            true,
                            Default::default(),
                        )
                        .await;
                    }
                    _ => {}
                }
            });
        }
    }

    fn require_hwcodec() -> bool {
        std::env::var_os("DIRECTDESK_LAB_REQUIRE_HW").is_some()
    }

    #[test]
    #[ignore = "launched twice by scripts/backend_e2e.py inside its private namespaces"]
    fn instance() -> ResultType<()> {
        let dir = PathBuf::from(std::env::var_os("DIRECTDESK_LAB").context("missing private lab")?);
        if require_hwcodec() {
            #[cfg(not(feature = "hwcodec"))]
            bail!("test binary was built without hwcodec");
            // The fixture has no normal RustDesk IPC server to run codec discovery.
            #[cfg(feature = "hwcodec")]
            scrap::hwcodec::HwCodecConfig::set(scrap::hwcodec::check_available_hwcodec());
        }
        let profile = dir.join("profile");
        let role = std::env::var("DIRECTDESK_LAB_ROLE").unwrap_or_default();
        // A second machine in the same Xvfb namespace needs its own service socket.
        let role = if let Some(host) = role.strip_prefix("receiver-") {
            *hbb_common::config::APP_NAME.write().unwrap() = "DirectDeskFixture".into();
            host
        } else {
            &role
        };
        match role {
            "service" => {
                worker::own(&profile, dir.join("sidecar"), true)?;
                std::thread::spawn(|| {
                    let _ = crate::ipc::start(crate::POSTFIX_SERVICE);
                });
            }
            "gui" => worker::startup()?,
            "agent" => service::start_session_agent(),
            _ => worker::launch(&profile, dir.join("sidecar"))?,
        }
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut stream = UnixStream::connect(dir.join("control.sock"))?;
        let mut lines = BufReader::new(stream.try_clone()?).lines();
        let mut held = None;
        let mut ice = None;
        let mut directory_service = None;
        let wall_start = std::time::SystemTime::now();
        let monotonic_start = std::time::Instant::now();
        while let Some(line) = lines.next().transpose()? {
            let q: Value = serde_json::from_str(&line)?;
            let result: ResultType<Value> = (|| match q["op"].as_str() {
                Some("fixture_handshake") => challenge(
                    &executor,
                    serde_json::from_value(q["peer"].clone())?,
                    q["password"].as_str(),
                    q["mode"].as_str().unwrap_or("challenge"),
                    &mut held,
                ),
                Some("fixture_guest_ice") => executor.block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(16),
                        route::handoff::nat_fixture(&mut ice, &q),
                    )
                    .await?
                }),
                Some("fixture_clock_offset") => {
                    let wall_ms = match std::time::SystemTime::now().duration_since(wall_start) {
                        Ok(delta) => delta.as_millis() as i64,
                        Err(error) => -(error.duration().as_millis() as i64),
                    };
                    Ok(json!(
                        wall_ms - monotonic_start.elapsed().as_millis() as i64
                    ))
                }
                Some("fixture_encoder") => Ok(crate::server::video_service::encoder_sample()),
                Some("fixture_qos") => {
                    let mut qos = crate::server::video_service::VIDEO_QOS.lock().unwrap();
                    Ok(json!({
                        "fps":qos.fps(), "ratio":qos.ratio(), "kbps":qos.bitrate(),
                        "quality":format!("{:?}", qos.latest_quality()),
                    }))
                }
                Some("fixture_video") => {
                    let (mut stream, id) = held.take().context("no established session")?;
                    let sample = executor.block_on(async {
                        tokio::time::timeout(
                            std::time::Duration::from_secs(41),
                            video_sample(&mut stream),
                        )
                        .await?
                    });
                    crate::flutter::sessions::remove_session_by_session_id(&id);
                    sample
                }
                Some("fixture_idle") => {
                    let (stream, _) = held.as_mut().context("no established session")?;
                    executor.block_on(idle_viewer(stream))
                }
                Some("fixture_refresh") => {
                    let (stream, _) = held.as_mut().context("no established session")?;
                    executor.block_on(async {
                        // Recovery is measured from the instant UDP is cut.
                        // Use the native no-data deadline for this probe.
                        let budget = if q["recovering"] == true {
                            crate::client::SEC30
                        } else {
                            std::time::Duration::from_secs(15)
                        };
                        tokio::time::timeout(budget, fresh_frame(stream)).await?
                    })
                }
                Some("fixture_held") => {
                    let (stream, id) = held.as_mut().context("no established session")?;
                    let closed = q["closed"].as_bool().unwrap_or(false);
                    let verified = executor.block_on(async {
                        tokio::time::timeout(std::time::Duration::from_secs(10), async {
                            loop {
                                match stream.next().await {
                                    Some(Ok(data)) => {
                                        if matches!(
                                            Message::parse_from_bytes(&data)?.union,
                                            Some(message::Union::VideoFrame(_))
                                        ) && !closed
                                        {
                                            return Ok::<bool, hbb_common::anyhow::Error>(true);
                                        }
                                    }
                                    _ => return Ok(closed),
                                }
                            }
                        })
                        .await
                    });
                    if closed {
                        crate::flutter::sessions::remove_session_by_session_id(id);
                        held.take();
                    }
                    Ok(json!(verified??))
                }
                Some("fixture_port") => Ok(json!(executor
                    .block_on(worker::forward(serde_json::from_value(q["peer"].clone())?))?
                    .port())),
                Some("fixture_id_service") => {
                    use hbb_common::config::{Config, LocalConfig};
                    let nat = q["nat"] == true;
                    if q["ice"] == true {
                        LocalConfig::set_option("enable-webrtc".into(), "Y".into());
                        if q["lease"] == true {
                            LocalConfig::set_option(
                                "allow-directdesk-id-mapping".into(),
                                "Y".into(),
                            );
                        }
                        let stun = if nat {
                            LocalConfig::set_option(
                                "allow-directdesk-id-uplink".into(),
                                "Y".into(),
                            );
                            "192.0.2.3"
                        } else {
                            "127.0.0.1"
                        };
                        let servers = if nat && q["profile"] == true {
                            "stun:192.0.2.1:3478,stun:192.0.2.2:3478,stun:192.0.2.3:3478".into()
                        } else {
                            format!("stun:{stun}:3478")
                        };
                        Config::set_option("ice-servers".into(), servers);
                    } else {
                        LocalConfig::set_option("enable-webrtc".into(), "N".into());
                    }
                    let (directory, service) =
                        id_service(q["race"] == true, nat, q["override_relay"] == true)?;
                    directory_service = Some(service);
                    if nat && q["tcp_observer"] == true {
                        let port = directory["port"].as_u64().context("directory port")?;
                        Config::set_option(
                            "custom-rendezvous-server".into(),
                            format!("192.0.2.1:{port}"),
                        );
                    }
                    Ok(directory)
                }
                Some("fixture_hold_preview") => {
                    HOLD_PREVIEW.store(q["enabled"] == true, std::sync::atomic::Ordering::Relaxed);
                    Ok(Value::Null)
                }
                Some("fixture_files") => {
                    crate::flutter::connection_manager::cm_init();
                    Ok(Value::Null)
                }
                Some("fixture_mouse") => {
                    use crate::ui_cm_interface::{get_clients_state, switch_permission};
                    let clients: Vec<Value> = serde_json::from_str(&get_clients_state())?;
                    let id = clients
                        .iter()
                        .find(|c| {
                            c["authorized"] == true
                                && c["disconnected"] == false
                                && c["is_file_transfer"] == false
                        })
                        .and_then(|c| c["id"].as_i64())
                        .ok_or_else(|| hbb_common::anyhow::anyhow!("no authorized desktop"))?;
                    switch_permission(id as i32, "keyboard".into(), q["enabled"] == true);
                    Ok(Value::Null)
                }
                Some("fixture_password") => {
                    Ok(json!(hbb_common::password_security::temporary_password()))
                }
                Some("fixture_exit") => Ok(Value::Null),
                _ => Ok(serde_json::from_str(&request(q.to_string())?)?),
            })();
            let reply = match result {
                Ok(v) => json!({"ok":true,"value":v}),
                Err(e) if q["op"] == "fixture_video" => {
                    let stage = match e.to_string().as_str() {
                        "benchmark decode" => "decode",
                        "no decoded frames" => "no_frames",
                        "video format changed" => "format",
                        "desktop corner mismatch" | "short desktop frame" => "pixels",
                        _ => "transport",
                    };
                    json!({"ok":true, "value":{"error": stage}})
                }
                Err(error) if q["op"] == "fixture_handshake" => {
                    // Only emit fixed stage names. Transport errors can contain
                    // addresses and OS-specific paths.
                    let stage = match error.to_string().as_str() {
                        "unexpected authorization" => "unexpected_authorization",
                        "frame before authorization" => "early_video",
                        "native login send" => "login_send",
                        "native session closed" => "session_closed",
                        "closed pending login" => "pending_closed",
                        "closed before captured frame" => "capture_closed",
                        "native login rejected" => "login_rejected",
                        "no native RustDesk login challenge" => "missing_challenge",
                        _ if error.is::<tokio::time::error::Elapsed>() => "timeout",
                        _ => "transport",
                    };
                    json!({"ok":false,"stage":stage})
                }
                Err(_) => json!({"ok":false}),
            };
            writeln!(stream, "{reply}")?;
            if q["op"] == "fixture_exit" {
                break;
            }
        }
        // Paired ID sessions run on the private listener's worker, not the
        // ID server. Release that owner before checking the process-wide
        // authorized connection list in IdService::stop.
        eprintln!("fixture shutdown: worker");
        worker::shutdown();
        eprintln!("fixture shutdown: listener");
        if let Some(service) = directory_service {
            service.stop()?;
        }
        eprintln!("fixture shutdown: complete");
        Ok(())
    }
}
