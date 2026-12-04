//! ACP owns configuration and prompt delivery; AGY's native subscription owns
//! execution. AGY 1.5.5 closes the ACP stream at a background yield, before the
//! native conversation is fully idle.
use super::*;
use futures_util::StreamExt;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

#[path = "agy_children.rs"]
mod children;

#[derive(Clone)]
struct NativeOutput {
    sender: Sender<AgentEvent>,
    inputs: std::sync::Arc<tokio::sync::Mutex<InputQueue>>,
}

#[derive(Default)]
struct InputQueue {
    active: Option<AgentEvent>,
    waiting: VecDeque<AgentEvent>,
}

fn step_terminal(step: &Value) -> bool {
    matches!(
        step["status"].as_str(),
        Some(
            "CORTEX_STEP_STATUS_DONE"
                | "CORTEX_STEP_STATUS_ERROR"
                | "CORTEX_STEP_STATUS_CANCELED"
                | "CORTEX_STEP_STATUS_INTERRUPTED"
                | "CORTEX_STEP_STATUS_HALTED"
                | "CORTEX_STEP_STATUS_CLEARED"
        )
    )
}

fn question_pending(step: &Value) -> bool {
    step["requestedInteraction"]["askQuestion"].is_object() && !step_terminal(step)
}

fn permission_pending(step: &Value) -> bool {
    step["requestedInteraction"]["permission"].is_object() && !step_terminal(step)
}

fn unsupported_interaction(step: &Value) -> bool {
    !step_terminal(step)
        && step["requestedInteraction"]
            .as_object()
            .is_some_and(|v| !v.is_empty())
        && !step["requestedInteraction"]["permission"].is_object()
        && !step["requestedInteraction"]["askQuestion"].is_object()
}

fn input_owner(event: &AgentEvent) -> (Option<&str>, &AgentEvent) {
    let mut event = event;
    let mut owner = None;
    while let AgentEvent::Origin {
        agent_id,
        event: inner,
        ..
    } = event
    {
        owner = agent_id.as_deref().or(owner);
        event = inner;
    }
    (owner, event)
}

fn input_id(event: &AgentEvent) -> Option<&str> {
    match input_owner(event).1 {
        AgentEvent::UserInputRequested { request_id, .. } => Some(request_id),
        _ => None,
    }
}

fn withdrawn_input(mut request: AgentEvent) -> AgentEvent {
    let mut event = &mut request;
    while let AgentEvent::Origin { event: inner, .. } = event {
        event = inner;
    }
    if let AgentEvent::UserInputRequested { request_id, .. } = event {
        *event = AgentEvent::UserInputResolved {
            request_id: request_id.clone(),
            answers: serde_json::Map::new(),
        };
    }
    request
}

impl NativeOutput {
    async fn send(&self, event: AgentEvent) {
        let mut queue = self.inputs.lock().await;
        let (owner, inner) = input_owner(&event);
        match inner {
            AgentEvent::UserInputRequested { request_id, .. } => {
                if queue.active.as_ref().and_then(input_id) == Some(request_id.as_str()) {
                    queue.active = Some(event.clone());
                    let _ = self.sender.send(event).await;
                } else if let Some(pending) = queue
                    .waiting
                    .iter_mut()
                    .find(|event| input_id(event) == Some(request_id.as_str()))
                {
                    *pending = event;
                } else {
                    queue.waiting.push_back(event);
                }
            }
            AgentEvent::UserInputResolved { request_id, .. } => {
                queue
                    .waiting
                    .retain(|event| input_id(event) != Some(request_id.as_str()));
                if queue.active.as_ref().and_then(input_id) == Some(request_id.as_str()) {
                    queue.active = None;
                }
                let _ = self.sender.send(event).await;
            }
            AgentEvent::TurnCompleted { .. } | AgentEvent::SessionClosed { .. } => {
                let session_closed =
                    owner.is_none() && matches!(inner, AgentEvent::SessionClosed { .. });
                queue
                    .waiting
                    .retain(|event| !session_closed && input_owner(event).0 != owner);
                if queue
                    .active
                    .as_ref()
                    .is_some_and(|event| session_closed || input_owner(event).0 == owner)
                {
                    let request = queue.active.take().unwrap();
                    let _ = self.sender.send(withdrawn_input(request)).await;
                }
                let _ = self.sender.send(event).await;
            }
            _ => {
                let _ = self.sender.send(event).await;
            }
        }
        if queue.active.is_none()
            && let Some(request) = queue.waiting.pop_front()
        {
            let _ = self.sender.send(request.clone()).await;
            queue.active = Some(request);
        }
    }
}

const SERVICE: &str = "/exa.language_server_pb.LanguageServerService/";
const MAX_FRAME: usize = 64 * 1024 * 1024;

fn failure(message: impl Into<String>) -> RuntimeError {
    RuntimeError::new("agy.native_protocol", message)
}

fn matches_steer_payload(message: &Value, request_id: &str) -> bool {
    if message["sender"] != "user" || request_id.is_empty() {
        return false;
    }
    let Some(encoded) = message["stepPayload"].as_str() else {
        return false;
    };
    let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
    else {
        return false;
    };
    if let Ok(len) = u8::try_from(request_id.len())
        && len < 128
    {
        let mut needle = Vec::with_capacity(3 + request_id.len());
        needle.extend_from_slice(&[0x9a, 0x01, len]);
        needle.extend_from_slice(request_id.as_bytes());
        if bytes.windows(needle.len()).any(|window| window == needle) {
            return true;
        }
    }
    bytes
        .windows(request_id.len())
        .any(|window| window == request_id.as_bytes())
}

fn apply_pending_messages_patch(
    pending_messages: &mut BTreeMap<usize, Value>,
    patch: &Value,
) -> Result<(), RuntimeError> {
    let total = patch["totalLength"].as_u64().unwrap_or(0) as usize;
    if let (Some(indices), Some(messages)) = (
        patch["indices"].as_array(),
        patch["pendingAgentMessages"].as_array(),
    ) {
        if indices.len() != messages.len() {
            return Err(failure(
                "Native pending message indices and payloads differ",
            ));
        }
        for (index, item) in indices.iter().zip(messages) {
            let index = index
                .as_u64()
                .ok_or_else(|| failure("Invalid pending message index"))?
                as usize;
            pending_messages.insert(index, item.clone());
        }
    }
    pending_messages.retain(|&index, _| index < total);
    Ok(())
}

#[derive(Clone)]
struct Native {
    client: reqwest::Client,
    base: String,
    session: String,
}

impl Native {
    async fn call(&self, method: &str, body: Value) -> Result<Value, RuntimeError> {
        let response = self
            .client
            .post(format!("{}{method}", self.base))
            .timeout(Duration::from_secs(30))
            .json(&body)
            .send()
            .await
            .map_err(|e| failure(format!("{method}: {e}")))?;
        let status = response.status();
        let body = response.text().await.map_err(|e| failure(e.to_string()))?;
        if !status.is_success() {
            return Err(failure(format!("{method}: HTTP {status}: {body}")));
        }
        serde_json::from_str(&body).map_err(|e| failure(format!("{method}: {e}")))
    }

    async fn subscribe(&self) -> Result<reqwest::Response, RuntimeError> {
        let json = serde_json::to_vec(&json!({"conversationId":self.session,"subscriberId":format!("muteki-{}",uuid::Uuid::new_v4()),"disableRehydration":false}))
            .map_err(|e| failure(e.to_string()))?;
        let mut body = vec![0];
        body.extend_from_slice(&(json.len() as u32).to_be_bytes());
        body.extend(json);
        let response = self
            .client
            .post(format!("{}StreamAgentStateUpdates", self.base))
            .header("Content-Type", "application/connect+json")
            .header("Connect-Protocol-Version", "1")
            .body(body)
            .send()
            .await
            .map_err(|e| failure(e.to_string()))?;
        if !response.status().is_success() {
            return Err(failure(format!(
                "Native subscription: HTTP {}",
                response.status()
            )));
        }
        Ok(response)
    }

    async fn interact(
        &self,
        trajectory: &str,
        index: usize,
        answer: Value,
    ) -> Result<(), RuntimeError> {
        let mut interaction = answer;
        interaction["trajectoryId"] = json!(trajectory);
        interaction["stepIndex"] = json!(index);
        self.call(
            "HandleCascadeUserInteraction",
            json!({"cascadeId":self.session,"interaction":interaction}),
        )
        .await?;
        Ok(())
    }

    async fn steer(
        &self,
        request_id: &str,
        text: &str,
        attachments: &[agent::Attachment],
    ) -> Result<(), RuntimeError> {
        let mut body = json!({
            "cascadeId": self.session,
            "clientMessageId": request_id,
            "deliveryStrategy": "MESSAGE_DELIVERY_STRATEGY_NEXT_INVOCATION",
        });
        let mut items = Vec::new();
        let mut media = Vec::new();
        if !text.is_empty() {
            items.push(json!({"text":text}));
        }
        for attachment in attachments {
            if let Some(path) = attachment.workspace_file() {
                let uri = url::Url::from_file_path(path)
                    .map_err(|_| failure("AGY file attachments require an absolute workspace path"))?;
                items.push(json!({"item":{"file":{"absoluteUri":uri.as_str()}}}));
            } else {
                media.push(json!({"mimeType":attachment.media_type,"inlineData":attachment.data_base64}));
            }
        }
        if !items.is_empty() { body["items"] = json!(items); }
        if !media.is_empty() { body["media"] = json!(media); }
        let response = self
            .client
            .post(format!("{}SendUserCascadeMessage", self.base))
            .timeout(Duration::from_secs(30))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    failure(format!("SendUserCascadeMessage: {e}"))
                } else {
                    RuntimeError::new(
                        "runtime.delivery_unknown",
                        format!("SendUserCascadeMessage: {e}"),
                    )
                }
            })?;
        let status = response.status();
        let text = response.text().await.map_err(|e| {
            RuntimeError::new(
                "runtime.delivery_unknown",
                format!("SendUserCascadeMessage: {e}"),
            )
        })?;
        if !status.is_success() {
            return Err(failure(format!(
                "SendUserCascadeMessage: HTTP {status}: {text}"
            )));
        }
        serde_json::from_str::<Value>(&text).map_err(|e| {
            RuntimeError::new(
                "runtime.delivery_unknown",
                format!("SendUserCascadeMessage: {e}"),
            )
        })?;
        Ok(())
    }
}

async fn read_stream(
    response: reqwest::Response,
    tx: tokio::sync::mpsc::Sender<Result<Value, RuntimeError>>,
) {
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let result = async {
        while let Some(chunk) = stream.next().await {
            buffer.extend(chunk.map_err(|e| failure(e.to_string()))?);
            while buffer.len() >= 5 {
                let size = u32::from_be_bytes(buffer[1..5].try_into().unwrap()) as usize;
                if size > MAX_FRAME {
                    return Err(failure("Native state frame exceeds 64 MiB"));
                }
                if buffer.len() < size + 5 {
                    break;
                }
                let flags = buffer[0];
                let value: Value = serde_json::from_slice(&buffer[5..size + 5])
                    .map_err(|e| failure(e.to_string()))?;
                buffer.drain(..size + 5);
                if buffer.capacity() > 256 * 1024 && buffer.len() * 4 < buffer.capacity() {
                    buffer.shrink_to(64 * 1024);
                }
                if flags != 0 {
                    return Err(failure(format!("Native subscription ended: {value}")));
                }
                if tx.send(Ok(value)).await.is_err() {
                    return Ok(());
                }
            }
        }
        Err(failure("Native state subscription closed"))
    }
    .await;
    if let Err(error) = result {
        let _ = tx.send(Err(error)).await;
    }
}

async fn wait_closed(inner: &SessionHandle) {
    while let Ok(event) = inner.events.recv().await {
        if matches!(event, AgentEvent::SessionClosed { .. }) {
            break;
        }
    }
}

async fn shutdown(inner: &SessionHandle, process_group: Option<u32>) {
    let _ = inner.commands.send(SessionCommand::Shutdown).await;
    if tokio::time::timeout(Duration::from_secs(4), wait_closed(inner))
        .await
        .is_err()
    {
        tracing::warn!(
            ?process_group,
            "AGY did not acknowledge shutdown; terminating its owned process group"
        );
        kill_process_group(process_group);
        if tokio::time::timeout(Duration::from_secs(1), wait_closed(inner))
            .await
            .is_err()
        {
            #[cfg(unix)]
            if let Some(pid) = process_group {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
        }
    }
}

fn parse_http_port(log: &str) -> Option<u16> {
    log.lines().find_map(|line| {
        line.split_once("Language server listening on random port at ")
            .and_then(|(_, value)| value.strip_suffix(" for HTTP"))
            .and_then(|value| value.parse::<u16>().ok())
    })
}

fn worker_pid_for_session(front_log: &str, session: &str) -> Option<u32> {
    let marker = format!("front: session {session} served by worker ");
    let worker = front_log
        .lines()
        .rev()
        .find_map(|line| line.split_once(&marker).map(|(_, rest)| rest.trim()))?;
    let started = format!("front: started worker {worker} (pid ");
    front_log.lines().rev().find_map(|line| {
        line.split_once(&started)
            .and_then(|(_, rest)| rest.strip_suffix(')'))
            .and_then(|pid| pid.trim().parse::<u32>().ok())
    })
}

async fn discover_http_port(log_path: &std::path::Path, session: &str) -> Result<u16, RuntimeError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(front) = tokio::fs::read_to_string(log_path).await {
            if let Some(port) = parse_http_port(&front) {
                return Ok(port);
            }
            if let Some(worker_pid) = worker_pid_for_session(&front, session) {
                let worker_log =
                    std::path::PathBuf::from(format!("{}.{worker_pid}", log_path.display()));
                if let Ok(worker) = tokio::fs::read_to_string(&worker_log).await
                    && let Some(port) = parse_http_port(&worker)
                {
                    return Ok(port);
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(failure("AGY did not advertise its native HTTP endpoint"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub async fn start_agy_acp(
    mut options: agent::SessionOptions,
) -> Result<SessionHandle, RuntimeError> {
    let csrf = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    options
        .launch_env
        .env
        .retain(|(key, _)| key != "ANTIGRAVITY_SERVER_CSRF_TOKEN");
    options
        .launch_env
        .env
        .push(("ANTIGRAVITY_SERVER_CSRF_TOKEN".into(), csrf.clone()));
    let dir = tempfile::Builder::new()
        .prefix("muteki-agy-")
        .tempdir()
        .map_err(|e| failure(e.to_string()))?;
    let log = dir.path().join("native.log");
    let Some(agent::AcpAgent {
        launch: agent::AcpLaunch::Custom { args, .. },
        ..
    }) = options.acp.as_mut()
    else {
        return Err(failure("AGY requires an owned executable launch"));
    };
    if args.iter().chain(options.extra_args.iter()).any(|arg| {
        arg == "--log-file"
            || arg == "--cli_log_file"
            || arg.starts_with("--log-file=")
            || arg.starts_with("--cli_log_file=")
    }) {
        return Err(failure(
            "AGY native subscription owns the session log destination",
        ));
    }
    if !args
        .iter()
        .chain(options.extra_args.iter())
        .any(|arg| arg == "--process-per-session")
    {
        args.push("--process-per-session".into());
    }
    args.extend(["--log-file".into(), log.to_string_lossy().into_owned()]);
    let inner = agent::start_session(ProviderKind::Acp, options)
        .await
        .map_err(|e| failure(e.to_string()))?;
    let mut process_group = None;
    let setup = async {
        let mut startup = Vec::new();
        let session = loop {
            let event = inner
                .events
                .recv()
                .await
                .map_err(|_| failure("ACP closed during startup"))?;
            if let AgentEvent::ProcessStarted { pid } = &event {
                process_group = Some(*pid);
            }
            let id = match &event {
                AgentEvent::SessionStarted {
                    provider_session_id,
                    ..
                } => Some(provider_session_id.clone()),
                _ => None,
            };
            if let AgentEvent::SessionClosed { reason } = &event {
                return Err(failure(format!("ACP startup: {reason:?}")));
            }
            startup.push(event);
            if let Some(id) = id {
                break id;
            }
        };
        let port = discover_http_port(&log, &session).await?;
        let leader =
            process_group.ok_or_else(|| failure("AGY process ownership was not reported"))?;
        let owned = tokio::task::spawn_blocking(move || {
            crate::runtime_guardian::owns_tcp_listener(leader, port)
        })
        .await
        .map_err(|e| failure(e.to_string()))?
        .map_err(|e| failure(e.to_string()))?;
        if !owned {
            return Err(failure(
                "AGY native endpoint is not owned by its supervised process group",
            ));
        }
        let mut headers = reqwest::header::HeaderMap::new();
        let mut secret =
            reqwest::header::HeaderValue::from_str(&csrf).map_err(|e| failure(e.to_string()))?;
        secret.set_sensitive(true);
        headers.insert("x-codeium-csrf-token", secret);
        let native = Native {
            client: crate::network_proxy::direct_client_builder()
                .default_headers(headers)
                .connect_timeout(Duration::from_secs(10))
                .build()
                .map_err(|e| failure(e.to_string()))?,
            base: format!("http://127.0.0.1:{port}{SERVICE}"),
            session,
        };
        let response = native.subscribe().await?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        let reader = tokio::spawn(read_stream(response, tx));
        let initial = rx
            .recv()
            .await
            .ok_or_else(|| failure("No native state snapshot"))??;
        Ok((startup, native, initial, rx, reader))
    };
    let (startup, native, initial, mut rx, reader) =
        match tokio::time::timeout(Duration::from_secs(30), setup).await {
            Ok(Ok(value)) => value,
            result => {
                shutdown(&inner, process_group).await;
                return Err(match result {
                    Ok(Err(error)) => error,
                    _ => failure("Native subscription startup timed out"),
                });
            }
        };
    let (commands, input) = smol::channel::bounded(512);
    let (output, events) = smol::channel::bounded(512);
    tokio::spawn(async move {
        let _dir = dir;
        let commands_lifetime = input.clone();
        let mut actor = Actor::new(native, inner, output);
        for event in startup {
            actor.emit(event).await;
        }
        let result = actor.run(input, &mut rx, initial).await;
        actor.children.cancel(None).await;
        actor.children.disconnected().await;
        let needs_cancel = actor.turn.is_some();
        if let Err(error) = result {
            actor
                .emit(AgentEvent::TurnFailed {
                    code: error.code.into(),
                    message: error.message.clone(),
                })
                .await;
            if let Some(turn) = actor.turn.take() {
                actor
                    .emit(AgentEvent::TurnCompleted {
                        turn_id: turn.id,
                        status: TurnStatus::Failed,
                        usage: None,
                    })
                    .await;
            }
            actor
                .emit(AgentEvent::SessionClosed {
                    reason: Some(error.message),
                })
                .await;
        }
        if needs_cancel {
            let cancelled = tokio::time::timeout(
                Duration::from_secs(2),
                actor.native.call(
                    "CancelCascadeInvocation",
                    json!({"cascadeId":actor.native.session,"killBackgroundTasks":true}),
                ),
            )
            .await;
            let idle = tokio::time::timeout(Duration::from_secs(2), async {
                while let Some(update) = rx.recv().await {
                    let update = update?;
                    if let Some(patch) = update["update"].get("pendingAgentMessagesUpdate") {
                        let _ = apply_pending_messages_patch(&mut actor.pending_messages, patch);
                    }
                    if update["update"]["fullyIdle"] == true {
                        return Ok::<(), RuntimeError>(());
                    }
                }
                Err(failure(
                    "Native subscription closed before cancellation settled",
                ))
            })
            .await;
            let pending_ids: Vec<String> = actor
                .pending_messages
                .values()
                .filter(|message| message["sender"] == "user")
                .filter_map(|message| message["id"].as_str().map(str::to_owned))
                .collect();
            for id in pending_ids {
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    actor.native.call(
                        "DeleteAgentMessage",
                        json!({"messageId": id, "recipient": actor.native.session}),
                    ),
                )
                .await;
            }
            if !matches!(cancelled, Ok(Ok(_))) || !matches!(idle, Ok(Ok(_))) {
                tracing::warn!(session=%actor.native.session, "AGY native background cancellation was not confirmed during shutdown");
            }
        }
        reader.abort();
        shutdown(&actor.inner, process_group).await;
        drop(commands_lifetime);
    });
    Ok(SessionHandle {
        provider: ProviderKind::Acp,
        commands,
        events,
    })
}

#[derive(Default)]
struct CheckpointState {
    started_emitted: bool,
    terminal_status: Option<&'static str>,
    summary: Option<String>,
    duration_ms: Option<u64>,
    completed_emitted: bool,
}

fn u64_field(value: &Value, key: &str) -> Option<u64> {
    value[key]
        .as_u64()
        .or_else(|| value[key].as_str().and_then(|s| s.parse::<u64>().ok()))
}

#[derive(Default, Clone, Copy)]
struct UsageCounts {
    has_input: bool,
    input: u64,
    output: u64,
    cache_read: u64,
    thinking: u64,
}

impl UsageCounts {
    fn from_value(value: &Value) -> Self {
        let has_input = value.get("inputTokens").is_some();
        Self {
            has_input,
            input: u64_field(value, "inputTokens").unwrap_or(0),
            output: u64_field(value, "outputTokens").unwrap_or(0),
            cache_read: u64_field(value, "cacheReadTokens").unwrap_or(0),
            thinking: u64_field(value, "thinkingOutputTokens").unwrap_or(0),
        }
    }

    fn add_assign(&mut self, other: UsageCounts) {
        if other.has_input {
            self.has_input = true;
            self.input = self.input.saturating_add(other.input);
            self.output = self.output.saturating_add(other.output);
            self.cache_read = self.cache_read.saturating_add(other.cache_read);
            self.thinking = self.thinking.saturating_add(other.thinking);
        }
    }
}

const MAX_USAGE_ENTRIES: usize = 512;

struct Turn {
    id: String,
    end: Option<(TurnStatus, Option<TokenUsage>)>,
    baseline: usize,
    items: HashMap<String, u64>,
    requested: HashSet<usize>,
    saw_busy: bool,
    usage_baseline: usize,
    rolled_usage: UsageCounts,
    steers: BTreeSet<String>,
    uncertain_steers: HashSet<String>,
    is_manual_compact: bool,
    pre_compact_tokens: Option<u64>,
    compacted_tokens: Option<u64>,
    checkpoints: BTreeMap<usize, CheckpointState>,
}
fn map_decision_for_options(
    decision: &ApprovalDecision,
    options: &[ApprovalOption],
) -> ApprovalDecision {
    match decision {
        ApprovalDecision::Cancel => ApprovalDecision::Cancel,
        ApprovalDecision::Option(id) => {
            if options.iter().any(|opt| opt.id == *id) {
                return ApprovalDecision::Option(id.clone());
            }
            let allow = id == "allow";
            options
                .iter()
                .find(|opt| {
                    if allow {
                        matches!(
                            opt.kind,
                            ApprovalOptionKind::AllowOnce | ApprovalOptionKind::AllowAlways
                        )
                    } else {
                        matches!(
                            opt.kind,
                            ApprovalOptionKind::RejectOnce | ApprovalOptionKind::RejectAlways
                        )
                    }
                })
                .map(|opt| ApprovalDecision::Option(opt.id.clone()))
                .unwrap_or(ApprovalDecision::Cancel)
        }
    }
}

struct ShadowAcpApproval {
    request_id: String,
    options: Vec<ApprovalOption>,
}

struct NativeApproval {
    step_index: usize,
    tool_call_id: Option<String>,
    shadow_acp: Option<ShadowAcpApproval>,
    routed_to_acp: Option<(String, ApprovalDecision)>,
}

enum AcpApprovalAction {
    Forward(ApprovalRequest),
    Suppress,
    ReplyAndSuppress {
        acp_request_id: String,
        decision: ApprovalDecision,
    },
}

enum AcpResolvedAction {
    Drop,
    Forward(AgentEvent),
    EmitMain(AgentEvent),
}

enum AcpDeliveryAction {
    Drop,
    Forward(AgentEvent),
    EmitMain(AgentEvent),
}

enum NativeResponsePlan {
    RouteToAcp {
        acp_request_id: String,
        decision: ApprovalDecision,
    },
    AlreadyRouted,
    CallNative {
        step_index: usize,
    },
}

#[derive(Default)]
struct MainApprovals {
    native: HashMap<String, NativeApproval>,
    native_by_call: HashMap<String, String>,
    acp_by_call: HashMap<String, String>,
    acp_call_by_id: HashMap<String, String>,
    shadow_acp_to_native: HashMap<String, String>,
    suppressed_acp_ids: HashSet<String>,
    resolved_by_call: HashMap<String, ApprovalDecision>,
}

impl MainApprovals {
    fn is_call_claimed(&self, call_id: Option<&str>) -> bool {
        call_id.is_some_and(|id| {
            self.acp_by_call.contains_key(id)
                || self.native_by_call.contains_key(id)
                || self.resolved_by_call.contains_key(id)
        })
    }

    fn register_native(
        &mut self,
        request_id: String,
        step_index: usize,
        tool_call_id: Option<String>,
    ) {
        if let Some(call_id) = tool_call_id.as_ref() {
            self.native_by_call
                .insert(call_id.clone(), request_id.clone());
        }
        self.native.insert(
            request_id,
            NativeApproval {
                step_index,
                tool_call_id,
                shadow_acp: None,
                routed_to_acp: None,
            },
        );
    }

    fn on_acp_requested(&mut self, request: ApprovalRequest) -> AcpApprovalAction {
        if request.parent_item_id.is_some() || request.tool_call_id.is_none() {
            return AcpApprovalAction::Forward(request);
        }
        let call_id = request.tool_call_id.clone().unwrap();
        if let Some(native_id) = self.native_by_call.get(&call_id).cloned()
            && let Some(entry) = self.native.get_mut(&native_id)
        {
            if let Some((_, decision)) = &entry.routed_to_acp {
                let mapped = map_decision_for_options(decision, &request.options);
                self.suppressed_acp_ids.insert(request.id.clone());
                return AcpApprovalAction::ReplyAndSuppress {
                    acp_request_id: request.id,
                    decision: mapped,
                };
            }
            if entry.shadow_acp.is_none() {
                self.shadow_acp_to_native
                    .insert(request.id.clone(), native_id);
                entry.shadow_acp = Some(ShadowAcpApproval {
                    request_id: request.id,
                    options: request.options,
                });
            }
            return AcpApprovalAction::Suppress;
        }
        if let Some(decision) = self.resolved_by_call.get(&call_id).cloned() {
            let mapped = map_decision_for_options(&decision, &request.options);
            self.suppressed_acp_ids.insert(request.id.clone());
            return AcpApprovalAction::ReplyAndSuppress {
                acp_request_id: request.id,
                decision: mapped,
            };
        }
        self.acp_by_call.insert(call_id.clone(), request.id.clone());
        self.acp_call_by_id.insert(request.id.clone(), call_id);
        AcpApprovalAction::Forward(request)
    }

    fn on_acp_resolved(
        &mut self,
        request_id: String,
        decision: ApprovalDecision,
    ) -> AcpResolvedAction {
        if self.suppressed_acp_ids.remove(&request_id) {
            return AcpResolvedAction::Drop;
        }
        if let Some(native_id) = self.shadow_acp_to_native.remove(&request_id) {
            let entry = self.native.remove(&native_id);
            let resolved_decision = entry
                .as_ref()
                .and_then(|e| e.routed_to_acp.as_ref().map(|(_, d)| d.clone()))
                .unwrap_or(decision);
            if let Some(call_id) = entry.and_then(|e| e.tool_call_id) {
                if self.native_by_call.get(&call_id).map(String::as_str)
                    == Some(native_id.as_str())
                {
                    self.native_by_call.remove(&call_id);
                }
                self.resolved_by_call
                    .insert(call_id, resolved_decision.clone());
            }
            return AcpResolvedAction::EmitMain(AgentEvent::ApprovalResolved {
                request_id: native_id,
                decision: resolved_decision,
            });
        }
        if let Some(call_id) = self.acp_call_by_id.remove(&request_id) {
            if self.acp_by_call.get(&call_id).map(String::as_str) == Some(request_id.as_str()) {
                self.acp_by_call.remove(&call_id);
            }
            self.resolved_by_call.insert(call_id, decision.clone());
        }
        AcpResolvedAction::Forward(AgentEvent::ApprovalResolved {
            request_id,
            decision,
        })
    }

    fn on_acp_delivery(
        &mut self,
        request_id: String,
        operation: String,
        status: String,
        error: Option<Value>,
    ) -> AcpDeliveryAction {
        if self.suppressed_acp_ids.contains(&request_id) {
            if status != "in_flight" {
                self.suppressed_acp_ids.remove(&request_id);
            }
            return AcpDeliveryAction::Drop;
        }
        if let Some(native_id) = self.shadow_acp_to_native.get(&request_id).cloned() {
            if status == "failed" {
                self.shadow_acp_to_native.remove(&request_id);
                if let Some(entry) = self.native.get_mut(&native_id) {
                    entry.shadow_acp = None;
                    entry.routed_to_acp = None;
                }
            }
            return AcpDeliveryAction::EmitMain(AgentEvent::ControlDelivery {
                request_id: native_id,
                operation,
                status,
                error,
            });
        }
        AcpDeliveryAction::Forward(AgentEvent::ControlDelivery {
            request_id,
            operation,
            status,
            error,
        })
    }

    fn prepare_native_response(
        &mut self,
        request_id: &str,
        decision: &ApprovalDecision,
    ) -> Option<NativeResponsePlan> {
        let entry = self.native.get_mut(request_id)?;
        if entry.routed_to_acp.is_some() {
            return Some(NativeResponsePlan::AlreadyRouted);
        }
        if let Some(shadow) = &entry.shadow_acp {
            let mapped = map_decision_for_options(decision, &shadow.options);
            let acp_request_id = shadow.request_id.clone();
            entry.routed_to_acp = Some((acp_request_id.clone(), decision.clone()));
            return Some(NativeResponsePlan::RouteToAcp {
                acp_request_id,
                decision: mapped,
            });
        }
        Some(NativeResponsePlan::CallNative {
            step_index: entry.step_index,
        })
    }

    fn complete_native_response(&mut self, request_id: &str, decision: &ApprovalDecision) {
        if let Some(entry) = self.native.remove(request_id) {
            if let Some(call_id) = entry.tool_call_id {
                if self.native_by_call.get(&call_id).map(String::as_str) == Some(request_id) {
                    self.native_by_call.remove(&call_id);
                }
                self.resolved_by_call.insert(call_id, decision.clone());
            }
            if let Some(shadow) = entry.shadow_acp {
                self.shadow_acp_to_native.remove(&shadow.request_id);
            }
        }
    }

    fn withdraw_settled(&mut self, steps: &BTreeMap<usize, Value>) -> Vec<(String, Option<String>)> {
        let settled: Vec<String> = self
            .native
            .iter()
            .filter(|(_, entry)| {
                entry.routed_to_acp.is_none()
                    && !steps.get(&entry.step_index).is_some_and(permission_pending)
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut out = Vec::with_capacity(settled.len());
        for native_id in settled {
            if let Some(entry) = self.native.remove(&native_id) {
                if let Some(call_id) = entry.tool_call_id {
                    if self.native_by_call.get(&call_id).map(String::as_str)
                        == Some(native_id.as_str())
                    {
                        self.native_by_call.remove(&call_id);
                    }
                    self.resolved_by_call
                        .insert(call_id, ApprovalDecision::Cancel);
                }
                let shadow_id = entry.shadow_acp.map(|shadow| {
                    self.shadow_acp_to_native.remove(&shadow.request_id);
                    self.suppressed_acp_ids.insert(shadow.request_id.clone());
                    shadow.request_id
                });
                out.push((native_id, shadow_id));
            }
        }
        out
    }

    fn drain_for_settle(&mut self) -> Vec<(String, ApprovalDecision, Option<String>)> {
        let entries: Vec<(String, NativeApproval)> = self.native.drain().collect();
        self.native_by_call.clear();
        let mut out = Vec::with_capacity(entries.len());
        for (native_id, entry) in entries {
            if let Some((acp_id, decision)) = entry.routed_to_acp {
                self.shadow_acp_to_native.remove(&acp_id);
                self.suppressed_acp_ids.insert(acp_id);
                out.push((native_id, decision, None));
            } else if let Some(shadow) = entry.shadow_acp {
                self.shadow_acp_to_native.remove(&shadow.request_id);
                self.suppressed_acp_ids.insert(shadow.request_id.clone());
                out.push((
                    native_id,
                    ApprovalDecision::Cancel,
                    Some(shadow.request_id),
                ));
            } else {
                out.push((native_id, ApprovalDecision::Cancel, None));
            }
        }
        out
    }

    fn clear_turn(&mut self) {
        self.native.clear();
        self.native_by_call.clear();
        self.acp_by_call.clear();
        self.acp_call_by_id.clear();
        self.shadow_acp_to_native.clear();
        self.suppressed_acp_ids.clear();
        self.resolved_by_call.clear();
    }
}

struct Actor {
    native: Native,
    inner: SessionHandle,
    output: NativeOutput,
    steps: BTreeMap<usize, Value>,
    length: usize,
    trajectory: String,
    fully_idle: bool,
    turn: Option<Turn>,
    pending_baseline: usize,
    pending_busy: bool,
    pending_turn: bool,
    approvals: MainApprovals,
    usage: BTreeMap<usize, UsageCounts>,
    usage_length: usize,
    last_usage_index: Option<usize>,
    generator_errors: BTreeMap<usize, Value>,
    pending_usage_baseline: usize,
    inputs: HashMap<String, (usize, Vec<Value>)>,
    pending_messages: BTreeMap<usize, Value>,
    context_used: Option<u64>,
    context_window: Option<u64>,
    context_zones: Vec<Value>,
    pending_manual_compact: bool,
    children: children::Children,
}
impl Actor {
    fn new(native: Native, inner: SessionHandle, output: Sender<AgentEvent>) -> Self {
        let output = NativeOutput {
            sender: output,
            inputs: std::sync::Arc::new(tokio::sync::Mutex::new(InputQueue::default())),
        };
        Self {
            native,
            inner,
            children: children::Children::new(output.clone()),
            output,
            steps: BTreeMap::new(),
            length: 0,
            trajectory: String::new(),
            fully_idle: false,
            turn: None,
            pending_baseline: 0,
            pending_busy: false,
            pending_turn: false,
            approvals: MainApprovals::default(),
            usage: BTreeMap::new(),
            usage_length: 0,
            last_usage_index: None,
            generator_errors: BTreeMap::new(),
            pending_usage_baseline: 0,
            inputs: HashMap::new(),
            pending_messages: BTreeMap::new(),
            context_used: None,
            context_window: None,
            context_zones: Vec::new(),
            pending_manual_compact: false,
        }
    }
    async fn emit(&self, event: AgentEvent) {
        self.output.send(event).await;
    }
    async fn origin(&self, event: AgentEvent) {
        if let Some(turn) = &self.turn {
            self.emit(AgentEvent::Origin {
                turn_id: turn.id.clone(),
                agent_id: None,
                event: Box::new(event),
            })
            .await;
        }
    }
    async fn emit_main(&self, event: AgentEvent) {
        if self.turn.is_some() {
            self.origin(event).await;
        } else {
            self.emit(event).await;
        }
    }
    async fn finish_native_input(
        &mut self,
        request_id: &str,
        answers: &serde_json::Map<String, Value>,
        result: Result<(), RuntimeError>,
    ) {
        match result {
            Ok(()) => {
                self.inputs.remove(request_id);
                self.emit_main(AgentEvent::UserInputResolved {
                    request_id: request_id.to_owned(),
                    answers: answers.clone(),
                })
                .await;
            }
            Err(error) => {
                self.emit_main(AgentEvent::ControlDelivery {
                    request_id: request_id.to_owned(),
                    operation: "user_input".into(),
                    status: "failed".into(),
                    error: Some(json!({"code": error.code, "message": error.message})),
                })
                .await;
            }
        }
    }
    async fn finish_native_approval(
        &mut self,
        request_id: &str,
        decision: &ApprovalDecision,
        result: Result<(), RuntimeError>,
    ) {
        match result {
            Ok(()) => {
                self.approvals.complete_native_response(request_id, decision);
                self.emit_main(AgentEvent::ApprovalResolved {
                    request_id: request_id.to_owned(),
                    decision: decision.clone(),
                })
                .await;
            }
            Err(error) => {
                self.emit_main(AgentEvent::ControlDelivery {
                    request_id: request_id.to_owned(),
                    operation: "approval".into(),
                    status: "failed".into(),
                    error: Some(json!({"code": error.code, "message": error.message})),
                })
                .await;
            }
        }
    }
    async fn run(
        &mut self,
        commands: Receiver<SessionCommand>,
        updates: &mut tokio::sync::mpsc::Receiver<Result<Value, RuntimeError>>,
        initial: Value,
    ) -> Result<(), RuntimeError> {
        self.update(initial).await?;
        loop {
            tokio::select! {
                Some(update) = self.children.rx.recv() => self.children.update(update).await,
                update = updates.recv() => self.update(update.ok_or_else(||failure("Native subscription disappeared"))??).await?,
                event = self.inner.events.recv() => {
                    let event = event.map_err(|_|failure("ACP event stream closed"))?;
                    self.acp(event).await?;
                },
                command = commands.recv() => {
                    let Ok(command) = command else { break; };
                    if matches!(command,SessionCommand::Shutdown) { break; }
                    self.command(command).await?;
                }
            }
        }
        Ok(())
    }
    async fn command(&mut self, command: SessionCommand) -> Result<(), RuntimeError> {
        if let SessionCommand::RespondApproval { request_id, decision } = &command
            && self.children.approval(request_id, decision).await?
        { return Ok(()); }
        if let SessionCommand::RespondUserInput { request_id, answers } = &command
            && self.children.answer(request_id, answers).await?
        { return Ok(()); }
        match command {
            SessionCommand::RespondUserInput {
                ref request_id,
                ref answers,
            } if self.inputs.contains_key(request_id) => {
                let (index, questions) = self.inputs.get(request_id).unwrap();
                let index = *index;
                let responses: Vec<Value> = if answers.is_empty() {
                    Vec::new()
                } else {
                    questions.iter().enumerate().map(|(i, question)| {
                    let answer=answers.get(&i.to_string()).unwrap_or(&Value::Null);
                    let texts: Vec<&str>=answer.as_array().into_iter().flatten().filter_map(Value::as_str)
                        .chain(answer.as_str()).collect();
                    let options: Vec<&Value>=question["options"].as_array().into_iter().flatten().collect();
                    let selected: Vec<Value>=options.iter().filter(|v|texts.iter().any(|t|v["text"]==*t||v["id"]==*t)).map(|v|v["id"].clone()).collect();
                    let written: Vec<&str>=texts.into_iter().filter(|t|!options.iter().any(|v|v["text"]==*t||v["id"]==*t)).collect();
                    json!({"question":question["question"],"selectedOptionIds":selected,"writeInResponse":written.join("\n"),"skipped":answer.is_null()})
                }).collect()
                };
                let result = self
                    .native
                    .interact(
                        &self.trajectory,
                        index,
                        json!({"askQuestion":{"responses":responses,"cancelled":answers.is_empty()}}),
                    )
                    .await;
                self.finish_native_input(request_id, answers, result).await;
            }
            SessionCommand::RespondUserInput { ref request_id, .. }
                if request_id.starts_with("agy-question-") =>
            {
                self.emit_main(AgentEvent::ControlDelivery {
                    request_id: request_id.clone(),
                    operation: "user_input".into(),
                    status: "failed".into(),
                    error: Some(json!({
                        "code": "runtime.request_closed",
                        "message": "Native user input request is no longer active"
                    })),
                })
                .await;
            }
            SessionCommand::RespondApproval {
                request_id,
                decision,
            } => {
                if let Some(plan) = self.approvals.prepare_native_response(&request_id, &decision) {
                    match plan {
                        NativeResponsePlan::RouteToAcp {
                            acp_request_id,
                            decision,
                        } => {
                            self.inner
                                .commands
                                .send(SessionCommand::RespondApproval {
                                    request_id: acp_request_id,
                                    decision,
                                })
                                .await
                                .map_err(|_| failure("ACP control channel closed"))?;
                        }
                        NativeResponsePlan::AlreadyRouted => {}
                        NativeResponsePlan::CallNative { step_index } => {
                            let allow =
                                matches!(decision, ApprovalDecision::Option(ref id) if id == "allow");
                            let result = self
                                .native
                                .interact(
                                    &self.trajectory,
                                    step_index,
                                    json!({"permission":{"allow":allow,"persistGrants":{}}}),
                                )
                                .await;
                            self.finish_native_approval(&request_id, &decision, result)
                                .await;
                        }
                    }
                } else if request_id.starts_with("agy-native-") {
                    self.emit_main(AgentEvent::ControlDelivery {
                        request_id,
                        operation: "approval".into(),
                        status: "failed".into(),
                        error: Some(json!({
                            "code": "runtime.request_closed",
                            "message": "Native permission request is no longer active"
                        })),
                    })
                    .await;
                } else {
                    self.inner
                        .commands
                        .send(SessionCommand::RespondApproval {
                            request_id,
                            decision,
                        })
                        .await
                        .map_err(|_| failure("ACP control channel closed"))?;
                }
            }
            SessionCommand::Steer {
                request_id,
                text,
                attachments,
            } => {
                let can_steer = self.turn.as_ref().is_some_and(|turn| {
                    !matches!(
                        turn.end,
                        Some((TurnStatus::Interrupted | TurnStatus::Failed, _))
                    ) && !(self.fully_idle && turn.end.is_some())
                        && (turn.saw_busy || self.length > turn.baseline)
                });
                if !can_steer {
                    self.emit(AgentEvent::SteerRejected { request_id }).await;
                    return Ok(());
                }
                match self.native.steer(&request_id, &text, &attachments).await {
                    Ok(()) => {
                        self.fully_idle = false;
                        self.pending_busy = true;
                        if let Some(turn) = &mut self.turn {
                            turn.saw_busy = true;
                            turn.steers.insert(request_id.clone());
                        }
                        self.emit(AgentEvent::ControlDelivery {
                            request_id,
                            operation: "steer".into(),
                            status: "accepted".into(),
                            error: None,
                        })
                        .await;
                    }
                    Err(error) if error.code == "runtime.delivery_unknown" => {
                        if let Some(turn) = &mut self.turn {
                            turn.steers.insert(request_id.clone());
                            turn.uncertain_steers.insert(request_id.clone());
                        }
                        let detail = Some(json!({"code": error.code, "message": error.message}));
                        self.emit(AgentEvent::ControlDelivery {
                            request_id: request_id.clone(),
                            operation: "steer".into(),
                            status: "consumption_unknown".into(),
                            error: detail.clone(),
                        })
                        .await;
                        self.emit(AgentEvent::ControlDelivery {
                            request_id,
                            operation: "steer".into(),
                            status: "unknown".into(),
                            error: detail,
                        })
                        .await;
                    }
                    Err(error) => {
                        self.emit(AgentEvent::ControlDelivery {
                            request_id,
                            operation: "steer".into(),
                            status: "failed".into(),
                            error: Some(json!({"code": error.code, "message": error.message})),
                        })
                        .await;
                    }
                }
            }
            SessionCommand::StopBackgroundTask { task_id } => {
                self.children.cancel(task_id.as_deref()).await;
            }
            SessionCommand::Interrupt => {
                self.children.cancel(None).await;
                self.cancel_unconsumed_steers(false).await;
                self.native
                    .call(
                        "CancelCascadeInvocation",
                        json!({"cascadeId":self.native.session,"killBackgroundTasks":true}),
                    )
                    .await?;
                self.inner
                    .commands
                    .send(SessionCommand::Interrupt)
                    .await
                    .map_err(|_| failure("ACP control channel closed"))?;
                if let Some(turn) = &mut self.turn {
                    turn.end = Some((TurnStatus::Interrupted, None));
                }
            }
            command => {
                if let SessionCommand::SendTurn { ref text, .. } = command {
                    self.pending_baseline = self.length;
                    self.pending_busy = false;
                    self.pending_turn = true;
                    self.pending_usage_baseline = self.usage_length;
                    self.pending_manual_compact = text.trim() == "/compact";
                    self.steps.clear();
                    self.usage.clear();
                    self.last_usage_index = None;
                    self.generator_errors.clear();
                }
                self.inner
                    .commands
                    .send(command)
                    .await
                    .map_err(|_| failure("ACP control channel closed"))?;
            }
        }
        self.settle().await
    }
    async fn acp(&mut self, mut event: AgentEvent) -> Result<(), RuntimeError> {
        while let AgentEvent::Origin { event: inner, .. } = event {
            event = *inner;
        }
        match event {
            AgentEvent::TurnStarted { turn_id } => {
                self.pending_turn = false;
                self.turn = Some(Turn {
                    id: turn_id.clone(),
                    end: None,
                    baseline: self.pending_baseline,
                    items: HashMap::new(),
                    requested: HashSet::new(),
                    saw_busy: self.pending_busy,
                    usage_baseline: self.pending_usage_baseline,
                    rolled_usage: UsageCounts::default(),
                    steers: BTreeSet::new(),
                    uncertain_steers: HashSet::new(),
                    is_manual_compact: std::mem::take(&mut self.pending_manual_compact),
                    pre_compact_tokens: self.context_used,
                    compacted_tokens: None,
                    checkpoints: BTreeMap::new(),
                });
                self.emit(AgentEvent::TurnStarted { turn_id }).await;
                if self.context_used.is_some() || self.context_window.is_some() {
                    if !self.context_zones.is_empty() {
                        self.origin(AgentEvent::UsageDetail {
                            scope: "context_window".into(),
                            usage_id: String::new(),
                            usage: json!({ "zones": self.context_zones }),
                        })
                        .await;
                    }
                    self.origin(AgentEvent::TokenUsage(TokenUsage {
                        used_tokens: self.context_used,
                        context_window: self.context_window,
                        ..TokenUsage::default()
                    }))
                    .await;
                }
                self.publish().await?;
            }
            AgentEvent::TurnCompleted {
                turn_id,
                status,
                usage,
            } => {
                if self.turn.is_none()
                    || (status != TurnStatus::Completed
                        && self
                            .turn
                            .as_ref()
                            .is_some_and(|t| !t.saw_busy && self.length <= t.baseline))
                {
                    self.cancel_unconsumed_steers(true).await;
                    self.turn = None;
                    self.pending_turn = false;
                    self.approvals.clear_turn();
                    self.emit(AgentEvent::TurnCompleted {
                        turn_id,
                        status,
                        usage,
                    })
                    .await;
                    return Ok(());
                }
                if let Some(turn) = &mut self.turn {
                    if !matches!(turn.end, Some((TurnStatus::Interrupted, _))) {
                        turn.end = Some((status, usage));
                    }
                }
                self.publish().await?;
                self.settle().await?;
            }
            AgentEvent::ApprovalRequested(request) => match self.approvals.on_acp_requested(request) {
                AcpApprovalAction::Forward(request) => {
                    self.emit(AgentEvent::ApprovalRequested(request)).await;
                }
                AcpApprovalAction::Suppress => {}
                AcpApprovalAction::ReplyAndSuppress {
                    acp_request_id,
                    decision,
                } => {
                    self.inner
                        .commands
                        .send(SessionCommand::RespondApproval {
                            request_id: acp_request_id,
                            decision,
                        })
                        .await
                        .map_err(|_| failure("ACP control channel closed"))?;
                }
            },
            AgentEvent::ApprovalResolved {
                request_id,
                decision,
            } => match self.approvals.on_acp_resolved(request_id, decision) {
                AcpResolvedAction::Drop => {}
                AcpResolvedAction::Forward(event) => self.emit(event).await,
                AcpResolvedAction::EmitMain(event) => self.emit_main(event).await,
            },
            AgentEvent::ControlDelivery {
                request_id,
                operation,
                status,
                error,
            } if operation == "approval" => {
                match self
                    .approvals
                    .on_acp_delivery(request_id, operation, status, error)
                {
                    AcpDeliveryAction::Drop => {}
                    AcpDeliveryAction::Forward(event) => self.emit(event).await,
                    AcpDeliveryAction::EmitMain(event) => self.emit_main(event).await,
                }
            }
            AgentEvent::Delta { .. }
            | AgentEvent::ItemStarted(_)
            | AgentEvent::ItemUpdated(_)
            | AgentEvent::ItemCompleted(_)
            | AgentEvent::TokenUsage(_) => {}
            AgentEvent::SessionClosed { reason } => {
                return Err(failure(format!("ACP closed: {reason:?}")));
            }
            event => self.emit(event).await,
        }
        Ok(())
    }
    async fn update(&mut self, message: Value) -> Result<(), RuntimeError> {
        let update = &message["update"];
        if update["conversationId"] != self.native.session {
            return Err(failure("Native update belongs to a different conversation"));
        }
        self.trajectory = update["trajectoryId"]
            .as_str()
            .ok_or_else(|| failure("Missing native trajectory identity"))?
            .into();
        self.fully_idle = update["fullyIdle"].as_bool().unwrap_or(false);
        self.pending_busy |= !self.fully_idle;
        if let Some(turn) = &mut self.turn {
            if !self.fully_idle {
                turn.saw_busy = true;
            }
        }
        if let Some(patch) = update.get("pendingAgentMessagesUpdate") {
            apply_pending_messages_patch(&mut self.pending_messages, patch)?;
        }
        let patch = &update["mainTrajectoryUpdate"]["stepsUpdate"];
        if let Some(length) = patch["totalLength"].as_u64() {
            self.length = length as usize;
        }
        if let (Some(indices), Some(steps)) =
            (patch["indices"].as_array(), patch["steps"].as_array())
        {
            if indices.len() != steps.len() {
                return Err(failure("Native step indices and payloads differ"));
            }
            for (index, step) in indices.iter().zip(steps) {
                let index = index
                    .as_u64()
                    .ok_or_else(|| failure("Invalid native step index"))?
                    as usize;
                self.length = self.length.max(index + 1);
                self.steps.insert(index, step.clone());
            }
        }
        let patch = &update["mainTrajectoryUpdate"]["generatorMetadatasUpdate"];
        if let Some(length) = patch["totalLength"].as_u64() {
            self.usage_length = length as usize;
        }
        if let (Some(indices), Some(values)) = (
            patch["indices"].as_array(),
            patch["generatorMetadatas"].as_array(),
        ) {
            if indices.len() != values.len() {
                return Err(failure("Native usage indices and payloads differ"));
            }
            let usage_baseline = self
                .turn
                .as_ref()
                .map_or(self.pending_usage_baseline, |t| t.usage_baseline);
            for (index, value) in indices.iter().zip(values) {
                let index = index
                    .as_u64()
                    .ok_or_else(|| failure("Invalid usage index"))?
                    as usize;
                self.usage_length = self.usage_length.max(index + 1);
                self.last_usage_index = Some(self.last_usage_index.map_or(index, |prev| prev.max(index)));
                if index >= usage_baseline {
                    self.usage
                        .insert(index, UsageCounts::from_value(&value["chatModel"]["usage"]));
                }
            }
            if self.usage.len() > MAX_USAGE_ENTRIES {
                while self.usage.len() > MAX_USAGE_ENTRIES {
                    if let Some((&oldest_idx, _)) = self.usage.first_key_value() {
                        if let Some(removed) = self.usage.remove(&oldest_idx)
                            && let Some(turn) = &mut self.turn
                            && oldest_idx >= turn.usage_baseline
                        {
                            turn.rolled_usage.add_assign(removed);
                        }
                    } else {
                        break;
                    }
                }
            }
        }
        if let Some(context) = update.get("contextWindowUsage") {
            let prev_used = self.context_used;
            let window = u64_field(context, "maxContextTokens");
            let used = u64_field(context, "estimatedTokensUsed")
                .or_else(|| window.filter(|_| self.context_used.is_none()).map(|_| 0));
            if used.is_some() {
                self.context_used = used;
            }
            if window.is_some() {
                self.context_window = window;
            }
            if let Some(groups) = context["tokenGroups"].as_array() {
                self.context_zones = groups
                    .iter()
                    .filter_map(|group| {
                        let label = group["name"].as_str()?.trim();
                        if label.is_empty() {
                            return None;
                        }
                        let tokens = u64_field(group, "numTokens").unwrap_or(0);
                        Some(json!({ "label": label, "tokens": tokens }))
                    })
                    .collect();
            }
            if let Some(turn) = &mut self.turn {
                if context["estimatedAfterCompaction"] == true {
                    if turn.pre_compact_tokens.is_none() {
                        turn.pre_compact_tokens = prev_used;
                    }
                    turn.compacted_tokens = used.or(self.context_used);
                } else if turn.checkpoints.values().all(|cp| cp.completed_emitted) {
                    if used.is_some() {
                        turn.pre_compact_tokens = used;
                    }
                    turn.compacted_tokens = None;
                }
            }
            if !self.context_zones.is_empty() {
                self.origin(AgentEvent::UsageDetail {
                    scope: "context_window".into(),
                    usage_id: String::new(),
                    usage: json!({ "zones": self.context_zones }),
                })
                .await;
            }
            self.origin(AgentEvent::TokenUsage(TokenUsage {
                used_tokens: self.context_used,
                context_window: self.context_window,
                ..TokenUsage::default()
            }))
            .await;
        }
        self.publish().await?;
        self.settle().await
    }
    async fn publish(&mut self) -> Result<(), RuntimeError> {
        if let Some(turn) = &self.turn {
            self.children.discover(&self.native, &self.steps, &turn.id, None).await?;
        }

        let withdrawn: Vec<String> = self
            .inputs
            .iter()
            .filter(|(_, (index, _))| !self.steps.get(index).is_some_and(question_pending))
            .map(|(id, _)| id.clone())
            .collect();
        for request_id in withdrawn {
            self.inputs.remove(&request_id);
            self.emit_main(AgentEvent::UserInputResolved {
                request_id,
                answers: serde_json::Map::new(),
            })
            .await;
        }
        for (request_id, shadow_acp) in self.approvals.withdraw_settled(&self.steps) {
            if let Some(acp_request_id) = shadow_acp {
                let _ = self
                    .inner
                    .commands
                    .send(SessionCommand::RespondApproval {
                        request_id: acp_request_id,
                        decision: ApprovalDecision::Cancel,
                    })
                    .await;
            }
            self.emit_main(AgentEvent::ApprovalResolved {
                request_id,
                decision: ApprovalDecision::Cancel,
            })
            .await;
        }
        let Some(turn) = &mut self.turn else {
            let keep_from = if self.pending_busy || self.pending_turn {
                self.pending_baseline
            } else {
                usize::MAX
            };
            self.steps
                .retain(|&idx, step| idx >= keep_from || !step_terminal(step));
            return Ok(());
        };
        let mut events = Vec::new();
        for (&index, step) in self.steps.range(turn.baseline..) {
            if step["type"] == "CORTEX_STEP_TYPE_USER_INPUT" {
                if let Some(cid) = step["userInput"]["clientMessageId"].as_str()
                    && turn.steers.remove(cid)
                {
                    turn.uncertain_steers.remove(cid);
                    events.push(AgentEvent::SteerAccepted {
                        request_id: cid.to_owned(),
                    });
                }
                if step["userInput"]["items"].as_array().is_some_and(|items| {
                    items.len() == 1
                        && items[0]["text"]
                            .as_str()
                            .is_some_and(|text| text.trim() == "/compact")
                }) {
                    turn.is_manual_compact = true;
                }
            }
            if step["type"] == "CORTEX_STEP_TYPE_CHECKPOINT"
                && step["checkpoint"]["intentOnly"] != true
                && step["checkpoint"]["intent_only"] != true
            {
                let trigger = if turn.is_manual_compact { "manual" } else { "auto" };
                let cp = turn.checkpoints.entry(index).or_default();
                if !cp.started_emitted {
                    cp.started_emitted = true;
                    events.push(AgentEvent::ContextCompacted(Compaction {
                        in_progress: true,
                        trigger: Some(trigger.into()),
                        pre_tokens: turn.pre_compact_tokens,
                        ..Compaction::default()
                    }));
                }
                if let Some(summary) = step["checkpoint"]["sessionSummary"]
                    .as_str()
                    .or_else(|| step["checkpoint"]["session_summary"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cp.summary = Some(summary.to_owned());
                }
                if cp.duration_ms.is_none()
                    && let (Some(start), Some(end)) = (
                        step["metadata"]["startedAt"]
                            .as_str()
                            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()),
                        step["metadata"]["completedAt"]
                            .as_str()
                            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()),
                    )
                    && let Ok(ms) = u64::try_from((end - start).num_milliseconds())
                {
                    cp.duration_ms = Some(ms);
                }
                cp.terminal_status = match step["status"].as_str() {
                    Some("CORTEX_STEP_STATUS_DONE") => Some("completed"),
                    Some("CORTEX_STEP_STATUS_CANCELED" | "CORTEX_STEP_STATUS_INTERRUPTED") => {
                        Some("interrupted")
                    }
                    Some("CORTEX_STEP_STATUS_ERROR" | "CORTEX_STEP_STATUS_HALTED") => {
                        Some("failed")
                    }
                    _ => None,
                };
                if !cp.completed_emitted
                    && let Some(st) = cp.terminal_status
                    && (st != "completed" || turn.compacted_tokens.is_some())
                {
                    cp.completed_emitted = true;
                    let post_tokens = (st == "completed").then_some(turn.compacted_tokens).flatten();
                    let dropped_tokens = match (turn.pre_compact_tokens, post_tokens) {
                        (Some(pre), Some(post)) if pre >= post => Some(pre - post),
                        _ => None,
                    };
                    events.push(AgentEvent::ContextCompacted(Compaction {
                        in_progress: false,
                        status: Some(st.into()),
                        trigger: Some(trigger.into()),
                        pre_tokens: turn.pre_compact_tokens,
                        post_tokens,
                        dropped_tokens,
                        duration_ms: cp.duration_ms,
                        summary: cp.summary.clone(),
                        message: None,
                    }));
                }
            }
            for (id, content, done) in items(index, step)? {
                let digest = children::item_digest(&content, done);
                if turn
                    .items
                    .get(&id)
                    .is_some_and(|&previous| previous == digest)
                {
                    continue;
                }
                let existed = turn.items.insert(id.clone(), digest).is_some();
                let item = ThreadItem {
                    id,
                    parent_item_id: None,
                    content,
                };
                events.push(if done {
                    AgentEvent::ItemCompleted(item)
                } else if existed {
                    AgentEvent::ItemUpdated(item)
                } else {
                    AgentEvent::ItemStarted(item)
                });
            }
            if turn.end.is_some()
                && permission_pending(step)
                && !turn.requested.contains(&index)
            {
                let call_id = step["metadata"]["toolCall"]["id"].as_str();
                if self.approvals.is_call_claimed(call_id) {
                    turn.requested.insert(index);
                } else {
                    let request =
                        children::permission_request(step, &self.trajectory, index, &turn.id, None)?;
                    turn.requested.insert(index);
                    self.approvals.register_native(
                        request.id.clone(),
                        index,
                        request.tool_call_id.clone(),
                    );
                    events.push(AgentEvent::ApprovalRequested(request));
                }
            }
            if turn.end.is_some() && question_pending(step) && !turn.requested.contains(&index) {
                let raw = step["requestedInteraction"]["askQuestion"]["questions"]
                    .as_array()
                    .ok_or_else(|| failure("Missing native questions"))?
                    .clone();
                let questions = raw
                    .iter()
                    .enumerate()
                    .map(|(i, q)| UserInputQuestion {
                        id: i.to_string(),
                        header: String::new(),
                        question: q["question"].as_str().unwrap_or("").into(),
                        options: q["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|o| agent::UserInputOption {
                                label: o["text"].as_str().unwrap_or("").into(),
                                description: String::new(),
                            })
                            .collect(),
                        multi_select: q["isMultiSelect"].as_bool().unwrap_or(false),
                        prefill: None,
                        contract: None,
                    })
                    .collect();
                let request_id = format!("agy-question-{}-{index}", self.trajectory);
                self.inputs.insert(request_id.clone(), (index, raw));
                turn.requested.insert(index);
                events.push(AgentEvent::UserInputRequested {
                    request_id,
                    questions,
                    delivery: UserInputDelivery::Blocking,
                });
            }
            if turn.end.is_some()
                && unsupported_interaction(step)
                && !turn.requested.contains(&index)
            {
                return Err(failure(format!(
                    "Unsupported native interaction at step {index}: {}",
                    step["requestedInteraction"]
                )));
            }
        }
        let baseline = turn.baseline;
        let pending_checkpoints: HashSet<usize> = turn
            .checkpoints
            .iter()
            .filter(|(_, cp)| !cp.completed_emitted)
            .map(|(&idx, _)| idx)
            .collect();
        self.steps.retain(|&idx, step| {
            !step_terminal(step) || (idx >= baseline && pending_checkpoints.contains(&idx))
        });
        for event in events {
            self.origin(event).await;
        }
        Ok(())
    }
    async fn cancel_unconsumed_steers(&mut self, final_settle: bool) {
        let Some(ids) = self
            .turn
            .as_ref()
            .map(|turn| turn.steers.iter().cloned().collect::<Vec<_>>())
        else {
            return;
        };
        let mut emitted = Vec::new();
        for request_id in ids {
            let matched: Vec<(usize, String)> = self
                .pending_messages
                .iter()
                .filter(|(_, message)| matches_steer_payload(message, &request_id))
                .filter_map(|(&index, message)| {
                    message["id"].as_str().map(|id| (index, id.to_owned()))
                })
                .collect();
            if !matched.is_empty() {
                let mut error = None;
                for (index, id) in matched {
                    match self
                        .native
                        .call(
                            "DeleteAgentMessage",
                            json!({"messageId": id, "recipient": self.native.session}),
                        )
                        .await
                    {
                        Ok(_) => {
                            self.pending_messages.remove(&index);
                        }
                        Err(err) => error = Some(err),
                    }
                }
                if let Some(turn) = &mut self.turn {
                    turn.steers.remove(&request_id);
                    turn.uncertain_steers.remove(&request_id);
                }
                if let Some(err) = error {
                    emitted.push(AgentEvent::ControlDelivery {
                        request_id,
                        operation: "steer".into(),
                        status: "consumption_unknown".into(),
                        error: Some(json!({"code": err.code, "message": err.message})),
                    });
                } else {
                    emitted.push(AgentEvent::SteerRejected { request_id });
                }
            } else if final_settle {
                let uncertain = self
                    .turn
                    .as_ref()
                    .is_some_and(|turn| turn.uncertain_steers.contains(&request_id))
                    || self
                        .pending_messages
                        .values()
                        .any(|message| message["sender"] == "user");
                if let Some(turn) = &mut self.turn {
                    turn.steers.remove(&request_id);
                    turn.uncertain_steers.remove(&request_id);
                }
                if uncertain {
                    emitted.push(AgentEvent::ControlDelivery {
                        request_id,
                        operation: "steer".into(),
                        status: "consumption_unknown".into(),
                        error: Some(json!({
                            "code": "agy.steer_consumption_unknown",
                            "message": "Turn ended with unverified pending user message state"
                        })),
                    });
                } else {
                    emitted.push(AgentEvent::SteerRejected { request_id });
                }
            }
        }
        for event in emitted {
            self.emit(event).await;
        }
    }
    async fn settle(&mut self) -> Result<(), RuntimeError> {
        let ready = self.fully_idle
            && self.inputs.is_empty()
            && self.turn.as_ref().is_some_and(|t| {
                t.saw_busy
                    && match &t.end {
                        Some((TurnStatus::Completed, _)) => {
                            t.steers.is_empty()
                                || t.steers.iter().all(|id| {
                                    t.uncertain_steers.contains(id)
                                        || self
                                            .pending_messages
                                            .values()
                                            .any(|m| matches_steer_payload(m, id))
                                })
                        }
                        Some(_) => true,
                        None => false,
                    }
            });
        if !ready {
            return Ok(());
        }
        self.cancel_unconsumed_steers(true).await;
        let mut pending_compactions = Vec::new();
        if let Some(turn) = &mut self.turn {
            let trigger = if turn.is_manual_compact { "manual" } else { "auto" };
            let fallback_post = turn.compacted_tokens.or(self.context_used);
            for cp in turn.checkpoints.values_mut() {
                if !cp.completed_emitted
                    && let Some(st) = cp.terminal_status
                {
                    cp.completed_emitted = true;
                    let post_tokens = (st == "completed").then_some(fallback_post).flatten();
                    let dropped_tokens = match (turn.pre_compact_tokens, post_tokens) {
                        (Some(pre), Some(post)) if pre >= post => Some(pre - post),
                        _ => None,
                    };
                    pending_compactions.push(AgentEvent::ContextCompacted(Compaction {
                        in_progress: false,
                        status: Some(st.into()),
                        trigger: Some(trigger.into()),
                        pre_tokens: turn.pre_compact_tokens,
                        post_tokens,
                        dropped_tokens,
                        duration_ms: cp.duration_ms,
                        summary: cp.summary.clone(),
                        message: None,
                    }));
                }
            }
        }
        for event in pending_compactions {
            self.origin(event).await;
        }
        for (request_id, decision, shadow_acp) in self.approvals.drain_for_settle() {
            if let Some(acp_request_id) = shadow_acp {
                let _ = self
                    .inner
                    .commands
                    .send(SessionCommand::RespondApproval {
                        request_id: acp_request_id,
                        decision: ApprovalDecision::Cancel,
                    })
                    .await;
            }
            self.emit_main(AgentEvent::ApprovalResolved {
                request_id,
                decision,
            })
            .await;
        }
        let turn = self.turn.take().unwrap();
        let (mut status, mut usage) = turn.end.unwrap();
        let last_usage_idx = self
            .usage
            .last_key_value()
            .map(|(&last, _)| last)
            .or(self.last_usage_index);
        if let Some((&index, error)) = self.generator_errors.last_key_value()
            && last_usage_idx.is_none_or(|last| index >= last)
        {
            status = TurnStatus::Failed;
            self.emit(AgentEvent::TurnFailed {
                code: "agy.native_generation_failed".into(),
                message: error.to_string(),
            })
            .await;
        }
        let mut total_usage = turn.rolled_usage;
        for (_, counts) in self.usage.range(turn.usage_baseline..) {
            total_usage.add_assign(*counts);
        }
        if total_usage.has_input {
            let input = total_usage.input;
            let output = total_usage.output;
            let cache = total_usage.cache_read;
            usage = Some(TokenUsage {
                input_tokens: Some(input),
                output_tokens: Some(output),
                cached_input_tokens: Some(cache),
                reasoning_tokens: Some(total_usage.thinking),
                turn_processed_tokens: Some(input.saturating_add(output).saturating_add(cache)),
                used_tokens: self.context_used,
                context_window: self.context_window,
                ..TokenUsage::default()
            });
        } else if let Some(ref mut u) = usage {
            if self.context_used.is_some() {
                u.used_tokens = self.context_used;
            }
            if self.context_window.is_some() {
                u.context_window = self.context_window;
            }
        } else if self.context_used.is_some() || self.context_window.is_some() {
            usage = Some(TokenUsage {
                used_tokens: self.context_used,
                context_window: self.context_window,
                ..TokenUsage::default()
            });
        }
        self.emit(AgentEvent::TurnCompleted {
            turn_id: turn.id,
            status,
            usage,
        })
        .await;
        self.approvals.clear_turn();
        self.pending_turn = false;
        self.inputs.clear();
        self.usage.clear();
        self.last_usage_index = None;
        self.steps.retain(|_, step| !step_terminal(step));
        while self.generator_errors.len() > 64 {
            if let Some(&first) = self.generator_errors.keys().next() {
                self.generator_errors.remove(&first);
            } else {
                break;
            }
        }
        Ok(())
    }
}

fn arguments(call: &Value) -> Result<Value, RuntimeError> {
    match call["argumentsJson"].as_str() {
        Some(value) => {
            serde_json::from_str(value).map_err(|e| failure(format!("Native tool arguments: {e}")))
        }
        None => Ok(json!({})),
    }
}
fn items(index: usize, step: &Value) -> Result<Vec<(String, ItemContent, bool)>, RuntimeError> {
    let status = step["status"].as_str().unwrap_or("");
    let done = matches!(
        status,
        "CORTEX_STEP_STATUS_DONE"
            | "CORTEX_STEP_STATUS_ERROR"
            | "CORTEX_STEP_STATUS_CANCELED"
            | "CORTEX_STEP_STATUS_INTERRUPTED"
            | "CORTEX_STEP_STATUS_HALTED"
            | "CORTEX_STEP_STATUS_CLEARED"
    );
    let item_status = match status {
        "CORTEX_STEP_STATUS_DONE" => ItemStatus::Completed,
        "CORTEX_STEP_STATUS_ERROR" | "CORTEX_STEP_STATUS_HALTED" => ItemStatus::Failed,
        "CORTEX_STEP_STATUS_CANCELED" | "CORTEX_STEP_STATUS_INTERRUPTED" => ItemStatus::Interrupted,
        "CORTEX_STEP_STATUS_CLEARED" => ItemStatus::Declined,
        _ => ItemStatus::InProgress,
    };
    let mut result = Vec::new();
    if step["type"] == "CORTEX_STEP_TYPE_PLANNER_RESPONSE" {
        for (field, kind) in [("thinking", true), ("response", false)] {
            let text = step["plannerResponse"][field].as_str().unwrap_or("");
            if !text.is_empty() {
                result.push((
                    format!("agy-{index}-{field}"),
                    if kind {
                        ItemContent::Reasoning { text: text.into() }
                    } else {
                        ItemContent::AssistantMessage { text: text.into() }
                    },
                    done,
                ));
            }
        }
    } else if step["metadata"]["toolCall"].is_object() {
        let call = &step["metadata"]["toolCall"];
        let id = call["id"]
            .as_str()
            .ok_or_else(|| failure("Native tool has no call id"))?
            .to_owned();
        let name = call["name"]
            .as_str()
            .ok_or_else(|| failure("Native tool has no name"))?;
        let input = arguments(call)?;
        let content = if step["runCommand"].is_object() {
            let command = &step["runCommand"];
            ItemContent::CommandExecution {
                command: command["commandLine"].as_str().unwrap_or("").into(),
                output: command["combinedOutput"]["full"]
                    .as_str()
                    .unwrap_or("")
                    .into(),
                exit_code: command["exitCode"].as_i64().map(|v| v as i32),
                status: item_status,
            }
        } else if step["codeAction"]["actionResult"]["edit"].is_object() {
            let edit = &step["codeAction"]["actionResult"]["edit"];
            let uri = edit["absoluteUri"]
                .as_str()
                .ok_or_else(|| failure("File edit has no absolute URI"))?;
            let path = reqwest::Url::parse(uri)
                .ok()
                .and_then(|u| u.to_file_path().ok())
                .ok_or_else(|| failure("Invalid native file URI"))?;
            let diff = edit["diff"]["unifiedDiff"]["lines"]
                .as_array()
                .map(|lines| {
                    lines
                        .iter()
                        .map(|line| {
                            let prefix = match line["type"].as_str() {
                                Some("UNIFIED_DIFF_LINE_TYPE_INSERT") => "+",
                                Some("UNIFIED_DIFF_LINE_TYPE_DELETE") => "-",
                                _ => " ",
                            };
                            format!("{prefix}{}\n", line["text"].as_str().unwrap_or(""))
                        })
                        .collect::<String>()
                });
            ItemContent::FileChange {
                changes: vec![agent::FileChange {
                    path: path.to_string_lossy().into_owned(),
                    kind: if edit["createFile"] == true {
                        agent::FileChangeKind::Create
                    } else if edit["deleteFile"] == true {
                        agent::FileChangeKind::Delete
                    } else {
                        agent::FileChangeKind::Modify
                    },
                    diff,
                }],
                status: item_status,
            }
        } else {
            let native_error = (item_status == ItemStatus::Failed)
                .then(|| step["error"]["fullError"].as_str())
                .flatten()
                .filter(|error| !error.is_empty());
            let output = native_error.map(str::to_owned).or_else(|| {
                step["viewFile"]
                    .get("content")
                    .or_else(|| step["generic"].get("output"))
                    .or_else(|| step["generic"].get("result"))
                    .or_else(|| {
                        step["invokeSubagent"]
                            .get("results")
                            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                    })
                    .map(|value| value.as_str().map_or_else(|| value.to_string(), str::to_owned))
            });
            ItemContent::ToolCall {
                presentation: None,
                image_reads: Vec::new(),
                name: name.into(),
                input,
                output,
                status: item_status,
            }
        };
        result.push((id, content, done));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_actor_with_base(
        base: String,
    ) -> (
        Actor,
        Receiver<SessionCommand>,
        Receiver<AgentEvent>,
        Sender<AgentEvent>,
    ) {
        let (inner_cmd_tx, inner_cmd_rx) = smol::channel::bounded(32);
        let (inner_ev_tx, inner_ev_rx) = smol::channel::bounded(32);
        let (out_tx, out_rx) = smol::channel::bounded(256);
        let native = Native {
            client: crate::network_proxy::direct_client_builder()
                .build()
                .unwrap(),
            base,
            session: "conv-1".into(),
        };
        let inner = SessionHandle {
            provider: ProviderKind::Acp,
            commands: inner_cmd_tx,
            events: inner_ev_rx,
        };
        let actor = Actor::new(native, inner, out_tx);
        (actor, inner_cmd_rx, out_rx, inner_ev_tx)
    }

    fn test_actor() -> (
        Actor,
        Receiver<SessionCommand>,
        Receiver<AgentEvent>,
        Sender<AgentEvent>,
    ) {
        test_actor_with_base(
            "http://127.0.0.1:1/exa.language_server_pb.LanguageServerService/".into(),
        )
    }

    fn drain_raw_events(rx: &Receiver<AgentEvent>) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }

    fn drain_events(rx: &Receiver<AgentEvent>) -> Vec<AgentEvent> {
        drain_raw_events(rx)
            .into_iter()
            .map(|event| match event {
                AgentEvent::Origin { event, .. } => *event,
                other => other,
            })
            .collect()
    }

    fn state_update(trajectory: &str, fully_idle: bool, indices: Vec<usize>, steps: Vec<Value>) -> Value {
        json!({
            "update": {
                "conversationId": "conv-1",
                "trajectoryId": trajectory,
                "fullyIdle": fully_idle,
                "mainTrajectoryUpdate": {
                    "stepsUpdate": {
                        "totalLength": indices.iter().max().map_or(0, |v| v + 1),
                        "indices": indices,
                        "steps": steps,
                    }
                }
            }
        })
    }

    fn permission_step(call_id: &str, status: &str) -> Value {
        json!({
            "status": status,
            "metadata": {
                "toolCall": {
                    "id": call_id,
                    "name": "run_command",
                    "argumentsJson": "{\"CommandLine\":\"echo hi\"}"
                }
            },
            "requestedInteraction": {
                "permission": {
                    "resource": {
                        "action": "command",
                        "target": "echo hi"
                    },
                    "actionDescription": "Echo hi"
                }
            }
        })
    }

    fn question_step(status: &str) -> Value {
        json!({
            "status": status,
            "requestedInteraction": {
                "askQuestion": {
                    "questions": [
                        {
                            "question": "Proceed?",
                            "isMultiSelect": false,
                            "options": [
                                { "id": "yes", "text": "Yes" }
                            ]
                        }
                    ]
                }
            }
        })
    }

    fn acp_request(id: &str, call_id: &str, allow_id: &str) -> ApprovalRequest {
        ApprovalRequest {
            native_execution: None,
            tool_call_id: Some(call_id.into()),
            id: id.into(),
            turn_id: None,
            parent_item_id: None,
            kind: ApprovalKind::ExecCommand {
                command: "echo hi".into(),
                cwd: None,
                reason: None,
            },
            options: vec![
                ApprovalOption {
                    id: allow_id.into(),
                    label: "Allow".into(),
                    kind: ApprovalOptionKind::AllowOnce,
                },
                ApprovalOption {
                    id: "reject-once".into(),
                    label: "Deny".into(),
                    kind: ApprovalOptionKind::RejectOnce,
                },
            ],
        }
    }

    async fn start_yielded_turn(actor: &mut Actor, out_rx: &Receiver<AgentEvent>) {
        actor
            .acp(AgentEvent::TurnStarted {
                turn_id: "turn-1".into(),
            })
            .await
            .unwrap();
        actor
            .update(state_update("traj-1", false, vec![], vec![]))
            .await
            .unwrap();
        actor
            .acp(AgentEvent::TurnCompleted {
                turn_id: "turn-1".into(),
                status: TurnStatus::Completed,
                usage: None,
            })
            .await
            .unwrap();
        let _ = drain_events(out_rx);
    }

    #[tokio::test]
    async fn acp_first_approval_suppresses_native_duplicate_and_stale_replay() {
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) = test_actor();
        start_yielded_turn(&mut actor, &out_rx).await;

        actor
            .acp(AgentEvent::ApprovalRequested(acp_request(
                "acp-approval-322",
                "call_8785",
                "allow",
            )))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], AgentEvent::ApprovalRequested(req) if req.id == "acp-approval-322"));

        actor
            .update(state_update(
                "traj-1",
                false,
                vec![1185],
                vec![permission_step("call_8785", "CORTEX_STEP_STATUS_WAITING")],
            ))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert!(!events
            .iter()
            .any(|ev| matches!(ev, AgentEvent::ApprovalRequested(_))));

        actor
            .acp(AgentEvent::ApprovalResolved {
                request_id: "acp-approval-322".into(),
                decision: ApprovalDecision::Option("allow".into()),
            })
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AgentEvent::ApprovalResolved { request_id, .. } if request_id == "acp-approval-322"
        ));

        actor
            .update(state_update(
                "traj-1",
                false,
                vec![1185],
                vec![permission_step("call_8785", "CORTEX_STEP_STATUS_WAITING")],
            ))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert!(!events
            .iter()
            .any(|ev| matches!(ev, AgentEvent::ApprovalRequested(_))));

        actor
            .update(state_update(
                "traj-1",
                true,
                vec![1185],
                vec![json!({"status": "CORTEX_STEP_STATUS_DONE"})],
            ))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert!(events
            .iter()
            .any(|ev| matches!(ev, AgentEvent::TurnCompleted { status: TurnStatus::Completed, .. })));
    }

    #[tokio::test]
    async fn native_first_approval_shadows_late_acp_and_routes_once() {
        let (mut actor, inner_cmd_rx, out_rx, _inner_ev_tx) = test_actor();
        start_yielded_turn(&mut actor, &out_rx).await;

        actor
            .update(state_update(
                "traj-1",
                false,
                vec![1079],
                vec![permission_step("call_9588", "CORTEX_STEP_STATUS_WAITING")],
            ))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::ApprovalRequested(req) if req.id == "agy-native-traj-1-1079"
        )));

        actor
            .acp(AgentEvent::ApprovalRequested(acp_request(
                "acp-approval-294",
                "call_9588",
                "allow-once",
            )))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert!(!events
            .iter()
            .any(|ev| matches!(ev, AgentEvent::ApprovalRequested(_))));

        actor
            .command(SessionCommand::RespondApproval {
                request_id: "agy-native-traj-1-1079".into(),
                decision: ApprovalDecision::Option("allow".into()),
            })
            .await
            .unwrap();
        let cmd = inner_cmd_rx.try_recv().unwrap();
        assert!(matches!(
            cmd,
            SessionCommand::RespondApproval {
                request_id,
                decision: ApprovalDecision::Option(option_id)
            } if request_id == "acp-approval-294" && option_id == "allow-once"
        ));

        actor
            .acp(AgentEvent::ApprovalResolved {
                request_id: "acp-approval-294".into(),
                decision: ApprovalDecision::Option("allow-once".into()),
            })
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AgentEvent::ApprovalResolved {
                request_id,
                decision: ApprovalDecision::Option(option_id)
            } if request_id == "agy-native-traj-1-1079" && option_id == "allow"
        ));
    }

    #[tokio::test]
    async fn very_late_acp_after_native_resolution_replies_and_suppresses() {
        let (mut actor, inner_cmd_rx, out_rx, _inner_ev_tx) = test_actor();
        start_yielded_turn(&mut actor, &out_rx).await;

        actor
            .update(state_update(
                "traj-1",
                false,
                vec![1080],
                vec![permission_step("call_late", "CORTEX_STEP_STATUS_WAITING")],
            ))
            .await
            .unwrap();
        let _ = drain_events(&out_rx);

        actor
            .finish_native_approval(
                "agy-native-traj-1-1080",
                &ApprovalDecision::Option("allow".into()),
                Ok(()),
            )
            .await;
        let events = drain_events(&out_rx);
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::ApprovalResolved { request_id, .. } if request_id == "agy-native-traj-1-1080"
        )));

        actor
            .acp(AgentEvent::ApprovalRequested(acp_request(
                "acp-approval-295",
                "call_late",
                "allow-once",
            )))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert!(events.is_empty());

        let cmd = inner_cmd_rx.try_recv().unwrap();
        assert!(matches!(
            cmd,
            SessionCommand::RespondApproval {
                request_id,
                decision: ApprovalDecision::Option(option_id)
            } if request_id == "acp-approval-295" && option_id == "allow-once"
        ));

        actor
            .acp(AgentEvent::ApprovalResolved {
                request_id: "acp-approval-295".into(),
                decision: ApprovalDecision::Option("allow-once".into()),
            })
            .await
            .unwrap();
        assert!(drain_events(&out_rx).is_empty());
    }

    #[tokio::test]
    async fn native_interact_failure_emits_control_delivery_without_closing_turn() {
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) = test_actor();
        start_yielded_turn(&mut actor, &out_rx).await;

        actor
            .update(state_update(
                "traj-1",
                false,
                vec![1185, 1186],
                vec![
                    permission_step("call_1185", "CORTEX_STEP_STATUS_WAITING"),
                    question_step("CORTEX_STEP_STATUS_WAITING"),
                ],
            ))
            .await
            .unwrap();
        let _ = drain_events(&out_rx);

        actor
            .finish_native_approval(
                "agy-native-traj-1-1185",
                &ApprovalDecision::Option("allow".into()),
                Err(failure(
                    "HandleCascadeUserInteraction: HTTP 500 Internal Server Error: {\"code\":\"unknown\",\"message\":\"input not registered for step 1185\"}",
                )),
            )
            .await;
        actor
            .finish_native_input(
                "agy-question-traj-1-1186",
                &serde_json::Map::new(),
                Err(failure(
                    "HandleCascadeUserInteraction: HTTP 500 Internal Server Error: {\"code\":\"unknown\",\"message\":\"input not registered for step 1186\"}",
                )),
            )
            .await;

        assert!(actor.turn.is_some());
        let events = drain_events(&out_rx);
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::ControlDelivery { request_id, operation, status, .. }
                if request_id == "agy-native-traj-1-1185" && operation == "approval" && status == "failed"
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::ControlDelivery { request_id, operation, status, .. }
                if request_id == "agy-question-traj-1-1186" && operation == "user_input" && status == "failed"
        )));

        actor
            .update(state_update(
                "traj-1",
                false,
                vec![1185, 1186],
                vec![
                    json!({"status": "CORTEX_STEP_STATUS_DONE"}),
                    json!({"status": "CORTEX_STEP_STATUS_DONE"}),
                ],
            ))
            .await
            .unwrap();
        let events = drain_events(&out_rx);
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::ApprovalResolved { request_id, decision: ApprovalDecision::Cancel }
                if request_id == "agy-native-traj-1-1185"
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::UserInputResolved { request_id, answers }
                if request_id == "agy-question-traj-1-1186" && answers.is_empty()
        )));
    }

    #[tokio::test]
    async fn stale_native_approval_and_input_commands_fail_fast_instead_of_forwarding_to_acp() {
        let (mut actor, inner_cmd_rx, out_rx, _inner_ev_tx) = test_actor();
        start_yielded_turn(&mut actor, &out_rx).await;

        actor
            .command(SessionCommand::RespondApproval {
                request_id: "agy-native-traj-1-999".into(),
                decision: ApprovalDecision::Option("allow".into()),
            })
            .await
            .unwrap();
        actor
            .command(SessionCommand::RespondUserInput {
                request_id: "agy-question-traj-1-998".into(),
                answers: serde_json::Map::new(),
            })
            .await
            .unwrap();

        assert!(inner_cmd_rx.try_recv().is_err());
        let events = drain_events(&out_rx);
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::ControlDelivery {
                request_id,
                operation,
                status,
                error: Some(err)
            } if request_id == "agy-native-traj-1-999"
                && operation == "approval"
                && status == "failed"
                && err["code"] == "runtime.request_closed"
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            AgentEvent::ControlDelivery {
                request_id,
                operation,
                status,
                error: Some(err)
            } if request_id == "agy-question-traj-1-998"
                && operation == "user_input"
                && status == "failed"
                && err["code"] == "runtime.request_closed"
        )));
    }

    #[tokio::test]
    async fn terminal_step_with_permission_is_neither_requested_nor_unsupported() {
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) = test_actor();
        start_yielded_turn(&mut actor, &out_rx).await;

        actor
            .update(state_update(
                "traj-1",
                false,
                vec![1200],
                vec![permission_step("call_1200", "CORTEX_STEP_STATUS_DONE")],
            ))
            .await
            .unwrap();

        let events = drain_events(&out_rx);
        assert!(!events
            .iter()
            .any(|ev| matches!(ev, AgentEvent::ApprovalRequested(_))));
    }

    struct MockAgyServer {
        base: String,
        receivers: Arc<tokio::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedReceiver<Value>>>>,
        calls: Arc<tokio::sync::Mutex<Vec<(String, Value)>>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockAgyServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    impl MockAgyServer {
        async fn start() -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let receivers: Arc<
                tokio::sync::Mutex<HashMap<String, tokio::sync::mpsc::UnboundedReceiver<Value>>>,
            > = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
            let calls: Arc<tokio::sync::Mutex<Vec<(String, Value)>>> =
                Arc::new(tokio::sync::Mutex::new(Vec::new()));
            let receivers_bg = receivers.clone();
            let calls_bg = calls.clone();
            let handle = tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let receivers = receivers_bg.clone();
                    let calls = calls_bg.clone();
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = socket.read(&mut tmp).await else {
                                return;
                            };
                            if n == 0 {
                                return;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..header_end]);
                        let method = head
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .and_then(|p| p.rsplit('/').next())
                            .unwrap_or("")
                            .to_owned();
                        let content_len = head
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        while buf.len() < header_end + content_len {
                            let Ok(n) = socket.read(&mut tmp).await else {
                                return;
                            };
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let body = &buf[header_end..header_end + content_len];
                        if method == "StreamAgentStateUpdates" {
                            let req: Value = serde_json::from_slice(&body[5..]).unwrap_or_default();
                            let conv_id = req["conversationId"].as_str().unwrap_or("").to_owned();
                            let rx = receivers.lock().await.remove(&conv_id);
                            let Some(mut rx) = rx else {
                                let _ = socket
                                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                                    .await;
                                return;
                            };
                            if socket
                                .write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Type: application/connect+json\r\n\r\n",
                                )
                                .await
                                .is_err()
                            {
                                return;
                            }
                            let _ = socket.flush().await;
                            while let Some(msg) = rx.recv().await {
                                let payload = serde_json::to_vec(&msg).unwrap();
                                let mut frame = Vec::with_capacity(5 + payload.len());
                                frame.push(0);
                                frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                                frame.extend_from_slice(&payload);
                                if socket.write_all(&frame).await.is_err() {
                                    break;
                                }
                                let _ = socket.flush().await;
                            }
                        } else {
                            let req: Value = serde_json::from_slice(body).unwrap_or_default();
                            calls.lock().await.push((method, req));
                            let _ = socket
                                .write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                                )
                                .await;
                            let _ = socket.flush().await;
                        }
                    });
                }
            });
            Self {
                base: format!("http://{addr}/exa.language_server_pb.LanguageServerService/"),
                receivers,
                calls,
                handle,
            }
        }

        async fn register_child(&self, id: &str) -> tokio::sync::mpsc::UnboundedSender<Value> {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            self.receivers.lock().await.insert(id.into(), rx);
            tx
        }
    }

    async fn pump_child(actor: &mut Actor) {
        let update = tokio::time::timeout(Duration::from_secs(2), actor.children.rx.recv())
            .await
            .expect("timed out waiting for child update")
            .expect("child channel closed");
        actor.children.update(update).await;
    }

    fn patches_for(events: &[AgentEvent], agent_id: &str) -> Vec<Value> {
        events
            .iter()
            .filter_map(|event| {
                let inner = match event {
                    AgentEvent::Origin { event, .. } => event.as_ref(),
                    other => other,
                };
                match inner {
                    AgentEvent::NativeAgentUpdate { patch } if patch["agent_id"] == agent_id => {
                        Some(patch.clone())
                    }
                    _ => None,
                }
            })
            .collect()
    }

    fn invoke_subagent_step(
        call_id: &str,
        role: &str,
        type_name: &str,
        prompt: &str,
        model: &str,
        conv_id: &str,
    ) -> Value {
        json!({
            "type": "CORTEX_STEP_TYPE_INVOKE_SUBAGENT",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": call_id,
                    "name": "invoke_subagent",
                    "argumentsJson": serde_json::to_string(&json!({
                        "Prompt": prompt,
                        "Role": role,
                        "TypeName": type_name
                    })).unwrap()
                }
            },
            "invokeSubagent": {
                "subagents": [
                    {
                        "typeName": type_name,
                        "role": role,
                        "initialPrompt": prompt,
                        "model": model,
                        "modelOption": "inherit"
                    }
                ],
                "results": [
                    {
                        "conversationId": conv_id,
                        "logAbsoluteUri": format!("file:///tmp/{conv_id}/transcript.jsonl"),
                        "workspaceUris": ["file:///tmp/ws"]
                    }
                ]
            }
        })
    }

    fn child_update(
        conv_id: &str,
        traj_id: &str,
        fully_idle: bool,
        turns: Vec<Value>,
        indices: Vec<usize>,
        steps: Vec<Value>,
        response_model: Option<&str>,
    ) -> Value {
        let metas: Vec<Value> = response_model
            .into_iter()
            .map(|m| json!({"chatModel": {"responseModel": m}}))
            .collect();
        json!({
            "update": {
                "conversationId": conv_id,
                "trajectoryId": traj_id,
                "fullyIdle": fully_idle,
                "turnsUpdate": {
                    "turns": turns,
                    "totalLength": turns.len()
                },
                "mainTrajectoryUpdate": {
                    "stepsUpdate": {
                        "totalLength": indices.iter().max().map_or(0, |v| v + 1),
                        "indices": indices,
                        "steps": steps,
                    },
                    "generatorMetadatasUpdate": {
                        "generatorMetadatas": metas
                    }
                }
            }
        })
    }

    #[tokio::test]
    async fn invoke_subagent_step_extracts_results_output_and_discovers_native_child_lifecycle() {
        let step = invoke_subagent_step(
            "call_sub_1",
            "Storage Auditor",
            "research",
            "Audit storage",
            "MODEL_PLACEHOLDER_M427",
            "child-sub-1",
        );
        let parsed = items(10, &step).unwrap();
        assert_eq!(parsed.len(), 1);
        match &parsed[0].1 {
            ItemContent::ToolCall { name, output, status, .. } => {
                assert_eq!(name, "invoke_subagent");
                assert_eq!(*status, ItemStatus::Completed);
                let out = output.as_deref().expect("invoke_subagent output should be present");
                assert!(out.contains("child-sub-1"), "output={out}");
            }
            other => panic!("unexpected item content: {other:?}"),
        }

        let server = MockAgyServer::start().await;
        let child_tx = server.register_child("child-sub-1").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());
        start_yielded_turn(&mut actor, &out_rx).await;

        actor
            .update(state_update("traj-1", false, vec![10], vec![step]))
            .await
            .unwrap();
        let initial_patches = patches_for(&drain_raw_events(&out_rx), "child-sub-1");
        assert_eq!(initial_patches.len(), 1);
        assert_eq!(initial_patches[0]["title"], "Storage Auditor");
        assert_eq!(initial_patches[0]["role"], "research");
        assert_eq!(initial_patches[0]["request"], "Audit storage");
        assert_eq!(initial_patches[0]["call_id"], "call_sub_1");
        assert!(initial_patches[0]["model"].is_null());

        child_tx
            .send(child_update(
                "child-sub-1",
                "child-traj-1",
                true,
                vec![],
                vec![],
                vec![],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let pending_patches = patches_for(&drain_raw_events(&out_rx), "child-sub-1");
        assert_eq!(pending_patches.last().unwrap()["status"], "pending");

        child_tx
            .send(child_update(
                "child-sub-1",
                "child-traj-1",
                false,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![json!({"type": "CORTEX_STEP_TYPE_USER_INPUT", "status": "CORTEX_STEP_STATUS_DONE"})],
                Some("gemini-4-carbon"),
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let running_patches = patches_for(&drain_raw_events(&out_rx), "child-sub-1");
        let last_running = running_patches.last().unwrap();
        assert_eq!(last_running["status"], "running");
        assert_eq!(last_running["model"], "gemini-4-carbon");
        assert_eq!(last_running["cancel_supported"], true);

        let send_msg_step = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_child_send",
                    "name": "send_message",
                    "argumentsJson": serde_json::to_string(&json!({
                        "Recipient": "conv-1",
                        "Message": "Full audit report"
                    })).unwrap()
                }
            },
            "generic": { "result": { "result": "sent" } }
        });
        let planner_step = json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": "CORTEX_STEP_STATUS_DONE",
            "plannerResponse": { "response": "Report sent to parent." }
        });
        child_tx
            .send(child_update(
                "child-sub-1",
                "child-traj-1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![1, 2, 3],
                vec![
                    json!({"type": "CORTEX_STEP_TYPE_GENERIC", "status": "CORTEX_STEP_STATUS_DONE"}),
                    send_msg_step,
                    planner_step,
                ],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let raw = drain_raw_events(&out_rx);
        assert!(raw.iter().any(|ev| matches!(
            ev,
            AgentEvent::Origin { agent_id: Some(aid), .. } if aid == "child-sub-1"
        )));
        let done_patches = patches_for(&raw, "child-sub-1");
        let last_done = done_patches.last().unwrap();
        assert_eq!(last_done["status"], "completed");
        assert_eq!(last_done["result"], "Full audit report");
        assert_eq!(last_done["cancel_supported"], false);

        actor.children.disconnected().await;
        assert!(patches_for(&drain_raw_events(&out_rx), "child-sub-1").is_empty());

        let respawn_step = invoke_subagent_step(
            "call_sub_1",
            "Storage Auditor",
            "research",
            "Audit storage",
            "MODEL_PLACEHOLDER_M427",
            "child-sub-1",
        );
        actor
            .update(state_update("traj-1", false, vec![10], vec![respawn_step]))
            .await
            .unwrap();
        assert!(patches_for(&drain_raw_events(&out_rx), "child-sub-1").is_empty());
    }

    #[tokio::test]
    async fn agy_children_deduplicates_patches_cleans_killed_and_rewakes_swarm_worker() {
        let server = MockAgyServer::start().await;
        let swarm_tx = server.register_child("swarm-dedup-1").await;
        let _kill_tx = server.register_child("sub-kill-mem").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());
        start_yielded_turn(&mut actor, &out_rx).await;

        let add_swarm = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_swarm_dedup",
                    "name": "swarm",
                    "argumentsJson": "{\"action\":\"add\",\"name\":\"worker-dedup\",\"brief\":\"Work\"}"
                }
            },
            "generic": {
                "result": {
                    "stepRenderInfo": {
                        "contentBlocks": [
                            {"agent": {"conversationId": "swarm-dedup-1", "title": "worker-dedup"}}
                        ]
                    }
                }
            }
        });
        let spawn_sub = invoke_subagent_step(
            "call_sub_kill_mem",
            "Temp Sub",
            "research",
            "Heavy prompt",
            "MODEL_PLACEHOLDER_M427",
            "sub-kill-mem",
        );
        actor
            .update(state_update("traj-1", false, vec![10, 11], vec![add_swarm, spawn_sub]))
            .await
            .unwrap();
        assert!(actor.steps.is_empty(), "completed steps should be pruned incrementally");
        let _ = drain_raw_events(&out_rx);

        swarm_tx
            .send(child_update(
                "swarm-dedup-1",
                "swarm-traj-1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![json!({
                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                    "status": "CORTEX_STEP_STATUS_DONE",
                    "plannerResponse": { "response": "First report" }
                })],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let first_done = patches_for(&drain_raw_events(&out_rx), "swarm-dedup-1");
        assert_eq!(first_done.len(), 1);
        assert_eq!(first_done[0]["status"], "waiting");
        assert_eq!(first_done[0]["result"], "First report");

        for _ in 0..3 {
            swarm_tx
                .send(child_update(
                    "swarm-dedup-1",
                    "swarm-traj-1",
                    true,
                    vec![json!({"index": 0, "startStepIndex": 0})],
                    vec![],
                    vec![],
                    None,
                ))
                .unwrap();
            pump_child(&mut actor).await;
        }
        assert!(
            patches_for(&drain_raw_events(&out_rx), "swarm-dedup-1").is_empty(),
            "identical consecutive patches must be deduplicated"
        );

        swarm_tx
            .send(child_update(
                "swarm-dedup-1",
                "swarm-traj-1",
                false,
                vec![json!({"index": 1, "startStepIndex": 4})],
                vec![4],
                vec![json!({"type": "CORTEX_STEP_TYPE_USER_INPUT", "status": "CORTEX_STEP_STATUS_DONE"})],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let wake_patches = patches_for(&drain_raw_events(&out_rx), "swarm-dedup-1");
        assert_eq!(wake_patches.last().unwrap()["status"], "running");
        assert!(wake_patches.last().unwrap()["result"].is_null());

        swarm_tx
            .send(child_update(
                "swarm-dedup-1",
                "swarm-traj-1",
                true,
                vec![json!({"index": 1, "startStepIndex": 4})],
                vec![5],
                vec![json!({
                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                    "status": "CORTEX_STEP_STATUS_DONE",
                    "plannerResponse": { "response": "Second report" }
                })],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let wake_done = patches_for(&drain_raw_events(&out_rx), "swarm-dedup-1");
        assert_eq!(wake_done.last().unwrap()["status"], "waiting");
        assert_eq!(wake_done.last().unwrap()["result"], "Second report");

        let kill_step = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_kill_mem",
                    "name": "manage_subagents",
                    "argumentsJson": "{\"Action\":\"kill\",\"ConversationIds\":[\"sub-kill-mem\"]}"
                }
            },
            "generic": {
                "result": {
                    "payload": { "action": "kill", "conversationIds": ["sub-kill-mem"] }
                }
            }
        });
        actor
            .update(state_update("traj-1", false, vec![12], vec![kill_step]))
            .await
            .unwrap();
        let kill_patches = patches_for(&drain_raw_events(&out_rx), "sub-kill-mem");
        assert_eq!(kill_patches.last().unwrap()["status"], "cancelled");

        let spawn_again = invoke_subagent_step(
            "call_sub_kill_mem",
            "Temp Sub",
            "research",
            "Heavy prompt",
            "MODEL_PLACEHOLDER_M427",
            "sub-kill-mem",
        );
        actor
            .update(state_update("traj-1", false, vec![11], vec![spawn_again]))
            .await
            .unwrap();
        assert!(patches_for(&drain_raw_events(&out_rx), "sub-kill-mem").is_empty());

        actor.approvals.suppressed_acp_ids.insert("acp-sup-1".into());
        actor.approvals.clear_turn();
        assert!(actor.approvals.suppressed_acp_ids.is_empty());
    }

    #[tokio::test]
    async fn pending_turn_preserves_terminal_steps_and_rehydrated_cancel_does_not_confirm_cancel() {
        let server = MockAgyServer::start().await;
        let child_tx = server.register_child("swarm-rehydrate-1").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());

        actor
            .command(SessionCommand::SendTurn {
                delivery_id: 1,
                text: "hello".into(),
                options: None,
                attachments: Vec::new(),
            })
            .await
            .unwrap();
        let early_step = json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": "CORTEX_STEP_STATUS_DONE",
            "plannerResponse": { "response": "early reply" }
        });
        actor
            .update(state_update("traj-1", true, vec![0], vec![early_step]))
            .await
            .unwrap();
        assert!(actor.steps.contains_key(&0));
        actor
            .acp(AgentEvent::TurnStarted {
                turn_id: "turn-early".into(),
            })
            .await
            .unwrap();
        let raw = drain_raw_events(&out_rx);
        assert!(raw.iter().any(|ev| {
            let inner = match ev {
                AgentEvent::Origin { event, .. } => event.as_ref(),
                other => other,
            };
            matches!(
                inner,
                AgentEvent::ItemCompleted(item)
                    if matches!(&item.content, ItemContent::AssistantMessage { text } if text == "early reply")
            )
        }));

        let add_swarm = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_swarm_rehydrate",
                    "name": "swarm",
                    "argumentsJson": "{\"action\":\"add\",\"name\":\"worker-rehydrate\",\"brief\":\"Work\"}"
                }
            },
            "generic": {
                "result": {
                    "stepRenderInfo": {
                        "contentBlocks": [
                            {"agent": {"conversationId": "swarm-rehydrate-1", "title": "worker-rehydrate"}}
                        ]
                    }
                }
            }
        });
        actor
            .update(state_update("traj-1", false, vec![1], vec![add_swarm]))
            .await
            .unwrap();
        let _ = drain_raw_events(&out_rx);

        let old_canceled = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_CANCELED"
        });
        child_tx
            .send(child_update(
                "swarm-rehydrate-1",
                "swarm-traj-r1",
                false,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![old_canceled.clone()],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let _ = drain_raw_events(&out_rx);

        actor
            .command(SessionCommand::StopBackgroundTask {
                task_id: Some("swarm-rehydrate-1".into()),
            })
            .await
            .unwrap();
        let _ = drain_raw_events(&out_rx);

        child_tx
            .send(child_update(
                "swarm-rehydrate-1",
                "swarm-traj-r1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![old_canceled],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let patches = patches_for(&drain_raw_events(&out_rx), "swarm-rehydrate-1");
        assert_eq!(patches.last().unwrap()["status"], "unknown");
    }

    #[tokio::test]
    async fn run_workflow_discovers_parallel_children_and_extracts_finish_result() {
        let server = MockAgyServer::start().await;
        let wf1_tx = server.register_child("wf-child-1").await;
        let _wf2_tx = server.register_child("wf-child-2").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());
        start_yielded_turn(&mut actor, &out_rx).await;

        let workflow_step = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_RUNNING",
            "metadata": {
                "toolCall": {
                    "id": "call_wf_1",
                    "name": "run_workflow",
                    "argumentsJson": "{\"Description\":\"Audit workflow\"}"
                }
            },
            "generic": {
                "result": {
                    "stepRenderInfo": {
                        "contentBlocks": [
                            {"agent": {"conversationId": "wf-child-1", "title": "Worker A", "subtitle": "research"}},
                            {"agent": {"conversationId": "wf-child-2", "title": "Worker B", "subtitle": "self"}}
                        ]
                    }
                }
            }
        });
        actor
            .update(state_update("traj-1", false, vec![11], vec![workflow_step]))
            .await
            .unwrap();
        let raw = drain_raw_events(&out_rx);
        let p1 = patches_for(&raw, "wf-child-1");
        let p2 = patches_for(&raw, "wf-child-2");
        assert_eq!(p1[0]["call_id"], "call_wf_1");
        assert_eq!(p1[0]["title"], "Worker A");
        assert_eq!(p1[0]["role"], "research");
        assert_eq!(p1[0]["request"], "Audit workflow");
        assert_eq!(p2[0]["call_id"], "call_wf_1");
        assert_eq!(p2[0]["title"], "Worker B");
        assert_eq!(p2[0]["role"], "self");

        wf1_tx
            .send(child_update(
                "wf-child-1",
                "wf-traj-1",
                false,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![json!({"type": "CORTEX_STEP_TYPE_USER_INPUT", "status": "CORTEX_STEP_STATUS_DONE"})],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;

        wf1_tx
            .send(child_update(
                "wf-child-1",
                "wf-traj-1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![1, 2],
                vec![
                    json!({
                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                        "status": "CORTEX_STEP_STATUS_DONE",
                        "plannerResponse": { "response": "Thinking summary" }
                    }),
                    json!({
                        "type": "CORTEX_STEP_TYPE_FINISH",
                        "status": "CORTEX_STEP_STATUS_DONE",
                        "metadata": {
                            "toolCall": {
                                "id": "call_finish_1",
                                "name": "finish",
                                "argumentsJson": "{\"result\":\"Workflow summary A\"}"
                            }
                        }
                    }),
                ],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let done = patches_for(&drain_raw_events(&out_rx), "wf-child-1");
        assert_eq!(done.last().unwrap()["status"], "completed");
        assert_eq!(done.last().unwrap()["result"], "Workflow summary A");
    }

    #[tokio::test]
    async fn manage_subagents_list_recovers_missing_child_and_kill_cancels_idle_child() {
        let server = MockAgyServer::start().await;
        let _sub1_tx = server.register_child("child-sub-1").await;
        let sub2_tx = server.register_child("child-recovered-2").await;
        let swarm_tx = server.register_child("swarm-1").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());
        start_yielded_turn(&mut actor, &out_rx).await;

        let sub1 = invoke_subagent_step(
            "call_sub_1",
            "Auditor 1",
            "research",
            "Task 1",
            "MODEL_PLACEHOLDER_M427",
            "child-sub-1",
        );
        let list_step = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_list_1",
                    "name": "manage_subagents",
                    "argumentsJson": "{\"Action\":\"list\"}"
                }
            },
            "generic": {
                "result": {
                    "stepRenderInfo": {
                        "contentBlocks": [
                            {"agent": {"conversationId": "child-sub-1", "title": "Auditor 1", "subtitle": "research"}},
                            {"agent": {"conversationId": "child-recovered-2", "title": "Recovered Worker", "subtitle": "research"}}
                        ]
                    }
                }
            }
        });
        let swarm_add = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_swarm_add",
                    "name": "swarm",
                    "argumentsJson": "{\"action\":\"add\",\"name\":\"swarm-worker-1\",\"brief\":\"Do swarm work\"}"
                }
            },
            "generic": {
                "result": {
                    "stepRenderInfo": {
                        "contentBlocks": [
                            {"agent": {"conversationId": "swarm-1", "title": "swarm-worker-1"}}
                        ]
                    }
                }
            }
        });
        actor
            .update(state_update(
                "traj-1",
                false,
                vec![10, 11, 12],
                vec![sub1, list_step, swarm_add],
            ))
            .await
            .unwrap();
        let raw = drain_raw_events(&out_rx);
        assert_eq!(patches_for(&raw, "child-sub-1").len(), 1);
        let rec = patches_for(&raw, "child-recovered-2");
        assert_eq!(rec.len(), 1);
        assert!(rec[0]["call_id"].is_null());
        assert_eq!(rec[0]["title"], "Recovered Worker");
        assert_eq!(rec[0]["role"], "research");
        assert_eq!(patches_for(&raw, "swarm-1").len(), 1);

        swarm_tx
            .send(child_update(
                "swarm-1",
                "swarm-traj-1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![json!({"type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE", "status": "CORTEX_STEP_STATUS_DONE", "plannerResponse": {"response": "Standing by"}})],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        assert_eq!(
            patches_for(&drain_raw_events(&out_rx), "swarm-1")
                .last()
                .unwrap()["status"],
            "waiting"
        );

        let kill_sub = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_kill_1",
                    "name": "manage_subagents",
                    "argumentsJson": "{\"Action\":\"kill\",\"ConversationIds\":[\"child-recovered-2\"]}"
                }
            },
            "generic": {
                "result": {
                    "payload": {
                        "action": "kill",
                        "conversationIds": ["child-recovered-2"]
                    }
                }
            }
        });
        let kill_swarm = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_swarm_kill",
                    "name": "swarm",
                    "argumentsJson": "{\"action\":\"kill\",\"name\":\"swarm-worker-1\"}"
                }
            },
            "generic": { "result": {} }
        });
        actor
            .update(state_update(
                "traj-1",
                false,
                vec![13, 14],
                vec![kill_sub, kill_swarm],
            ))
            .await
            .unwrap();
        let killed_raw = drain_raw_events(&out_rx);
        assert_eq!(
            patches_for(&killed_raw, "child-recovered-2")
                .last()
                .unwrap()["status"],
            "cancelled"
        );
        assert_eq!(
            patches_for(&killed_raw, "swarm-1").last().unwrap()["status"],
            "cancelled"
        );

        let _ = sub2_tx.send(child_update(
            "child-recovered-2",
            "rec-traj-1",
            false,
            vec![json!({"index": 0, "startStepIndex": 0})],
            vec![],
            vec![],
            None,
        ));
        while let Ok(update) = actor.children.rx.try_recv() {
            actor.children.update(update).await;
        }
        assert!(patches_for(&drain_raw_events(&out_rx), "child-recovered-2").is_empty());

        actor.children.disconnected().await;
        assert!(patches_for(&drain_raw_events(&out_rx), "swarm-1").is_empty());
    }

    #[tokio::test]
    async fn invoke_subagent_cancel_command_calls_cancel_cascade_and_nested_subagent_sets_parent_id() {
        let server = MockAgyServer::start().await;
        let child_tx = server.register_child("child-sub-1").await;
        let _grand_tx = server.register_child("grandchild-1").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());
        start_yielded_turn(&mut actor, &out_rx).await;

        let step = invoke_subagent_step(
            "call_sub_1",
            "Lead Auditor",
            "self",
            "Delegate further",
            "MODEL_PLACEHOLDER_M427",
            "child-sub-1",
        );
        actor
            .update(state_update("traj-1", false, vec![10], vec![step]))
            .await
            .unwrap();
        let _ = drain_raw_events(&out_rx);

        let nested_step = invoke_subagent_step(
            "call_nested_1",
            "Leaf Auditor",
            "research",
            "Inspect leaf",
            "MODEL_PLACEHOLDER_M427",
            "grandchild-1",
        );
        child_tx
            .send(child_update(
                "child-sub-1",
                "child-traj-1",
                false,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![nested_step],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let raw = drain_raw_events(&out_rx);
        let grand_patches = patches_for(&raw, "grandchild-1");
        assert_eq!(grand_patches.len(), 1);
        assert_eq!(grand_patches[0]["parent_id"], "child-sub-1");
        assert_eq!(grand_patches[0]["call_id"], "child-sub-1:call_nested_1");

        actor
            .command(SessionCommand::StopBackgroundTask {
                task_id: Some("child-sub-1".into()),
            })
            .await
            .unwrap();
        let cancel_patches = patches_for(&drain_raw_events(&out_rx), "child-sub-1");
        assert_eq!(cancel_patches.last().unwrap()["cancel_requested"], true);
        let calls = server.calls.lock().await;
        assert!(calls.iter().any(|(method, body)| {
            method == "CancelCascadeInvocation"
                && body["cascadeId"] == "child-sub-1"
                && body["killBackgroundTasks"] == true
        }));
        drop(calls);

        child_tx
            .send(child_update(
                "child-sub-1",
                "child-traj-1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![1],
                vec![json!({"type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE", "status": "CORTEX_STEP_STATUS_CANCELED"})],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let raw = drain_raw_events(&out_rx);
        assert!(raw.iter().any(|ev| matches!(
            ev,
            AgentEvent::Origin {
                agent_id: Some(aid),
                event,
                ..
            } if aid == "child-sub-1" && matches!(event.as_ref(), AgentEvent::TurnCompleted { status: TurnStatus::Interrupted, .. })
        )));
        let done_cancel = patches_for(&raw, "child-sub-1");
        assert_eq!(done_cancel.last().unwrap()["status"], "cancelled");
    }

    #[tokio::test]
    async fn name_based_swarm_kill_does_not_cancel_later_worker_with_same_name() {
        let server = MockAgyServer::start().await;
        let swarm1_tx = server.register_child("swarm-old").await;
        let swarm2_tx = server.register_child("swarm-new").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());
        start_yielded_turn(&mut actor, &out_rx).await;

        let add_old = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_swarm_add_old",
                    "name": "swarm",
                    "argumentsJson": "{\"action\":\"add\",\"name\":\"worker-a\",\"brief\":\"First run\"}"
                }
            },
            "generic": {
                "result": {
                    "stepRenderInfo": {
                        "contentBlocks": [
                            {"agent": {"conversationId": "swarm-old", "title": "worker-a"}}
                        ]
                    }
                }
            }
        });
        let kill_old = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_swarm_kill_old",
                    "name": "swarm",
                    "argumentsJson": "{\"action\":\"kill\",\"name\":\"worker-a\"}"
                }
            },
            "generic": { "result": {} }
        });
        actor
            .update(state_update("traj-1", false, vec![10, 11], vec![add_old, kill_old]))
            .await
            .unwrap();
        let raw = drain_raw_events(&out_rx);
        assert_eq!(
            patches_for(&raw, "swarm-old").last().unwrap()["status"],
            "cancelled"
        );
        let _ = swarm1_tx;

        let add_new = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_swarm_add_new",
                    "name": "swarm",
                    "argumentsJson": "{\"action\":\"add\",\"name\":\"worker-a\",\"brief\":\"Replacement run\"}"
                }
            },
            "generic": {
                "result": {
                    "stepRenderInfo": {
                        "contentBlocks": [
                            {"agent": {"conversationId": "swarm-new", "title": "worker-a"}}
                        ]
                    }
                }
            }
        });
        actor
            .update(state_update("traj-1", false, vec![12], vec![add_new]))
            .await
            .unwrap();
        let after_add = drain_raw_events(&out_rx);
        assert!(
            patches_for(&after_add, "swarm-new")
                .iter()
                .all(|p| p["status"] != "cancelled")
        );

        let extra_step = json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": "CORTEX_STEP_STATUS_RUNNING",
            "plannerResponse": {"response": "Working with replacement"}
        });
        actor
            .update(state_update("traj-1", false, vec![13], vec![extra_step]))
            .await
            .unwrap();
        let after_followup = drain_raw_events(&out_rx);
        assert!(
            patches_for(&after_followup, "swarm-new")
                .iter()
                .all(|p| p["status"] != "cancelled")
        );

        swarm2_tx
            .send(child_update(
                "swarm-new",
                "swarm-new-traj-1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![json!({
                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                    "status": "CORTEX_STEP_STATUS_DONE",
                    "plannerResponse": {"response": "Ready"}
                })],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let replacement_patches = patches_for(&drain_raw_events(&out_rx), "swarm-new");
        assert_eq!(replacement_patches.last().unwrap()["status"], "waiting");
    }

    #[tokio::test]
    async fn kill_resolves_pending_approvals_and_completed_child_ignores_stream_close_error() {
        let server = MockAgyServer::start().await;
        let killed_tx = server.register_child("child-approval-kill").await;
        let done_tx = server.register_child("child-done-close").await;
        let (mut actor, _inner_cmd_rx, out_rx, _inner_ev_tx) =
            test_actor_with_base(server.base.clone());
        start_yielded_turn(&mut actor, &out_rx).await;

        let spawn_killable = invoke_subagent_step(
            "call_sub_killable",
            "Approval Worker",
            "self",
            "Need permission",
            "MODEL_PLACEHOLDER_M427",
            "child-approval-kill",
        );
        let spawn_done = invoke_subagent_step(
            "call_sub_done",
            "Done Worker",
            "research",
            "Finish quickly",
            "MODEL_PLACEHOLDER_M427",
            "child-done-close",
        );
        actor
            .update(state_update(
                "traj-1",
                false,
                vec![10, 11],
                vec![spawn_killable, spawn_done],
            ))
            .await
            .unwrap();
        let _ = drain_raw_events(&out_rx);

        let waiting_step = json!({
            "type": "CORTEX_STEP_TYPE_RUN_COMMAND",
            "status": "CORTEX_STEP_STATUS_WAITING",
            "metadata": {
                "toolCall": {
                    "id": "call_cmd_1",
                    "name": "run_command",
                    "argumentsJson": "{\"CommandLine\":\"echo hi\"}"
                }
            },
            "requestedInteraction": {
                "permission": {
                    "resource": { "action": "command", "target": "echo hi" },
                    "actionDescription": "Run echo hi"
                }
            }
        });
        killed_tx
            .send(child_update(
                "child-approval-kill",
                "kill-traj-1",
                false,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![waiting_step],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let req_raw = drain_raw_events(&out_rx);
        let req_id = req_raw
            .iter()
            .find_map(|ev| match ev {
                AgentEvent::Origin {
                    agent_id: Some(aid),
                    event,
                    ..
                } if aid == "child-approval-kill" => match event.as_ref() {
                    AgentEvent::ApprovalRequested(request) => Some(request.id.clone()),
                    _ => None,
                },
                _ => None,
            })
            .expect("child approval request should be emitted");

        let kill_step = json!({
            "type": "CORTEX_STEP_TYPE_GENERIC",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "toolCall": {
                    "id": "call_kill_approval_child",
                    "name": "manage_subagents",
                    "argumentsJson": "{\"Action\":\"kill\",\"ConversationIds\":[\"child-approval-kill\"]}"
                }
            },
            "generic": {
                "result": {
                    "payload": {
                        "action": "kill",
                        "conversationIds": ["child-approval-kill"]
                    }
                }
            }
        });
        actor
            .update(state_update("traj-1", false, vec![12], vec![kill_step]))
            .await
            .unwrap();
        let kill_raw = drain_raw_events(&out_rx);
        assert!(kill_raw.iter().any(|ev| matches!(
            ev,
            AgentEvent::Origin {
                agent_id: Some(aid),
                event,
                ..
            } if aid == "child-approval-kill"
                && matches!(
                    event.as_ref(),
                    AgentEvent::ApprovalResolved {
                        request_id,
                        decision: ApprovalDecision::Cancel
                    } if request_id == &req_id
                )
        )));
        assert_eq!(
            patches_for(&kill_raw, "child-approval-kill")
                .last()
                .unwrap()["status"],
            "cancelled"
        );
        assert!(
            !actor
                .children
                .approval(&req_id, &ApprovalDecision::Option("allow".into()))
                .await
                .unwrap()
        );

        done_tx
            .send(child_update(
                "child-done-close",
                "done-traj-1",
                false,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![],
                vec![],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        done_tx
            .send(child_update(
                "child-done-close",
                "done-traj-1",
                true,
                vec![json!({"index": 0, "startStepIndex": 0})],
                vec![0],
                vec![json!({
                    "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                    "status": "CORTEX_STEP_STATUS_DONE",
                    "plannerResponse": {"response": "All done"}
                })],
                None,
            ))
            .unwrap();
        pump_child(&mut actor).await;
        let done_patches = patches_for(&drain_raw_events(&out_rx), "child-done-close");
        assert_eq!(done_patches.last().unwrap()["status"], "completed");

        actor
            .children
            .update((
                "child-done-close".into(),
                Err(failure("stream closed after completion")),
            ))
            .await;
        let after_err = patches_for(&drain_raw_events(&out_rx), "child-done-close");
        assert!(
            after_err.is_empty(),
            "completed child should not be downgraded to unknown on stream close: {after_err:?}"
        );
    }
}
