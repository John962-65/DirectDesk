//! The installed service owns the tunnel. The native desktop-session server handles capture and login.
use super::*;
use crate::ipc::{self, Data};
use directlink_core::trust::{DesktopChannel, TrustRequest};
use hbb_common::tokio::{io, net::TcpStream, sync::mpsc, time};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr},
    sync::OnceLock,
    thread,
    time::Duration,
};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Wire {
    Command(Command),
    Native(Native),
    Desktop(Uuid),
    Accept,
    Probe,
    Ready,
    Answer(Value),
    Unavailable,
}
// The IPC enum derives Debug. Never include requests, pairing codes or grants in diagnostic output.
impl fmt::Debug for Wire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DirectDesk IPC")
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Native {
    DisplayDevice,
    DirectPeer {
        hint: Vec<u8>,
    },
    Forward {
        peer: Uuid,
        service: String,
    },
    Grant {
        peer: Uuid,
        challenge: Uuid,
        channel: DesktopChannel,
    },
    Challenge {
        host: [u8; 32],
    },
    Redeem {
        challenge: Uuid,
        grant: Uuid,
        channel: DesktopChannel,
    },
    Report {
        markdown: bool,
    },
    ProxyTargets,
    #[cfg(target_os = "linux")]
    IceBinding,
}

/// Identity supplied by the protected IPC transport. The account is a stable OS
/// identity and is never included in logs or serialized requests.
#[derive(Clone)]
pub(crate) struct Peer {
    account: String,
    display: bool,
    system_display: bool,
}
impl Peer {
    #[cfg(unix)]
    pub(crate) fn unix(uid: u32, verified_display: bool) -> Self {
        Self {
            account: uid.to_string(),
            display: verified_display,
            system_display: verified_display && system_display_uid(uid),
        }
    }
    #[cfg(windows)]
    pub(crate) fn windows(sid: String) -> Self {
        let system = sid == "S-1-5-18";
        Self {
            account: sid,
            display: system,
            system_display: system,
        }
    }
}
#[cfg(target_os = "linux")]
fn system_display_uid(uid: u32) -> bool {
    if uid == 0 {
        return true;
    }
    // A greeter can run as its own unprivileged account. Match both seat UID and
    // session class before granting display-only IPC across the login boundary.
    let seat = base::platform::linux::get_values_of_seat0_with_gdm_wayland(&[0, 1]);
    if seat.get(1).and_then(|s| s.parse::<u32>().ok()) != Some(uid) {
        return false;
    }
    std::process::Command::new(hbb_common::sh::CMD_LOGINCTL.as_str())
        .args(["show-session", &seat[0], "--property=Class", "--value"])
        .output()
        .is_ok_and(|r| r.status.success() && r.stdout.trim_ascii() == b"greeter")
}
#[cfg(target_os = "macos")]
fn system_display_uid(uid: u32) -> bool {
    uid == 0
}
impl Wire {
    #[cfg(unix)]
    pub(crate) fn display_operation(&self) -> bool {
        #[cfg(target_os = "linux")]
        if matches!(self, Self::Native(Native::IceBinding)) {
            return true;
        }
        matches!(
            self,
            Self::Accept
                | Self::Native(
                    Native::DisplayDevice | Native::Challenge { .. } | Native::Redeem { .. }
                )
                | Self::Native(Native::ProxyTargets)
        )
    }
}

type Queue = (
    mpsc::Sender<TcpStream>,
    tokio::sync::Mutex<mpsc::Receiver<TcpStream>>,
);
fn incoming() -> &'static Queue {
    static QUEUE: OnceLock<Queue> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel(16);
        (tx, tokio::sync::Mutex::new(rx))
    })
}
pub(super) fn incoming_socket(socket: TcpStream) {
    let _ = incoming().0.try_send(socket);
}

pub(crate) struct Owner;
impl Owner {
    pub(crate) fn start() -> Option<Self> {
        let result = worker::paths().and_then(|(home, bins)| {
            worker::own(&home.with_file_name("DirectDesk-Service"), bins, true)
        });
        if result.is_err() {
            hbb_common::log::warn!("DirectDesk service profile unavailable");
            return None;
        }
        Some(Self)
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        worker::shutdown();
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn stop() {
    worker::shutdown();
}

pub(super) async fn rpc(wire: Wire) -> ResultType<Value> {
    let mut ipc = ipc::connect_service(1500).await?;
    ipc.send(&Data::DirectDesk(wire)).await?;
    match ipc.next_timeout(60000).await? {
        Some(Data::DirectDesk(Wire::Answer(value))) => Ok(value),
        _ => bail!("DirectDesk service request unavailable"),
    }
}
/// An installed desktop stays attached across service startup and restart. A portable
/// runner may coexist with another installation that has registered RustDesk on the host.
pub(super) fn installed_owner() -> bool {
    #[cfg(target_os = "linux")]
    {
        let unit = format!("{}.service", crate::get_app_name().to_lowercase());
        crate::platform::is_installed()
            && [
                "/etc/systemd/system",
                "/usr/lib/systemd/system",
                "/lib/systemd/system",
            ]
            .iter()
            .any(|dir| Path::new(dir).join(&unit).is_file())
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::is_installed() && crate::platform::is_installed_daemon(false)
    }
    #[cfg(windows)]
    {
        use crate::platform::windows;
        std::env::current_exe()
            .and_then(|exe| exe.canonicalize())
            .is_ok_and(|exe| {
                std::fs::canonicalize(windows::get_install_info().3)
                    .is_ok_and(|installed| installed == exe)
            })
            && windows::is_installed_daemon()
    }
}
pub(super) async fn present() -> bool {
    // The server is authenticated by the OS before any payload is sent.
    let Ok(mut stream) = ipc::connect_service(600).await else {
        return false;
    };
    stream.send(&Data::DirectDesk(Wire::Probe)).await.is_ok()
        && matches!(
            stream.next_timeout(1500).await,
            Ok(Some(Data::DirectDesk(Wire::Ready)))
        )
}
pub(crate) async fn handle(wire: Wire, mut stream: ipc::Connection, peer: Peer) {
    if matches!(wire, Wire::Probe) {
        let _ = stream.send(&Data::DirectDesk(Wire::Ready)).await;
        return;
    }
    if let Wire::Desktop(device) = wire {
        let Ok((address, _lease)) = worker::desktop(device, Some(peer)).await else {
            let _ = stream.send(&Data::DirectDesk(Wire::Unavailable)).await;
            return;
        };
        if stream
            .send(&Data::DirectDesk(Wire::Answer(json!(address))))
            .await
            .is_ok()
        {
            // The authenticated caller keeps this socket open for its lease.
            // Reading one byte detects exit without accepting another command.
            use tokio::io::AsyncReadExt;
            let _ = stream.into_directdesk_transport().read_u8().await;
        }
        return;
    }
    let accept = matches!(wire, Wire::Accept);
    let display = accept.then(|| peer.clone());
    let result = worker::service_request(peer, wire).await;
    if let Some(display) = display.filter(|_| result.is_ok()) {
        let socket = time::timeout(Duration::from_secs(3), async {
            incoming().1.lock().await.recv().await
        })
        .await;
        if let Ok(Some(mut socket)) = socket {
            // The machine profile may have been left and paired by another account while waiting.
            if worker::service_request(display, Wire::Accept).await.is_ok()
                && stream.send(&Data::DirectDesk(Wire::Ready)).await.is_ok()
            {
                let mut pipe = stream.into_directdesk_transport();
                let _ = io::copy_bidirectional(&mut pipe, &mut socket).await;
            }
            return;
        }
    }
    let reply = if accept {
        Wire::Unavailable
    } else {
        result.map_or(Wire::Unavailable, Wire::Answer)
    };
    let _ = stream.send(&Data::DirectDesk(reply)).await;
}

pub(crate) fn start_session_agent() {
    if thread::Builder::new()
        .name("directdesk-display".into())
        .spawn(|| {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(agent_loop());
            }
        })
        .is_err()
    {
        hbb_common::log::warn!("DirectDesk display agent unavailable");
    }
}
async fn agent_loop() {
    tokio::spawn(super::proxy::watch());
    let server = crate::server::new();
    loop {
        let accepted = async {
            let mut ipc = ipc::connect_service(1000).await?;
            ipc.send(&Data::DirectDesk(Wire::Accept)).await?;
            if matches!(
                ipc.next_timeout(6000).await?,
                Some(Data::DirectDesk(Wire::Ready))
            ) {
                let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
                let transport =
                    hbb_common::tcp::FramedStream::from(ipc.into_directdesk_transport(), addr);
                let server = server.clone();
                tokio::spawn(async move {
                    listener::serve(server, hbb_common::Stream::Tcp(transport), addr, true).await;
                });
            }
            Ok::<_, hbb_common::anyhow::Error>(())
        }
        .await;
        time::sleep(Duration::from_millis(if accepted.is_err() {
            1000
        } else {
            80
        }))
        .await;
    }
}

impl Backend {
    pub(super) async fn native(&mut self, op: Native) -> ResultType<Value> {
        let request = match op {
            Native::DisplayDevice => {
                ensure!(
                    self.listener
                        .as_ref()
                        .is_some_and(listener::Listener::enabled),
                    "control unavailable"
                );
                return Ok(json!(Profile::load(&self.home)?.node_id));
            }
            Native::DirectPeer { hint } => {
                let status = self.net.subscribe();
                let current = status.borrow();
                ensure!(
                    current.phase != directlink_bridge::Phase::Unpaired,
                    "unpaired desktop"
                );
                let peer = route::candidate(&current, &hint);
                return Ok(json!(peer));
            }
            Native::Forward { peer, service } => {
                ensure!(
                    matches!(service.as_str(), SERVICE | "ssh"),
                    "unknown service"
                );
                return Ok(json!(self.net.ensure_forward(peer, service).await?));
            }
            Native::Report { markdown } => {
                use directlink_core::diagnostics::Format;
                return Ok(json!(self
                    .report
                    .as_ref()
                    .context("run diagnostics first")?
                    .render(if markdown {
                        Format::Markdown
                    } else {
                        Format::Json
                    })?));
            }
            #[cfg(target_os = "linux")]
            Native::IceBinding => {
                let options = Profile::load(&self.home)?.acceleration;
                return Ok(json!(options.proxy_guard && options.bind_device));
            }
            Native::ProxyTargets => {
                let home = self.home.clone();
                return tokio::task::spawn_blocking(move || {
                    let id = Profile::load(&home)?.node_id;
                    daemon::request_for(&home, Some(id), Request::ProxyTargets)
                })
                .await?;
            }
            Native::Challenge { host } => TrustRequest::Open { host },
            Native::Redeem {
                challenge,
                grant,
                channel,
            } => TrustRequest::Redeem {
                challenge,
                grant,
                channel,
            },
            Native::Grant {
                peer,
                challenge,
                channel,
            } => TrustRequest::RequestGrant {
                device: peer,
                challenge,
                channel,
            },
        };
        self.trust(request).await
    }
}

/// Checked on the same serialized owner worker that performs the operation. Claim before
/// persisting any network material. An interrupted enrollment can only be resumed by its owner.
pub(super) fn authorize(home: &Path, peer: &Peer, wire: &Wire) -> ResultType<bool> {
    let path = home.join("service-owner");
    let owner = match directlink_platform::read_private(&path) {
        Ok(bytes) => Some(String::from_utf8(bytes)?),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|err| err.kind() == std::io::ErrorKind::NotFound) =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    let owned = owner.as_deref() == Some(&peer.account);
    match wire {
        Wire::Accept
        | Wire::Native(Native::DisplayDevice | Native::Challenge { .. } | Native::Redeem { .. }) => {
            ensure!(
                peer.display && (peer.system_display || owned),
                "display unavailable"
            );
        }
        Wire::Native(Native::ProxyTargets) if peer.system_display => {}
        #[cfg(target_os = "linux")]
        Wire::Native(Native::IceBinding) if peer.system_display => {}
        Wire::Command(cmd) if !cmd.service_safe() => bail!("local operation required"),
        Wire::Command(Command::Status | Command::PairCreate { .. } | Command::PairJoin { .. })
            if owner.is_none() =>
        {
            ensure!(
                !home.join("config.toml").try_exists()?
                    && !home.join("leaving.toml").try_exists()?,
                "service owner unavailable"
            );
            if !matches!(wire, Wire::Command(Command::Status)) {
                directlink_platform::write_new(&path, peer.account.as_bytes())?;
                return Ok(true);
            }
        }
        Wire::Command(_) | Wire::Native(_) | Wire::Desktop(_) => {
            ensure!(owned, "different service profile owner")
        }
        _ => bail!("invalid service operation"),
    }
    Ok(false)
}

impl Backend {
    pub(super) async fn execute_service(&mut self, peer: &Peer, wire: Wire) -> ResultType<Value> {
        ensure!(self.managed, "service unavailable");
        let new_owner = authorize(&self.home, peer, &wire)?;
        let leaving = matches!(wire, Wire::Command(Command::LeaveNetwork));
        let result = match wire {
            Wire::Accept => Ok(Value::Null),
            Wire::Native(op) => self.native(op).await,
            Wire::Command(cmd) => self.execute(cmd).await,
            _ => bail!("invalid service operation"),
        };
        if (leaving && result.is_ok() || new_owner && result.is_err())
            && !self.paired()?
            && !self.home.join("leaving.toml").try_exists()?
        {
            std::fs::remove_file(self.home.join("service-owner"))?;
            directlink_platform::sync_directory(&self.home)?;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_pairing_account_can_manage_the_service_profile() -> ResultType<()> {
        let dir = directlink_platform::private_dir(
            &std::env::temp_dir().join(Uuid::new_v4().to_string()),
        )?;
        let _cleanup = crate::SimpleCallOnReturn {
            b: true,
            f: Box::new({
                let dir = dir.clone();
                move || {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }),
        };
        let peer = |account: &str, display, system_display| Peer {
            account: account.into(),
            display,
            system_display,
        };
        let owner = peer("first", false, false);
        let other = peer("second", false, false);
        let greeter = peer("system", true, true);
        let pair = Wire::Command(Command::PairJoin {
            code: String::new(),
            name: None,
        });
        let code = Wire::Command(Command::PairCode);
        let trust = Wire::Command(Command::SetTrustMode { enabled: true });
        assert!(!authorize(&dir, &other, &Wire::Command(Command::Status))?);
        assert!(authorize(&dir, &other, &code).is_err());
        assert!(authorize(&dir, &owner, &pair)?);
        assert!(!authorize(&dir, &owner, &code)?);
        assert!(!authorize(&dir, &owner, &trust)?);
        for op in [
            &code,
            &trust,
            &pair,
            &Wire::Native(Native::Report { markdown: false }),
            &Wire::Desktop(Uuid::new_v4()),
            &Wire::Native(Native::DirectPeer { hint: vec![] }),
        ] {
            assert!(authorize(&dir, &other, op).is_err());
            assert!(authorize(&dir, &greeter, op).is_err());
        }
        let identity = Wire::Native(Native::DisplayDevice);
        assert!(authorize(&dir, &owner, &identity).is_err());
        assert!(authorize(&dir, &peer("second", true, false), &identity).is_err());
        assert!(!authorize(&dir, &peer("first", true, false), &identity)?);
        assert!(authorize(&dir, &owner, &Wire::Accept).is_err());
        assert!(authorize(&dir, &peer("second", true, false), &Wire::Accept).is_err());
        assert!(!authorize(
            &dir,
            &peer("first", true, false),
            &Wire::Accept
        )?);
        assert!(!authorize(&dir, &greeter, &Wire::Accept)?);
        std::fs::remove_file(dir.join("service-owner"))?;
        for name in ["config.toml", "leaving.toml"] {
            std::fs::write(dir.join(name), [])?;
            assert!(authorize(&dir, &other, &pair).is_err());
            std::fs::remove_file(dir.join(name))?;
        }
        Ok(())
    }
}
