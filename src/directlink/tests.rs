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

#[cfg(target_os = "linux")]
mod isolated {
    use super::*;
    use crate::client::Interface;
    use base::message_proto::{login_response, message, video_frame, Message};
    use hbb_common::{protobuf::Message as _, rendezvous_proto::ConnType};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
    };

    fn challenge(
        executor: &tokio::runtime::Runtime,
        peer: Uuid,
        password: Option<&str>,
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
                let bytes = stream.next().await.context("native session closed")??;
                let msg = Message::parse_from_bytes(&bytes)?;
                match msg.union {
                    Some(message::Union::Hash(hash))
                        if !hash.salt.is_empty() && !hash.challenge.is_empty() =>
                    {
                        let Some(password) = password else {
                            return Ok(json!(true));
                        };
                        let mut trust = Default::default();
                        ensure!(
                            session
                                .handle_hash(password, hash, &mut trust, &mut stream)
                                .await,
                            "native login send"
                        );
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
                                Some(message::Union::VideoFrame(frame)) if authorized => {
                                    use video_frame::Union::*;
                                    if let Some(Vp8s(v) | Vp9s(v) | Av1s(v) | H264s(v) | H265s(v)) =
                                        frame.union
                                    {
                                        if v.frames.iter().any(|packet| !packet.data.is_empty()) {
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
        crate::flutter::sessions::remove_session_by_session_id(&id);
        result?
    }

    #[test]
    #[ignore = "launched twice by scripts/backend_e2e.py inside its private namespaces"]
    fn instance() -> ResultType<()> {
        let dir = PathBuf::from(std::env::var_os("DIRECTDESK_LAB").context("missing private lab")?);
        let profile = dir.join("profile");
        worker::launch(&profile, dir.join("sidecar"))?;
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut stream = UnixStream::connect(dir.join("control.sock"))?;
        let mut lines = BufReader::new(stream.try_clone()?).lines();
        while let Some(line) = lines.next().transpose()? {
            let q: Value = serde_json::from_str(&line)?;
            let result: ResultType<Value> = (|| match q["op"].as_str() {
                Some("fixture_handshake") => challenge(
                    &executor,
                    serde_json::from_value(q["peer"].clone())?,
                    q["password"].as_str(),
                ),
                Some("fixture_port") => Ok(json!(executor
                    .block_on(worker::forward(serde_json::from_value(q["peer"].clone())?))?
                    .port())),
                Some("fixture_password") => {
                    Ok(json!(hbb_common::password_security::temporary_password()))
                }
                Some("fixture_exit") => Ok(Value::Null),
                _ => Ok(serde_json::from_str(&request(q.to_string())?)?),
            })();
            let reply = match result {
                Ok(v) => json!({"ok":true,"value":v}),
                Err(_) => json!({"ok":false}),
            };
            writeln!(stream, "{reply}")?;
            if q["op"] == "fixture_exit" {
                break;
            }
        }
        worker::shutdown();
        Ok(())
    }
}
