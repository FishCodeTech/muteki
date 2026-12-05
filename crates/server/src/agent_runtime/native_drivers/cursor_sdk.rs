use super::super::{RuntimeError, catalog};
use super::{apply_env_pairs, supervised_command};
use agent::{
    AgentEvent, Attachment, Compaction, ContextFreshness, DeltaKind, FileChange, FileChangeKind,
    ItemContent, ItemStatus, McpRegistration, OptionSelection, PlanStep, PlanStepStatus,
    ProviderKind, ResumeCursor, SessionCommand, SessionHandle, ThreadItem, TokenUsage,
    ToolPresentation, TurnStatus,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smol::channel::Sender;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStderr, ChildStdin, ChildStdout},
    sync::{mpsc, oneshot},
};

const NODE_MIN_VERSION: (u64, u64) = (22, 13);
const NODE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const NODE_CACHE_TTL: Duration = Duration::from_secs(60);
const WORKER_PING_TIMEOUT: Duration = Duration::from_secs(15);
const WORKER_RPC_TIMEOUT: Duration = Duration::from_secs(120);
const WORKER_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct CursorSdkProbe {
    pub node_path: PathBuf,
    pub node_source: &'static str,
    pub node_version: String,
    pub worker_dir: PathBuf,
    pub sdk_version: String,
}

#[derive(Debug, Clone)]
struct WorkerEvent {
    event: String,
    payload: Value,
    turn_id: Option<String>,
}

struct PendingRpc {
    sender: oneshot::Sender<Result<Value, RuntimeError>>,
}

struct WorkerClient {
    pid: u32,
    write_tx: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<HashMap<u64, PendingRpc>>>,
    sessions: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<WorkerEvent>>>>,
    alive: Arc<std::sync::atomic::AtomicBool>,
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
    next_id: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WorkerKey {
    node_path: PathBuf,
    worker_dir: PathBuf,
    home_dir: Option<String>,
    backend_url: String,
    proxy_fingerprint: String,
}

fn node_cache() -> &'static Mutex<HashMap<PathBuf, (Option<String>, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Option<String>, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn worker_pool() -> &'static tokio::sync::Mutex<HashMap<WorkerKey, Arc<WorkerClient>>> {
    static POOL: OnceLock<tokio::sync::Mutex<HashMap<WorkerKey, Arc<WorkerClient>>>> =
        OnceLock::new();
    POOL.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

fn worker_spawn_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn error(code: &'static str, message: impl Into<String>) -> RuntimeError {
    RuntimeError::new(code, message)
}

fn retryable(code: &'static str, message: impl Into<String>) -> RuntimeError {
    RuntimeError::retryable(code, message)
}

fn is_valid_worker_dir(dir: &Path) -> bool {
    dir.join("src/worker.mjs").is_file()
        && dir.join("node_modules/@cursor/sdk/package.json").is_file()
}

pub fn resolve_worker_dir() -> Result<PathBuf, RuntimeError> {
    if let Some(explicit) = std::env::var_os("MUTEKI_CURSOR_SDK_WORKER_DIR") {
        let dir = PathBuf::from(&explicit);
        if !explicit.is_empty() && is_valid_worker_dir(&dir) {
            return Ok(dir);
        }
        return Err(error(
            "runtime.cursor_sdk_worker_missing",
            format!(
                "MUTEKI_CURSOR_SDK_WORKER_DIR ({}) 缺少 src/worker.mjs 或 @cursor/sdk 依赖",
                dir.display()
            ),
        ));
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(base) = exe.parent().and_then(Path::parent)
    {
        candidates.push(base.join("Resources/runtime/cursor-sdk-worker"));
        candidates.push(base.join("runtime/cursor-sdk-worker"));
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packages/cursor-sdk-worker"));

    for candidate in &candidates {
        if is_valid_worker_dir(candidate) {
            return Ok(std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.clone()));
        }
    }

    let searched = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(error(
        "runtime.cursor_sdk_worker_missing",
        format!(
            "未找到可用的 @cursor/sdk worker 运行时（已检查：{searched}）；请运行 npm --prefix packages/cursor-sdk-worker ci"
        ),
    ))
}

fn read_sdk_version(worker_dir: &Path) -> Result<String, RuntimeError> {
    let pkg_path = worker_dir.join("node_modules/@cursor/sdk/package.json");
    let raw = std::fs::read_to_string(&pkg_path).map_err(|e| {
        error(
            "runtime.cursor_sdk_worker_missing",
            format!("无法读取 {}: {e}", pkg_path.display()),
        )
    })?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
        error(
            "runtime.cursor_sdk_worker_missing",
            format!("无法解析 {}: {e}", pkg_path.display()),
        )
    })?;
    parsed["version"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| error("runtime.cursor_sdk_worker_missing", "@cursor/sdk package.json 缺少 version"))
}

fn parse_node_semver(raw: &str) -> Option<(u64, u64, u64, String)> {
    let token = raw.trim().trim_start_matches(['v', 'V']);
    let mut parts = token.split(['.', '-', '+']);
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().and_then(|p| p.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch, format!("{major}.{minor}.{patch}")))
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

async fn probe_node_version(path: &Path) -> Option<String> {
    if let Ok(cache) = node_cache().lock()
        && let Some((version, at)) = cache.get(path)
        && at.elapsed() < NODE_CACHE_TTL
    {
        return version.clone();
    }

    let version = async {
        let mut cmd = crate::host_process::binary_command(path).ok()?;
        let probe = cmd
            .arg("-v")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(NODE_PROBE_TIMEOUT, probe).await.ok()?.ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let (major, minor, _, normalized) = parse_node_semver(&stdout)?;
        ((major > NODE_MIN_VERSION.0)
            || (major == NODE_MIN_VERSION.0 && minor >= NODE_MIN_VERSION.1))
            .then_some(normalized)
    }
    .await;

    if let Ok(mut cache) = node_cache().lock() {
        cache.insert(path.to_path_buf(), (version.clone(), Instant::now()));
    }
    version
}

fn push_node_candidate(
    out: &mut Vec<(&'static str, PathBuf)>,
    source: &'static str,
    candidate: PathBuf,
) {
    if is_executable_file(&candidate)
        && !out.iter().any(|(_, existing)| existing == &candidate)
    {
        out.push((source, candidate));
    }
}

fn collect_sorted_subdirs(root: &Path, sub: &str, name: &str) -> Vec<PathBuf> {
    let mut dirs = std::fs::read_dir(root)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect::<Vec<_>>();
    dirs.sort();
    dirs.reverse();
    dirs.into_iter()
        .map(|d| if sub.is_empty() { d.join(name) } else { d.join(sub).join(name) })
        .collect()
}

fn node_candidates(explicit: Option<&Path>) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    if let Some(path) = explicit.filter(|p| !p.as_os_str().is_empty())
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "node" || n.starts_with("node."))
    {
        push_node_candidate(&mut out, "override", path.to_path_buf());
    }
    if let Some(env_node) = crate::shell_env::var("MUTEKI_NODE") {
        let p = PathBuf::from(env_node.trim());
        push_node_candidate(&mut out, "env", p);
    }
    let resolved = crate::host_process::node_path();
    if resolved.is_absolute() {
        push_node_candidate(&mut out, "host_process", resolved);
    }
    if let Some(path_os) = crate::shell_env::path_os() {
        for dir in std::env::split_paths(&path_os) {
            if dir.is_absolute() {
                push_node_candidate(&mut out, "path", dir.join("node"));
            }
        }
    }
    let home = crate::shell_env::var("HOME").map(PathBuf::from);
    if let Some(nvm_dir) = crate::shell_env::var("NVM_DIR")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".nvm")))
    {
        for p in collect_sorted_subdirs(&nvm_dir.join("versions/node"), "bin", "node") {
            push_node_candidate(&mut out, "nvm", p);
        }
    }
    if let Some(h) = &home {
        push_node_candidate(&mut out, "volta", h.join(".volta/bin/node"));
        for p in collect_sorted_subdirs(&h.join(".local/share/fnm/node-versions"), "installation/bin", "node") {
            push_node_candidate(&mut out, "fnm", p);
        }
        for p in collect_sorted_subdirs(&h.join(".local/share/mise/installs/node"), "bin", "node") {
            push_node_candidate(&mut out, "mise", p);
        }
        for p in collect_sorted_subdirs(&h.join(".local/share/cursor-agent/versions"), "", "node") {
            push_node_candidate(&mut out, "cursor-agent-node", p);
        }
    }
    for fixed in [
        "/opt/homebrew/bin/node",
        "/usr/local/bin/node",
        "/usr/bin/node",
    ] {
        push_node_candidate(&mut out, "known-good", PathBuf::from(fixed));
    }
    out
}

pub async fn resolve_node_for_cursor_sdk(
    explicit: Option<&Path>,
) -> Result<(PathBuf, &'static str, String), RuntimeError> {
    let candidates = node_candidates(explicit);
    let mut found_old = Vec::new();
    for (source, path) in candidates {
        if let Some(version) = probe_node_version(&path).await {
            return Ok((path, source, version));
        }
        found_old.push(path.display().to_string());
    }
    let detail = if found_old.is_empty() {
        "未检测到 Node.js（cursor.sdk 需要 Node >= 22.13）".to_owned()
    } else {
        format!(
            "未检测到满足 >= 22.13 要求的 Node.js（已检查：{}）",
            found_old.into_iter().take(4).collect::<Vec<_>>().join(", ")
        )
    };
    Err(error("runtime.node_incompatible", detail))
}

pub async fn probe_cursor_sdk(explicit: Option<&Path>) -> Result<CursorSdkProbe, RuntimeError> {
    let worker_dir = resolve_worker_dir()?;
    let sdk_version = read_sdk_version(&worker_dir)?;
    let (node_path, node_source, node_version) = resolve_node_for_cursor_sdk(explicit).await?;
    Ok(CursorSdkProbe {
        node_path,
        node_source,
        node_version,
        worker_dir,
        sdk_version,
    })
}

enum ScopedEnv {
    Present(String),
    Suppressed,
    Unset,
}

fn env_scoped(env: &[(String, String)], keys: &[&str]) -> ScopedEnv {
    for (k, v) in env.iter().rev() {
        if keys.iter().any(|candidate| candidate == k) {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return ScopedEnv::Suppressed;
            }
            return ScopedEnv::Present(trimmed.to_owned());
        }
    }
    ScopedEnv::Unset
}

fn env_lookup(env: &[(String, String)], keys: &[&str]) -> Option<String> {
    match env_scoped(env, keys) {
        ScopedEnv::Present(val) => Some(val),
        ScopedEnv::Suppressed | ScopedEnv::Unset => None,
    }
}

pub fn resolve_sdk_api_key(
    credential_id: &str,
    env: &[(String, String)],
    home_override: Option<&Path>,
) -> Option<String> {
    match env_scoped(env, &["CURSOR_API_KEY", "GROK_BUILD_API_KEY"]) {
        ScopedEnv::Present(key) => return Some(key),
        ScopedEnv::Suppressed => return None,
        ScopedEnv::Unset => {}
    }
    if credential_id.starts_with("account:") {
        return None;
    }
    if let Some(key) = crate::shell_env::var("CURSOR_API_KEY")
        .or_else(|| crate::shell_env::var("GROK_BUILD_API_KEY"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return Some(key);
    }
    read_sdk_auth_json_key(env, home_override)
}

pub fn read_sdk_auth_json_key(
    env: &[(String, String)],
    home_override: Option<&Path>,
) -> Option<String> {
    let base_home = home_override
        .map(Path::to_path_buf)
        .or_else(|| env_lookup(env, &["HOME"]).map(PathBuf::from))
        .or_else(|| crate::shell_env::var("HOME").map(PathBuf::from))?;
    let auth_path = base_home.join(".cursor/sdk/auth.json");
    let raw = std::fs::read_to_string(auth_path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    if let Some(expires_ms) = parsed["apiKeyExpiresAtMs"].as_u64() {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        if expires_ms <= now_ms {
            return None;
        }
    }
    parsed["apiKey"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn build_worker_env(
    request_env: &[(String, String)],
    home_override: Option<&Path>,
    backend_url: &str,
) -> (Vec<(String, String)>, String) {
    let mut map: HashMap<String, String> = crate::host_process::host_environment()
        .into_iter()
        .collect();
    for (k, v) in request_env {
        if matches!(
            k.as_str(),
            "CURSOR_API_KEY" | "GROK_BUILD_API_KEY" | "CURSOR_AUTH_TOKEN" | "GROK_BUILD_AUTH_TOKEN"
        ) {
            continue;
        }
        if crate::network_proxy::PROXY_ENV_KEYS.contains(&k.as_str()) && v.is_empty() {
            map.remove(k);
        } else {
            map.insert(k.clone(), v.clone());
        }
    }
    for secret_key in [
        "CURSOR_API_KEY",
        "GROK_BUILD_API_KEY",
        "CURSOR_AUTH_TOKEN",
        "GROK_BUILD_AUTH_TOKEN",
    ] {
        map.remove(secret_key);
    }
    if let Some(home) = home_override {
        let h = home.to_string_lossy().into_owned();
        map.insert("CURSOR_CONFIG_DIR".to_owned(), h.clone());
        map.insert("CURSOR_DATA_DIR".to_owned(), h);
    }
    if backend_url != "https://api2.cursor.sh" {
        map.insert("CURSOR_BACKEND_URL".to_owned(), backend_url.to_owned());
    }
    let has_http_proxy = ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"]
        .iter()
        .any(|k| {
            map.get(*k).is_some_and(|v| {
                let lower = v.trim().to_ascii_lowercase();
                lower.starts_with("http://") || lower.starts_with("https://")
            })
        });
    if has_http_proxy
        && !map
            .get("NODE_USE_ENV_PROXY")
            .is_some_and(|v| !v.trim().is_empty())
    {
        map.insert("NODE_USE_ENV_PROXY".to_owned(), "1".to_owned());
    }

    let mut digest = Sha256::new();
    let mut fp_keys = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "NODE_USE_ENV_PROXY",
        "MUTEKI_CURSOR_USE_HTTP1",
        "SSL_CERT_FILE",
        "NODE_EXTRA_CA_CERTS",
        "CURSOR_CONFIG_DIR",
        "CURSOR_DATA_DIR",
        "XDG_CONFIG_HOME",
        "HOME",
        "CURSOR_BACKEND_URL",
    ];
    fp_keys.sort();
    for key in fp_keys {
        if let Some(val) = map.get(key) {
            digest.update(key.as_bytes());
            digest.update(b"=");
            digest.update(val.as_bytes());
            digest.update(b"\0");
        }
    }
    let fingerprint = format!("{:x}", digest.finalize());
    let mut pairs: Vec<(String, String)> = map.into_iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    (pairs, fingerprint)
}

impl WorkerClient {
    async fn spawn(
        node_path: &Path,
        worker_dir: &Path,
        env_pairs: Vec<(String, String)>,
    ) -> Result<Arc<Self>, RuntimeError> {
        let entry = worker_dir.join("src/worker.mjs");
        let mut cmd = supervised_command(node_path);
        cmd.arg(&entry)
            .current_dir(worker_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd.env_remove("CURSOR_API_KEY");
        cmd.env_remove("GROK_BUILD_API_KEY");
        cmd.env_remove("CURSOR_AUTH_TOKEN");
        cmd.env_remove("GROK_BUILD_AUTH_TOKEN");
        apply_env_pairs(&mut cmd, &env_pairs);

        let mut child = cmd.spawn().map_err(|e| {
            error(
                "runtime.start_failed",
                format!("启动 @cursor/sdk worker 失败：{e}"),
            )
        })?;
        let pid = child.id().unwrap_or(0);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| error("runtime.start_failed", "worker stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| error("runtime.start_failed", "worker stdout unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| error("runtime.start_failed", "worker stderr unavailable"))?;

        let (write_tx, write_rx) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let sessions = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let child_slot = Arc::new(tokio::sync::Mutex::new(Some(child)));

        let client = Arc::new(Self {
            pid,
            write_tx,
            pending,
            sessions,
            alive,
            child: child_slot,
            next_id: std::sync::atomic::AtomicU64::new(1),
        });

        tokio::spawn(Self::writer_loop(stdin, write_rx));
        tokio::spawn(Self::stderr_loop(stderr));
        tokio::spawn(Self::reader_loop(client.clone(), stdout));

        if let Err(err) = client.call("ping", json!({}), WORKER_PING_TIMEOUT).await {
            client.force_kill().await;
            return Err(err);
        }

        Ok(client)
    }

    async fn writer_loop(mut stdin: ChildStdin, mut rx: mpsc::UnboundedReceiver<String>) {
        while let Some(line) = rx.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdin.flush().await.is_err() {
                break;
            }
        }
        let _ = stdin.shutdown().await;
    }

    async fn stderr_loop(stderr: ChildStderr) {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                tracing::debug!(target: "muteki::cursor_sdk_worker", "{line}");
            }
        }
    }

    async fn reader_loop(client: Arc<Self>, stdout: ChildStdout) {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                tracing::warn!(target: "muteki::cursor_sdk_worker", "ignoring non-JSON worker frame");
                continue;
            };
            match frame["type"].as_str() {
                Some("response") => {
                    if let Some(id) = frame["id"].as_u64()
                        && let Some(waiter) = client.pending.lock().unwrap().remove(&id)
                    {
                        let res = if frame["ok"] == true {
                            Ok(frame["result"].clone())
                        } else {
                            Err(parse_worker_error(&frame["error"]))
                        };
                        let _ = waiter.sender.send(res);
                    }
                }
                Some("event") => {
                    if let Some(sid) = frame["sessionId"].as_str()
                        && let Some(tx) = client.sessions.lock().unwrap().get(sid).cloned()
                    {
                        let event_name = frame["event"].as_str().unwrap_or("").to_owned();
                        let turn_id = frame["turnId"].as_str().map(str::to_owned);
                        let _ = tx.send(WorkerEvent {
                            event: event_name,
                            payload: frame["payload"].clone(),
                            turn_id,
                        });
                    }
                }
                _ => {}
            }
        }

        client.alive.store(false, std::sync::atomic::Ordering::SeqCst);
        {
            let mut pool = worker_pool().lock().await;
            pool.retain(|_, candidate| !Arc::ptr_eq(candidate, &client));
        }
        let waiters: Vec<_> = client.pending.lock().unwrap().drain().collect();
        for (_, waiter) in waiters {
            let _ = waiter.sender.send(Err(retryable(
                "runtime.worker_exited",
                "Cursor SDK worker 进程意外退出",
            )));
        }
        let subscribers: Vec<_> = client.sessions.lock().unwrap().drain().collect();
        for (_, tx) in subscribers {
            let _ = tx.send(WorkerEvent {
                event: "workerExited".to_owned(),
                payload: json!({"reason": "Cursor SDK worker 进程已退出"}),
                turn_id: None,
            });
        }
        if let Some(mut child) = client.child.lock().await.take() {
            let _ = child.wait().await;
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RuntimeError> {
        if !self.is_alive() {
            return Err(retryable("runtime.worker_exited", "Cursor SDK worker 未运行"));
        }
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap()
            .insert(id, PendingRpc { sender: tx });
        let frame = json!({ "id": id, "method": method, "params": params });
        let line = format!("{frame}\n");
        if self.write_tx.send(line).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(retryable("runtime.worker_exited", "无法向 Cursor SDK worker 写入指令"));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                self.pending.lock().unwrap().remove(&id);
                Err(retryable("runtime.worker_exited", "Cursor SDK worker 未响应请求"))
            }
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(retryable(
                    "runtime.timeout",
                    format!("Cursor SDK worker 调用 {method} 超时（{}s）", timeout.as_secs()),
                ))
            }
        }
    }

    fn register_session(&self, session_id: &str, tx: mpsc::UnboundedSender<WorkerEvent>) {
        self.sessions
            .lock()
            .unwrap()
            .insert(session_id.to_owned(), tx);
    }

    fn unregister_session(&self, session_id: &str) {
        self.sessions.lock().unwrap().remove(session_id);
    }

    async fn shutdown(&self) {
        let _ = self.call("shutdown", json!({}), WORKER_SHUTDOWN_GRACE).await;
        self.force_kill().await;
    }

    async fn force_kill(&self) {
        self.alive.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

fn parse_worker_error(raw: &Value) -> RuntimeError {
    let message = raw["message"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Cursor SDK 调用失败")
        .to_owned();
    let raw_code = raw["code"].as_str().unwrap_or("");
    let status = raw["status"].as_u64();
    let is_retryable = raw["isRetryable"].as_bool() == Some(true);
    let code = if raw_code == "unauthenticated" || status == Some(401) {
        "runtime.unauthenticated"
    } else if raw_code == "agent_not_found" {
        "runtime.session_missing"
    } else if raw_code == "agent_busy" {
        "runtime.busy"
    } else if raw_code == "configuration_error" {
        "runtime.configuration_invalid"
    } else if raw_code == "unsupported_method" {
        "capability.unsupported"
    } else if status == Some(429) || raw_code.to_ascii_lowercase().contains("limit") {
        "runtime.rate_limited"
    } else if is_retryable || raw["name"].as_str() == Some("NetworkError") {
        "runtime.network_error"
    } else {
        "runtime.provider_error"
    };
    if is_retryable {
        RuntimeError::retryable(code, message)
    } else {
        RuntimeError::new(code, message)
    }
}

async fn acquire_worker(
    node_path: &Path,
    worker_dir: &Path,
    env_pairs: Vec<(String, String)>,
    home_dir: Option<String>,
    backend_url: String,
    proxy_fingerprint: String,
) -> Result<Arc<WorkerClient>, RuntimeError> {
    let key = WorkerKey {
        node_path: node_path.to_path_buf(),
        worker_dir: worker_dir.to_path_buf(),
        home_dir,
        backend_url,
        proxy_fingerprint,
    };
    let _spawn_guard = worker_spawn_lock().lock().await;
    {
        let mut pool = worker_pool().lock().await;
        if let Some(existing) = pool.get(&key) {
            if existing.is_alive() {
                return Ok(existing.clone());
            }
            pool.remove(&key);
        }
    }
    let spawned = WorkerClient::spawn(node_path, worker_dir, env_pairs).await?;
    worker_pool().lock().await.insert(key, spawned.clone());
    Ok(spawned)
}

pub async fn shutdown_cursor_sdk_workers() {
    let drained: Vec<Arc<WorkerClient>> = {
        let mut pool = worker_pool().lock().await;
        pool.drain().map(|(_, client)| client).collect()
    };
    for client in drained {
        client.shutdown().await;
    }
}

fn map_sdk_parameter_id(id: &str) -> &str {
    match id {
        "contextWindow" => "context",
        "fastMode" => "fast",
        other => other,
    }
}

fn sdk_model_json(
    raw_model: Option<&str>,
    selections: &[OptionSelection],
    catalog_models: &[catalog::CursorCatalogModel],
) -> Value {
    let Some(base_id) = raw_model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Value::Null;
    };
    let mut params = Vec::new();
    for sel in selections {
        let Some(raw_key) = sel.id.strip_prefix("acp:cfg:") else {
            continue;
        };
        let sdk_id = map_sdk_parameter_id(raw_key);
        let value = match &sel.value {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        if !params
            .iter()
            .any(|existing: &(String, String)| existing.0 == sdk_id)
        {
            params.push((sdk_id.to_owned(), value));
        }
    }
    let matched = catalog_models
        .iter()
        .find(|m| m.id == base_id || m.aliases.iter().any(|a| a == base_id));
    let resolved_id = if base_id == "auto" {
        "default".to_owned()
    } else {
        matched.map_or_else(|| base_id.to_owned(), |m| m.id.clone())
    };
    let max_mode = matched.is_some_and(|m| {
        if params.is_empty() {
            return false;
        }
        let matching_variants: Vec<_> = m
            .variants
            .iter()
            .filter(|v| {
                params.iter().all(|(pid, pval)| {
                    v.params
                        .iter()
                        .any(|vp| vp.id.trim() == pid.trim() && vp.value.trim() == pval.trim())
                })
            })
            .collect();
        !matching_variants.is_empty() && matching_variants.iter().all(|v| v.is_max_mode)
    });
    let json_params: Vec<Value> = params
        .into_iter()
        .map(|(id, value)| json!({ "id": id, "value": value }))
        .collect();
    json!({
        "id": resolved_id,
        "params": json_params,
        "maxMode": max_mode,
    })
}

fn mcp_servers_json(mcp_servers: &[McpRegistration]) -> Value {
    let mut map = serde_json::Map::new();
    for reg in mcp_servers {
        map.insert(
            reg.name.clone(),
            json!({
                "type": "http",
                "url": reg.url,
                "headers": {
                    "Authorization": format!("Bearer {}", reg.bearer_token),
                },
            }),
        );
    }
    Value::Object(map)
}

#[derive(Debug, Clone)]
enum OpenToolKind {
    Shell { command: String, output: String },
    FileChange { path: String, change_kind: FileChangeKind },
    Subagent { agent_type: String, description: String, model: Option<String> },
    ToolCall { name: String, input: Value, presentation: Option<ToolPresentation> },
}

#[derive(Debug, Clone)]
struct OpenTool {
    parent_item_id: Option<String>,
    kind: OpenToolKind,
}

struct TurnTracker {
    turn_id: String,
    is_compact: bool,
    summary_text: String,
    assistant_seq: u64,
    assistant_item_id: Option<String>,
    assistant_text: String,
    reasoning_seq: u64,
    reasoning_item_id: Option<String>,
    reasoning_text: String,
    open_tools: HashMap<String, OpenTool>,
    latest_usage: Option<TokenUsage>,
    delivery_id: Option<u64>,
    turn_accepted_sent: bool,
}

impl TurnTracker {
    fn new(turn_id: String, is_compact: bool, delivery_id: Option<u64>) -> Self {
        Self {
            turn_id,
            is_compact,
            summary_text: String::new(),
            assistant_seq: 0,
            assistant_item_id: None,
            assistant_text: String::new(),
            reasoning_seq: 0,
            reasoning_item_id: None,
            reasoning_text: String::new(),
            open_tools: HashMap::new(),
            latest_usage: None,
            delivery_id,
            turn_accepted_sent: false,
        }
    }
}

fn emit(tx: &Sender<AgentEvent>, event: AgentEvent) {
    let _ = tx.try_send(event);
}

async fn emit_async(tx: &Sender<AgentEvent>, event: AgentEvent) {
    let _ = tx.send(event).await;
}

async fn close_reasoning(tx: &Sender<AgentEvent>, tracker: &mut TurnTracker) {
    if let Some(id) = tracker.reasoning_item_id.take() {
        let text = std::mem::take(&mut tracker.reasoning_text);
        emit_async(
            tx,
            AgentEvent::ItemCompleted(ThreadItem {
                id,
                parent_item_id: None,
                content: ItemContent::Reasoning { text },
            }),
        )
        .await;
    }
}

async fn close_assistant(tx: &Sender<AgentEvent>, tracker: &mut TurnTracker) {
    if let Some(id) = tracker.assistant_item_id.take() {
        let text = std::mem::take(&mut tracker.assistant_text);
        emit_async(
            tx,
            AgentEvent::ItemCompleted(ThreadItem {
                id,
                parent_item_id: None,
                content: ItemContent::AssistantMessage { text },
            }),
        )
        .await;
    }
}

async fn close_all_open_tools(tx: &Sender<AgentEvent>, tracker: &mut TurnTracker, status: ItemStatus) {
    let mut keys: Vec<String> = tracker.open_tools.keys().cloned().collect();
    keys.sort_by_key(|k| {
        let is_child = tracker.open_tools.get(k).is_some_and(|t| t.parent_item_id.is_some());
        if is_child { 0 } else { 1 }
    });
    for call_id in keys {
        if let Some(open) = tracker.open_tools.remove(&call_id) {
            let content = match open.kind {
                OpenToolKind::Shell { command, output } => ItemContent::CommandExecution {
                    command,
                    output,
                    exit_code: None,
                    status,
                },
                OpenToolKind::FileChange { path, change_kind } => ItemContent::FileChange {
                    changes: vec![FileChange {
                        path,
                        kind: change_kind,
                        diff: None,
                    }],
                    status,
                },
                OpenToolKind::Subagent {
                    agent_type,
                    description,
                    model,
                } => ItemContent::Subagent {
                    agent_type,
                    description,
                    status,
                    summary: None,
                    model,
                    effort: None,
                },
                OpenToolKind::ToolCall {
                    name,
                    input,
                    presentation,
                } => ItemContent::ToolCall {
                    presentation,
                    image_reads: Vec::new(),
                    name,
                    input,
                    output: None,
                    status,
                },
            };
            emit_async(
                tx,
                AgentEvent::ItemCompleted(ThreadItem {
                    id: call_id,
                    parent_item_id: open.parent_item_id,
                    content,
                }),
            )
            .await;
        }
    }
}

fn tool_name_from_sdk(tc: &Value) -> String {
    if tc["type"].as_str() == Some("mcp") {
        let provider = tc["args"]["providerIdentifier"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("mcp");
        let tool = tc["args"]["toolName"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        return format!("mcp__{provider}__{tool}");
    }
    tc["type"].as_str().unwrap_or("other").to_owned()
}

fn tool_presentation_from_sdk(tc: &Value) -> ToolPresentation {
    let kind_str = tc["type"].as_str().unwrap_or("other");
    let (kind, title) = match kind_str {
        "read" => (
            "read",
            tc["args"]["path"].as_str().unwrap_or("Read").to_owned(),
        ),
        "grep" => (
            "search",
            tc["args"]["pattern"].as_str().unwrap_or("Grep").to_owned(),
        ),
        "glob" => (
            "search",
            tc["args"]["globPattern"].as_str().unwrap_or("Glob").to_owned(),
        ),
        "ls" => (
            "search",
            tc["args"]["path"].as_str().unwrap_or("List").to_owned(),
        ),
        "semSearch" => (
            "search",
            tc["args"]["query"].as_str().unwrap_or("Search").to_owned(),
        ),
        "readLints" => ("diagnostics", "Read lints".to_owned()),
        "webFetch" | "webSearch" => (
            "web",
            tc["args"]["url"]
                .as_str()
                .or_else(|| tc["args"]["query"].as_str())
                .unwrap_or(kind_str)
                .to_owned(),
        ),
        "mcp" => ("mcp", tool_name_from_sdk(tc)),
        "updateTodos" => ("todo", "Update todos".to_owned()),
        "createPlan" => ("plan", "Create plan".to_owned()),
        other => ("other", other.to_owned()),
    };
    ToolPresentation {
        kind: kind.to_owned(),
        title,
        output_unavailable: false,
        locations: Vec::new(),
    }
}

fn tool_output_text(tc: &Value, streamed: Option<&str>) -> Option<String> {
    let result = tc.get("result")?;
    let status = result["status"].as_str()?;
    if status == "error" {
        let msg = result["error"]["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| serde_json::to_string_pretty(&result["error"]).unwrap_or_default());
        return (!msg.is_empty()).then_some(msg);
    }
    let val = &result["value"];
    match tc["type"].as_str() {
        Some("shell") => {
            let stdout = val["stdout"].as_str().unwrap_or("");
            let stderr = val["stderr"].as_str().unwrap_or("");
            let combined = match (stdout.is_empty(), stderr.is_empty()) {
                (false, false) => format!("{stdout}\n{stderr}"),
                (false, true) => stdout.to_owned(),
                (true, false) => stderr.to_owned(),
                (true, true) => streamed.unwrap_or("").to_owned(),
            };
            Some(combined)
        }
        Some("mcp") => {
            let text = val["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["text"]["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        }
        Some("read") => val["content"].as_str().map(str::to_owned),
        Some("semSearch") => val["results"].as_str().map(str::to_owned),
        _ => serde_json::to_string_pretty(val).ok(),
    }
}

fn tool_failed(tc: &Value) -> bool {
    let result = &tc["result"];
    if result["status"].as_str() == Some("error") {
        return true;
    }
    if result["status"].as_str() != Some("success") {
        return false;
    }
    match tc["type"].as_str() {
        Some("shell") => result["value"]["exitCode"].as_i64().is_some_and(|c| c != 0),
        Some("mcp") => result["value"]["isError"].as_bool() == Some(true),
        _ => false,
    }
}

fn build_thread_item(
    call_id: &str,
    parent_item_id: Option<String>,
    tc: &Value,
    streamed_output: Option<&str>,
    completed: bool,
) -> (ThreadItem, OpenTool) {
    let tc_type = tc["type"].as_str().unwrap_or("other");
    let status = if !completed {
        ItemStatus::InProgress
    } else if tool_failed(tc) {
        ItemStatus::Failed
    } else {
        ItemStatus::Completed
    };

    match tc_type {
        "shell" => {
            let command = tc["args"]["command"].as_str().unwrap_or("").to_owned();
            let output = if completed {
                tool_output_text(tc, streamed_output).unwrap_or_default()
            } else {
                streamed_output.unwrap_or("").to_owned()
            };
            let exit_code = completed
                .then(|| tc["result"]["value"]["exitCode"].as_i64().and_then(|v| i32::try_from(v).ok()))
                .flatten();
            let open = OpenTool {
                parent_item_id: parent_item_id.clone(),
                kind: OpenToolKind::Shell {
                    command: command.clone(),
                    output: output.clone(),
                },
            };
            let item = ThreadItem {
                id: call_id.to_owned(),
                parent_item_id,
                content: ItemContent::CommandExecution {
                    command,
                    output,
                    exit_code,
                    status,
                },
            };
            (item, open)
        }
        "edit" | "write" | "delete" => {
            let path = tc["args"]["path"].as_str().unwrap_or("").to_owned();
            let change_kind = match tc_type {
                "write" => FileChangeKind::Create,
                "delete" => FileChangeKind::Delete,
                _ => FileChangeKind::Modify,
            };
            let diff = completed
                .then(|| tc["result"]["value"]["diffString"].as_str().map(str::to_owned))
                .flatten();
            let open = OpenTool {
                parent_item_id: parent_item_id.clone(),
                kind: OpenToolKind::FileChange {
                    path: path.clone(),
                    change_kind,
                },
            };
            let item = ThreadItem {
                id: call_id.to_owned(),
                parent_item_id,
                content: ItemContent::FileChange {
                    changes: vec![FileChange {
                        path,
                        kind: change_kind,
                        diff,
                    }],
                    status,
                },
            };
            (item, open)
        }
        "task" => {
            let agent_type = tc["args"]["subagentType"]["name"]
                .as_str()
                .or_else(|| tc["args"]["subagentType"]["kind"].as_str())
                .unwrap_or("subagent")
                .to_owned();
            let description = tc["args"]["description"].as_str().unwrap_or("").to_owned();
            let model = tc["args"]["model"].as_str().map(str::to_owned);
            let summary = completed.then(|| {
                tc["result"]["value"]["resultSuffix"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| tool_output_text(tc, None))
            }).flatten();
            let open = OpenTool {
                parent_item_id: parent_item_id.clone(),
                kind: OpenToolKind::Subagent {
                    agent_type: agent_type.clone(),
                    description: description.clone(),
                    model: model.clone(),
                },
            };
            let item = ThreadItem {
                id: call_id.to_owned(),
                parent_item_id,
                content: ItemContent::Subagent {
                    agent_type,
                    description,
                    status,
                    summary,
                    model,
                    effort: None,
                },
            };
            (item, open)
        }
        _ => {
            let name = tool_name_from_sdk(tc);
            let input = tc["args"].clone();
            let presentation = Some(tool_presentation_from_sdk(tc));
            let output = if completed {
                tool_output_text(tc, None)
            } else {
                None
            };
            let open = OpenTool {
                parent_item_id: parent_item_id.clone(),
                kind: OpenToolKind::ToolCall {
                    name: name.clone(),
                    input: input.clone(),
                    presentation: presentation.clone(),
                },
            };
            let item = ThreadItem {
                id: call_id.to_owned(),
                parent_item_id,
                content: ItemContent::ToolCall {
                    presentation,
                    image_reads: Vec::new(),
                    name,
                    input,
                    output,
                    status,
                },
            };
            (item, open)
        }
    }
}

fn parse_todo_steps(tc: &Value) -> Vec<PlanStep> {
    let raw_todos = tc["result"]["value"]["todos"]
        .as_array()
        .or_else(|| tc["args"]["todos"].as_array());
    raw_todos
        .into_iter()
        .flatten()
        .filter_map(|todo| {
            let content = todo["content"].as_str()?.trim();
            if content.is_empty() {
                return None;
            }
            let status = match todo["status"].as_str() {
                Some("cancelled") => return None,
                Some("inProgress") => PlanStepStatus::InProgress,
                Some("completed") => PlanStepStatus::Completed,
                _ => PlanStepStatus::Pending,
            };
            Some(PlanStep {
                step: content.to_owned(),
                status,
            })
        })
        .collect()
}

fn usage_from_sdk(raw: &Value, duration_ms: Option<u64>) -> Option<TokenUsage> {
    if !raw.is_object() {
        return None;
    }
    let input = raw["inputTokens"].as_u64();
    let output = raw["outputTokens"].as_u64();
    let cache_read = raw["cacheReadTokens"].as_u64();
    let cache_write = raw["cacheWriteTokens"].as_u64();
    let reasoning = raw["reasoningTokens"].as_u64();
    let total = raw["totalTokens"].as_u64().or_else(|| match (input, output) {
        (None, None) => None,
        (i, o) => Some(i.unwrap_or(0).saturating_add(o.unwrap_or(0))),
    });
    Some(TokenUsage {
        freshness: ContextFreshness::Current,
        turn_processed_tokens: total,
        input_tokens: input,
        cached_input_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens: reasoning,
        output_tokens: output,
        used_tokens: None,
        context_window: None,
        total_processed_tokens: None,
        cost_usd: None,
        duration_ms,
    })
}

async fn apply_delta(
    tx: &Sender<AgentEvent>,
    tracker: &mut TurnTracker,
    update: &Value,
    parent_item_id: Option<String>,
) {
    match update["type"].as_str().unwrap_or("") {
        "thinking-delta" => {
            if let Some(delta) = update["text"].as_str()
                && !delta.is_empty()
            {
                if parent_item_id.is_none() {
                    if tracker.reasoning_item_id.is_none() {
                        tracker.reasoning_seq += 1;
                        let id = format!("{}:reasoning:{}", tracker.turn_id, tracker.reasoning_seq);
                        tracker.reasoning_item_id = Some(id.clone());
                        tracker.reasoning_text.clear();
                        emit_async(
                            tx,
                            AgentEvent::ItemStarted(ThreadItem {
                                id: id.clone(),
                                parent_item_id: None,
                                content: ItemContent::Reasoning { text: String::new() },
                            }),
                        )
                        .await;
                    }
                    tracker.reasoning_text.push_str(delta);
                    if let Some(id) = &tracker.reasoning_item_id {
                        emit_async(
                            tx,
                            AgentEvent::Delta {
                                item_id: id.clone(),
                                kind: DeltaKind::ReasoningText,
                                text: delta.to_owned(),
                            },
                        )
                        .await;
                    }
                }
            }
        }
        "thinking-completed" => {
            if parent_item_id.is_none() {
                close_reasoning(tx, tracker).await;
            }
        }
        "text-delta" => {
            if let Some(delta) = update["text"].as_str()
                && !delta.is_empty()
                && parent_item_id.is_none()
            {
                close_reasoning(tx, tracker).await;
                if tracker.assistant_item_id.is_none() {
                    tracker.assistant_seq += 1;
                    let id = format!("{}:assistant:{}", tracker.turn_id, tracker.assistant_seq);
                    tracker.assistant_item_id = Some(id.clone());
                    tracker.assistant_text.clear();
                    emit_async(
                        tx,
                        AgentEvent::ItemStarted(ThreadItem {
                            id: id.clone(),
                            parent_item_id: None,
                            content: ItemContent::AssistantMessage { text: String::new() },
                        }),
                    )
                    .await;
                }
                tracker.assistant_text.push_str(delta);
                if let Some(id) = &tracker.assistant_item_id {
                    emit_async(
                        tx,
                        AgentEvent::Delta {
                            item_id: id.clone(),
                            kind: DeltaKind::AssistantText,
                            text: delta.to_owned(),
                        },
                    )
                    .await;
                }
            }
        }
        "tool-call-started" => {
            if parent_item_id.is_none() {
                close_reasoning(tx, tracker).await;
                close_assistant(tx, tracker).await;
            }
            if let Some(call_id) = update["callId"].as_str() {
                let id = match &parent_item_id {
                    Some(parent) => format!("{parent}:{call_id}"),
                    None => call_id.to_owned(),
                };
                let (item, open) = build_thread_item(&id, parent_item_id, &update["toolCall"], None, false);
                let already = tracker.open_tools.contains_key(&id);
                tracker.open_tools.insert(id, open);
                emit_async(
                    tx,
                    if already {
                        AgentEvent::ItemUpdated(item)
                    } else {
                        AgentEvent::ItemStarted(item)
                    },
                )
                .await;
            }
        }
        "partial-tool-call" => {
            if let Some(call_id) = update["callId"].as_str() {
                let id = match &parent_item_id {
                    Some(parent) => format!("{parent}:{call_id}"),
                    None => call_id.to_owned(),
                };
                let streamed = match tracker.open_tools.get(&id) {
                    Some(OpenTool {
                        kind: OpenToolKind::Shell { output, .. },
                        ..
                    }) => Some(output.clone()),
                    _ => None,
                };
                let (item, open) = build_thread_item(
                    &id,
                    parent_item_id,
                    &update["toolCall"],
                    streamed.as_deref(),
                    false,
                );
                let already = tracker.open_tools.contains_key(&id);
                tracker.open_tools.insert(id, open);
                emit_async(
                    tx,
                    if already {
                        AgentEvent::ItemUpdated(item)
                    } else {
                        AgentEvent::ItemStarted(item)
                    },
                )
                .await;
                if update["toolCall"]["type"].as_str() == Some("updateTodos") {
                    let steps = parse_todo_steps(&update["toolCall"]);
                    if !steps.is_empty() {
                        emit_async(
                            tx,
                            AgentEvent::PlanUpdated {
                                turn_id: Some(tracker.turn_id.clone()),
                                explanation: None,
                                steps,
                            },
                        )
                        .await;
                    }
                }
            }
        }
        "shell-tool-call-delta" => {
            if let (Some(call_id), Some(content)) =
                (update["callId"].as_str(), update["content"].as_str())
                && !content.is_empty()
            {
                let id = match &parent_item_id {
                    Some(parent) => format!("{parent}:{call_id}"),
                    None => call_id.to_owned(),
                };
                if let Some(OpenTool {
                    kind: OpenToolKind::Shell { output, .. },
                    ..
                }) = tracker.open_tools.get_mut(&id)
                {
                    output.push_str(content);
                }
                emit_async(
                    tx,
                    AgentEvent::Delta {
                        item_id: id,
                        kind: DeltaKind::CommandOutput,
                        text: content.to_owned(),
                    },
                )
                .await;
            }
        }
        "tool-call-delta" => {
            if let (Some(call_id), Some(task_update)) =
                (update["callId"].as_str(), update.get("taskUpdate"))
            {
                Box::pin(apply_delta(tx, tracker, task_update, Some(call_id.to_owned()))).await;
            }
        }
        "tool-call-completed" => {
            if let Some(call_id) = update["callId"].as_str() {
                let id = match &parent_item_id {
                    Some(parent) => format!("{parent}:{call_id}"),
                    None => call_id.to_owned(),
                };
                if update["toolCall"]["type"].as_str() == Some("task") {
                    let nested_ids: Vec<String> = tracker
                        .open_tools
                        .iter()
                        .filter(|(_, tool)| tool.parent_item_id.as_deref() == Some(call_id))
                        .map(|(nested_id, _)| nested_id.clone())
                        .collect();
                    for nested_id in nested_ids {
                        if let Some(open) = tracker.open_tools.remove(&nested_id) {
                            let content = match open.kind {
                                OpenToolKind::Shell { command, output } => ItemContent::CommandExecution {
                                    command,
                                    output,
                                    exit_code: None,
                                    status: ItemStatus::Completed,
                                },
                                OpenToolKind::FileChange { path, change_kind } => {
                                    ItemContent::FileChange {
                                        changes: vec![FileChange {
                                            path,
                                            kind: change_kind,
                                            diff: None,
                                        }],
                                        status: ItemStatus::Completed,
                                    }
                                }
                                OpenToolKind::Subagent {
                                    agent_type,
                                    description,
                                    model,
                                } => ItemContent::Subagent {
                                    agent_type,
                                    description,
                                    status: ItemStatus::Completed,
                                    summary: None,
                                    model,
                                    effort: None,
                                },
                                OpenToolKind::ToolCall {
                                    name,
                                    input,
                                    presentation,
                                } => ItemContent::ToolCall {
                                    presentation,
                                    image_reads: Vec::new(),
                                    name,
                                    input,
                                    output: None,
                                    status: ItemStatus::Completed,
                                },
                            };
                            emit_async(
                                tx,
                                AgentEvent::ItemCompleted(ThreadItem {
                                    id: nested_id,
                                    parent_item_id: open.parent_item_id,
                                    content,
                                }),
                            )
                            .await;
                        }
                    }
                }
                let streamed = match tracker.open_tools.remove(&id) {
                    Some(OpenTool {
                        kind: OpenToolKind::Shell { output, .. },
                        ..
                    }) => Some(output),
                    _ => None,
                };
                let (item, _) = build_thread_item(
                    &id,
                    parent_item_id,
                    &update["toolCall"],
                    streamed.as_deref(),
                    true,
                );
                emit_async(tx, AgentEvent::ItemCompleted(item)).await;
                if update["toolCall"]["type"].as_str() == Some("updateTodos") {
                    let steps = parse_todo_steps(&update["toolCall"]);
                    emit_async(
                        tx,
                        AgentEvent::PlanUpdated {
                            turn_id: Some(tracker.turn_id.clone()),
                            explanation: None,
                            steps,
                        },
                    )
                    .await;
                }
            }
        }
        "model-call-completed" | "turn-ended" => {
            if let Some(usage) = usage_from_sdk(&update["usage"], None) {
                tracker.latest_usage = Some(usage);
                emit_async(tx, AgentEvent::TokenUsage(usage)).await;
            }
        }
        "summary-started" => {
            if tracker.is_compact {
                emit_async(
                    tx,
                    AgentEvent::ContextCompacted(Compaction {
                        in_progress: true,
                        trigger: Some("manual".into()),
                        ..Default::default()
                    }),
                )
                .await;
            }
        }
        "summary" => {
            if let Some(summary) = update["summary"].as_str() {
                tracker.summary_text = summary.to_owned();
            }
        }
        "summary-completed" => {
            if tracker.is_compact {
                let failed = update["failed"].as_bool() == Some(true);
                let summary = (!tracker.summary_text.is_empty())
                    .then(|| std::mem::take(&mut tracker.summary_text));
                emit_async(
                    tx,
                    AgentEvent::ContextCompacted(Compaction {
                        in_progress: false,
                        status: Some(if failed { "failed" } else { "completed" }.into()),
                        trigger: Some("manual".into()),
                        summary,
                        ..Default::default()
                    }),
                )
                .await;
            }
        }
        _ => {}
    }
}

fn prepare_sdk_images(attachments: &[Attachment]) -> Result<Vec<Value>, RuntimeError> {
    let mut images = Vec::new();
    for attachment in attachments {
        if attachment.workspace_file().is_some() {
            return Err(error(
                "conversation.attachment_unsupported",
                "cursor.sdk 仅支持图片附件的原生独立传递，暂不支持普通文件附件（可将文件放入工作区由 Agent 读取）",
            ));
        }
        if attachment.data_base64.trim().is_empty() || attachment.media_type.trim().is_empty() {
            return Err(error(
                "conversation.attachment_invalid",
                "图片附件缺少有效数据或 MIME 类型",
            ));
        }
        images.push(json!({
            "data": attachment.data_base64,
            "mimeType": attachment.media_type,
        }));
    }
    Ok(images)
}

#[allow(clippy::too_many_arguments)]
pub async fn start_cursor_sdk(
    thread_id: &str,
    cwd: &Path,
    model: Option<String>,
    selections: &[OptionSelection],
    access_mode: &str,
    credential_id: &str,
    env: &[(String, String)],
    home: Option<&Path>,
    binary_override: Option<&Path>,
    resume: Option<Value>,
    mcp_servers: &[McpRegistration],
    extra_roots: &[PathBuf],
) -> Result<SessionHandle, RuntimeError> {
    if !cwd.is_dir() {
        return Err(error(
            "runtime.workspace_missing",
            format!("working directory `{}` no longer exists", cwd.display()),
        ));
    }

    let api_key = resolve_sdk_api_key(credential_id, env, home).ok_or_else(|| {
        error(
            "runtime.unauthenticated",
            "cursor.sdk 需要 CURSOR_API_KEY（请在凭据管理中配置 Cursor API Key，或通过 Cursor SDK 登录）",
        )
    })?;

    let backend_url = env_lookup(env, &["CURSOR_BACKEND_URL", "CURSOR_ENDPOINT"])
        .or_else(|| {
            crate::shell_env::var("CURSOR_BACKEND_URL")
                .or_else(|| crate::shell_env::var("CURSOR_ENDPOINT"))
        })
        .unwrap_or_else(|| "https://api2.cursor.sh".to_owned());

    let probe = probe_cursor_sdk(binary_override).await?;
    let (worker_env, proxy_fp) = build_worker_env(env, home, &backend_url);
    let home_key = home.map(|h| h.to_string_lossy().into_owned());
    let worker = acquire_worker(
        &probe.node_path,
        &probe.worker_dir,
        worker_env,
        home_key,
        backend_url.clone(),
        proxy_fp,
    )
    .await?;

    let cached_models = catalog::cached_cursor_sdk_models(&backend_url, &api_key);
    let initial_model = sdk_model_json(model.as_deref(), selections, &cached_models);

    let (resume_agent_id, resume_store_cwd) = if let Some(cursor) = &resume {
        let Some(agent_id) = cursor["cursor_sdk_agent_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        else {
            return Err(error(
                "runtime.resume_incompatible",
                "该对话的历史会话指针来自旧版 cursor-agent ACP，需以历史摘要重建 cursor.sdk 会话",
            ));
        };
        let store_cwd = cursor["cwd"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        (Some(agent_id.to_owned()), store_cwd)
    } else {
        (None, None)
    };

    let session_id = format!("muteki-cursor-{}", uuid::Uuid::new_v4().simple());
    let (worker_evt_tx, mut worker_evt_rx) = mpsc::unbounded_channel();
    worker.register_session(&session_id, worker_evt_tx);

    let open_params = json!({
        "sessionId": session_id,
        "threadId": thread_id,
        "operation": if resume_agent_id.is_some() { "resume" } else { "create" },
        "agentId": resume_agent_id,
        "storeCwd": resume_store_cwd,
        "cwd": cwd.to_string_lossy(),
        "extraRoots": extra_roots.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        "accessMode": access_mode,
        "interactionMode": "agent",
        "apiKey": api_key,
        "model": initial_model,
        "mcpServers": mcp_servers_json(mcp_servers),
    });

    let open_res = match worker.call("open", open_params, WORKER_RPC_TIMEOUT).await {
        Ok(res) => res,
        Err(err) => {
            worker.unregister_session(&session_id);
            return Err(err);
        }
    };

    let agent_id = open_res["agentId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            worker.unregister_session(&session_id);
            error("runtime.protocol_invalid", "Cursor SDK worker open 未返回 agentId")
        })?
        .to_owned();

    let (cmd_tx, cmd_rx) = smol::channel::bounded(256);
    let (evt_tx, evt_rx) = smol::channel::bounded(512);

    emit(&evt_tx, AgentEvent::ProcessStarted { pid: worker.pid });
    let store_cwd = resume_store_cwd.unwrap_or_else(|| cwd.to_string_lossy().into_owned());
    let served_model = open_res["model"]["id"]
        .as_str()
        .map(str::to_owned)
        .or(model.clone());
    emit(
        &evt_tx,
        AgentEvent::SessionStarted {
            provider_session_id: agent_id,
            resume: ResumeCursor(json!({
                "cursor_sdk_agent_id": open_res["agentId"],
                "cwd": store_cwd,
            })),
            model: served_model,
        },
    );

    let initial_model_name = model;
    let initial_selections = selections.to_vec();
    let mcp_json = mcp_servers_json(mcp_servers);

    tokio::spawn(async move {
        let mut active_turn: Option<TurnTracker> = None;
        let mut current_model = initial_model_name;
        let mut current_selections = initial_selections;
        let mut current_mode = "agent".to_owned();
        let mut turn_seq = 0u64;
        let mut reported_phases: HashSet<String> = HashSet::new();

        loop {
            tokio::select! {
                worker_msg = worker_evt_rx.recv() => {
                    let Some(msg) = worker_msg else {
                        if let Some(mut tracker) = active_turn.take() {
                            close_reasoning(&evt_tx, &mut tracker).await;
                            close_assistant(&evt_tx, &mut tracker).await;
                            close_all_open_tools(&evt_tx, &mut tracker, ItemStatus::Failed).await;
                            emit_async(&evt_tx, AgentEvent::TurnCompleted {
                                turn_id: tracker.turn_id,
                                status: TurnStatus::Failed,
                                usage: tracker.latest_usage,
                            }).await;
                        }
                        emit_async(&evt_tx, AgentEvent::SessionClosed {
                            reason: Some("Cursor SDK worker 事件流已关闭".into()),
                        }).await;
                        break;
                    };
                    match msg.event.as_str() {
                        "workerExited" => {
                            let reason = msg.payload["reason"].as_str().map(str::to_owned);
                            if let Some(mut tracker) = active_turn.take() {
                                close_reasoning(&evt_tx, &mut tracker).await;
                                close_assistant(&evt_tx, &mut tracker).await;
                                close_all_open_tools(&evt_tx, &mut tracker, ItemStatus::Failed).await;
                                emit_async(&evt_tx, AgentEvent::TurnFailed {
                                    code: "runtime.worker_exited".into(),
                                    message: reason.clone().unwrap_or_else(|| "Cursor SDK worker 已退出".into()),
                                }).await;
                                emit_async(&evt_tx, AgentEvent::TurnCompleted {
                                    turn_id: tracker.turn_id,
                                    status: TurnStatus::Failed,
                                    usage: tracker.latest_usage,
                                }).await;
                            }
                            emit_async(&evt_tx, AgentEvent::SessionClosed { reason }).await;
                            break;
                        }
                        "startupPhase" => {
                            if let Some(phase) = msg.payload["phase"].as_str() {
                                if reported_phases.insert(phase.to_owned()) {
                                    tracing::info!(session_id = %session_id, phase = %phase, "Cursor SDK startup phase");
                                }
                            }
                        }
                        "connectionState" => {
                            if msg.payload["state"].as_str() == Some("reconnecting") {
                                let attempt = msg.payload["attempt"].as_u64().unwrap_or(1);
                                emit_async(&evt_tx, AgentEvent::Warning {
                                    message: format!("Cursor 连接中断，正在进行第 {attempt} 次重连…"),
                                }).await;
                            }
                        }
                        "turnAccepted" => {
                            if let Some(tracker) = active_turn.as_mut()
                                && (msg.turn_id.as_deref() == Some(tracker.turn_id.as_str()) || msg.turn_id.is_none())
                                && let Some(delivery_id) = tracker.delivery_id.take()
                                && !tracker.turn_accepted_sent
                            {
                                tracker.turn_accepted_sent = true;
                                emit_async(&evt_tx, AgentEvent::TurnAccepted { delivery_id }).await;
                            }
                        }
                        "delta" => {
                            if let Some(tracker) = active_turn.as_mut()
                                && (msg.turn_id.as_deref() == Some(tracker.turn_id.as_str()) || msg.turn_id.is_none())
                            {
                                apply_delta(&evt_tx, tracker, &msg.payload["update"], None).await;
                            }
                        }
                        "runDone" => {
                            if let Some(mut tracker) = active_turn.take() {
                                if msg.turn_id.as_deref().is_some_and(|tid| tid != tracker.turn_id) {
                                    active_turn = Some(tracker);
                                    continue;
                                }
                                close_reasoning(&evt_tx, &mut tracker).await;
                                close_assistant(&evt_tx, &mut tracker).await;
                                let ok = msg.payload["ok"] == true;
                                let status_str = msg.payload["result"]["status"].as_str().unwrap_or("");
                                let cancelled = msg.payload["cancelled"] == true || status_str == "cancelled";
                                let turn_status = if cancelled {
                                    TurnStatus::Interrupted
                                } else if !ok || status_str == "error" {
                                    TurnStatus::Failed
                                } else {
                                    TurnStatus::Completed
                                };
                                let item_terminal = match turn_status {
                                    TurnStatus::Completed => ItemStatus::Completed,
                                    TurnStatus::Failed => ItemStatus::Failed,
                                    TurnStatus::Interrupted => ItemStatus::Interrupted,
                                };
                                close_all_open_tools(&evt_tx, &mut tracker, item_terminal).await;

                                if let Some(served) = msg.payload["result"]["model"]["id"].as_str() {
                                    emit_async(&evt_tx, AgentEvent::ServedModel {
                                        model: served.to_owned(),
                                        reason: None,
                                    }).await;
                                }

                                let final_usage = usage_from_sdk(
                                    &msg.payload["result"]["usage"],
                                    msg.payload["result"]["durationMs"].as_u64(),
                                ).or(tracker.latest_usage);

                                if tracker.is_compact {
                                    let summary = msg.payload["result"]["result"]
                                        .as_str()
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .or_else(|| (!tracker.summary_text.is_empty()).then(|| tracker.summary_text.clone()));
                                    emit_async(&evt_tx, AgentEvent::ContextCompacted(Compaction {
                                        in_progress: false,
                                        status: Some(if turn_status == TurnStatus::Completed { "completed" } else if turn_status == TurnStatus::Interrupted { "interrupted" } else { "failed" }.into()),
                                        trigger: Some("manual".into()),
                                        summary,
                                        ..Default::default()
                                    })).await;
                                }

                                if turn_status == TurnStatus::Failed {
                                    let err_val = if msg.payload["error"].is_object() {
                                        &msg.payload["error"]
                                    } else {
                                        &msg.payload["result"]["error"]
                                    };
                                    let runtime_err = parse_worker_error(err_val);
                                    emit_async(&evt_tx, AgentEvent::TurnFailed {
                                        code: runtime_err.code.to_owned(),
                                        message: runtime_err.message,
                                    }).await;
                                }

                                emit_async(&evt_tx, AgentEvent::TurnCompleted {
                                    turn_id: tracker.turn_id,
                                    status: turn_status,
                                    usage: final_usage,
                                }).await;
                            }
                        }
                        _ => {}
                    }
                }
                cmd_res = cmd_rx.recv() => {
                    let Ok(cmd) = cmd_res else {
                        let _ = worker.call("close", json!({ "sessionId": session_id }), WORKER_SHUTDOWN_GRACE).await;
                        worker.unregister_session(&session_id);
                        break;
                    };
                    match cmd {
                        SessionCommand::SendTurn { delivery_id, text, options, attachments } => {
                            if active_turn.is_some() {
                                emit_async(&evt_tx, AgentEvent::TurnFailed {
                                    code: "runtime.busy".into(),
                                    message: "Cursor SDK 当前已有运行中的回合".into(),
                                }).await;
                                continue;
                            }
                            let images = match prepare_sdk_images(&attachments) {
                                Ok(images) => images,
                                Err(err) => {
                                    turn_seq += 1;
                                    let turn_id = format!("cursor-turn-{turn_seq}");
                                    emit_async(&evt_tx, AgentEvent::TurnStarted { turn_id: turn_id.clone() }).await;
                                    emit_async(&evt_tx, AgentEvent::TurnFailed {
                                        code: err.code.to_owned(),
                                        message: err.message,
                                    }).await;
                                    emit_async(&evt_tx, AgentEvent::TurnCompleted {
                                        turn_id,
                                        status: TurnStatus::Failed,
                                        usage: None,
                                    }).await;
                                    continue;
                                }
                            };
                            if let Some(im) = options.as_ref().and_then(|o| o.interaction_mode.as_deref()) {
                                current_mode = if im == "plan" { "plan" } else { "agent" }.to_owned();
                            }
                            if let Some(effort) = options.as_ref().and_then(|o| o.effort.as_deref()).filter(|e| !e.is_empty() && *e != "default") {
                                current_selections.retain(|s| s.id != "acp:cfg:effort" && s.id != "acp:cfg:reasoning");
                                current_selections.push(OptionSelection {
                                    id: "acp:cfg:effort".into(),
                                    value: json!(effort),
                                });
                            }
                            let catalog_models = catalog::cached_cursor_sdk_models(&backend_url, &api_key);
                            let model_payload = sdk_model_json(current_model.as_deref(), &current_selections, &catalog_models);
                            turn_seq += 1;
                            let turn_id = format!("cursor-turn-{turn_seq}");
                            active_turn = Some(TurnTracker::new(turn_id.clone(), false, Some(delivery_id)));
                            reported_phases.clear();
                            emit_async(&evt_tx, AgentEvent::TurnStarted { turn_id: turn_id.clone() }).await;

                            let message_payload = if images.is_empty() {
                                json!(text)
                            } else {
                                json!({ "text": text, "images": images })
                            };
                            let send_params = json!({
                                "sessionId": session_id,
                                "turnId": turn_id,
                                "message": message_payload,
                                "model": model_payload,
                                "interactionMode": if current_mode == "plan" { "plan" } else { "default" },
                                "mcpServers": mcp_json,
                                "idempotencyKey": format!("{session_id}:{turn_id}:{delivery_id}"),
                            });
                            if let Err(err) = worker.call("send", send_params, WORKER_RPC_TIMEOUT).await {
                                if let Some(mut tracker) = active_turn.take() {
                                    close_reasoning(&evt_tx, &mut tracker).await;
                                    close_assistant(&evt_tx, &mut tracker).await;
                                    close_all_open_tools(&evt_tx, &mut tracker, ItemStatus::Failed).await;
                                    emit_async(&evt_tx, AgentEvent::TurnFailed {
                                        code: err.code.to_owned(),
                                        message: err.message,
                                    }).await;
                                    emit_async(&evt_tx, AgentEvent::TurnCompleted {
                                        turn_id: tracker.turn_id,
                                        status: TurnStatus::Failed,
                                        usage: None,
                                    }).await;
                                }
                            } else if let Some(tracker) = active_turn.as_mut()
                                && !tracker.turn_accepted_sent
                                && let Some(delivery_id) = tracker.delivery_id.take()
                            {
                                tracker.turn_accepted_sent = true;
                                emit_async(&evt_tx, AgentEvent::TurnAccepted { delivery_id }).await;
                            }
                        }
                        SessionCommand::Compact => {
                            if active_turn.is_some() {
                                emit_async(&evt_tx, AgentEvent::Warning {
                                    message: "Cursor 当前回合正在运行，无法执行压缩".into(),
                                }).await;
                                continue;
                            }
                            turn_seq += 1;
                            let turn_id = format!("cursor-compact-{turn_seq}");
                            active_turn = Some(TurnTracker::new(turn_id.clone(), true, None));
                            emit_async(&evt_tx, AgentEvent::TurnStarted { turn_id: turn_id.clone() }).await;
                            if let Err(err) = worker.call("summarize", json!({ "sessionId": session_id, "turnId": turn_id }), WORKER_RPC_TIMEOUT).await {
                                if let Some(tracker) = active_turn.take() {
                                    emit_async(&evt_tx, AgentEvent::ContextCompacted(Compaction {
                                        in_progress: false,
                                        status: Some("failed".into()),
                                        trigger: Some("manual".into()),
                                        message: Some(err.message.clone()),
                                        ..Default::default()
                                    })).await;
                                    emit_async(&evt_tx, AgentEvent::TurnFailed {
                                        code: err.code.to_owned(),
                                        message: err.message,
                                    }).await;
                                    emit_async(&evt_tx, AgentEvent::TurnCompleted {
                                        turn_id: tracker.turn_id,
                                        status: TurnStatus::Failed,
                                        usage: None,
                                    }).await;
                                }
                            }
                        }
                        SessionCommand::Steer { request_id, text, attachments } => {
                            if !attachments.is_empty() {
                                emit_async(&evt_tx, AgentEvent::ControlDelivery {
                                    request_id,
                                    operation: "steer".into(),
                                    status: "failed".into(),
                                    error: Some(json!({
                                        "code": "conversation.attachment_steer_unsupported",
                                        "message": "Cursor SDK 运行中引导仅支持纯文本，请将附件排入下一轮"
                                    })),
                                }).await;
                                continue;
                            }
                            if active_turn.is_none() {
                                emit_async(&evt_tx, AgentEvent::SteerRejected { request_id }).await;
                                continue;
                            }
                            match worker.call("steer", json!({ "sessionId": session_id, "text": text }), Duration::from_secs(15)).await {
                                Ok(res) if res["outcome"].as_str() == Some("complete_delivered") => {
                                    emit_async(&evt_tx, AgentEvent::SteerAccepted { request_id }).await;
                                }
                                Ok(_) | Err(_) => {
                                    emit_async(&evt_tx, AgentEvent::SteerRejected { request_id }).await;
                                }
                            }
                        }
                        SessionCommand::Interrupt => {
                            let _ = worker.call("cancel", json!({ "sessionId": session_id }), Duration::from_secs(10)).await;
                        }
                        SessionCommand::SetOption { id, value } => {
                            match id.as_str() {
                                "acp:mode" => {
                                    if let Some(m) = value.as_str() {
                                        current_mode = if m == "plan" { "plan" } else { "agent" }.to_owned();
                                    }
                                }
                                "acp:model" | "model" => {
                                    if let Some(raw_model) = value.as_str() {
                                        if let Ok((base, parsed_sels)) = catalog::configured_model_selection(raw_model) {
                                            current_model = Some(base);
                                            for sel in parsed_sels {
                                                current_selections.retain(|existing| existing.id != sel.id);
                                                current_selections.push(sel);
                                            }
                                        } else {
                                            current_model = Some(raw_model.to_owned());
                                        }
                                    }
                                }
                                other if other.starts_with("acp:cfg:") => {
                                    current_selections.retain(|existing| existing.id != id);
                                    current_selections.push(OptionSelection { id: id.clone(), value });
                                }
                                _ => {}
                            }
                            let catalog_models = catalog::cached_cursor_sdk_models(&backend_url, &api_key);
                            let next_model = sdk_model_json(current_model.as_deref(), &current_selections, &catalog_models);
                            let _ = worker.call("setOptions", json!({
                                "sessionId": session_id,
                                "model": next_model,
                                "interactionMode": if current_mode == "plan" { "plan" } else { "default" },
                            }), Duration::from_secs(10)).await;
                        }
                        SessionCommand::Shutdown => {
                            if let Some(mut tracker) = active_turn.take() {
                                close_reasoning(&evt_tx, &mut tracker).await;
                                close_assistant(&evt_tx, &mut tracker).await;
                                close_all_open_tools(&evt_tx, &mut tracker, ItemStatus::Interrupted).await;
                                emit_async(&evt_tx, AgentEvent::TurnCompleted {
                                    turn_id: tracker.turn_id,
                                    status: TurnStatus::Interrupted,
                                    usage: tracker.latest_usage,
                                }).await;
                            }
                            let _ = worker.call("close", json!({ "sessionId": session_id }), WORKER_SHUTDOWN_GRACE).await;
                            worker.unregister_session(&session_id);
                            emit_async(&evt_tx, AgentEvent::SessionClosed { reason: None }).await;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    Ok(SessionHandle {
        provider: ProviderKind::Cursor,
        commands: cmd_tx,
        events: evt_rx,
    })
}
