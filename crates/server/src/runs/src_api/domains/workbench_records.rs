//! Durable SRC workbench TODOs, history, report drafts and suggestions.
//! The original workbench stores operator decisions as task records. A command
//! marker and its record revision are committed together for replay recovery.
use super::*;

pub(super) const APPLIED: &str = "src_workbench_record_applied_commands";
pub(super) const PROJECT_MEMORY: &str = "src_project_memory";

fn memory_scope_for_task(t: &Value, task_id: &str) -> (Option<String>, String) {
    let project_id = t["project_id"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let scope_key = project_id
        .as_deref()
        .map(|p| format!("project:{p}"))
        .unwrap_or_else(|| format!("task:{task_id}"));
    (project_id, scope_key)
}

fn repo_less_conv_dir(s: &AppState, thread_id: &str) -> Option<std::path::PathBuf> {
    if thread_id.is_empty() {
        return None;
    }
    let doc = s.store.get("conversation_threads", thread_id).ok().flatten()?;
    if doc["thread"]["workspace_id"]
        .as_str()
        .is_some_and(|w| !w.trim().is_empty())
    {
        return None;
    }
    let dir_name = if thread_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        thread_id.to_owned()
    } else {
        format!("{:x}", Sha256::digest(thread_id.as_bytes()))
    };
    let dir = crate::native_chat::state_dir(s).join("conversations").join(dir_name);
    dir.is_dir().then_some(dir)
}

fn write_if_changed(path: &std::path::Path, content: &str) {
    if let Ok(existing) = std::fs::read_to_string(path)
        && existing == content
    {
        return;
    }
    let _ = std::fs::write(path, content);
}

pub(crate) fn normalize_memory_text(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let prev_backslash = i > 0 && chars[i - 1] == '\\';
            if !prev_backslash {
                if chars[i + 1] == 'r'
                    && i + 3 < chars.len()
                    && chars[i + 2] == '\\'
                    && chars[i + 3] == 'n'
                {
                    out.push('\n');
                    i += 4;
                    continue;
                }
                if chars[i + 1] == 'n' {
                    out.push('\n');
                    i += 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub(in crate::runs::src_api) fn write_memory_files_to_dir(
    dir: &std::path::Path,
    preferences: &str,
    notes: &str,
) {
    write_if_changed(&dir.join("preferences.md"), preferences);
    write_if_changed(&dir.join("notes.md"), notes);
    let pref_hash = format!("{:x}", Sha256::digest(preferences.as_bytes()));
    let notes_hash = format!("{:x}", Sha256::digest(notes.as_bytes()));
    let sync_meta = json!({
        "preferences_sha256": pref_hash,
        "notes_sha256": notes_hash,
    });
    write_if_changed(&dir.join(".muteki_memory_sync.json"), &sync_meta.to_string());
}

pub(in crate::runs::src_api) fn project_memory_get(s: &AppState, task_id: &str) -> Api<Value> {
    let t = task(s, task_id)?;
    let (project_id, scope_key) = memory_scope_for_task(&t, task_id);
    let saved = s.store.get(PROJECT_MEMORY, &scope_key).map_err(db)?;
    let doc = saved.unwrap_or_else(|| json!({}));
    let preferences = normalize_memory_text(doc["preferences"].as_str().unwrap_or(""));
    let notes = normalize_memory_text(doc["notes"].as_str().unwrap_or(""));
    Ok(json!({
        "scope_key": scope_key,
        "project_id": project_id,
        "task_id": task_id,
        "preferences": preferences,
        "notes": notes,
        "revision": doc["revision"].as_u64().unwrap_or(0),
        "updated_by": doc["updated_by"].as_str().unwrap_or(""),
        "updated_at": doc["updated_at"].as_str().unwrap_or(""),
    }))
}

fn merge_memory_field(existing: &str, incoming: &str, append: bool) -> String {
    let existing = normalize_memory_text(existing);
    let incoming = normalize_memory_text(incoming);
    if !append {
        return incoming;
    }
    let trimmed = incoming.trim();
    if trimmed.is_empty() {
        return existing;
    }
    if existing.trim().is_empty() {
        return incoming;
    }
    if existing.lines().any(|line| line.trim() == trimmed) || existing.contains(trimmed) {
        return existing;
    }
    format!("{}\n{}", existing.trim_end(), incoming)
}

pub(in crate::runs::src_api) fn project_memory_save_direct(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: Option<&str>,
    actor: &str,
) -> Api<Value> {
    let t = task(s, task_id)?;
    let (project_id, scope_key) = memory_scope_for_task(&t, task_id);
    let pref_in = field(body, "preferences").as_str();
    let notes_in = field(body, "notes").as_str();
    if pref_in.is_none() && notes_in.is_none() {
        return Err(Error::invalid("preferences or notes string is required"));
    }
    let append = field(body, "mode").as_str() == Some("append");
    let expected_rev = body
        .get("base_revision")
        .or_else(|| body.get("payload").and_then(|p| p.get("base_revision")))
        .and_then(Value::as_u64);
    let saved_out = loop {
        if let Some(cid) = command_id
            && let Some(marker) = s.store.get(APPLIED, cid).map_err(db)?
        {
            return Ok(marker["output"].clone());
        }
        let prior = s.store.get(PROJECT_MEMORY, &scope_key).map_err(db)?;
        let current_rev = prior
            .as_ref()
            .and_then(|v| v["revision"].as_u64())
            .unwrap_or(0);
        if let Some(expected) = expected_rev
            && expected != current_rev
        {
            return Err(Error::conflict("项目记忆版本已变化，请刷新后重试"));
        }
        let existing_pref = prior
            .as_ref()
            .and_then(|v| v["preferences"].as_str())
            .unwrap_or("");
        let existing_notes = prior
            .as_ref()
            .and_then(|v| v["notes"].as_str())
            .unwrap_or("");
        let next_pref = match pref_in {
            Some(val) => merge_memory_field(existing_pref, val, append),
            None => existing_pref.to_owned(),
        };
        let next_notes = match notes_in {
            Some(val) => merge_memory_field(existing_notes, val, append),
            None => existing_notes.to_owned(),
        };
        let next_rev = current_rev + 1;
        let stamp = now();
        let next_doc = json!({
            "scope_key": scope_key,
            "project_id": project_id,
            "last_task_id": task_id,
            "preferences": next_pref,
            "notes": next_notes,
            "revision": next_rev,
            "updated_by": actor,
            "updated_at": stamp,
        });
        let output = json!({
            "scope_key": scope_key,
            "project_id": project_id,
            "task_id": task_id,
            "preferences": next_pref,
            "notes": next_notes,
            "revision": next_rev,
            "updated_by": actor,
            "updated_at": stamp,
        });
        if let Some(cid) = command_id {
            let marker = json!({"command_id": cid, "output": output});
            if s.store
                .put_many_if(
                    &[
                        (PROJECT_MEMORY, scope_key.as_str(), prior.as_ref()),
                        (APPLIED, cid, None),
                    ],
                    &[
                        (PROJECT_MEMORY, scope_key.as_str(), &next_doc),
                        (APPLIED, cid, &marker),
                    ],
                )
                .map_err(db)?
            {
                break output;
            }
        } else if s
            .store
            .put_many_if(
                &[(PROJECT_MEMORY, scope_key.as_str(), prior.as_ref())],
                &[(PROJECT_MEMORY, scope_key.as_str(), &next_doc)],
            )
            .map_err(db)?
        {
            break output;
        }
        if expected_rev.is_some() {
            return Err(Error::conflict("项目记忆版本已变化，请刷新后重试"));
        }
    };
    if let Some(main_tid) = t["binding"]["thread_id"].as_str()
        && let Some(dir) = repo_less_conv_dir(s, main_tid)
    {
        write_memory_files_to_dir(
            &dir,
            saved_out["preferences"].as_str().unwrap_or(""),
            saved_out["notes"].as_str().unwrap_or(""),
        );
    }
    Ok(saved_out)
}

fn id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

fn bad(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(StatusCode::BAD_REQUEST, code, message)
}

fn stale(kind: &str, reference: &str) -> Error {
    Error::new(
        StatusCode::CONFLICT,
        "workbench_ref_stale",
        format!("proposal references unavailable {kind} {reference}"),
    )
}

fn field<'a>(body: &'a Value, name: &str) -> &'a Value {
    body.get(name)
        .or_else(|| body.get("payload").and_then(|payload| payload.get(name)))
        .unwrap_or(&Value::Null)
}

fn text<'a>(value: &'a Value) -> &'a str {
    value.as_str().unwrap_or("").trim()
}

fn object(value: &Value) -> serde_json::Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn found(s: &AppState, task_id: &str, kind: &str, key: &str) -> Api<Option<Value>> {
    match rec(s, task_id, kind, key) {
        Ok(row) => Ok(Some(row)),
        Err(error) if error.status == StatusCode::NOT_FOUND => Ok(None),
        Err(error) => Err(error),
    }
}

fn stored(s: &AppState, task_id: &str, kind: &str) -> Api<Vec<Value>> {
    records(s, task_id, kind)
}

fn commit(
    s: &AppState,
    task_id: &str,
    kind: &str,
    key: &str,
    payload: Value,
    expected_revision: Option<u64>,
    command_id: &str,
    include_revision: bool,
    result: Option<Value>,
) -> Api<Value> {
    loop {
        if let Some(marker) = s.store.get(APPLIED, command_id).map_err(db)? {
            return Ok(marker["output"].clone());
        }
        let (record_key, version, row) =
            stage_rec(s, task_id, kind, key, payload.clone(), expected_revision)?;
        let previous = s.store.get(RECORDS, &record_key).map_err(db)?;
        let mut output = result.clone().unwrap_or_else(|| row["payload"].clone());
        if include_revision {
            output["revision"] = json!(version + 1);
        }
        let next = json!({"version":version+1,"values":row});
        let marker = json!({"command_id":command_id,"output":output});
        if s.store
            .put_many_if(
                &[
                    (RECORDS, record_key.as_str(), previous.as_ref()),
                    (APPLIED, command_id, None),
                ],
                &[
                    (RECORDS, record_key.as_str(), &next),
                    (APPLIED, command_id, &marker),
                ],
            )
            .map_err(db)?
        {
            return Ok(output);
        }
        if let Some(marker) = s.store.get(APPLIED, command_id).map_err(db)? {
            return Ok(marker["output"].clone());
        }
        if expected_revision.is_some() {
            return Err(Error::conflict("SRC 记录版本已变化，请刷新后重试"));
        }
    }
}

fn todo_save(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let data = object(&body["payload"]);
    let todo_id = text(&body["todo_id"]);
    let todo_id = if todo_id.is_empty() {
        text(&body["payload"]["todo_id"])
    } else {
        todo_id
    };
    let todo_id = if todo_id.is_empty() {
        id("wtodo")
    } else {
        todo_id.to_owned()
    };
    let existing = found(s, task_id, "workbench_todo", &todo_id)?;
    let mut merged = existing
        .as_ref()
        .map(|row| object(&row["payload"]))
        .unwrap_or_default();
    merged.extend(data);
    if text(merged.get("title").unwrap_or(&Value::Null)).is_empty() {
        return Err(bad("todo_incomplete", "todo needs a title"));
    }
    let status = text(merged.get("status").unwrap_or(&Value::Null));
    if status.is_empty() {
        let old = existing
            .as_ref()
            .map(|row| text(&row["payload"]["status"]))
            .unwrap_or("");
        merged.insert(
            "status".into(),
            json!(if old.is_empty() { "open" } else { old }),
        );
    }
    merged.insert("todo_id".into(), json!(todo_id));
    merged.insert("updated_by".into(), json!(actor));
    merged.insert("updated_at".into(), json!(now()));
    commit(
        s,
        task_id,
        "workbench_todo",
        &todo_id,
        Value::Object(merged),
        existing.as_ref().and_then(|row| row["revision"].as_u64()),
        command_id,
        false,
        None,
    )
}

fn question_status(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let question_id = require(body, "question_id")?;
    let status = require(body, "status")?;
    let mut matches = stored(s, task_id, "research_question")?
        .into_iter()
        .filter(|row| {
            row["record_id"] == question_id
                || row["parent_id"] == question_id
                || row["payload"]["question_id"] == question_id
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|row| {
        row["payload"]["version"]
            .as_u64()
            .unwrap_or_else(|| row["revision"].as_u64().unwrap_or(0))
    });
    let row = matches.pop().ok_or_else(|| {
        Error::new(
            StatusCode::NOT_FOUND,
            "artifact_missing",
            "research question not found",
        )
    })?;
    let mut value = row["payload"].clone();
    let updated_at = now();
    value["status"] = json!(status);
    value["status_updated_by"] = json!(actor);
    value["status_updated_at"] = json!(updated_at);
    let key = row["natural_key"].as_str().unwrap_or(question_id);
    let saved = commit(
        s,
        task_id,
        "research_question",
        key,
        value.clone(),
        row["revision"].as_u64(),
        command_id,
        false,
        None,
    )?;
    if matches!(status, "refuted" | "invalidated" | "disproved" | "rejected") {
        let _ = super::coordination::enqueue_wakeup(
            s,
            task_id,
            &format!("question_refuted:{question_id}:{updated_at}"),
            "hypothesis_refuted",
            &format!("研究问题/假设 `{question_id}` 已被推翻，需重新判断关联工作"),
            value["title"]
                .as_str()
                .or_else(|| value["question"].as_str())
                .unwrap_or(status),
            json!({
                "question_id": question_id,
                "status": status,
                "updated_at": updated_at,
            }),
        );
    }
    Ok(saved)
}

fn history_record(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    if !body.get("entry").is_some_and(Value::is_object) {
        return Err(bad("workbench_history_invalid", "entry object is required"));
    }
    let entry = &body["entry"];
    let entry_id = text(&entry["id"]);
    let entry_id = if entry_id.is_empty() {
        id("wbhist")
    } else {
        entry_id.to_owned()
    };
    if let Some(row) = found(s, task_id, "workbench_history", &entry_id)? {
        return Ok(row["payload"].clone());
    }
    let at = text(&entry["at"]);
    let value = json!({"entry_id":entry_id,"task_id":task_id,"action":text(&entry["action"]),
        "summary":text(&entry["summary"]),"scope":text(&entry["scope"]),
        "refs":entry["refs"].as_array().cloned().unwrap_or_default(),"undo":entry["undo"],
        "domain":entry["domain"],"at":if at.is_empty(){now()}else{at.to_owned()},
        "actor_id":actor,"reverted_at":null});
    commit(
        s,
        task_id,
        "workbench_history",
        &entry_id,
        value,
        Some(0),
        command_id,
        false,
        None,
    )
}

fn history_revert(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let entry_id = require(body, "entry_id")?;
    let row = found(s, task_id, "workbench_history", entry_id)?.ok_or_else(|| {
        Error::new(
            StatusCode::NOT_FOUND,
            "artifact_missing",
            format!("history entry {entry_id} is unavailable"),
        )
    })?;
    let mut value = row["payload"].clone();
    if !text(&value["reverted_at"]).is_empty() {
        return Err(Error::conflict("history entry was already reverted"));
    }
    value["reverted_at"] = json!(now());
    value["reverted_by"] = json!(actor);
    commit(
        s,
        task_id,
        "workbench_history",
        row["natural_key"].as_str().unwrap_or(entry_id),
        value,
        row["revision"].as_u64(),
        command_id,
        false,
        None,
    )
}

pub(crate) fn task_thread_id(s: &AppState, task_id: &str) -> Option<String> {
    s.store
        .get("src_tasks", task_id)
        .ok()
        .flatten()
        .and_then(|row| row["thread_id"].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned))
}

pub(crate) fn notify_workbench_domain_changed(
    s: &AppState,
    task_id: &str,
    domain: &str,
    ref_kind: &str,
    ref_id: &str,
) {
    let Some(thread_id) = task_thread_id(s, task_id) else {
        return;
    };
    let _ = crate::chat::notify_thread_event(
        s,
        &thread_id,
        "src_workbench_changed",
        json!({
            "task_id": task_id,
            "domain": domain,
            "ref_kind": ref_kind,
            "ref_id": ref_id,
            "at": now(),
        }),
    );
}

pub(crate) fn normalize_workbench_focus_request(body: &Value) -> Api<Value> {
    let open = body.get("open").and_then(Value::as_bool).unwrap_or(true);
    let maximize = body.get("maximize").and_then(Value::as_bool).unwrap_or(false);
    let raw_workspace = body
        .get("workspace")
        .or_else(|| body.get("tab"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let raw_ref_kind = body
        .get("ref_kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let ref_id = body
        .get("ref_id")
        .or_else(|| body.get("draft_id"))
        .or_else(|| body.get("report_id"))
        .or_else(|| body.get("finding_id"))
        .or_else(|| body.get("asset_id"))
        .or_else(|| body.get("todo_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let sub_tab = body
        .get("sub_tab")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    let ref_kind = match raw_ref_kind {
        "" => {
            if body.get("draft_id").or_else(|| body.get("report_id")).and_then(Value::as_str).is_some_and(|v| !v.trim().is_empty()) {
                "report"
            } else if body.get("finding_id").and_then(Value::as_str).is_some_and(|v| !v.trim().is_empty()) {
                "clue"
            } else if body.get("asset_id").and_then(Value::as_str).is_some_and(|v| !v.trim().is_empty()) {
                "source"
            } else if body.get("todo_id").and_then(Value::as_str).is_some_and(|v| !v.trim().is_empty()) {
                "task"
            } else {
                ""
            }
        }
        "finding" | "clue" => "clue",
        "asset" | "source" => "source",
        "todo" | "task" => "task",
        "report" | "report_draft" | "draft" => "report",
        "evidence" | "exchange" => "evidence",
        "run" | "plan" | "change" | "feedback" | "import" => raw_ref_kind,
        other => {
            return Err(Error::invalid(format!(
                "unsupported ref_kind '{other}'; expected report, clue, source, evidence, task, run, plan, change, feedback, or import"
            )));
        }
    };

    let workspace = match raw_workspace {
        "" => match ref_kind {
            "report" | "feedback" => "reports",
            "clue" => "findings",
            "source" | "import" => "library",
            "task" | "run" | "plan" | "change" => "tasks",
            "evidence" => "findings",
            _ => "",
        },
        "tasks" | "overview" | "概览" => "tasks",
        "library" | "assets" | "资产" => "library",
        "findings" | "clues" | "发现" => "findings",
        "reports" | "report" | "报告" => "reports",
        "traffic" | "流量" => "traffic",
        other => {
            return Err(Error::invalid(format!(
                "unsupported workspace '{other}'; expected tasks, library, findings, reports, or traffic"
            )));
        }
    };

    if open && workspace.is_empty() && ref_kind.is_empty() {
        return Err(Error::invalid(
            "src.workbench.ui.focus requires workspace or ref_kind when open is true",
        ));
    }

    let effective_ref_kind = if !ref_id.is_empty() && ref_kind.is_empty() {
        match workspace {
            "reports" => "report",
            "findings" => "clue",
            "library" => "source",
            "tasks" => "task",
            "traffic" => "evidence",
            _ => "",
        }
    } else {
        ref_kind
    };

    let reload_domain = match workspace {
        "reports" => "reports",
        "findings" => "findings",
        "library" => "assets",
        "traffic" => "traffic",
        "tasks" => "tasks",
        _ => "",
    };

    Ok(json!({
        "open": open,
        "workspace": workspace,
        "ref_kind": effective_ref_kind,
        "ref_id": ref_id,
        "sub_tab": sub_tab,
        "maximize": maximize,
        "reload_domain": reload_domain,
    }))
}

fn ui_focus(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let mut focus = normalize_workbench_focus_request(body)?;
    let thread_id = task_thread_id(s, task_id).unwrap_or_default();
    let timestamp = now();
    if let Some(obj) = focus.as_object_mut() {
        obj.insert("task_id".into(), json!(task_id));
        obj.insert("thread_id".into(), json!(thread_id));
        obj.insert("actor_id".into(), json!(actor));
        obj.insert("updated_at".into(), json!(timestamp));
    }
    let existing = found(s, task_id, "workbench_ui_focus", "current")?;
    let revision = existing.as_ref().and_then(|row| row["revision"].as_u64());
    let delivered_listeners = if !thread_id.is_empty() {
        crate::chat::notify_thread_event(s, &thread_id, "src_workbench_focus", focus.clone())
    } else {
        0
    };
    let mut output = focus.clone();
    output["focused"] = json!(true);
    output["delivered_listeners"] = json!(delivered_listeners);
    commit(
        s,
        task_id,
        "workbench_ui_focus",
        "current",
        focus,
        revision,
        command_id,
        false,
        Some(output),
    )
}

pub(crate) fn normalize_report_template_id(raw: &str) -> String {
    match raw.trim() {
        "" | "generic-zh-v1" | "generic" | "general_src" => "general_src".to_owned(),
        "enterprise-src-v1" | "enterprise_src" | "bsrc" => "bsrc".to_owned(),
        "edusrc-v1" | "edusrc" => "edusrc".to_owned(),
        "butian-v1" | "butian" => "butian".to_owned(),
        other => other.to_owned(),
    }
}

fn non_empty_str<'a>(value: &'a Value) -> Option<&'a str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn strip_step_prefix(step: &str) -> String {
    let trimmed = step.trim();
    let bytes = trimmed.as_bytes();
    let mut digits = 0;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0 && digits < bytes.len() {
        let rest = &trimmed[digits..];
        for delim in [")", ".", "、", "）"] {
            if let Some(after) = rest.strip_prefix(delim) {
                let cleaned = after.trim();
                if !cleaned.is_empty() {
                    return cleaned.to_owned();
                }
            }
        }
    }
    trimmed.to_owned()
}

fn split_steps_text(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let lines: Vec<String> = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(strip_step_prefix)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() > 1 {
        return lines;
    }
    let single = trimmed;
    let bytes = single.as_bytes();
    let mut split_points = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut k = j;
            while k < bytes.len() && bytes[k].is_ascii_digit() {
                k += 1;
            }
            if k > j && k < bytes.len() {
                let tail = &single[k..];
                if tail.starts_with(')') || tail.starts_with('.') || tail.starts_with('、') || tail.starts_with('）') {
                    split_points.push((i, j));
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }
    if split_points.is_empty() {
        return vec![strip_step_prefix(single)];
    }
    let mut parts = Vec::new();
    let mut start = 0;
    for (ws_start, next_start) in split_points {
        let chunk = single[start..ws_start].trim();
        if !chunk.is_empty() {
            parts.push(strip_step_prefix(chunk));
        }
        start = next_start;
    }
    let tail = single[start..].trim();
    if !tail.is_empty() {
        parts.push(strip_step_prefix(tail));
    }
    parts.into_iter().filter(|s| !s.is_empty()).collect()
}

fn normalize_steps_value(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => {
                    let cleaned = strip_step_prefix(s);
                    (!cleaned.is_empty()).then_some(cleaned)
                }
                Value::Object(map) => map
                    .get("action")
                    .or_else(|| map.get("step"))
                    .or_else(|| map.get("text"))
                    .and_then(Value::as_str)
                    .map(strip_step_prefix)
                    .filter(|s| !s.is_empty()),
                _ => None,
            })
            .collect(),
        Value::String(s) => split_steps_text(s),
        _ => Vec::new(),
    }
}

fn parse_cvss_string(text: &str) -> (Option<String>, Option<f64>) {
    let vector = text.find("CVSS:3.").map(|start| {
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '（' | '(' | ')' | '）' | ',' | '，' | '。' | ';'))
            .map(|rel| start + rel)
            .unwrap_or(text.len());
        text[start..end].to_owned()
    });
    let remainder = match &vector {
        Some(v) => text.replacen(v.as_str(), " ", 1),
        None => text.to_owned(),
    };
    let score = remainder
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find_map(|token| {
            if token.is_empty() {
                return None;
            }
            let val: f64 = token.parse().ok()?;
            (0.0..=10.0).contains(&val).then_some(val)
        });
    (vector, score)
}

pub(crate) fn normalize_report_draft_payload(raw: &Value) -> Value {
    let mut out = object(raw);
    let doc = out.get("document").and_then(Value::as_object).cloned().unwrap_or_default();
    let explicit_sections = out.get("sections").and_then(Value::as_object).cloned().unwrap_or_default();

    let mut sections = doc.clone();
    for (k, v) in explicit_sections {
        sections.insert(k, v);
    }

    let title = out
        .get("title")
        .and_then(non_empty_str)
        .or_else(|| doc.get("title").and_then(non_empty_str))
        .or_else(|| sections.get("title").and_then(non_empty_str))
        .map(str::to_owned);
    if let Some(title) = title {
        out.insert("title".into(), json!(title));
    }

    let target = out
        .get("target")
        .and_then(non_empty_str)
        .or_else(|| doc.get("target").and_then(non_empty_str))
        .or_else(|| sections.get("target").and_then(non_empty_str))
        .or_else(|| sections.get("scope_and_target").and_then(non_empty_str))
        .map(str::to_owned);
    if let Some(ref target) = target {
        out.insert("target".into(), json!(target));
    }

    let raw_template = out
        .get("template_id")
        .and_then(non_empty_str)
        .or_else(|| out.get("template").and_then(non_empty_str))
        .or_else(|| out.get("template").and_then(|v| v.get("id")).and_then(non_empty_str))
        .unwrap_or("");
    if !raw_template.is_empty() || out.contains_key("template_id") || out.contains_key("template") {
        out.insert("template_id".into(), json!(normalize_report_template_id(raw_template)));
    }

    if sections.get("scope_and_target").and_then(non_empty_str).is_none()
        && let Some(val) = sections
            .get("scope")
            .and_then(non_empty_str)
            .or_else(|| sections.get("target").and_then(non_empty_str))
            .or(target.as_deref())
            .map(str::to_owned)
    {
        sections.insert("scope_and_target".into(), json!(val));
    }

    if sections.get("preconditions").and_then(non_empty_str).is_none()
        && let Some(val) = sections.get("attacker").and_then(non_empty_str).map(str::to_owned)
    {
        sections.insert("preconditions".into(), json!(val));
    }

    if sections.get("mechanism").and_then(non_empty_str).is_none()
        && let Some(val) = sections.get("overview").and_then(non_empty_str).map(str::to_owned)
    {
        sections.insert("mechanism".into(), json!(val));
    }

    if sections.get("normal_vs_actual").and_then(non_empty_str).is_none() {
        let parts: Vec<&str> = [
            sections.get("normal_behavior").and_then(non_empty_str),
            sections.get("actual_behavior").and_then(non_empty_str),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !parts.is_empty() {
            sections.insert("normal_vs_actual".into(), json!(parts.join("\n\n")));
        }
    }

    let steps = sections
        .get("steps")
        .map(normalize_steps_value)
        .filter(|v| !v.is_empty())
        .or_else(|| sections.get("reproduction_steps").map(normalize_steps_value).filter(|v| !v.is_empty()))
        .unwrap_or_default();
    if !steps.is_empty() {
        sections.insert("steps".into(), json!(steps));
    }

    if sections.get("poc_script").and_then(non_empty_str).is_none()
        && let Some(val) = sections.get("poc").and_then(non_empty_str).map(str::to_owned)
    {
        sections.insert("poc_script".into(), json!(val));
    }

    if sections.get("confirmed_impact").and_then(non_empty_str).is_none()
        && let Some(val) = sections.get("impact").and_then(non_empty_str).map(str::to_owned)
    {
        sections.insert("confirmed_impact".into(), json!(val));
    }

    if sections.get("counterevidence").and_then(non_empty_str).is_none()
        && let Some(val) = sections
            .get("counter_evidence")
            .and_then(non_empty_str)
            .or_else(|| sections.get("counterEvidence").and_then(non_empty_str))
            .map(str::to_owned)
    {
        sections.insert("counterevidence".into(), json!(val));
    }

    let top_cvss = out.get("cvss");
    let sec_cvss = sections.get("cvss");
    let mut cvss_vector = sections
        .get("cvss_vector")
        .and_then(non_empty_str)
        .or_else(|| sec_cvss.and_then(|v| v.get("vector")).and_then(non_empty_str))
        .or_else(|| top_cvss.and_then(|v| v.get("vector")).and_then(non_empty_str))
        .map(str::to_owned);
    let mut cvss_score = sections
        .get("cvss_score")
        .and_then(Value::as_f64)
        .or_else(|| sec_cvss.and_then(|v| v.get("score")).and_then(Value::as_f64))
        .or_else(|| top_cvss.and_then(|v| v.get("score")).and_then(Value::as_f64));
    if (cvss_vector.is_none() || cvss_score.is_none())
        && let Some(cvss_text) = sec_cvss.and_then(non_empty_str).or_else(|| top_cvss.and_then(non_empty_str))
    {
        let (parsed_vec, parsed_score) = parse_cvss_string(cvss_text);
        if cvss_vector.is_none() {
            cvss_vector = parsed_vec;
        }
        if cvss_score.is_none() {
            cvss_score = parsed_score;
        }
    }
    if let Some(vector) = cvss_vector {
        sections.insert("cvss_vector".into(), json!(vector));
    }
    if let Some(score) = cvss_score {
        sections.insert("cvss_score".into(), json!(score));
    }

    let limitations = sections.get("limitations").and_then(non_empty_str).map(str::to_owned);
    let restoration = sections.get("restoration").and_then(non_empty_str).map(str::to_owned);
    match (limitations, restoration) {
        (Some(lim), Some(rest)) if !lim.contains(&rest) => {
            sections.insert("limitations".into(), json!(format!("{lim}\n\n环境恢复：{rest}")));
        }
        (None, Some(rest)) => {
            sections.insert("limitations".into(), json!(rest));
        }
        _ => {}
    }

    if !sections.is_empty() {
        out.insert("sections".into(), Value::Object(sections));
    }

    let mut evidence_ids: Vec<String> = Vec::new();
    let mut push_evidence = |candidate: &str| {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && !evidence_ids.iter().any(|existing| existing == trimmed) {
            evidence_ids.push(trimmed.to_owned());
        }
    };
    if let Some(existing_ids) = out.get("evidence_ids").and_then(Value::as_array) {
        for item in existing_ids {
            if let Some(id) = item.as_str() {
                push_evidence(id);
            }
        }
    }
    if let Some(ex_id) = out.get("evidence_exchange_id").and_then(non_empty_str).map(str::to_owned) {
        push_evidence(&ex_id);
    }
    if let Some(refs) = out.get("evidence_refs").and_then(Value::as_array) {
        for item in refs {
            if let Some(id) = item.as_str() {
                push_evidence(id);
            } else if let Some(obj) = item.as_object() {
                if let Some(id) = obj.get("exchange_id").and_then(Value::as_str) {
                    push_evidence(id);
                }
                if let Some(id) = obj.get("artifact_id").and_then(Value::as_str) {
                    push_evidence(id);
                }
            }
        }
    }
    if !evidence_ids.is_empty() {
        if out.get("evidence_exchange_id").and_then(non_empty_str).is_none()
            && let Some(first_ex) = evidence_ids.iter().find(|id| id.starts_with("sexchange-"))
        {
            out.insert("evidence_exchange_id".into(), json!(first_ex));
        }
        out.insert("evidence_ids".into(), json!(evidence_ids));
    }

    Value::Object(out)
}

fn has_meaningful_draft_content(payload: &Value) -> bool {
    let non_empty_field = |k: &str| payload.get(k).and_then(non_empty_str).is_some();
    if non_empty_field("title") || non_empty_field("target") || non_empty_field("finding_id") || non_empty_field("summary") {
        return true;
    }
    payload
        .get("sections")
        .and_then(Value::as_object)
        .is_some_and(|sections| {
            sections.values().any(|v| match v {
                Value::String(s) => !s.trim().is_empty(),
                Value::Array(items) => !items.is_empty(),
                Value::Number(_) => true,
                _ => false,
            })
        })
}

fn draft_save(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let incoming_raw = Value::Object(object(&body["payload"]));
    let incoming = object(&normalize_report_draft_payload(&incoming_raw));
    let draft_id = text(field(body, "draft_id"));
    let draft_id = if draft_id.is_empty() {
        id("wrptd")
    } else {
        draft_id.to_owned()
    };
    let existing = found(s, task_id, "workbench_report_draft", &draft_id)?;
    let revision = existing
        .as_ref()
        .and_then(|row| row["revision"].as_u64())
        .unwrap_or(0);
    if existing.is_some() && body["base_revision"].as_u64() != Some(revision) {
        return Err(Error::conflict("report draft revision does not match"));
    }
    let mut merged = existing
        .as_ref()
        .map(|row| object(&normalize_report_draft_payload(&row["payload"])))
        .unwrap_or_default();
    let existing_sections = merged
        .get("sections")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, value) in incoming {
        if key == "sections"
            && let Value::Object(next_sections) = value
        {
            let mut combined = existing_sections.clone();
            combined.extend(next_sections);
            merged.insert(key, Value::Object(combined));
        } else {
            merged.insert(key, value);
        }
    }
    let mut normalized = object(&normalize_report_draft_payload(&Value::Object(merged)));
    if existing.is_none() && !has_meaningful_draft_content(&Value::Object(normalized.clone())) {
        return Err(Error::invalid(
            "report draft requires title, finding_id, or non-empty sections",
        ));
    }
    normalized.insert("draft_id".into(), json!(draft_id));
    normalized.insert("lifecycle".into(), json!("draft"));
    normalized.insert("updated_by".into(), json!(actor));
    normalized.insert("updated_at".into(), json!(now()));
    let saved = commit(
        s,
        task_id,
        "workbench_report_draft",
        &draft_id,
        Value::Object(normalized),
        Some(revision),
        command_id,
        true,
        None,
    )?;
    notify_workbench_domain_changed(s, task_id, "reports", "report", &draft_id);
    Ok(saved)
}

fn draft_discard(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let draft_id = require(body, "draft_id")?;
    let row = rec(s, task_id, "workbench_report_draft", draft_id)?;
    let revision = row["revision"].as_u64().unwrap_or(0);
    if body["base_revision"].as_u64() != Some(revision) {
        return Err(Error::conflict("report draft revision does not match"));
    }
    let mut value = row["payload"].clone();
    value["lifecycle"] = json!("discarded");
    value["discarded_by"] = json!(actor);
    value["discarded_at"] = json!(now());
    commit(
        s,
        task_id,
        "workbench_report_draft",
        row["natural_key"].as_str().unwrap_or(draft_id),
        value,
        Some(revision),
        command_id,
        false,
        Some(json!({"draft_id":draft_id,"lifecycle":"discarded"})),
    )
}

fn check_ref(s: &AppState, task_id: &str, kind: &str, reference: &str) -> Api<()> {
    rec(s, task_id, kind, reference).map_err(|_| stale(kind, reference))?;
    Ok(())
}

fn suggestion_propose(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let kind = require(body, "kind")?;
    if !matches!(
        kind,
        "classify"
            | "new_finding"
            | "merge"
            | "conflict_resolve"
            | "plan_update"
            | "report_draft"
            | "retest_record"
            | "supplement_evidence"
            | "intel_match"
    ) {
        return Err(bad(
            "suggestion_kind_invalid",
            "unsupported suggestion kind",
        ));
    }
    let proposal = body["proposal"]
        .as_object()
        .map(|_| body["proposal"].clone())
        .unwrap_or_else(|| json!({}));
    for (field, record_kind) in [
        ("finding_id", "finding_claim"),
        ("asset_id", "asset"),
        ("report_id", "frozen_report"),
    ] {
        if let Some(reference) = proposal[field].as_str().filter(|v| !v.is_empty()) {
            check_ref(s, task_id, record_kind, reference)?;
        }
    }
    if kind == "merge" {
        let record_kind = if proposal["object_kind"] == "clue" {
            "finding_claim"
        } else {
            "asset"
        };
        for reference in proposal["primary_id"].as_str().into_iter().chain(
            proposal["member_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        ) {
            check_ref(s, task_id, record_kind, reference)?;
        }
    }
    let suggestion_id = id("wsugg");
    let value = json!({"suggestion_id":suggestion_id,"kind":kind,"proposal":proposal,
        "rationale":body["rationale"].as_str().unwrap_or(""),"turn_id":body["turn_id"],
        "source_message_id":body["source_message_id"],
        "evidence_refs":body["evidence_refs"].as_array().cloned().unwrap_or_default(),
        "proposed_by":actor,"proposed_at":now(),"decision":"pending",
        "decided_by":null,"decided_at":null,"applied_ref":null});
    commit(
        s,
        task_id,
        "workbench_suggestion",
        &suggestion_id,
        value,
        Some(0),
        command_id,
        false,
        None,
    )
}

fn suggestion_resolve(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let suggestion_id = require(body, "suggestion_id")?;
    let decision = require(body, "decision")?;
    if !matches!(decision, "accepted" | "dismissed") {
        return Err(bad(
            "suggestion_decision_invalid",
            "decision must be accepted or dismissed",
        ));
    }
    let row = rec(s, task_id, "workbench_suggestion", suggestion_id)?;
    let revision = row["revision"].as_u64().unwrap_or(0);
    let mut value = row["payload"].clone();
    if value["decision"] != "pending" {
        return Ok(
            json!({"suggestion_id":suggestion_id,"decision":value["decision"],"already_resolved":true}),
        );
    }
    if body["base_revision"].as_u64() != Some(revision) {
        return Err(Error::conflict("suggestion revision does not match"));
    }
    value["decision"] = json!(decision);
    value["decided_by"] = json!(actor);
    value["decided_at"] = json!(now());
    value["applied_ref"] = body["applied_ref"]
        .as_str()
        .filter(|v| !v.is_empty())
        .map_or(Value::Null, |v| json!(v));
    commit(
        s,
        task_id,
        "workbench_suggestion",
        row["natural_key"].as_str().unwrap_or(suggestion_id),
        value,
        Some(revision),
        command_id,
        false,
        None,
    )
}

fn feedback_record(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let report_id = text(&body["report_id"]);
    let finding_id = text(&body["finding_id"]);
    if report_id.is_empty() && finding_id.is_empty() {
        return Err(Error::invalid("report_id or finding_id is required"));
    }
    if !report_id.is_empty() {
        report(s, task_id, report_id)?;
    }
    if !finding_id.is_empty() {
        rec(s, task_id, "finding", finding_id)?;
    }
    let kind = body["kind"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("general");
    if !matches!(
        kind,
        "supplement_request"
            | "duplicate_dispute"
            | "retest_notice"
            | "triage_question"
            | "general"
    ) {
        return Err(Error::invalid(
            "feedback kind must be supplement_request, duplicate_dispute, retest_notice, triage_question, or general",
        ));
    }
    let raw_text = body["text"].as_str().unwrap_or("");
    let notes = body["notes"].as_str().unwrap_or("");
    let links = match body.get("links") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr.clone(),
        Some(_) => return Err(Error::invalid("feedback links must be an array")),
    };
    let attachments = body["attachments"].as_array().cloned().unwrap_or_default();
    for reference in &attachments {
        verify_ref(s, task_id, reference)?;
    }
    let attachment_refs = match body.get("attachment_refs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            for item in arr {
                if item.is_object() {
                    verify_ref(s, task_id, item)?;
                } else if let Some(aid) = item.as_str().map(str::trim).filter(|v| !v.is_empty()) {
                    let stored = s
                        .store
                        .get("src_artifacts", &format!("{task_id}:{aid}"))
                        .map_err(db)?;
                    if stored.is_none() {
                        return Err(Error::new(
                            StatusCode::NOT_FOUND,
                            "artifact_missing",
                            format!("attachment artifact {aid} is unavailable"),
                        ));
                    }
                } else {
                    return Err(Error::invalid(
                        "attachment_refs entries must be artifact references or IDs",
                    ));
                }
            }
            arr.clone()
        }
        Some(_) => return Err(Error::invalid("attachment_refs must be an array")),
    };
    if raw_text.trim().is_empty()
        && notes.trim().is_empty()
        && attachments.is_empty()
        && attachment_refs.is_empty()
    {
        return Err(Error::conflict(
            "platform feedback requires text, notes, or attachments",
        ));
    }
    let effective_text = if !raw_text.trim().is_empty() {
        raw_text
    } else {
        notes
    };
    let text_ref = if effective_text.trim().is_empty() {
        Value::Null
    } else {
        put_artifact(
            s,
            task_id,
            effective_text.as_bytes(),
            "platform-feedback.txt",
            "text/plain",
        )?
    };
    let feedback_id = id("sfeedback");
    let received_at = text(&body["received_at"]);
    let value = json!({
        "feedback_id": feedback_id,
        "task_id": task_id,
        "report_id": if report_id.is_empty() { Value::Null } else { json!(report_id) },
        "finding_id": if finding_id.is_empty() { Value::Null } else { json!(finding_id) },
        "kind": kind,
        "text_ref": text_ref,
        "notes": notes,
        "links": links,
        "source": require(body, "source")?,
        "platform_reference": text(&body["platform_reference"]),
        "attachments": attachments,
        "attachment_refs": attachment_refs,
        "received_at": if received_at.is_empty() { now() } else { received_at.to_owned() },
        "recorded_by": actor,
        "trust": "untrusted_research_input_not_authorization"
    });
    commit(
        s,
        task_id,
        "platform_feedback",
        &feedback_id,
        value,
        Some(0),
        command_id,
        false,
        None,
    )
}

fn asset_reference(s: &AppState, task_id: &str, asset_id: &str) -> Api<Value> {
    let row = rec(s, task_id, "asset", asset_id).map_err(|error| {
        if error.status == StatusCode::NOT_FOUND {
            Error::new(
                StatusCode::NOT_FOUND,
                "artifact_missing",
                format!("asset {asset_id} is unavailable"),
            )
        } else {
            error
        }
    })?;
    if row["payload"]["lifecycle"] == "destroyed" {
        return Err(Error::new(
            StatusCode::NOT_FOUND,
            "artifact_missing",
            "asset was destroyed",
        ));
    }
    Ok(row)
}

fn asset_link(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let ref_kind = require(body, "ref_kind")?;
    let ref_id = require(body, "ref_id")?;
    if !matches!(ref_kind, "task" | "run" | "report") {
        return Err(bad(
            "workbench_link_invalid",
            "ref_kind must be task, run or report",
        ));
    }
    let asset_ids = body["asset_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| bad("asset_missing", "no asset_ids given"))?;
    let mut ids = Vec::<String>::new();
    for value in asset_ids {
        let asset_id = value
            .as_str()
            .ok_or_else(|| bad("asset_missing", "invalid asset id"))?;
        asset_reference(s, task_id, asset_id)?;
        if !ids.iter().any(|id| id == asset_id) {
            ids.push(asset_id.to_owned());
        }
    }
    let key = format!("{ref_kind}:{ref_id}");
    let existing = found(s, task_id, "workbench_link", &key)?;
    let mut payload = existing
        .as_ref()
        .map(|row| row["payload"].clone())
        .unwrap_or_else(|| {
            json!({"link_id":id("wblink"),"task_id":task_id,"ref_kind":ref_kind,
            "ref_id":ref_id,"created_by":actor,"created_at":now()})
        });
    let mut all = payload["asset_ids"].as_array().cloned().unwrap_or_default();
    for asset_id in ids {
        if !all.iter().any(|value| value == &asset_id) {
            all.push(json!(asset_id));
        }
    }
    payload["asset_ids"] = json!(all);
    if existing.is_some() {
        payload["updated_by"] = json!(actor);
        payload["updated_at"] = json!(now());
    }
    commit(
        s,
        task_id,
        "workbench_link",
        &key,
        payload,
        existing.as_ref().and_then(|row| row["revision"].as_u64()),
        command_id,
        false,
        None,
    )
}

fn object_link(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let ref_kind = require(body, "ref_kind")?;
    let ref_id = require(body, "ref_id")?;
    if !matches!(ref_kind, "task" | "run" | "report" | "finding") {
        return Err(bad("link_ref_invalid", "unsupported link target"));
    }
    let ids = body["object_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| bad("link_targets_required", "link needs at least one object"))?;
    let object_kind = body["object_kind"].as_str().unwrap_or("asset");
    let key = format!("{ref_kind}:{ref_id}:{object_kind}");
    let existing = found(s, task_id, "workbench_link", &key)?;
    let mut merged = std::collections::BTreeSet::<String>::new();
    for value in existing
        .as_ref()
        .into_iter()
        .flat_map(|row| row["payload"]["object_ids"].as_array())
        .flatten()
        .chain(ids)
    {
        merged.insert(value.as_str().unwrap_or("").to_owned());
    }
    let object_ids = merged.into_iter().collect::<Vec<_>>();
    let payload = json!({"ref_kind":ref_kind,"ref_id":ref_id,"object_kind":object_kind,
        "object_ids":object_ids,"updated_by":actor,"updated_at":now()});
    let output = json!({"ref_kind":ref_kind,"ref_id":ref_id,"object_kind":object_kind,"object_ids":object_ids});
    commit(
        s,
        task_id,
        "workbench_link",
        &key,
        payload,
        existing.as_ref().and_then(|row| row["revision"].as_u64()),
        command_id,
        false,
        Some(output),
    )
}

fn task_asset_link(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let asset_id = require(body, "asset_id")?;
    let state = require(body, "state")?;
    if !matches!(state, "attached" | "detached") {
        return Err(bad(
            "workbench_link_invalid",
            "state must be attached or detached",
        ));
    }
    asset_reference(s, task_id, asset_id)?;
    let existing = found(s, task_id, "task_asset_link", asset_id)?;
    let mut payload = existing
        .as_ref()
        .map(|row| row["payload"].clone())
        .unwrap_or_else(|| json!({"asset_id":asset_id,"task_id":task_id}));
    payload["state"] = json!(state);
    payload["actor_id"] = json!(actor);
    payload["updated_at"] = json!(now());
    commit(
        s,
        task_id,
        "task_asset_link",
        asset_id,
        payload,
        existing.as_ref().and_then(|row| row["revision"].as_u64()),
        command_id,
        false,
        None,
    )
}

fn duplicate_verdict(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let key = require(body, "key")?;
    let kind = require(body, "kind")?;
    let ids = body["ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| {
            bad(
                "duplicate_verdict_invalid",
                "verdict key and member ids are required",
            )
        })?;
    let state = require(body, "state")?;
    if !matches!(state, "dismissed" | "undetermined" | "clear") {
        return Err(bad(
            "duplicate_verdict_invalid",
            "invalid duplicate verdict state",
        ));
    }
    let existing = found(s, task_id, "duplicate_verdict", key)?;
    if state == "clear" && existing.is_none() {
        return commit_many(
            s,
            task_id,
            &[],
            command_id,
            json!({"key":key,"state":"cleared"}),
        );
    }
    let payload = if state == "clear" {
        let mut value = existing.as_ref().unwrap()["payload"].clone();
        value["state"] = json!("cleared");
        value["cleared_by"] = json!(actor);
        value["cleared_at"] = json!(now());
        value
    } else {
        json!({"verdict_id":existing.as_ref().map(|row| row["payload"]["verdict_id"].clone())
                .unwrap_or_else(|| json!(id("sdupverdict"))),
            "task_id":task_id,"key":key,"kind":kind,"ids":ids,
            "state":state,"reason":text(&body["reason"]),"missing_note":text(&body["missing_note"]),
            "decided_by":actor,"decided_at":now()})
    };
    commit(
        s,
        task_id,
        "duplicate_verdict",
        key,
        payload,
        existing.as_ref().and_then(|row| row["revision"].as_u64()),
        command_id,
        false,
        None,
    )
}

fn finding_merge(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let kind = require(body, "kind")?;
    if !matches!(kind, "source" | "clue") {
        return Err(bad(
            "merge_kind_invalid",
            "merge kind must be source or clue",
        ));
    }
    let primary_id = require(body, "primary_id")?;
    let member_ids = body["member_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| bad("merge_invalid", "member_ids are required"))?
        .clone();
    let merge_id = id("wmerge");
    let value = json!({"merge_id":merge_id,"kind":kind,"primary_id":primary_id,
        "member_ids":member_ids,
        "reason":text(&body["reason"]),"merged_by":actor,"merged_at":now(),
        "undone_at":null,"undone_by":null});
    commit(
        s,
        task_id,
        "workbench_merge",
        &merge_id,
        value,
        Some(0),
        command_id,
        false,
        None,
    )
}

fn finding_unmerge(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let merge_id = require(body, "merge_id")?;
    let row = rec(s, task_id, "workbench_merge", merge_id)?;
    if !row["payload"]["undone_at"].is_null() {
        return commit_many(
            s,
            task_id,
            &[],
            command_id,
            json!({"merge_id":merge_id,"already_undone":true}),
        );
    }
    let mut payload = row["payload"].clone();
    let at = now();
    payload["undone_at"] = json!(at);
    payload["undone_by"] = json!(actor);
    commit(
        s,
        task_id,
        "workbench_merge",
        row["natural_key"].as_str().unwrap_or(merge_id),
        payload,
        row["revision"].as_u64(),
        command_id,
        false,
        Some(json!({"merge_id":merge_id,"undone_at":at})),
    )
}

fn finding_meta(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let finding_id = require(body, "finding_id")?;
    if !body.get("meta").is_some_and(Value::is_object) {
        return Err(bad("finding_meta_invalid", "meta must be an object"));
    }
    let key = finding_id.to_owned();
    let existing = found(s, task_id, "workbench_finding", &key)?;
    let mut payload = existing
        .as_ref()
        .map(|row| object(&row["payload"]))
        .unwrap_or_default();
    for (key, value) in object(&body["meta"]) {
        if !value.is_null() {
            payload.insert(key, value);
        }
    }
    payload.insert("finding_id".into(), json!(finding_id));
    payload.insert("updated_by".into(), json!(actor));
    payload.insert("updated_at".into(), json!(now()));
    commit(
        s,
        task_id,
        "workbench_finding",
        &key,
        Value::Object(payload),
        existing.as_ref().and_then(|row| row["revision"].as_u64()),
        command_id,
        false,
        None,
    )
}

fn finding_stale(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let finding_id = require(body, "finding_id")?;
    let reason = require(body, "reason")?;
    let marker_id = id("sfs");
    let (snapshot_id, snapshot) =
        super::finding::capture_dependency_snapshot(s, task_id, finding_id)?;
    let value = json!({
        "finding_id": finding_id,
        "reason": reason,
        "dependency_snapshot_id": snapshot_id,
        "dependency_snapshot": snapshot,
        "dependency_digest": snapshot_id,
        "source_refs": [],
        "marked_by": actor,
        "marked_at": now(),
        "cleared": false,
    });
    commit(
        s,
        task_id,
        "finding_stale",
        &marker_id,
        value,
        Some(0),
        command_id,
        false,
        Some(json!({"finding_id":finding_id,"stale":true,"reason":reason})),
    )
}

fn commit_many(
    s: &AppState,
    task_id: &str,
    updates: &[(String, String, Value, Option<u64>)],
    command_id: &str,
    output: Value,
) -> Api<Value> {
    if let Some(marker) = s.store.get(APPLIED, command_id).map_err(db)? {
        return Ok(marker["output"].clone());
    }
    let mut staged = Vec::new();
    for (kind, key, payload, expected) in updates {
        let (record_key, version, row) =
            stage_rec(s, task_id, kind, key, payload.clone(), *expected)?;
        let old = s.store.get(RECORDS, &record_key).map_err(db)?;
        staged.push((record_key, old, json!({"version":version+1,"values":row})));
    }
    let marker = json!({"command_id":command_id,"output":output});
    let mut checks = staged
        .iter()
        .map(|(key, old, _)| (RECORDS, key.as_str(), old.as_ref()))
        .collect::<Vec<_>>();
    checks.push((APPLIED, command_id, None));
    let mut writes = staged
        .iter()
        .map(|(key, _, next)| (RECORDS, key.as_str(), next))
        .collect::<Vec<_>>();
    writes.push((APPLIED, command_id, &marker));
    if s.store.put_many_if(&checks, &writes).map_err(db)? {
        return Ok(output);
    }
    if let Some(marker) = s.store.get(APPLIED, command_id).map_err(db)? {
        return Ok(marker["output"].clone());
    }
    Err(Error::conflict("SRC record revision changed"))
}

fn asset_importance(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let importance = require(body, "importance")?;
    if !matches!(importance, "core" | "high" | "normal" | "low") {
        return Err(bad(
            "asset_importance_invalid",
            "importance must be core, high, normal or low",
        ));
    }
    let ids = body["asset_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| bad("asset_missing", "no asset_ids given"))?;
    let mut updates = Vec::new();
    let mut ordered = Vec::<String>::new();
    let mut seen = std::collections::HashSet::<String>::new();
    for value in ids {
        let asset_id = value
            .as_str()
            .ok_or_else(|| bad("asset_missing", "invalid asset id"))?;
        ordered.push(asset_id.to_owned());
        if !seen.insert(asset_id.to_owned()) {
            continue;
        }
        let row = asset_reference(s, task_id, asset_id)?;
        if row["payload"]["lifecycle"] == "merged" {
            return Err(Error::new(
                StatusCode::NOT_FOUND,
                "artifact_missing",
                "merged asset is no longer editable",
            ));
        }
        let mut payload = row["payload"].clone();
        payload["importance"] = json!(importance);
        payload["importance_by"] = json!(actor);
        payload["importance_at"] = json!(now());
        updates.push((
            "asset".to_owned(),
            row["natural_key"].as_str().unwrap_or(asset_id).to_owned(),
            payload,
            row["revision"].as_u64(),
        ));
    }
    commit_many(
        s,
        task_id,
        &updates,
        command_id,
        json!({"updated":ordered,"importance":importance}),
    )
}

fn finding_stale_clear(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let finding_id = require(body, "finding_id")?;
    let mut updates = Vec::new();
    for row in stored(s, task_id, "finding_stale")? {
        if row["payload"]["finding_id"] != finding_id || row["payload"]["cleared"] == true {
            continue;
        }
        let mut payload = row["payload"].clone();
        payload["cleared"] = json!(true);
        payload["cleared_by"] = json!(actor);
        payload["cleared_at"] = json!(now());
        let key = row["natural_key"].as_str().unwrap_or("").to_owned();
        updates.push((
            "finding_stale".to_owned(),
            key,
            payload,
            row["revision"].as_u64(),
        ));
    }
    let count = updates.len();
    commit_many(
        s,
        task_id,
        &updates,
        command_id,
        json!({"finding_id":finding_id,"cleared":count}),
    )
}

fn pin_asset_version(
    s: &AppState,
    task_id: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    let asset_id = require(body, "asset_id")?;
    let asset = asset_reference(s, task_id, asset_id)?["payload"].clone();
    let version = stored(s, task_id, "asset_version")?
        .into_iter()
        .filter(|row| row["payload"]["asset_id"] == asset_id)
        .count()
        + 1;
    let label = body["label"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("v{version}"));
    let version_id = id("sver");
    let value = json!({"version_id":version_id,"task_id":task_id,"asset_id":asset_id,
        "version":version,"label":label,"snapshot":asset,"pinned_by":actor,"pinned_at":now()});
    commit(
        s,
        task_id,
        "asset_version",
        &format!("{asset_id}:{version}"),
        value,
        Some(0),
        command_id,
        false,
        None,
    )
}

pub(super) fn apply_command(
    s: &AppState,
    task_id: &str,
    kind: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    s.store.document_scope(||apply_command_inner(s,task_id,kind,body,command_id,actor)).map_err(db)?
}
pub(super) fn apply_command_inner(
    s: &AppState,
    task_id: &str,
    kind: &str,
    body: &Value,
    command_id: &str,
    actor: &str,
) -> Api<Value> {
    task(s, task_id)?;
    if let Some(marker) = s.store.get(APPLIED, command_id).map_err(db)? {
        return Ok(marker["output"].clone());
    }
    match kind {
        "src.workbench.todo.save" => {
            let res = todo_save(s, task_id, body, command_id, actor)?;
            let todo_id = res["todo_id"].as_str().unwrap_or("");
            notify_workbench_domain_changed(s, task_id, "tasks", "task", todo_id);
            Ok(res)
        }
        "src.workbench.question.status" => question_status(s, task_id, body, command_id, actor),
        "src.workbench.history.record" => history_record(s, task_id, body, command_id, actor),
        "src.workbench.history.revert" => history_revert(s, task_id, body, command_id, actor),
        "src.workbench.report.draft.save" => draft_save(s, task_id, body, command_id, actor),
        "src.workbench.report.draft.discard" => {
            let res = draft_discard(s, task_id, body, command_id, actor)?;
            let draft_id = res["draft_id"].as_str().unwrap_or("");
            notify_workbench_domain_changed(s, task_id, "reports", "report", draft_id);
            Ok(res)
        }
        "src.workbench.suggestion.propose" => {
            let res = suggestion_propose(s, task_id, body, command_id, actor)?;
            notify_workbench_domain_changed(s, task_id, "suggestions", "", "");
            Ok(res)
        }
        "src.workbench.suggestion.resolve" => {
            let res = suggestion_resolve(s, task_id, body, command_id, actor)?;
            notify_workbench_domain_changed(s, task_id, "suggestions", "", "");
            Ok(res)
        }
        "src.workbench.ui.focus" => ui_focus(s, task_id, body, command_id, actor),
        "src.workbench.asset.link" => asset_link(s, task_id, body, command_id, actor),
        "src.workbench.object.link" => object_link(s, task_id, body, command_id, actor),
        "src.workbench.asset.tasklink" => task_asset_link(s, task_id, body, command_id, actor),
        "src.workbench.duplicate.verdict" => duplicate_verdict(s, task_id, body, command_id, actor),
        "src.workbench.finding.merge" => finding_merge(s, task_id, body, command_id, actor),
        "src.workbench.finding.unmerge" => finding_unmerge(s, task_id, body, command_id, actor),
        "src.workbench.finding.meta.save" => finding_meta(s, task_id, body, command_id, actor),
        "src.workbench.finding.stale" => finding_stale(s, task_id, body, command_id, actor),
        "src.workbench.finding.stale.clear" => {
            finding_stale_clear(s, task_id, body, command_id, actor)
        }
        "src.workbench.asset.importance" => asset_importance(s, task_id, body, command_id, actor),
        "src.asset.version.pin" => pin_asset_version(s, task_id, body, command_id, actor),
        "src.feedback.record" => {
            let res = feedback_record(s, task_id, body, command_id, actor)?;
            let fb_id = res["feedback_id"].as_str().unwrap_or("");
            notify_workbench_domain_changed(s, task_id, "reports", "feedback", fb_id);
            Ok(res)
        }
        "src.project.memory.save" => project_memory_save_direct(s, task_id, body, Some(command_id), actor),
        _ => Err(Error::invalid("unsupported SRC workbench command")),
    }
}

fn report_diff(s: &AppState, task_id: &str, body: &Value) -> Api<Value> {
    let from = require(body, "from_report_id")?;
    let to = require(body, "to_report_id")?;
    let a = report(s, task_id, from)?;
    let b = report(s, task_id, to)?;
    let mut keys = std::collections::BTreeSet::new();
    if let Some(document) = a["document"].as_object() {
        keys.extend(document.keys().cloned());
    }
    if let Some(document) = b["document"].as_object() {
        keys.extend(document.keys().cloned());
    }
    let mut fields = keys
        .into_iter()
        .map(|key| {
            json!({"field":key,"changed":a["document"][&key]!=b["document"][&key],
        "before":a["document"][&key],"after":b["document"][&key]})
        })
        .collect::<Vec<_>>();
    for key in ["template", "cvss", "deduplication", "target_version"] {
        if a[key] != b[key] {
            fields.push(json!({"field":key,"changed":true,"before":a[key],"after":b[key]}));
        }
    }
    let changed = fields
        .iter()
        .filter(|field| field["changed"] == true)
        .count();
    Ok(
        json!({"from":from,"to":to,"from_version":a["version"],"to_version":b["version"],
        "fields":fields,"changed_count":changed}),
    )
}

pub(super) fn query(s: &AppState, task_id: &str, kind: &str, body: &Value) -> Api<Value> {
    task(s, task_id)?;
    let payloads = |record_kind: &str| -> Api<Vec<Value>> {
        Ok(stored(s, task_id, record_kind)?
            .into_iter()
            .map(|row| row["payload"].clone())
            .collect())
    };
    match kind {
        "src.workbench.todo.list" => Ok(json!({"items":payloads("workbench_todo")?})),
        "src.workbench.report.drafts" => {
            Ok(json!({"items":stored(s, task_id, "workbench_report_draft")?
            .into_iter().filter(|row| row["payload"]["lifecycle"] != "discarded")
            .map(|row| {
                let mut value = normalize_report_draft_payload(&row["payload"]);
                value["revision"] = row["revision"].clone();
                value
            })
            .collect::<Vec<_>>() }))
        }
        "src.workbench.suggestions" => Ok(json!({"items":stored(s, task_id, "workbench_suggestion")?
            .into_iter()
            .filter(|row| row["payload"]["decision"] == "pending")
            .map(|row| {
                let mut value = row["payload"].clone();
                value["_revision"] = row["revision"].clone();
                value
            })
            .collect::<Vec<_>>() })),
        "src.workbench.history" => {
            let mut rows = payloads("workbench_history")?;
            rows.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
            let start = body["cursor"].as_u64().unwrap_or(0) as usize;
            let limit = body["limit"].as_u64().unwrap_or(500).clamp(1, 1000) as usize;
            let total = rows.len();
            let items = rows.into_iter().skip(start).take(limit).collect::<Vec<_>>();
            let next = if start + items.len() < total {
                Some(start + items.len())
            } else {
                None
            };
            Ok(json!({"items":items,"total":total,"next_cursor":next}))
        }
        "src.workbench.report.diff" => report_diff(s, task_id, body),
        "src.workbench.asset.links" => Ok(json!({"items":payloads("workbench_link")?})),
        "src.workbench.asset.tasklinks" => Ok(json!({"items":payloads("task_asset_link")?})),
        "src.workbench.finding.merges" => Ok(json!({"items":payloads("workbench_merge")?
            .into_iter().filter(|row| body["kind"].as_str().unwrap_or("").is_empty()
                || row["kind"] == body["kind"]).collect::<Vec<_>>()})),
        "src.workbench.finding.meta" => Ok(json!({"items":payloads("workbench_finding")?})),
        "src.workbench.duplicate.verdicts" => Ok(json!({"items":payloads("duplicate_verdict")?
            .into_iter().filter(|row| matches!(row["state"].as_str(),Some("dismissed"|"undetermined")))
            .collect::<Vec<_>>()})),
        "src.project.memory.get" => project_memory_get(s, task_id),
        _ => Err(Error::invalid("unsupported SRC workbench query")),
    }
}
