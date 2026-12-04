use super::{Api, db, fail_code, thread_not_found};
use crate::{AppState, access_api::SessionBinding};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    sync::Arc,
    task::Poll,
};
use tokio::sync::{broadcast, mpsc, watch};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Registry(Arc<parking_lot::Mutex<HashMap<Uuid, Entry>>>);

type Slots = HashMap<String, Selection>;

struct Entry {
    session: SessionBinding,
    selection: watch::Sender<Slots>,
}

struct Registration {
    registry: Registry,
    id: Uuid,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.registry.0.lock().remove(&self.id);
    }
}

#[derive(Clone, Default, Deserialize)]
pub(super) struct Selection {
    revision: u64,
    thread_id: Option<String>,
    #[serde(default)]
    after: u64,
}

#[derive(Deserialize)]
pub(super) struct Change {
    connection: Uuid,
    #[serde(default)]
    slot: String,
    #[serde(flatten)]
    selection: Selection,
}

pub(super) async fn select(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<SessionBinding>,
    Json(change): Json<Change>,
) -> Api {
    let gone = || {
        fail_code(
            StatusCode::GONE,
            "conversation.live.closed",
            "Live connection has closed",
        )
    };
    let selection = {
        let connections = state.chat.live.0.lock();
        let entry = connections
            .get(&change.connection)
            .filter(|entry| {
                entry.session.revision == session.revision && entry.session.token == session.token
            })
            .ok_or_else(gone)?;
        entry.selection.clone()
    };
    if let Some(thread) = &change.selection.thread_id {
        if !state.store.conversation_exists(thread).map_err(db)? {
            return Err(thread_not_found());
        }
    }
    let Change { slot, selection: next, .. } = change;
    selection.send_if_modified(|slots| {
        let current = slots.get(&slot).map_or(0, |current| current.revision);
        if next.revision <= current {
            return false;
        }
        slots.insert(slot, next);
        true
    });
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
pub(super) struct Options {
    browser_host: Option<String>,
}

type BrowserFeed = (crate::browser::Subscription, mpsc::UnboundedReceiver<Value>);

struct Slot {
    selected: Selection,
    browser: Option<BrowserFeed>,
    pending: VecDeque<Value>,
    read_events: bool,
}

struct Live {
    state: Arc<AppState>,
    registration: Registration,
    ready: bool,
    host: Option<String>,
    selections: watch::Receiver<Slots>,
    updates: broadcast::Receiver<(String, String, Value)>,
    slots: HashMap<String, Slot>,
    outbox: VecDeque<Event>,
    cursor: usize,
}

fn frame(slot: &str, selected: &Selection, kind: &str, data: Value) -> Event {
    Event::default().event("thread").data(
        json!({
            "slot": slot, "revision": selected.revision, "kind": kind, "data": data,
        })
        .to_string(),
    )
}

impl Live {
    fn apply_selections(&mut self) {
        let next = self.selections.borrow_and_update().clone();
        self.slots.retain(|key, _| next.contains_key(key));
        for (key, selected) in next {
            if self
                .slots
                .get(&key)
                .is_some_and(|slot| slot.selected.revision == selected.revision)
            {
                continue;
            }
            self.slots.remove(&key);
            let browser = selected
                .thread_id
                .as_deref()
                .zip(self.host.as_deref())
                .and_then(|(thread, host)| self.state.browser.subscribe(thread, host));
            let slot = Slot {
                read_events: selected.thread_id.is_some(),
                selected,
                browser,
                pending: VecDeque::new(),
            };
            self.outbox
                .push_back(frame(&key, &slot.selected, "selected", Value::Null));
            self.slots.insert(key, slot);
        }
    }

    fn ready_frame(&mut self) -> Result<Option<Event>, ()> {
        let mut keys: Vec<String> = self.slots.keys().cloned().collect();
        if keys.is_empty() {
            return Ok(None);
        }
        keys.sort();
        let start = self.cursor % keys.len();
        keys.rotate_left(start);
        for key in keys {
            let Some(slot) = self.slots.get_mut(&key) else {
                continue;
            };
            let Some(thread) = slot.selected.thread_id.clone() else {
                continue;
            };
            if let Some((_, rx)) = &mut slot.browser
                && let Ok(request) = rx.try_recv()
            {
                self.cursor = self.cursor.wrapping_add(1);
                return Ok(Some(frame(&key, &slot.selected, "browser_request", request)));
            }
            if slot.read_events && slot.pending.is_empty() {
                match self.state.store.chat_events(
                    &thread,
                    None,
                    slot.selected.after,
                    i64::MAX as u64,
                    32,
                ) {
                    Ok(events) => {
                        slot.read_events = !events.is_empty();
                        slot.pending = events.into();
                    }
                    Err(error) => {
                        tracing::error!(%error, thread_id = %thread, "Could not resume conversation events");
                        return Err(());
                    }
                }
            }
            if let Some(event) = slot.pending.pop_front() {
                slot.selected.after = event["seq"].as_u64().ok_or(())?;
                self.cursor = self.cursor.wrapping_add(1);
                return Ok(Some(frame(&key, &slot.selected, "event", event)));
            }
        }
        Ok(None)
    }

    fn apply_update(&mut self, id: &str, kind: &str, data: &Value) {
        for (key, slot) in &mut self.slots {
            if slot.selected.thread_id.as_deref() != Some(id) {
                continue;
            }
            match kind {
                "event" => {
                    if data["seq"]
                        .as_u64()
                        .is_some_and(|seq| seq > slot.selected.after)
                    {
                        slot.read_events = true;
                    }
                }
                "snapshot" if *data == true => {
                    self.outbox
                        .push_back(frame(key, &slot.selected, "changed", Value::Null));
                }
                "deleted" => {
                    slot.browser = None;
                    slot.selected.thread_id = None;
                    slot.pending.clear();
                    self.outbox
                        .push_back(frame(key, &slot.selected, "deleted", data.clone()));
                }
                "src_workbench_focus" | "src_workbench_changed" => {
                    self.outbox
                        .push_back(frame(key, &slot.selected, kind, data.clone()));
                }
                _ => {}
            }
        }
    }

    async fn next(&mut self) -> Option<Event> {
        if !self.ready {
            self.ready = true;
            return Some(
                Event::default()
                    .event("ready")
                    .data(self.registration.id.to_string()),
            );
        }
        loop {
            if let Some(event) = self.outbox.pop_front() {
                return Some(event);
            }
            if self.selections.has_changed().ok()? {
                self.apply_selections();
                continue;
            }
            if let Some(event) = self.ready_frame().ok()? {
                return Some(event);
            }
            tokio::select! {
                biased;
                result = self.selections.changed() => {
                    result.ok()?;
                    self.selections.mark_changed();
                }
                update = self.updates.recv() => match update {
                    Ok((id, kind, data)) => self.apply_update(&id, &kind, &data),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for (key, slot) in &mut self.slots {
                            if slot.selected.thread_id.is_none() {
                                continue;
                            }
                            slot.read_events = true;
                            self.outbox.push_back(frame(key, &slot.selected, "changed", Value::Null));
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
                (key, request) = receive_browser(&mut self.slots) => {
                    if let Some(slot) = self.slots.get_mut(&key) {
                        match request {
                            Some(request) => self.outbox.push_back(frame(&key, &slot.selected, "browser_request", request)),
                            None => slot.browser = None,
                        }
                    }
                }
            }
        }
    }
}

async fn receive_browser(slots: &mut HashMap<String, Slot>) -> (String, Option<Value>) {
    std::future::poll_fn(|cx| {
        for (key, slot) in slots.iter_mut() {
            if let Some((_, rx)) = &mut slot.browser
                && let Poll::Ready(request) = rx.poll_recv(cx)
            {
                return Poll::Ready((key.clone(), request));
            }
        }
        Poll::Pending
    })
    .await
}

pub(super) async fn events(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<SessionBinding>,
    Query(options): Query<Options>,
) -> Response {
    let id = Uuid::new_v4();
    let registry = Registry(state.chat.live.0.clone());
    let (selection, selections) = watch::channel(Slots::new());
    registry.0.lock().insert(id, Entry { session, selection });
    let updates = state.chat.subscribe();
    let stream = Live {
        state,
        registration: Registration { registry, id },
        ready: false,
        host: options.browser_host,
        selections,
        updates,
        slots: HashMap::new(),
        outbox: VecDeque::new(),
        cursor: 0,
    };
    Sse::new(futures_util::stream::unfold(
        stream,
        |mut stream| async move {
            let event = stream.next().await?;
            Some((Ok::<_, Infallible>(event), stream))
        },
    ))
    .keep_alive(KeepAlive::default())
    .into_response()
}
