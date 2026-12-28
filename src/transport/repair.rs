//! Optional datagram wrapper between SCTP and DTLS. Enabled per connection
//! after both desktops negotiated the same transport revision.
mod loss;

use async_trait::async_trait;
use loss::{Receiver, Sender, HEADER, MAX_PAYLOAD};
use std::{net::SocketAddr, sync::Arc, time::Instant};
use tokio::sync::{Mutex, Notify};
use util::{Conn, Error};

type Result<T> = std::result::Result<T, Error>;

pub(super) struct Repair {
    inner: Arc<dyn Conn + Send + Sync>,
    tx: Mutex<Sender>,
    rx: Mutex<Receiver>,
    tail_armed: Notify,
}

impl Repair {
    pub(super) fn new(inner: Arc<dyn Conn + Send + Sync>) -> Self {
        Self {
            inner,
            tx: Mutex::default(),
            rx: Mutex::default(),
            tail_armed: Notify::new(),
        }
    }
}

#[async_trait]
impl Conn for Repair {
    async fn send(&self, data: &[u8]) -> Result<usize> {
        if data.is_empty() || data.len() > MAX_PAYLOAD {
            return Err(Error::Other("invalid SCTP datagram size".into()));
        }
        let (wire, extra) = {
            let mut tx = self.tx.lock().await;
            let idle = tx.tail.is_none();
            let result = tx.encode(data, Instant::now());
            if idle && tx.tail.is_some() {
                self.tail_armed.notify_one();
            }
            result
        };
        self.inner.send(&wire).await?;
        if let Some(parity) = extra {
            self.inner.send(&parity).await?;
        }
        Ok(data.len())
    }

    async fn recv(&self, buf: &mut [u8]) -> Result<usize> {
        // SCTP has a single reader. Keep state across cancellation and
        // leave the transmit mutex free while waiting for the next record.
        let mut rx = self.rx.lock().await;
        let mut packet = [0u8; HEADER + MAX_PAYLOAD];
        loop {
            if let Some(data) = rx.pop() {
                let target = buf
                    .get_mut(..data.len())
                    .ok_or_else(|| Error::Other("short SCTP buffer".into()))?;
                target.copy_from_slice(&data);
                return Ok(data.len());
            }
            if let Some(request) = rx.request(Instant::now()) {
                self.inner.send(&request).await?;
                continue;
            }
            let (tail, hint) = {
                let mut tx = self.tx.lock().await;
                let hint = tx.tail_probe(Instant::now());
                (tx.tail, hint)
            };
            if let Some(hint) = hint {
                self.inner.send(&hint).await?;
            }
            let deadline = rx.deadline().into_iter().chain(tail).min();
            let size = tokio::select! {
                result = self.inner.recv(&mut packet) => result?,
                _ = self.tail_armed.notified() => continue,
                _ = async {
                    if let Some(when) = deadline {
                        tokio::time::sleep_until(when.into()).await;
                    }
                }, if deadline.is_some() => continue,
            };
            if size == 0 {
                return Ok(0);
            }
            let first_retry = rx.retransmitted == 0;
            let first_repair = rx.recovered == 0;
            if let Some(seq) = rx.receive(&packet[..size], Instant::now()) {
                let retry = self.tx.lock().await.retry(seq, Instant::now());
                if let Some(wire) = retry {
                    self.inner.send(&wire).await?;
                }
            }
            // Emit only the first successful delivery of each kind. No
            // packet data, peer identifiers, endpoints or sequence numbers.
            if first_retry && rx.retransmitted > 0 {
                log::info!(target: "directdesk::repair", "DirectDesk recovered datagram via NACK");
            }
            if first_repair && rx.recovered > 0 {
                log::info!(target: "directdesk::repair", "DirectDesk recovered datagram via FEC");
            }
        }
    }

    async fn connect(&self, addr: SocketAddr) -> Result<()> {
        self.inner.connect(addr).await
    }

    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr)> {
        let addr = self
            .remote_addr()
            .ok_or_else(|| Error::Other("missing DTLS peer".into()))?;
        Ok((self.recv(buf).await?, addr))
    }

    async fn send_to(&self, buf: &[u8], target: SocketAddr) -> Result<usize> {
        if self.remote_addr() != Some(target) {
            return Err(Error::Other("unexpected DTLS peer".into()));
        }
        self.send(buf).await
    }

    fn local_addr(&self) -> Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn remote_addr(&self) -> Option<SocketAddr> {
        self.inner.remote_addr()
    }

    async fn close(&self) -> Result<()> {
        self.inner.close().await
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}
