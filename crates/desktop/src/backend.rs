use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct EmbeddedEngine {
    runtime: tokio::runtime::Runtime,
    engine: muteki_server::engine::HeadlessEngine,
    shutdown_called: AtomicBool,
}

impl EmbeddedEngine {
    fn shutdown(&self) {
        if !self.shutdown_called.swap(true, Ordering::SeqCst) {
            self.runtime.block_on(self.engine.shutdown());
        }
    }
}

pub struct Backend(Option<Arc<EmbeddedEngine>>);
static ENGINE: OnceLock<Arc<EmbeddedEngine>> = OnceLock::new();

extern "C" fn stop_at_exit() {
    if let Some(engine) = ENGINE.get() {
        engine.shutdown();
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Some(engine) = &self.0 {
            engine.shutdown();
        }
    }
}

static ISOLATED: AtomicBool = AtomicBool::new(false);
static MAINTENANCE: AtomicBool = AtomicBool::new(false);
static CONTROL: OnceLock<String> = OnceLock::new();

pub fn isolate(maintenance: bool) {
    ISOLATED.store(true, Ordering::SeqCst);
    MAINTENANCE.store(maintenance, Ordering::SeqCst);
}

pub fn control_token() -> Option<&'static str> {
    CONTROL.get().map(String::as_str)
}

pub async fn local_pipe() -> Result<muteki_channel::Client, String> {
    let eng = ENGINE
        .get()
        .ok_or_else(|| "本机服务未启动。".to_owned())?;
    eng.engine
        .connect_in_process_pipe_async()
        .await
        .map_err(|e| e.to_string())
}

pub fn set_writes(open: bool) -> Result<(), String> {
    let token = control_token().ok_or("This app did not start the running service")?;
    let eng = ENGINE.get().ok_or("本机服务未启动。")?;
    eng.runtime.block_on(async {
        let client = eng
            .engine
            .connect_in_process_pipe_async()
            .await
            .map_err(|error| format!("Cannot reach the service: {error}"))?;
        let outcome = async {
            let mut headers = http::HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/json"),
            );
            if let Ok(val) = http::HeaderValue::from_str(token) {
                headers.insert("x-muteki-desktop-control", val);
            }
            let payload = serde_json::json!({ "cancel": open }).to_string();
            let req = muteki_channel::ChannelRequest::rpc(
                http::Method::POST,
                "/api/desktop/drain",
                headers,
                bytes::Bytes::from(payload),
            );
            let resp = tokio::time::timeout(Duration::from_secs(180), client.request(req))
                .await
                .map_err(|_| "Cannot reach the service: timed out".to_owned())?
                .map_err(|error| format!("Cannot reach the service: {error}"))?;
            let status = resp.status;
            let raw = resp.body.collect_bytes().await.map_err(|e| e.to_string())?;
            if status.is_success() {
                return Ok(());
            }
            let body: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
            Err(body["error"]["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("The service refused (HTTP {status}).")))
        }
        .await;
        client.close().await;
        outcome
    })
}

pub fn quit_check() -> Option<serde_json::Value> {
    let token = control_token()?;
    let eng = ENGINE.get()?;
    let check = || -> Result<Option<serde_json::Value>, String> {
        eng.runtime.block_on(async {
            let client = eng
                .engine
                .connect_in_process_pipe_async()
                .await
                .map_err(|error| format!("无法确认后台任务状态：{error}"))?;
            let outcome = async {
                let mut headers = http::HeaderMap::new();
                headers.insert(
                    http::header::CONTENT_TYPE,
                    http::HeaderValue::from_static("application/json"),
                );
                if let Ok(val) = http::HeaderValue::from_str(token) {
                    headers.insert("x-muteki-desktop-control", val);
                }
                let req = muteki_channel::ChannelRequest::rpc(
                    http::Method::POST,
                    "/api/desktop/drain",
                    headers,
                    bytes::Bytes::from_static(b"{}"),
                );
                let resp = tokio::time::timeout(Duration::from_secs(30), client.request(req))
                    .await
                    .map_err(|_| "无法确认后台任务状态：请求超时".to_owned())?
                    .map_err(|error| format!("无法确认后台任务状态：{error}"))?;
                let status = resp.status;
                let raw = resp
                    .body
                    .collect_bytes()
                    .await
                    .map_err(|error| format!("退出前检查返回了无效响应：{error}"))?;
                if status.is_success() {
                    return Ok(None);
                }
                let body: serde_json::Value = serde_json::from_slice(&raw)
                    .map_err(|error| format!("退出前检查返回了无效响应：{error}"))?;
                if body["error"]["code"] == "desktop.active" && body["activity"]["tasks"].is_array() {
                    return Ok(Some(body["activity"].clone()));
                }
                Err(body["error"]["message"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("服务拒绝退出前检查（HTTP {status}）。")))
            }
            .await;
            client.close().await;
            outcome
        })
    };
    check().unwrap_or_else(|error| Some(serde_json::json!({"error": error, "tasks": []})))
}

pub fn describe_tasks(activity: &serde_json::Value) -> String {
    if let Some(error) = activity["error"].as_str() {
        return error.to_owned();
    }
    const SHOWN: usize = 8;
    let tasks = activity["tasks"].as_array().cloned().unwrap_or_default();
    let mut lines: Vec<String> = tasks
        .iter()
        .take(SHOWN)
        .map(|task| {
            let title = task["title"].as_str().filter(|title| !title.trim().is_empty());
            let id = task["id"].as_str().unwrap_or_default();
            match task["kind"].as_str() {
                Some("turn") => format!("• 对话：{}", title.unwrap_or("未命名对话")),
                _ => format!("• 任务：{}", title.unwrap_or(id)),
            }
        })
        .collect();
    if tasks.len() > SHOWN {
        lines.push(format!("……另有 {} 项，可在应用内查看。", tasks.len() - SHOWN));
    }
    if lines.is_empty() {
        lines.push(format!(
            "{} 个对话、{} 个任务正在运行。",
            activity["turns"].as_i64().unwrap_or(0),
            activity["runs"].as_i64().unwrap_or(0)
        ));
    }
    lines.join("\n")
}

pub fn start(executable: &Path, bundled: bool, client_only: bool) -> Result<Backend, String> {
    let mut log = startup_log(executable, bundled, true)?;
    let _ = writeln!(
        log,
        "Starting Muteki (pid {}, bundled {bundled}, client_only {client_only})",
        std::process::id()
    );
    let state = state_directory(executable, bundled)?;
    let _ = writeln!(log, "State: {}", state.display());
    if bundled {
        use std::os::fd::AsRawFd;
        let diagnostics = startup_log(executable, bundled, false)?;
        if unsafe { libc::dup2(diagnostics.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
            return Err(format!(
                "Cannot capture native diagnostics: {}",
                std::io::Error::last_os_error()
            ));
        }
    }

    let web_dir = frontend_dir(executable, bundled)?;
    crate::scheme::set_frontend_dir(web_dir.clone());
    let origin = ui_origin()?;
    if origin == "muteki-app://workbench" && !web_dir.join("index.html").is_file() {
        return Err(format!(
            "Missing frontend build at {}. Run npm --prefix apps/frontend run build first.",
            web_dir.display()
        ));
    }

    std::fs::create_dir_all(&state).map_err(|error| error.to_string())?;
    crate::shell_env::init_from_cache(&state);

    if client_only {
        ctrlc::set_handler(|| {
            std::process::exit(0);
        })
        .map_err(|error| format!("Cannot register application shutdown: {error}"))?;
        return Ok(Backend(None));
    }

    if bundled && !workspace_package(executable) && std::env::var_os("MUTEKI_STATE_DIR").is_none() {
        crate::storage::prepare_legacy(&state)?;
    }

    let node_binary = resolve_node_binary();
    unsafe {
        if std::env::var_os("MUTEKI_NODE").is_none() {
            std::env::set_var("MUTEKI_NODE", &node_binary);
        }
        std::env::set_var("MUTEKI_DESKTOP_SHELL_DISCOVERY_PENDING", "1");
    }

    let control = CONTROL
        .get_or_init(|| {
            format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )
        })
        .clone();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("muteki-engine")
        .build()
        .map_err(|error| format!("Cannot create Muteki engine runtime: {error}"))?;

    let engine_config = muteki_server::engine::EngineConfig {
        state_dir: state.clone(),
        managed_desktop: true,
        desktop_control_token: Some(control.clone()),
        maintenance: MAINTENANCE.load(Ordering::SeqCst),
        ..Default::default()
    };

    let engine = runtime
        .block_on(muteki_server::engine::HeadlessEngine::boot(engine_config))
        .map_err(|error| format!("Cannot start embedded Muteki engine: {error}"))?;

    let embedded = Arc::new(EmbeddedEngine {
        runtime,
        engine,
        shutdown_called: AtomicBool::new(false),
    });
    ENGINE
        .set(Arc::clone(&embedded))
        .map_err(|_| "Services were already initialized")?;

    if unsafe { libc::atexit(stop_at_exit) } != 0 {
        return Err("Cannot register application exit cleanup".into());
    }
    let on_signal = Arc::clone(&embedded);
    ctrlc::set_handler(move || {
        on_signal.shutdown();
        std::process::exit(0);
    })
    .map_err(|error| format!("Cannot register application shutdown: {error}"))?;

    if !MAINTENANCE.load(Ordering::SeqCst) {
        let deadline = Instant::now() + Duration::from_secs(180);
        embedded.runtime.block_on(async {
            let client = embedded
                .engine
                .connect_in_process_pipe_async()
                .await
                .map_err(|error| format!("Cannot connect local readiness pipe: {error}"))?;
            let result: Result<(), String> = async {
                loop {
                    let req = muteki_channel::ChannelRequest::rpc(
                        http::Method::GET,
                        "/api/readiness",
                        http::HeaderMap::new(),
                        bytes::Bytes::new(),
                    );
                    let resp = client
                        .request(req)
                        .await
                        .map_err(|error| error.to_string())?;
                    let raw = resp.body.collect_bytes().await.map_err(|e| e.to_string())?;
                    let ready: serde_json::Value =
                        serde_json::from_slice(&raw).map_err(|error| error.to_string())?;
                    if ready["ready"] == true {
                        break Ok(());
                    }
                    if ready["initialization"]["state"] == "failed" {
                        break Err(format!(
                            "Service initialization failed: {}",
                            ready["initialization"]["error"]
                        ));
                    }
                    if Instant::now() >= deadline {
                        break Err("The Muteki service did not become ready within 180 seconds.".into());
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            .await;
            client.close().await;
            result
        })?;
    }

    let refresh_state = state.clone();
    let refresh_exe = executable.to_path_buf();
    let refresh_engine = Arc::clone(&embedded);
    let _ = std::thread::Builder::new()
        .name("muteki-shell-env".into())
        .spawn(move || {
            let outcome = crate::shell_env::refresh_blocking(Some(&refresh_state));
            if let Ok(mut log) = startup_log(&refresh_exe, bundled, false) {
                let _ = writeln!(
                    log,
                    "Shell environment discovery: source={}, discovered={}, changed={}",
                    outcome.source, outcome.discovered, outcome.changed
                );
            }
            if let Some(token) = CONTROL.get() {
                refresh_engine.runtime.block_on(async {
                    if let Ok(client) = refresh_engine.engine.connect_in_process_pipe_async().await {
                        let mut headers = http::HeaderMap::new();
                        headers.insert(
                            http::header::CONTENT_TYPE,
                            http::HeaderValue::from_static("application/json"),
                        );
                        if let Ok(val) = http::HeaderValue::from_str(token.as_str()) {
                            headers.insert("x-muteki-desktop-control", val);
                        }
                        let payload = crate::shell_env::export_payload().to_string();
                        let req = muteki_channel::ChannelRequest::rpc(
                            http::Method::POST,
                            "/api/desktop/shell-environment",
                            headers,
                            bytes::Bytes::from(payload),
                        );
                        let _ = tokio::time::timeout(Duration::from_secs(5), client.request(req)).await;
                        client.close().await;
                    }
                });
            }
        });

    let _ = ISOLATED.load(Ordering::SeqCst);
    Ok(Backend(Some(embedded)))
}

fn resolve_node_binary() -> PathBuf {
    if let Some(explicit) = std::env::var_os("MUTEKI_NODE")
        && !explicit.is_empty()
    {
        return PathBuf::from(explicit);
    }
    crate::shell_env::resolve_program(std::ffi::OsStr::new("node"))
}

fn frontend_dir(executable: &Path, bundled: bool) -> Result<PathBuf, String> {
    if bundled {
        Ok(executable
            .parent()
            .and_then(Path::parent)
            .ok_or("Cannot locate application resources")?
            .join("Resources/frontend"))
    } else {
        Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/frontend/dist"))
    }
}

fn startup_log(executable: &Path, bundled: bool, truncate: bool) -> Result<File, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let state = state_directory(executable, bundled)?;
    std::fs::create_dir_all(&state)
        .map_err(|error| format!("Cannot create {}: {error}", state.display()))?;
    let path = state.join("desktop-startup.log");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(truncate)
        .append(!truncate)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("Cannot open {}: {error}", path.display()))?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("Cannot protect {}: {error}", path.display()))?;
    Ok(file)
}

pub fn record_startup_error(executable: &Path, bundled: bool, error: &str) {
    if let Ok(mut log) = startup_log(executable, bundled, false) {
        let _ = writeln!(log, "Cannot start Muteki: {error}");
    }
}

pub fn workspace_package(executable: &Path) -> bool {
    let local =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../dist/Muteki.app/Contents/MacOS/Muteki");
    matches!(
        (executable.canonicalize(), local.canonicalize()),
        (Ok(actual), Ok(local)) if actual == local
    )
}

pub fn state_directory(executable: &Path, bundled: bool) -> Result<PathBuf, String> {
    if let Some(directory) = std::env::var_os("MUTEKI_STATE_DIR") {
        return std::path::absolute(directory).map_err(|error| error.to_string());
    }
    if bundled {
        if workspace_package(executable) {
            return PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../.state")
                .canonicalize()
                .map_err(|error| format!("Cannot locate migrated state: {error}"));
        }
        crate::storage::installed_root()
    } else {
        Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.state"))
    }
}

pub fn ui_origin() -> Result<String, String> {
    let Ok(origin) = std::env::var("MUTEKI_UI_ORIGIN") else {
        return Ok("muteki-app://workbench".into());
    };
    let trimmed = origin.trim();
    if trimmed.is_empty() || trimmed == "muteki-app://workbench" {
        return Ok("muteki-app://workbench".into());
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|error| format!("Invalid MUTEKI_UI_ORIGIN: {error}"))?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("MUTEKI_UI_ORIGIN must be muteki-app://workbench or a plain http://127.0.0.1:PORT origin.".into());
    }
    Ok(url.origin().ascii_serialization())
}
