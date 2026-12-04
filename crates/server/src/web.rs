use axum::{
    Json, Router,
    body::Body,
    extract::{Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

const BRAND_VERSION: &str = "daylight-1";
const EMBEDDED_MANIFEST: &str = include_str!("../../../apps/frontend/public/manifest.json");

#[derive(Clone, Copy, Debug, Default)]
pub struct ListenerMeta {
    pub ui: bool,
    pub https: bool,
    pub loopback_ui: bool,
}

#[derive(Clone, Default)]
pub struct WebConfig {
    pub web_dir: Option<PathBuf>,
    pub ui_port: Option<u16>,
}

pub fn brand_router<S: Clone + Send + Sync + 'static>(config: Arc<WebConfig>) -> Router<S> {
    Router::new()
        .route("/brand/icon.png", get(brand_icon))
        .route("/brand/manifest.webmanifest", get(brand_manifest))
        .with_state(config)
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    let base = if let Some(rest) = lower.strip_prefix("[::1]") {
        rest
    } else if let Some(rest) = lower.strip_prefix("127.0.0.1") {
        rest
    } else if let Some(rest) = lower.strip_prefix("localhost") {
        rest
    } else {
        return false;
    };
    base.is_empty()
        || (base.starts_with(':')
            && base.len() > 1
            && base[1..].bytes().all(|b| b.is_ascii_digit()))
}

pub async fn ui_middleware(
    meta: Option<axum::extract::Extension<ListenerMeta>>,
    channel_meta: Option<axum::extract::Extension<crate::channel_server::ChannelRequestMeta>>,
    request: Request,
    next: Next,
) -> Response {
    let meta = meta.map(|axum::extract::Extension(m)| m).unwrap_or_default();
    if channel_meta.is_none() && meta.ui && meta.loopback_ui {
        if let Some(host) = request.headers().get(header::HOST).and_then(|v| v.to_str().ok())
            && !is_loopback_host(host)
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": { "code": "auth.host_invalid", "message": "请使用本机工作台地址。" } })),
            )
                .into_response();
        }
    }
    let is_health = meta.ui && request.uri().path() == "/api/health";
    let mut response = next.run(request).await;
    if is_health {
        response
            .headers_mut()
            .insert("X-Muteki-Workbench", HeaderValue::from_static("1"));
    }
    response
}

async fn brand_icon(Query(query): Query<HashMap<String, String>>) -> Response {
    let size = query
        .get("size")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(192);
    let path = match size {
        180 => "/apple-touch-icon.png",
        512 => "/icon-512.png",
        _ => "/icon-192.png",
    };
    let location = format!("{path}?v={BRAND_VERSION}");
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response()
}

fn brand_surface(raw: Option<&str>) -> String {
    let hex = raw.unwrap_or("").trim().trim_start_matches('#');
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("#{}", hex.to_ascii_lowercase())
    } else {
        "#0f1011".to_owned()
    }
}

async fn brand_manifest(
    State(config): State<Arc<WebConfig>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let manifest_raw = config
        .web_dir
        .as_deref()
        .and_then(|dir| std::fs::read_to_string(dir.join("manifest.json")).ok())
        .unwrap_or_else(|| EMBEDDED_MANIFEST.to_owned());
    let mut manifest: Value =
        serde_json::from_str(&manifest_raw).unwrap_or_else(|_| json!({ "shortcuts": [] }));
    let surface = brand_surface(query.get("surface").map(String::as_str));
    let icons = json!([
        {
            "src": format!("/icon-192.png?v={BRAND_VERSION}"),
            "sizes": "192x192",
            "type": "image/png",
            "purpose": "any maskable"
        },
        {
            "src": format!("/icon-512.png?v={BRAND_VERSION}"),
            "sizes": "512x512",
            "type": "image/png",
            "purpose": "any maskable"
        }
    ]);
    let icon_192 = icons[0].clone();
    manifest["id"] = json!("/chat");
    manifest["scope"] = json!("/");
    manifest["background_color"] = json!(surface);
    manifest["theme_color"] = json!(surface);
    manifest["icons"] = icons;
    if let Some(shortcuts) = manifest["shortcuts"].as_array_mut() {
        for shortcut in shortcuts {
            shortcut["icons"] = json!([icon_192.clone()]);
        }
    }
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/manifest+json"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=3600"),
            ),
        ],
        Json(manifest),
    )
        .into_response()
}

fn legacy_redirect(path: &str, query: Option<&str>) -> Option<String> {
    let target = match path {
        "/task" => "/ctf",
        "/task/workers" => "/ctf/workers",
        "/solve" => "/ctf",
        _ => return None,
    };
    Some(match query {
        Some(q) if !q.is_empty() => format!("{target}?{q}"),
        _ => target.to_owned(),
    })
}

fn decode_percent_segment(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)? as u8;
            let lo = (bytes[i + 2] as char).to_digit(16)? as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn safe_relative_path(uri_path: &str) -> Option<PathBuf> {
    let trimmed = uri_path.trim_start_matches('/');
    if trimmed.is_empty() {
        return Some(PathBuf::from("index.html"));
    }
    let mut rel = PathBuf::new();
    for raw in trimmed.split('/') {
        if raw.is_empty() {
            continue;
        }
        let decoded = decode_percent_segment(raw)?;
        if decoded.is_empty()
            || decoded == "."
            || decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded.contains('\0')
        {
            return None;
        }
        rel.push(decoded);
    }
    if rel.as_os_str().is_empty() {
        rel.push("index.html");
    }
    Some(rel)
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "webmanifest") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn cache_control_for(uri_path: &str, file: &Path) -> &'static str {
    if uri_path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else if file.extension().and_then(|e| e.to_str()) == Some("html") {
        "no-cache"
    } else {
        "public, max-age=3600"
    }
}

fn is_missing_asset_path(uri_path: &str) -> bool {
    uri_path.starts_with("/assets/")
        || uri_path.starts_with("/fonts/")
        || matches!(
            uri_path,
            "/favicon.ico"
                | "/favicon.svg"
                | "/apple-touch-icon.png"
                | "/icon-192.png"
                | "/icon-512.png"
                | "/manifest.json"
        )
}

async fn file_response(path: &Path, uri_path: &str, head_only: bool) -> Response {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let len = bytes.len();
    let body = if head_only {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_for(path)),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control_for(uri_path, path)),
    );
    if let Ok(len_val) = HeaderValue::from_str(&len.to_string()) {
        response.headers_mut().insert(header::CONTENT_LENGTH, len_val);
    }
    response
}

pub async fn serve(
    axum::Extension(config): axum::Extension<Arc<WebConfig>>,
    request: Request,
) -> Response {
    let uri_path = request.uri().path();
    if uri_path.starts_with("/api/") {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({"error":{"code":"capability.unavailable","message":"This operation is not available in the Rust service."},"path":uri_path})),
        )
            .into_response();
    }
    let meta = request
        .extensions()
        .get::<ListenerMeta>()
        .copied()
        .unwrap_or_default();
    if !meta.ui {
        let port = config.ui_port.unwrap_or(3101);
        let path = request
            .uri()
            .path_and_query()
            .map(|v| v.as_str())
            .unwrap_or("/");
        return Redirect::temporary(&format!("http://127.0.0.1:{port}{path}")).into_response();
    }
    let Some(web_dir) = config.web_dir.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let head_only = match *request.method() {
        Method::GET => false,
        Method::HEAD => true,
        _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    if let Some(target) = legacy_redirect(uri_path, request.uri().query()) {
        return Redirect::permanent(&target).into_response();
    }
    let Ok(canonical_root) = std::fs::canonicalize(web_dir) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if let Some(rel) = safe_relative_path(uri_path) {
        let candidate = canonical_root.join(rel);
        if let Ok(canonical_file) = std::fs::canonicalize(&candidate)
            && canonical_file.starts_with(&canonical_root)
            && canonical_file.is_file()
        {
            return file_response(&canonical_file, uri_path, head_only).await;
        }
    }
    if is_missing_asset_path(uri_path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let index = canonical_root.join("index.html");
    file_response(&index, "/index.html", head_only).await
}
