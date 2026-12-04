use crate::{AppState, chat, control, control_state};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

type Failure = control::Failure;

fn refuse(status: StatusCode, code: &str, message: impl Into<String>) -> Failure {
    control::failure(status, code, message)
}

pub(crate) fn chat_checkout(s: &AppState, project_id: &str) -> Result<(Value, PathBuf), Failure> {
    let mut workspaces = s.store.list("workspaces").map_err(control::storage)?;
    workspaces.sort_by_key(|ws| ws["created_at"].as_str().unwrap_or("").to_owned());
    let workspace = crate::workspaces::chat_workspace(&workspaces, project_id)
        .cloned()
        .ok_or_else(|| {
            refuse(
                StatusCode::CONFLICT,
                "control.move_thread.no_checkout",
                "The destination project has no local checkout.",
            )
        })?;
    let raw = workspace["root_path"].as_str().unwrap_or("");
    let root = crate::workspace_read_api::canonical_workspace_root(raw).map_err(|_| {
        refuse(
            StatusCode::CONFLICT,
            "control.move_thread.root_unavailable",
            format!("The destination project's directory is unavailable: {raw}"),
        )
    })?;
    Ok((workspace, root))
}

pub(crate) fn moved_from_projects(thread: &Value) -> Vec<String> {
    thread["moved_from_projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn previous_roots(s: &AppState, doc: &Value, cwd: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::<PathBuf>::new();
    for project in moved_from_projects(&doc["thread"]) {
        if project == doc["thread"]["project_id"].as_str().unwrap_or("") {
            continue;
        }
        match chat_checkout(s, &project) {
            Ok((_, root)) if root != cwd && !roots.contains(&root) => roots.push(root),
            Ok(_) => {}
            Err((_, body)) => tracing::warn!(project, error = %body.0["error"], "Skipping an unavailable previous project root"),
        }
    }
    roots
}

fn resolve_cwd(root: &Path, relative: Option<&str>) -> Result<PathBuf, Failure> {
    let invalid = |message: &str| refuse(StatusCode::BAD_REQUEST, "control.move_thread.cwd_invalid", message);
    let relative = Path::new(relative.unwrap_or("."));
    if relative.is_absolute() || relative.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(invalid("cwd must be relative to the project root"));
    }
    let cwd = root
        .join(relative)
        .canonicalize()
        .map_err(|error| invalid(&error.to_string()))?;
    if !cwd.starts_with(root) || !cwd.is_dir() {
        return Err(invalid("cwd must stay inside the project"));
    }
    Ok(cwd)
}

fn ineligible(doc: &Value) -> Option<(&'static str, &'static str)> {
    let thread = &doc["thread"];
    let lineage = &thread["state"]["lineage"];
    if lineage["native_subagent"].is_string() {
        return Some(("control.move_thread.native_mirror", "A provider-native mirror thread is read-only."));
    }
    if lineage["isolation"] == "worktree" {
        return Some(("control.move_thread.worktree", "A thread with a dedicated worktree cannot be moved; merge it back first."));
    }
    if chat::is_side_chat(thread) || chat::run_side::owned_by_run(thread) {
        return Some(("control.move_thread.side_chat", "A side chat stays with its parent conversation."));
    }
    if chat::is_ctf_thread(thread) || doc["ctf_binding"].is_object() {
        return Some(("control.move_thread.ctf", "A CTF thread is bound to its run and cannot be moved."));
    }
    if thread["mode"].as_str().unwrap_or("conversation") != "conversation"
        || doc["mode"] == "src"
        || thread["src_delegation"].is_object()
    {
        return Some(("control.move_thread.mode", "Only chat conversations can be moved between projects."));
    }
    None
}

fn busy(doc: &Value) -> Option<&'static str> {
    let blockers = control_state::blockers(doc);
    if blockers.live_run || doc["thread"]["state"]["history_mutation"].is_object() {
        Some("The thread is running; move it after it finishes.")
    } else if blockers.background_work {
        Some("The thread still has background work running.")
    } else if blockers.pending_approval || blockers.pending_input {
        Some("The thread is waiting for an approval or an answer.")
    } else if blockers.unsettled_children {
        Some("The thread has subagents that have not finished.")
    } else if doc["queue"].as_array().is_some_and(|rows| !rows.is_empty()) {
        Some("The thread has queued messages waiting to run.")
    } else {
        None
    }
}

pub(crate) async fn move_thread(
    s: &Arc<AppState>,
    actor: &str,
    thread_id: &str,
    project_id: &str,
    cwd: Option<&str>,
) -> Result<Value, Failure> {
    let project_id = project_id.trim();
    if project_id.is_empty() {
        return Err(refuse(StatusCode::BAD_REQUEST, "control.move_thread.project_required", "project_id is required"));
    }
    let project = s
        .store
        .get("projects", project_id)
        .map_err(control::storage)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "control.move_thread.project_missing", "The destination project does not exist."))?;
    let (workspace, root) = chat_checkout(s, project_id)?;
    let cwd = resolve_cwd(&root, cwd)?;
    let self_move = actor == thread_id;
    let guard = s.chat.active.lock().await;
    let mut doc = chat::load(s, thread_id)?;
    if let Some((code, message)) = ineligible(&doc) {
        return Err(refuse(StatusCode::CONFLICT, code, message));
    }
    let running = control_state::blockers(&doc).live_run;
    if !self_move && let Some(message) = busy(&doc) {
        return Err(refuse(StatusCode::CONFLICT, "control.thread_busy", message));
    }
    let from_project = doc["thread"]["project_id"].as_str().unwrap_or("").to_owned();
    let from_cwd = crate::native_chat::session_cwd(s, &doc, thread_id)
        .map_err(|error| refuse(StatusCode::INTERNAL_SERVER_ERROR, &error.code, error.message))?;
    let mut moved_from = moved_from_projects(&doc["thread"]);
    if from_project == project_id && from_cwd == cwd {
        return Ok(json!({
            "thread_id": thread_id, "project_id": project_id, "project_name": project["name"],
            "cwd": cwd, "moved_from_projects": moved_from, "changed": false,
        }));
    }
    if !from_project.is_empty() && from_project != project_id && !moved_from.contains(&from_project) {
        moved_from.push(from_project.clone());
    }
    moved_from.retain(|id| id != project_id);
    let session_move = control_state::meta(s, &doc)
        .map_err(|error| refuse(StatusCode::INTERNAL_SERVER_ERROR, error["code"].as_str().unwrap_or("control.thread_metadata_invalid"), error["message"].as_str().unwrap_or("")))?
        .provider
        .caps()
        .session_move;
    doc["thread"]["project_id"] = json!(project_id);
    doc["thread"]["workspace_id"] = workspace["workspace_id"].clone();
    doc["thread"]["moved_from_projects"] = json!(moved_from);
    doc["runtime"]["cwd"] = json!(cwd);
    if !session_move {
        doc["native_rebuild"] = json!({"reason": "project_moved", "from": from_cwd});
        doc["native_session"]["handoff_pending"] = json!(true);
    }
    let from_project_name = if from_project.is_empty() {
        Value::Null
    } else {
        s.store
            .get("projects", &from_project)
            .map_err(control::storage)?
            .map(|row| row["name"].clone())
            .unwrap_or(Value::Null)
    };
    let detail = json!({
        "project_id": project_id, "project_name": project["name"],
        "from_project_id": if from_project.is_empty() { Value::Null } else { json!(from_project) },
        "from_project_name": from_project_name,
        "cwd": cwd, "from": from_cwd, "moved_from_projects": moved_from,
        "actor": if actor == "user" { "user" } else { "agent" },
    });
    chat::emit(s, thread_id, &mut doc, "core.thread.moved", detail.clone());
    chat::save(s, thread_id, &mut doc)?;
    drop(guard);
    if !running {
        crate::native_chat::close(s, thread_id, "project_moved").await;
    }
    control::audit(s, actor, thread_id, "move_thread", detail);
    Ok(json!({
        "thread_id": thread_id, "project_id": project_id, "project_name": project["name"],
        "workspace_id": workspace["workspace_id"], "cwd": cwd,
        "from_project_id": if from_project.is_empty() { Value::Null } else { json!(from_project) },
        "moved_from_projects": moved_from, "changed": true,
    }))
}
