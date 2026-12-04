use crate::{connections, policy};
use base64::Engine as _;
use block2::Block;
use bytes::{Bytes, BytesMut};
use dispatch2::DispatchQueue;
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, Method};
use muteki_channel::OpKind;
use nsh_platform_macos::objc2_foundation::NSString;
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, AnyProtocol, Bool, NSObject, NSObjectProtocol},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::CStr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_STAGED_BODY_BYTES: usize = 256 * 1024 * 1024;
const MAX_TOTAL_STAGED_BYTES: usize = 256 * 1024 * 1024;
const MAX_STAGED_ENTRIES: usize = 64;
const BODY_EVICT_AFTER: Duration = Duration::from_secs(600);
const SCHEME_STREAM_MAX_IN_FLIGHT: usize = 16;
const BRAND_VERSION: &str = "daylight-1";
const EMBEDDED_MANIFEST: &str = include_str!("../../../apps/frontend/public/manifest.json");

#[derive(Default)]
struct BodyStoreInner {
    next_id: u64,
    total_bytes: usize,
    entries: HashMap<u64, (Instant, BytesMut)>,
}

pub struct BodyStore {
    inner: Mutex<BodyStoreInner>,
    max_body_bytes: usize,
    max_total_bytes: usize,
    max_entries: usize,
    ttl: Duration,
}

impl Default for BodyStore {
    fn default() -> Self {
        Self::with_limits(
            MAX_STAGED_BODY_BYTES,
            MAX_TOTAL_STAGED_BYTES,
            MAX_STAGED_ENTRIES,
            BODY_EVICT_AFTER,
        )
    }
}

impl BodyStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_limits(
        max_body_bytes: usize,
        max_total_bytes: usize,
        max_entries: usize,
        ttl: Duration,
    ) -> Self {
        Self {
            inner: Mutex::new(BodyStoreInner::default()),
            max_body_bytes,
            max_total_bytes,
            max_entries,
            ttl,
        }
    }

    fn shrink_if_sparse(entries: &mut HashMap<u64, (Instant, BytesMut)>) {
        if entries.capacity() > 16 && entries.len().saturating_mul(4) <= entries.capacity() {
            entries.shrink_to(entries.len().max(16));
        }
    }

    fn evict_expired(&self, inner: &mut BodyStoreInner, now: Instant) {
        let ttl = self.ttl;
        let mut removed_bytes = 0usize;
        let before = inner.entries.len();
        inner.entries.retain(|_, (created, buf)| {
            let keep = now.saturating_duration_since(*created) <= ttl;
            if !keep {
                removed_bytes = removed_bytes.saturating_add(buf.len());
            }
            keep
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(removed_bytes);
        if inner.entries.len() < before {
            Self::shrink_if_sparse(&mut inner.entries);
        }
    }

    pub fn stage(&self, id: Option<u64>, chunk: &[u8]) -> Result<u64, String> {
        let now = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.evict_expired(&mut guard, now);
        if let Some(existing_id) = id {
            let current_len = guard
                .entries
                .get(&existing_id)
                .map(|(_, buf)| buf.len())
                .ok_or_else(|| "staged body id expired or missing".to_owned())?;
            if current_len.saturating_add(chunk.len()) > self.max_body_bytes {
                return Err("request body exceeds 256 MiB limit".to_owned());
            }
            if guard.total_bytes.saturating_add(chunk.len()) > self.max_total_bytes {
                return Err("staged request bodies exceed global 256 MiB limit".to_owned());
            }
            let entry = guard
                .entries
                .get_mut(&existing_id)
                .expect("verified staged body entry exists");
            entry.0 = now;
            entry.1.extend_from_slice(chunk);
            guard.total_bytes = guard.total_bytes.saturating_add(chunk.len());
            return Ok(existing_id);
        }
        if chunk.len() > self.max_body_bytes {
            return Err("request body exceeds 256 MiB limit".to_owned());
        }
        if guard.entries.len() >= self.max_entries {
            return Err("too many concurrent staged request bodies".to_owned());
        }
        if guard.total_bytes.saturating_add(chunk.len()) > self.max_total_bytes {
            return Err("staged request bodies exceed global 256 MiB limit".to_owned());
        }
        guard.next_id = guard.next_id.wrapping_add(1).max(1);
        let new_id = guard.next_id;
        let mut buf = BytesMut::with_capacity(chunk.len());
        buf.extend_from_slice(chunk);
        guard.entries.insert(new_id, (now, buf));
        guard.total_bytes = guard.total_bytes.saturating_add(chunk.len());
        Ok(new_id)
    }

    pub fn take(&self, id: u64) -> Option<Bytes> {
        let now = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.evict_expired(&mut guard, now);
        let removed = guard.entries.remove(&id);
        if let Some((_, buf)) = removed {
            guard.total_bytes = guard.total_bytes.saturating_sub(buf.len());
            Self::shrink_if_sparse(&mut guard.entries);
            Some(buf.freeze())
        } else {
            None
        }
    }

    pub fn discard(&self, id: u64) -> bool {
        let now = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.evict_expired(&mut guard, now);
        if let Some((_, buf)) = guard.entries.remove(&id) {
            guard.total_bytes = guard.total_bytes.saturating_sub(buf.len());
            Self::shrink_if_sparse(&mut guard.entries);
            true
        } else {
            false
        }
    }
}

fn class(name: &CStr) -> &'static AnyClass {
    AnyClass::get(name).unwrap_or_else(|| panic!("AppKit class {name:?} is missing"))
}

fn ns(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

fn retain(object: &AnyObject) -> Retained<AnyObject> {
    unsafe { Retained::retain(object as *const AnyObject as *mut AnyObject) }.expect("non-null object")
}

fn url_text(url: Option<Retained<AnyObject>>) -> String {
    url.and_then(|url| {
        let text: Option<Retained<NSString>> = unsafe { msg_send![&url, absoluteString] };
        text.map(|text| text.to_string())
    })
    .unwrap_or_default()
}

fn ns_string_from_dict(dict: &AnyObject, key: &str) -> Option<String> {
    unsafe {
        let val: Option<Retained<AnyObject>> = msg_send![dict, objectForKey: &*ns(key)];
        let val = val?;
        let is_str: bool = msg_send![&val, isKindOfClass: class(c"NSString")];
        if !is_str {
            return None;
        }
        let s: Retained<NSString> = Retained::cast_unchecked(val);
        Some(s.to_string())
    }
}

fn ns_u64_from_dict(dict: &AnyObject, key: &str) -> Option<u64> {
    unsafe {
        let val: Option<Retained<AnyObject>> = msg_send![dict, objectForKey: &*ns(key)];
        let val = val?;
        let is_num: bool = msg_send![&val, isKindOfClass: class(c"NSNumber")];
        if is_num {
            let n: u64 = msg_send![&val, unsignedLongLongValue];
            return Some(n);
        }
        let is_str: bool = msg_send![&val, isKindOfClass: class(c"NSString")];
        if is_str {
            let s: Retained<NSString> = Retained::cast_unchecked(val);
            return s.to_string().parse::<u64>().ok();
        }
        None
    }
}

fn sender_is_trusted(message: &AnyObject) -> bool {
    unsafe {
        let frame: Option<Retained<AnyObject>> = msg_send![message, frameInfo];
        let Some(frame) = frame else { return false };
        let is_main: bool = msg_send![&frame, isMainFrame];
        if !is_main {
            return false;
        }
        let request: Retained<AnyObject> = msg_send![&frame, request];
        let url = url_text(msg_send![&request, URL]);
        let expected = crate::bridge::try_context()
            .map(|c| c.origin.as_str())
            .unwrap_or("muteki-app://workbench");
        policy::main_navigation(&url, expected) == policy::MainNavigation::Allow
    }
}

pub struct BodyHandlerIvars {
    store: Arc<BodyStore>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = BodyHandlerIvars]
    #[name = "MutekiBodyHandler"]
    struct MutekiBodyHandler;

    unsafe impl NSObjectProtocol for MutekiBodyHandler {}

    impl MutekiBodyHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:replyHandler:))]
        fn did_receive(
            &self,
            _controller: &AnyObject,
            message: &AnyObject,
            reply_handler: &Block<dyn Fn(*mut AnyObject, *mut NSString)>,
        ) {
            objc2::rc::autoreleasepool(|_| {
                if !sender_is_trusted(message) {
                    let err = ns("untrusted sender origin");
                    reply_handler.call((std::ptr::null_mut(), Retained::as_ptr(&err).cast_mut()));
                    return;
                }
                let parsed = unsafe {
                    let body: Option<Retained<AnyObject>> = msg_send![message, body];
                    let Some(body) = body else {
                        let err = ns("missing message body");
                        reply_handler
                            .call((std::ptr::null_mut(), Retained::as_ptr(&err).cast_mut()));
                        return;
                    };
                    let is_dict: bool = msg_send![&body, isKindOfClass: class(c"NSDictionary")];
                    let is_str: bool = msg_send![&body, isKindOfClass: class(c"NSString")];
                    if is_dict {
                        let id = ns_u64_from_dict(&body, "id");
                        let kind =
                            ns_string_from_dict(&body, "kind").unwrap_or_else(|| "utf8".into());
                        let data = ns_string_from_dict(&body, "data").unwrap_or_default();
                        Ok((id, kind, data))
                    } else if is_str {
                        let text: Retained<NSString> = Retained::cast_unchecked(body);
                        match serde_json::from_str::<Value>(&text.to_string()) {
                            Ok(val) => Ok((
                                val.get("id").and_then(Value::as_u64),
                                val.get("kind")
                                    .and_then(Value::as_str)
                                    .unwrap_or("utf8")
                                    .to_owned(),
                                val.get("data")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned(),
                            )),
                            Err(e) => Err(format!("invalid JSON body payload: {e}")),
                        }
                    } else {
                        Err("body payload must be object or JSON string".to_owned())
                    }
                };
                let (id, kind, data) = match parsed {
                    Ok(v) => v,
                    Err(msg) => {
                        let err = ns(&msg);
                        reply_handler
                            .call((std::ptr::null_mut(), Retained::as_ptr(&err).cast_mut()));
                        return;
                    }
                };
                if kind == "discard" {
                    if let Some(body_id) = id {
                        self.ivars().store.discard(body_id);
                    }
                    unsafe {
                        let ok: Retained<AnyObject> =
                            msg_send![class(c"NSNumber"), numberWithBool: Bool::YES];
                        reply_handler
                            .call((Retained::as_ptr(&ok).cast_mut(), std::ptr::null_mut()));
                    }
                    return;
                }
                let raw_bytes: Result<Vec<u8>, String> = match kind.as_str() {
                    "utf8" => Ok(data.into_bytes()),
                    "base64" => base64::engine::general_purpose::STANDARD
                        .decode(data.as_bytes())
                        .map_err(|e| format!("invalid base64 body: {e}")),
                    other => Err(format!("unsupported body kind: {other}")),
                };
                match raw_bytes.and_then(|bytes| self.ivars().store.stage(id, &bytes)) {
                    Ok(body_id) => unsafe {
                        let num: Retained<AnyObject> =
                            msg_send![class(c"NSNumber"), numberWithUnsignedLongLong: body_id];
                        reply_handler
                            .call((Retained::as_ptr(&num).cast_mut(), std::ptr::null_mut()));
                    },
                    Err(msg) => {
                        let err = ns(&msg);
                        reply_handler
                            .call((std::ptr::null_mut(), Retained::as_ptr(&err).cast_mut()));
                    }
                }
            });
        }
    }
);

impl MutekiBodyHandler {
    fn new(mtm: MainThreadMarker, store: Arc<BodyStore>) -> Retained<Self> {
        if let Some(protocol) = AnyProtocol::get(c"WKScriptMessageHandlerWithReply") {
            unsafe extern "C" {
                fn class_addProtocol(class: *mut AnyClass, protocol: *const AnyProtocol) -> Bool;
            }
            let cls = Self::class();
            if !cls.conforms_to(protocol) {
                unsafe {
                    class_addProtocol(cls as *const AnyClass as *mut AnyClass, protocol);
                }
            }
        }
        let this = mtm.alloc::<Self>().set_ivars(BodyHandlerIvars { store });
        unsafe { msg_send![super(this), init] }
    }
}

struct ActiveTask {
    task: Retained<AnyObject>,
    stopped: Arc<AtomicBool>,
    abort: Option<tokio::task::AbortHandle>,
}

thread_local! {
    static ACTIVE_TASKS: RefCell<HashMap<usize, ActiveTask>> = RefCell::new(HashMap::new());
}

fn dispatch_response_on_main(
    task: &AnyObject,
    url: &str,
    status: u16,
    headers: &[(String, String)],
) {
    objc2::rc::autoreleasepool(|_| unsafe {
        let ns_url: Option<Retained<AnyObject>> =
            msg_send![class(c"NSURL"), URLWithString: &*ns(url)];
        let Some(ns_url) = ns_url else { return };
        let dict: Retained<AnyObject> = msg_send![class(c"NSMutableDictionary"), dictionary];
        for (k, v) in headers {
            let _: () = msg_send![&dict, setObject: &*ns(v), forKey: &*ns(k)];
        }
        let alloc: Allocated<AnyObject> = msg_send![class(c"NSHTTPURLResponse"), alloc];
        let response: Option<Retained<AnyObject>> = msg_send![
            alloc,
            initWithURL: &*ns_url,
            statusCode: status as isize,
            HTTPVersion: &*ns("HTTP/1.1"),
            headerFields: &*dict
        ];
        if let Some(response) = response {
            let _: () = msg_send![task, didReceiveResponse: &*response];
        }
    });
}

fn dispatch_data_on_main(task: &AnyObject, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    objc2::rc::autoreleasepool(|_| unsafe {
        let data: Retained<AnyObject> = msg_send![
            class(c"NSData"),
            dataWithBytes: bytes.as_ptr() as *const std::ffi::c_void,
            length: bytes.len()
        ];
        let _: () = msg_send![task, didReceiveData: &*data];
    });
}

fn dispatch_finish_on_main(task: &AnyObject) {
    objc2::rc::autoreleasepool(|_| unsafe {
        let _: () = msg_send![task, didFinish];
    });
}

fn dispatch_fail_on_main(task: &AnyObject, code: isize, message: &str) {
    objc2::rc::autoreleasepool(|_| unsafe {
        let info: Retained<AnyObject> = msg_send![
            class(c"NSDictionary"),
            dictionaryWithObject: &*ns(message),
            forKey: &*ns("NSLocalizedDescription")
        ];
        let error: Retained<AnyObject> = msg_send![
            class(c"NSError"),
            errorWithDomain: &*ns("MutekiSchemeError"),
            code: code,
            userInfo: &*info
        ];
        let _: () = msg_send![task, didFailWithError: &*error];
    });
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

fn brand_surface(raw: Option<&str>) -> String {
    let hex = raw.unwrap_or("").trim().trim_start_matches('#');
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("#{}", hex.to_ascii_lowercase())
    } else {
        "#0f1011".to_owned()
    }
}

fn serve_static(
    frontend_dir: &Path,
    method: &str,
    uri_path: &str,
    query: Option<&str>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let cors = |mut headers: Vec<(String, String)>| {
        headers.push(("Access-Control-Allow-Origin".into(), "*".into()));
        headers.push(("Access-Control-Expose-Headers".into(), "*".into()));
        headers
    };
    if method == "OPTIONS" {
        return (
            204,
            cors(vec![
                (
                    "Access-Control-Allow-Methods".into(),
                    "GET,HEAD,OPTIONS".into(),
                ),
                ("Access-Control-Allow-Headers".into(), "*".into()),
            ]),
            Vec::new(),
        );
    }
    let head_only = match method {
        "GET" => false,
        "HEAD" => true,
        _ => {
            return (
                405,
                cors(vec![("Content-Type".into(), "text/plain; charset=utf-8".into())]),
                b"Method Not Allowed".to_vec(),
            );
        }
    };

    if uri_path == "/brand/manifest.webmanifest" {
        let surface_param = query.and_then(|q| {
            q.split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(k, _)| *k == "surface")
                .map(|(_, v)| v)
        });
        let manifest_raw = std::fs::read_to_string(frontend_dir.join("manifest.json"))
            .unwrap_or_else(|_| EMBEDDED_MANIFEST.to_owned());
        let mut manifest: Value =
            serde_json::from_str(&manifest_raw).unwrap_or_else(|_| json!({ "shortcuts": [] }));
        let surface = brand_surface(surface_param);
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
        let body = if head_only {
            Vec::new()
        } else {
            serde_json::to_vec(&manifest).unwrap_or_default()
        };
        return (
            200,
            cors(vec![
                (
                    "Content-Type".into(),
                    "application/manifest+json; charset=utf-8".into(),
                ),
                ("Cache-Control".into(), "public, max-age=3600".into()),
                ("Content-Length".into(), body.len().to_string()),
            ]),
            body,
        );
    }

    let effective_path = if uri_path == "/brand/icon.png" {
        let size = query
            .and_then(|q| {
                q.split('&')
                    .filter_map(|p| p.split_once('='))
                    .find(|(k, _)| *k == "size")
                    .and_then(|(_, v)| v.parse::<u16>().ok())
            })
            .unwrap_or(192);
        match size {
            180 => "/apple-touch-icon.png",
            512 => "/icon-512.png",
            _ => "/icon-192.png",
        }
    } else {
        uri_path
    };

    let Ok(canonical_root) = std::fs::canonicalize(frontend_dir) else {
        return (
            503,
            cors(vec![("Content-Type".into(), "text/plain; charset=utf-8".into())]),
            b"Frontend assets unavailable".to_vec(),
        );
    };

    let target = safe_relative_path(effective_path).and_then(|rel| {
        let candidate = canonical_root.join(rel);
        std::fs::canonicalize(&candidate)
            .ok()
            .filter(|f| f.starts_with(&canonical_root) && f.is_file())
    });

    let file = match target {
        Some(f) => f,
        None if is_missing_asset_path(effective_path) => {
            return (
                404,
                cors(vec![("Content-Type".into(), "text/plain; charset=utf-8".into())]),
                b"Not Found".to_vec(),
            );
        }
        None => canonical_root.join("index.html"),
    };

    let Ok(bytes) = std::fs::read(&file) else {
        return (
            404,
            cors(vec![("Content-Type".into(), "text/plain; charset=utf-8".into())]),
            b"Not Found".to_vec(),
        );
    };
    let len = bytes.len();
    let body = if head_only { Vec::new() } else { bytes };
    (
        200,
        cors(vec![
            ("Content-Type".into(), content_type_for(&file).into()),
            (
                "Cache-Control".into(),
                cache_control_for(effective_path, &file).into(),
            ),
            ("Content-Length".into(), len.to_string()),
        ]),
        body,
    )
}

fn read_request_headers(request: &AnyObject) -> HeaderMap {
    let mut headers = HeaderMap::new();
    unsafe {
        let dict: Option<Retained<AnyObject>> = msg_send![request, allHTTPHeaderFields];
        let Some(dict) = dict else { return headers };
        let keys: Retained<AnyObject> = msg_send![&dict, allKeys];
        let count: usize = msg_send![&keys, count];
        for i in 0..count {
            let key_obj: Retained<AnyObject> = msg_send![&keys, objectAtIndex: i];
            let is_key_str: bool = msg_send![&key_obj, isKindOfClass: class(c"NSString")];
            if !is_key_str {
                continue;
            }
            let val_obj: Option<Retained<AnyObject>> = msg_send![&dict, objectForKey: &*key_obj];
            let Some(val_obj) = val_obj else { continue };
            let is_val_str: bool = msg_send![&val_obj, isKindOfClass: class(c"NSString")];
            if !is_val_str {
                continue;
            }
            let k: Retained<NSString> = Retained::cast_unchecked(key_obj);
            let v: Retained<NSString> = Retained::cast_unchecked(val_obj);
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(k.to_string().as_bytes()),
                HeaderValue::from_str(&v.to_string()),
            ) {
                headers.append(name, value);
            }
        }
    }
    headers
}

fn read_fallback_body(request: &AnyObject) -> Bytes {
    unsafe {
        let body: Option<Retained<AnyObject>> = msg_send![request, HTTPBody];
        if let Some(data) = body {
            let length: usize = msg_send![&data, length];
            if length > 0 {
                let ptr: *const u8 = msg_send![&data, bytes];
                if !ptr.is_null() {
                    return Bytes::copy_from_slice(std::slice::from_raw_parts(ptr, length));
                }
            }
            return Bytes::new();
        }
        let stream: Option<Retained<AnyObject>> = msg_send![request, HTTPBodyStream];
        let Some(stream) = stream else {
            return Bytes::new();
        };
        let _: () = msg_send![&stream, open];
        let mut out = BytesMut::new();
        let mut buf = [0u8; 65536];
        loop {
            let has_bytes: Bool = msg_send![&stream, hasBytesAvailable];
            if !has_bytes.as_bool() {
                break;
            }
            let n: isize = msg_send![&stream, read: buf.as_mut_ptr(), maxLength: buf.len()];
            if n <= 0 {
                break;
            }
            let count = n as usize;
            if out.len().saturating_add(count) > MAX_STAGED_BODY_BYTES {
                break;
            }
            out.extend_from_slice(&buf[..count]);
        }
        let _: () = msg_send![&stream, close];
        out.freeze()
    }
}

pub struct SchemeHandlerIvars {
    window_id: Option<String>,
    store: Option<Arc<BodyStore>>,
    frontend_dir: PathBuf,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SchemeHandlerIvars]
    #[name = "MutekiSchemeHandler"]
    struct MutekiSchemeHandler;

    unsafe impl NSObjectProtocol for MutekiSchemeHandler {}

    impl MutekiSchemeHandler {
        #[unsafe(method(webView:startURLSchemeTask:))]
        fn start_task(&self, _web: &AnyObject, task: &AnyObject) {
            objc2::rc::autoreleasepool(|_| self.start_task_inner(task));
        }

        #[unsafe(method(webView:stopURLSchemeTask:))]
        fn stop_task(&self, _web: &AnyObject, task: &AnyObject) {
            objc2::rc::autoreleasepool(|_| {
                let task_key = task as *const AnyObject as usize;
                ACTIVE_TASKS.with(|tasks| {
                    if let Some(entry) = tasks.borrow_mut().remove(&task_key) {
                        entry.stopped.store(true, Ordering::SeqCst);
                        if let Some(abort) = entry.abort {
                            abort.abort();
                        }
                    }
                });
            });
        }
    }
);

impl MutekiSchemeHandler {
    fn start_task_inner(&self, task: &AnyObject) {
        let (url_str, method_str, headers) = unsafe {
            let request: Retained<AnyObject> = msg_send![task, request];
            let url_str = url_text(msg_send![&request, URL]);
            let method_ns: Option<Retained<NSString>> = msg_send![&request, HTTPMethod];
            let method_str = method_ns
                .map(|m| m.to_string().to_ascii_uppercase())
                .unwrap_or_else(|| "GET".into());
            let headers = read_request_headers(&request);
            (url_str, method_str, headers)
        };

        let Ok(parsed) = url::Url::parse(&url_str) else {
            dispatch_fail_on_main(task, -1000, "Invalid URL");
            return;
        };
        if parsed.scheme() != "muteki-app" || parsed.host_str() != Some("workbench") {
            let body = b"Forbidden";
            dispatch_response_on_main(
                task,
                &url_str,
                403,
                &[
                    ("Content-Type".into(), "text/plain; charset=utf-8".into()),
                    ("Content-Length".into(), body.len().to_string()),
                ],
            );
            dispatch_data_on_main(task, body);
            dispatch_finish_on_main(task);
            return;
        }

        let path = parsed.path();
        let path_and_query = match parsed.query() {
            Some(q) if !q.is_empty() => format!("{path}?{q}"),
            _ => path.to_owned(),
        };

        if !path.starts_with("/api/") {
            let (status, resp_headers, body) =
                serve_static(&self.ivars().frontend_dir, &method_str, path, parsed.query());
            dispatch_response_on_main(task, &url_str, status, &resp_headers);
            dispatch_data_on_main(task, &body);
            dispatch_finish_on_main(task);
            return;
        }

        let Some(window_id) = self.ivars().window_id.clone() else {
            let body = b"Forbidden";
            dispatch_response_on_main(
                task,
                &url_str,
                403,
                &[
                    ("Content-Type".into(), "text/plain; charset=utf-8".into()),
                    ("Content-Length".into(), body.len().to_string()),
                ],
            );
            dispatch_data_on_main(task, body);
            dispatch_finish_on_main(task);
            return;
        };

        if method_str == "OPTIONS" {
            dispatch_response_on_main(
                task,
                &url_str,
                204,
                &[
                    ("Access-Control-Allow-Origin".into(), "*".into()),
                    (
                        "Access-Control-Allow-Methods".into(),
                        "GET,HEAD,POST,PUT,PATCH,DELETE,OPTIONS".into(),
                    ),
                    ("Access-Control-Allow-Headers".into(), "*".into()),
                    ("Access-Control-Expose-Headers".into(), "*".into()),
                ],
            );
            dispatch_finish_on_main(task);
            return;
        }

        let method = match Method::from_bytes(method_str.as_bytes()) {
            Ok(m) => m,
            Err(_) => {
                let body = b"Method Not Allowed";
                dispatch_response_on_main(
                    task,
                    &url_str,
                    405,
                    &[
                        ("Content-Type".into(), "text/plain; charset=utf-8".into()),
                        ("Access-Control-Allow-Origin".into(), "*".into()),
                        ("Content-Length".into(), body.len().to_string()),
                    ],
                );
                dispatch_data_on_main(task, body);
                dispatch_finish_on_main(task);
                return;
            }
        };

        let body = if let Some(body_id) = headers
            .get("x-muteki-body-id")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            self.ivars()
                .store
                .as_ref()
                .and_then(|store| store.take(body_id))
                .unwrap_or_default()
        } else {
            let request: Retained<AnyObject> = unsafe { msg_send![task, request] };
            read_fallback_body(&request)
        };

        let is_sse = method == Method::GET
            && headers
                .get(http::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("text/event-stream"));
        let op_kind = if is_sse {
            OpKind::EventStream
        } else {
            OpKind::Rpc
        };

        let task_key = task as *const AnyObject as usize;
        let stopped = Arc::new(AtomicBool::new(false));
        ACTIVE_TASKS.with(|tasks| {
            tasks.borrow_mut().insert(
                task_key,
                ActiveTask {
                    task: retain(task),
                    stopped: stopped.clone(),
                    abort: None,
                },
            );
        });

        let task_stopped = stopped.clone();
        let join = connections::runtime_handle().spawn(async move {
            let result = connections::dispatch_request(
                &window_id,
                method,
                &path_and_query,
                headers,
                body,
                op_kind,
            )
            .await;
            if task_stopped.load(Ordering::SeqCst) {
                return;
            }
            match result {
                Err(error) => {
                    let payload = json!({
                        "error": {
                            "code": error.code,
                            "message": error.message,
                        }
                    })
                    .to_string()
                    .into_bytes();
                    let resp_headers = vec![
                        ("Content-Type".into(), "application/json; charset=utf-8".into()),
                        ("Access-Control-Allow-Origin".into(), "*".into()),
                        ("Access-Control-Expose-Headers".into(), "*".into()),
                        ("Content-Length".into(), payload.len().to_string()),
                    ];
                    let flag = task_stopped.clone();
                    let u = url_str.clone();
                    DispatchQueue::main().exec_async(move || {
                        if flag.load(Ordering::SeqCst) {
                            return;
                        }
                        objc2::rc::autoreleasepool(|_| {
                            ACTIVE_TASKS.with(|tasks| {
                                if let Some(entry) = tasks.borrow_mut().remove(&task_key) {
                                    dispatch_response_on_main(&entry.task, &u, 502, &resp_headers);
                                    dispatch_data_on_main(&entry.task, &payload);
                                    dispatch_finish_on_main(&entry.task);
                                }
                            });
                        });
                    });
                }
                Ok(mut resp) => {
                    let status = resp.status.as_u16();
                    let mut resp_headers: Vec<(String, String)> = resp
                        .headers
                        .iter()
                        .filter_map(|(k, v)| {
                            v.to_str()
                                .ok()
                                .map(|val| (k.as_str().to_owned(), val.to_owned()))
                        })
                        .collect();
                    resp_headers.push(("Access-Control-Allow-Origin".into(), "*".into()));
                    resp_headers.push(("Access-Control-Expose-Headers".into(), "*".into()));

                    let flag = task_stopped.clone();
                    let u = url_str.clone();
                    DispatchQueue::main().exec_async(move || {
                        if flag.load(Ordering::SeqCst) {
                            return;
                        }
                        objc2::rc::autoreleasepool(|_| {
                            ACTIVE_TASKS.with(|tasks| {
                                if let Some(entry) = tasks.borrow().get(&task_key) {
                                    dispatch_response_on_main(
                                        &entry.task,
                                        &u,
                                        status,
                                        &resp_headers,
                                    );
                                }
                            });
                        });
                    });

                    let permits = Arc::new(tokio::sync::Semaphore::new(SCHEME_STREAM_MAX_IN_FLIGHT));
                    loop {
                        let Ok(permit) = permits.clone().acquire_owned().await else {
                            return;
                        };
                        if task_stopped.load(Ordering::SeqCst) {
                            return;
                        }
                        let Some(chunk) = resp.body.next().await else {
                            break;
                        };
                        if task_stopped.load(Ordering::SeqCst) {
                            return;
                        }
                        match chunk {
                            Ok(bytes) if !bytes.is_empty() => {
                                let flag = task_stopped.clone();
                                DispatchQueue::main().exec_async(move || {
                                    let _permit = permit;
                                    if flag.load(Ordering::SeqCst) {
                                        return;
                                    }
                                    objc2::rc::autoreleasepool(|_| {
                                        ACTIVE_TASKS.with(|tasks| {
                                            if let Some(entry) = tasks.borrow().get(&task_key) {
                                                dispatch_data_on_main(&entry.task, &bytes);
                                            }
                                        });
                                    });
                                });
                            }
                            Ok(_) => {
                                drop(permit);
                            }
                            Err(err) => {
                                drop(permit);
                                let flag = task_stopped.clone();
                                let msg = err.to_string();
                                DispatchQueue::main().exec_async(move || {
                                    if flag.load(Ordering::SeqCst) {
                                        return;
                                    }
                                    objc2::rc::autoreleasepool(|_| {
                                        ACTIVE_TASKS.with(|tasks| {
                                            if let Some(entry) = tasks.borrow_mut().remove(&task_key)
                                            {
                                                dispatch_fail_on_main(&entry.task, -1, &msg);
                                            }
                                        });
                                    });
                                });
                                return;
                            }
                        }
                    }

                    if !task_stopped.load(Ordering::SeqCst) {
                        let flag = task_stopped.clone();
                        DispatchQueue::main().exec_async(move || {
                            if flag.load(Ordering::SeqCst) {
                                return;
                            }
                            objc2::rc::autoreleasepool(|_| {
                                ACTIVE_TASKS.with(|tasks| {
                                    if let Some(entry) = tasks.borrow_mut().remove(&task_key) {
                                        dispatch_finish_on_main(&entry.task);
                                    }
                                });
                            });
                        });
                    }
                }
            }
        });

        ACTIVE_TASKS.with(|tasks| {
            if let Some(entry) = tasks.borrow_mut().get_mut(&task_key) {
                entry.abort = Some(join.abort_handle());
            }
        });
    }
    fn new(
        mtm: MainThreadMarker,
        window_id: Option<String>,
        store: Option<Arc<BodyStore>>,
        frontend_dir: PathBuf,
    ) -> Retained<Self> {
        if let Some(protocol) = AnyProtocol::get(c"WKURLSchemeHandler") {
            unsafe extern "C" {
                fn class_addProtocol(class: *mut AnyClass, protocol: *const AnyProtocol) -> Bool;
            }
            let cls = Self::class();
            if !cls.conforms_to(protocol) {
                unsafe {
                    class_addProtocol(cls as *const AnyClass as *mut AnyClass, protocol);
                }
            }
        }
        let this = mtm.alloc::<Self>().set_ivars(SchemeHandlerIvars {
            window_id,
            store,
            frontend_dir,
        });
        unsafe { msg_send![super(this), init] }
    }
}

static FRONTEND_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_frontend_dir(dir: PathBuf) {
    let _ = FRONTEND_DIR.set(dir);
}

pub fn frontend_dir() -> PathBuf {
    FRONTEND_DIR
        .get()
        .cloned()
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/frontend/dist"))
}

pub fn configure_webview(mtm: MainThreadMarker, config: &AnyObject, window_id: Option<&str>) {
    let store = window_id.map(|_| BodyStore::new());
    let scheme_handler = MutekiSchemeHandler::new(
        mtm,
        window_id.map(str::to_owned),
        store.clone(),
        frontend_dir(),
    );
    unsafe {
        let _: () = msg_send![config, setURLSchemeHandler: &*scheme_handler, forURLScheme: &*ns("muteki-app")];
        if let Some(store) = store {
            let body_handler = MutekiBodyHandler::new(mtm, store);
            let controller: Retained<AnyObject> = msg_send![config, userContentController];
            let world: Retained<AnyObject> = msg_send![class(c"WKContentWorld"), pageWorld];
            let _: () = msg_send![
                &controller,
                addScriptMessageHandlerWithReply: &*body_handler,
                contentWorld: &*world,
                name: &*ns("mutekiBody")
            ];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_store_enforces_caps_discard_and_ttl() {
        let store = BodyStore::with_limits(100, 150, 3, Duration::from_secs(60));

        assert!(store.stage(None, &[1u8; 101]).is_err());

        let id1 = store.stage(None, &[1u8; 80]).unwrap();
        assert!(store.stage(None, &[2u8; 80]).is_err());
        assert!(store.stage(Some(id1), &[3u8; 21]).is_err());

        assert!(store.discard(id1));
        assert!(!store.discard(id1));
        let id2 = store.stage(None, &[2u8; 80]).unwrap();
        assert_eq!(store.take(id2).unwrap().len(), 80);

        let e1 = store.stage(None, b"a").unwrap();
        let e2 = store.stage(None, b"b").unwrap();
        let e3 = store.stage(None, b"c").unwrap();
        assert!(store.stage(None, b"d").is_err());
        assert_eq!(store.take(e1).unwrap().as_ref(), b"a");
        let e4 = store.stage(None, b"d").unwrap();
        assert!(store.discard(e2));
        assert!(store.discard(e3));
        assert!(store.discard(e4));

        let short_ttl = BodyStore::with_limits(100, 100, 2, Duration::from_millis(15));
        let _old = short_ttl.stage(None, &[9u8; 90]).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let fresh = short_ttl.stage(None, &[8u8; 90]).unwrap();
        assert_eq!(short_ttl.take(fresh).unwrap().len(), 90);
    }
}
