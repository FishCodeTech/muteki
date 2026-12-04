//! Finished ordinary local Runs need not retain an open ownership-lock FD forever.
//! Keep their in-memory handle and history; a later lifecycle action claims the lock again.
use super::*;

pub(super) fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Err(error) = release(&state).await {
                tracing::warn!(%error, "Idle Run ownership release is pending");
            }
        }
    });
}

async fn release(state: &AppState) -> Result<(), String> {
    let bound: HashSet<String> = state.store.list("competition_bindings_live")
        .map_err(|e| e.to_string())?.iter()
        .filter_map(|row| row["run_id"].as_str().map(str::to_owned)).collect();
    let live: HashSet<String> = state.store.list("runner_commands")
        .map_err(|e| e.to_string())?.iter()
        .filter(|row| !crate::runner_execution::facts(row).stopped)
        .filter_map(|row| row["run_id"].as_str().map(str::to_owned)).collect();
    let handles: Vec<_> = state.runs.handles.lock().unwrap().iter()
        .map(|(id, handle)| (id.clone(), handle.clone())).collect();
    for (id, handle) in handles {
        if bound.contains(&id) || live.contains(&id) { continue; }
        let Ok(_lifecycle) = handle.delete_lock.try_lock() else { continue };
        let Some(run) = state.store.get("runs", &id).map_err(|e| e.to_string())? else { continue };
        if run["running"] != false
            || !matches!(run["status"].as_str(), Some("solved" | "finished"))
            || handle.deleting.load(Ordering::SeqCst)
            || handle.cleanup_watcher.load(Ordering::SeqCst)
            || !handle.workers.lock().unwrap().is_empty()
            || !handle.container_sessions.lock().unwrap().is_empty()
            || handle.coordinator_tasks.lock().unwrap().iter().any(|task| !task.is_finished())
            || handle.worker_tasks.lock().unwrap().iter().any(|task| !task.is_finished())
            || handle.coordinator_abort.lock().unwrap().as_ref().is_some_and(|task| !task.is_finished())
            || handle.followup_abort.lock().unwrap().as_ref().is_some_and(|task| !task.is_finished()) { continue; }
        let release_owner = !run["src_task_id"].is_string()
            && !run["effective_configuration"]["worker_node_id"].as_str().is_some_and(|node| node != "local");
        if release_owner {
            handle.execution_owner.lock().unwrap().take();
        }
        state.plugins.release_scope(&id).await;
        if release_owner && handle.bus.receiver_count() == 0 {
            let mut map = state.runs.handles.lock().unwrap();
            if map.get(&id).is_some_and(|current| Arc::ptr_eq(current, &handle)) {
                map.remove(&id);
            }
        }
    }
    Ok(())
}
