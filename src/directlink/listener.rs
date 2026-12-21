use directlink_core::config::{try_owner, Profile, Protocol, Service};
use hbb_common::{
    anyhow::{ensure, Context},
    config::{self, Config},
    tokio, ResultType, Stream,
};
use std::{
    net::{Ipv4Addr, UdpSocket},
    path::Path,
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

const RUSTDESK_PORT: u16 = 21118;
const DIRECTDESK_PORT: u16 = 21128;

/// The same profile drives the remote forward, the local listener and both ACLs.
/// Only the desktop owner may migrate the shared library's RustDesk default.
pub(super) fn service(home: &Path) -> ResultType<Service> {
    let owner = try_owner(home)?;
    let mut profile = Profile::load(home)?;
    let service = profile
        .services
        .get_mut(super::SERVICE)
        .context("RustDesk service missing")?;
    ensure!(
        service.protocols.contains(&Protocol::Tcp) && service.protocols.contains(&Protocol::Udp),
        "invalid RustDesk service"
    );
    if service.port != RUSTDESK_PORT {
        return Ok(service.clone());
    }
    ensure!(owner.is_some(), "cannot migrate a running network");
    service.port = DIRECTDESK_PORT;
    let migrated = service.clone();
    ensure!(
        !profile
            .services
            .iter()
            .any(|(name, other)| name != super::SERVICE && other.port == DIRECTDESK_PORT),
        "DirectDesk port reserved by another service"
    );
    profile.save(home)?;
    Ok(migrated)
}

fn incoming_allowed() -> bool {
    !config::is_outgoing_only()
        && !config::option2bool("stop-service", &Config::get_option("stop-service"))
}

#[cfg(windows)]
fn bind_pair(port: u16) -> std::io::Result<(std::net::TcpListener, UdpSocket)> {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::{io, net::SocketAddrV4, os::windows::io::AsRawSocket};
    use winapi::um::winsock2::{
        setsockopt, WSAGetLastError, SOCKET_ERROR, SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
    };
    let bind = |ty, proto, port| -> io::Result<Socket> {
        let socket = Socket::new(Domain::IPV4, ty, Some(proto))?;
        let enabled = 1i32;
        // Winsock permits a subsequent SO_REUSEADDR binder unless the first owner requests exclusivity.
        // SAFETY: the socket is live and Winsock reads one initialized DWORD before returning.
        unsafe {
            if setsockopt(
                socket.as_raw_socket() as _,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&enabled as *const i32).cast(),
                std::mem::size_of_val(&enabled) as _,
            ) == SOCKET_ERROR
            {
                return Err(io::Error::from_raw_os_error(WSAGetLastError()));
            }
        }
        socket.bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into())?;
        Ok(socket)
    };
    let tcp = bind(Type::STREAM, Protocol::TCP, port)?;
    tcp.listen(128)?;
    let tcp = std::net::TcpListener::from(tcp);
    let udp = bind(Type::DGRAM, Protocol::UDP, tcp.local_addr()?.port())?;
    Ok((tcp, udp.into()))
}

#[cfg(not(windows))]
fn bind_pair(port: u16) -> std::io::Result<(std::net::TcpListener, UdpSocket)> {
    let tcp = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let udp = UdpSocket::bind(tcp.local_addr()?)?;
    Ok((tcp, udp))
}

impl Listener {
    pub(super) async fn bind(port: u16, managed: bool) -> ResultType<Self> {
        ensure!(incoming_allowed(), "RustDesk incoming sessions disabled");
        let (tcp, udp) = bind_pair(port)?;
        tcp.set_nonblocking(true)?;
        let tcp = tokio::net::TcpListener::from_std(tcp)?;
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
                        if managed {
                            super::service::incoming_socket(socket);
                            continue;
                        }
                        let server = server.get_or_insert_with(crate::server::new).clone();
                        tokio::spawn(async move {
                            let _ = socket.set_nodelay(true);
                            serve(server, Stream::from(socket, local), addr, false).await;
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

pub(super) async fn serve(
    server: crate::server::ServerPtr,
    stream: Stream,
    addr: std::net::SocketAddr,
    managed: bool,
) {
    if incoming_allowed() {
        let _ = super::channel::scope(
            managed,
            crate::server::create_tcp_connection(server, stream, addr, false, Default::default()),
        )
        .await;
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.allow(false);
        self.accept.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owns_both_loopback_protocols_before_exposure() -> std::io::Result<()> {
        let (tcp, udp) = bind_pair(0)?;
        let addr = tcp.local_addr()?;
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        assert_eq!(addr, udp.local_addr()?);
        assert!(std::net::TcpListener::bind(addr).is_err());
        assert!(UdpSocket::bind(addr).is_err());
        drop((tcp, udp));
        let busy = UdpSocket::bind(addr)?;
        assert!(bind_pair(addr.port()).is_err());
        assert!(std::net::TcpListener::bind(addr).is_ok());
        drop(busy);
        Ok(())
    }
}
