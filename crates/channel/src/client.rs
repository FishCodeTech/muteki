use crate::codec::{read_frame, read_preface, write_frame, write_preface};
use crate::error::{ChannelError, RESET_CANCELLED, RESET_INTERNAL_ERROR};
use crate::mux::{
    effective_max_frame, make_ping_nonce, pump_outgoing_body, read_next_frame,
    send_initial_hello_error_check, spawn_ping_responder, spawn_writer_task,
    validate_window_defaults, ChannelBody, ChannelDuplex, ChannelRequest, ChannelResponse,
    ChannelStats, ConnRecvWindow, ControlQueue, HelloInfo, MuxIncomingItem, MuxWriter,
    RecvWindowTracker, SendFlowControl, StatsCounters, WriterTaskParams,
    WRITER_DATA_QUEUE_CAPACITY,
};
use crate::wire::{
    headers_content_type, is_compressible_content_type, EncodeOptions, Frame, FrameBody,
    GoAwayPayload, HelloPayload, OpKind, OpenReqPayload, CAP_HDR_DICT, CAP_ZSTD,
    DEFAULT_CHUNK_SIZE, DEFAULT_CONN_WINDOW, DEFAULT_MAX_FRAME_SIZE, DEFAULT_STREAM_WINDOW,
    FLAG_ERROR, FLAG_FIN,
};
use crate::ByteStream;
use bytes::Bytes;
use http::{HeaderMap, Method};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub transport_name: String,
    pub enable_zstd: bool,
    pub enable_hdr_dict: bool,
    pub max_frame_size: u32,
    pub initial_stream_window: u32,
    pub initial_conn_window: u32,
    pub auth_token: Option<String>,
    pub desktop_control_token: Option<String>,
    pub peer_label: String,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            transport_name: "unknown".into(),
            enable_zstd: true,
            enable_hdr_dict: true,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            initial_stream_window: DEFAULT_STREAM_WINDOW,
            initial_conn_window: DEFAULT_CONN_WINDOW,
            auth_token: None,
            desktop_control_token: None,
            peer_label: "muteki-client".into(),
        }
    }
}

struct BodyStreamSink {
    tx: mpsc::UnboundedSender<Result<Bytes, ChannelError>>,
    tracker: Arc<RecvWindowTracker>,
}

struct DuplexStreamSink {
    tx: mpsc::UnboundedSender<Result<MuxIncomingItem, ChannelError>>,
    tracker: Arc<RecvWindowTracker>,
}

enum PendingOp {
    Rpc(oneshot::Sender<Result<ChannelResponse, ChannelError>>),
    Duplex(oneshot::Sender<Result<ChannelDuplex, ChannelError>>),
}

type PendingPingEntry = (Instant, oneshot::Sender<Result<Duration, ChannelError>>);

struct ClientMuxState {
    pending: HashMap<u32, PendingOp>,
    active_bodies: HashMap<u32, BodyStreamSink>,
    active_duplexes: HashMap<u32, DuplexStreamSink>,
    pending_pings: HashMap<[u8; 8], PendingPingEntry>,
}

impl ClientMuxState {
    fn new() -> Self {
        Self {
            pending: HashMap::new(),
            active_bodies: HashMap::new(),
            active_duplexes: HashMap::new(),
            pending_pings: HashMap::new(),
        }
    }

    fn fail_all(&mut self, err_msg: &str) {
        for (_, op) in self.pending.drain() {
            match op {
                PendingOp::Rpc(tx) => {
                    let _ = tx.send(Err(ChannelError::Closed));
                }
                PendingOp::Duplex(tx) => {
                    let _ = tx.send(Err(ChannelError::Closed));
                }
            }
        }
        for (_, sink) in self.active_bodies.drain() {
            sink.tracker.release_unconsumed();
            let _ = sink.tx.send(Err(ChannelError::Reset {
                code: RESET_INTERNAL_ERROR,
                message: err_msg.to_owned(),
            }));
        }
        for (_, sink) in self.active_duplexes.drain() {
            sink.tracker.release_unconsumed();
            let _ = sink.tx.send(Err(ChannelError::Reset {
                code: RESET_INTERNAL_ERROR,
                message: err_msg.to_owned(),
            }));
        }
        for (_, (_, tx)) in self.pending_pings.drain() {
            let _ = tx.send(Err(ChannelError::Closed));
        }
    }
}

struct ClientInner {
    next_stream_id: AtomicU32,
    writer: MuxWriter,
    flow: Arc<SendFlowControl>,
    mux_state: Arc<Mutex<ClientMuxState>>,
    stats: Arc<StatsCounters>,
    peer_hello: HelloInfo,
    max_frame_size: u32,
    closed: Arc<AtomicBool>,
    reader_abort: tokio::task::AbortHandle,
}

impl ClientInner {
    fn shutdown_sync(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let last_stream_id = self
                .next_stream_id
                .load(Ordering::Relaxed)
                .saturating_sub(2);
            self.writer.send_goaway(GoAwayPayload {
                last_stream_id,
                code: 0,
                reason: "client closed".into(),
            });
            self.writer.shutdown();
            self.reader_abort.abort();
            let mut guard = self
                .mux_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.fail_all("client closed");
            self.stats.active_streams.store(0, Ordering::Relaxed);
        }
    }
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        self.shutdown_sync();
    }
}

struct PingGuard<'a> {
    mux_state: &'a Mutex<ClientMuxState>,
    nonce: [u8; 8],
    armed: bool,
}

impl Drop for PingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut guard = self.mux_state.lock().unwrap_or_else(|e| e.into_inner());
            guard.pending_pings.remove(&self.nonce);
        }
    }
}

struct PendingStreamGuard<'a> {
    client: &'a Client,
    stream_id: u32,
    armed: bool,
    sent_open: bool,
    body_pump: Option<tokio::task::AbortHandle>,
}

impl Drop for PendingStreamGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            if let Some(abort) = self.body_pump.take() {
                abort.abort();
            }
            let removed = self.client.cleanup_pending(self.stream_id);
            if self.sent_open && removed {
                self.client.inner.writer.send_reset(
                    self.stream_id,
                    RESET_CANCELLED,
                    "request cancelled".into(),
                );
            }
        }
    }
}

#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

impl Client {
    pub async fn connect<S: ByteStream>(
        stream: S,
        config: ClientConfig,
    ) -> Result<Self, ChannelError> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let local_caps = (if config.enable_zstd { CAP_ZSTD } else { 0 })
            | (if config.enable_hdr_dict { CAP_HDR_DICT } else { 0 });

        let (_, peer_caps) = tokio::try_join!(
            write_preface(&mut writer, local_caps),
            read_preface(&mut reader)
        )?;
        let negotiated = local_caps & peer_caps;

        let local_hello = Frame {
            stream_id: 0,
            flags: 0,
            body: FrameBody::Hello(HelloPayload {
                negotiated_flags: negotiated,
                max_frame_size: config.max_frame_size,
                initial_stream_window: config.initial_stream_window,
                initial_conn_window: config.initial_conn_window,
                auth_token: config.auth_token.clone(),
                desktop_control_token: config.desktop_control_token.clone(),
                peer_label: config.peer_label.clone(),
            }),
        };

        let (_, peer_frame_opt) = tokio::try_join!(
            write_frame(
                &mut writer,
                &local_hello,
                EncodeOptions {
                    use_zstd: false,
                    use_hdr_dict: false,
                    compressible: false,
                    max_frame_size: DEFAULT_MAX_FRAME_SIZE,
                }
            ),
            read_frame(&mut reader, DEFAULT_MAX_FRAME_SIZE)
        )?;

        let (peer_frame, _, _) = peer_frame_opt
            .ok_or_else(|| ChannelError::Protocol("eof waiting for server Hello".into()))?;
        let FrameBody::Hello(server_hello) = peer_frame.body else {
            return Err(ChannelError::Protocol("expected Hello from server".into()));
        };
        let peer_hello = send_initial_hello_error_check(&server_hello)?;

        let effective_caps = negotiated & peer_hello.negotiated_flags;
        let use_zstd = (effective_caps & CAP_ZSTD) != 0;
        let use_hdr_dict = (effective_caps & CAP_HDR_DICT) != 0;
        let max_frame_size = effective_max_frame(config.max_frame_size, peer_hello.max_frame_size);
        let (peer_stream_win, peer_conn_win) = validate_window_defaults(
            peer_hello.initial_stream_window,
            peer_hello.initial_conn_window,
        );
        let (local_stream_win, local_conn_win) =
            validate_window_defaults(config.initial_stream_window, config.initial_conn_window);

        let closed = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(StatsCounters::new(config.transport_name));
        let flow = Arc::new(SendFlowControl::new(peer_conn_win));
        let (data_tx, data_rx) = mpsc::channel(WRITER_DATA_QUEUE_CAPACITY);
        let control = ControlQueue::new();
        let mux_writer = MuxWriter::new(data_tx, control.clone(), flow.clone(), closed.clone());

        spawn_writer_task(
            writer,
            data_rx,
            control,
            WriterTaskParams {
                use_zstd,
                use_hdr_dict,
                max_frame_size,
                stats: stats.clone(),
                flow: flow.clone(),
                closed: closed.clone(),
            },
        );

        let mux_state = Arc::new(Mutex::new(ClientMuxState::new()));
        let reader_handle = spawn_client_reader(
            reader,
            ClientReaderParams {
                writer: mux_writer.clone(),
                flow: flow.clone(),
                mux_state: mux_state.clone(),
                stats: stats.clone(),
                closed: closed.clone(),
                max_frame_size,
                local_stream_win,
                local_conn_win,
            },
        );

        let inner = Arc::new(ClientInner {
            next_stream_id: AtomicU32::new(1),
            writer: mux_writer,
            flow,
            mux_state,
            stats,
            peer_hello: HelloInfo {
                initial_stream_window: peer_stream_win,
                initial_conn_window: peer_conn_win,
                ..peer_hello
            },
            max_frame_size,
            closed,
            reader_abort: reader_handle.abort_handle(),
        });

        Ok(Self { inner })
    }

    pub fn peer_hello(&self) -> &HelloInfo {
        &self.inner.peer_hello
    }

    pub fn stats(&self) -> ChannelStats {
        self.inner.stats.snapshot()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub async fn close(&self) {
        self.inner.shutdown_sync();
    }

    pub async fn update_auth(&self, token: Option<String>) -> Result<(), ChannelError> {
        if self.is_closed() {
            return Err(ChannelError::Closed);
        }
        self.inner
            .writer
            .send_frame(
                Frame {
                    stream_id: 0,
                    flags: 0,
                    body: FrameBody::AuthUpdate(token),
                },
                false,
            )
            .await
    }

    pub async fn ping(&self) -> Result<Duration, ChannelError> {
        if self.is_closed() {
            return Err(ChannelError::Closed);
        }
        let nonce = make_ping_nonce();
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .inner
                .mux_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.pending_pings.insert(nonce, (Instant::now(), tx));
        }
        let mut ping_guard = PingGuard {
            mux_state: &self.inner.mux_state,
            nonce,
            armed: true,
        };
        self.inner
            .writer
            .send_frame(
                Frame {
                    stream_id: 0,
                    flags: 0,
                    body: FrameBody::Ping(nonce),
                },
                false,
            )
            .await?;
        let res = rx.await.map_err(|_| ChannelError::Closed)?;
        ping_guard.armed = false;
        res
    }

    pub async fn request(&self, req: ChannelRequest) -> Result<ChannelResponse, ChannelError> {
        if self.is_closed() {
            return Err(ChannelError::Closed);
        }
        let stream_id = self.inner.next_stream_id.fetch_add(2, Ordering::Relaxed);
        if stream_id == 0 || stream_id.is_multiple_of(2) {
            return Err(ChannelError::Protocol("client stream id exhausted".into()));
        }

        let mut pending_guard = PendingStreamGuard {
            client: self,
            stream_id,
            armed: true,
            sent_open: false,
            body_pump: None,
        };
        let (tx, rx) = oneshot::channel();
        self.inner
            .flow
            .register_stream(stream_id, self.inner.peer_hello.initial_stream_window);
        {
            let mut guard = self
                .inner
                .mux_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.pending.insert(stream_id, PendingOp::Rpc(tx));
        }
        self.inner
            .stats
            .active_streams
            .fetch_add(1, Ordering::Relaxed);

        let compressible = is_compressible_content_type(headers_content_type(&req.headers));
        let inline_limit = (self.inner.max_frame_size as usize).min(DEFAULT_CHUNK_SIZE);
        let mut req_body = req.body;

        if let Some(body_bytes) = req_body.take_bytes_if_buffered() {
            if body_bytes.len() <= inline_limit {
                let frame = Frame {
                    stream_id,
                    flags: FLAG_FIN,
                    body: FrameBody::OpenReq(OpenReqPayload {
                        op_kind: req.op_kind,
                        method: req.method,
                        path_and_query: req.path_and_query,
                        headers: req.headers,
                        body: body_bytes,
                    }),
                };
                self.inner.writer.send_frame(frame, compressible).await?;
                pending_guard.sent_open = true;
            } else {
                let frame = Frame {
                    stream_id,
                    flags: 0,
                    body: FrameBody::OpenReq(OpenReqPayload {
                        op_kind: req.op_kind,
                        method: req.method,
                        path_and_query: req.path_and_query,
                        headers: req.headers,
                        body: Bytes::new(),
                    }),
                };
                self.inner.writer.send_frame(frame, false).await?;
                pending_guard.sent_open = true;
                let writer = self.inner.writer.clone();
                let max_frame = self.inner.max_frame_size as usize;
                let pump = tokio::spawn(async move {
                    let _ = writer
                        .send_data_chunked(
                            stream_id,
                            body_bytes,
                            0,
                            true,
                            compressible,
                            max_frame,
                        )
                        .await;
                });
                pending_guard.body_pump = Some(pump.abort_handle());
            }
        } else {
            let frame = Frame {
                stream_id,
                flags: 0,
                body: FrameBody::OpenReq(OpenReqPayload {
                    op_kind: req.op_kind,
                    method: req.method,
                    path_and_query: req.path_and_query,
                    headers: req.headers,
                    body: Bytes::new(),
                }),
            };
            self.inner.writer.send_frame(frame, false).await?;
            pending_guard.sent_open = true;
            let writer = self.inner.writer.clone();
            let max_frame = self.inner.max_frame_size as usize;
            let pump = tokio::spawn(async move {
                pump_outgoing_body(
                    stream_id,
                    req_body,
                    writer,
                    compressible,
                    max_frame,
                )
                .await;
            });
            pending_guard.body_pump = Some(pump.abort_handle());
        }

        match rx.await {
            Ok(Ok(res)) => {
                pending_guard.armed = false;
                Ok(res)
            }
            Ok(Err(err)) => Err(err),
            Err(_) => Err(ChannelError::Closed),
        }
    }

    pub async fn open_duplex(
        &self,
        path_and_query: impl Into<String>,
        headers: HeaderMap,
    ) -> Result<ChannelDuplex, ChannelError> {
        if self.is_closed() {
            return Err(ChannelError::Closed);
        }
        let stream_id = self.inner.next_stream_id.fetch_add(2, Ordering::Relaxed);
        let mut pending_guard = PendingStreamGuard {
            client: self,
            stream_id,
            armed: true,
            sent_open: false,
            body_pump: None,
        };
        let (tx, rx) = oneshot::channel();
        self.inner
            .flow
            .register_stream(stream_id, self.inner.peer_hello.initial_stream_window);
        {
            let mut guard = self
                .inner
                .mux_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.pending.insert(stream_id, PendingOp::Duplex(tx));
        }
        self.inner
            .stats
            .active_streams
            .fetch_add(1, Ordering::Relaxed);

        let frame = Frame {
            stream_id,
            flags: 0,
            body: FrameBody::OpenReq(OpenReqPayload {
                op_kind: OpKind::DuplexStream,
                method: Method::GET,
                path_and_query: path_and_query.into(),
                headers,
                body: Bytes::new(),
            }),
        };
        self.inner.writer.send_frame(frame, false).await?;
        pending_guard.sent_open = true;

        match rx.await {
            Ok(Ok(duplex)) => {
                pending_guard.armed = false;
                Ok(duplex)
            }
            Ok(Err(err)) => Err(err),
            Err(_) => Err(ChannelError::Closed),
        }
    }

    fn cleanup_pending(&self, stream_id: u32) -> bool {
        let mut guard = self
            .inner
            .mux_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let removed_pending = guard.pending.remove(&stream_id).is_some();
        let removed_body = guard.active_bodies.remove(&stream_id);
        let removed_duplex = guard.active_duplexes.remove(&stream_id);
        drop(guard);
        if let Some(sink) = &removed_body {
            sink.tracker.release_unconsumed();
        }
        if let Some(sink) = &removed_duplex {
            sink.tracker.release_unconsumed();
        }
        let removed = removed_pending || removed_body.is_some() || removed_duplex.is_some();
        if removed {
            self.inner
                .stats
                .active_streams
                .fetch_sub(1, Ordering::Relaxed);
        }
        self.inner.flow.remove_stream(stream_id);
        removed
    }
}

struct ClientReaderParams {
    writer: MuxWriter,
    flow: Arc<SendFlowControl>,
    mux_state: Arc<Mutex<ClientMuxState>>,
    stats: Arc<StatsCounters>,
    closed: Arc<AtomicBool>,
    max_frame_size: u32,
    local_stream_win: u32,
    local_conn_win: u32,
}

fn spawn_client_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    params: ClientReaderParams,
) -> tokio::task::JoinHandle<()> {
    let ClientReaderParams {
        writer,
        flow,
        mux_state,
        stats,
        closed,
        max_frame_size,
        local_stream_win,
        local_conn_win,
    } = params;
    tokio::spawn(async move {
        let conn_window = Arc::new(ConnRecvWindow::new(local_conn_win));

        loop {
            let next = read_next_frame(&mut reader, max_frame_size, &stats).await;
            let frame = match next {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(_) => break,
            };

            let stream_id = frame.stream_id;
            let flags = frame.flags;
            match frame.body {
                FrameBody::Ping(nonce) => {
                    spawn_ping_responder(&writer, nonce);
                }
                FrameBody::Pong(nonce) => {
                    let entry = {
                        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.pending_pings.remove(&nonce)
                    };
                    if let Some((started, tx)) = entry {
                        let rtt = started.elapsed();
                        stats
                            .last_rtt_ms
                            .store(rtt.as_millis() as u64, Ordering::Relaxed);
                        let _ = tx.send(Ok(rtt));
                    }
                }
                FrameBody::WindowUpdate(delta) => {
                    flow.add_window(stream_id, delta);
                }
                FrameBody::GoAway(GoAwayPayload {
                    last_stream_id,
                    code,
                    reason,
                }) => {
                    let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                    for (_, op) in guard.pending.drain() {
                        let err = ChannelError::GoAway {
                            last_stream_id,
                            code,
                            reason: reason.clone(),
                        };
                        match op {
                            PendingOp::Rpc(tx) => {
                                let _ = tx.send(Err(err));
                            }
                            PendingOp::Duplex(tx) => {
                                let _ = tx.send(Err(err));
                            }
                        }
                    }
                    guard.fail_all(&reason);
                    stats.active_streams.store(0, Ordering::Relaxed);
                    break;
                }
                FrameBody::OpenRes(res) => {
                    let pending_op = {
                        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.pending.remove(&stream_id)
                    };
                    let Some(op) = pending_op else {
                        if (flags & FLAG_FIN) == 0 {
                            writer.send_reset(
                                stream_id,
                                RESET_CANCELLED,
                                "orphan stream".into(),
                            );
                        }
                        continue;
                    };
                    match op {
                        PendingOp::Rpc(tx) => {
                            if (flags & FLAG_FIN) != 0 {
                                flow.remove_stream(stream_id);
                                stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                let resp =
                                    ChannelResponse::bytes(res.status, res.headers, res.body);
                                let _ = tx.send(Ok(resp));
                            } else {
                                let (body_tx, body_rx) = mpsc::unbounded_channel();
                                let tracker = Arc::new(RecvWindowTracker::new(
                                    stream_id,
                                    local_stream_win,
                                    conn_window.clone(),
                                    writer.clone(),
                                ));
                                {
                                    let mut guard =
                                        mux_state.lock().unwrap_or_else(|e| e.into_inner());
                                    guard.active_bodies.insert(
                                        stream_id,
                                        BodyStreamSink {
                                            tx: body_tx,
                                            tracker: tracker.clone(),
                                        },
                                    );
                                }
                                let mux_state_finish = mux_state.clone();
                                let stats_finish = stats.clone();
                                let flow_finish = flow.clone();
                                let on_finish: Arc<dyn Fn() + Send + Sync> =
                                    Arc::new(move || {
                                        let removed = {
                                            let mut guard = mux_state_finish
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            guard.active_bodies.remove(&stream_id).is_some()
                                        };
                                        if removed {
                                            stats_finish
                                                .active_streams
                                                .fetch_sub(1, Ordering::Relaxed);
                                        }
                                        flow_finish.remove_stream(stream_id);
                                    });
                                let initial = if res.body.is_empty() {
                                    None
                                } else {
                                    Some(res.body)
                                };
                                let resp = ChannelResponse {
                                    status: res.status,
                                    headers: res.headers,
                                    body: ChannelBody::from_mux(
                                        initial,
                                        body_rx,
                                        stream_id,
                                        writer.clone(),
                                        tracker,
                                        Some(on_finish),
                                    ),
                                };
                                let _ = tx.send(Ok(resp));
                            }
                        }
                        PendingOp::Duplex(tx) => {
                            if (flags & FLAG_ERROR) != 0 || !res.status.is_success() {
                                flow.remove_stream(stream_id);
                                stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                let msg = if res.body.is_empty() {
                                    format!("duplex rejected with status {}", res.status.as_u16())
                                } else {
                                    String::from_utf8_lossy(&res.body).into_owned()
                                };
                                let _ = tx.send(Err(ChannelError::Reset {
                                    code: res.status.as_u16(),
                                    message: msg,
                                }));
                            } else {
                                let (d_tx, d_rx) = mpsc::unbounded_channel();
                                let tracker = Arc::new(RecvWindowTracker::new(
                                    stream_id,
                                    local_stream_win,
                                    conn_window.clone(),
                                    writer.clone(),
                                ));
                                {
                                    let mut guard =
                                        mux_state.lock().unwrap_or_else(|e| e.into_inner());
                                    guard.active_duplexes.insert(
                                        stream_id,
                                        DuplexStreamSink {
                                            tx: d_tx,
                                            tracker: tracker.clone(),
                                        },
                                    );
                                }
                                let mux_state_finish = mux_state.clone();
                                let stats_finish = stats.clone();
                                let flow_finish = flow.clone();
                                let on_finish: Arc<dyn Fn() + Send + Sync> =
                                    Arc::new(move || {
                                        let removed = {
                                            let mut guard = mux_state_finish
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            guard.active_duplexes.remove(&stream_id).is_some()
                                        };
                                        if removed {
                                            stats_finish
                                                .active_streams
                                                .fetch_sub(1, Ordering::Relaxed);
                                        }
                                        flow_finish.remove_stream(stream_id);
                                    });
                                let duplex = ChannelDuplex::new(
                                    stream_id,
                                    writer.clone(),
                                    d_rx,
                                    tracker,
                                    max_frame_size as usize,
                                    Some(on_finish),
                                );
                                let _ = tx.send(Ok(duplex));
                            }
                        }
                    }
                }
                FrameBody::Data(data) => {
                    enum Target {
                        Body(mpsc::UnboundedSender<Result<Bytes, ChannelError>>, Arc<RecvWindowTracker>),
                        Duplex(mpsc::UnboundedSender<Result<MuxIncomingItem, ChannelError>>, Arc<RecvWindowTracker>),
                        None,
                    }
                    let is_fin = (flags & FLAG_FIN) != 0;
                    let target = {
                        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(sink) = guard.active_bodies.get(&stream_id) {
                            let tx = sink.tx.clone();
                            let tracker = sink.tracker.clone();
                            if is_fin {
                                guard.active_bodies.remove(&stream_id);
                                stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                flow.remove_stream(stream_id);
                            }
                            Target::Body(tx, tracker)
                        } else if let Some(sink) = guard.active_duplexes.get(&stream_id) {
                            let tx = sink.tx.clone();
                            let tracker = sink.tracker.clone();
                            if is_fin {
                                guard.active_duplexes.remove(&stream_id);
                                stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                flow.remove_stream(stream_id);
                            }
                            Target::Duplex(tx, tracker)
                        } else {
                            Target::None
                        }
                    };
                    match target {
                        Target::Body(tx, tracker) => {
                            let accept = if let Ok(len) = u32::try_from(data.len()) {
                                match tracker.on_receive(len) {
                                    Ok(active) => active,
                                    Err(err) => {
                                        let _ = tx.send(Err(err));
                                        tracker.release_unconsumed();
                                        let removed = {
                                            let mut guard = mux_state
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            guard.active_bodies.remove(&stream_id).is_some()
                                        };
                                        if removed {
                                            stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                            flow.remove_stream(stream_id);
                                        }
                                        writer.send_reset(
                                            stream_id,
                                            crate::error::RESET_FLOW_CONTROL_ERROR,
                                            "flow control exceeded".into(),
                                        );
                                        continue;
                                    }
                                }
                            } else {
                                true
                            };
                            if accept && !data.is_empty() && tx.send(Ok(data)).is_err() {
                                tracker.release_unconsumed();
                                let removed = {
                                    let mut guard =
                                        mux_state.lock().unwrap_or_else(|e| e.into_inner());
                                    guard.active_bodies.remove(&stream_id).is_some()
                                };
                                if removed {
                                    stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                    flow.remove_stream(stream_id);
                                }
                                writer.send_reset(
                                    stream_id,
                                    RESET_CANCELLED,
                                    "consumer dropped".into(),
                                );
                            }
                        }
                        Target::Duplex(tx, tracker) => {
                            let accept = if let Ok(len) = u32::try_from(data.len()) {
                                match tracker.on_receive(len) {
                                    Ok(active) => active,
                                    Err(err) => {
                                        let _ = tx.send(Err(err));
                                        tracker.release_unconsumed();
                                        let removed = {
                                            let mut guard = mux_state
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            guard.active_duplexes.remove(&stream_id).is_some()
                                        };
                                        if removed {
                                            stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                            flow.remove_stream(stream_id);
                                        }
                                        writer.send_reset(
                                            stream_id,
                                            crate::error::RESET_FLOW_CONTROL_ERROR,
                                            "flow control exceeded".into(),
                                        );
                                        continue;
                                    }
                                }
                            } else {
                                true
                            };
                            if accept && tx.send(Ok(MuxIncomingItem { data, flags })).is_err() {
                                tracker.release_unconsumed();
                                let removed = {
                                    let mut guard =
                                        mux_state.lock().unwrap_or_else(|e| e.into_inner());
                                    guard.active_duplexes.remove(&stream_id).is_some()
                                };
                                if removed {
                                    stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                    flow.remove_stream(stream_id);
                                }
                                writer.send_reset(
                                    stream_id,
                                    RESET_CANCELLED,
                                    "duplex consumer dropped".into(),
                                );
                            }
                        }
                        Target::None => {
                            if let Ok(len) = u32::try_from(data.len())
                                && len > 0
                            {
                                let _ = conn_window.on_orphan_data(len, &writer);
                            }
                        }
                    }
                }
                FrameBody::Reset(r) => {
                    let err = ChannelError::Reset {
                        code: r.code,
                        message: r.message,
                    };
                    let mut removed = false;
                    let mut pending_op = None;
                    let mut body_sink = None;
                    let mut duplex_sink = None;
                    {
                        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(op) = guard.pending.remove(&stream_id) {
                            removed = true;
                            pending_op = Some(op);
                        }
                        if let Some(sink) = guard.active_bodies.remove(&stream_id) {
                            removed = true;
                            body_sink = Some(sink);
                        }
                        if let Some(sink) = guard.active_duplexes.remove(&stream_id) {
                            removed = true;
                            duplex_sink = Some(sink);
                        }
                    }
                    if removed {
                        stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                    }
                    flow.remove_stream(stream_id);
                    if let Some(op) = pending_op {
                        match op {
                            PendingOp::Rpc(tx) => {
                                let _ = tx.send(Err(err));
                            }
                            PendingOp::Duplex(tx) => {
                                let _ = tx.send(Err(err));
                            }
                        }
                    } else if let Some(sink) = body_sink {
                        sink.tracker.release_unconsumed();
                        let _ = sink.tx.send(Err(err));
                    } else if let Some(sink) = duplex_sink {
                        sink.tracker.release_unconsumed();
                        let _ = sink.tx.send(Err(err));
                    }
                }
                FrameBody::Hello(_) | FrameBody::OpenReq(_) | FrameBody::AuthUpdate(_) => {}
            }
        }

        closed.store(true, Ordering::Release);
        writer.shutdown();
        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
        guard.fail_all("connection closed");
        stats.active_streams.store(0, Ordering::Relaxed);
    })
}
