use crate::AppState;
use crate::runs::graph::{
    EV_OBSERVATION_ADDED, SharedGraph, canonical_fact_whitespace, src_task_graph_dir,
};
use crate::runs::src_api::{Api, Error, db, now, parse_url, rec, task};
use axum::http::StatusCode;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

fn db_path_exists(s: &AppState, task_id: &str) -> bool {
    src_task_graph_dir(s, task_id).join("shared_graph.db").is_file()
}

fn string_list(value: &Value, field: &str) -> Vec<String> {
    value[field]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
        .collect()
}

fn resolve_artifact_entry(s: &AppState, task_id: &str, item: &Value) -> Api<Value> {
    if let Some(id) = item.as_str().map(str::trim).filter(|v| !v.is_empty()) {
        let key = format!("{task_id}:{id}");
        let saved = s.store.get("src_artifacts", &key).map_err(db)?.ok_or_else(|| {
            Error::new(
                StatusCode::NOT_FOUND,
                "src.artifact_missing",
                format!("Artifact {id} does not exist in Task {task_id}"),
            )
        })?;
        return Ok(json!({
            "artifact_id": id,
            "task_id": task_id,
            "media_type": saved["media_type"].as_str().unwrap_or("application/octet-stream"),
            "sha256": saved["sha256"],
            "size": saved["size"],
            "name": saved["name"],
            "version": saved["version"].as_u64().unwrap_or(1),
            "source_kind": saved["source_kind"],
            "origin": saved["origin"],
        }));
    }
    if item.is_object() && item["artifact_id"].as_str().is_some_and(|v| !v.trim().is_empty()) {
        let mut normalized = item.clone();
        if normalized.get("task_id").is_none_or(Value::is_null) {
            normalized["task_id"] = json!(task_id);
        }
        return Ok(normalized);
    }
    Err(Error::invalid("artifact_refs entries must be artifact reference objects or artifact_id strings"))
}

fn is_self_report_marker(value: Option<&str>) -> bool {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    matches!(
        raw.to_ascii_lowercase().as_str(),
        "subagent_report" | "muteki_report_result" | "model_summary" | "report_result" | "self_report" | "agent_summary"
    )
}

fn is_self_report_name(value: Option<&str>) -> bool {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "muteki_report_result" | "subagent_report" | "self_report" | "model_summary"
    ) || lower.ends_with("report-result.json")
        || lower.ends_with("subagent-report.json")
        || lower.ends_with("self-report.json")
}

pub(in crate::runs::src_api) fn artifact_provenance_ok(
    s: &AppState,
    task_id: &str,
    reference: &Value,
) -> Api<()> {
    let verified = super::verify_ref(s, task_id, reference)?;
    let artifact_id = verified["artifact_id"].as_str().unwrap_or("");
    let saved = if artifact_id.is_empty() {
        None
    } else {
        s.store.get("src_artifacts", &format!("{task_id}:{artifact_id}")).map_err(db)?
    };
    let check_obj = |obj: &Value| {
        is_self_report_marker(obj["source_kind"].as_str())
            || is_self_report_marker(obj["origin"].as_str())
            || is_self_report_marker(obj["provenance_kind"].as_str())
            || is_self_report_name(obj["name"].as_str())
    };
    if check_obj(reference) || saved.as_ref().is_some_and(check_obj) {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "src.finding_unverified_provenance",
            "Observed facts and claims require raw tool, HTTP exchange, proxy, browser, or OAST captures; model self-reports are rejected",
        ));
    }
    let size = saved
        .as_ref()
        .and_then(|row| row["size"].as_u64())
        .or_else(|| verified["size"].as_u64())
        .unwrap_or(0);
    if size == 0 {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "src.finding_unverified_provenance",
            "Artifact cannot be empty for verified provenance",
        ));
    }
    Ok(())
}

pub(in crate::runs::src_api) fn resolve_exchange_artifacts(
    s: &AppState,
    task_id: &str,
    exchange_ids: &[String],
) -> Api<Vec<Value>> {
    let mut seen_eids = HashSet::new();
    let mut seen_artifacts = HashSet::new();
    let mut out = Vec::new();
    for raw_eid in exchange_ids {
        let eid = raw_eid.trim();
        if eid.is_empty() || !seen_eids.insert(eid.to_owned()) {
            continue;
        }
        let exchange = rec(s, task_id, "http_exchange", eid)?;
        let payload = &exchange["payload"];
        let mut added_for_exchange = false;
        for field in ["response_raw_ref", "request_raw_ref"] {
            let reference = &payload[field];
            if reference.is_object()
                && let Some(aid) = reference["artifact_id"].as_str().filter(|v| !v.is_empty())
            {
                added_for_exchange = true;
                if seen_artifacts.insert(aid.to_owned()) {
                    out.push(reference.clone());
                }
            }
        }
        if !added_for_exchange {
            return Err(Error::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "capture_unavailable",
                format!("HTTP exchange {eid} has no raw request/response artifact captures"),
            ));
        }
    }
    Ok(out)
}

fn gather_verified_refs(
    s: &AppState,
    task_id: &str,
    entry: &Value,
    require_non_empty: bool,
) -> Api<(Vec<Value>, Vec<String>)> {
    let exchange_ids = string_list(entry, "exchange_ids");
    let mut refs = Vec::new();
    let mut seen_ids = HashSet::new();
    for item in entry["artifact_refs"].as_array().into_iter().flatten() {
        let resolved = resolve_artifact_entry(s, task_id, item)?;
        let aid = resolved["artifact_id"].as_str().unwrap_or("").to_owned();
        if seen_ids.insert(aid) {
            refs.push(resolved);
        }
    }
    if !exchange_ids.is_empty() {
        for resolved in resolve_exchange_artifacts(s, task_id, &exchange_ids)? {
            let aid = resolved["artifact_id"].as_str().unwrap_or("").to_owned();
            if seen_ids.insert(aid) {
                refs.push(resolved);
            }
        }
    }
    for reference in &refs {
        artifact_provenance_ok(s, task_id, reference)?;
    }
    if require_non_empty && refs.is_empty() {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "src.graph_unverified_fact",
            "Committing a confirmed fact requires verifiable artifact_refs or exchange_ids; use kind='observation' or kind='hypothesis' for unverified notes",
        ));
    }
    Ok((refs, exchange_ids))
}

fn commit_single(
    s: &AppState,
    task_id: &str,
    graph: &SharedGraph,
    entry: &Value,
    default_actor: &str,
) -> Api<Value> {
    let kind = entry["kind"]
        .as_str()
        .or_else(|| entry["entry_kind"].as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::invalid("Graph commit kind is required (fact, observation, dead_end, hypothesis, directive)"))?;
    let actor = entry["actor"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| if default_actor.trim().is_empty() { "coordinator" } else { default_actor.trim() });
    let route_hash = entry["route_hash"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let intent_id = entry["intent_id"]
        .as_str()
        .or_else(|| entry["hypothesis_id"].as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty());

    match kind {
        "fact" | "observation" => {
            let is_fact = kind == "fact";
            let fact_text = entry["text"]
                .as_str()
                .or_else(|| entry["fact"].as_str())
                .or_else(|| entry["detail"].as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::invalid("text/fact/detail is required for fact or observation commit"))?;
            let title = entry["title"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or(fact_text);
            let (refs, exchange_ids) = gather_verified_refs(s, task_id, entry, is_fact)?;
            let first_aid = refs
                .first()
                .and_then(|r| r["artifact_id"].as_str())
                .map(str::to_owned);
            let first_sha = refs
                .first()
                .and_then(|r| r["sha256"].as_str())
                .unwrap_or("");
            let confidence = entry["confidence"]
                .as_f64()
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                .unwrap_or(if is_fact { 0.9 } else { 0.5 });
            let provenance = json!({
                "source": "src_graph_commit",
                "task_id": task_id,
                "artifact_refs": refs,
                "exchange_ids": exchange_ids,
                "artifact_sha256": first_sha,
            });
            let (obs_seq, fact_seq) = graph
                .add_evidence_checked(
                    actor,
                    title,
                    fact_text,
                    first_aid.as_deref(),
                    is_fact,
                    confidence,
                    intent_id,
                    route_hash,
                    Some(&provenance),
                )
                .map_err(Error::invalid)?;
            Ok(json!({
                "committed": true,
                "kind": kind,
                "verified": is_fact,
                "observation_seq": obs_seq,
                "fact_seq": fact_seq,
                "artifact_refs": provenance["artifact_refs"],
                "exchange_ids": provenance["exchange_ids"],
            }))
        }
        "dead_end" => {
            let reason = entry["reason"]
                .as_str()
                .or_else(|| entry["text"].as_str())
                .or_else(|| entry["detail"].as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::invalid("reason is required for dead_end commit"))?;
            let tested_scope = entry["tested_scope"]
                .as_str()
                .or_else(|| entry["route_hash"].as_str())
                .or_else(|| entry["target_url"].as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::invalid("tested_scope or route_hash is required for dead_end commit"))?;
            let observed = entry["observed_result"]
                .as_str()
                .or_else(|| entry["detail"].as_str())
                .or_else(|| entry["text"].as_str())
                .unwrap_or("")
                .trim();
            let coverage_key = entry["coverage_key"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let seq = graph.add_dead_end(
                actor,
                reason,
                tested_scope,
                observed,
                intent_id,
                route_hash,
                coverage_key,
            );
            Ok(json!({
                "committed": seq > 0,
                "duplicate": seq <= 0,
                "kind": "dead_end",
                "seq": seq,
                "reason": reason,
                "tested_scope": tested_scope,
            }))
        }
        "hypothesis" | "intent" => {
            let goal = entry["goal"]
                .as_str()
                .or_else(|| entry["text"].as_str())
                .or_else(|| entry["title"].as_str())
                .or_else(|| entry["detail"].as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::invalid("goal or text is required for hypothesis commit"))?;
            let generated_id;
            let hid = if let Some(explicit) = intent_id {
                explicit
            } else {
                generated_id = format!("hyp-{}", &Uuid::new_v4().simple().to_string()[..12]);
                generated_id.as_str()
            };
            let (refs, exchange_ids) = gather_verified_refs(s, task_id, entry, false)?;
            let payload = json!({
                "goal": goal,
                "route_hash": route_hash.unwrap_or(""),
                "worker_class": entry["worker_class"].as_str().unwrap_or("explore"),
                "expected_observable": entry["expected_observable"].as_str().unwrap_or(""),
                "stop_condition": entry["stop_condition"].as_str().unwrap_or(""),
                "coverage_key": entry["coverage_key"].as_str().unwrap_or(""),
                "artifact_refs": refs,
                "exchange_ids": exchange_ids,
            });
            let seq = graph.propose_intent(actor, hid, goal, &payload, None);
            Ok(json!({
                "committed": seq > 0,
                "kind": "hypothesis",
                "hypothesis_id": hid,
                "seq": seq,
                "goal": goal,
            }))
        }
        "directive" => {
            let text = entry["text"]
                .as_str()
                .or_else(|| entry["detail"].as_str())
                .or_else(|| entry["goal"].as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| Error::invalid("text is required for directive commit"))?;
            let directive_id = entry["directive_id"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("dir-{}", &Uuid::new_v4().simple().to_string()[..12]));
            let target = entry["target"].as_str().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("*");
            let action = entry["action"].as_str().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("steer");
            let standing = entry["standing"].as_bool().unwrap_or(true);
            let seq = graph.add_operator_directive(&directive_id, actor, target, action, text, standing, "soft");
            Ok(json!({
                "committed": seq > 0,
                "kind": "directive",
                "directive_id": directive_id,
                "seq": seq,
            }))
        }
        other => Err(Error::invalid(format!(
            "Unsupported graph entry kind '{other}'; expected one of: fact, observation, dead_end, hypothesis, directive"
        ))),
    }
}

pub(in crate::runs::src_api) fn commit(
    s: &AppState,
    task_id: &str,
    body: &Value,
    actor_id: &str,
) -> Api<Value> {
    task(s, task_id)?;
    let graph = SharedGraph::open_for_src_task(s, task_id).map_err(db)?;
    if let Some(entries) = body["entries"].as_array() {
        if entries.is_empty() {
            return Err(Error::invalid("entries array must not be empty"));
        }
        let mut results = Vec::with_capacity(entries.len());
        for entry in entries {
            results.push(commit_single(s, task_id, &graph, entry, actor_id)?);
        }
        return Ok(json!({
            "task_id": task_id,
            "committed_count": results.len(),
            "results": results,
        }));
    }
    let mut item = commit_single(s, task_id, &graph, body, actor_id)?;
    if let Some(obj) = item.as_object_mut() {
        obj.insert("task_id".to_owned(), json!(task_id));
    }
    Ok(item)
}

fn unverified_observations(graph: &SharedGraph, limit: usize) -> Vec<Value> {
    let Ok(mut stmt) = graph.conn.prepare(
        "SELECT seq, ts, actor, payload, artifact_id, confidence
         FROM events
         WHERE kind = ?1 AND verified = 0
         ORDER BY seq DESC
         LIMIT ?2",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map(params![EV_OBSERVATION_ADDED, limit as i64], |row| {
        let seq: i64 = row.get(0)?;
        let ts: f64 = row.get(1)?;
        let actor: String = row.get(2)?;
        let raw: String = row.get(3)?;
        let artifact_id: Option<String> = row.get(4)?;
        let confidence: f64 = row.get(5)?;
        let p: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        Ok(json!({
            "seq": seq,
            "ts": ts,
            "actor": actor,
            "summary": p["summary"],
            "detail": p["detail"],
            "source": p["source"],
            "route_hash": p["route_hash"],
            "status_code": p["status_code"],
            "method": p["method"],
            "url": p["url"],
            "context_id": p["context_id"],
            "artifact_id": artifact_id,
            "confidence": confidence,
        }))
    });
    let mut out: Vec<Value> = rows
        .map(|iter| iter.filter_map(Result::ok).collect())
        .unwrap_or_default();
    out.reverse();
    out
}

fn filter_rows(rows: Vec<Value>, needle: &str, limit: usize) -> Vec<Value> {
    let mut filtered: Vec<Value> = if needle.is_empty() {
        rows
    } else {
        rows.into_iter()
            .filter(|row| row.to_string().to_ascii_lowercase().contains(needle))
            .collect()
    };
    if filtered.len() > limit {
        let skip = filtered.len() - limit;
        filtered = filtered.into_iter().skip(skip).collect();
    }
    filtered
}

pub(in crate::runs::src_api) fn query(s: &AppState, task_id: &str, params_val: &Value) -> Api<Value> {
    task(s, task_id)?;
    let kind_filter = params_val["kind"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("all")
        .to_ascii_lowercase();
    let needle = params_val["query"]
        .as_str()
        .or_else(|| params_val["q"].as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let limit = params_val["limit"]
        .as_u64()
        .unwrap_or(200)
        .clamp(1, 2000) as usize;

    if !db_path_exists(s, task_id) {
        return Ok(json!({
            "task_id": task_id,
            "kind": kind_filter,
            "fact_count": 0,
            "dead_end_count": 0,
            "hypothesis_count": 0,
            "directive_count": 0,
            "observation_count": 0,
            "facts": [],
            "dead_ends": [],
            "hypotheses": [],
            "directives": [],
            "observations": [],
        }));
    }

    let graph = SharedGraph::open_for_src_task(s, task_id).map_err(db)?;
    let facts = filter_rows(graph.active_facts(), &needle, limit);
    let dead_ends = filter_rows(graph.dead_ends(), &needle, limit);
    let hypotheses = filter_rows(graph.all_intents(), &needle, limit);
    let directives = filter_rows(graph.directives(), &needle, limit);
    let observations = filter_rows(unverified_observations(&graph, limit), &needle, limit);

    let fact_count = facts.len();
    let dead_end_count = dead_ends.len();
    let hypothesis_count = hypotheses.len();
    let directive_count = directives.len();
    let observation_count = observations.len();

    let empty = Value::Array(Vec::new());
    Ok(json!({
        "task_id": task_id,
        "kind": kind_filter,
        "fact_count": fact_count,
        "dead_end_count": dead_end_count,
        "hypothesis_count": hypothesis_count,
        "directive_count": directive_count,
        "observation_count": observation_count,
        "facts": if matches!(kind_filter.as_str(), "all" | "facts" | "fact") { json!(facts) } else { empty.clone() },
        "dead_ends": if matches!(kind_filter.as_str(), "all" | "dead_ends" | "dead_end") { json!(dead_ends) } else { empty.clone() },
        "hypotheses": if matches!(kind_filter.as_str(), "all" | "hypotheses" | "hypothesis" | "intents" | "intent") { json!(hypotheses) } else { empty.clone() },
        "directives": if matches!(kind_filter.as_str(), "all" | "directives" | "directive") { json!(directives) } else { empty.clone() },
        "observations": if matches!(kind_filter.as_str(), "all" | "observations" | "observation") { json!(observations) } else { empty },
    }))
}

pub(in crate::runs::src_api) fn summary_for_snapshot(s: &AppState, task_id: &str) -> Value {
    if !db_path_exists(s, task_id) {
        return json!({
            "fact_count": 0,
            "dead_end_count": 0,
            "hypothesis_count": 0,
            "directive_count": 0,
            "observation_count": 0,
            "facts": [],
            "dead_ends": [],
            "hypotheses": [],
            "directives": [],
        });
    }
    let Ok(graph) = SharedGraph::open_for_src_task(s, task_id) else {
        return json!({
            "fact_count": 0,
            "dead_end_count": 0,
            "hypothesis_count": 0,
            "directive_count": 0,
            "observation_count": 0,
            "facts": [],
            "dead_ends": [],
            "hypotheses": [],
            "directives": [],
        });
    };
    let facts = graph.active_facts();
    let dead_ends = graph.dead_ends();
    let hypotheses = graph.all_intents();
    let directives = graph.directives();
    let observations = unverified_observations(&graph, 200);
    json!({
        "fact_count": facts.len(),
        "dead_end_count": dead_ends.len(),
        "hypothesis_count": hypotheses.len(),
        "directive_count": directives.len(),
        "observation_count": observations.len(),
        "facts": facts,
        "dead_ends": dead_ends,
        "hypotheses": hypotheses,
        "directives": directives,
    })
}

pub(in crate::runs::src_api) fn record_passive_http_observation(
    s: &AppState,
    task_id: &str,
    url: &str,
    method: &str,
    status: u16,
    headers: &[(String, String)],
    body_bytes: &[u8],
    source: &str,
    context_id: &str,
) {
    let Ok(graph) = SharedGraph::open_for_src_task(s, task_id) else {
        return;
    };
    let method_upper = method.trim().to_ascii_uppercase();
    let clean_route = if let Ok(parsed) = parse_url(url) {
        let host = parsed.host_str().unwrap_or("");
        let port = parsed
            .port()
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        let query_keys: Vec<String> = parsed
            .query_pairs()
            .map(|(k, _)| k.into_owned())
            .collect();
        if query_keys.is_empty() {
            format!("{}://{host}{port}{}", parsed.scheme(), parsed.path())
        } else {
            format!(
                "{}://{host}{port}{}?keys=[{}]",
                parsed.scheme(),
                parsed.path(),
                query_keys.join(",")
            )
        }
    } else {
        url.split('?').next().unwrap_or(url).to_owned()
    };

    let mut meta_headers = serde_json::Map::new();
    let mut set_cookie_names = Vec::new();
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if lower == "set-cookie" {
            if let Some((cname, _)) = v.trim().split_once('=') {
                let cname = cname.trim();
                if !cname.is_empty() {
                    set_cookie_names.push(cname.to_owned());
                }
            }
        } else if matches!(
            lower.as_str(),
            "server" | "x-powered-by" | "content-type" | "location" | "www-authenticate"
        ) {
            meta_headers.insert(lower, json!(v));
        }
    }
    if !set_cookie_names.is_empty() {
        meta_headers.insert("set_cookie_names".to_owned(), json!(set_cookie_names));
    }

    let ctx = if context_id.trim().is_empty() { "default" } else { context_id.trim() };
    let dedupe = format!("passive-http:{ctx}:{method_upper}:{clean_route}:{status}");
    let summary = format!("{method_upper} {clean_route} -> {status} ({} bytes, ctx={ctx})", body_bytes.len());
    let payload = json!({
        "source": source,
        "summary": summary,
        "detail": summary,
        "url": url,
        "route_hash": clean_route,
        "method": method_upper,
        "status_code": status,
        "body_bytes": body_bytes.len(),
        "context_id": ctx,
        "headers": meta_headers,
        "recorded_at": now(),
    });
    let _ = graph.append_event(
        EV_OBSERVATION_ADDED,
        source,
        &payload,
        None,
        false,
        0.5,
        Some(&dedupe),
    );
}

pub(in crate::runs::src_api) fn seed_pentest_run_graph(s: &AppState, task_id: &str, run_id: &str) {
    if !db_path_exists(s, task_id) {
        return;
    }
    let Ok(task_graph) = SharedGraph::open_for_src_task(s, task_id) else {
        return;
    };
    let Ok(run_graph) = SharedGraph::open(s, run_id) else {
        return;
    };

    let existing_facts: HashSet<String> = run_graph
        .active_facts()
        .into_iter()
        .filter_map(|f| f["fact"].as_str().or_else(|| f["text"].as_str()).map(canonical_fact_whitespace))
        .collect();
    for fact in task_graph.active_facts() {
        let Some(text) = fact["fact"].as_str().or_else(|| fact["text"].as_str()).map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        if existing_facts.contains(&canonical_fact_whitespace(text)) {
            continue;
        }
        let title = fact["title"].as_str().unwrap_or(text);
        let route_hash = fact["route_hash"].as_str().filter(|v| !v.is_empty());
        let artifact_id = fact["artifact_id"].as_str().filter(|v| !v.is_empty());
        let confidence = fact["confidence"].as_f64().unwrap_or(0.9);
        let provenance = json!({
            "seeded_from_task": task_id,
            "source_task_fact_seq": fact["seq"],
            "artifact_refs": fact["provenance"]["artifact_refs"],
            "exchange_ids": fact["provenance"]["exchange_ids"],
        });
        let _ = run_graph.add_evidence_checked(
            "src-task-graph",
            title,
            text,
            artifact_id,
            true,
            confidence,
            None,
            route_hash,
            Some(&provenance),
        );
    }

    for dead in task_graph.dead_ends() {
        let reason = dead["reason"].as_str().unwrap_or("");
        let tested_scope = dead["tested_scope"].as_str().unwrap_or("");
        if reason.is_empty() || tested_scope.is_empty() {
            continue;
        }
        let observed = dead["observed_result"].as_str().unwrap_or("");
        let route_hash = dead["route_hash"].as_str().filter(|v| !v.is_empty());
        let coverage_key = dead["coverage_key"].as_str().filter(|v| !v.is_empty());
        let _ = run_graph.add_dead_end(
            "src-task-graph",
            reason,
            tested_scope,
            observed,
            None,
            route_hash,
            coverage_key,
        );
    }

    let existing_directives: HashSet<String> = run_graph
        .directives()
        .into_iter()
        .filter_map(|d| d["directive_id"].as_str().map(str::to_owned))
        .collect();
    for dir in task_graph.directives() {
        if dir["standing"] == false || dir["status"].as_str() == Some("archived") {
            continue;
        }
        let did = dir["directive_id"].as_str().unwrap_or("");
        let text = dir["text"].as_str().unwrap_or("");
        if did.is_empty() || text.is_empty() || existing_directives.contains(did) {
            continue;
        }
        let target = dir["target"].as_str().unwrap_or("*");
        let action = dir["action"].as_str().unwrap_or("steer");
        let _ = run_graph.add_operator_directive(did, "src-task-graph", target, action, text, true, "soft");
    }
}

pub(in crate::runs::src_api) fn sync_from_pentest_event(
    s: &AppState,
    task_id: &str,
    run_id: &str,
    data: &Value,
) {
    let event_type = data["event_type"].as_str().unwrap_or("");
    let seq = data["seq"].as_u64().unwrap_or(0);
    let p = &data["payload"];
    let Ok(graph) = SharedGraph::open_for_src_task(s, task_id) else {
        return;
    };

    match event_type {
        "pentest.fact" | "pentest.evidence" | "pentest.finding" | "fact_added" => {
            let text = p["fact"]
                .as_str()
                .or_else(|| p["text"].as_str())
                .or_else(|| p["detail"].as_str())
                .or_else(|| p["summary"].as_str())
                .unwrap_or("")
                .trim();
            if text.is_empty() {
                return;
            }
            let title = p["title"].as_str().unwrap_or(text);
            let actor = p["actor"].as_str().unwrap_or("pentest-run");
            let verified = p["verified"].as_bool().unwrap_or(false);
            let confidence = p["confidence"].as_f64().unwrap_or(0.8);
            let route_hash = p["route_hash"].as_str().filter(|v| !v.is_empty());
            let artifact_id = p["artifact_id"].as_str().filter(|v| !v.is_empty());
            let provenance = json!({
                "source_run_id": run_id,
                "source_seq": seq,
                "event_type": event_type,
                "artifact_refs": p["evidence_provenance"]["artifact_refs"],
            });
            let _ = graph.add_evidence_checked(
                actor,
                title,
                text,
                artifact_id,
                verified,
                confidence,
                p["intent_id"].as_str().filter(|v| !v.is_empty()),
                route_hash,
                Some(&provenance),
            );
        }
        "pentest.dead_end" | "dead_end" => {
            let reason = p["reason"].as_str().unwrap_or("").trim();
            let scope = p["tested_scope"]
                .as_str()
                .or_else(|| p["route_hash"].as_str())
                .unwrap_or("")
                .trim();
            if reason.is_empty() || scope.is_empty() {
                return;
            }
            let observed = p["observed_result"].as_str().unwrap_or("");
            let _ = graph.add_dead_end(
                p["actor"].as_str().unwrap_or("pentest-run"),
                reason,
                scope,
                observed,
                p["intent_id"].as_str().filter(|v| !v.is_empty()),
                p["route_hash"].as_str().filter(|v| !v.is_empty()),
                p["coverage_key"].as_str().filter(|v| !v.is_empty()),
            );
        }
        "pentest.intent" | "pentest.hypothesis" | "intent_proposed" => {
            let iid = p["intent_id"].as_str().unwrap_or("").trim();
            let goal = p["goal"].as_str().unwrap_or("").trim();
            if iid.is_empty() || goal.is_empty() {
                return;
            }
            let _ = graph.propose_intent(
                p["actor"].as_str().unwrap_or("pentest-run"),
                iid,
                goal,
                p,
                None,
            );
        }
        "operator_intervene" | "operator.directive" | "operator_directive" => {
            let did = p["directive_id"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("run-{run_id}-{seq}"));
            let text = p["text"]
                .as_str()
                .or_else(|| p["note"].as_str())
                .unwrap_or("")
                .trim();
            if text.is_empty()
                || graph.directives().iter().any(|d| d["directive_id"] == did)
            {
                return;
            }
            let _ = graph.add_operator_directive(
                &did,
                p["actor"].as_str().unwrap_or("src-coordinator"),
                p["target"].as_str().unwrap_or("*"),
                p["action"].as_str().or_else(|| p["last_action"].as_str()).unwrap_or("steer"),
                text,
                p["standing"].as_bool().unwrap_or(true),
                "soft",
            );
        }
        _ => {}
    }
}
