use crate::codec::{read_frame, write_frame};
use crate::error::{
    ChannelError, RESET_CANCELLED, RESET_FLOW_CONTROL_ERROR,
};
use crate::wire::{
    EncodeOptions, Frame, FrameBody, GoAwayPayload, HelloPayload, OpKind, ResetPayload,
    DEFAULT_CHUNK_SIZE, DEFAULT_CONN_WINDOW, DEFAULT_MAX_FRAME_SIZE, DEFAULT_STREAM_WINDOW,
    FLAG_BINARY, FLAG_FIN,
};
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChannelStats {
    pub transport: String,
    pub tx_raw_bytes: u64,
    pub tx_wire_bytes: u64,
    pub rx_raw_bytes: u64,
    pub rx_wire_bytes: u64,
    pub active_streams: usize,
    pub last_rtt_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct HelloInfo {
    pub negotiated_flags: u16,
    pub max_frame_size: u32,
    pub initial_stream_window: u32,
    pub initial_conn_window: u32,
    pub peer_label: String,
    pub auth_token: Option<String>,
    pub desktop_control_token: Option<String>,
}

impl From<HelloPayload> for HelloInfo {
    fn from(p: HelloPayload) -> Self {
        Self {
            negotiated_flags: p.negotiated_flags,
            max_frame_size: p.max_frame_size,
            initial_stream_window: p.initial_stream_window,
            initial_conn_window: p.initial_conn_window,
            peer_label: p.peer_label,
            auth_token: p.auth_token,
            desktop_control_token: p.desktop_control_token,
        }
    }
}

pub(crate) struct StatsCounters {
    pub transport: String,
    pub tx_raw_bytes: AtomicU64,
    pub tx_wire_bytes: AtomicU64,
    pub rx_raw_bytes: AtomicU64,
    pub rx_wire_bytes: AtomicU64,
    pub active_streams: AtomicUsize,
    pub last_rtt_ms: AtomicU64,
}

impl StatsCounters {
    pub fn new(transport: String) -> Self {
        Self {
            transport,
            tx_raw_bytes: AtomicU64::new(0),
            tx_wire_bytes: AtomicU64::new(0),
            rx_raw_bytes: AtomicU64::new(0),
            rx_wire_bytes: AtomicU64::new(0),
            active_streams: AtomicUsize::new(0),
            last_rtt_ms: AtomicU64::new(u64::MAX),
        }
    }

    pub fn snapshot(&self) -> ChannelStats {
        let rtt = self.last_rtt_ms.load(Ordering::Relaxed);
        ChannelStats {
            transport: self.transport.clone(),
            tx_raw_bytes: self.tx_raw_bytes.load(Ordering::Relaxed),
            tx_wire_bytes: self.tx_wire_bytes.load(Ordering::Relaxed),
            rx_raw_bytes: self.rx_raw_bytes.load(Ordering::Relaxed),
            rx_wire_bytes: self.rx_wire_bytes.load(Ordering::Relaxed),
            active_streams: self.active_streams.load(Ordering::Relaxed),
            last_rtt_ms: if rtt == u64::MAX { None } else { Some(rtt) },
        }
    }
}

pub(crate) const WRITER_DATA_QUEUE_CAPACITY: usize = 64;
const MAX_PENDING_PONGS: usize = 64;
const MAX_PENDING_RESETS: usize = 4096;
const MAX_RECENT_RESETS: usize = 512;

pub(crate) struct WriterFrame {
    pub frame: Frame,
    pub compressible: bool,
}

#[derive(Default)]
struct ControlState {
    conn_window_update: u32,
    stream_window_updates: HashMap<u32, u32>,
    pongs: VecDeque<[u8; 8]>,
    resets: VecDeque<(u32, ResetPayload)>,
    reset_ids: HashSet<u32>,
    goaway: Option<GoAwayPayload>,
    shutdown: bool,
}

enum ControlAction {
    Frame(Frame),
    Shutdown,
}

pub(crate) struct ControlQueue {
    state: Mutex<ControlState>,
    notify: Notify,
}

impl ControlQueue {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ControlState::default()),
            notify: Notify::new(),
        })
    }

    pub fn push_window_update(&self, stream_id: u32, delta: u32) {
        if delta == 0 {
            return;
        }
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return;
            }
            if stream_id == 0 {
                guard.conn_window_update = guard.conn_window_update.saturating_add(delta);
            } else {
                let entry = guard.stream_window_updates.entry(stream_id).or_insert(0);
                *entry = entry.saturating_add(delta);
            }
        }
        self.notify.notify_one();
    }

    pub fn push_reset(&self, stream_id: u32, code: u16, message: String) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return;
            }
            guard.stream_window_updates.remove(&stream_id);
            if guard.reset_ids.insert(stream_id) {
                if guard.resets.len() >= MAX_PENDING_RESETS
                    && let Some((old_id, _)) = guard.resets.pop_front()
                {
                    guard.reset_ids.remove(&old_id);
                }
                guard
                    .resets
                    .push_back((stream_id, ResetPayload { code, message }));
            }
        }
        self.notify.notify_one();
    }

    pub fn push_pong(&self, nonce: [u8; 8]) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return;
            }
            if guard.pongs.len() >= MAX_PENDING_PONGS {
                guard.pongs.pop_front();
            }
            guard.pongs.push_back(nonce);
        }
        self.notify.notify_one();
    }

    pub fn push_goaway(&self, payload: GoAwayPayload) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return;
            }
            guard.goaway = Some(payload);
        }
        self.notify.notify_one();
    }

    pub fn push_shutdown(&self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
        }
        self.notify.notify_one();
    }

    fn take_next(&self) -> Option<ControlAction> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.conn_window_update > 0 {
            let delta = std::mem::take(&mut guard.conn_window_update);
            return Some(ControlAction::Frame(Frame {
                stream_id: 0,
                flags: 0,
                body: FrameBody::WindowUpdate(delta),
            }));
        }
        if let Some(&stream_id) = guard.stream_window_updates.keys().next()
            && let Some(delta) = guard.stream_window_updates.remove(&stream_id)
            && delta > 0
        {
            return Some(ControlAction::Frame(Frame {
                stream_id,
                flags: 0,
                body: FrameBody::WindowUpdate(delta),
            }));
        }
        if let Some(nonce) = guard.pongs.pop_front() {
            return Some(ControlAction::Frame(Frame {
                stream_id: 0,
                flags: 0,
                body: FrameBody::Pong(nonce),
            }));
        }
        if let Some((stream_id, payload)) = guard.resets.pop_front() {
            guard.reset_ids.remove(&stream_id);
            return Some(ControlAction::Frame(Frame {
                stream_id,
                flags: 0,
                body: FrameBody::Reset(payload),
            }));
        }
        if let Some(goaway) = guard.goaway.take() {
            return Some(ControlAction::Frame(Frame {
                stream_id: 0,
                flags: 0,
                body: FrameBody::GoAway(goaway),
            }));
        }
        if guard.shutdown {
            return Some(ControlAction::Shutdown);
        }
        None
    }
}

#[derive(Clone)]
pub(crate) struct MuxWriter {
    data_tx: mpsc::Sender<WriterFrame>,
    control: Arc<ControlQueue>,
    flow: Arc<SendFlowControl>,
    pub closed: Arc<AtomicBool>,
}

struct SendFlowState {
    conn_window: usize,
    stream_windows: HashMap<u32, usize>,
    closed: bool,
}

pub(crate) struct SendFlowControl {
    state: Mutex<SendFlowState>,
    notify: Notify,
}

impl SendFlowControl {
    pub fn new(initial_conn_window: u32) -> Self {
        Self {
            state: Mutex::new(SendFlowState {
                conn_window: initial_conn_window as usize,
                stream_windows: HashMap::new(),
                closed: false,
            }),
            notify: Notify::new(),
        }
    }

    pub fn register_stream(&self, stream_id: u32, initial_window: u32) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .stream_windows
            .insert(stream_id, initial_window as usize);
    }

    pub fn remove_stream(&self, stream_id: u32) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.stream_windows.remove(&stream_id);
        self.notify.notify_waiters();
    }

    pub fn add_window(&self, stream_id: u32, delta: u32) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if stream_id == 0 {
            guard.conn_window = guard.conn_window.saturating_add(delta as usize);
        } else if let Some(win) = guard.stream_windows.get_mut(&stream_id) {
            *win = win.saturating_add(delta as usize);
        }
        self.notify.notify_waiters();
    }

    pub fn refund(&self, stream_id: u32, delta: usize) {
        if delta == 0 {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn_window = guard.conn_window.saturating_add(delta);
        if let Some(win) = guard.stream_windows.get_mut(&stream_id) {
            *win = win.saturating_add(delta);
        }
        self.notify.notify_waiters();
    }

    pub fn close_all(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        guard.stream_windows.clear();
        self.notify.notify_waiters();
    }

    pub async fn acquire(&self, stream_id: u32, wanted: usize) -> Result<usize, ChannelError> {
        let target = wanted.clamp(1, DEFAULT_CHUNK_SIZE);
        loop {
            let notified = self.notify.notified();
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.closed {
                    return Err(ChannelError::Closed);
                }
                let Some(&stream_win) = guard.stream_windows.get(&stream_id) else {
                    return Err(ChannelError::Reset {
                        code: RESET_CANCELLED,
                        message: "stream closed".into(),
                    });
                };
                let avail = guard.conn_window.min(stream_win);
                if avail > 0 {
                    let grant = target.min(avail);
                    guard.conn_window -= grant;
                    if let Some(sw) = guard.stream_windows.get_mut(&stream_id) {
                        *sw -= grant;
                    }
                    return Ok(grant);
                }
            }
            notified.await;
        }
    }
}

struct WindowGrantGuard<'a> {
    flow: &'a SendFlowControl,
    stream_id: u32,
    grant: usize,
}

impl Drop for WindowGrantGuard<'_> {
    fn drop(&mut self) {
        if self.grant > 0 {
            self.flow.refund(self.stream_id, self.grant);
        }
    }
}

impl MuxWriter {
    pub fn new(
        data_tx: mpsc::Sender<WriterFrame>,
        control: Arc<ControlQueue>,
        flow: Arc<SendFlowControl>,
        closed: Arc<AtomicBool>,
    ) -> Self {
        Self {
            data_tx,
            control,
            flow,
            closed,
        }
    }

    pub async fn send_frame(&self, frame: Frame, compressible: bool) -> Result<(), ChannelError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ChannelError::Closed);
        }
        self.data_tx
            .send(WriterFrame {
                frame,
                compressible,
            })
            .await
            .map_err(|_| ChannelError::Closed)
    }

    pub fn send_reset(&self, stream_id: u32, code: u16, message: String) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.control.push_reset(stream_id, code, message);
    }

    pub fn send_window_update(&self, stream_id: u32, delta: u32) {
        if delta == 0 || self.closed.load(Ordering::Acquire) {
            return;
        }
        self.control.push_window_update(stream_id, delta);
    }

    pub fn send_pong(&self, nonce: [u8; 8]) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.control.push_pong(nonce);
    }

    pub fn send_goaway(&self, payload: GoAwayPayload) {
        self.control.push_goaway(payload);
    }

    pub async fn send_data_chunked(
        &self,
        stream_id: u32,
        mut data: Bytes,
        base_flags: u8,
        end_stream: bool,
        compressible: bool,
        max_frame_size: usize,
    ) -> Result<(), ChannelError> {
        let max_chunk = max_frame_size.clamp(1024, DEFAULT_CHUNK_SIZE);
        if data.is_empty() {
            if end_stream {
                self.send_frame(
                    Frame {
                        stream_id,
                        flags: base_flags | FLAG_FIN,
                        body: FrameBody::Data(Bytes::new()),
                    },
                    false,
                )
                .await?;
            }
            return Ok(());
        }
        while !data.is_empty() {
            let chunk_limit = data.len().min(max_chunk);
            let grant = self.flow.acquire(stream_id, chunk_limit).await?;
            let mut grant_guard = WindowGrantGuard {
                flow: &self.flow,
                stream_id,
                grant,
            };
            if self.closed.load(Ordering::Acquire) {
                return Err(ChannelError::Closed);
            }
            let permit = self
                .data_tx
                .reserve()
                .await
                .map_err(|_| ChannelError::Closed)?;
            let chunk = data.split_to(grant);
            let is_last = data.is_empty() && end_stream;
            let flags = if is_last {
                base_flags | FLAG_FIN
            } else {
                base_flags
            };
            grant_guard.grant = 0;
            permit.send(WriterFrame {
                frame: Frame {
                    stream_id,
                    flags,
                    body: FrameBody::Data(chunk),
                },
                compressible: compressible && (flags & FLAG_BINARY) == 0,
            });
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        self.flow.close_all();
        self.control.push_shutdown();
    }
}

struct ConnRecvState {
    remaining: u32,
    total_unacked: u32,
    threshold: u32,
    stream_unacked: HashMap<u32, u32>,
}

pub(crate) struct ConnRecvWindow {
    state: Mutex<ConnRecvState>,
}

impl ConnRecvWindow {
    pub fn new(initial_conn_window: u32) -> Self {
        Self {
            state: Mutex::new(ConnRecvState {
                remaining: initial_conn_window,
                total_unacked: 0,
                threshold: (initial_conn_window / 2).max(1),
                stream_unacked: HashMap::new(),
            }),
        }
    }

    pub fn on_orphan_data(&self, bytes: u32, writer: &MuxWriter) -> Result<(), ChannelError> {
        if bytes == 0 {
            return Ok(());
        }
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.remaining < bytes {
                return Err(ChannelError::Reset {
                    code: RESET_FLOW_CONTROL_ERROR,
                    message: "connection receive window exceeded".into(),
                });
            }
        }
        writer.send_window_update(0, bytes);
        Ok(())
    }

    #[cfg(test)]
    pub fn remaining(&self) -> u32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).remaining
    }

    #[cfg(test)]
    pub fn total_unacked(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total_unacked
    }
}

struct RecvStreamState {
    stream_remaining: u32,
    stream_unacked: u32,
    in_flight: u32,
    released: bool,
}

pub(crate) struct RecvWindowTracker {
    stream_id: u32,
    stream_threshold: u32,
    stream: Mutex<RecvStreamState>,
    conn: Arc<ConnRecvWindow>,
    writer: MuxWriter,
}

impl RecvWindowTracker {
    pub fn new(
        stream_id: u32,
        initial_stream_window: u32,
        conn: Arc<ConnRecvWindow>,
        writer: MuxWriter,
    ) -> Self {
        Self {
            stream_id,
            stream_threshold: (initial_stream_window / 2).max(1),
            stream: Mutex::new(RecvStreamState {
                stream_remaining: initial_stream_window,
                stream_unacked: 0,
                in_flight: 0,
                released: false,
            }),
            conn,
            writer,
        }
    }

    pub fn on_receive(&self, bytes: u32) -> Result<bool, ChannelError> {
        if bytes == 0 {
            let s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
            return Ok(!s.released);
        }
        let mut refund_conn_only = false;
        let result = {
            let mut s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
            if s.released {
                drop(s);
                self.conn.on_orphan_data(bytes, &self.writer)?;
                return Ok(false);
            }
            let mut c = self.conn.state.lock().unwrap_or_else(|e| e.into_inner());
            if c.remaining < bytes {
                Err(ChannelError::Reset {
                    code: RESET_FLOW_CONTROL_ERROR,
                    message: "connection receive window exceeded".into(),
                })
            } else if s.stream_remaining < bytes {
                refund_conn_only = true;
                Err(ChannelError::Reset {
                    code: RESET_FLOW_CONTROL_ERROR,
                    message: "stream receive window exceeded".into(),
                })
            } else {
                c.remaining -= bytes;
                s.stream_remaining -= bytes;
                s.in_flight = s.in_flight.saturating_add(bytes);
                Ok(true)
            }
        };
        if refund_conn_only {
            self.writer.send_window_update(0, bytes);
        }
        result
    }

    pub fn on_consume(&self, bytes: u32) {
        if bytes == 0 {
            return;
        }
        let (s_wu, c_wu) = {
            let mut s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
            if s.released {
                return;
            }
            let actual = bytes.min(s.in_flight);
            if actual == 0 {
                return;
            }
            s.in_flight -= actual;
            s.stream_unacked = s.stream_unacked.saturating_add(actual);
            let s_wu = if s.stream_unacked >= self.stream_threshold {
                let d = s.stream_unacked;
                s.stream_unacked = 0;
                s.stream_remaining = s.stream_remaining.saturating_add(d);
                d
            } else {
                0
            };
            let mut c = self.conn.state.lock().unwrap_or_else(|e| e.into_inner());
            let entry = c.stream_unacked.entry(self.stream_id).or_insert(0);
            *entry = entry.saturating_add(actual);
            c.total_unacked = c.total_unacked.saturating_add(actual);
            let c_wu = if c.total_unacked >= c.threshold {
                let d = c.total_unacked;
                c.total_unacked = 0;
                c.stream_unacked.clear();
                c.remaining = c.remaining.saturating_add(d);
                d
            } else {
                0
            };
            (s_wu, c_wu)
        };
        if s_wu > 0 {
            self.writer.send_window_update(self.stream_id, s_wu);
        }
        if c_wu > 0 {
            self.writer.send_window_update(0, c_wu);
        }
    }

    pub fn release_unconsumed(&self) {
        let refund = {
            let mut s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
            if s.released {
                return;
            }
            s.released = true;
            let unconsumed = std::mem::take(&mut s.in_flight);
            let s_unacked = std::mem::take(&mut s.stream_unacked);
            s.stream_remaining = s
                .stream_remaining
                .saturating_add(s_unacked)
                .saturating_add(unconsumed);
            let mut c = self.conn.state.lock().unwrap_or_else(|e| e.into_inner());
            let mine_unacked = c.stream_unacked.remove(&self.stream_id).unwrap_or(0);
            c.total_unacked = c.total_unacked.saturating_sub(mine_unacked);
            let total_refund = unconsumed.saturating_add(mine_unacked);
            c.remaining = c.remaining.saturating_add(total_refund);
            total_refund
        };
        if refund > 0 {
            self.writer.send_window_update(0, refund);
        }
    }
}

impl Drop for RecvWindowTracker {
    fn drop(&mut self) {
        self.release_unconsumed();
    }
}

pub(crate) struct MuxIncomingItem {
    pub data: Bytes,
    pub flags: u8,
}

pub struct ChannelBody(ChannelBodyKind);

enum ChannelBodyKind {
    Bytes(Option<Bytes>),
    Receiver {
        rx: mpsc::Receiver<Result<Bytes, ChannelError>>,
        finished: bool,
    },
    MuxStream {
        initial: Option<Bytes>,
        rx: mpsc::UnboundedReceiver<Result<Bytes, ChannelError>>,
        finished: bool,
        stream_id: u32,
        writer: MuxWriter,
        tracker: Arc<RecvWindowTracker>,
        on_finish: Option<Arc<dyn Fn() + Send + Sync>>,
    },
}

impl ChannelBody {
    pub fn empty() -> Self {
        Self(ChannelBodyKind::Bytes(None))
    }

    pub fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        let b = bytes.into();
        if b.is_empty() {
            Self(ChannelBodyKind::Bytes(None))
        } else {
            Self(ChannelBodyKind::Bytes(Some(b)))
        }
    }

    pub fn from_receiver(rx: mpsc::Receiver<Result<Bytes, ChannelError>>) -> Self {
        Self(ChannelBodyKind::Receiver {
            rx,
            finished: false,
        })
    }

    pub(crate) fn from_mux(
        initial: Option<Bytes>,
        rx: mpsc::UnboundedReceiver<Result<Bytes, ChannelError>>,
        stream_id: u32,
        writer: MuxWriter,
        tracker: Arc<RecvWindowTracker>,
        on_finish: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self(ChannelBodyKind::MuxStream {
            initial: initial.filter(|b| !b.is_empty()),
            rx,
            finished: false,
            stream_id,
            writer,
            tracker,
            on_finish,
        })
    }

    pub async fn collect_bytes(mut self) -> Result<Bytes, ChannelError> {
        let mut buf = BytesMut::new();
        while let Some(chunk) = self.next().await {
            let chunk = chunk?;
            buf.extend_from_slice(&chunk);
        }
        Ok(buf.freeze())
    }

    pub async fn collect_bytes_limited(mut self, max_bytes: usize) -> Result<Bytes, ChannelError> {
        let mut buf = BytesMut::new();
        while let Some(chunk) = self.next().await {
            let chunk = chunk?;
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(ChannelError::Protocol(format!(
                    "response body exceeds limit of {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf.freeze())
    }

    pub(crate) fn take_bytes_if_buffered(&mut self) -> Option<Bytes> {
        match &mut self.0 {
            ChannelBodyKind::Bytes(opt) => Some(opt.take().unwrap_or_default()),
            _ => None,
        }
    }
}

impl Stream for ChannelBody {
    type Item = Result<Bytes, ChannelError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut self.get_mut().0;
        match this {
            ChannelBodyKind::Bytes(opt) => match opt.take() {
                Some(b) if !b.is_empty() => Poll::Ready(Some(Ok(b))),
                _ => Poll::Ready(None),
            },
            ChannelBodyKind::Receiver { rx, finished } => {
                if *finished {
                    return Poll::Ready(None);
                }
                match rx.poll_recv(cx) {
                    Poll::Ready(Some(Ok(b))) => Poll::Ready(Some(Ok(b))),
                    Poll::Ready(Some(Err(e))) => {
                        *finished = true;
                        Poll::Ready(Some(Err(e)))
                    }
                    Poll::Ready(None) => {
                        *finished = true;
                        Poll::Ready(None)
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
            ChannelBodyKind::MuxStream {
                initial,
                rx,
                finished,
                tracker,
                on_finish,
                ..
            } => {
                if *finished {
                    return Poll::Ready(None);
                }
                if let Some(chunk) = initial.take() {
                    return Poll::Ready(Some(Ok(chunk)));
                }
                match rx.poll_recv(cx) {
                    Poll::Ready(Some(Ok(b))) => {
                        if let Ok(len) = u32::try_from(b.len()) {
                            tracker.on_consume(len);
                        }
                        Poll::Ready(Some(Ok(b)))
                    }
                    Poll::Ready(Some(Err(e))) => {
                        *finished = true;
                        tracker.release_unconsumed();
                        if let Some(cb) = on_finish.take() {
                            cb();
                        }
                        Poll::Ready(Some(Err(e)))
                    }
                    Poll::Ready(None) => {
                        *finished = true;
                        tracker.release_unconsumed();
                        if let Some(cb) = on_finish.take() {
                            cb();
                        }
                        Poll::Ready(None)
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

impl Drop for ChannelBody {
    fn drop(&mut self) {
        if let ChannelBodyKind::MuxStream {
            finished,
            stream_id,
            writer,
            tracker,
            on_finish,
            ..
        } = &mut self.0
            && !*finished
        {
            *finished = true;
            tracker.release_unconsumed();
            writer.send_reset(*stream_id, RESET_CANCELLED, "response body dropped".into());
            if let Some(cb) = on_finish.take() {
                cb();
            }
        }
    }
}

pub struct ChannelRequest {
    pub method: Method,
    pub path_and_query: String,
    pub headers: HeaderMap,
    pub body: ChannelBody,
    pub op_kind: OpKind,
}

impl ChannelRequest {
    pub fn new(method: Method, path_and_query: impl Into<String>) -> Self {
        Self {
            method,
            path_and_query: path_and_query.into(),
            headers: HeaderMap::new(),
            body: ChannelBody::empty(),
            op_kind: OpKind::Rpc,
        }
    }

    pub fn rpc(
        method: Method,
        path_and_query: impl Into<String>,
        headers: HeaderMap,
        body: impl Into<Bytes>,
    ) -> Self {
        Self {
            method,
            path_and_query: path_and_query.into(),
            headers,
            body: ChannelBody::from_bytes(body),
            op_kind: OpKind::Rpc,
        }
    }

    pub fn event_stream(path_and_query: impl Into<String>, headers: HeaderMap) -> Self {
        Self {
            method: Method::GET,
            path_and_query: path_and_query.into(),
            headers,
            body: ChannelBody::empty(),
            op_kind: OpKind::EventStream,
        }
    }

    pub fn with_op_kind(mut self, op_kind: OpKind) -> Self {
        self.op_kind = op_kind;
        self
    }

    pub fn with_headers(mut self, headers: HeaderMap) -> Self {
        self.headers = headers;
        self
    }

    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.append(name, value);
        self
    }

    pub fn with_body_bytes(mut self, bytes: impl Into<Bytes>) -> Self {
        self.body = ChannelBody::from_bytes(bytes);
        self
    }

    pub fn with_body_receiver(mut self, rx: mpsc::Receiver<Result<Bytes, ChannelError>>) -> Self {
        self.body = ChannelBody::from_receiver(rx);
        self
    }
}

pub struct ChannelResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: ChannelBody,
}

impl ChannelResponse {
    pub fn new(status: StatusCode) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: ChannelBody::empty(),
        }
    }

    pub fn bytes(status: StatusCode, headers: HeaderMap, body: impl Into<Bytes>) -> Self {
        Self {
            status,
            headers,
            body: ChannelBody::from_bytes(body),
        }
    }

    pub fn stream(
        status: StatusCode,
        headers: HeaderMap,
        rx: mpsc::Receiver<Result<Bytes, ChannelError>>,
    ) -> Self {
        Self {
            status,
            headers,
            body: ChannelBody::from_receiver(rx),
        }
    }

    pub fn json<T: Serialize>(status: StatusCode, value: &T) -> Result<Self, ChannelError> {
        let raw = serde_json::to_vec(value)
            .map_err(|e| ChannelError::Handler(format!("json encode failed: {e}")))?;
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Ok(Self {
            status,
            headers,
            body: ChannelBody::from_bytes(raw),
        })
    }

    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.append(name, value);
        self
    }

    pub async fn collect_bytes(self) -> Result<(StatusCode, HeaderMap, Bytes), ChannelError> {
        let status = self.status;
        let headers = self.headers;
        let body = self.body.collect_bytes().await?;
        Ok((status, headers, body))
    }

    pub async fn collect_bytes_limited(
        self,
        max_bytes: usize,
    ) -> Result<(StatusCode, HeaderMap, Bytes), ChannelError> {
        let status = self.status;
        let headers = self.headers;
        let body = self.body.collect_bytes_limited(max_bytes).await?;
        Ok((status, headers, body))
    }

    pub fn into_parts(self) -> (StatusCode, HeaderMap, ChannelBody) {
        (self.status, self.headers, self.body)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DuplexMessage {
    Text(String),
    Binary(Bytes),
    Close(Option<String>),
}

#[derive(Clone)]
pub struct ChannelDuplexSender {
    stream_id: u32,
    writer: MuxWriter,
    max_frame_size: usize,
    closed: Arc<AtomicBool>,
}

impl ChannelDuplexSender {
    pub async fn send(&self, msg: DuplexMessage) -> Result<(), ChannelError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ChannelError::Closed);
        }
        match msg {
            DuplexMessage::Text(text) => {
                if text.is_empty() {
                    return self
                        .writer
                        .send_frame(
                            Frame {
                                stream_id: self.stream_id,
                                flags: 0,
                                body: FrameBody::Data(Bytes::new()),
                            },
                            false,
                        )
                        .await;
                }
                self.writer
                    .send_data_chunked(
                        self.stream_id,
                        Bytes::from(text.into_bytes()),
                        0,
                        false,
                        true,
                        self.max_frame_size,
                    )
                    .await
            }
            DuplexMessage::Binary(bytes) => {
                if bytes.is_empty() {
                    return self
                        .writer
                        .send_frame(
                            Frame {
                                stream_id: self.stream_id,
                                flags: FLAG_BINARY,
                                body: FrameBody::Data(Bytes::new()),
                            },
                            false,
                        )
                        .await;
                }
                self.writer
                    .send_data_chunked(
                        self.stream_id,
                        bytes,
                        FLAG_BINARY,
                        false,
                        false,
                        self.max_frame_size,
                    )
                    .await
            }
            DuplexMessage::Close(reason) => self.close_with(reason).await,
        }
    }

    pub async fn close(&self) -> Result<(), ChannelError> {
        self.close_with(None).await
    }

    pub async fn close_with(&self, reason: Option<String>) -> Result<(), ChannelError> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let payload = reason.map(|r| Bytes::from(r.into_bytes())).unwrap_or_default();
        self.writer
            .send_data_chunked(
                self.stream_id,
                payload,
                0,
                true,
                false,
                self.max_frame_size,
            )
            .await
    }
}

pub struct ChannelDuplexReceiver {
    stream_id: u32,
    rx: mpsc::UnboundedReceiver<Result<MuxIncomingItem, ChannelError>>,
    writer: MuxWriter,
    tracker: Arc<RecvWindowTracker>,
    finished: bool,
    send_closed: Arc<AtomicBool>,
    on_finish: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl ChannelDuplexReceiver {
    pub async fn recv(&mut self) -> Option<Result<DuplexMessage, ChannelError>> {
        if self.finished {
            return None;
        }
        match self.rx.recv().await {
            Some(Ok(item)) => {
                if let Ok(len) = u32::try_from(item.data.len()) {
                    self.tracker.on_consume(len);
                }
                if (item.flags & FLAG_FIN) != 0 {
                    self.finished = true;
                    self.tracker.release_unconsumed();
                    if let Some(cb) = self.on_finish.take() {
                        cb();
                    }
                    let reason = if item.data.is_empty() {
                        None
                    } else {
                        Some(String::from_utf8_lossy(&item.data).into_owned())
                    };
                    return Some(Ok(DuplexMessage::Close(reason)));
                }
                if (item.flags & FLAG_BINARY) != 0 {
                    Some(Ok(DuplexMessage::Binary(item.data)))
                } else {
                    match String::from_utf8(item.data.to_vec()) {
                        Ok(text) => Some(Ok(DuplexMessage::Text(text))),
                        Err(_) => Some(Err(ChannelError::Protocol(
                            "duplex text frame is not valid utf-8".into(),
                        ))),
                    }
                }
            }
            Some(Err(e)) => {
                self.finished = true;
                self.tracker.release_unconsumed();
                if let Some(cb) = self.on_finish.take() {
                    cb();
                }
                Some(Err(e))
            }
            None => {
                self.finished = true;
                self.tracker.release_unconsumed();
                if let Some(cb) = on_finish_take(&mut self.on_finish) {
                    cb();
                }
                None
            }
        }
    }
}

fn on_finish_take(slot: &mut Option<Arc<dyn Fn() + Send + Sync>>) -> Option<Arc<dyn Fn() + Send + Sync>> {
    slot.take()
}

impl Drop for ChannelDuplexReceiver {
    fn drop(&mut self) {
        if !self.finished {
            self.finished = true;
            self.tracker.release_unconsumed();
            if !self.send_closed.load(Ordering::Acquire) {
                self.writer
                    .send_reset(self.stream_id, RESET_CANCELLED, "duplex dropped".into());
            }
            if let Some(cb) = self.on_finish.take() {
                cb();
            }
        }
    }
}

pub struct ChannelDuplex {
    sender: ChannelDuplexSender,
    receiver: ChannelDuplexReceiver,
}

impl ChannelDuplex {
    pub(crate) fn new(
        stream_id: u32,
        writer: MuxWriter,
        rx: mpsc::UnboundedReceiver<Result<MuxIncomingItem, ChannelError>>,
        tracker: Arc<RecvWindowTracker>,
        max_frame_size: usize,
        on_finish: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let send_closed = Arc::new(AtomicBool::new(false));
        Self {
            sender: ChannelDuplexSender {
                stream_id,
                writer: writer.clone(),
                max_frame_size,
                closed: send_closed.clone(),
            },
            receiver: ChannelDuplexReceiver {
                stream_id,
                rx,
                writer,
                tracker,
                finished: false,
                send_closed,
                on_finish,
            },
        }
    }

    pub async fn send(&self, msg: DuplexMessage) -> Result<(), ChannelError> {
        self.sender.send(msg).await
    }

    pub async fn recv(&mut self) -> Option<Result<DuplexMessage, ChannelError>> {
        self.receiver.recv().await
    }

    pub async fn close(&self) -> Result<(), ChannelError> {
        self.sender.close().await
    }

    pub fn split(self) -> (ChannelDuplexSender, ChannelDuplexReceiver) {
        (self.sender, self.receiver)
    }
}

pub(crate) struct WriterTaskParams {
    pub use_zstd: bool,
    pub use_hdr_dict: bool,
    pub max_frame_size: u32,
    pub stats: Arc<StatsCounters>,
    pub flow: Arc<SendFlowControl>,
    pub closed: Arc<AtomicBool>,
}

pub(crate) fn spawn_writer_task<W: AsyncWrite + Unpin + Send + 'static>(
    mut writer: W,
    mut data_rx: mpsc::Receiver<WriterFrame>,
    control: Arc<ControlQueue>,
    params: WriterTaskParams,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut recent_resets_order: VecDeque<u32> = VecDeque::new();
        let mut recent_resets_set: HashSet<u32> = HashSet::new();

        let record_reset = |stream_id: u32,
                            order: &mut VecDeque<u32>,
                            set: &mut HashSet<u32>| {
            if stream_id != 0 && set.insert(stream_id) {
                if order.len() >= MAX_RECENT_RESETS
                    && let Some(oldest) = order.pop_front()
                {
                    set.remove(&oldest);
                }
                order.push_back(stream_id);
            }
        };

        loop {
            if let Some(action) = control.take_next() {
                match action {
                    ControlAction::Frame(frame) => {
                        if matches!(frame.body, FrameBody::Reset(_)) {
                            record_reset(
                                frame.stream_id,
                                &mut recent_resets_order,
                                &mut recent_resets_set,
                            );
                        }
                        let opts = EncodeOptions {
                            use_zstd: params.use_zstd,
                            use_hdr_dict: params.use_hdr_dict,
                            compressible: false,
                            max_frame_size: params.max_frame_size,
                        };
                        match write_frame(&mut writer, &frame, opts).await {
                            Ok((raw_len, wire_len)) => {
                                params
                                    .stats
                                    .tx_raw_bytes
                                    .fetch_add(raw_len as u64, Ordering::Relaxed);
                                params
                                    .stats
                                    .tx_wire_bytes
                                    .fetch_add(wire_len as u64, Ordering::Relaxed);
                            }
                            Err(_) => break,
                        }
                        continue;
                    }
                    ControlAction::Shutdown => {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            writer.shutdown(),
                        )
                        .await;
                        break;
                    }
                }
            }

            tokio::select! {
                biased;
                _ = control.notify.notified() => {
                    continue;
                }
                maybe_item = data_rx.recv() => {
                    let Some(WriterFrame { frame, compressible }) = maybe_item else {
                        break;
                    };
                    if frame.stream_id != 0 && recent_resets_set.contains(&frame.stream_id) {
                        if let FrameBody::Data(ref d) = frame.body
                            && let Ok(len) = u32::try_from(d.len())
                            && len > 0
                        {
                            params.flow.add_window(0, len);
                        }
                        continue;
                    }
                    let opts = EncodeOptions {
                        use_zstd: params.use_zstd,
                        use_hdr_dict: params.use_hdr_dict,
                        compressible,
                        max_frame_size: params.max_frame_size,
                    };
                    match write_frame(&mut writer, &frame, opts).await {
                        Ok((raw_len, wire_len)) => {
                            params
                                .stats
                                .tx_raw_bytes
                                .fetch_add(raw_len as u64, Ordering::Relaxed);
                            params
                                .stats
                                .tx_wire_bytes
                                .fetch_add(wire_len as u64, Ordering::Relaxed);
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        params.closed.store(true, Ordering::Release);
        params.flow.close_all();
    })
}

pub(crate) async fn pump_outgoing_body(
    stream_id: u32,
    mut body: ChannelBody,
    writer: MuxWriter,
    compressible: bool,
    max_frame_size: usize,
) {
    while let Some(item) = body.next().await {
        match item {
            Ok(chunk) => {
                if writer
                    .send_data_chunked(
                        stream_id,
                        chunk,
                        0,
                        false,
                        compressible,
                        max_frame_size,
                    )
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Err(err) => {
                writer.send_reset(stream_id, RESET_CANCELLED, err.to_string());
                return;
            }
        }
    }
    let _ = writer
        .send_frame(
            Frame {
                stream_id,
                flags: FLAG_FIN,
                body: FrameBody::Data(Bytes::new()),
            },
            false,
        )
        .await;
}

pub(crate) fn spawn_ping_responder(writer: &MuxWriter, nonce: [u8; 8]) {
    writer.send_pong(nonce);
}

pub(crate) fn validate_window_defaults(stream_win: u32, conn_win: u32) -> (u32, u32) {
    let sw = if stream_win == 0 {
        DEFAULT_STREAM_WINDOW
    } else {
        stream_win
    };
    let cw = if conn_win == 0 {
        DEFAULT_CONN_WINDOW
    } else {
        conn_win
    };
    (sw, cw)
}

pub(crate) fn effective_max_frame(a: u32, b: u32) -> u32 {
    a.min(b).clamp(4096, DEFAULT_MAX_FRAME_SIZE)
}

pub(crate) async fn read_next_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_frame_size: u32,
    stats: &StatsCounters,
) -> Result<Option<Frame>, ChannelError> {
    match read_frame(reader, max_frame_size).await? {
        Some((frame, raw_len, wire_len)) => {
            stats
                .rx_raw_bytes
                .fetch_add(raw_len as u64, Ordering::Relaxed);
            stats
                .rx_wire_bytes
                .fetch_add(wire_len as u64, Ordering::Relaxed);
            Ok(Some(frame))
        }
        None => Ok(None),
    }
}

pub(crate) fn make_ping_nonce() -> [u8; 8] {
    let mut nonce = [0u8; 8];
    if getrandom::getrandom(&mut nonce).is_err() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        nonce = now.to_be_bytes();
    }
    nonce
}

pub(crate) fn send_initial_hello_error_check(
    peer_hello: &HelloPayload,
) -> Result<HelloInfo, ChannelError> {
    if peer_hello.max_frame_size < 1024 {
        return Err(ChannelError::Protocol("peer max_frame_size too small".into()));
    }
    Ok(HelloInfo::from(peer_hello.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recv_window_refunds_unconsumed_without_stealing_other_stream_unacked() {
        let (data_tx, _data_rx) = mpsc::channel(WRITER_DATA_QUEUE_CAPACITY);
        let control = ControlQueue::new();
        let flow = Arc::new(SendFlowControl::new(1000));
        let closed = Arc::new(AtomicBool::new(false));
        let writer = MuxWriter::new(data_tx, control.clone(), flow, closed);
        let conn = Arc::new(ConnRecvWindow::new(1000));

        let t1 = RecvWindowTracker::new(1, 500, conn.clone(), writer.clone());
        let t2 = RecvWindowTracker::new(3, 500, conn.clone(), writer);

        assert_eq!(t1.on_receive(300).unwrap(), true);
        t1.on_consume(200);
        assert_eq!(conn.remaining(), 700);
        assert_eq!(conn.total_unacked(), 200);

        assert_eq!(t2.on_receive(250).unwrap(), true);
        t2.on_consume(150);
        assert_eq!(conn.remaining(), 450);
        assert_eq!(conn.total_unacked(), 350);

        t1.release_unconsumed();
        assert_eq!(conn.remaining(), 750);
        assert_eq!(conn.total_unacked(), 150);
        match control.take_next() {
            Some(ControlAction::Frame(Frame {
                stream_id: 0,
                body: FrameBody::WindowUpdate(delta),
                ..
            })) => assert_eq!(delta, 300),
            other => panic!("expected conn WindowUpdate(300), got {:?}", other.is_some()),
        }

        t1.release_unconsumed();
        assert_eq!(conn.remaining(), 750);
        assert!(control.take_next().is_none());

        assert_eq!(t1.on_receive(50).unwrap(), false);
        assert_eq!(conn.remaining(), 750);
        match control.take_next() {
            Some(ControlAction::Frame(Frame {
                stream_id: 0,
                body: FrameBody::WindowUpdate(delta),
                ..
            })) => assert_eq!(delta, 50),
            other => panic!("expected orphan WindowUpdate(50), got {:?}", other.is_some()),
        }

        t2.release_unconsumed();
        assert_eq!(conn.remaining(), 1000);
        assert_eq!(conn.total_unacked(), 0);
        match control.take_next() {
            Some(ControlAction::Frame(Frame {
                stream_id: 0,
                body: FrameBody::WindowUpdate(delta),
                ..
            })) => assert_eq!(delta, 250),
            other => panic!("expected conn WindowUpdate(250), got {:?}", other.is_some()),
        }
    }
}
