use crate::{
    AppState,
    access_api::Access,
    web::{ListenerMeta, WebConfig},
};
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes, HttpBody as _},
    extract::{
        ConnectInfo, State,
        ws::{Message as AxumMessage, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{Sink, Stream};
use http_body_util::BodyExt as _;
#[cfg(unix)]
use muteki_channel::UnixChannelListener;
use muteki_channel::{
    BoxFuture, ChannelDuplex, ChannelEndpoint, ChannelError, ChannelHandler, ChannelRequest,
    ChannelResponse, DEFAULT_CHUNK_SIZE, PeerContext, QuicListener, Server, ServerConfig,
    TcpChannelListener, TlsCertMaterial, TlsChannelListener, WsByteStream, WsFrame, WsMessage,
    error::RESET_UNAUTHORIZED, load_or_generate_cert, sha256_fingerprint,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_stream::wrappers::ReceiverStream;
use tower::ServiceExt as _;

const COLLECTION: &str = "channel_config";
const KEY: &str = "listener";

#[derive(Clone, Debug)]
pub struct ChannelRequestMeta {
    pub is_in_process: bool,
    pub transport: &'static str,
    pub desktop_control_authorized: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RemoteChannelConfig {
    pub enabled: bool,
    pub listen: String,
    pub transport: String,
    #[serde(default)]
    pub public_host: Option<String>,
}

impl Default for RemoteChannelConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            listen: "0.0.0.0:9443".to_owned(),
            transport: "auto".to_owned(),
            public_host: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteChannelUris {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ws: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tcp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unix: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemotePairingUri {
    pub host: String,
    pub kind: String,
    pub uris: RemoteChannelUris,
    pub preferred_uri: String,
    pub deep_link: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteChannelStatus {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub transports: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cert_sha256: Option<String>,
    pub active_clients: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_host: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lan_ips: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uris: Option<RemoteChannelUris>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairing_uris: Vec<RemotePairingUri>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ChannelRuntimeOptions {
    pub state_dir: Option<PathBuf>,
    pub desktop_control_token: Option<String>,
    pub ui_port: Option<u16>,
    pub ui_https: bool,
    pub unix_path: Option<PathBuf>,
    pub cert_path: Option<PathBuf>,
    pub key_path: Option<PathBuf>,
}

#[derive(Clone)]
pub struct RemoteChannelContext {
    pub state_dir: PathBuf,
    pub state: Arc<AppState>,
    pub access: Arc<Access>,
    pub router: Router,
    pub desktop_control_token: Option<String>,
    pub ui_port: Option<u16>,
    pub ui_https: bool,
    pub unix_path: Option<PathBuf>,
    pub cert_path: Option<PathBuf>,
    pub key_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct RunningMeta {
    bound_addr: Option<SocketAddr>,
    transports: Vec<String>,
    public_host: Option<String>,
    pin_sha256: Option<[u8; 32]>,
    ui_port: Option<u16>,
    ui_https: bool,
    unix_path: Option<PathBuf>,
}

struct RunningListeners {
    stop: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

#[derive(Default)]
pub struct RemoteChannelManager {
    slot: tokio::sync::Mutex<Option<RunningListeners>>,
    status: Mutex<RemoteChannelStatus>,
    running_meta: Mutex<Option<RunningMeta>>,
    active_clients: Arc<AtomicUsize>,
    router_slot: OnceLock<Router>,
    runtime_options: Mutex<ChannelRuntimeOptions>,
}

struct ActiveClientGuard(Arc<AtomicUsize>);

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub struct ServerChannelHandler {
    router: Router,
    state: Arc<AppState>,
    access: Arc<Access>,
    default_cookie: Option<HeaderValue>,
    default_bearer: Option<HeaderValue>,
}

impl ServerChannelHandler {
    pub fn new(router: Router, state: Arc<AppState>, access: Arc<Access>) -> Self {
        Self {
            router,
            state,
            access,
            default_cookie: None,
            default_bearer: None,
        }
    }

    pub fn with_upgrade_headers(mut self, headers: &HeaderMap) -> Self {
        if let Some(auth) = headers.get(header::AUTHORIZATION) {
            self.default_bearer = Some(auth.clone());
        }
        let cookies: Vec<String> = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_owned))
            .collect();
        if !cookies.is_empty()
            && let Ok(joined) = HeaderValue::from_str(&cookies.join("; "))
        {
            self.default_cookie = Some(joined);
        }
        self
    }

    async fn apply_auth_headers(&self, ctx: &PeerContext, headers: &mut HeaderMap) {
        if !headers.contains_key(header::AUTHORIZATION) {
            let token = ctx.auth_token.read().await.clone();
            if let Some(token) = token.filter(|t| !t.is_empty())
                && let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}"))
            {
                headers.insert(header::AUTHORIZATION, val);
            } else if let Some(bearer) = &self.default_bearer {
                headers.insert(header::AUTHORIZATION, bearer.clone());
            } else if !headers.contains_key(header::COOKIE)
                && let Some(cookie) = &self.default_cookie
            {
                headers.insert(header::COOKIE, cookie.clone());
            }
        }
    }
}

enum DuplexRoute {
    WorkspaceTerminal {
        thread_id: String,
        session_id: String,
    },
    RunTerminal {
        run_id: String,
    },
}

fn parse_duplex_route(route_path: &str) -> Option<DuplexRoute> {
    let parts: Vec<&str> = route_path.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["api", "threads", tid, "workspace", "terminal", "sessions", sid, "stream"]
            if !tid.is_empty() && !sid.is_empty() =>
        {
            Some(DuplexRoute::WorkspaceTerminal {
                thread_id: (*tid).to_owned(),
                session_id: (*sid).to_owned(),
            })
        }
        ["api", "runs", run_id, "terminal"] if !run_id.is_empty() => {
            Some(DuplexRoute::RunTerminal {
                run_id: (*run_id).to_owned(),
            })
        }
        _ => None,
    }
}

impl ChannelHandler for ServerChannelHandler {
    fn handle_request(
        &self,
        ctx: PeerContext,
        req: ChannelRequest,
    ) -> BoxFuture<'_, Result<ChannelResponse, ChannelError>> {
        Box::pin(async move {
            let uri: Uri = req
                .path_and_query
                .parse()
                .map_err(|e| ChannelError::Protocol(format!("invalid request uri: {e}")))?;
            let (body_tx, body_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
            let mut req_body = req.body;
            tokio::spawn(async move {
                use futures_util::StreamExt as _;
                loop {
                    let item = tokio::select! {
                        biased;
                        _ = body_tx.closed() => break,
                        next = req_body.next() => match next {
                            Some(item) => item,
                            None => break,
                        },
                    };
                    let mapped = match item {
                        Ok(bytes) => Ok(bytes),
                        Err(err) => Err(std::io::Error::other(err.to_string())),
                    };
                    if body_tx.send(mapped).await.is_err() {
                        break;
                    }
                }
            });
            let body = Body::from_stream(ReceiverStream::new(body_rx));

            let mut http_req = axum::http::Request::builder()
                .method(req.method)
                .uri(uri)
                .body(body)
                .map_err(|e| ChannelError::Protocol(format!("build http request failed: {e}")))?;

            *http_req.headers_mut() = req.headers;
            self.apply_auth_headers(&ctx, http_req.headers_mut()).await;

            let peer = ctx
                .peer_addr
                .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
            http_req.extensions_mut().insert(ConnectInfo(peer));
            http_req.extensions_mut().insert(ChannelRequestMeta {
                is_in_process: ctx.is_in_process,
                transport: ctx.transport,
                desktop_control_authorized: ctx.desktop_control_authorized,
            });
            http_req.extensions_mut().insert(ListenerMeta {
                ui: false,
                https: false,
                loopback_ui: false,
            });

            let response = self
                .router
                .clone()
                .oneshot(http_req)
                .await
                .map_err(|e| ChannelError::Handler(format!("router error: {e}")))?;

            let (parts, mut body) = response.into_parts();
            let is_sse = parts
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("text/event-stream"));

            if !is_sse
                && let Some(exact) = body.size_hint().exact()
                && exact <= DEFAULT_CHUNK_SIZE as u64
            {
                let collected = body
                    .collect()
                    .await
                    .map_err(|e| ChannelError::Handler(format!("response body read failed: {e}")))?
                    .to_bytes();
                return Ok(ChannelResponse::bytes(parts.status, parts.headers, collected));
            }

            let (tx, rx) = mpsc::channel::<Result<Bytes, ChannelError>>(32);
            tokio::spawn(async move {
                loop {
                    let frame_res = tokio::select! {
                        biased;
                        _ = tx.closed() => return,
                        next = body.frame() => match next {
                            Some(res) => res,
                            None => return,
                        },
                    };
                    match frame_res {
                        Ok(frame) => {
                            if let Ok(mut data) = frame.into_data() {
                                while !data.is_empty() {
                                    let n = data.len().min(DEFAULT_CHUNK_SIZE);
                                    let chunk = data.split_to(n);
                                    if tx.send(Ok(chunk)).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(ChannelError::Handler(err.to_string()))).await;
                            return;
                        }
                    }
                }
            });
            Ok(ChannelResponse::stream(parts.status, parts.headers, rx))
        })
    }

    fn handle_duplex(
        &self,
        ctx: PeerContext,
        path: String,
        mut headers: HeaderMap,
        duplex: ChannelDuplex,
    ) -> BoxFuture<'_, Result<(), ChannelError>> {
        Box::pin(async move {
            let (route_path, query) = match path.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (path.as_str(), None),
            };
            let route = parse_duplex_route(route_path).ok_or_else(|| {
                ChannelError::InvalidEndpoint(format!("unsupported duplex path: {route_path}"))
            })?;
            self.apply_auth_headers(&ctx, &mut headers).await;
            let binding = crate::access_api::authorize_channel_duplex(
                &self.access,
                &headers,
                route_path,
                query,
            )
            .map_err(|(_, msg)| ChannelError::Reset {
                code: RESET_UNAUTHORIZED,
                message: msg,
            })?;

            match route {
                DuplexRoute::WorkspaceTerminal {
                    thread_id,
                    session_id,
                } => {
                    crate::terminal::attach_channel(
                        self.state.clone(),
                        self.access.clone(),
                        binding,
                        thread_id,
                        session_id,
                        duplex,
                    )
                    .await;
                    Ok(())
                }
                DuplexRoute::RunTerminal { run_id } => {
                    crate::runs::attach_run_terminal_channel(self.state.clone(), run_id, duplex)
                        .await;
                    Ok(())
                }
            }
        })
    }
}

struct AxumWsMessage(AxumMessage);

impl WsMessage for AxumWsMessage {
    fn into_ws_frame(self) -> WsFrame {
        match self.0 {
            AxumMessage::Binary(b) => WsFrame::Binary(b),
            AxumMessage::Text(t) => WsFrame::Text(t.to_string()),
            AxumMessage::Ping(p) => WsFrame::Ping(p),
            AxumMessage::Pong(p) => WsFrame::Pong(p),
            AxumMessage::Close(_) => WsFrame::Close,
        }
    }

    fn from_binary(data: Bytes) -> Self {
        Self(AxumMessage::Binary(data))
    }

    fn close_message() -> Self {
        Self(AxumMessage::Close(None))
    }
}

struct AxumWsAdapter(WebSocket);

impl Stream for AxumWsAdapter {
    type Item = Result<AxumWsMessage, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.0)
            .poll_next(cx)
            .map(|opt| opt.map(|res| res.map(AxumWsMessage)))
    }
}

impl Sink<AxumWsMessage> for AxumWsAdapter {
    type Error = axum::Error;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.0).poll_ready(cx)
    }

    fn start_send(mut self: Pin<&mut Self>, item: AxumWsMessage) -> Result<(), Self::Error> {
        Pin::new(&mut self.0).start_send(item.0)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.0).poll_close(cx)
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn load_custom_cert(cert_path: &Path, key_path: &Path) -> Result<TlsCertMaterial, String> {
    let cert_pem = std::fs::read_to_string(cert_path)
        .map_err(|e| format!("Failed to read channel cert {}: {e}", cert_path.display()))?;
    let key_pem = std::fs::read_to_string(key_path)
        .map_err(|e| format!("Failed to read channel key {}: {e}", key_path.display()))?;
    let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
        .map_err(|e| format!("Invalid channel cert PEM: {e}"))?
        .as_ref()
        .to_vec();
    PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|e| format!("Invalid channel key PEM: {e}"))?;
    let fp = sha256_fingerprint(&cert_der);
    let fp_hex = hex_lower(&fp);
    Ok(TlsCertMaterial {
        cert_pem,
        key_pem,
        cert_der,
        fingerprint_sha256: fp,
        fingerprint_hex: fp_hex,
    })
}

fn format_host_for_uri(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

pub fn validate_config(raw: &RemoteChannelConfig) -> Result<(RemoteChannelConfig, SocketAddr), String> {
    let transport = raw.transport.trim().to_ascii_lowercase();
    if !matches!(transport.as_str(), "auto" | "tls" | "quic" | "tcp") {
        return Err("transport must be one of: auto, tls, quic, tcp".to_owned());
    }
    let listen = raw.listen.trim().to_owned();
    let addr: SocketAddr = listen
        .parse()
        .map_err(|_| "Listen address must be IP:port, for example 0.0.0.0:9443".to_owned())?;
    let public_host = raw
        .public_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|host| {
            if host.contains("://")
                || host.chars().any(char::is_whitespace)
                || host.contains('/')
                || host.contains('@')
                || host.contains('?')
                || host.contains('#')
            {
                return Err("public_host must be a hostname or IP without scheme or path".to_owned());
            }
            Ok(host.to_owned())
        })
        .transpose()?;
    Ok((
        RemoteChannelConfig {
            enabled: raw.enabled,
            listen,
            transport,
            public_host,
        },
        addr,
    ))
}

impl RemoteChannelManager {
    pub fn set_router(&self, router: Router) {
        let _ = self.router_slot.set(router);
    }

    pub fn router(&self) -> Option<Router> {
        self.router_slot.get().cloned()
    }

    pub fn set_runtime_options(&self, options: ChannelRuntimeOptions) {
        *self.runtime_options.lock().unwrap_or_else(|e| e.into_inner()) = options;
    }

    pub fn runtime_options(&self) -> ChannelRuntimeOptions {
        self.runtime_options
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn active_clients(&self) -> usize {
        self.active_clients.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> RemoteChannelStatus {
        let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        st.active_clients = self.active_clients.load(Ordering::Relaxed);
        let lan_ips = discover_lan_ipv4_addresses();
        let meta = self
            .running_meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if st.running && let Some(meta) = meta {
            let (recommended_host, uris, pairing_uris) = build_pairing_metadata(
                meta.bound_addr,
                &meta.transports,
                meta.public_host.as_deref(),
                meta.pin_sha256,
                meta.ui_port,
                meta.ui_https,
                meta.unix_path.as_deref(),
                &lan_ips,
            );
            st.port = meta.bound_addr.map(|a| a.port());
            st.recommended_host = recommended_host;
            st.lan_ips = lan_ips;
            st.uris = Some(uris);
            st.pairing_uris = pairing_uris;
        } else {
            st.lan_ips = lan_ips;
        }
        st
    }

    fn record_status(&self, st: RemoteChannelStatus) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = st;
    }

    fn set_running_meta(&self, meta: Option<RunningMeta>) {
        *self.running_meta.lock().unwrap_or_else(|e| e.into_inner()) = meta;
    }

    pub fn load_config(state: &AppState) -> Result<RemoteChannelConfig, String> {
        match state.store.get(COLLECTION, KEY).map_err(|e| e.to_string())? {
            Some(value) => serde_json::from_value(value).map_err(|e| e.to_string()),
            None => Ok(RemoteChannelConfig::default()),
        }
    }

    pub fn save_config(state: &AppState, config: &RemoteChannelConfig) -> Result<(), String> {
        let value = serde_json::to_value(config).map_err(|e| e.to_string())?;
        state
            .store
            .put(COLLECTION, KEY, &value)
            .map_err(|e| e.to_string())
    }

    async fn stop_running(&self, slot: &mut Option<RunningListeners>) {
        if let Some(running) = slot.take() {
            let _ = running.stop.send(true);
            for mut task in running.tasks {
                if tokio::time::timeout(Duration::from_secs(3), &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                }
            }
        }
    }

    pub async fn shutdown(&self) {
        let mut slot = self.slot.lock().await;
        self.stop_running(&mut slot).await;
        self.set_running_meta(None);
        self.record_status(RemoteChannelStatus::default());
    }

    pub async fn apply(
        &self,
        ctx: &RemoteChannelContext,
        raw_config: &RemoteChannelConfig,
    ) -> Result<RemoteChannelStatus, String> {
        self.set_runtime_options(ChannelRuntimeOptions {
            state_dir: Some(ctx.state_dir.clone()),
            desktop_control_token: ctx.desktop_control_token.clone(),
            ui_port: ctx.ui_port,
            ui_https: ctx.ui_https,
            unix_path: ctx.unix_path.clone(),
            cert_path: ctx.cert_path.clone(),
            key_path: ctx.key_path.clone(),
        });

        let (config, requested_addr) = validate_config(raw_config)?;
        let mut slot = self.slot.lock().await;
        self.stop_running(&mut slot).await;
        self.set_running_meta(None);
        let lan_ips = discover_lan_ipv4_addresses();

        if !config.enabled && ctx.unix_path.is_none() {
            ctx.access.set_remote_channel_exposed(false);
            let st = RemoteChannelStatus {
                running: false,
                listen: Some(config.listen),
                active_clients: self.active_clients(),
                lan_ips,
                ..RemoteChannelStatus::default()
            };
            self.record_status(st.clone());
            return Ok(st);
        }

        if config.enabled && !requested_addr.ip().is_loopback() {
            let auth_ok = ctx
                .access
                .enabled()
                .map_err(|(_, Json(v))| v["error"]["message"].as_str().unwrap_or("访问配置不可用").to_owned())?;
            if !auth_ok {
                ctx.access.set_remote_channel_exposed(false);
                let msg = "非本机监听必须先在访问设置中启用访问密码。".to_owned();
                self.record_status(RemoteChannelStatus {
                    running: false,
                    listen: Some(config.listen),
                    active_clients: self.active_clients(),
                    lan_ips,
                    error: Some(msg.clone()),
                    ..RemoteChannelStatus::default()
                });
                return Err(msg);
            }
        }

        let need_tls = config.enabled && matches!(config.transport.as_str(), "auto" | "tls" | "quic");
        let material = if need_tls {
            let mat = match (ctx.cert_path.as_deref(), ctx.key_path.as_deref()) {
                (Some(cert), Some(key)) => load_custom_cert(cert, key),
                (None, None) => {
                    let mut sans: Vec<String> = config.public_host.iter().cloned().collect();
                    for ip in &lan_ips {
                        if !sans.iter().any(|existing| existing == ip) {
                            sans.push(ip.clone());
                        }
                    }
                    load_or_generate_cert(&ctx.state_dir.join("_secrets/channel-tls"), &sans)
                        .map_err(|e| format!("Failed to initialize channel TLS certificate: {e}"))
                }
                _ => Err("Both channel cert and key paths must be supplied together".to_owned()),
            };
            match mat {
                Ok(m) => Some(m),
                Err(msg) => {
                    self.record_status(RemoteChannelStatus {
                        running: false,
                        listen: Some(config.listen),
                        active_clients: self.active_clients(),
                        lan_ips,
                        error: Some(msg.clone()),
                        ..RemoteChannelStatus::default()
                    });
                    return Err(msg);
                }
            }
        } else {
            None
        };

        let handler = Arc::new(ServerChannelHandler::new(
            ctx.router.clone(),
            ctx.state.clone(),
            ctx.access.clone(),
        ));
        let (stop_tx, stop_rx) = watch::channel(false);
        let mut tasks = Vec::new();
        let mut transports = Vec::new();
        let mut bound_addr: Option<SocketAddr> = None;

        if config.enabled {
            let bind_res: Result<(), String> = async {
                match config.transport.as_str() {
                    "auto" => {
                        let mat = material.as_ref().expect("tls material");
                        let tls_listener = TlsChannelListener::bind(requested_addr, mat)
                            .await
                            .map_err(|e| format!("Failed to bind TLS listener on {requested_addr}: {e}"))?;
                        let actual = tls_listener.local_addr();
                        let quic_listener = QuicListener::bind(actual, mat)
                            .map_err(|e| format!("Failed to bind QUIC listener on {actual}: {e}"))?;
                        bound_addr = Some(actual);
                        transports.push("quic".to_owned());
                        transports.push("tls".to_owned());
                        tasks.push(spawn_tls_accept_loop(
                            tls_listener,
                            handler.clone(),
                            self.active_clients.clone(),
                            ctx.desktop_control_token.clone(),
                            stop_rx.clone(),
                        ));
                        tasks.push(spawn_quic_accept_loop(
                            quic_listener,
                            handler.clone(),
                            self.active_clients.clone(),
                            ctx.desktop_control_token.clone(),
                            stop_rx.clone(),
                        ));
                    }
                    "tls" => {
                        let mat = material.as_ref().expect("tls material");
                        let tls_listener = TlsChannelListener::bind(requested_addr, mat)
                            .await
                            .map_err(|e| format!("Failed to bind TLS listener on {requested_addr}: {e}"))?;
                        bound_addr = Some(tls_listener.local_addr());
                        transports.push("tls".to_owned());
                        tasks.push(spawn_tls_accept_loop(
                            tls_listener,
                            handler.clone(),
                            self.active_clients.clone(),
                            ctx.desktop_control_token.clone(),
                            stop_rx.clone(),
                        ));
                    }
                    "quic" => {
                        let mat = material.as_ref().expect("tls material");
                        let quic_listener = QuicListener::bind(requested_addr, mat)
                            .map_err(|e| format!("Failed to bind QUIC listener on {requested_addr}: {e}"))?;
                        bound_addr = Some(quic_listener.local_addr());
                        transports.push("quic".to_owned());
                        tasks.push(spawn_quic_accept_loop(
                            quic_listener,
                            handler.clone(),
                            self.active_clients.clone(),
                            ctx.desktop_control_token.clone(),
                            stop_rx.clone(),
                        ));
                    }
                    "tcp" => {
                        let tcp_listener = TcpChannelListener::bind(requested_addr)
                            .await
                            .map_err(|e| format!("Failed to bind TCP listener on {requested_addr}: {e}"))?;
                        bound_addr = Some(tcp_listener.local_addr());
                        transports.push("tcp".to_owned());
                        tasks.push(spawn_tcp_accept_loop(
                            tcp_listener,
                            handler.clone(),
                            self.active_clients.clone(),
                            ctx.desktop_control_token.clone(),
                            stop_rx.clone(),
                        ));
                    }
                    _ => unreachable!(),
                }
                Ok(())
            }
            .await;

            if let Err(msg) = bind_res {
                let _ = stop_tx.send(true);
                for task in tasks {
                    task.abort();
                }
                ctx.access.set_remote_channel_exposed(false);
                self.record_status(RemoteChannelStatus {
                    running: false,
                    listen: Some(config.listen),
                    active_clients: self.active_clients(),
                    lan_ips,
                    error: Some(msg.clone()),
                    ..RemoteChannelStatus::default()
                });
                return Err(msg);
            }
        }

        #[cfg(unix)]
        let bound_unix_path: Option<PathBuf> = if let Some(unix_path) = ctx.unix_path.as_ref() {
            match UnixChannelListener::bind(unix_path) {
                Ok(unix_listener) => {
                    let path = unix_listener.path().to_path_buf();
                    transports.push("unix".to_owned());
                    tasks.push(spawn_unix_accept_loop(
                        unix_listener,
                        handler,
                        self.active_clients.clone(),
                        ctx.desktop_control_token.clone(),
                        stop_rx,
                    ));
                    Some(path)
                }
                Err(err) => {
                    let _ = stop_tx.send(true);
                    for task in tasks {
                        task.abort();
                    }
                    let msg = format!("Failed to bind Unix channel {}: {err}", unix_path.display());
                    ctx.access.set_remote_channel_exposed(false);
                    self.record_status(RemoteChannelStatus {
                        running: false,
                        listen: Some(config.listen),
                        active_clients: self.active_clients(),
                        lan_ips,
                        error: Some(msg.clone()),
                        ..RemoteChannelStatus::default()
                    });
                    return Err(msg);
                }
            }
        } else {
            None
        };
        #[cfg(not(unix))]
        let bound_unix_path: Option<PathBuf> = None;

        *slot = Some(RunningListeners {
            stop: stop_tx,
            tasks,
        });

        let exposed = config.enabled && bound_addr.is_some_and(|a| !a.ip().is_loopback());
        ctx.access.set_remote_channel_exposed(exposed);

        let pin_sha256 = material.as_ref().map(|m| m.fingerprint_sha256);
        let cert_sha256 = material
            .as_ref()
            .map(|m| format!("sha256:{}", m.fingerprint_hex));
        let (recommended_host, uris, pairing_uris) = build_pairing_metadata(
            bound_addr,
            &transports,
            config.public_host.as_deref(),
            pin_sha256,
            ctx.ui_port,
            ctx.ui_https,
            bound_unix_path.as_deref(),
            &lan_ips,
        );
        self.set_running_meta(Some(RunningMeta {
            bound_addr,
            transports: transports.clone(),
            public_host: config.public_host.clone(),
            pin_sha256,
            ui_port: ctx.ui_port,
            ui_https: ctx.ui_https,
            unix_path: bound_unix_path,
        }));
        let status = RemoteChannelStatus {
            running: true,
            listen: bound_addr.map(|a| a.to_string()).or(Some(config.listen)),
            port: bound_addr.map(|a| a.port()),
            transports,
            cert_sha256,
            active_clients: self.active_clients(),
            recommended_host,
            lan_ips,
            uris: Some(uris),
            pairing_uris,
            error: None,
        };
        self.record_status(status.clone());
        Ok(status)
    }
}

fn is_routable_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !ip.is_documentation()
}

fn default_route_ipv4() -> Option<std::net::Ipv4Addr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    for probe in ["8.8.8.8:80", "192.168.0.1:80", "10.0.0.1:80"] {
        if sock.connect(probe).is_ok()
            && let Ok(local) = sock.local_addr()
            && let std::net::IpAddr::V4(v4) = local.ip()
            && is_routable_lan_ipv4(v4)
        {
            return Some(v4);
        }
    }
    None
}

fn interface_priority(ifname: &str, is_point_to_point: bool, ip: std::net::Ipv4Addr) -> u8 {
    let lower = ifname.to_ascii_lowercase();
    let is_virtual = [
        "utun", "awdl", "llw", "bridge", "docker", "veth", "br-", "virbr", "vmnet", "vboxnet",
        "anpi", "ap", "tun", "tap", "wg", "tailscale", "lo", "feth", "gif", "stf", "ipsec", "ppp",
        "vnic", "vmenet", "zt",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix));
    let is_physical = ["en", "eth", "wlan", "wlp", "enp", "wl"]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    let is_cgnat = ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64;
    if !is_point_to_point && !is_virtual && is_physical && ip.is_private() {
        0
    } else if !is_point_to_point && !is_virtual && ip.is_private() {
        1
    } else if !is_point_to_point && !is_virtual && is_physical {
        2
    } else if !is_point_to_point && !is_virtual {
        3
    } else if is_cgnat {
        4
    } else {
        5
    }
}

fn rank_lan_ipv4_candidates(
    entries: &[(String, bool, std::net::Ipv4Addr)],
    default_route: Option<std::net::Ipv4Addr>,
) -> Vec<String> {
    let mut ranked: Vec<(u8, u8, std::net::Ipv4Addr)> = entries
        .iter()
        .filter(|(_, _, ip)| is_routable_lan_ipv4(*ip))
        .map(|(name, is_p2p, ip)| {
            let tier = interface_priority(name, *is_p2p, *ip);
            let tiebreak = u8::from(default_route != Some(*ip));
            (tier, tiebreak, *ip)
        })
        .collect();
    ranked.sort_by_key(|(tier, tiebreak, ip)| (*tier, *tiebreak, ip.octets()));

    let mut out = Vec::new();
    for (_, _, ip) in ranked {
        let text = ip.to_string();
        if !out.iter().any(|existing| existing == &text) {
            out.push(text);
        }
    }
    if out.is_empty()
        && let Some(primary) = default_route.filter(|ip| is_routable_lan_ipv4(*ip))
    {
        out.push(primary.to_string());
    }
    out
}

pub fn discover_lan_ipv4_addresses() -> Vec<String> {
    let mut entries: Vec<(String, bool, std::net::Ipv4Addr)> = Vec::new();
    #[cfg(unix)]
    {
        let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
        let rc = unsafe { libc::getifaddrs(&mut addrs) };
        if rc == 0 && !addrs.is_null() {
            let mut cursor = addrs;
            while !cursor.is_null() {
                let node = unsafe { &*cursor };
                let up = (node.ifa_flags & (libc::IFF_UP as u32)) != 0;
                let loopback = (node.ifa_flags & (libc::IFF_LOOPBACK as u32)) != 0;
                let point_to_point = (node.ifa_flags & (libc::IFF_POINTOPOINT as u32)) != 0;
                if up && !loopback && !node.ifa_addr.is_null() {
                    let family = unsafe { (*node.ifa_addr).sa_family as i32 };
                    if family == libc::AF_INET {
                        let sin = unsafe {
                            std::ptr::read_unaligned(node.ifa_addr.cast::<libc::sockaddr_in>())
                        };
                        let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        if is_routable_lan_ipv4(ip) {
                            let name = if node.ifa_name.is_null() {
                                String::new()
                            } else {
                                unsafe { std::ffi::CStr::from_ptr(node.ifa_name) }
                                    .to_string_lossy()
                                    .into_owned()
                            };
                            entries.push((name, point_to_point, ip));
                        }
                    }
                }
                cursor = node.ifa_next;
            }
            unsafe {
                libc::freeifaddrs(addrs);
            }
        }
    }
    rank_lan_ipv4_candidates(&entries, default_route_ipv4())
}

fn format_pairing_deep_link(endpoint_uri: &str) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(endpoint_uri.as_bytes()).collect();
    format!("muteki://connect?endpoint={encoded}")
}

fn preferred_remote_uri(uris: &RemoteChannelUris) -> Option<String> {
    uris.quic
        .clone()
        .or_else(|| uris.tls.clone())
        .or_else(|| uris.wss.clone())
        .or_else(|| uris.ws.clone())
        .or_else(|| uris.tcp.clone())
}

fn build_uris_for_host(
    host: &str,
    port: u16,
    transports: &[String],
    pin: Option<[u8; 32]>,
    ui_port: Option<u16>,
    ui_https: bool,
    unix_path: Option<&Path>,
) -> RemoteChannelUris {
    let mut uris = RemoteChannelUris::default();
    if transports.iter().any(|t| t == "quic") {
        uris.quic = Some(
            ChannelEndpoint::Quic {
                host: host.to_owned(),
                port,
                pin_sha256: pin,
            }
            .to_string(),
        );
    }
    if transports.iter().any(|t| t == "tls") {
        uris.tls = Some(
            ChannelEndpoint::Tls {
                host: host.to_owned(),
                port,
                pin_sha256: pin,
            }
            .to_string(),
        );
    }
    if transports.iter().any(|t| t == "tcp") {
        uris.tcp = Some(
            ChannelEndpoint::Tcp {
                host: host.to_owned(),
                port,
            }
            .to_string(),
        );
    }
    if let Some(web_port) = ui_port {
        if ui_https {
            uris.wss = Some(format!(
                "muteki+wss://{}:{web_port}/api/channel",
                format_host_for_uri(host)
            ));
        } else {
            uris.ws = Some(format!(
                "muteki+ws://{}:{web_port}/api/channel",
                format_host_for_uri(host)
            ));
        }
    }
    if let Some(path) = unix_path {
        uris.unix = Some(
            ChannelEndpoint::Unix {
                path: path.to_path_buf(),
            }
            .to_string(),
        );
    }
    uris
}

#[allow(clippy::too_many_arguments)]
pub fn build_pairing_metadata(
    bound_addr: Option<SocketAddr>,
    transports: &[String],
    public_host: Option<&str>,
    pin: Option<[u8; 32]>,
    ui_port: Option<u16>,
    ui_https: bool,
    unix_path: Option<&Path>,
    lan_ips: &[String],
) -> (Option<String>, RemoteChannelUris, Vec<RemotePairingUri>) {
    let Some(addr) = bound_addr else {
        let mut uris = RemoteChannelUris::default();
        if let Some(path) = unix_path {
            uris.unix = Some(
                ChannelEndpoint::Unix {
                    path: path.to_path_buf(),
                }
                .to_string(),
            );
        }
        return (None, uris, Vec::new());
    };

    let clean_public = public_host.map(str::trim).filter(|h| !h.is_empty());
    let recommended = if let Some(host) = clean_public {
        host.to_owned()
    } else if addr.ip().is_unspecified() {
        lan_ips.first().cloned().unwrap_or_else(|| {
            if addr.is_ipv6() {
                "::1".to_owned()
            } else {
                "127.0.0.1".to_owned()
            }
        })
    } else {
        addr.ip().to_string()
    };

    let primary_uris = build_uris_for_host(
        &recommended,
        addr.port(),
        transports,
        pin,
        ui_port,
        ui_https,
        unix_path,
    );

    let mut host_entries: Vec<(String, &'static str)> = Vec::new();
    let push_unique = |entries: &mut Vec<(String, &'static str)>, host: String, kind: &'static str| {
        if !host.is_empty() && !entries.iter().any(|(existing, _)| existing == &host) {
            entries.push((host, kind));
        }
    };

    if let Some(host) = clean_public {
        push_unique(&mut host_entries, host.to_owned(), "public");
    }
    if addr.ip().is_unspecified() {
        for ip in lan_ips {
            push_unique(&mut host_entries, ip.clone(), "lan");
        }
        if host_entries.is_empty() {
            let fallback = if addr.is_ipv6() { "::1" } else { "127.0.0.1" };
            push_unique(&mut host_entries, fallback.to_owned(), "loopback");
        }
    } else if !addr.ip().is_loopback() {
        push_unique(&mut host_entries, addr.ip().to_string(), "lan");
    } else {
        push_unique(&mut host_entries, addr.ip().to_string(), "loopback");
    }

    let mut pairing_uris = Vec::new();
    for (host, kind) in host_entries {
        let candidate_uris = build_uris_for_host(
            &host,
            addr.port(),
            transports,
            pin,
            ui_port,
            ui_https,
            None,
        );
        if let Some(preferred_uri) = preferred_remote_uri(&candidate_uris) {
            let deep_link = format_pairing_deep_link(&preferred_uri);
            pairing_uris.push(RemotePairingUri {
                host,
                kind: kind.to_owned(),
                uris: candidate_uris,
                preferred_uri,
                deep_link,
            });
        }
    }

    (Some(recommended), primary_uris, pairing_uris)
}

fn spawn_tls_accept_loop(
    listener: TlsChannelListener,
    handler: Arc<ServerChannelHandler>,
    active_clients: Arc<AtomicUsize>,
    desktop_control_token: Option<String>,
    mut stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.wait_for(|v| *v) => break,
                res = listener.accept() => res,
            };
            match accepted {
                Ok((stream, peer_addr)) => {
                    let h = handler.clone();
                    let counter = active_clients.clone();
                    let token = desktop_control_token.clone();
                    tokio::spawn(async move {
                        counter.fetch_add(1, Ordering::Relaxed);
                        let _guard = ActiveClientGuard(counter);
                        let cfg = ServerConfig {
                            transport: "tls",
                            is_in_process: false,
                            peer_addr: Some(peer_addr),
                            desktop_control_token: token,
                            ..Default::default()
                        };
                        let _ = Server::serve(stream, h, cfg).await;
                    });
                }
                Err(err) => {
                    tracing::debug!(%err, "TLS channel accept error");
                }
            }
        }
    })
}

fn spawn_quic_accept_loop(
    listener: QuicListener,
    handler: Arc<ServerChannelHandler>,
    active_clients: Arc<AtomicUsize>,
    desktop_control_token: Option<String>,
    mut stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.wait_for(|v| *v) => break,
                res = listener.accept() => res,
            };
            match accepted {
                Ok((stream, peer_addr)) => {
                    let h = handler.clone();
                    let counter = active_clients.clone();
                    let token = desktop_control_token.clone();
                    tokio::spawn(async move {
                        counter.fetch_add(1, Ordering::Relaxed);
                        let _guard = ActiveClientGuard(counter);
                        let cfg = ServerConfig {
                            transport: "quic",
                            is_in_process: false,
                            peer_addr: Some(peer_addr),
                            desktop_control_token: token,
                            ..Default::default()
                        };
                        let _ = Server::serve(stream, h, cfg).await;
                    });
                }
                Err(ChannelError::Closed) => break,
                Err(err) => {
                    tracing::debug!(%err, "QUIC channel accept error");
                }
            }
        }
    })
}

fn spawn_tcp_accept_loop(
    listener: TcpChannelListener,
    handler: Arc<ServerChannelHandler>,
    active_clients: Arc<AtomicUsize>,
    desktop_control_token: Option<String>,
    mut stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.wait_for(|v| *v) => break,
                res = listener.accept() => res,
            };
            match accepted {
                Ok((stream, peer_addr)) => {
                    let h = handler.clone();
                    let counter = active_clients.clone();
                    let token = desktop_control_token.clone();
                    tokio::spawn(async move {
                        counter.fetch_add(1, Ordering::Relaxed);
                        let _guard = ActiveClientGuard(counter);
                        let cfg = ServerConfig {
                            transport: "tcp",
                            is_in_process: false,
                            peer_addr: Some(peer_addr),
                            desktop_control_token: token,
                            ..Default::default()
                        };
                        let _ = Server::serve(stream, h, cfg).await;
                    });
                }
                Err(err) => {
                    tracing::debug!(%err, "TCP channel accept error");
                }
            }
        }
    })
}

#[cfg(unix)]
fn spawn_unix_accept_loop(
    listener: UnixChannelListener,
    handler: Arc<ServerChannelHandler>,
    active_clients: Arc<AtomicUsize>,
    desktop_control_token: Option<String>,
    mut stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.wait_for(|v| *v) => break,
                res = listener.accept() => res,
            };
            match accepted {
                Ok(stream) => {
                    let h = handler.clone();
                    let counter = active_clients.clone();
                    let token = desktop_control_token.clone();
                    tokio::spawn(async move {
                        counter.fetch_add(1, Ordering::Relaxed);
                        let _guard = ActiveClientGuard(counter);
                        let cfg = ServerConfig {
                            transport: "unix",
                            is_in_process: false,
                            peer_addr: None,
                            desktop_control_token: token,
                            enable_zstd: false,
                            ..Default::default()
                        };
                        let _ = Server::serve(stream, h, cfg).await;
                    });
                }
                Err(err) => {
                    tracing::debug!(%err, "Unix channel accept error");
                }
            }
        }
    })
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/channel", get(ws_channel_upgrade))
        .route(
            "/api/settings/remote-channel",
            get(get_remote_channel).put(put_remote_channel),
        )
}

async fn ws_channel_upgrade(
    State(state): State<Arc<AppState>>,
    Extension(access): Extension<Arc<Access>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(router) = state.channel_manager.router() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":{"code":"channel.unavailable","message":"Channel router is not initialized"}})),
        )
            .into_response();
    };
    let peer_addr = connect_info.map(|Extension(ConnectInfo(addr))| addr);
    let handler = Arc::new(
        ServerChannelHandler::new(router, state.clone(), access).with_upgrade_headers(&headers),
    );
    let desktop_control_token = state.channel_manager.runtime_options().desktop_control_token;
    ws.on_upgrade(move |socket| async move {
        let stream = WsByteStream::new(AxumWsAdapter(socket));
        let cfg = ServerConfig {
            transport: "ws",
            is_in_process: false,
            peer_addr,
            desktop_control_token,
            ..Default::default()
        };
        let _ = Server::serve(stream, handler, cfg).await;
    })
    .into_response()
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error":{"code":code,"message":message},"detail":message})),
    )
        .into_response()
}

async fn get_remote_channel(State(state): State<Arc<AppState>>) -> Response {
    let config = match RemoteChannelManager::load_config(&state) {
        Ok(cfg) => cfg,
        Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage.unavailable", &err),
    };
    let status = state.channel_manager.status();
    Json(json!({
        "config": config,
        "status": status,
    }))
    .into_response()
}

async fn put_remote_channel(
    State(state): State<Arc<AppState>>,
    Extension(access): Extension<Arc<Access>>,
    Extension(web_config): Extension<Arc<WebConfig>>,
    body: Option<Json<Value>>,
) -> Response {
    let Some(Json(raw)) = body else {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "channel.invalid_config",
            "Request body must be a JSON object",
        );
    };
    let parsed: RemoteChannelConfig = match serde_json::from_value(raw) {
        Ok(cfg) => cfg,
        Err(err) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "channel.invalid_config",
                &format!("Invalid remote channel configuration: {err}"),
            );
        }
    };
    let (normalized, addr) = match validate_config(&parsed) {
        Ok(ok) => ok,
        Err(msg) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "channel.invalid_config",
                &msg,
            );
        }
    };
    if normalized.enabled && !addr.ip().is_loopback() {
        let auth_enabled = match access.enabled() {
            Ok(v) => v,
            Err((status, Json(v))) => return (status, Json(v)).into_response(),
        };
        if !auth_enabled {
            return error_response(
                StatusCode::CONFLICT,
                "channel.auth_required",
                "非本机监听必须先在访问设置中启用访问密码。",
            );
        }
    }
    let Some(router) = state.channel_manager.router() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "channel.unavailable",
            "Channel router is not initialized",
        );
    };
    let opts = state.channel_manager.runtime_options();
    let state_dir = opts
        .state_dir
        .or_else(|| crate::host_process::configured_state_dir(&state))
        .unwrap_or_else(|| PathBuf::from(".state"));
    let ctx = RemoteChannelContext {
        state_dir,
        state: state.clone(),
        access,
        router,
        desktop_control_token: opts.desktop_control_token,
        ui_port: opts.ui_port.or(web_config.ui_port),
        ui_https: opts.ui_https,
        unix_path: opts.unix_path,
        cert_path: opts.cert_path,
        key_path: opts.key_path,
    };
    let status = match state.channel_manager.apply(&ctx, &normalized).await {
        Ok(st) => st,
        Err(msg) => return error_response(StatusCode::CONFLICT, "channel.apply_failed", &msg),
    };
    if let Err(err) = RemoteChannelManager::save_config(&state, &normalized) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage.unavailable", &err);
    }
    Json(json!({
        "config": normalized,
        "status": status,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_metadata_prefers_lan_ip_over_wildcard_and_encodes_deep_link() {
        let addr: SocketAddr = "0.0.0.0:9443".parse().unwrap();
        let transports = vec!["quic".to_owned(), "tls".to_owned()];
        let pin = [0xab; 32];
        let lan_ips = vec!["192.168.31.83".to_owned(), "10.0.0.5".to_owned()];

        let (recommended, uris, pairing) = build_pairing_metadata(
            Some(addr),
            &transports,
            None,
            Some(pin),
            Some(8100),
            false,
            None,
            &lan_ips,
        );
        assert_eq!(recommended.as_deref(), Some("192.168.31.83"));
        let quic = uris.quic.as_deref().unwrap();
        assert!(quic.starts_with("muteki+quic://192.168.31.83:9443?pin=sha256:"));
        assert!(!quic.contains("0.0.0.0"));
        assert!(uris.tls.as_deref().unwrap().starts_with("muteki+tls://192.168.31.83:9443?pin=sha256:"));
        assert_eq!(uris.ws.as_deref(), Some("muteki+ws://192.168.31.83:8100/api/channel"));
        assert_eq!(pairing.len(), 2);
        assert_eq!(pairing[0].host, "192.168.31.83");
        assert_eq!(pairing[0].kind, "lan");
        assert_eq!(pairing[0].preferred_uri, quic);
        assert!(pairing[0].deep_link.starts_with("muteki://connect?endpoint=muteki%2Bquic%3A%2F%2F"));
        let parsed_deep = url::Url::parse(&pairing[0].deep_link).unwrap();
        let decoded_ep = parsed_deep
            .query_pairs()
            .find(|(k, _)| k == "endpoint")
            .map(|(_, v)| v.into_owned())
            .unwrap();
        assert_eq!(decoded_ep, quic);

        let (pub_rec, pub_uris, pub_pairing) = build_pairing_metadata(
            Some(addr),
            &transports,
            Some("muteki.example.com"),
            Some(pin),
            Some(8443),
            true,
            None,
            &lan_ips,
        );
        assert_eq!(pub_rec.as_deref(), Some("muteki.example.com"));
        assert!(pub_uris.quic.as_deref().unwrap().starts_with("muteki+quic://muteki.example.com:9443?pin=sha256:"));
        assert_eq!(pub_uris.wss.as_deref(), Some("muteki+wss://muteki.example.com:8443/api/channel"));
        assert_eq!(pub_pairing.len(), 3);
        assert_eq!(pub_pairing[0].kind, "public");
        assert_eq!(pub_pairing[0].host, "muteki.example.com");
        assert_eq!(pub_pairing[1].kind, "lan");
        assert_eq!(pub_pairing[1].host, "192.168.31.83");
    }

    #[test]
    fn discover_lan_ipv4_excludes_loopback_unspecified_and_link_local() {
        let ips = discover_lan_ipv4_addresses();
        for raw in ips {
            let ip: std::net::Ipv4Addr = raw.parse().expect("valid ipv4");
            assert!(!ip.is_loopback());
            assert!(!ip.is_unspecified());
            assert!(!ip.is_link_local());
        }
    }

    #[test]
    fn physical_lan_outranks_utun_default_route_and_bridges() {
        let entries = vec![
            ("utun71".to_owned(), true, std::net::Ipv4Addr::new(172, 18, 0, 2)),
            ("bridge100".to_owned(), false, std::net::Ipv4Addr::new(10, 211, 55, 2)),
            ("bridge101".to_owned(), false, std::net::Ipv4Addr::new(10, 37, 129, 2)),
            ("en0".to_owned(), false, std::net::Ipv4Addr::new(192, 168, 31, 83)),
        ];
        let ranked = rank_lan_ipv4_candidates(
            &entries,
            Some(std::net::Ipv4Addr::new(172, 18, 0, 2)),
        );
        assert_eq!(ranked.first().map(String::as_str), Some("192.168.31.83"));
        assert_eq!(
            ranked,
            vec![
                "192.168.31.83",
                "172.18.0.2",
                "10.37.129.2",
                "10.211.55.2",
            ]
        );

        let multi_physical = vec![
            ("en0".to_owned(), false, std::net::Ipv4Addr::new(192, 168, 1, 10)),
            ("en5".to_owned(), false, std::net::Ipv4Addr::new(192, 168, 31, 83)),
            ("utun4".to_owned(), true, std::net::Ipv4Addr::new(100, 64, 0, 5)),
        ];
        let ranked_multi = rank_lan_ipv4_candidates(
            &multi_physical,
            Some(std::net::Ipv4Addr::new(192, 168, 31, 83)),
        );
        assert_eq!(
            ranked_multi,
            vec!["192.168.31.83", "192.168.1.10", "100.64.0.5"]
        );
    }
}
