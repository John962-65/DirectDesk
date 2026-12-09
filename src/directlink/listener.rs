use directlink_core::config::{Profile, Protocol};
use hbb_common::{
    anyhow::{ensure, Context},
    config::{self, Config},
    tokio, ResultType, Stream,
};
use std::{
    net::{Ipv4Addr, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub(super) struct Listener {
    allowed: Arc<AtomicBool>,
    accept: tokio::task::JoinHandle<()>,
    // RustDesk 1.5.4 direct IP speaks TCP. Reserve UDP for the entire dual-protocol ACL lease.
    _udp: UdpSocket,
}

pub(super) fn port(profile: &Profile) -> ResultType<u16> {
    let service = profile
        .services
        .get("rustdesk")
        .context("RustDesk service missing")?;
    ensure!(
        service.port != 0
            && service.protocols.len() == 2
            && service.protocols.contains(&Protocol::Tcp)
            && service.protocols.contains(&Protocol::Udp),
        "invalid RustDesk service"
    );
    Ok(service.port)
}

fn incoming_allowed() -> bool {
    !config::is_outgoing_only()
        && !config::option2bool("direct-server", &Config::get_option("direct-server"))
        && !config::option2bool("stop-service", &Config::get_option("stop-service"))
}

impl Listener {
    pub(super) async fn bind(port: u16) -> ResultType<Self> {
        ensure!(incoming_allowed(), "RustDesk incoming sessions disabled");
        let tcp = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let udp = UdpSocket::bind(tcp.local_addr()?)?;
        let allowed = Arc::new(AtomicBool::new(false));
        let gate = allowed.clone();
        let accept = tokio::spawn(async move {
            let mut server = None;
            loop {
                match tcp.accept().await {
                    Ok((socket, addr)) if gate.load(Ordering::Acquire) && incoming_allowed() => {
                        let Ok(local) = socket.local_addr() else {
                            continue;
                        };
                        let server = server.get_or_insert_with(crate::server::new).clone();
                        tokio::spawn(async move {
                            let _ = socket.set_nodelay(true);
                            // Same admission, challenge and interactive authorization as native direct IP.
                            let _ = crate::server::create_tcp_connection(
                                server,
                                Stream::from(socket, local),
                                addr,
                                false,
                                Default::default(),
                            )
                            .await;
                        });
                    }
                    Ok(_) => {}
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                }
            }
        });
        Ok(Self {
            allowed,
            accept,
            _udp: udp,
        })
    }
    pub(super) fn allow(&self, enabled: bool) {
        self.allowed.store(enabled, Ordering::Release);
    }
    pub(super) fn enabled(&self) -> bool {
        self.allowed.load(Ordering::Acquire)
    }
    pub(super) async fn close(mut self) {
        self.allow(false);
        self.accept.abort();
        let _ = (&mut self.accept).await;
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.allow(false);
        self.accept.abort();
    }
}
