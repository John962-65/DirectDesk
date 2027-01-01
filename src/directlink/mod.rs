//! Desktop-only integration with the pinned DirectLink runtime.
mod attached;
pub(crate) mod channel;
mod clipboard;
pub(crate) mod cross_screen;
#[cfg(feature = "native")]
pub(crate) use cross_screen::lan::file_clipboard;
mod desktop;
pub(crate) mod directory;
#[cfg(feature = "native")]
pub mod gamepad;
pub(crate) mod listener;
pub(crate) mod proxy;
pub(crate) mod route;
pub(crate) mod service;
mod worker;
use directlink_bridge::{
    DirectLinkRuntime, Network, PairingCode, Profile, Report, SignalingMode, Transport,
};
use directlink_core::trust::TrustRequest;
use directlink_core::{
    config::Acceleration,
    daemon::{self, Request},
};
use directlink_platform::launcher::{self, Client};
use hbb_common::{
    anyhow::{anyhow, bail, ensure, Context},
    tokio, ResultType,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    net::SocketAddrV4,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;
#[cfg(feature = "native")]
pub(crate) use worker::shutdown as worker_shutdown;
pub(crate) use worker::{events, request, startup};

const SERVICE: &str = "rustdesk";

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    TrustStatus,
    WakeLocal {
        mac: String,
    },
    AllowWake {
        peer: Uuid,
        public_key: String,
        mac: String,
    },
    RevokeWake {
        peer: Uuid,
    },
    WakeVia {
        peer: Uuid,
    },
    DeviceKey,
    SetTrustMode {
        enabled: bool,
    },
    TrustDevice {
        peer: Uuid,
        public_key: String,
    },
    RevokeTrust {
        peer: Uuid,
    },
    Start,
    Stop,
    Shutdown,
    Status,
    PairCode,
    CopyPairCode,
    LeaveNetwork,
    PairCreate {
        network: Network,
        name: Option<String>,
    },
    PairJoin {
        code: String,
        name: Option<String>,
    },
    SetSignaling {
        mode: SignalingMode,
        relays: Vec<String>,
        transport: Transport,
    },
    ListPeers,
    Connect {
        peer: Uuid,
        #[serde(default)]
        in_main_window: bool,
    },
    Release {
        peer: Uuid,
        service: String,
    },
    SetControlled {
        enabled: bool,
    },
    ForceDisconnect,
    Ssh {
        peer: Uuid,
    },
    SshUsername {
        peer: Uuid,
    },
    SetSshUsername {
        peer: Uuid,
        username: Option<String>,
    },
    Acceleration,
    SetAcceleration {
        options: Acceleration,
    },
    Diagnose,
    ExportDiagnostics {
        path: PathBuf,
    },
}

impl Command {
    fn service_safe(&self) -> bool {
        !matches!(
            self,
            Self::Shutdown
                | Self::ExportDiagnostics { .. }
                | Self::Ssh { .. }
                | Self::CopyPairCode
                | Self::Connect {
                    in_main_window: false,
                    ..
                }
        )
    }
}

struct Backend {
    managed: bool,
    net: DirectLinkRuntime,
    home: PathBuf,
    listener: Option<listener::Listener>,
    report: Option<Arc<Report>>,
    clipboard: Option<clipboard::Lease>,
}

impl Backend {
    fn new(home: &Path, bins: PathBuf) -> ResultType<Self> {
        ensure!(
            home.is_absolute() && bins.is_absolute(),
            "invalid DirectDesk installation"
        );
        Ok(Self {
            managed: false,
            net: DirectLinkRuntime::new(home, Some(bins))?,
            home: home.to_owned(),
            listener: None,
            report: None,
            clipboard: None,
        })
    }
    fn paired(&self) -> ResultType<bool> {
        Ok(self.home.join("config.toml").try_exists()?)
    }
    async fn start(&mut self) -> ResultType<()> {
        let service = listener::service(&self.home)?;
        let desired = service.enabled;
        if self.managed && desired && self.listener.is_none() {
            // Reserve both sockets before the sidecar can apply the persisted ACL.
            match listener::Listener::bind(service.port, true).await {
                Ok(l) => self.listener = Some(l),
                Err(e) => {
                    self.net.set_service_exposed(SERVICE.into(), false).await?;
                    return Err(e);
                }
            }
        } else if desired && self.listener.is_none() {
            self.net.set_service_exposed(SERVICE.into(), false).await?;
        }
        self.net.start().await?;
        if self.managed && desired {
            if let Some(l) = &self.listener {
                l.allow(true);
            }
        }
        Ok(())
    }
    async fn controlled(&mut self, enabled: bool) -> ResultType<()> {
        if enabled && self.listener.is_none() {
            let service = listener::service(&self.home)?;
            self.listener = Some(listener::Listener::bind(service.port, self.managed).await?);
        }
        if let Some(listener) = &self.listener {
            listener.allow(false);
        }
        if let Err(e) = self.net.set_service_exposed(SERVICE.into(), enabled).await {
            // The core may have saved the new ACL before a failed RPC readback.
            // Hold both sockets closed to admission until the revoke succeeds.
            if self
                .net
                .set_service_exposed(SERVICE.into(), false)
                .await
                .is_ok()
            {
                self.close_listener().await;
            }
            return Err(e);
        }
        if enabled {
            if let Some(listener) = &self.listener {
                listener.allow(true);
            }
        } else {
            self.close_listener().await;
        }
        Ok(())
    }
    async fn close_listener(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.close().await;
        }
    }
    async fn stop(&mut self) -> ResultType<()> {
        let revoke = if self.listener.is_some() {
            self.controlled(false).await
        } else {
            Ok(())
        };
        let stopped = self.net.stop().await;
        self.close_listener().await;
        stopped.and(revoke)
    }
    async fn owner_exit(&mut self) -> ResultType<()> {
        if self.managed {
            if let Some(l) = &self.listener {
                l.allow(false);
            }
            let stopped = self.net.stop().await;
            self.close_listener().await;
            stopped
        } else {
            self.stop().await
        }
    }
    async fn trust(&self, op: TrustRequest) -> ResultType<Value> {
        let home = self.home.clone();
        tokio::task::spawn_blocking(move || {
            let id = Profile::load(&home)?.node_id;
            daemon::request_for(&home, Some(id), Request::Trust(op))
        })
        .await?
    }
    async fn execute(&mut self, command: Command) -> ResultType<Value> {
        match command {
            Command::TrustStatus => return self.trust(TrustRequest::Status).await,
            Command::WakeLocal { mac } => {
                let subnet = Profile::load(&self.home)
                    .ok()
                    .map(|p| p.network.subnet_cidr);
                return Ok(json!(
                    tokio::task::spawn_blocking(move || directlink_core::wol::local(&mac, subnet))
                        .await??
                ));
            }
            Command::AllowWake {
                peer,
                public_key,
                mac,
            } => {
                return self
                    .trust(TrustRequest::AllowWake {
                        controller: peer,
                        public_key,
                        mac,
                    })
                    .await;
            }
            Command::RevokeWake { peer } => {
                return self.trust(TrustRequest::RevokeWake(peer)).await
            }
            Command::WakeVia { peer } => return self.trust(TrustRequest::RequestWake(peer)).await,
            Command::DeviceKey => return self.trust(TrustRequest::Identity).await,
            Command::SetTrustMode { enabled } => {
                return self.trust(TrustRequest::SetMode(enabled)).await
            }
            Command::TrustDevice { peer, public_key } => {
                return self
                    .trust(TrustRequest::Pin {
                        device: peer,
                        public_key,
                    })
                    .await
            }
            Command::RevokeTrust { peer } => return self.trust(TrustRequest::Revoke(peer)).await,
            Command::Start => self.start().await?,
            Command::Stop => self.stop().await?,
            Command::Shutdown => {
                self.clipboard.take();
                self.stop().await?;
            }
            Command::Status => {
                return Ok(
                    json!({"managed":self.managed,"runtime": &*self.net.subscribe().borrow(),
                "controlled": self.listener.as_ref().is_some_and(listener::Listener::enabled)}),
                )
            }
            Command::PairCreate { network, name } => {
                let code = self.net.pair_create(network, name, vec![]).await?;
                self.start().await?;
                return Ok(json!(code.expose()));
            }
            Command::PairJoin { code, name } => {
                self.net
                    .pair_join(PairingCode::from_input(code), name, vec![])
                    .await?;
                self.start().await?;
            }
            Command::PairCode => return Ok(json!(self.net.pair_code().await?.expose())),
            Command::CopyPairCode => {
                let invite = self.net.pair_code().await?;
                self.clipboard.take();
                self.clipboard = Some(clipboard::Lease::copy(invite)?);
            }
            Command::LeaveNetwork => {
                self.clipboard.take();
                if let Some(listener) = &self.listener {
                    listener.allow(false);
                }
                self.net.leave_network().await?;
                self.close_listener().await;
                self.report = None;
            }
            Command::SetSignaling {
                mode,
                relays,
                transport,
            } => {
                self.net.set_signaling(mode, relays, transport).await?;
                self.report = None;
                self.clipboard.take();
            }
            Command::ListPeers => return Ok(serde_json::to_value(self.net.list_peers().await?)?),
            Command::Connect {
                peer,
                in_main_window,
            } => {
                // The native client acquires its lease when the native page starts the session.
                ensure!(
                    self.net
                        .list_peers()
                        .await?
                        .iter()
                        .any(|p| p.id == peer && p.link.usable()),
                    "peer offline"
                );
                let alias = format!("directlink-{peer}");
                if in_main_window {
                    return Ok(json!(alias));
                }
                let event = json!({"name":"on_url_scheme_received", "url":
                    format!("{}connect/{alias}", crate::get_uri_prefix())});
                if crate::flutter::push_global_event(
                    crate::flutter::APP_TYPE_MAIN,
                    event.to_string(),
                ) != Some(true)
                {
                    bail!("main desktop window unavailable");
                }
            }
            Command::Release { peer, service } => {
                ensure!(
                    matches!(service.as_str(), SERVICE | "ssh"),
                    "invalid service"
                );
                self.net.release_forward(peer, service).await?;
            }
            Command::SetControlled { enabled } => self.controlled(enabled).await?,
            Command::ForceDisconnect => self.net.force_disconnect().await?,
            Command::SshUsername { peer } => return Ok(json!(self.net.ssh_username(peer).await?)),
            Command::SetSshUsername { peer, username } => {
                self.net.set_ssh_username(peer, username).await?
            }
            Command::Ssh { peer } => {
                let client =
                    launcher::detect(Client::Ssh, None).context("SSH client unavailable")?;
                let user = self.net.ssh_username(peer).await?;
                let addr = self.net.ensure_forward(peer, "ssh".into()).await?;
                client.launch_with_ssh_username(addr, peer, &self.home, user.as_deref())?;
            }
            Command::Acceleration => {
                let p = Profile::load(&self.home)?;
                return Ok(
                    json!({"options":p.acceleration, "status":self.net.acceleration_status().await?,
                    "mode":p.network.mode(), "relays":p.network.relay_urls, "transport":p.transport}),
                );
            }
            Command::SetAcceleration { options } => {
                let home = self.home.clone();
                tokio::task::spawn_blocking(move || {
                    let id = Profile::load(&home)?.node_id;
                    daemon::request_for(&home, Some(id), Request::Acceleration(options))
                })
                .await??;
            }
            Command::Diagnose => {
                let report = Arc::new(self.net.run_diagnostics().await?);
                let result = serde_json::to_value(report.as_ref())?;
                self.report = Some(report);
                return Ok(result);
            }
            Command::ExportDiagnostics { path } => {
                let report = self.report.clone().context("run diagnostics first")?;
                self.net.export_diagnostics(report, path).await?;
            }
        }
        Ok(Value::Null)
    }
}

fn peer_alias(id: &str) -> Option<Uuid> {
    id.strip_prefix("directlink-")?.parse().ok()
}

/// A reserved session ID stays visible in native history and titles. Resolve it again on reconnect.
pub(crate) async fn endpoint(id: &str) -> ResultType<Option<hbb_common::Stream>> {
    if !id.starts_with("directlink-") {
        return Ok(None);
    }
    let device = peer_alias(id).context("invalid DirectLink device")?;
    Ok(Some(desktop::connect(device).await?))
}

pub(crate) fn login_target(id: String) -> String {
    if peer_alias(&id).is_some() {
        std::net::Ipv4Addr::LOCALHOST.to_string()
    } else {
        id
    }
}

#[cfg(test)]
mod tests;
