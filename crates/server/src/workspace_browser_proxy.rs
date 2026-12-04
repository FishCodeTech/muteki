use crate::web::ListenerMeta;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use url::Url;

type HmacSha256 = Hmac<Sha256>;

const PREFIX: &str = "/api/workspace-browser-proxy";
const HOP_HEADERS: [&str; 10] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-encoding",
    "content-length",
];

#[derive(Clone)]
pub struct ProxyState {
    api_port: u16,
    ui_port: Option<u16>,
    ticket_key: [u8; 32],
    approved_origins: Arc<Mutex<HashSet<String>>>,
}

impl ProxyState {
    pub fn new(api_port: u16, ui_port: Option<u16>) -> Self {
        let mut ticket_key = [0u8; 32];
        let _ = getrandom::getrandom(&mut ticket_key);
        Self {
            api_port,
            ui_port,
            ticket_key,
            approved_origins: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn issue_ticket(&self, origin: &str) -> Result<String, String> {
        let expires = chrono::Utc::now().timestamp_millis() + 24 * 60 * 60 * 1000;
        let payload = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&json!({ "origin": origin, "expires": expires }))
                .map_err(|e| e.to_string())?,
        );
        let mut mac =
            HmacSha256::new_from_slice(&self.ticket_key).map_err(|e| e.to_string())?;
        mac.update(payload.as_bytes());
        let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Ok(format!("v1.{payload}.{sig}"))
    }

    fn valid_ticket(&self, ticket: &str, origin: &str) -> bool {
        let mut parts = ticket.split('.');
        let (Some("v1"), Some(payload), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Ok(actual) = URL_SAFE_NO_PAD.decode(signature) else {
            return false;
        };
        let Ok(mut mac) = HmacSha256::new_from_slice(&self.ticket_key) else {
            return false;
        };
        mac.update(payload.as_bytes());
        if mac.verify_slice(&actual).is_err() {
            return false;
        }
        let Ok(decoded) = URL_SAFE_NO_PAD.decode(payload) else {
            return false;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&decoded) else {
            return false;
        };
        data["origin"].as_str() == Some(origin)
            && data["expires"]
                .as_i64()
                .is_some_and(|exp| exp > chrono::Utc::now().timestamp_millis())
    }
}

pub fn router<S: Clone + Send + Sync + 'static>(state: Arc<ProxyState>) -> Router<S> {
    Router::new()
        .route(
            "/api/workspace-browser-proxy/{*path}",
            get(proxy_get).post(proxy_post).put(proxy_put),
        )
        .with_state(state)
}

fn is_loopback_target(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| {
            matches!(
                host.to_ascii_lowercase().as_str(),
                "localhost" | "127.0.0.1" | "[::1]" | "::1"
            )
        })
}

fn parse_target(rest: &str) -> Result<Url, (StatusCode, &'static str)> {
    let mut parts = rest.splitn(3, '/');
    let Some(scheme_raw) = parts.next().filter(|s| !s.is_empty()) else {
        return Err((StatusCode::BAD_REQUEST, "expected /{http|https}/{host}/..."));
    };
    let Some(host) = parts.next().filter(|s| !s.is_empty()) else {
        return Err((StatusCode::BAD_REQUEST, "expected /{http|https}/{host}/..."));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err((StatusCode::BAD_REQUEST, "scheme must be http or https"));
    }
    let path = match parts.next() {
        Some(tail) if !tail.is_empty() => format!("/{tail}"),
        _ => "/".to_owned(),
    };
    let Ok(url) = Url::parse(&format!("{scheme}://{host}{path}")) else {
        return Err((StatusCode::BAD_REQUEST, "invalid target URL"));
    };
    if !is_loopback_target(&url) {
        return Err((StatusCode::FORBIDDEN, "only loopback targets are proxied"));
    }
    Ok(url)
}

fn url_host_port(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

fn target_port_str(url: &Url) -> String {
    url.port_or_known_default().unwrap_or(80).to_string()
}

fn build_proxy_path(target: &Url, ticket: Option<&str>) -> Option<String> {
    if !is_loopback_target(target) {
        return None;
    }
    let scheme = target.scheme();
    let host = url_host_port(target);
    let path = match target.path() {
        "/" => "",
        other => other,
    };
    let search = target.query().map(|q| format!("?{q}")).unwrap_or_default();
    let hash = target.fragment().map(|f| format!("#{f}")).unwrap_or_default();
    let ticket_seg = ticket.map(|t| format!("{t}/")).unwrap_or_default();
    Some(format!(
        "{PREFIX}/{ticket_seg}{scheme}/{host}{path}{search}{hash}"
    ))
}

fn control_port_sets(state: &ProxyState, request: &Request) -> (HashSet<String>, HashSet<String>) {
    let mut api_ports = HashSet::from(["8100".to_owned(), state.api_port.to_string()]);
    if let Ok(upstream) = std::env::var("MUTEKI_API_UPSTREAM")
        && let Ok(parsed) = Url::parse(&upstream)
        && let Some(port) = parsed.port_or_known_default()
    {
        api_ports.insert(port.to_string());
    }
    let mut frontend_ports = HashSet::from(["3101".to_owned(), "3103".to_owned()]);
    if let Some(port) = state.ui_port {
        frontend_ports.insert(port.to_string());
    }
    if let Some(host) = request.headers().get(header::HOST).and_then(|v| v.to_str().ok())
        && let Some((_, port)) = host.rsplit_once(':')
        && port.chars().all(|c| c.is_ascii_digit())
        && !port.is_empty()
    {
        frontend_ports.insert(port.to_owned());
    }
    (api_ports, frontend_ports)
}

fn allowed_control_origin(target: &Url) -> bool {
    let Ok(parsed) = reqwest::Url::parse(target.as_str()) else {
        return false;
    };
    crate::browser_headless::browser_policy::allowed(
        &parsed,
        &crate::browser_headless::control_origins(),
    )
}

fn no_store_json(status: StatusCode, value: Value) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn shared_proxy_client() -> Result<&'static reqwest::Client, Response> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            crate::network_proxy::direct_client_builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|err| format!("proxy client failed: {err}"))
        })
        .as_ref()
        .map_err(|detail| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "detail": detail })),
            )
                .into_response()
        })
}

async fn proxy_post(
    State(state): State<Arc<ProxyState>>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    authorize_preview(state, path, request, false).await
}

async fn proxy_put(
    State(state): State<Arc<ProxyState>>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    authorize_preview(state, path, request, true).await
}

async fn authorize_preview(
    state: Arc<ProxyState>,
    raw_path: String,
    request: Request,
    confirm: bool,
) -> Response {
    let headers = request.headers();
    let https = request
        .extensions()
        .get::<ListenerMeta>()
        .is_some_and(|meta| meta.https);
    let protocol = if https {
        "https"
    } else {
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("http")
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let workbench_origin = format!("{protocol}://{host}");
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(workbench_origin.as_str())
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Only the workbench can open a preview." })),
        )
            .into_response();
    }

    let mut target = match parse_target(raw_path.trim_start_matches('/')) {
        Ok(url) => url,
        Err((status, detail)) => return (status, Json(json!({ "detail": detail }))).into_response(),
    };
    let (api_ports, frontend_ports) = control_port_sets(&state, &request);
    let target_port = target_port_str(&target);

    if frontend_ports.contains(&target_port)
        && !api_ports.contains(&target_port)
        && target.username().is_empty()
        && target.password().is_none()
    {
        let mut health_url = target.clone();
        health_url.set_path("/api/health");
        health_url.set_query(None);
        health_url.set_fragment(None);
        let client = match shared_proxy_client() {
            Ok(client) => client,
            Err(response) => return response,
        };
        match client.get(health_url).timeout(Duration::from_secs(10)).send().await {
            Ok(health) => {
                let is_workbench = health.status().is_success()
                    && health
                        .headers()
                        .get("x-muteki-workbench")
                        .and_then(|v| v.to_str().ok())
                        == Some("1");
                if is_workbench {
                    if let Some(q) = request.uri().query() {
                        target.set_query(Some(q));
                    }
                    return no_store_json(
                        StatusCode::OK,
                        json!({ "src": target.to_string(), "direct": true }),
                    );
                }
            }
            Err(_) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "detail": "无法连接目标工作台。" })),
                )
                    .into_response();
            }
        }
    }

    if (api_ports.contains(&target_port) || frontend_ports.contains(&target_port))
        && !allowed_control_origin(&target)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "预览不能访问 Muteki 控制端口。" })),
        )
            .into_response();
    }

    let target_origin = target.origin().ascii_serialization();
    if confirm {
        if headers
            .get("x-muteki-preview-confirm")
            .and_then(|v| v.to_str().ok())
            != Some("1")
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "detail": "请确认访问此本机服务。" })),
            )
                .into_response();
        }
        state
            .approved_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(target_origin.clone());
    }

    let approved = state
        .approved_origins
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&target_origin);
    if !approved {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({ "code": "workspace.browser.approval_required", "origin": target_origin })),
        )
            .into_response();
    }

    if let Some(q) = request.uri().query() {
        target.set_query(Some(q));
    }
    let ticket = match state.issue_ticket(&target_origin) {
        Ok(ticket) => ticket,
        Err(detail) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "detail": detail })),
            )
                .into_response();
        }
    };
    let src = build_proxy_path(&target, Some(&ticket));
    no_store_json(StatusCode::OK, json!({ "src": src }))
}

fn filter_request_headers(headers: &HeaderMap) -> reqwest::header::HeaderMap {
    let mut out = reqwest::header::HeaderMap::new();
    for name in [header::ACCEPT, header::ACCEPT_LANGUAGE] {
        if let Some(value) = headers.get(&name)
            && let Ok(val) = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
        {
            out.insert(name, val);
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN)
        && origin.as_bytes() == b"null"
    {
        out.insert(
            header::ORIGIN,
            reqwest::header::HeaderValue::from_static("null"),
        );
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .unwrap_or("muteki-workspace-browser-proxy");
    if let Ok(val) = reqwest::header::HeaderValue::from_str(ua) {
        out.insert(header::USER_AGENT, val);
    }
    out
}

fn build_response_headers(
    upstream: &reqwest::Response,
    target: &Url,
    is_html: bool,
    ticket: &str,
    request_origin: Option<&str>,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(ct) = upstream.headers().get(header::CONTENT_TYPE)
        && let Ok(val) = HeaderValue::from_bytes(ct.as_bytes())
    {
        headers.insert(header::CONTENT_TYPE, val);
    }
    let allowed_origin = upstream
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .and_then(|v| v.to_str().ok());
    if request_origin == Some("null") && matches!(allowed_origin, Some("*" | "null")) {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("null"),
        );
        if let Some(exposed) = upstream.headers().get(header::ACCESS_CONTROL_EXPOSE_HEADERS)
            && let Ok(val) = HeaderValue::from_bytes(exposed.as_bytes())
        {
            headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, val);
        }
    }
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox allow-forms allow-modals allow-popups allow-scripts"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    if let Some(location) = upstream.headers().get(header::LOCATION).and_then(|v| v.to_str().ok())
        && let Some(rewritten) = rewrite_redirect_location(location, target, ticket)
        && let Ok(val) = HeaderValue::from_str(&rewritten)
    {
        headers.insert(header::LOCATION, val);
    }
    if is_html && !headers.contains_key(header::CONTENT_TYPE) {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    for name in HOP_HEADERS {
        if let Ok(key) = HeaderName::from_bytes(name.as_bytes()) {
            headers.remove(key);
        }
    }
    headers
}

fn rewrite_redirect_location(location: &str, target: &Url, ticket: &str) -> Option<String> {
    let absolute = target.join(location).ok()?;
    if absolute.origin() != target.origin() {
        return None;
    }
    build_proxy_path(&absolute, Some(ticket))
}

fn rewrite_proxied_html(html: &str, target: &Url, ticket: &str) -> String {
    static ATTR_SLASH_RE: OnceLock<regex::Regex> = OnceLock::new();
    static BASE_RE: OnceLock<regex::Regex> = OnceLock::new();
    static HEAD_RE: OnceLock<regex::Regex> = OnceLock::new();

    let scheme = target.scheme();
    let host = url_host_port(target);
    let host_root = format!("{PREFIX}/{ticket}/{scheme}/{host}");
    let path = target.path();
    let dir_path = if path.ends_with('/') {
        path.to_owned()
    } else if let Some(idx) = path.rfind('/') {
        path[..=idx].to_owned()
    } else {
        "/".to_owned()
    };
    let base_href = format!("{host_root}{dir_path}");

    let attr_slash_re = ATTR_SLASH_RE
        .get_or_init(|| regex::Regex::new(r#"(?i)(\s(?:href|src|action)\s*=\s*["'])/"#).unwrap());
    let mut out = attr_slash_re
        .replace_all(html, |caps: &regex::Captures| {
            let full = caps.get(0).unwrap();
            if html.as_bytes().get(full.end()) == Some(&b'/') {
                full.as_str().to_owned()
            } else {
                format!("{}{host_root}/", &caps[1])
            }
        })
        .into_owned();

    let origin = target.origin().ascii_serialization();
    let origin_pattern = format!(
        r#"(?i)(\s(?:href|src|action)\s*=\s*["']){}/"#,
        regex::escape(&origin)
    );
    if let Ok(origin_re) = regex::Regex::new(&origin_pattern) {
        out = origin_re
            .replace_all(&out, |caps: &regex::Captures| {
                format!("{}{host_root}/", &caps[1])
            })
            .into_owned();
    }

    let base_re = BASE_RE.get_or_init(|| regex::Regex::new(r"(?i)<base\s[^>]*>").unwrap());
    let head_re = HEAD_RE.get_or_init(|| regex::Regex::new(r"(?i)<head([^>]*)>").unwrap());
    let base_tag = format!(r#"<base href="{base_href}">"#);
    if base_re.is_match(&out) {
        base_re.replace(&out, base_tag.as_str()).into_owned()
    } else if head_re.is_match(&out) {
        head_re
            .replace(&out, |caps: &regex::Captures| {
                format!("<head{}>{base_tag}", &caps[1])
            })
            .into_owned()
    } else {
        format!("<head>{base_tag}</head>{out}")
    }
}

async fn proxy_get(
    State(state): State<Arc<ProxyState>>,
    Path(raw_path): Path<String>,
    request: Request,
) -> Response {
    let trimmed = raw_path.trim_start_matches('/');
    let (ticket, target_tail) = if trimmed.starts_with("v1.") {
        match trimmed.split_once('/') {
            Some((t, rest)) => (t, rest),
            None => (trimmed, ""),
        }
    } else {
        ("", trimmed)
    };
    let mut target = match parse_target(target_tail) {
        Ok(url) => url,
        Err((status, detail)) => {
            return (status, Json(json!({ "ok": false, "detail": detail }))).into_response();
        }
    };
    let (api_ports, frontend_ports) = control_port_sets(&state, &request);
    let target_port = target_port_str(&target);
    if (api_ports.contains(&target_port) || frontend_ports.contains(&target_port))
        && !allowed_control_origin(&target)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "workspace.browser.control_plane_denied",
                "detail": "预览代理不能访问 Muteki 的服务或工作台端口。"
            })),
        )
            .into_response();
    }

    let target_origin = target.origin().ascii_serialization();
    if !state.valid_ticket(ticket, &target_origin) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Open this preview from the workbench." })),
        )
            .into_response();
    }
    if let Some(q) = request.uri().query()
        && !q.is_empty()
        && target.query().is_none()
    {
        target.set_query(Some(q));
    }

    let client = match shared_proxy_client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let req_headers = filter_request_headers(request.headers());
    let request_origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let upstream = match client.get(target.clone()).headers(req_headers).timeout(Duration::from_secs(30)).send().await {
        Ok(response) => response,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "detail": format!("proxy fetch failed: {err}") })),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::OK);
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let is_html = content_type.to_ascii_lowercase().contains("text/html");
    let headers = build_response_headers(
        &upstream,
        &target,
        is_html,
        ticket,
        request_origin.as_deref(),
    );

    if (300..400).contains(&status.as_u16()) {
        if upstream.headers().contains_key(header::LOCATION) && !headers.contains_key(header::LOCATION)
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "detail": "Preview redirects must stay on the selected service." })),
            )
                .into_response();
        }
        let mut response = Response::new(Body::empty());
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        return response;
    }

    if is_html {
        const MAX_HTML_BYTES: usize = 32 * 1024 * 1024;
        if upstream.content_length().is_some_and(|n| n > MAX_HTML_BYTES as u64) {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "detail": "proxy HTML exceeds 32 MiB limit" })),
            )
                .into_response();
        }
        let mut buf = Vec::new();
        let mut stream = upstream.bytes_stream();
        while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(err) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({ "ok": false, "detail": format!("proxy read failed: {err}") })),
                    )
                        .into_response();
                }
            };
            if buf.len().saturating_add(chunk.len()) > MAX_HTML_BYTES {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "detail": "proxy HTML exceeds 32 MiB limit" })),
                )
                    .into_response();
            }
            buf.extend_from_slice(&chunk);
        }
        let html = String::from_utf8_lossy(&buf);
        let rewritten = rewrite_proxied_html(&html, &target, ticket);
        let mut response = Response::new(Body::from(rewritten));
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        return response;
    }

    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}
