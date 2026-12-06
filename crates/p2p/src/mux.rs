//! Reliable ordered multi-stream multiplexing over `PeerLink Ch2` using `KCP` + `yamux`.
//!
//! Bridges `Ch2` datagrams through a `tokio::io::duplex` pipe into `yamux::Connection`,
//! giving clean `tokio::io::AsyncRead + AsyncWrite` streams with zero custom `Pin`/`Waker` glue.

use crate::wire::P2pError;
use astmora_identity::PortProtocol;
use futures_util::future::poll_fn;
use kcp::Kcp;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};

const KCP_CONV: u32 = 0x4153_5432; // "AST2"
const KCP_MTU: usize = 1200;
const DUPLEX_BUF_BYTES: usize = 4 * 1024 * 1024;
const MAX_FRAMED_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Typed header written at the start of every `Ch2` yamux stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamKind {
    Rpc,
    PortForward {
        host: String,
        proto: PortProtocol,
        port: u16,
    },
    File,
    Netcap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamHeader {
    pub stream: StreamKind,
}

/// Bidirectional reliable encrypted stream multiplexed over `PeerLink Ch2`.
pub type PeerStream = Compat<yamux::Stream>;

pub async fn write_framed_json<W, T>(writer: &mut W, value: &T) -> Result<(), P2pError>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = serde_json::to_vec(value).map_err(|e| P2pError::Codec(e.to_string()))?;
    if bytes.len() > MAX_FRAMED_JSON_BYTES {
        return Err(P2pError::Codec("framed JSON exceeds maximum size".into()));
    }
    let len_be = (bytes.len() as u32).to_be_bytes();
    writer.write_all(&len_be).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_framed_json<R, T>(reader: &mut R) -> Result<T, P2pError>
where
    R: tokio::io::AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAMED_JSON_BYTES {
        return Err(P2pError::Codec("incoming framed JSON exceeds maximum size".into()));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    serde_json::from_slice(&buf).map_err(|e| P2pError::Codec(e.to_string()))
}

struct KcpSink {
    tx: mpsc::UnboundedSender<Vec<u8>>,
}

impl Write for KcpSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "kcp tx closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Handle to open and accept multiplexed `Ch2` streams on an active `PeerLink`.
pub struct StreamMux {
    open_tx: mpsc::Sender<oneshot::Sender<Result<PeerStream, P2pError>>>,
    inbound_rx: tokio::sync::Mutex<mpsc::Receiver<(StreamHeader, PeerStream)>>,
    tasks: Vec<JoinHandle<()>>,
}

impl StreamMux {
    /// Spawns the KCP + yamux drivers for a session.
    /// `ch2_in_rx` delivers decrypted `Ch2` UDP payloads; `ch2_out_tx` sends raw KCP packets to UDP.
    pub fn spawn(
        is_initiator: bool,
        ch2_in_rx: mpsc::Receiver<Vec<u8>>,
        ch2_out_tx: mpsc::UnboundedSender<Vec<u8>>,
    ) -> Self {
        let (yamux_io, kcp_io) = tokio::io::duplex(DUPLEX_BUF_BYTES);
        let kcp_task = tokio::spawn(run_kcp_driver(kcp_io, ch2_in_rx, ch2_out_tx));

        let mode = if is_initiator {
            yamux::Mode::Client
        } else {
            yamux::Mode::Server
        };
        let mut cfg = yamux::Config::default();
        cfg.set_max_num_streams(256);
        cfg.set_max_connection_receive_window(Some(64 * 1024 * 1024));
        cfg.set_split_send_size(64 * 1024);
        let conn = yamux::Connection::new(yamux_io.compat(), cfg, mode);

        let (open_tx, open_rx) = mpsc::channel(64);
        let (inbound_tx, inbound_rx) = mpsc::channel(64);
        let yamux_task = tokio::spawn(run_yamux_driver(conn, open_rx, inbound_tx));

        Self {
            open_tx,
            inbound_rx: tokio::sync::Mutex::new(inbound_rx),
            tasks: vec![kcp_task, yamux_task],
        }
    }

    pub async fn open_stream(&self, header: StreamHeader) -> Result<PeerStream, P2pError> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.open_tx
            .send(resp_tx)
            .await
            .map_err(|_| P2pError::MuxClosed)?;
        let mut stream = resp_rx.await.map_err(|_| P2pError::MuxClosed)??;
        write_framed_json(&mut stream, &header).await?;
        Ok(stream)
    }

    pub async fn accept_stream(&self) -> Option<(StreamHeader, PeerStream)> {
        self.inbound_rx.lock().await.recv().await
    }

    pub fn abort(&self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Drop for StreamMux {
    fn drop(&mut self) {
        self.abort();
    }
}

async fn run_kcp_driver(
    kcp_io: tokio::io::DuplexStream,
    mut ch2_in_rx: mpsc::Receiver<Vec<u8>>,
    ch2_out_tx: mpsc::UnboundedSender<Vec<u8>>,
) {
    let (mut pipe_rx, mut pipe_tx) = tokio::io::split(kcp_io);
    let mut kcp = Kcp::new_stream(KCP_CONV, KcpSink { tx: ch2_out_tx });
    kcp.set_nodelay(true, 5, 2, true);
    kcp.set_wndsize(1024, 1024);
    kcp.set_rx_minrto(10);
    let _ = kcp.set_mtu(KCP_MTU);

    let start = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut read_buf = vec![0u8; 64 * 1024];
    let mut kcp_recv_buf = vec![0u8; 128 * 1024];
    let mut pipe_closed = false;

    loop {
        let can_send = !pipe_closed && kcp.wait_snd() < 768;
        tokio::select! {
            maybe_pkt = ch2_in_rx.recv() => {
                let Some(pkt) = maybe_pkt else { break; };
                let _ = kcp.input(&pkt);
                // Batch-drain queued UDP bursts before updating/flushing KCP.
                for _ in 0..64 {
                    match ch2_in_rx.try_recv() {
                        Ok(more) => { let _ = kcp.input(&more); }
                        Err(_) => break,
                    }
                }
                let now_ms = start.elapsed().as_millis() as u32;
                let _ = kcp.update(now_ms);
                if drain_kcp_to_pipe(&mut kcp, &mut kcp_recv_buf, &mut pipe_tx).await.is_err() {
                    break;
                }
                let _ = kcp.flush();
            }
            read_res = pipe_rx.read(&mut read_buf), if can_send => {
                match read_res {
                    Ok(0) => {
                        pipe_closed = true;
                        let _ = kcp.flush();
                    }
                    Ok(n) => {
                        let _ = kcp.send(&read_buf[..n]);
                        let now_ms = start.elapsed().as_millis() as u32;
                        let _ = kcp.update(now_ms);
                        let _ = kcp.flush();
                    }
                    Err(_) => break,
                }
            }
            _ = tick.tick() => {
                let now_ms = start.elapsed().as_millis() as u32;
                if kcp.update(now_ms).is_err() {
                    break;
                }
                if drain_kcp_to_pipe(&mut kcp, &mut kcp_recv_buf, &mut pipe_tx).await.is_err() {
                    break;
                }
                if pipe_closed && kcp.wait_snd() == 0 {
                    break;
                }
            }
        }
    }
}

async fn drain_kcp_to_pipe<W: Write>(
    kcp: &mut Kcp<W>,
    buf: &mut [u8],
    pipe_tx: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
) -> std::io::Result<()> {
    loop {
        match kcp.recv(buf) {
            Ok(n) if n > 0 => {
                pipe_tx.write_all(&buf[..n]).await?;
            }
            _ => break,
        }
    }
    Ok(())
}

async fn run_yamux_driver(
    mut conn: yamux::Connection<Compat<tokio::io::DuplexStream>>,
    mut open_rx: mpsc::Receiver<oneshot::Sender<Result<PeerStream, P2pError>>>,
    inbound_tx: mpsc::Sender<(StreamHeader, PeerStream)>,
) {
    let mut pending_open: Option<oneshot::Sender<Result<PeerStream, P2pError>>> = None;

    loop {
        if pending_open.is_none()
            && let Ok(req) = open_rx.try_recv()
        {
            pending_open = Some(req);
        }

        enum Step {
            Inbound(Option<Result<yamux::Stream, yamux::ConnectionError>>),
            Outbound(Result<yamux::Stream, yamux::ConnectionError>),
            NewOpenReq(Option<oneshot::Sender<Result<PeerStream, P2pError>>>),
        }

        let step = if pending_open.is_some() {
            poll_fn(|cx| {
                if let std::task::Poll::Ready(res) = conn.poll_new_outbound(cx) {
                    return std::task::Poll::Ready(Step::Outbound(res));
                }
                if let std::task::Poll::Ready(res) = conn.poll_next_inbound(cx) {
                    return std::task::Poll::Ready(Step::Inbound(res));
                }
                std::task::Poll::Pending
            })
            .await
        } else {
            tokio::select! {
                req = open_rx.recv() => Step::NewOpenReq(req),
                inbound = poll_fn(|cx| conn.poll_next_inbound(cx)) => Step::Inbound(inbound),
            }
        };

        match step {
            Step::NewOpenReq(Some(req)) => {
                pending_open = Some(req);
            }
            Step::NewOpenReq(None) => {
                // Keep driving inbound streams until underlying KCP closes.
                while let Some(Ok(stream)) = poll_fn(|cx| conn.poll_next_inbound(cx)).await {
                    spawn_inbound_header_reader(stream, inbound_tx.clone());
                }
                break;
            }
            Step::Outbound(res) => {
                if let Some(reply) = pending_open.take() {
                    match res {
                        Ok(stream) => {
                            let _ = reply.send(Ok(stream.compat()));
                        }
                        Err(_) => {
                            let _ = reply.send(Err(P2pError::MuxClosed));
                            break;
                        }
                    }
                }
            }
            Step::Inbound(Some(Ok(stream))) => {
                spawn_inbound_header_reader(stream, inbound_tx.clone());
            }
            Step::Inbound(Some(Err(_))) | Step::Inbound(None) => {
                if let Some(reply) = pending_open.take() {
                    let _ = reply.send(Err(P2pError::MuxClosed));
                }
                break;
            }
        }
    }
}

fn spawn_inbound_header_reader(
    stream: yamux::Stream,
    inbound_tx: mpsc::Sender<(StreamHeader, PeerStream)>,
) {
    tokio::spawn(async move {
        let mut compat = stream.compat();
        if let Ok(header) = read_framed_json::<_, StreamHeader>(&mut compat).await {
            let _ = inbound_tx.send((header, compat)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_kind_netcap_roundtrip_preserves_tag() {
        let hdr = StreamHeader {
            stream: StreamKind::Netcap,
        };
        let encoded = serde_json::to_string(&hdr).unwrap();
        assert_eq!(encoded, r#"{"stream":{"kind":"netcap"}}"#);
        let decoded: StreamHeader = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, hdr);
    }
}
