//! Settlement uses the pinned core's policy over actual host blockers.
use crate::{AppState, control, control_state};
use serde_json::{Value, json};
use std::{collections::{HashMap, VecDeque}, sync::Arc};
use tcode_control_core::{
    control::SettlementAutomation,
    settlement::{SettlementBlockers, ThreadActivity, automatic_settlement_due},
};

const MAX_SWEEP_CACHE_ENTRIES: usize = 256;

#[derive(Default)]
pub(crate) struct SweepCache {
    inputs: HashMap<i64, SettlementInputs>,
    order: VecDeque<i64>,
}

struct SettlementInputs {
    metadata_document: Value,
    activity: ThreadActivity,
    blockers: SettlementBlockers,
}

impl SettlementInputs {
    fn from_document(mut doc: Value) -> Self {
        let activity = control_state::activity(&doc);
        let blockers = control_state::blockers(&doc);
        if let Some(fields) = doc.as_object_mut() {
            fields.retain(|name, _| matches!(name.as_str(), "thread" | "runtime" | "ctf_binding"));
        }
        if let Some(state) = doc
            .get_mut("thread")
            .and_then(|t| t.get_mut("state"))
            .and_then(Value::as_object_mut)
        {
            state.retain(|name, _| {
                matches!(name.as_str(), "lineage" | "status" | "subagent_report")
            });
            if let Some(report) = state
                .get_mut("subagent_report")
                .and_then(Value::as_object_mut)
            {
                report.remove("last_report");
            }
        }
        if let Some(runtime) = doc.get_mut("runtime").and_then(Value::as_object_mut) {
            runtime.retain(|name, _| {
                matches!(name.as_str(), "adapter_id" | "model" | "credential_id" | "cwd")
            });
        }
        Self { metadata_document: doc, activity, blockers }
    }
}

pub(crate) async fn sweep(s: &Arc<AppState>, cache: &mut SweepCache) -> Result<(), Value> {
    let settings = control_state::settings(s)?;
    if settings.settlement_automation == SettlementAutomation::Off {
        cache.inputs.clear();
        cache.order.clear();
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let known_versions: Vec<_> = cache.inputs.keys().copied().collect();
    let rows = s
        .store
        .conversation_documents_for_settlement(&known_versions)
        .map_err(|error| json!({"message":error.to_string()}))?;
    let mut prev_inputs = std::mem::take(&mut cache.inputs);
    cache.order.clear();
    let mut next_inputs = HashMap::with_capacity(rows.len().min(MAX_SWEEP_CACHE_ENTRIES));
    let mut next_order = VecDeque::with_capacity(rows.len().min(MAX_SWEEP_CACHE_ENTRIES));

    for (version, document) in rows {
        let input = document
            .map(SettlementInputs::from_document)
            .or_else(|| prev_inputs.remove(&version))
            .ok_or_else(|| json!({"message":"The settlement snapshot did not contain a cached document version."}))?;
        let thread = &input.metadata_document["thread"];
        if !crate::chat::is_ctf_thread(thread)
            && !crate::chat::is_side_chat(thread)
            && let Ok(meta) = control_state::meta(s, &input.metadata_document)
        {
            let project = meta
                .project_id
                .as_ref()
                .and_then(|id| settings.project_settlement_overrides.get(id));
            let days = project
                .and_then(|project| project.auto_settle_after_days)
                .unwrap_or(settings.auto_settle_after_days);
            let on_merge = project
                .and_then(|project| project.auto_settle_on_merge)
                .unwrap_or(settings.auto_settle_on_merge);
            let mut blockers = input.blockers;
            blockers.pull_request_watches = meta.pull_requests.iter().any(|link| link.watch.is_some());
            let due = automatic_settlement_due(
                &meta,
                &input.activity,
                blockers,
                now,
                days,
                on_merge,
            );
            if let Some(due) = due.filter(|due| due.due_at <= now) {
                if settings.settlement_automation == SettlementAutomation::ExplicitSignals {
                    crate::control_lifecycle::settle_thread_now(s, "automation", &meta.id, None)
                        .await?;
                } else {
                    let mut state = control::thread_doc(s, &meta.id)
                        .map_err(|(_, body)| body.0["error"].clone())?;
                    if state["settle_suggestion"]["activity_at"] != due.activity_at {
                        state["settle_suggestion"] =
                            json!({"due_at":due.due_at,"activity_at":due.activity_at});
                        control::save_thread_doc(s, &meta.id, &state)
                            .map_err(|(_, body)| body.0["error"].clone())?;
                        control::emit(
                            s,
                            &meta.id,
                            "core.control.updated",
                            json!({"kind":"settle_suggestion","suggestion":state["settle_suggestion"]}),
                        )
                        .map_err(|(_, body)| body.0["error"].clone())?;
                    }
                }
            }
        }
        if next_order.len() >= MAX_SWEEP_CACHE_ENTRIES
            && let Some(evicted) = next_order.pop_front()
        {
            next_inputs.remove(&evicted);
        }
        next_order.push_back(version);
        next_inputs.insert(version, input);
    }
    cache.inputs = next_inputs;
    cache.order = next_order;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settlement_inputs_retains_runtime_cwd_and_strips_heavy_state() {
        let doc = json!({
            "thread": {
                "thread_id": "t1",
                "state": {
                    "lineage": {"depth": 0},
                    "status": "idle",
                    "agents": {"agents": [{"activity": "huge"}]},
                    "subagent_report": {
                        "state": "expected",
                        "last_report": "huge-report",
                        "pending_delivery": {"text": "keep-me"}
                    }
                }
            },
            "runtime": {
                "adapter_id": "codex",
                "model": "gpt-5",
                "credential_id": "cred-1",
                "cwd": "/repo/worktree",
                "options": {"huge": true}
            },
            "messages": [{"text": "huge"}],
            "tools": [{"output_summary": "huge"}]
        });
        let input = SettlementInputs::from_document(doc);
        assert_eq!(input.metadata_document["runtime"]["cwd"], "/repo/worktree");
        assert_eq!(input.metadata_document["runtime"]["adapter_id"], "codex");
        assert!(input.metadata_document["runtime"].get("options").is_none());
        assert!(input.metadata_document.get("messages").is_none());
        assert!(input.metadata_document["thread"]["state"].get("agents").is_none());
        assert!(input.metadata_document["thread"]["state"]["subagent_report"].get("last_report").is_none());
        assert_eq!(
            input.metadata_document["thread"]["state"]["subagent_report"]["pending_delivery"]["text"],
            "keep-me"
        );
    }
}
