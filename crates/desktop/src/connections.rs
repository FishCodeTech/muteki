use crate::{
    native::{self, Notice},
    policy::{BridgeError, Outcome, ScopeState},
};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use muteki_channel::{
    ChannelDuplex, ChannelEndpoint, ChannelRequest, ChannelResponse, ChannelStats, Client,
    ConnectOptions, OpKind,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const LOCAL_ENDPOINT: &str = "muteki+pipe://local";

struct Connection {
    client: Arc<Client>,
    endpoint: String,
    transport: String,
    key: String,
    scope: ScopeState,
    configuring: bool,
    message: String,
    service_version: Value,
    features: Value,
}

#[derive(Default)]
struct Registry {
    root: PathBuf,
    local_available: bool,
    windows: HashMap<String, Connection>,
    auth: HashMap<String, String>,
    preferences: Value,
    profiles: Vec<Value>,
    connecting: HashSet<String>,
    disconnected_message: String,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn rt() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("muteki-desktop-channel")
            .build()
            .expect("desktop channel runtime")
    })
}

pub fn runtime_handle() -> tokio::runtime::Handle {
    rt().handle().clone()
}

fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get().expect("desktop connections initialized")
}

fn failed(code: &'static str, message: impl Into<String>) -> BridgeError {
    BridgeError::new(code, message)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_endpoint(value: &str) -> Result<ChannelEndpoint, BridgeError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(failed(
            "desktop.connection_origin_invalid",
            "请输入有效的 Muteki 服务通道地址。",
        ));
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(failed(
                "desktop.connection_origin_invalid",
                "服务地址不能包含内嵌用户名或密码。",
            ));
        }
    }
    ChannelEndpoint::parse(trimmed).map_err(|error| {
        failed(
            "desktop.connection_origin_invalid",
            format!("服务通道地址无效：{error}"),
        )
    })
}

fn auth_key(scope: &ScopeState) -> String {
    json!([scope.origin, scope.service_id, scope.identity_id]).to_string()
}

fn read(path: &Path) -> Value {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let read = || -> Option<Value> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > 4 * 1024 * 1024 {
            return None;
        }
        let mut bytes = Vec::new();
        file.by_ref()
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 4 * 1024 * 1024 {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    };
    read().unwrap_or_else(|| json!({}))
}

fn persist(registry: &Registry) -> Result<(), BridgeError> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let directory = registry.root.join("desktop");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .map_err(|error| failed("desktop.connection_store_failed", error.to_string()))?;
    let file = directory.join("connections.json");
    let temporary = directory.join(format!(".connections-{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| -> std::io::Result<()> {
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let payload = json!({
            "version": 1,
            "windows": registry.preferences,
            "auth": registry.auth,
            "profiles": registry.profiles,
        });
        output.write_all(payload.to_string().as_bytes())?;
        output.sync_all()?;
        std::fs::rename(&temporary, &file)?;
        std::fs::File::open(&directory)?.sync_all()
    })();
    let _ = std::fs::remove_file(temporary);
    result.map_err(|error| {
        failed(
            "desktop.connection_store_failed",
            format!("连接配置保存失败，原工作台保持可用：{error}"),
        )
    })
}

fn stats_json(stats: &ChannelStats) -> Value {
    json!({
        "transport": stats.transport,
        "txRawBytes": stats.tx_raw_bytes,
        "txWireBytes": stats.tx_wire_bytes,
        "rxRawBytes": stats.rx_raw_bytes,
        "rxWireBytes": stats.rx_wire_bytes,
        "activeStreams": stats.active_streams,
        "lastRttMs": stats.last_rtt_ms,
    })
}

async fn probe_json(client: &Client, path: &str) -> Result<Value, BridgeError> {
    let req = ChannelRequest::rpc(Method::GET, path, HeaderMap::new(), Bytes::new());
    let resp = tokio::time::timeout(Duration::from_secs(20), client.request(req))
        .await
        .map_err(|_| failed("desktop.connection_failed", "服务探测超时。"))?
        .map_err(|error| failed("desktop.connection_failed", error.to_string()))?;
    if !resp.status.is_success() {
        return Err(failed(
            "desktop.connection_failed",
            format!("服务探测返回错误状态 {}。", resp.status.as_u16()),
        ));
    }
    let body = tokio::time::timeout(
        Duration::from_secs(20),
        resp.body.collect_bytes_limited(1024 * 1024),
    )
    .await
    .map_err(|_| failed("desktop.connection_failed", "读取服务探测响应超时。"))?
    .map_err(|error| failed("desktop.connection_protocol_invalid", error.to_string()))?;
    serde_json::from_slice::<Value>(&body)
        .map_err(|error| failed("desktop.connection_protocol_invalid", error.to_string()))
}

async fn probe_over_client(client: &Client) -> Result<(Value, Value), BridgeError> {
    let health = probe_json(client, "/api/health").await?;
    if !health.is_object()
        || !(health["app"] == "muteki-rust"
            || matches!(health["status"].as_str(), Some("ok" | "ready"))
            || (health["status"] == "degraded" && health["ready"] == true))
    {
        return Err(failed(
            "desktop.connection_service_invalid",
            "该地址未返回 Muteki 服务身份。",
        ));
    }

    let auth = probe_json(client, "/api/auth/status").await?;
    if auth["session_protocol"] != 2
        || auth["service_id"].as_str().is_none_or(str::is_empty)
        || auth["identity_id"].as_str().is_none_or(str::is_empty)
        || !auth["auth_required"].is_boolean()
    {
        return Err(failed(
            "desktop.connection_protocol_invalid",
            "服务登录协议或身份信息不兼容。",
        ));
    }
    Ok((health, auth))
}

async fn connect_channel(
    endpoint: &ChannelEndpoint,
    local_available: bool,
) -> Result<Client, BridgeError> {
    match endpoint {
        ChannelEndpoint::Pipe => {
            if !local_available {
                return Err(failed(
                    "desktop.local_unavailable",
                    "当前以纯客户端模式（--client）启动，本机工作台不可用，请连接远程 Muteki 服务。",
                ));
            }
            crate::backend::local_pipe()
                .await
                .map_err(|error| failed("desktop.connection_failed", error))
        }
        remote => muteki_channel::connect_endpoint(
            remote,
            ConnectOptions {
                auth_token: None,
                desktop_control_token: None,
                peer_label: Some("muteki-desktop".into()),
                enable_zstd: None,
                timeout: Some(Duration::from_secs(20)),
            },
        )
        .await
        .map_err(|error| failed("desktop.connection_failed", error.to_string())),
    }
}

pub fn initialize(
    root: &Path,
    _ui: &str,
    local_available: bool,
    initial_connect: Option<&str>,
) -> Result<(), BridgeError> {
    let saved = read(&root.join("desktop/connections.json"));
    let auth = saved["auth"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.into())))
        .collect();
    let profiles = saved["profiles"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            entry["id"].as_str().is_some_and(|s| !s.is_empty())
                && entry["uri"].as_str().is_some_and(|s| !s.is_empty())
        })
        .collect();
    let initial = Registry {
        root: root.into(),
        local_available,
        auth,
        preferences: saved["windows"]
            .as_object()
            .cloned()
            .map(Value::Object)
            .unwrap_or_else(|| json!({})),
        profiles,
        ..Registry::default()
    };
    REGISTRY
        .set(Mutex::new(initial))
        .map_err(|_| failed("desktop.connection_initialized", "连接管理器已初始化。"))?;

    let selected = if let Some(uri) = initial_connect {
        Some(uri.to_owned())
    } else {
        let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        let saved = &registry.preferences["main"];
        let saved_origin = saved["origin"].as_str().unwrap_or("");
        if local_available {
            if saved["mode"] == "local"
                || saved_origin.is_empty()
                || saved_origin == "http://127.0.0.1:8100"
            {
                Some(LOCAL_ENDPOINT.to_owned())
            } else {
                Some(saved_origin.to_owned())
            }
        } else if saved["mode"] != "local"
            && !saved_origin.is_empty()
            && saved_origin != LOCAL_ENDPOINT
            && saved_origin != "http://127.0.0.1:8100"
        {
            Some(saved_origin.to_owned())
        } else {
            None
        }
    };

    let Some(selected) = selected else {
        return Ok(());
    };

    let original_preferences = registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .preferences
        .clone();

    match connect_inner("main", &selected, false) {
        Ok(_) => Ok(()),
        Err(error) => {
            if local_available {
                if selected != LOCAL_ENDPOINT {
                    connect_inner("main", LOCAL_ENDPOINT, false)?;
                    let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
                    registry.preferences = original_preferences;
                    persist(&registry)?;
                    if let Some(connection) = registry.windows.get_mut("main") {
                        connection.configuring = true;
                        connection.message = error.message;
                    }
                    Ok(())
                } else {
                    Err(error)
                }
            } else {
                let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
                registry.preferences = original_preferences;
                registry.disconnected_message = error.message;
                let _ = persist(&registry);
                Ok(())
            }
        }
    }
}

pub fn scope(window: &str) -> ScopeState {
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .get(window)
        .map(|connection| connection.scope.clone())
        .unwrap_or_default()
}

pub fn snapshot(window: &str) -> Value {
    let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    let Some(connection) = registry.windows.get(window) else {
        return json!({
            "status": "disconnected",
            "configuring": true,
            "message": registry.disconnected_message,
            "transportOrigin": "",
            "localAvailable": registry.local_available,
            "profiles": registry.profiles,
        });
    };
    let stats = connection.client.stats();
    json!({
        "origin": connection.scope.origin,
        "transportOrigin": "",
        "transportKey": connection.key,
        "channelTransport": connection.transport,
        "channelStats": stats_json(&stats),
        "localAvailable": registry.local_available,
        "profiles": registry.profiles,
        "connectionVersion": connection.scope.connection_version,
        "scopeVersion": connection.scope.scope_version,
        "serviceId": connection.scope.service_id,
        "identityId": connection.scope.identity_id,
        "status": "connected",
        "configuring": connection.configuring,
        "message": connection.message,
        "serviceVersion": connection.service_version,
        "serviceFeatures": connection.features,
        "connectionMode": if connection.endpoint == LOCAL_ENDPOINT { "local" } else { "external" }
    })
}

pub fn channel_stats(window: &str) -> Outcome {
    let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    let connection = registry
        .windows
        .get(window)
        .ok_or_else(|| failed("desktop.connection_unavailable", "当前窗口尚未连接服务。"))?;
    Ok(stats_json(&connection.client.stats()))
}

pub fn transport(window: &str) -> Outcome {
    let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    let connection = registry
        .windows
        .get(window)
        .ok_or_else(|| failed("desktop.connection_unavailable", "当前窗口尚未连接服务。"))?;
    Ok(json!({
        "origin": "",
        "key": connection.key,
        "transport": connection.transport,
        "endpoint": connection.endpoint,
    }))
}

pub fn token(window: &str) -> Option<String> {
    let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    let connection = registry.windows.get(window)?;
    registry.auth.get(&auth_key(&connection.scope)).cloned()
}

pub fn set_token(window: &str, token: Option<&str>) -> Outcome {
    let (client, result) = {
        let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        let connection = registry
            .windows
            .get(window)
            .ok_or_else(|| failed("desktop.connection_unavailable", "当前窗口尚未连接服务。"))?;
        let key = auth_key(&connection.scope);
        let client = connection.client.clone();
        let previous = registry.auth.get(&key).cloned();
        if let Some(token) = token.filter(|value| !value.is_empty()) {
            registry.auth.insert(key.clone(), token.into());
        } else {
            registry.auth.remove(&key);
        }
        if let Err(error) = persist(&registry) {
            if let Some(previous) = previous {
                registry.auth.insert(key, previous);
            } else {
                registry.auth.remove(&key);
            }
            return Err(error);
        }
        (
            client,
            token.filter(|value| !value.is_empty()).map(str::to_owned),
        )
    };
    rt().spawn(async move {
        let _ = client.update_auth(result).await;
    });
    Ok(Value::Null)
}

pub fn configure(window: &str, enabled: bool) -> Outcome {
    {
        let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        let connection = registry
            .windows
            .get_mut(window)
            .ok_or_else(|| failed("desktop.connection_unavailable", "工作台连接尚未就绪。"))?;
        connection.configuring = enabled;
    }
    let state = snapshot(window);
    native::notify(Notice::Connection(window.into()));
    Ok(state)
}

pub fn connect(window: &str, selected: Option<&str>) -> Outcome {
    let selected = selected
        .map(str::to_owned)
        .unwrap_or_else(|| LOCAL_ENDPOINT.to_owned());
    let result = connect_inner(window, &selected, true);
    if let Err(error) = &result {
        let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        if let Some(connection) = registry.windows.get_mut(window) {
            connection.configuring = true;
            connection.message = error.message.clone();
        } else {
            registry.disconnected_message = error.message.clone();
        }
        drop(registry);
        native::notify(Notice::Connection(window.into()));
    }
    result
}

pub fn save_profile(id: Option<&str>, name: &str, uri: &str) -> Result<(), BridgeError> {
    let endpoint = parse_endpoint(uri)?;
    let canonical = endpoint.to_string();
    let trimmed_name = name.trim();
    let display_name = if trimmed_name.is_empty() {
        canonical.clone()
    } else {
        trimmed_name.to_owned()
    };
    let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    let previous = registry.profiles.clone();
    if let Some(id) = id.filter(|s| !s.is_empty()) {
        if let Some(existing) = registry
            .profiles
            .iter_mut()
            .find(|p| p["id"].as_str() == Some(id))
        {
            existing["name"] = json!(display_name);
            existing["uri"] = json!(canonical);
        } else {
            registry.profiles.insert(
                0,
                json!({
                    "id": id,
                    "name": display_name,
                    "uri": canonical,
                }),
            );
        }
    } else if let Some(existing) = registry
        .profiles
        .iter_mut()
        .find(|p| p["uri"].as_str() == Some(canonical.as_str()))
    {
        existing["name"] = json!(display_name);
    } else {
        registry.profiles.insert(
            0,
            json!({
                "id": uuid::Uuid::new_v4().to_string(),
                "name": display_name,
                "uri": canonical,
            }),
        );
    }
    if let Err(error) = persist(&registry) {
        registry.profiles = previous;
        return Err(error);
    }
    Ok(())
}

pub fn delete_profile(id: &str) -> Result<(), BridgeError> {
    let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
    let previous = registry.profiles.clone();
    registry
        .profiles
        .retain(|profile| profile["id"].as_str() != Some(id));
    if let Err(error) = persist(&registry) {
        registry.profiles = previous;
        return Err(error);
    }
    Ok(())
}

fn connect_inner(window: &str, selected: &str, flush: bool) -> Outcome {
    let endpoint = parse_endpoint(selected)?;
    let canonical = endpoint.to_string();
    let local_available = {
        let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        if !registry.local_available && matches!(endpoint, ChannelEndpoint::Pipe) {
            return Err(failed(
                "desktop.local_unavailable",
                "当前以纯客户端模式（--client）启动，本机工作台不可用，请连接远程 Muteki 服务。",
            ));
        }
        if !registry.connecting.insert(window.into()) {
            return Err(failed("desktop.connection_busy", "正在连接，请稍候。"));
        }
        registry.local_available
    };
    struct Attempt(String);
    impl Drop for Attempt {
        fn drop(&mut self) {
            registry()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .connecting
                .remove(&self.0);
        }
    }
    let _attempt = Attempt(window.into());

    let client = rt().block_on(connect_channel(&endpoint, local_available))?;
    let client = Arc::new(client);
    struct Candidate(Option<Arc<Client>>);
    impl Drop for Candidate {
        fn drop(&mut self) {
            if let Some(client) = self.0.take() {
                rt().spawn(async move {
                    client.close().await;
                });
            }
        }
    }
    let mut candidate = Candidate(Some(client.clone()));

    let (health, auth) = rt().block_on(probe_over_client(&client))?;
    let _ = rt().block_on(async { tokio::time::timeout(Duration::from_secs(2), client.ping()).await });

    let service_id = auth["service_id"].as_str().unwrap_or("").to_owned();
    let identity_id = auth["identity_id"].as_str().unwrap_or("").to_owned();
    let next_auth_key = json!([canonical, service_id, identity_id]).to_string();
    let saved_token = {
        let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        registry.auth.get(&next_auth_key).cloned().or_else(|| {
            if canonical == LOCAL_ENDPOINT {
                read(&registry.root.join("desktop/session.json"))["token"]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned)
            } else {
                None
            }
        })
    };
    if let Some(ref tok) = saved_token {
        let _ = rt().block_on(client.update_auth(Some(tok.clone())));
    }

    let old_scope = scope(window);
    let key = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );

    if flush {
        crate::updates::flush_drafts()
            .map_err(|error| failed("desktop.draft_save_failed", error.message))?;
    }
    struct Barrier(bool);
    impl Drop for Barrier {
        fn drop(&mut self) {
            if self.0 {
                crate::updates::release_barrier();
            }
        }
    }
    let _barrier = Barrier(flush);

    let commit = || -> Outcome {
        let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        let expected_old = if old_scope.service_id.is_empty() {
            None
        } else {
            Some(&old_scope)
        };
        if registry.windows.get(window).map(|connection| &connection.scope) != expected_old {
            return Err(failed(
                "desktop.connection_cancelled",
                "连接切换期间原工作台已改变。",
            ));
        }
        let previous_preferences = registry.preferences.clone();
        let previous_profiles = registry.profiles.clone();
        registry.preferences[window] = json!({
            "origin": canonical,
            "mode": if canonical == LOCAL_ENDPOINT { "local" } else { "external" }
        });
        let now_ms = now_unix_ms();
        for profile in &mut registry.profiles {
            if profile["uri"].as_str() == Some(canonical.as_str()) {
                profile["lastConnectedAt"] = json!(now_ms);
            }
        }
        if let Err(error) = persist(&registry) {
            registry.preferences = previous_preferences;
            registry.profiles = previous_profiles;
            return Err(error);
        }
        let mut next_scope = old_scope.clone();
        next_scope.update(&canonical, &service_id, &identity_id);
        let next = Connection {
            client: candidate.0.take().expect("candidate client"),
            endpoint: canonical.clone(),
            transport: endpoint.transport_name().to_owned(),
            key,
            scope: next_scope,
            configuring: false,
            message: String::new(),
            service_version: health["version"].clone(),
            features: health["features"].clone(),
        };
        if canonical == LOCAL_ENDPOINT
            && !registry.auth.contains_key(&next_auth_key)
            && let Some(token) = saved_token
        {
            registry.auth.insert(next_auth_key, token);
        }
        registry.disconnected_message.clear();
        let previous = registry.windows.insert(window.into(), next);
        drop(registry);
        if let Some(previous) = previous {
            rt().spawn(async move {
                previous.client.close().await;
            });
        }
        let snapshot = snapshot(window);
        native::notify(Notice::Connection(window.into()));
        Ok(snapshot)
    };
    if flush {
        crate::updates::with_draft_documents(commit)
            .map_err(|error| failed("desktop.draft_save_failed", error))?
    } else {
        commit()
    }
}

pub fn new_window(window: &str, parent: &str) -> Outcome {
    let selected = {
        let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        registry
            .windows
            .get(parent)
            .map(|c| c.endpoint.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| LOCAL_ENDPOINT.to_owned())
    };
    connect_inner(window, &selected, false)
}

pub fn close(window: &str) {
    let removed = registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .windows
        .remove(window);
    if let Some(connection) = removed {
        rt().spawn(async move {
            connection.client.close().await;
        });
    }
}

fn strip_request_headers(headers: &mut HeaderMap) {
    let to_remove: Vec<HeaderName> = headers
        .keys()
        .filter(|name| {
            let s = name.as_str();
            matches!(
                s,
                "host"
                    | "cookie"
                    | "authorization"
                    | "origin"
                    | "referer"
                    | "connection"
                    | "transfer-encoding"
                    | "content-length"
                    | "x-muteki-desktop-proxy"
                    | "x-muteki-body-id"
            ) || s.starts_with("sec-")
        })
        .cloned()
        .collect();
    for name in to_remove {
        headers.remove(&name);
    }
}

fn strip_response_headers(headers: &mut HeaderMap) {
    for name in [
        "set-cookie",
        "connection",
        "transfer-encoding",
        "access-control-allow-origin",
        "access-control-allow-credentials",
    ] {
        headers.remove(name);
    }
}

pub async fn dispatch_request(
    window: &str,
    method: Method,
    path_and_query: &str,
    mut headers: HeaderMap,
    body: Bytes,
    op_kind: OpKind,
) -> Result<ChannelResponse, BridgeError> {
    if !path_and_query.starts_with("/api/") {
        return Err(failed("desktop.invalid_path", "仅允许访问 /api/ 路径。"));
    }
    let (client, expected_scope, token) = {
        let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        let connection = registry
            .windows
            .get(window)
            .ok_or_else(|| failed("desktop.connection_unavailable", "当前窗口尚未连接服务。"))?;
        let token = registry.auth.get(&auth_key(&connection.scope)).cloned();
        (connection.client.clone(), connection.scope.clone(), token)
    };
    strip_request_headers(&mut headers);
    if let Some(token) = token
        && let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(http::header::AUTHORIZATION, val);
    }
    let req = if op_kind == OpKind::EventStream && method == Method::GET && body.is_empty() {
        ChannelRequest::event_stream(path_and_query, headers)
    } else {
        ChannelRequest::rpc(method.clone(), path_and_query, headers, body).with_op_kind(op_kind)
    };
    let mut resp = client
        .request(req)
        .await
        .map_err(|error| failed("desktop.transport_failed", error.to_string()))?;
    strip_response_headers(&mut resp.headers);

    let route_path = path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or(path_and_query);
    if method == Method::POST && route_path == "/api/auth/login" && resp.status.is_success() {
        let status = resp.status;
        let mut res_headers = resp.headers.clone();
        let raw_bytes = resp
            .body
            .collect_bytes()
            .await
            .map_err(|error| failed("desktop.transport_failed", error.to_string()))?;
        if let Ok(mut data) = serde_json::from_slice::<Value>(&raw_bytes)
            && let Some(obj) = data.as_object_mut()
        {
            if let Some(tok) = obj.get("token").and_then(Value::as_str).map(str::to_owned) {
                let svc_ok = obj
                    .get("service_id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| id == expected_scope.service_id);
                let id_ok = obj
                    .get("identity_id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| id == expected_scope.identity_id);
                if svc_ok && id_ok {
                    let next_token = if tok.is_empty() { None } else { Some(tok) };
                    {
                        let mut registry =
                            registry().lock().unwrap_or_else(|error| error.into_inner());
                        let still_same = registry
                            .windows
                            .get(window)
                            .is_some_and(|c| c.scope == expected_scope);
                        if still_same {
                            let key = auth_key(&expected_scope);
                            if let Some(ref t) = next_token {
                                registry.auth.insert(key, t.clone());
                            } else {
                                registry.auth.remove(&key);
                            }
                            let _ = persist(&registry);
                        }
                    }
                    let _ = client.update_auth(next_token).await;
                }
                obj.remove("token");
                let cleaned = Bytes::from(
                    serde_json::to_vec(&data)
                        .map_err(|e| failed("desktop.transport_failed", e.to_string()))?,
                );
                res_headers.remove(http::header::CONTENT_LENGTH);
                if let Ok(len_val) = HeaderValue::from_str(&cleaned.len().to_string()) {
                    res_headers.insert(http::header::CONTENT_LENGTH, len_val);
                }
                return Ok(ChannelResponse::bytes(status, res_headers, cleaned));
            }
        }
        return Ok(ChannelResponse::bytes(status, res_headers, raw_bytes));
    }

    if method == Method::POST
        && route_path == "/api/auth/logout"
        && (resp.status.is_success() || resp.status == StatusCode::UNAUTHORIZED)
    {
        {
            let mut registry = registry().lock().unwrap_or_else(|error| error.into_inner());
            if registry
                .windows
                .get(window)
                .is_some_and(|c| c.scope == expected_scope)
            {
                registry.auth.remove(&auth_key(&expected_scope));
                let _ = persist(&registry);
            }
        }
        let _ = client.update_auth(None).await;
    }

    Ok(resp)
}

pub async fn open_duplex(
    window: &str,
    path_and_query: &str,
    mut headers: HeaderMap,
) -> Result<ChannelDuplex, BridgeError> {
    if !path_and_query.starts_with("/api/") {
        return Err(failed("desktop.invalid_path", "仅允许访问 /api/ 路径。"));
    }
    let (client, token) = {
        let registry = registry().lock().unwrap_or_else(|error| error.into_inner());
        let connection = registry
            .windows
            .get(window)
            .ok_or_else(|| failed("desktop.connection_unavailable", "当前窗口尚未连接服务。"))?;
        let token = registry.auth.get(&auth_key(&connection.scope)).cloned();
        (connection.client.clone(), token)
    };
    strip_request_headers(&mut headers);
    if let Some(token) = token
        && let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(http::header::AUTHORIZATION, val);
    }
    client
        .open_duplex(path_and_query, headers)
        .await
        .map_err(|error| failed("desktop.transport_failed", error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use muteki_channel::{BoxFuture, ChannelHandler, PeerContext, Server, ServerConfig, TcpChannelListener};

    struct TestHandler;

    impl ChannelHandler for TestHandler {
        fn handle_request(
            &self,
            _ctx: PeerContext,
            req: ChannelRequest,
        ) -> BoxFuture<'_, Result<ChannelResponse, muteki_channel::ChannelError>> {
            Box::pin(async move {
                let path = req.path_and_query.split('?').next().unwrap_or("");
                match (req.method.clone(), path) {
                    (Method::GET, "/api/health") => {
                        ChannelResponse::json(StatusCode::OK, &json!({"app": "muteki-rust", "version": "test"}))
                    }
                    (Method::GET, "/api/auth/status") => ChannelResponse::json(
                        StatusCode::OK,
                        &json!({"session_protocol": 2, "service_id": "synthetic-service", "identity_id": "operator", "auth_required": false}),
                    ),
                    (Method::POST, "/api/auth/login") => ChannelResponse::json(
                        StatusCode::OK,
                        &json!({"ok": true, "session_protocol": 2, "service_id": "synthetic-service", "identity_id": "operator", "auth_required": false, "session_owner": "desktop", "token": "secret-tok"}),
                    ),
                    _ => ChannelResponse::json(StatusCode::NOT_FOUND, &json!({"error": "not found"})),
                }
            })
        }

        fn handle_duplex(
            &self,
            _ctx: PeerContext,
            _path: String,
            _headers: HeaderMap,
            _duplex: ChannelDuplex,
        ) -> BoxFuture<'_, Result<(), muteki_channel::ChannelError>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn connection_connect_login_strip_token_and_profiles_over_channel() {
        let root = std::env::temp_dir().join(format!("muteki-conn-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let addr = rt().block_on(async {
            let listener = TcpChannelListener::bind("127.0.0.1:0".parse().unwrap())
                .await
                .unwrap();
            let addr = listener.local_addr();
            let handler = Arc::new(TestHandler);
            tokio::spawn(async move {
                while let Ok((stream, peer_addr)) = listener.accept().await {
                    let h = handler.clone();
                    tokio::spawn(async move {
                        let _ = Server::serve(
                            stream,
                            h,
                            ServerConfig {
                                transport: "tcp",
                                peer_addr: Some(peer_addr),
                                ..ServerConfig::default()
                            },
                        )
                        .await;
                    });
                }
            });
            addr
        });
        let remote_uri = format!("muteki+tcp://{addr}");
        initialize(&root, "muteki-app://workbench", false, Some(&remote_uri)).expect("init");
        let started = snapshot("main");
        assert_eq!(started["origin"], remote_uri);
        assert_eq!(started["status"], "connected");
        assert_eq!(started["connectionMode"], "external");
        assert_eq!(started["channelTransport"], "tcp");
        assert_eq!(started["localAvailable"], false);

        save_profile(None, "Local Test", &remote_uri).unwrap();
        let after_profile = snapshot("main");
        assert_eq!(after_profile["profiles"].as_array().unwrap().len(), 1);
        let pid = after_profile["profiles"][0]["id"].as_str().unwrap().to_owned();

        let login_resp = rt()
            .block_on(dispatch_request(
                "main",
                Method::POST,
                "/api/auth/login",
                HeaderMap::new(),
                Bytes::from_static(b"{}"),
                OpKind::Rpc,
            ))
            .unwrap();
        let (_, _, body) = rt().block_on(login_resp.collect_bytes()).unwrap();
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert!(parsed.get("token").is_none());
        assert_eq!(token("main").as_deref(), Some("secret-tok"));

        assert!(connect("main", Some("muteki+pipe://local")).is_err());
        delete_profile(&pid).unwrap();
        assert!(snapshot("main")["profiles"].as_array().unwrap().is_empty());

        close("main");
        let _ = std::fs::remove_dir_all(root);
    }
}
