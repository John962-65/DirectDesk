//! A private connection owns a core desktop session for exactly the lifetime
//! of the socket. The service mirrors that lifetime through a protected IPC
//! connection, including GUI crashes and cancelled login attempts.
use super::{daemon, service, worker, Backend, Profile, Request, SERVICE};
use crate::ipc::{self, Data};
use directlink_core::desktop_session::DesktopSession;
use hbb_common::{
    anyhow::{bail, ensure},
    tcp::FramedStream,
    tokio::{
        self,
        io::{AsyncRead, AsyncWrite, ReadBuf},
        net::TcpStream,
    },
    ResultType, Stream,
};
use std::{
    io,
    net::SocketAddrV4,
    pin::Pin,
    task::{Context, Poll},
};
use uuid::Uuid;

pub(super) enum Lease {
    Local {
        _session: DesktopSession,
    },
    Attached {
        _ipc: ipc::ConnectionTmpl<parity_tokio_ipc::ConnectionClient>,
    },
}

impl Backend {
    pub(super) async fn desktop(
        &self,
        device: Uuid,
        caller: Option<service::Peer>,
    ) -> ResultType<(SocketAddrV4, Lease)> {
        if let Some(peer) = caller {
            ensure!(self.managed, "service unavailable");
            service::authorize(&self.home, &peer, &service::Wire::Desktop(device))?;
        }
        let home = self.home.clone();
        tokio::task::spawn_blocking(move || {
            let profile = Profile::load(&home)?.node_id;
            let session = DesktopSession::open(&home)?;
            let result = daemon::request_for(
                &home,
                Some(profile),
                Request::DesktopConnect {
                    session: session.id,
                    device,
                    target: daemon::Target::Client {
                        service: SERVICE.into(),
                    },
                },
            )?;
            Ok((
                serde_json::from_value(result["bind"].clone())?,
                Lease::Local { _session: session },
            ))
        })
        .await?
    }
}

pub(super) async fn attached(device: Uuid) -> ResultType<(SocketAddrV4, Lease)> {
    let mut ipc = ipc::connect_service(1500).await?;
    ipc.send(&Data::DirectDesk(service::Wire::Desktop(device)))
        .await?;
    let Some(Data::DirectDesk(service::Wire::Answer(address))) = ipc.next_timeout(60000).await?
    else {
        bail!("desktop unavailable");
    };
    Ok((
        serde_json::from_value(address)?,
        Lease::Attached { _ipc: ipc },
    ))
}

pub(super) async fn connect(device: Uuid) -> ResultType<Stream> {
    let (address, lease) = worker::desktop(device, None).await?;
    ensure!(
        address.ip().is_loopback() && address.port() != 0,
        "invalid local forward"
    );
    // A configured RustDesk SOCKS proxy must never receive a local forward.
    let tcp = TcpStream::connect(address).await?;
    tcp.set_nodelay(true)?;
    let local = tcp.local_addr()?;
    Ok(Stream::Tcp(FramedStream::from(
        DesktopSocket { tcp, _lease: lease },
        local,
    )))
}

struct DesktopSocket {
    tcp: TcpStream,
    _lease: Lease,
}

impl AsyncRead for DesktopSocket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for DesktopSocket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}
