//! What each chat's agent is driving in the current turn: its browser pages
//! and computer-use apps, each with its latest picture, for the live dock.
//! Pictures come from the agent's own screenshots and, while the dock is
//! watched, from fresh headless browser captures. Computer pictures come only
//! from explicit agent screenshots: CUA app lookup/capture can launch apps.

use crate::AppState;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// A fresh capture is taken at most this often per item while watched.
const REFRESH: Duration = Duration::from_secs(3);
const PICTURE_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct Picture {
    mime: String,
    bytes: axum::body::Bytes,
    version: u64,
}

struct Item {
    key: String,
    kind: &'static str,
    label: String,
    detail: String,
    host: String,
    app_id: String,
    updated_ms: u64,
    picture: Option<Picture>,
    attempted: Option<Instant>,
    refreshing: bool,
}

#[derive(Default)]
struct Thread {
    turn: String,
    items: Vec<Item>,
}

#[derive(Default)]
struct HubState {
    threads: HashMap<String, Thread>,
    total_bytes: usize,
}

#[derive(Default)]
pub struct Hub {
    state: Mutex<HubState>,
    next: std::sync::atomic::AtomicU64,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn mime_of(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { Some("image/png") }
    else if bytes.starts_with(&[0xff, 0xd8, 0xff]) { Some("image/jpeg") }
    else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { Some("image/webp") }
    else { None }
}

async fn read_picture(path: &str) -> Option<Vec<u8>> {
    let metadata = tokio::fs::metadata(path).await.ok()?;
    if !metadata.is_file() || metadata.len() > PICTURE_MAX_BYTES { return None; }
    tokio::fs::read(path).await.ok()
}

/// The chat's running turn, or "" when it is idle.
pub fn running_turn(s: &AppState, thread_id: &str) -> String {
    s.store
        .conversation_running_turn_id(thread_id)
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_default()
}

/// "Window: \"title\", App: Name." heads each CUA app state.
fn window_and_app(text: &str) -> (Option<String>, Option<String>) {
    let line = text.lines().find(|line| line.contains("App: ")).unwrap_or("");
    let app = line.rsplit_once("App: ").map(|(_, rest)| rest.trim().trim_end_matches('.').trim().to_owned())
        .filter(|name| !name.is_empty());
    let window = line.split_once("Window: \"").and_then(|(_, rest)| rest.rsplit_once("\", App:").map(|(title, _)| title.to_owned()))
        .filter(|title| !title.is_empty());
    (window, app)
}

fn thread_picture_bytes(thread: &Thread) -> usize {
    thread
        .items
        .iter()
        .filter_map(|item| item.picture.as_ref())
        .map(|pic| pic.bytes.len())
        .sum()
}

fn evict_pictures_for_budget(state: &mut HubState, incoming_bytes: usize, keep_thread: &str, keep_key: &str) {
    while state.total_bytes.saturating_add(incoming_bytes) > MAX_TOTAL_BYTES {
        let candidate = state
            .threads
            .iter()
            .flat_map(|(tid, th)| {
                let same_thread = tid == keep_thread;
                th.items.iter().enumerate().filter_map(move |(idx, item)| {
                    if item.picture.is_none() {
                        return None;
                    }
                    let same_item = same_thread && item.key == keep_key;
                    if same_item {
                        return None;
                    }
                    Some(((same_thread, item.updated_ms), tid.clone(), idx))
                })
            })
            .min_by_key(|(rank, _, _)| *rank);
        let Some((_, evict_tid, evict_idx)) = candidate else {
            break;
        };
        if let Some(th) = state.threads.get_mut(&evict_tid)
            && let Some(item) = th.items.get_mut(evict_idx)
            && let Some(pic) = item.picture.take()
        {
            state.total_bytes = state.total_bytes.saturating_sub(pic.bytes.len());
        }
    }
}

fn set_item_picture(state: &mut HubState, thread_id: &str, item_idx: usize, picture: Picture) {
    if let Some(th) = state.threads.get_mut(thread_id)
        && let Some(item) = th.items.get_mut(item_idx)
        && let Some(old) = item.picture.take()
    {
        state.total_bytes = state.total_bytes.saturating_sub(old.bytes.len());
    }
    let incoming = picture.bytes.len();
    if incoming > MAX_TOTAL_BYTES {
        return;
    }
    let keep_key = state
        .threads
        .get(thread_id)
        .and_then(|th| th.items.get(item_idx))
        .map(|item| item.key.clone())
        .unwrap_or_default();
    evict_pictures_for_budget(state, incoming, thread_id, &keep_key);
    if state.total_bytes.saturating_add(incoming) > MAX_TOTAL_BYTES {
        return;
    }
    if let Some(th) = state.threads.get_mut(thread_id)
        && let Some(item) = th.items.get_mut(item_idx)
    {
        state.total_bytes = state.total_bytes.saturating_add(incoming);
        item.picture = Some(picture);
    }
}

impl Hub {
    pub fn total_bytes(&self) -> usize {
        self.state.lock().unwrap().total_bytes
    }

    pub fn record_picture(
        &self,
        thread_id: &str,
        turn: &str,
        key: &str,
        kind: &'static str,
        bytes: Vec<u8>,
    ) -> bool {
        let Some(shot) = self.picture(bytes) else {
            return false;
        };
        self.upsert(thread_id, turn, key, kind, Some(shot), |_| {});
        true
    }

    pub(crate) fn clear_computer(&self, thread_id: &str, turn: &str) {
        let mut state = self.state.lock().unwrap();
        let mut removed_bytes = 0usize;
        if let Some(thread) = state.threads.get_mut(thread_id).filter(|thread| thread.turn == turn) {
            thread.items.retain(|item| {
                if item.kind == "computer" {
                    if let Some(pic) = &item.picture {
                        removed_bytes = removed_bytes.saturating_add(pic.bytes.len());
                    }
                    false
                } else {
                    true
                }
            });
        }
        state.total_bytes = state.total_bytes.saturating_sub(removed_bytes);
    }

    /// Drop the previous turn's pictures as soon as its state is committed.
    pub(crate) fn retain_turn(&self, thread_id: &str, turn: &str) {
        let mut state = self.state.lock().unwrap();
        if state.threads.get(thread_id).is_some_and(|thread| thread.turn != turn || turn.is_empty()) {
            if let Some(removed) = state.threads.remove(thread_id) {
                state.total_bytes = state.total_bytes.saturating_sub(thread_picture_bytes(&removed));
            }
        }
    }

    fn upsert(
        &self,
        thread_id: &str,
        turn: &str,
        key: &str,
        kind: &'static str,
        shot: Option<Picture>,
        update: impl FnOnce(&mut Item),
    ) {
        let mut state = self.state.lock().unwrap();
        if !state.threads.contains_key(thread_id) && state.threads.len() >= 64 {
            if let Some(evict) = state
                .threads
                .iter()
                .min_by_key(|(_, th)| th.items.iter().map(|i| i.updated_ms).max().unwrap_or(0))
                .map(|(k, _)| k.clone())
            {
                if let Some(removed) = state.threads.remove(&evict) {
                    state.total_bytes = state.total_bytes.saturating_sub(thread_picture_bytes(&removed));
                }
            }
        }
        let mut cleared_bytes = 0usize;
        let index = {
            let thread = state.threads.entry(thread_id.to_owned()).or_default();
            if thread.turn != turn {
                cleared_bytes = cleared_bytes.saturating_add(thread_picture_bytes(thread));
                thread.turn = turn.to_owned();
                thread.items.clear();
            }
            let index = match thread.items.iter().position(|item| item.key == key) {
                Some(index) => index,
                None => {
                    if thread.items.len() >= 12 {
                        if let Some((oldest_idx, _)) = thread.items.iter().enumerate().min_by_key(|(_, item)| item.updated_ms) {
                            let removed = thread.items.remove(oldest_idx);
                            if let Some(pic) = removed.picture {
                                cleared_bytes = cleared_bytes.saturating_add(pic.bytes.len());
                            }
                        }
                    }
                    thread.items.push(Item { key: key.to_owned(), kind, label: String::new(), detail: String::new(),
                        host: String::new(), app_id: String::new(), updated_ms: 0, picture: None, attempted: None, refreshing: false });
                    thread.items.len() - 1
                }
            };
            let item = &mut thread.items[index];
            item.updated_ms = now_ms();
            update(item);
            index
        };
        state.total_bytes = state.total_bytes.saturating_sub(cleared_bytes);
        if let Some(pic) = shot {
            set_item_picture(&mut state, thread_id, index, pic);
        }
    }

    fn picture(&self, bytes: Vec<u8>) -> Option<Picture> {
        if bytes.len() as u64 > PICTURE_MAX_BYTES || bytes.len() > MAX_TOTAL_BYTES {
            return None;
        }
        let mime = mime_of(&bytes)?;
        let version = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        Some(Picture { mime: mime.to_owned(), bytes: axum::body::Bytes::from(bytes), version })
    }

    /// One successful `chat_browser_*` result.
    pub async fn browser(&self, s: &AppState, thread_id: &str, turn: &str, result: &Value) {
        if turn.is_empty() { return; }
        let host = result["host"].as_str().unwrap_or("browser").to_owned();
        let url = result["url"].as_str().unwrap_or("").to_owned();
        let title = result["title"].as_str().unwrap_or("").to_owned();
        let shot = match result["path"].as_str().filter(|_| result["capture_id"].is_string()) {
            Some(path) => read_picture(path).await.and_then(|bytes| self.picture(bytes)),
            None => None,
        };
        let _guard = s.chat.active.lock().await;
        if running_turn(s, thread_id) != turn { return; }
        self.upsert(thread_id, turn, &format!("browser:{host}"), "browser", shot, |item| {
            item.host = host;
            if !url.is_empty() {
                let site = url::Url::parse(&url).ok().and_then(|parsed| parsed.host_str().map(str::to_owned)).unwrap_or_default();
                item.label = if title.is_empty() { site } else { title };
                item.detail = url;
            }
        });
    }

    /// One `chat_computer_js` result: `surface` is the CUA tool surface meta.
    pub async fn computer(&self, s: &AppState, thread_id: &str, turn: &str, surface: &Value, result: &Value) {
        let Some(app_id) = surface["app"]["appId"].as_str().filter(|id| !id.is_empty()).map(str::to_owned) else { return };
        if turn.is_empty() { return; }
        let blocks = result["content"].as_array().cloned().unwrap_or_default();
        let (window, app) = blocks.iter().filter_map(|block| block["text"].as_str()).map(window_and_app)
            .find(|(window, app)| window.is_some() || app.is_some()).unwrap_or_default();
        let mut shot = None;
        for path in blocks.iter().rev().filter(|block| block["type"] == "image").filter_map(|block| block["path"].as_str()) {
            if let Some(bytes) = read_picture(path).await { shot = self.picture(bytes); break; }
        }
        let _guard = s.chat.active.lock().await;
        if running_turn(s, thread_id) != turn { return; }
        self.upsert(thread_id, turn, &format!("computer:{app_id}"), "computer", shot, |item| {
            item.host = "computer".into();
            item.app_id = app_id.clone();
            if let Some(app) = app { item.label = app; } else if item.label.is_empty() { item.label = app_id; }
            if let Some(window) = window { item.detail = window; }
        });
    }

    fn snapshot(&self, thread_id: &str, turn: &str) -> Value {
        let state = self.state.lock().unwrap();
        let items: Vec<Value> = state.threads.get(thread_id).filter(|thread| !turn.is_empty() && thread.turn == turn)
            .map(|thread| thread.items.iter().map(|item| json!({"key": item.key, "kind": item.kind, "label": item.label,
                "detail": item.detail, "host": item.host, "app_id": item.app_id, "updated_at": item.updated_ms,
                "picture": item.picture.as_ref().map(|picture| picture.version)})).collect())
            .unwrap_or_default();
        json!({"turn_id": turn, "items": items})
    }

    /// Items whose picture is older than `REFRESH`, claimed for one capture each.
    fn due(&self, thread_id: &str, turn: &str) -> Vec<String> {
        let mut state = self.state.lock().unwrap();
        let Some(thread) = state.threads.get_mut(thread_id).filter(|thread| !turn.is_empty() && thread.turn == turn) else { return Vec::new() };
        let mut due = Vec::new();
        for item in thread.items.iter_mut() {
            let capturable = item.kind == "browser" && item.host == "headless";
            if !capturable || item.refreshing || item.attempted.is_some_and(|at| at.elapsed() < REFRESH) { continue; }
            item.refreshing = true;
            item.attempted = Some(Instant::now());
            due.push(item.key.clone());
        }
        due
    }

    fn captured(&self, thread_id: &str, turn: &str, key: &str, bytes: Option<Vec<u8>>) {
        let picture = bytes.and_then(|bytes| self.picture(bytes));
        let mut state = self.state.lock().unwrap();
        let item_idx = state
            .threads
            .get_mut(thread_id)
            .filter(|thread| thread.turn == turn)
            .and_then(|thread| {
                let idx = thread.items.iter().position(|item| item.key == key)?;
                thread.items[idx].refreshing = false;
                thread.items[idx].updated_ms = now_ms();
                Some(idx)
            });
        if let (Some(idx), Some(pic)) = (item_idx, picture) {
            set_item_picture(&mut state, thread_id, idx, pic);
        }
    }
}

async fn capture(s: Arc<AppState>, thread_id: String, turn: String, key: String) {
    let result = s.browser.thumbnail(&thread_id).await;
    let bytes = match result {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            tracing::debug!(thread = %thread_id, key = %key, code = %error["code"].as_str().unwrap_or(""), "Activity picture not refreshed");
            None
        }
    };
    s.activity.captured(&thread_id, &turn, &key, bytes);
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/threads/{id}/activity", get(list))
        .route("/api/threads/{id}/activity/picture", get(picture))
}

fn missing() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": {"code": "chat.activity.not_found", "message": "对话或活动画面不存在"}}))).into_response()
}

async fn list(State(s): State<Arc<AppState>>, Path(thread_id): Path<String>) -> Response {
    if !s.store.conversation_exists(&thread_id).unwrap_or(false) { return missing(); }
    let turn = running_turn(&s, &thread_id);
    for key in s.activity.due(&thread_id, &turn) {
        tokio::spawn(capture(s.clone(), thread_id.clone(), turn.clone(), key));
    }
    Json(s.activity.snapshot(&thread_id, &turn)).into_response()
}

async fn picture(State(s): State<Arc<AppState>>, Path(thread_id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Response {
    let key = query.get("key").map(String::as_str).unwrap_or("");
    let picture = {
        let state = s.activity.state.lock().unwrap();
        state.threads.get(&thread_id).and_then(|thread| thread.items.iter().find(|item| item.key == key)).and_then(|item| item.picture.clone())
    };
    let Some(picture) = picture else { return missing() };
    let mut response = picture.bytes.clone().into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&picture.mime) { headers.insert(header::CONTENT_TYPE, value); }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

