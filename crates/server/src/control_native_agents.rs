//! Read-only threads for the native provider's delegated transcripts.
use crate::{AppState, chat};
use agent::{AgentEvent, ItemContent};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tcode_core::session::{EntryContent, StoredEvent, Timeline};

struct CachedMirror {
    position: u64,
    timeline: Timeline,
    approx_bytes: usize,
    last_access: Instant,
}

struct MirrorCache {
    order: VecDeque<String>,
    entries: HashMap<String, CachedMirror>,
    total_bytes: usize,
}

static MIRROR_CACHE: OnceLock<Mutex<MirrorCache>> = OnceLock::new();
const MAX_CACHED_MIRRORS: usize = 32;
const MAX_MIRROR_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MIRROR_CACHE_IDLE_TTL: Duration = Duration::from_secs(300);
const MIRROR_TIMELINE_TOOL_OUTPUT_CHARS: usize = 2048;
const MIRROR_TIMELINE_DIFF_BYTES: usize = 16 * 1024;
const MIRROR_TIMELINE_OTHER_BYTES: usize = 8 * 1024;

impl MirrorCache {
    fn new() -> Self {
        Self {
            order: VecDeque::new(),
            entries: HashMap::new(),
            total_bytes: 0,
        }
    }

    fn remove_entry(&mut self, key: &str) -> Option<CachedMirror> {
        let removed = self.entries.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.approx_bytes);
        self.order.retain(|id| id != key);
        Some(removed)
    }

    fn evict_idle(&mut self, now: Instant) {
        let expired: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| now.saturating_duration_since(entry.last_access) >= MIRROR_CACHE_IDLE_TTL)
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired {
            self.remove_entry(&key);
        }
    }

    fn take_if_position(&mut self, key: &str, expected_pos: u64) -> Option<Timeline> {
        self.evict_idle(Instant::now());
        if self
            .entries
            .get(key)
            .is_some_and(|entry| entry.position == expected_pos)
        {
            self.remove_entry(key).map(|entry| entry.timeline)
        } else {
            None
        }
    }

    fn insert_entry(&mut self, key: String, position: u64, timeline: Timeline) {
        let now = Instant::now();
        self.evict_idle(now);
        self.remove_entry(&key);
        let approx_bytes = estimate_timeline_bytes(&timeline);
        if approx_bytes > MAX_MIRROR_CACHE_BYTES {
            return;
        }
        while self.order.len() >= MAX_CACHED_MIRRORS
            || self.total_bytes.saturating_add(approx_bytes) > MAX_MIRROR_CACHE_BYTES
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.approx_bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
        self.order.push_back(key.clone());
        self.entries.insert(
            key,
            CachedMirror {
                position,
                timeline,
                approx_bytes,
                last_access: now,
            },
        );
    }
}

fn cache() -> &'static Mutex<MirrorCache> {
    MIRROR_CACHE.get_or_init(|| Mutex::new(MirrorCache::new()))
}

fn truncate_chars_in_place(text: &mut String, max_chars: usize) {
    if let Some((idx, _)) = text.char_indices().nth(max_chars) {
        text.truncate(idx);
        text.shrink_to_fit();
    }
}

fn truncate_bytes_in_place(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.shrink_to_fit();
    }
}

fn trim_entry(entry: &mut Arc<tcode_core::session::TimelineEntry>) {
    let needs_trim = match &entry.content {
        EntryContent::Item(ItemContent::ToolCall {
            output,
            image_reads,
            ..
        }) => {
            !image_reads.is_empty()
                || output
                    .as_ref()
                    .is_some_and(|s| s.len() > MIRROR_TIMELINE_TOOL_OUTPUT_CHARS * 4 || s.chars().count() > MIRROR_TIMELINE_TOOL_OUTPUT_CHARS)
        }
        EntryContent::Item(ItemContent::CommandExecution { output, .. }) => {
            output.len() > MIRROR_TIMELINE_TOOL_OUTPUT_CHARS * 4
                || output.chars().count() > MIRROR_TIMELINE_TOOL_OUTPUT_CHARS
        }
        EntryContent::Item(ItemContent::FileChange { changes, .. }) => changes
            .iter()
            .any(|c| c.diff.as_ref().is_some_and(|d| d.len() > MIRROR_TIMELINE_DIFF_BYTES)),
        EntryContent::Item(ItemContent::ImageRead { image, .. }) => image.is_some(),
        EntryContent::Item(ItemContent::Other { summary, .. }) => {
            summary.len() > MIRROR_TIMELINE_OTHER_BYTES
        }
        _ => false,
    };
    if !needs_trim {
        return;
    }
    let entry = Arc::make_mut(entry);
    if let EntryContent::Item(item) = &mut entry.content {
        match item {
            ItemContent::ToolCall {
                output,
                image_reads,
                ..
            } => {
                if !image_reads.is_empty() {
                    image_reads.clear();
                    image_reads.shrink_to_fit();
                }
                if let Some(out) = output.as_mut() {
                    truncate_chars_in_place(out, MIRROR_TIMELINE_TOOL_OUTPUT_CHARS);
                }
            }
            ItemContent::CommandExecution { output, .. } => {
                truncate_chars_in_place(output, MIRROR_TIMELINE_TOOL_OUTPUT_CHARS);
            }
            ItemContent::FileChange { changes, .. } => {
                for change in changes {
                    if let Some(diff) = change.diff.as_mut() {
                        truncate_bytes_in_place(diff, MIRROR_TIMELINE_DIFF_BYTES);
                    }
                }
            }
            ItemContent::ImageRead { image, .. } => {
                *image = None;
            }
            ItemContent::Other { summary, .. } => {
                truncate_bytes_in_place(summary, MIRROR_TIMELINE_OTHER_BYTES);
            }
            _ => {}
        }
    }
}

fn trim_timeline_for_cache(timeline: &mut Timeline) {
    for entry in &mut timeline.entries {
        trim_entry(entry);
    }
}

fn estimate_json_bytes(value: &Value, depth: u8) -> usize {
    if depth > 6 {
        return 64;
    }
    match value {
        Value::Null | Value::Bool(_) => 8,
        Value::Number(_) => 16,
        Value::String(s) => 24 + s.len(),
        Value::Array(items) => {
            24 + items
                .iter()
                .map(|v| estimate_json_bytes(v, depth + 1))
                .sum::<usize>()
        }
        Value::Object(map) => {
            48 + map
                .iter()
                .map(|(k, v)| 32 + k.len() + estimate_json_bytes(v, depth + 1))
                .sum::<usize>()
        }
    }
}

fn estimate_timeline_bytes(timeline: &Timeline) -> usize {
    let mut bytes = std::mem::size_of::<Timeline>()
        + timeline.turns.len() * 256
        + timeline.elided_outputs.len() * 64;
    for entry in &timeline.entries {
        bytes += 128 + entry.id.len();
        bytes += match &entry.content {
            EntryContent::Item(item) => match item {
                ItemContent::UserMessage { text, attachments, .. } => {
                    text.len() + attachments.iter().map(|a| a.len() + 24).sum::<usize>()
                }
                ItemContent::AssistantMessage { text } | ItemContent::Reasoning { text } => {
                    text.len()
                }
                ItemContent::CommandExecution { command, output, .. } => {
                    command.len() + output.len()
                }
                ItemContent::FileChange { changes, .. } => changes
                    .iter()
                    .map(|c| c.path.len() + c.diff.as_ref().map_or(0, String::len) + 64)
                    .sum(),
                ItemContent::ToolCall {
                    name,
                    input,
                    output,
                    image_reads,
                    ..
                } => {
                    name.len()
                        + estimate_json_bytes(input, 0)
                        + output.as_ref().map_or(0, String::len)
                        + image_reads.len() * 1024
                }
                ItemContent::Subagent {
                    agent_type,
                    description,
                    summary,
                    ..
                } => {
                    agent_type.len()
                        + description.len()
                        + summary.as_ref().map_or(0, String::len)
                }
                ItemContent::ImageRead { path, .. } => path.len() + 64,
                ItemContent::WebSearch { query } => query.len(),
                ItemContent::Other {
                    provider_kind,
                    summary,
                } => provider_kind.len() + summary.len(),
            },
            EntryContent::Steer { text, .. } => text.len() + 64,
            EntryContent::Error { message, .. } => message.len() + 32,
            EntryContent::ProviderStartError { error } => error.len() + 32,
            EntryContent::ProviderRelay { prompt, .. } => {
                prompt.as_ref().map_or(0, String::len) + 64
            }
            EntryContent::ModelChanged { from, to, reason } => {
                from.as_ref().map_or(0, String::len)
                    + to.len()
                    + reason.as_ref().map_or(0, String::len)
            }
            EntryContent::ContextCompacted(c) => {
                c.summary.as_ref().map_or(0, String::len)
                    + c.message.as_ref().map_or(0, String::len)
                    + 128
            }
            _ => 128,
        };
    }
    bytes
}

fn to_stored_event(raw: &Value, ts: &Value) -> StoredEvent {
    StoredEvent {
        event: serde_json::from_value::<AgentEvent>(raw.clone()).unwrap_or_else(|_| {
            AgentEvent::UnreadableRecord {
                line: raw.to_string(),
            }
        }),
        ts: crate::control_state::millis(ts),
        origin: None,
        author: None,
        elided: None,
    }
}

fn lifecycle_status(native: &Value) -> Option<&str> {
    if native["content"]["kind"] == "subagent" {
        native["content"]["status"].as_str()
    } else if native["type"] == "native_agent_update" {
        native["patch"]["status"].as_str()
    } else {
        None
    }
}

fn apply_mirror_record(timeline: &mut Timeline, agent: &str, native: &Value, occurred_at: &Value) {
    let lifecycle = lifecycle_status(native);
    if matches!(lifecycle, Some("running" | "in_progress")) && !timeline.turn_running {
        timeline.apply_stored(&to_stored_event(
            &json!({"type":"turn_started","turn_id":agent}),
            occurred_at,
        ));
    }
    timeline.apply_stored(&to_stored_event(native, occurred_at));
    let status = match lifecycle {
        Some("completed") => Some("completed"),
        Some("failed" | "declined") => Some("failed"),
        Some("interrupted" | "cancelled") => Some("interrupted"),
        _ => None,
    };
    if let Some(status) = status {
        timeline.apply_stored(&to_stored_event(
            &json!({"type":"turn_completed","turn_id":agent,"status":status,"usage":null}),
            occurred_at,
        ));
    }
}

fn rebuild_mirror_timeline(
    s: &AppState,
    mirror: &str,
    agent: &str,
    legacy_events: Option<&Vec<Value>>,
) -> Result<Timeline, Value> {
    let mut timeline = Timeline::default();
    if let Some(rows) = legacy_events.filter(|rows| !rows.is_empty()) {
        for row in rows {
            timeline.apply_stored(&to_stored_event(&row["event"], &row["ts"]));
        }
        trim_timeline_for_cache(&mut timeline);
        return Ok(timeline);
    }
    let mut cursor = 0u64;
    loop {
        let page = s
            .store
            .chat_events_filtered(mirror, cursor, i64::MAX as u64, 256, &["core.agent.event"])
            .map_err(|error| json!({"message": error.to_string()}))?;
        if page.is_empty() {
            break;
        }
        cursor = page
            .last()
            .and_then(|row| row["seq"].as_u64())
            .unwrap_or(cursor.saturating_add(1));
        for row in page {
            apply_mirror_record(
                &mut timeline,
                agent,
                &row["payload"]["event"],
                &row["occurred_at"],
            );
        }
        trim_timeline_for_cache(&mut timeline);
    }
    Ok(timeline)
}

fn extract_mirror_event(event: &Value) -> Option<(String, Value)> {
    let mut raw = &event["payload"]["event"];
    for _ in 0..8 {
        if raw["type"] == "origin" && raw["agent_id"].is_null() {
            raw = &raw["event"];
        } else {
            break;
        }
    }
    if raw["type"] == "origin" {
        let agent = raw["agent_id"].as_str()?;
        Some((agent.to_owned(), raw["event"].clone()))
    } else if raw["type"] == "native_agent_update" {
        let agent = raw["patch"]["agent_id"].as_str()?;
        Some((agent.to_owned(), raw.clone()))
    } else if let Some(parent) = raw["parent_item_id"].as_str() {
        Some((parent.to_owned(), raw.clone()))
    } else if raw["content"]["kind"] == "subagent" {
        let id = raw["id"].as_str()?;
        Some((id.to_owned(), raw.clone()))
    } else {
        None
    }
}

fn is_terminal_lifecycle(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("completed" | "failed" | "declined" | "interrupted" | "cancelled")
    )
}

pub(crate) fn is_urgent_mirror_event(event: &Value) -> bool {
    if event["payload"]["resources"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
    {
        return true;
    }
    let Some((_, source)) = extract_mirror_event(event) else {
        return false;
    };
    if is_terminal_lifecycle(lifecycle_status(&source)) {
        return true;
    }
    matches!(
        source["type"].as_str(),
        Some(
            "approval_requested"
                | "approval_resolved"
                | "user_input_requested"
                | "user_input_resolved"
                | "turn_started"
                | "turn_completed"
                | "turn_failed"
                | "control_delivery"
        )
    )
}

struct QueuedMirrorEvent {
    sequence: u64,
    native: Value,
    occurred_at: Value,
    resources: Value,
}

pub async fn mirror(s: &Arc<AppState>, parent: &str, event: &Value) -> Result<(), Value> {
    mirror_batch(s, parent, std::slice::from_ref(event)).await
}

pub async fn mirror_batch(s: &Arc<AppState>, parent: &str, events: &[Value]) -> Result<(), Value> {
    if events.is_empty() {
        return Ok(());
    }
    if parent.starts_with("native-")
        && s.store
            .conversation_metadata_doc(parent)
            .ok()
            .flatten()
            .is_some_and(|meta| meta["thread"]["state"]["lineage"]["native_subagent"].is_string())
    {
        return Ok(());
    }
    let mut grouped: Vec<(String, Vec<QueuedMirrorEvent>)> = Vec::new();
    let mut agent_index: HashMap<String, usize> = HashMap::new();
    for event in events {
        let Some((agent, mut native)) = extract_mirror_event(event) else {
            continue;
        };
        let sequence = event["stream_seq"]
            .as_u64()
            .ok_or_else(|| json!({"message":"native event has no stream position"}))?;
        if native.get("parent_item_id").is_some() {
            native["parent_item_id"] = Value::Null;
        }
        let queued = QueuedMirrorEvent {
            sequence,
            native,
            occurred_at: event["occurred_at"].clone(),
            resources: event["payload"]["resources"].clone(),
        };
        if let Some(&idx) = agent_index.get(&agent) {
            grouped[idx].1.push(queued);
        } else {
            let idx = grouped.len();
            agent_index.insert(agent.clone(), idx);
            grouped.push((agent, vec![queued]));
        }
    }
    if grouped.is_empty() {
        return Ok(());
    }

    let _guard = s.chat.active.lock().await;
    let mut lead = chat::load(s, parent).map_err(|(_, body)| body.0["error"].clone())?;
    if lead["thread"]["state"]["lineage"]["native_subagent"].is_string() {
        return Ok(());
    }
    let mut lead_changed = false;
    let mut compactions_to_spawn: Vec<(String, String)> = Vec::new();

    for (agent, agent_events) in grouped {
        let agent_row = lead["thread"]["state"]["agents"]["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["agent_id"] == agent)
            .cloned()
            .unwrap_or(Value::Null);
        if agent_row.is_null() {
            continue;
        }
        let mirror = format!("native-{:x}", Sha256::digest(format!("{parent}:{agent}")));
        let owner = agent_row["parent_id"]
            .as_str()
            .map(|parent_agent| format!("native-{:x}", Sha256::digest(format!("{parent}:{parent_agent}"))))
            .unwrap_or_else(|| parent.to_owned());
        let owner_depth = if owner == parent {
            lead["thread"]["state"]["lineage"]["depth"].as_u64().unwrap_or(0)
        } else {
            let owner_doc = chat::load(s, &owner).map_err(|(_, body)| body.0["error"].clone())?;
            owner_doc["thread"]["state"]["lineage"]["depth"].as_u64().unwrap_or(0)
        };
        let mut mirror_runtime = lead["runtime"].clone();
        mirror_runtime["model"] = agent_row["model"].clone();
        mirror_runtime["effort"] = agent_row["effort"].clone();
        mirror_runtime["reasoning_effort"] = agent_row["effort"].clone();
        mirror_runtime["options"] = json!({});
        if agent_row["adapter_id"].is_string() {
            mirror_runtime["adapter_id"] = agent_row["adapter_id"].clone();
        }
        let mut doc = if s
            .store
            .get(chat::COLLECTION, &mirror)
            .map_err(|e| json!({"message":e.to_string()}))?
            .is_some()
        {
            chat::load(s, &mirror).map_err(|(_, body)| body.0["error"].clone())?
        } else {
            let body = json!({"thread_id":mirror,"command_id":format!("mirror:{parent}:{agent}"),"title":agent_row["title"].as_str().or_else(||agent_row["name"].as_str()).unwrap_or(&agent),"project_id":lead["thread"]["project_id"],"workspace_id":lead["thread"]["workspace_id"],"runtime":mirror_runtime});
            let (_, mut doc, _) = chat::prepare_created_thread(s, &body, "conversation")
                .map_err(|(_, body)| body.0["error"].clone())?;
            doc["thread"]["state"]["lineage"] = json!({"origin":"runtime","native_subagent":agent,"parent_thread_id":owner,"root_thread_id":lead["thread"]["state"]["lineage"]["root_thread_id"].as_str().unwrap_or(parent),"depth":owner_depth+1,"read_only":true});
            doc["native_mirror_events"] = json!([]);
            doc
        };
        let prev_position = doc["native_mirror_position"].as_u64().unwrap_or(0);
        let mut pending: Vec<QueuedMirrorEvent> = agent_events
            .into_iter()
            .filter(|item| item.sequence > prev_position)
            .collect();
        if pending.is_empty() {
            continue;
        }
        pending.sort_by_key(|item| item.sequence);
        let mut deduped: Vec<QueuedMirrorEvent> = Vec::with_capacity(pending.len());
        let mut last_seq = prev_position;
        for item in pending {
            if item.sequence > last_seq {
                last_seq = item.sequence;
                deduped.push(item);
            }
        }
        if deduped.is_empty() {
            continue;
        }
        doc["runtime"] = mirror_runtime;
        let cached = {
            let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            guard.take_if_position(&mirror, prev_position)
        };
        let mut timeline = match cached {
            Some(tl) => tl,
            None => rebuild_mirror_timeline(
                s,
                &mirror,
                &agent,
                doc["native_mirror_events"].as_array(),
            )?,
        };
        let mut last_at = Value::Null;
        let mut last_was_terminal = false;
        let mut ended_turns: BTreeMap<usize, ()> = BTreeMap::new();
        let mut last_subagent_native: Option<Value> = None;

        for item in deduped {
            apply_mirror_record(&mut timeline, &agent, &item.native, &item.occurred_at);
            let lifecycle = lifecycle_status(&item.native);
            let item_terminal = is_terminal_lifecycle(lifecycle);
            let item_turn_ended = item_terminal || item.native["type"] == "turn_completed";
            if item_turn_ended {
                if let Some(last_idx) = timeline.turns.len().checked_sub(1) {
                    ended_turns.insert(last_idx, ());
                }
            }
            if item_terminal {
                last_was_terminal = true;
            } else if matches!(lifecycle, Some("running" | "in_progress")) || timeline.turn_running {
                last_was_terminal = false;
            }
            if item.native["content"]["kind"] == "subagent" {
                last_subagent_native = Some(item.native.clone());
            }
            let event_turn = if timeline.turn_running && !timeline.turns.is_empty() {
                json!(format!("{mirror}:{}", timeline.turns.len() - 1))
            } else {
                Value::Null
            };
            chat::emit(
                s,
                &mirror,
                &mut doc,
                "core.agent.event",
                json!({"turn_id":event_turn,"event":item.native}),
            );
            if let Some(files) = item.resources.as_array().filter(|files| !files.is_empty())
                && let Some(entry) = timeline.entries.iter().find(|entry| item.native["id"] == entry.id)
                && let Ok(mut native_event) = serde_json::from_value::<AgentEvent>(item.native.clone())
                && let Some(tool) = crate::tool_resources::native_tool_payload(
                    &mut native_event,
                    &format!("{mirror}:{}", entry.turn),
                    item.resources.clone(),
                )
            {
                let artifacts = files
                    .iter()
                    .filter_map(|file| {
                        let id = file["artifact_id"].as_str()?;
                        if crate::files::attachment_metadata(&doc, id).is_some() {
                            return None;
                        }
                        crate::files::attachment_metadata(&lead, id).cloned()
                    })
                    .collect();
                crate::tool_resources::append_artifacts(&mut doc, &tool["turn_id"], artifacts);
                chat::emit(s, &mirror, &mut doc, "core.tool.completed", tool);
            }
            last_at = item.occurred_at;
        }
        trim_timeline_for_cache(&mut timeline);
        if let Some(obj) = doc.as_object_mut() {
            obj.remove("native_mirror_events");
        }
        doc["native_mirror_position"] = json!(last_seq);
        let turns = timeline
            .turns
            .iter()
            .enumerate()
            .map(|(index, turn)| {
                json!({
                    "turn_id": format!("{mirror}:{index}"),
                    "seq": index + 1,
                    "status": if turn.running {
                        "running"
                    } else {
                        match turn.status {
                            Some(agent::TurnStatus::Failed) => "failed",
                            Some(agent::TurnStatus::Interrupted) => "interrupted",
                            _ => "completed",
                        }
                    },
                    "created_at": turn.start_ts
                        .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
                        .map(|at| at.to_rfc3339()),
                    "runtime_turn_id": turn.provider_turn_id,
                    "text": "",
                    "runtime_snapshot": doc["runtime"],
                })
            })
            .collect::<Vec<_>>();
        let mut messages = Vec::new();
        let mut tools = Vec::new();
        for (index, entry) in timeline.entries.iter().enumerate() {
            let turn = format!("{mirror}:{}", entry.turn);
            let created = entry
                .ts
                .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
                .map(|at| at.to_rfc3339());
            if let EntryContent::Item(content) = &entry.content {
                match content {
                    ItemContent::UserMessage { text, .. }
                    | ItemContent::AssistantMessage { text, .. }
                    | ItemContent::Reasoning { text } => {
                        let role = match content {
                            ItemContent::UserMessage { .. } => "user",
                            ItemContent::Reasoning { .. } => "reasoning",
                            _ => "assistant",
                        };
                        messages.push(json!({"message_id":entry.id,"turn_id":turn,"role":role,"origin":"agent","text":text,"stream_seq":index+1,"created_at":created}));
                    }
                    _ => {
                        let mut args_val = serde_json::to_value(content).unwrap_or(Value::Null);
                        let name = args_val["name"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| "native".into());
                        let status = match args_val["status"].as_str() {
                            Some("in_progress") => "running",
                            Some("failed") => "failed",
                            Some("interrupted") => "cancelled",
                            _ => "completed",
                        };
                        let summary = args_val["output"]
                            .as_str()
                            .map(|s| s.chars().take(2000).collect::<String>());
                        if let Some(obj) = args_val.as_object_mut() {
                            obj.remove("output");
                        }
                        tools.push(json!({"tool_id":entry.id,"turn_id":turn,"name":name,"arguments":args_val,"status":status,"output_summary":summary,"created_at":created}));
                    }
                }
            }
        }
        doc["messages"] = json!(messages);
        doc["turns"] = json!(turns);
        doc["tools"] = json!(tools);
        doc["runtime_epoch"] = json!(s.chat.epoch());
        doc["thread"]["updated_at"] = last_at;
        doc["thread"]["state"]["status"] = json!(if agent_row["status"] == "unknown" {
            "unknown"
        } else if timeline.turn_running {
            "running"
        } else {
            "idle"
        });
        doc["thread"]["state"]["running_turn_id"] = if timeline.turn_running {
            doc["turns"]
                .as_array()
                .and_then(|turns| turns.last())
                .map(|turn| turn["turn_id"].clone())
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        chat::save(s, &mirror, &mut doc).map_err(|(_, body)| body.0["error"].clone())?;
        for idx in ended_turns.keys() {
            compactions_to_spawn.push((mirror.clone(), format!("{mirror}:{idx}")));
        }
        {
            let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            if last_was_terminal {
                guard.remove_entry(&mirror);
            } else {
                guard.insert_entry(mirror.clone(), last_seq, timeline);
            }
        }
        if let Some(row) = lead["thread"]["state"]["agents"]["agents"]
            .as_array_mut()
            .and_then(|rows| rows.iter_mut().find(|row| row["agent_id"] == agent))
        {
            let mut changed = row["thread_id"] != mirror;
            row["thread_id"] = json!(mirror);
            if let Some(subagent) = &last_subagent_native {
                for (source, target) in [
                    ("agent_type", "title"),
                    ("model", "model"),
                    ("effort", "effort"),
                ] {
                    if let Some(value) = subagent["content"][source]
                        .as_str()
                        .filter(|value| !value.is_empty())
                    {
                        changed |= row[target] != value;
                        row[target] = json!(value);
                    }
                }
                if let Some(status) = subagent["content"]["status"].as_str() {
                    let status = match status {
                        "in_progress" => "running",
                        "interrupted" => "cancelled",
                        status => status,
                    };
                    changed |= row["status"] != status;
                    row["status"] = json!(status);
                }
            }
            lead_changed |= changed;
        }
    }
    if lead_changed {
        chat::save(s, parent, &mut lead).map_err(|(_, body)| body.0["error"].clone())?;
    }
    drop(_guard);
    for (mirror_id, mirror_turn) in compactions_to_spawn {
        crate::native_chat::spawn_turn_compaction(s.clone(), mirror_id, mirror_turn);
    }
    Ok(())
}

/// Older native sessions already have committed provider events; build their
/// read-only pages from those records when this feature is first enabled.
pub async fn recover(s: &Arc<AppState>) -> Result<(), Value> {
    let ids = s
        .store
        .conversation_thread_ids_with_native_agents()
        .map_err(|error| json!({"message":error.to_string()}))?;
    for id in ids {
        let mut cursor = 0u64;
        loop {
            let page = s
                .store
                .chat_events_filtered(&id, cursor, i64::MAX as u64, 256, &["core.agent.event"])
                .map_err(|error| json!({"message":error.to_string()}))?;
            if page.is_empty() {
                break;
            }
            cursor = page
                .last()
                .and_then(|row| row["seq"].as_u64())
                .unwrap_or(cursor.saturating_add(1));
            mirror_batch(s, &id, &page).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_cache_trims_huge_outputs_and_enforces_byte_budget() {
        let mut tl = Timeline::default();
        let huge = "A".repeat(100_000);
        apply_mirror_record(
            &mut tl,
            "child-1",
            &json!({
                "type": "item_completed",
                "id": "tool-1",
                "parent_item_id": null,
                "content": {
                    "kind": "tool_call",
                    "name": "view_file",
                    "input": {},
                    "output": huge,
                    "status": "completed"
                }
            }),
            &json!("2026-01-01T00:00:00Z"),
        );
        let before_bytes = estimate_timeline_bytes(&tl);
        trim_timeline_for_cache(&mut tl);
        let after_bytes = estimate_timeline_bytes(&tl);
        assert!(before_bytes > 90_000);
        assert!(after_bytes < 10_000, "trimmed timeline should be compact: {after_bytes}");

        let mut cache = MirrorCache::new();
        for i in 0..40 {
            let mut big_tl = Timeline::default();
            apply_mirror_record(
                &mut big_tl,
                &format!("a-{i}"),
                &json!({
                    "type": "item_completed",
                    "id": format!("msg-{i}"),
                    "parent_item_id": null,
                    "content": {
                        "kind": "assistant_message",
                        "text": "X".repeat(2 * 1024 * 1024)
                    }
                }),
                &json!("2026-01-01T00:00:00Z"),
            );
            cache.insert_entry(format!("mirror-{i}"), i as u64 + 1, big_tl);
            assert!(
                cache.total_bytes <= MAX_MIRROR_CACHE_BYTES,
                "cache bytes exceeded budget: {}",
                cache.total_bytes
            );
            assert!(cache.entries.len() <= MAX_CACHED_MIRRORS);
        }
        assert!(cache.entries.len() <= 16);
    }

    #[test]
    fn is_urgent_mirror_event_classifies_deltas_vs_terminal_and_approvals() {
        let delta = json!({
            "payload": {
                "event": {
                    "type": "origin",
                    "turn_id": "t1",
                    "agent_id": "child-1",
                    "event": { "type": "delta", "item_id": "m1", "kind": "assistant_text", "text": "tok" }
                }
            }
        });
        assert!(!is_urgent_mirror_event(&delta));

        let terminal_patch = json!({
            "payload": {
                "event": {
                    "type": "origin",
                    "turn_id": "t1",
                    "agent_id": null,
                    "event": { "type": "native_agent_update", "patch": { "agent_id": "child-1", "status": "completed" } }
                }
            }
        });
        assert!(is_urgent_mirror_event(&terminal_patch));

        let approval = json!({
            "payload": {
                "event": {
                    "type": "origin",
                    "turn_id": "t1",
                    "agent_id": "child-1",
                    "event": { "type": "approval_requested", "id": "req-1" }
                }
            }
        });
        assert!(is_urgent_mirror_event(&approval));
    }
}
