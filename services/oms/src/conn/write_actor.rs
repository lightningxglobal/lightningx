/// Write actor pool: N tasks each driving M connections via FuturesUnordered.
///
/// Instead of one handler task per connection doing both reads and writes
/// (Option A doubled task count to 40K), we keep handler tasks read-only
/// and route all outgoing frames through a small fixed pool of write actors.
///
/// Scheduling benefit: at 20K connections, a burst of 20K order responses
/// wakes 8 write actors instead of 20K handler tasks — 2500× fewer scheduler
/// round-trips for the write path.
use lightning_transport::tracer::{ExchangeTracer, MS_WS_RESPONSE_SENT};
use fastwebsockets::{Frame, OpCode, Payload, WebSocketWrite};
use futures::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncWrite, AsyncWriteExt, WriteHalf};
use tokio::sync::mpsc;

pub type WsWrite = WebSocketWrite<WriteHalf<TokioIo<Upgraded>>>;
type RawWsWrite = WriteHalf<TokioIo<Upgraded>>;
type PersonalFrame = (Vec<u8>, u64);
const MAX_BATCH_BYTES: usize = 64 * 1024;

enum ConnectionWriter {
    Framed(WsWrite),
    Batch(RawWsWrite, usize),
}

pub(crate) fn ws_write_batch_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("WS_WRITE_BATCH")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|limit| (1..=64).contains(limit))
            .unwrap_or(1)
    })
}

/// Control frame sent from the handler task to the write actor.
/// Kept separate from the text channel so control frames can't be
/// blocked by a full text queue.
pub enum WsCtrl {
    /// Pong in response to a client-initiated Ping.
    Pong(Vec<u8>),
    /// Server-initiated heartbeat Ping (handler sends this periodically).
    Ping,
}

fn write_actor_count() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("WRITE_ACTORS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8)
    })
}

struct NewConn {
    ws_write: ConnectionWriter,
    // (payload, order_id): order_id != 0 triggers MS_WS_RESPONSE_SENT beacon record.
    // Market data pushes and non-order responses use order_id = 0.
    text_rx: mpsc::Receiver<(Vec<u8>, u64)>,
    ctrl_rx: mpsc::Receiver<WsCtrl>,
    tracer: Option<Arc<ExchangeTracer>>,
}

async fn write_conn_loop(
    mut ws: WsWrite,
    mut text_rx: mpsc::Receiver<(Vec<u8>, u64)>,
    mut ctrl_rx: mpsc::Receiver<WsCtrl>,
    tracer: Option<Arc<ExchangeTracer>>,
) {
    loop {
        tokio::select! {
            biased;
            ctrl = ctrl_rx.recv() => {
                match ctrl {
                    Some(WsCtrl::Pong(p)) => {
                        if ws.write_frame(Frame::pong(Payload::Owned(p))).await.is_err() {
                            break;
                        }
                    }
                    Some(WsCtrl::Ping) => {
                        let frame = Frame::new(true, OpCode::Ping, None, Payload::Owned(vec![]));
                        if ws.write_frame(frame).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            msg = text_rx.recv() => {
                match msg {
                    Some((bytes, order_id)) => {
                        if ws.write_frame(Frame::binary(Payload::Owned(bytes))).await.is_err() {
                            break;
                        }
                        // OUT milestone: write_frame() returned — response is in the kernel
                        // send buffer. order_id=0 means no tracing (market data / auth etc.).
                        if order_id != 0 {
                            if let Some(ref t) = tracer {
                                t.record(MS_WS_RESPONSE_SENT, order_id);
                            }
                        }
                    }
                    None => break,
                }
            }
        }
    }
}

fn trace_sent_frames(tracer: Option<&ExchangeTracer>, frames: &[PersonalFrame]) {
    if let Some(tracer) = tracer {
        for (_, order_id) in frames {
            if *order_id != 0 {
                tracer.record(MS_WS_RESPONSE_SENT, *order_id);
            }
        }
    }
}

async fn write_ready_frames(
    stream: &mut (impl AsyncWrite + Unpin),
    frames: &[PersonalFrame],
    buffer: &mut Vec<u8>,
    tracer: Option<&ExchangeTracer>,
) -> std::io::Result<()> {
    buffer.clear();
    let mut first = 0;
    for (index, (bytes, _)) in frames.iter().enumerate() {
        let mut header = [0; 10];
        let mut frame = Frame::binary(Payload::Borrowed(bytes));
        let header_len = frame.fmt_head(&mut header);
        let frame_len = header_len + bytes.len();
        if !buffer.is_empty() && buffer.len() + frame_len > MAX_BATCH_BYTES {
            stream.write_all(buffer).await?;
            trace_sent_frames(tracer, &frames[first..index]);
            buffer.clear();
            first = index;
        }
        if frame_len > MAX_BATCH_BYTES {
            stream.write_all(&header[..header_len]).await?;
            stream.write_all(bytes).await?;
            trace_sent_frames(tracer, &frames[index..=index]);
            first = index + 1;
        } else {
            let needed = buffer.len() + frame_len;
            if needed > buffer.capacity() {
                buffer.reserve_exact(needed.next_power_of_two().max(256) - buffer.len());
            }
            buffer.extend_from_slice(&header[..header_len]);
            buffer.extend_from_slice(bytes);
        }
    }
    if !buffer.is_empty() {
        stream.write_all(buffer).await?;
        trace_sent_frames(tracer, &frames[first..]);
    }
    Ok(())
}

async fn write_batched_conn(
    mut stream: impl AsyncWrite + Unpin,
    mut personal_rx: mpsc::Receiver<PersonalFrame>,
    mut ctrl_rx: mpsc::Receiver<WsCtrl>,
    tracer: Option<Arc<ExchangeTracer>>,
    limit: usize,
) {
    let mut frames = Vec::new();
    let mut buffer = Vec::new();
    let mut control_buffer = Vec::new();
    loop {
        tokio::select! {
            biased;
            ctrl = ctrl_rx.recv() => {
                let mut frame = match ctrl {
                    Some(WsCtrl::Pong(payload)) => Frame::pong(Payload::Owned(payload)),
                    Some(WsCtrl::Ping) => Frame::new(true, OpCode::Ping, None, Payload::Borrowed(&[])),
                    None => break,
                };
                if stream.write_all(frame.write(&mut control_buffer)).await.is_err() {
                    break;
                }
            }
            count = personal_rx.recv_many(&mut frames, limit) => {
                // recv_many returns after reading the frames already queued.
                if count == 0
                    || write_ready_frames(&mut stream, &frames, &mut buffer, tracer.as_deref())
                        .await
                        .is_err()
                {
                    break;
                }
                frames.clear();
            }
        }
    }
}

async fn write_actor_loop(mut conn_rx: mpsc::Receiver<NewConn>) {
    let mut pending: FuturesUnordered<BoxFuture<'static, ()>> = FuturesUnordered::new();
    loop {
        tokio::select! {
            msg = conn_rx.recv() => {
                match msg {
                    Some(c) => match c.ws_write {
                        ConnectionWriter::Framed(ws) => pending.push(Box::pin(write_conn_loop(
                            ws, c.text_rx, c.ctrl_rx, c.tracer,
                        ))),
                        ConnectionWriter::Batch(stream, limit) => pending.push(Box::pin(
                            write_batched_conn(stream, c.text_rx, c.ctrl_rx, c.tracer, limit),
                        )),
                    },
                    None => break,
                }
            }
            Some(_) = pending.next(), if !pending.is_empty() => {}
        }
    }
    while pending.next().await.is_some() {}
}

pub struct WriteActorPool {
    senders: Vec<mpsc::Sender<NewConn>>,
    next: AtomicUsize,
}

impl WriteActorPool {
    pub fn new() -> Self {
        let n = write_actor_count();
        let mut senders = Vec::with_capacity(n);
        for _ in 0..n {
            let (tx, rx) = mpsc::channel::<NewConn>(1024);
            tokio::spawn(write_actor_loop(rx));
            senders.push(tx);
        }
        Self {
            senders,
            next: AtomicUsize::new(0),
        }
    }

    /// Register a new connection's write half. Returns `(text_tx, ctrl_tx)`.
    ///
    /// `text_tx` — store in `user_tx` registry; used by spin thread and
    ///   `handle_client_message` for all outgoing text frames.
    /// `ctrl_tx` — kept by the handler task; capacity=4; used to forward
    ///   `WsCtrl::Pong` when client pings, and to send `WsCtrl::Ping` for
    ///   the server heartbeat.
    ///
    /// Returns `None` if the actor's registration channel is unexpectedly full
    /// (capacity 1024 — should never occur under normal connection rates).
    pub fn register(
        &self,
        ws_write: WsWrite,
        text_cap: usize,
        tracer: Option<Arc<ExchangeTracer>>,
    ) -> Option<(mpsc::Sender<PersonalFrame>, mpsc::Sender<WsCtrl>)> {
        self.register_writer(ConnectionWriter::Framed(ws_write), text_cap, tracer)
    }

    pub(crate) fn register_batched(
        &self,
        stream: RawWsWrite,
        limit: usize,
        text_cap: usize,
        tracer: Option<Arc<ExchangeTracer>>,
    ) -> Option<(mpsc::Sender<PersonalFrame>, mpsc::Sender<WsCtrl>)> {
        self.register_writer(ConnectionWriter::Batch(stream, limit), text_cap, tracer)
    }

    fn register_writer(
        &self,
        ws_write: ConnectionWriter,
        text_cap: usize,
        tracer: Option<Arc<ExchangeTracer>>,
    ) -> Option<(mpsc::Sender<PersonalFrame>, mpsc::Sender<WsCtrl>)> {
        let (text_tx, text_rx) = mpsc::channel::<PersonalFrame>(text_cap);
        let (ctrl_tx, ctrl_rx) = mpsc::channel::<WsCtrl>(4);
        let n = self.next.fetch_add(1, Ordering::Relaxed) % self.senders.len();
        self.senders[n]
            .try_send(NewConn {
                ws_write,
                text_rx,
                ctrl_rx,
                tracer,
            })
            .ok()?;
        Some((text_tx, ctrl_tx))
    }
}

impl Default for WriteActorPool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastwebsockets::{Role, WebSocket};

    #[tokio::test]
    async fn ready_batch_preserves_wire_order_and_large_frame_boundaries() {
        let frames = vec![
            (vec![1; 3], 1),
            (vec![2; 128], 2),
            (vec![3; 70_000], 3),
            (vec![4], 4),
        ];
        let (mut server, client) = tokio::io::duplex(31);
        let expected = frames.clone();
        let writer = async {
            let mut buffer = Vec::new();
            write_ready_frames(&mut server, &frames, &mut buffer, None)
                .await
                .unwrap();
            assert!(buffer.capacity() <= MAX_BATCH_BYTES);
        };
        let reader = async {
            let mut client = WebSocket::after_handshake(client, Role::Client);
            for (payload, _) in expected {
                let actual = client.read_frame().await.unwrap();
                assert_eq!(actual.opcode, OpCode::Binary);
                assert!(actual.fin);
                assert_eq!(&actual.payload[..], payload);
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(writer, reader);
        })
        .await
        .expect("short writes must not stall the batch");
    }

    #[tokio::test]
    async fn batched_writer_prioritizes_control_and_flushes_one_ready_frame() {
        let (wire_out, wire_in) = tokio::io::duplex(16);
        let (personal_tx, personal_rx) = mpsc::channel(4);
        let (ctrl_tx, ctrl_rx) = mpsc::channel(4);
        personal_tx.try_send((vec![7], 1)).unwrap();
        ctrl_tx.try_send(WsCtrl::Ping).ok().unwrap();

        let writer = write_batched_conn(wire_out, personal_rx, ctrl_rx, None, 16);
        let reader = async move {
            let mut socket = WebSocket::after_handshake(wire_in, Role::Client);
            socket.set_auto_pong(false);
            assert_eq!(socket.read_frame().await.unwrap().opcode, OpCode::Ping);
            let data = socket.read_frame().await.unwrap();
            assert_eq!(data.opcode, OpCode::Binary);
            assert_eq!(&data.payload[..], &[7]);
            drop(ctrl_tx);
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(writer, reader);
        })
        .await
        .expect("a partially filled batch must not delay a ready frame");
    }
}
