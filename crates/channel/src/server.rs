use crate::codec::{read_frame, read_preface, write_frame, write_preface};
use crate::error::{
    ChannelError, RESET_CANCELLED, RESET_FLOW_CONTROL_ERROR, RESET_INTERNAL_ERROR,
    RESET_PROTOCOL_ERROR, RESET_REFUSED_STREAM,
};
use crate::mux::{
    effective_max_frame, pump_outgoing_body, read_next_frame, send_initial_hello_error_check,
    spawn_ping_responder, spawn_writer_task, validate_window_defaults, ChannelBody,
    ChannelDuplex, ChannelRequest, ChannelResponse, ConnRecvWindow, ControlQueue, MuxIncomingItem,
    MuxWriter, RecvWindowTracker, SendFlowControl, StatsCounters, WriterTaskParams,
    WRITER_DATA_QUEUE_CAPACITY,
};
use crate::wire::{
    headers_content_type, is_compressible_content_type, EncodeOptions, Frame, FrameBody,
    HelloPayload, OpKind, OpenResPayload, CAP_HDR_DICT, CAP_ZSTD, DEFAULT_CHUNK_SIZE,
    DEFAULT_CONN_WINDOW, DEFAULT_MAX_FRAME_SIZE, DEFAULT_STREAM_WINDOW, FLAG_FIN,
};
use crate::ByteStream;
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, oneshot, RwLock};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone)]
pub struct PeerContext {
    pub transport: &'static str,
    pub is_in_process: bool,
    pub peer_addr: Option<SocketAddr>,
    pub desktop_control_authorized: bool,
    pub auth_token: Arc<RwLock<Option<String>>>,
}

pub trait ChannelHandler: Send + Sync + 'static {
    fn handle_request(
        &self,
        ctx: PeerContext,
        req: ChannelRequest,
    ) -> BoxFuture<'_, Result<ChannelResponse, ChannelError>>;

    fn handle_duplex(
        &self,
        ctx: PeerContext,
        path: String,
        headers: HeaderMap,
        duplex: ChannelDuplex,
    ) -> BoxFuture<'_, Result<(), ChannelError>>;
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub transport: &'static str,
    pub is_in_process: bool,
    pub peer_addr: Option<SocketAddr>,
    pub desktop_control_token: Option<String>,
    pub enable_zstd: bool,
    pub enable_hdr_dict: bool,
    pub max_frame_size: u32,
    pub initial_stream_window: u32,
    pub initial_conn_window: u32,
    pub max_concurrent_streams: usize,
    pub server_label: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            transport: "unknown",
            is_in_process: false,
            peer_addr: None,
            desktop_control_token: None,
            enable_zstd: true,
            enable_hdr_dict: true,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            initial_stream_window: DEFAULT_STREAM_WINDOW,
            initial_conn_window: DEFAULT_CONN_WINDOW,
            max_concurrent_streams: 256,
            server_label: "muteki-server".into(),
        }
    }
}

struct ReqBodySink {
    tx: mpsc::UnboundedSender<Result<Bytes, ChannelError>>,
    tracker: Arc<RecvWindowTracker>,
}

struct DuplexSink {
    tx: mpsc::UnboundedSender<Result<MuxIncomingItem, ChannelError>>,
    tracker: Arc<RecvWindowTracker>,
}

struct ServerMuxState {
    active_tasks: HashMap<u32, oneshot::Sender<()>>,
    req_bodies: HashMap<u32, ReqBodySink>,
    duplexes: HashMap<u32, DuplexSink>,
}

impl ServerMuxState {
    fn new() -> Self {
        Self {
            active_tasks: HashMap::new(),
            req_bodies: HashMap::new(),
            duplexes: HashMap::new(),
        }
    }

    fn active_count(&self) -> usize {
        self.active_tasks.len() + self.duplexes.len()
    }

    fn cancel_all(&mut self) {
        for (_, cancel) in self.active_tasks.drain() {
            let _ = cancel.send(());
        }
        for (_, sink) in self.req_bodies.drain() {
            sink.tracker.release_unconsumed();
        }
        for (_, sink) in self.duplexes.drain() {
            sink.tracker.release_unconsumed();
            let _ = sink.tx.send(Err(ChannelError::Closed));
        }
    }
}

pub struct Server;

impl Server {
    pub async fn serve<S: ByteStream, H: ChannelHandler + ?Sized>(
        stream: S,
        handler: Arc<H>,
        config: ServerConfig,
    ) -> Result<(), ChannelError> {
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
                auth_token: None,
                desktop_control_token: None,
                peer_label: config.server_label.clone(),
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
            .ok_or_else(|| ChannelError::Protocol("eof waiting for client Hello".into()))?;
        let FrameBody::Hello(client_hello) = peer_frame.body else {
            return Err(ChannelError::Protocol("expected Hello from client".into()));
        };
        let peer_hello = send_initial_hello_error_check(&client_hello)?;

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

        let desktop_control_authorized = match (
            config.desktop_control_token.as_deref(),
            peer_hello.desktop_control_token.as_deref(),
        ) {
            (Some(expected), Some(actual)) => {
                expected.as_bytes().ct_eq(actual.as_bytes()).into()
            }
            (Some(_), None) => false,
            (None, _) => config.is_in_process,
        };

        let ctx = PeerContext {
            transport: config.transport,
            is_in_process: config.is_in_process,
            peer_addr: config.peer_addr,
            desktop_control_authorized,
            auth_token: Arc::new(RwLock::new(peer_hello.auth_token)),
        };

        let closed = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(StatsCounters::new(config.transport.to_owned()));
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

        let mux_state = Arc::new(Mutex::new(ServerMuxState::new()));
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
                    spawn_ping_responder(&mux_writer, nonce);
                }
                FrameBody::Pong(_) => {}
                FrameBody::AuthUpdate(token) => {
                    let mut guard = ctx.auth_token.write().await;
                    *guard = token;
                }
                FrameBody::WindowUpdate(delta) => {
                    flow.add_window(stream_id, delta);
                }
                FrameBody::GoAway(_) => {
                    break;
                }
                FrameBody::OpenReq(req) => {
                    if stream_id == 0 || stream_id.is_multiple_of(2) {
                        mux_writer.send_reset(
                            stream_id,
                            RESET_PROTOCOL_ERROR,
                            "client stream_id must be odd".into(),
                        );
                        continue;
                    }
                    let over_limit = {
                        let guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.active_count() >= config.max_concurrent_streams
                            || guard.active_tasks.contains_key(&stream_id)
                            || guard.duplexes.contains_key(&stream_id)
                    };
                    if over_limit {
                        mux_writer.send_reset(
                            stream_id,
                            RESET_REFUSED_STREAM,
                            "concurrent stream limit exceeded".into(),
                        );
                        continue;
                    }

                    flow.register_stream(stream_id, peer_stream_win);
                    stats.active_streams.fetch_add(1, Ordering::Relaxed);

                    if req.op_kind == OpKind::DuplexStream {
                        let (d_tx, d_rx) = mpsc::unbounded_channel();
                        let tracker = Arc::new(RecvWindowTracker::new(
                            stream_id,
                            local_stream_win,
                            conn_window.clone(),
                            mux_writer.clone(),
                        ));
                        {
                            let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                            guard.duplexes.insert(
                                stream_id,
                                DuplexSink {
                                    tx: d_tx,
                                    tracker: tracker.clone(),
                                },
                            );
                        }
                        let mux_state_finish = mux_state.clone();
                        let stats_finish = stats.clone();
                        let flow_finish = flow.clone();
                        let on_finish: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                            let removed = {
                                let mut guard =
                                    mux_state_finish.lock().unwrap_or_else(|e| e.into_inner());
                                guard.duplexes.remove(&stream_id).is_some()
                            };
                            if removed {
                                stats_finish.active_streams.fetch_sub(1, Ordering::Relaxed);
                            }
                            flow_finish.remove_stream(stream_id);
                        });
                        let duplex = ChannelDuplex::new(
                            stream_id,
                            mux_writer.clone(),
                            d_rx,
                            tracker,
                            max_frame_size as usize,
                            Some(on_finish.clone()),
                        );
                        let handler_clone = handler.clone();
                        let ctx_clone = ctx.clone();
                        let writer_clone = mux_writer.clone();
                        tokio::spawn(async move {
                            if writer_clone
                                .send_frame(
                                    Frame {
                                        stream_id,
                                        flags: 0,
                                        body: FrameBody::OpenRes(OpenResPayload {
                                            status: StatusCode::OK,
                                            headers: HeaderMap::new(),
                                            body: Bytes::new(),
                                        }),
                                    },
                                    false,
                                )
                                .await
                                .is_err()
                            {
                                on_finish();
                                return;
                            }
                            if let Err(err) = handler_clone
                                .handle_duplex(ctx_clone, req.path_and_query, req.headers, duplex)
                                .await
                            {
                                writer_clone.send_reset(
                                    stream_id,
                                    RESET_INTERNAL_ERROR,
                                    err.to_string(),
                                );
                            }
                            on_finish();
                        });
                    } else {
                        let req_body = if (flags & FLAG_FIN) != 0 {
                            ChannelBody::from_bytes(req.body)
                        } else {
                            let (b_tx, b_rx) = mpsc::unbounded_channel();
                            let tracker = Arc::new(RecvWindowTracker::new(
                                stream_id,
                                local_stream_win,
                                conn_window.clone(),
                                mux_writer.clone(),
                            ));
                            {
                                let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                                guard.req_bodies.insert(
                                    stream_id,
                                    ReqBodySink {
                                        tx: b_tx,
                                        tracker: tracker.clone(),
                                    },
                                );
                            }
                            let mux_state_body = mux_state.clone();
                            let on_body_finish: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                                let mut guard =
                                    mux_state_body.lock().unwrap_or_else(|e| e.into_inner());
                                guard.req_bodies.remove(&stream_id);
                            });
                            let initial = if req.body.is_empty() {
                                None
                            } else {
                                Some(req.body)
                            };
                            ChannelBody::from_mux(
                                initial,
                                b_rx,
                                stream_id,
                                mux_writer.clone(),
                                tracker,
                                Some(on_body_finish),
                            )
                        };

                        let channel_req = ChannelRequest {
                            method: req.method,
                            path_and_query: req.path_and_query,
                            headers: req.headers,
                            body: req_body,
                            op_kind: req.op_kind,
                        };

                        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
                        {
                            let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                            guard.active_tasks.insert(stream_id, cancel_tx);
                        }

                        let handler_clone = handler.clone();
                        let ctx_clone = ctx.clone();
                        let writer_clone = mux_writer.clone();
                        let mux_state_done = mux_state.clone();
                        let stats_done = stats.clone();
                        let flow_done = flow.clone();
                        let op_kind = req.op_kind;

                        tokio::spawn(async move {
                            let res_outcome = tokio::select! {
                                biased;
                                _ = &mut cancel_rx => {
                                    None
                                }
                                outcome = handler_clone.handle_request(ctx_clone, channel_req) => {
                                    Some(outcome)
                                }
                            };

                            if let Some(outcome) = res_outcome {
                                match outcome {
                                    Ok(res) => {
                                        let compressible = op_kind == OpKind::EventStream
                                            || is_compressible_content_type(headers_content_type(
                                                &res.headers,
                                            ));
                                        let inline_limit =
                                            (max_frame_size as usize).min(DEFAULT_CHUNK_SIZE);
                                        let mut res_body = res.body;
                                        if let Some(body_bytes) = res_body.take_bytes_if_buffered() {
                                            if body_bytes.len() <= inline_limit {
                                                let _ = writer_clone
                                                    .send_frame(
                                                        Frame {
                                                            stream_id,
                                                            flags: FLAG_FIN,
                                                            body: FrameBody::OpenRes(
                                                                OpenResPayload {
                                                                    status: res.status,
                                                                    headers: res.headers,
                                                                    body: body_bytes,
                                                                },
                                                            ),
                                                        },
                                                        compressible,
                                                    )
                                                    .await;
                                            } else {
                                                if writer_clone
                                                    .send_frame(
                                                        Frame {
                                                            stream_id,
                                                            flags: 0,
                                                            body: FrameBody::OpenRes(
                                                                OpenResPayload {
                                                                    status: res.status,
                                                                    headers: res.headers,
                                                                    body: Bytes::new(),
                                                                },
                                                            ),
                                                        },
                                                        false,
                                                    )
                                                    .await
                                                    .is_ok()
                                                {
                                                    tokio::select! {
                                                        biased;
                                                        _ = &mut cancel_rx => {}
                                                        _ = writer_clone.send_data_chunked(
                                                            stream_id,
                                                            body_bytes,
                                                            0,
                                                            true,
                                                            compressible,
                                                            max_frame_size as usize,
                                                        ) => {}
                                                    }
                                                }
                                            }
                                        } else if writer_clone
                                            .send_frame(
                                                Frame {
                                                    stream_id,
                                                    flags: 0,
                                                    body: FrameBody::OpenRes(
                                                        OpenResPayload {
                                                            status: res.status,
                                                            headers: res.headers,
                                                            body: Bytes::new(),
                                                        },
                                                    ),
                                                },
                                                false,
                                            )
                                            .await
                                            .is_ok()
                                        {
                                            tokio::select! {
                                                biased;
                                                _ = &mut cancel_rx => {}
                                                _ = pump_outgoing_body(
                                                    stream_id,
                                                    res_body,
                                                    writer_clone.clone(),
                                                    compressible,
                                                    max_frame_size as usize,
                                                ) => {}
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        writer_clone.send_reset(
                                            stream_id,
                                            RESET_INTERNAL_ERROR,
                                            err.to_string(),
                                        );
                                    }
                                }
                            }

                            let removed = {
                                let mut guard =
                                    mux_state_done.lock().unwrap_or_else(|e| e.into_inner());
                                guard.req_bodies.remove(&stream_id);
                                guard.active_tasks.remove(&stream_id).is_some()
                            };
                            if removed {
                                stats_done.active_streams.fetch_sub(1, Ordering::Relaxed);
                            }
                            flow_done.remove_stream(stream_id);
                        });
                    }
                }
                FrameBody::Data(data) => {
                    enum Target {
                        ReqBody(mpsc::UnboundedSender<Result<Bytes, ChannelError>>, Arc<RecvWindowTracker>),
                        Duplex(mpsc::UnboundedSender<Result<MuxIncomingItem, ChannelError>>, Arc<RecvWindowTracker>),
                        None,
                    }
                    let is_fin = (flags & FLAG_FIN) != 0;
                    let target = {
                        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(sink) = guard.req_bodies.get(&stream_id) {
                            let tx = sink.tx.clone();
                            let tracker = sink.tracker.clone();
                            if is_fin {
                                guard.req_bodies.remove(&stream_id);
                            }
                            Target::ReqBody(tx, tracker)
                        } else if let Some(sink) = guard.duplexes.get(&stream_id) {
                            let tx = sink.tx.clone();
                            let tracker = sink.tracker.clone();
                            if is_fin {
                                guard.duplexes.remove(&stream_id);
                                stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                flow.remove_stream(stream_id);
                            }
                            Target::Duplex(tx, tracker)
                        } else {
                            Target::None
                        }
                    };
                    match target {
                        Target::ReqBody(tx, tracker) => {
                            let accept = if let Ok(len) = u32::try_from(data.len()) {
                                match tracker.on_receive(len) {
                                    Ok(active) => active,
                                    Err(err) => {
                                        let _ = tx.send(Err(err));
                                        tracker.release_unconsumed();
                                        mux_state
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .req_bodies
                                            .remove(&stream_id);
                                        mux_writer.send_reset(
                                            stream_id,
                                            RESET_FLOW_CONTROL_ERROR,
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
                                mux_state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .req_bodies
                                    .remove(&stream_id);
                                mux_writer.send_reset(
                                    stream_id,
                                    RESET_CANCELLED,
                                    "request body dropped".into(),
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
                                            guard.duplexes.remove(&stream_id).is_some()
                                        };
                                        if removed {
                                            stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                            flow.remove_stream(stream_id);
                                        }
                                        mux_writer.send_reset(
                                            stream_id,
                                            RESET_FLOW_CONTROL_ERROR,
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
                                    guard.duplexes.remove(&stream_id).is_some()
                                };
                                if removed {
                                    stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                                    flow.remove_stream(stream_id);
                                }
                                mux_writer.send_reset(
                                    stream_id,
                                    RESET_CANCELLED,
                                    "duplex dropped".into(),
                                );
                            }
                        }
                        Target::None => {
                            if let Ok(len) = u32::try_from(data.len())
                                && len > 0
                            {
                                let _ = conn_window.on_orphan_data(len, &mux_writer);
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
                    let mut cancel = None;
                    let mut req_sink = None;
                    let mut duplex_sink = None;
                    {
                        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(c) = guard.active_tasks.remove(&stream_id) {
                            removed = true;
                            cancel = Some(c);
                        }
                        if let Some(sink) = guard.req_bodies.remove(&stream_id) {
                            req_sink = Some(sink);
                        }
                        if let Some(sink) = guard.duplexes.remove(&stream_id) {
                            removed = true;
                            duplex_sink = Some(sink);
                        }
                    }
                    if removed {
                        stats.active_streams.fetch_sub(1, Ordering::Relaxed);
                    }
                    flow.remove_stream(stream_id);
                    if let Some(c) = cancel {
                        let _ = c.send(());
                    }
                    if let Some(sink) = req_sink {
                        sink.tracker.release_unconsumed();
                        let _ = sink.tx.send(Err(ChannelError::Reset {
                            code: match &err {
                                ChannelError::Reset { code, .. } => *code,
                                _ => RESET_CANCELLED,
                            },
                            message: err.to_string(),
                        }));
                    }
                    if let Some(sink) = duplex_sink {
                        sink.tracker.release_unconsumed();
                        let _ = sink.tx.send(Err(err));
                    }
                }
                FrameBody::Hello(_) | FrameBody::OpenRes(_) => {}
            }
        }

        closed.store(true, Ordering::Release);
        mux_writer.shutdown();
        let mut guard = mux_state.lock().unwrap_or_else(|e| e.into_inner());
        guard.cancel_all();
        stats.active_streams.store(0, Ordering::Relaxed);
        Ok(())
    }
}
