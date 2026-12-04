//! Activation owns recovery. A maintenance candidate has no background executors.
use crate::AppState;
use serde_json::{Value,json};
use std::{collections::HashSet,sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}}};

pub struct Service {
    pub(crate) activation:tokio::sync::Mutex<()>,
    ready:AtomicBool,
    loops_started:AtomicBool,
    completed:Mutex<HashSet<&'static str>>,
    status:Mutex<Value>,
}
impl Default for Service {
    fn default()->Self{Self{activation:tokio::sync::Mutex::new(()),ready:AtomicBool::new(false),loops_started:AtomicBool::new(false),completed:Mutex::new(HashSet::new()),status:Mutex::new(json!({"state":"waiting_activation","ready":false,"steps":[]}))}}
}
impl Service {
    pub fn ready(&self)->bool{self.ready.load(Ordering::SeqCst)}
    pub fn snapshot(&self)->Value{self.status.lock().unwrap().clone()}
    pub fn fail(&self,message:String){
        self.ready.store(false,Ordering::SeqCst);
        let mut status=self.status.lock().unwrap();status["ready"]=json!(false);status["state"]=json!("failed");status["error"]=json!(message);
    }
    fn step(&self,name:&'static str,result:Result<(),String>)->Result<(),String>{
        let mut status=self.status.lock().unwrap();
        let steps=status["steps"].as_array_mut().unwrap();
        steps.retain(|step|step["name"]!=name);
        steps.push(json!({"name":name,"core":true,"state":if result.is_ok(){"completed"}else{"failed"},"detail":result.as_ref().err(),"completed_at":chrono::Utc::now().to_rfc3339()}));
        if result.is_ok(){self.completed.lock().unwrap().insert(name);}
        result
    }
    fn done(&self,name:&str)->bool{self.completed.lock().unwrap().contains(name)}
}

pub async fn activate(state:Arc<AppState>)->Result<(),String>{
    let _guard=state.lifecycle.activation.lock().await;
    if state.lifecycle.ready(){state.admission.set_draining(false);return Ok(());}
    state.admission.set_draining(true);
    {
        let mut status=state.lifecycle.status.lock().unwrap();
        status["state"]=json!("initializing");status["ready"]=json!(false);
        status["epoch"]=json!(state.chat.epoch());status["started_at"]=json!(chrono::Utc::now().to_rfc3339());
        status.as_object_mut().unwrap().remove("error");
    }
    let result=initialize(&state).await;
    if let Err(error)=result {
        state.lifecycle.fail(error.clone());
        let _=state.store.put("system","startup_recovery",&state.lifecycle.snapshot());
        return Err(error);
    }
    {
        let mut status=state.lifecycle.status.lock().unwrap();
        status["ready"]=json!(true);status["state"]=json!("ready");status["completed_at"]=json!(chrono::Utc::now().to_rfc3339());
    }
    if let Err(error)=state.store.put("system","startup_recovery",&state.lifecycle.snapshot()) {
        state.lifecycle.fail(error.to_string());return Err(error.to_string());
    }
    if !state.lifecycle.loops_started.swap(true,Ordering::SeqCst) {
        state.computer.spawn_reaper().await;
        crate::terminal::Terminals::spawn_reaper(state.clone());
        crate::runtime_api::spawn_refresh_loop(state.clone());
        crate::model_settings_api::spawn_catalog_refresh_loop(state.clone());
        crate::chat_metadata::spawn(state.clone());
        crate::quota_resume::spawn_loop(state.clone());
        crate::operations_api::spawn_effect_loop(state.clone());
        crate::extensions::start_background(state.clone());
        crate::runs::retention::spawn_loop(state.clone());
        crate::runs::start_control_recovery_loop(state.clone());
        crate::runner_remote::controller::spawn_recovery(state.clone());
        crate::runs::progress::spawn(state.clone());
        tokio::spawn(crate::control_tools::watch_loop(state.clone()));
        spawn_storage_maintenance_loop(state.clone());
    }
    crate::business::activate(state.clone());
    state.lifecycle.ready.store(true,Ordering::SeqCst);
    state.admission.set_draining(false);
    Ok(())
}
fn spawn_storage_maintenance_loop(state: Arc<AppState>) {
    if std::env::var("MUTEKI_STORAGE_COMPACT_DISABLED")
        .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        let mut full_vacuum_failures: u32 = 0;
        let mut full_vacuum_backoff_until: Option<std::time::Instant> = None;
        loop {
            if state.admission.draining() {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                continue;
            }
            let st = state.clone();
            let batch = tokio::task::spawn_blocking(move || {
                st.store.compact_historical_chat_events_batch(20, 500)
            })
            .await;
            match batch {
                Ok(Ok((turns, turn_changes, compressed))) if turns > 0 || compressed > 0 => {
                    if turn_changes > 0 || compressed > 0 {
                        tracing::info!(turns, turn_changes, compressed, "Compacted historical chat events");
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Ok(Ok(_)) => {
                    let vacuum_backoff_ready = full_vacuum_backoff_until
                        .is_none_or(|until| std::time::Instant::now() >= until);
                    let st = state.clone();
                    let reclaim = tokio::task::spawn_blocking(move || {
                        let allow_vacuum = vacuum_backoff_ready
                            && st
                                .store
                                .active_turn_threads(st.chat.epoch())
                                .map(|v| v.is_empty())
                                .unwrap_or(false);
                        st.store.reclaim_sqlite_space(allow_vacuum)
                    })
                    .await;
                    let apply_backoff = |failures: &mut u32, until: &mut Option<std::time::Instant>| -> u64 {
                        *failures = failures.saturating_add(1).min(5);
                        let secs = (3600u64 << (*failures - 1)).min(86_400);
                        *until = Some(std::time::Instant::now() + std::time::Duration::from_secs(secs));
                        secs
                    };
                    match reclaim {
                        Ok(Ok(report)) => match report["mode"].as_str() {
                            Some("full_vacuum") => {
                                full_vacuum_failures = 0;
                                full_vacuum_backoff_until = None;
                                tracing::info!(%report, "Reclaimed SQLite space with full VACUUM");
                            }
                            Some("incremental") => {
                                tracing::info!(%report, "Reclaimed SQLite space incrementally");
                            }
                            Some("skipped_low_disk") => {
                                let backoff_secs = apply_backoff(&mut full_vacuum_failures, &mut full_vacuum_backoff_until);
                                tracing::warn!(%report, backoff_secs, "Deferred full SQLite VACUUM due to insufficient free disk space");
                            }
                            _ => {}
                        },
                        Ok(Err(error)) => {
                            let backoff_secs = apply_backoff(&mut full_vacuum_failures, &mut full_vacuum_backoff_until);
                            tracing::warn!(%error, backoff_secs, "SQLite space reclamation failed");
                        }
                        Err(error) => {
                            let backoff_secs = apply_backoff(&mut full_vacuum_failures, &mut full_vacuum_backoff_until);
                            tracing::warn!(%error, backoff_secs, "SQLite space reclamation task failed");
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1800)).await;
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, "Historical chat event compaction batch failed");
                    tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_secs(300)).await,
            }
        }
    });
}
async fn initialize(state:&Arc<AppState>)->Result<(),String>{
    macro_rules! step {($name:literal,$work:expr)=>{if !state.lifecycle.done($name){
        state.lifecycle.step($name,$work)?;
        state.store.put("system","startup_recovery",&state.lifecycle.snapshot()).map_err(|error|error.to_string())?;
    }}}
    let root=state.store.get("system","state_dir").map_err(|error|error.to_string())?
        .and_then(|v|v.as_str().map(std::path::PathBuf::from)).ok_or("State directory is missing")?;
    step!("native_processes",crate::runtime_guardian::reap(&root).map(|_|()).and_then(|_|crate::runtime_guardian::configure(&root)).map_err(|error|error.to_string()));
    step!("browser_headless_cleanup",crate::browser_headless::cleanup_orphaned_profiles(&root));
    step!("credential_materials",crate::account_material::recover(&state.store,&root).map(|_|()).map_err(|error|error.to_string()));
    step!("runner_resources",crate::runner_resources::reconcile_restart(state));
    step!("worktree_removals",crate::workspaces::recover_removals(state).await);
    step!("extensions",crate::extensions::initialize(state).await);
    Ok(())
}
