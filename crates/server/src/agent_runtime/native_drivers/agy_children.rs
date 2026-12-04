//! AGY exposes delegated conversation identities in structured render blocks.
//! Each identity is observed through its own native state subscription.
use super::*;
use std::collections::VecDeque;
use std::hash::Hasher;

type Update = (String, Result<Value, RuntimeError>);

const MAX_FINISHED_CHILDREN: usize = 2048;
const MAX_PROCESSED_NAME_KILLS: usize = 512;

struct HashWriter(std::collections::hash_map::DefaultHasher);

impl std::io::Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn item_digest(content: &ItemContent, done: bool) -> u64 {
    let mut writer = HashWriter(std::collections::hash_map::DefaultHasher::new());
    let _ = serde_json::to_writer(&mut writer, content);
    writer.0.write_u8(u8::from(done));
    writer.0.finish()
}

fn patch_digest(turn_id: &str, patch: &Value) -> u64 {
    let mut writer = HashWriter(std::collections::hash_map::DefaultHasher::new());
    writer.0.write(turn_id.as_bytes());
    writer.0.write_u8(0);
    let _ = serde_json::to_writer(&mut writer, patch);
    writer.0.finish()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildKind {
    Swarm,
    Subagent,
    Workflow,
}

fn non_empty_str(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn non_empty_value_text(value: &Value) -> Option<String> {
    if value.is_null() {
        return None;
    }
    if value.is_string() {
        return non_empty_str(value);
    }
    let text = value.to_string();
    (!text.is_empty()).then_some(text)
}

fn concrete_model(value: &Value) -> Option<String> {
    non_empty_str(value).filter(|s| {
        !s.starts_with("MODEL_PLACEHOLDER_")
            && !matches!(s.as_str(), "inherit" | "pro" | "flash" | "flash_lite")
    })
}

fn scoped_call(parent: Option<&str>, call_id: String) -> String {
    parent.map_or_else(|| call_id.clone(), |p| format!("{p}:{call_id}"))
}

struct DiscoveredChild {
    id: String,
    kind: ChildKind,
    call: Option<String>,
    title: String,
    role: Option<String>,
    model: Option<String>,
    request: Option<String>,
}

struct Child {
    native: Native,
    parent_turn: String,
    parent: Option<String>,
    parent_session: String,
    kind: ChildKind,
    call: Option<String>,
    title: String,
    role: Option<String>,
    model: Option<String>,
    request: Option<String>,
    result: Option<String>,
    result_rank: u8,
    trajectory: String,
    invocation: Option<(u64, usize)>,
    steps: BTreeMap<usize, Value>,
    items: HashMap<String, u64>,
    approvals: HashMap<String, usize>,
    requested: HashSet<usize>,
    inputs: HashMap<String, (usize, Vec<Value>)>,
    running: bool,
    has_run: bool,
    killed: bool,
    cancel_requested: bool,
    cancellation_seen: bool,
    cancellation_unconfirmed: bool,
    invocation_cancelled_seen: bool,
    cancelled_steps: HashSet<usize>,
    last_step_status: Option<(usize, String, Option<String>)>,
    last_patch_digest: Option<u64>,
    reader: Option<tokio::task::JoinHandle<()>>,
}

impl Child {
    fn has_unconfirmed_termination(&self) -> bool {
        self.running
            || self.cancel_requested
            || (self.kind == ChildKind::Swarm
                && !self.killed
                && !self.invocation_cancelled()
                && self.invocation_failure().is_none())
            || (self.kind != ChildKind::Swarm && !self.has_run && !self.killed)
    }

    fn invocation_cancelled(&self) -> bool {
        if self.invocation_cancelled_seen {
            return true;
        }
        let start = self.invocation.map_or(0, |(_, start)| start);
        self.steps
            .range(start..)
            .any(|(_, step)| step["status"] == "CORTEX_STEP_STATUS_CANCELED")
    }
    fn invocation_failure(&self) -> Option<String> {
        let start = self.invocation.map_or(0, |(_, start)| start);
        if let Some((idx, status, err)) = &self.last_step_status
            && *idx >= start
        {
            return matches!(
                status.as_str(),
                "CORTEX_STEP_STATUS_ERROR" | "CORTEX_STEP_STATUS_HALTED"
            )
            .then(|| err.clone().unwrap_or_else(|| status.clone()));
        }
        let (_, step) = self.steps.range(start..).next_back()?;
        let status = step["status"].as_str()?;
        matches!(
            status,
            "CORTEX_STEP_STATUS_ERROR" | "CORTEX_STEP_STATUS_HALTED"
        )
        .then(|| {
            step["error"]["fullError"]
                .as_str()
                .unwrap_or(status)
                .to_owned()
        })
    }
    fn clear_heavy_state(&mut self) {
        self.steps.clear();
        self.items.clear();
        self.request = None;
        self.result = None;
        self.requested.clear();
        self.approvals.clear();
        self.inputs.clear();
        self.cancelled_steps.clear();
    }
    fn prune_terminal_steps(&mut self) {
        let active_approvals: HashSet<usize> = self.approvals.values().copied().collect();
        let active_inputs: HashSet<usize> = self.inputs.values().map(|(idx, _)| *idx).collect();
        self.steps.retain(|&idx, step| {
            !step_terminal(step)
                || active_approvals.contains(&idx)
                || active_inputs.contains(&idx)
        });
    }
    fn prune_requested_on_idle(&mut self) {
        let active_approvals: HashSet<usize> = self.approvals.values().copied().collect();
        let active_inputs: HashSet<usize> = self.inputs.values().map(|(idx, _)| *idx).collect();
        self.requested
            .retain(|idx| active_approvals.contains(idx) || active_inputs.contains(idx));
    }
    fn extract_result(&self) -> Option<(u8, String)> {
        let start = self.invocation.map_or(0, |(_, start)| start);
        if self.kind == ChildKind::Subagent {
            for (_, step) in self
                .steps
                .range(start..)
                .rev()
                .filter(|(_, step)| step["status"] == "CORTEX_STEP_STATUS_DONE")
            {
                let call = &step["metadata"]["toolCall"];
                if call["name"] != "send_message" {
                    continue;
                }
                let Ok(args) = arguments(call) else {
                    continue;
                };
                let recipient_ok = non_empty_str(&args["Recipient"])
                    .is_none_or(|recipient| recipient == self.parent_session);
                if recipient_ok && let Some(message) = non_empty_str(&args["Message"]) {
                    return Some((2, message));
                }
            }
        } else if self.kind == ChildKind::Workflow {
            for (_, step) in self
                .steps
                .range(start..)
                .rev()
                .filter(|(_, step)| step["status"] == "CORTEX_STEP_STATUS_DONE")
            {
                let call = &step["metadata"]["toolCall"];
                if step["type"] != "CORTEX_STEP_TYPE_FINISH" && call["name"] != "finish" {
                    continue;
                }
                let Ok(args) = arguments(call) else {
                    continue;
                };
                if let Some(value) = args
                    .get("result")
                    .or_else(|| args.get("output"))
                    .or_else(|| args.get("message"))
                    .and_then(non_empty_value_text)
                {
                    return Some((2, value));
                }
            }
        }
        for (_, step) in self
            .steps
            .range(start..)
            .rev()
            .filter(|(_, step)| step["status"] == "CORTEX_STEP_STATUS_DONE")
        {
            if step["type"] == "CORTEX_STEP_TYPE_PLANNER_RESPONSE"
                && let Some(text) = non_empty_str(&step["plannerResponse"]["response"])
            {
                return Some((1, text));
            }
        }
        None
    }
}

pub(super) struct Children {
    nodes: HashMap<String, Child>,
    finished_ids: HashSet<String>,
    finished_order: VecDeque<String>,
    processed_name_kills: HashSet<String>,
    processed_name_kills_order: VecDeque<String>,
    tx: tokio::sync::mpsc::Sender<Update>,
    pub(super) rx: tokio::sync::mpsc::Receiver<Update>,
    output: NativeOutput,
}

impl Drop for Children {
    fn drop(&mut self) {
        for child in self.nodes.values() {
            if let Some(reader) = &child.reader {
                reader.abort();
            }
        }
    }
}

impl Children {
    pub(super) fn new(output: NativeOutput) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        Self {
            nodes: HashMap::new(),
            finished_ids: HashSet::new(),
            finished_order: VecDeque::new(),
            processed_name_kills: HashSet::new(),
            processed_name_kills_order: VecDeque::new(),
            tx,
            rx,
            output,
        }
    }

    fn is_known(&self, id: &str) -> bool {
        self.nodes.contains_key(id) || self.finished_ids.contains(id)
    }

    fn record_finished(&mut self, id: String) {
        if self.finished_ids.insert(id.clone()) {
            self.finished_order.push_back(id);
            while self.finished_order.len() > MAX_FINISHED_CHILDREN {
                if let Some(oldest) = self.finished_order.pop_front() {
                    self.finished_ids.remove(&oldest);
                }
            }
        }
    }

    fn record_name_kill(&mut self, key: String) -> bool {
        if !self.processed_name_kills.insert(key.clone()) {
            return false;
        }
        self.processed_name_kills_order.push_back(key);
        while self.processed_name_kills_order.len() > MAX_PROCESSED_NAME_KILLS {
            if let Some(oldest) = self.processed_name_kills_order.pop_front() {
                self.processed_name_kills.remove(&oldest);
            }
        }
        true
    }

    async fn spawn_child(
        &mut self,
        native: &Native,
        turn: &str,
        parent: Option<&str>,
        spec: DiscoveredChild,
    ) {
        if self.is_known(&spec.id) {
            return;
        }
        let child_native = Native {
            session: spec.id.clone(),
            ..native.clone()
        };
        let mut child = Child {
            native: child_native,
            parent_turn: turn.into(),
            parent: parent.map(str::to_owned),
            parent_session: native.session.clone(),
            kind: spec.kind,
            call: spec.call,
            title: spec.title,
            role: spec.role,
            model: spec.model,
            request: spec.request,
            result: None,
            result_rank: 0,
            trajectory: String::new(),
            invocation: None,
            steps: BTreeMap::new(),
            items: HashMap::new(),
            approvals: HashMap::new(),
            requested: HashSet::new(),
            inputs: HashMap::new(),
            running: false,
            has_run: false,
            killed: false,
            cancel_requested: false,
            cancellation_seen: false,
            cancellation_unconfirmed: false,
            invocation_cancelled_seen: false,
            cancelled_steps: HashSet::new(),
            last_step_status: None,
            last_patch_digest: None,
            reader: None,
        };
        Self::patch(&self.output, &mut child, "unknown", None).await;
        match child.native.subscribe().await {
            Ok(response) => {
                let output = self.tx.clone();
                let id = spec.id.clone();
                child.reader = Some(tokio::spawn(async move {
                    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
                    tokio::join!(read_stream(response, tx), async move {
                        while let Some(update) = rx.recv().await {
                            if output.send((id.clone(), update)).await.is_err() {
                                break;
                            }
                        }
                    });
                }));
            }
            Err(error) => Self::patch(&self.output, &mut child, "unknown", Some(&error.message)).await,
        }
        self.nodes.insert(spec.id, child);
    }

    async fn withdraw_pending_interactions(output: &NativeOutput, child: &mut Child) {
        let withdrawn_approvals: Vec<String> = child.approvals.keys().cloned().collect();
        child.approvals.clear();
        child.requested.clear();
        let withdrawn_inputs: Vec<String> = child.inputs.keys().cloned().collect();
        child.inputs.clear();
        for request_id in withdrawn_approvals {
            Self::emit(
                output,
                child,
                AgentEvent::ApprovalResolved {
                    request_id,
                    decision: ApprovalDecision::Cancel,
                },
            )
            .await;
        }
        for request_id in withdrawn_inputs {
            Self::emit(
                output,
                child,
                AgentEvent::UserInputResolved {
                    request_id,
                    answers: serde_json::Map::new(),
                },
            )
            .await;
        }
    }

    async fn mark_killed(&mut self, id: &str) {
        let Some(mut child) = self.nodes.remove(id) else {
            return;
        };
        if child.killed {
            self.record_finished(id.to_owned());
            return;
        }
        child.killed = true;
        child.cancel_requested = false;
        Self::withdraw_pending_interactions(&self.output, &mut child).await;
        if let Some(reader) = child.reader.take() {
            reader.abort();
        }
        if child.running {
            child.running = false;
            Self::emit(
                &self.output,
                &child,
                AgentEvent::TurnCompleted {
                    turn_id: child.trajectory.clone(),
                    status: TurnStatus::Interrupted,
                    usage: None,
                },
            )
            .await;
        }
        Self::patch(&self.output, &mut child, "cancelled", None).await;
        child.clear_heavy_state();
        self.record_finished(id.to_owned());
    }

    pub(super) async fn discover(
        &mut self,
        native: &Native,
        steps: &BTreeMap<usize, Value>,
        turn: &str,
        parent: Option<&str>,
    ) -> Result<(), RuntimeError> {
        for (&step_idx, step) in steps {
            let call = &step["metadata"]["toolCall"];
            let name = call["name"].as_str().unwrap_or("");
            if name == "invoke_subagent" || step["type"] == "CORTEX_STEP_TYPE_INVOKE_SUBAGENT" {
                let input = arguments(call)?;
                let specs = step["invokeSubagent"]["subagents"].as_array();
                for (idx, result) in step["invokeSubagent"]["results"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let Some(id) = non_empty_str(&result["conversationId"]) else {
                        continue;
                    };
                    if self.is_known(&id) {
                        continue;
                    }
                    let call_id = call["id"]
                        .as_str()
                        .ok_or_else(|| failure("Native subagent spawn has no call identity"))?
                        .to_owned();
                    let spec = specs.and_then(|arr| arr.get(idx).or_else(|| arr.first()));
                    let role = spec
                        .and_then(|s| non_empty_str(&s["typeName"]))
                        .or_else(|| non_empty_str(&input["TypeName"]));
                    let title = spec
                        .and_then(|s| non_empty_str(&s["role"]))
                        .or_else(|| non_empty_str(&input["Role"]))
                        .or_else(|| role.clone())
                        .unwrap_or_else(|| id.clone());
                    let request = spec
                        .and_then(|s| non_empty_str(&s["initialPrompt"]))
                        .or_else(|| non_empty_str(&input["Prompt"]));
                    let model = spec
                        .and_then(|s| concrete_model(&s["model"]))
                        .or_else(|| concrete_model(&input["Model"]));
                    self.spawn_child(
                        native,
                        turn,
                        parent,
                        DiscoveredChild {
                            id,
                            kind: ChildKind::Subagent,
                            call: Some(scoped_call(parent, call_id)),
                            title,
                            role,
                            model,
                            request,
                        },
                    )
                    .await;
                }
            } else if name == "swarm" {
                let input = arguments(call)?;
                if input["action"] == "add" {
                    for block in step["generic"]["result"]["stepRenderInfo"]["contentBlocks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        let Some(id) = non_empty_str(&block["agent"]["conversationId"]) else {
                            continue;
                        };
                        if self.is_known(&id) {
                            continue;
                        }
                        let call_id = call["id"]
                            .as_str()
                            .ok_or_else(|| failure("Native swarm spawn has no call identity"))?
                            .to_owned();
                        let title = non_empty_str(&block["agent"]["title"])
                            .unwrap_or_else(|| id.clone());
                        let model = concrete_model(&input["model"]);
                        let request = non_empty_str(&input["brief"]);
                        self.spawn_child(
                            native,
                            turn,
                            parent,
                            DiscoveredChild {
                                id,
                                kind: ChildKind::Swarm,
                                call: Some(scoped_call(parent, call_id)),
                                title,
                                role: None,
                                model,
                                request,
                            },
                        )
                        .await;
                    }
                } else if input["action"] == "kill"
                    && step["status"] == "CORTEX_STEP_STATUS_DONE"
                {
                    let mut killed_ids = Vec::new();
                    for block in step["generic"]["result"]["stepRenderInfo"]["contentBlocks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        if let Some(id) = non_empty_str(&block["agent"]["conversationId"]) {
                            killed_ids.push(id);
                        }
                    }
                    if let Some(worker_name) = non_empty_str(&input["name"]) {
                        let kill_key = call["id"]
                            .as_str()
                            .filter(|id| !id.is_empty())
                            .map(|id| scoped_call(parent, id.to_owned()))
                            .unwrap_or_else(|| {
                                format!("{}:{turn}:{step_idx}", parent.unwrap_or(""))
                            });
                        if self.record_name_kill(kill_key) {
                            for (id, child) in &self.nodes {
                                if child.kind == ChildKind::Swarm
                                    && child.parent.as_deref() == parent
                                    && child.title == worker_name
                                    && !child.killed
                                    && !killed_ids.contains(id)
                                {
                                    killed_ids.push(id.clone());
                                }
                            }
                        }
                    }
                    for id in killed_ids {
                        self.mark_killed(&id).await;
                    }
                }
            } else if name == "run_workflow" {
                let input = arguments(call)?;
                for block in step["generic"]["result"]["stepRenderInfo"]["contentBlocks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let Some(id) = non_empty_str(&block["agent"]["conversationId"]) else {
                        continue;
                    };
                    if self.is_known(&id) {
                        continue;
                    }
                    let call_id = call["id"]
                        .as_str()
                        .ok_or_else(|| failure("Native workflow spawn has no call identity"))?
                        .to_owned();
                    let title = non_empty_str(&block["agent"]["title"])
                        .unwrap_or_else(|| id.clone());
                    let role = non_empty_str(&block["agent"]["subtitle"]);
                    let request = non_empty_str(&input["Description"]);
                    self.spawn_child(
                        native,
                        turn,
                        parent,
                        DiscoveredChild {
                            id,
                            kind: ChildKind::Workflow,
                            call: Some(scoped_call(parent, call_id)),
                            title,
                            role,
                            model: None,
                            request,
                        },
                    )
                    .await;
                }
            } else if name == "manage_subagents" {
                let input = arguments(call)?;
                let action = input["Action"]
                    .as_str()
                    .or_else(|| step["generic"]["result"]["payload"]["action"].as_str())
                    .unwrap_or("");
                if action.eq_ignore_ascii_case("list") {
                    for block in step["generic"]["result"]["stepRenderInfo"]["contentBlocks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        let Some(id) = non_empty_str(&block["agent"]["conversationId"]) else {
                            continue;
                        };
                        if self.is_known(&id) {
                            continue;
                        }
                        let title = non_empty_str(&block["agent"]["title"])
                            .unwrap_or_else(|| id.clone());
                        let role = non_empty_str(&block["agent"]["subtitle"]);
                        self.spawn_child(
                            native,
                            turn,
                            parent,
                            DiscoveredChild {
                                id,
                                kind: ChildKind::Subagent,
                                call: None,
                                title,
                                role,
                                model: None,
                                request: None,
                            },
                        )
                        .await;
                    }
                } else if (action.eq_ignore_ascii_case("kill")
                    || action.eq_ignore_ascii_case("kill_all"))
                    && step["status"] == "CORTEX_STEP_STATUS_DONE"
                {
                    let mut killed_ids = Vec::new();
                    for id_val in step["generic"]["result"]["payload"]["conversationIds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        if let Some(id) = non_empty_str(id_val) {
                            killed_ids.push(id);
                        }
                    }
                    for block in step["generic"]["result"]["stepRenderInfo"]["contentBlocks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        if let Some(id) = non_empty_str(&block["agent"]["conversationId"])
                            && !killed_ids.contains(&id)
                        {
                            killed_ids.push(id);
                        }
                    }
                    for id in killed_ids {
                        self.mark_killed(&id).await;
                    }
                }
            }
        }
        Ok(())
    }

    async fn emit(output: &NativeOutput, child: &Child, event: AgentEvent) {
        output
            .send(AgentEvent::Origin {
                turn_id: child.parent_turn.clone(),
                agent_id: Some(child.native.session.clone()),
                event: Box::new(event),
            })
            .await;
    }

    async fn patch(output: &NativeOutput, child: &mut Child, status: &str, error: Option<&str>) {
        let patch = json!({"agent_id":child.native.session,"parent_id":child.parent,"call_id":child.call,"session_ref":child.native.session,
            "title":child.title,"role":child.role,"model":child.model,"request":child.request,"result":child.result,"status":status,"error":error,
            "cancel_supported":status == "running" && !child.cancel_requested,"cancel_requested":child.cancel_requested,
            "cancel_reason":if status == "waiting" {Some("The native conversation is idle; cancellation stops an active invocation, not swarm membership")}else if status == "unknown"{Some("Native execution state is unconfirmed")}else{None}});
        let digest = patch_digest(&child.parent_turn, &patch);
        if child.last_patch_digest == Some(digest) {
            return;
        }
        child.last_patch_digest = Some(digest);
        output
            .send(AgentEvent::Origin {
                turn_id: child.parent_turn.clone(),
                agent_id: None,
                event: Box::new(AgentEvent::NativeAgentUpdate { patch }),
            })
            .await;
    }

    pub(super) async fn update(&mut self, update: Update) {
        let id = update.0.clone();
        if let Err(error) = self.apply(update).await
            && let Some(child) = self.nodes.get_mut(&id)
        {
            Self::patch(&self.output, child, "unknown", Some(&error.message)).await;
        }
    }

    async fn apply(&mut self, (id, update): Update) -> Result<(), RuntimeError> {
        let Some(child) = self.nodes.get_mut(&id) else {
            return Ok(());
        };
        if child.killed {
            return Ok(());
        }
        let message = match update {
            Ok(message) => message,
            Err(error) => {
                if child.has_unconfirmed_termination() {
                    Self::patch(&self.output, child, "unknown", Some(&error.message)).await;
                }
                return Ok(());
            }
        };
        let update = &message["update"];
        if update["conversationId"] != id {
            return Err(failure(
                "Native child update belongs to a different conversation",
            ));
        }
        let trajectory = update["trajectoryId"]
            .as_str()
            .ok_or_else(|| failure("Missing native child trajectory identity"))?;
        if child.trajectory != trajectory {
            child.trajectory = trajectory.into();
            child.invocation = None;
            child.result = None;
            child.result_rank = 0;
            child.has_run = false;
            child.invocation_cancelled_seen = false;
            child.cancelled_steps.clear();
            child.last_step_status = None;
            child.steps.clear();
            child.items.clear();
            Self::withdraw_pending_interactions(&self.output, child).await;
        }
        let idle = update["fullyIdle"].as_bool().unwrap_or(false);
        if !idle && !child.running {
            child.running = true;
            child.has_run = true;
            if !child.cancel_requested {
                child.cancellation_seen = false;
                child.cancellation_unconfirmed = false;
            }
            Self::emit(
                &self.output,
                child,
                AgentEvent::TurnStarted {
                    turn_id: child.trajectory.clone(),
                },
            )
            .await;
        }
        for turn in update["turnsUpdate"]["turns"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let index = turn["index"].as_u64().unwrap_or(0);
            let start = turn["startStepIndex"].as_u64().unwrap_or(0) as usize;
            if child
                .invocation
                .is_none_or(|(previous, _)| index >= previous)
            {
                if child
                    .invocation
                    .is_some_and(|(previous, prev_start)| index > previous || start > prev_start)
                {
                    child.result = None;
                    child.result_rank = 0;
                    child.invocation_cancelled_seen = false;
                    child.cancelled_steps.clear();
                    child.last_step_status = None;
                }
                child.invocation = Some((index, start));
                child.has_run = true;
            }
        }
        let patch = &update["mainTrajectoryUpdate"]["stepsUpdate"];
        if let (Some(indices), Some(steps)) =
            (patch["indices"].as_array(), patch["steps"].as_array())
        {
            if indices.len() != steps.len() {
                return Err(failure("Native child step indices and payloads differ"));
            }
            if !steps.is_empty() {
                child.has_run = true;
            }
            let inv_start = child.invocation.map_or(0, |(_, start)| start);
            for (index, step) in indices.iter().zip(steps) {
                let index = index
                    .as_u64()
                    .ok_or_else(|| failure("Invalid native child step index"))?
                    as usize;
                if step["status"] == "CORTEX_STEP_STATUS_CANCELED" {
                    let newly_cancelled = child.cancelled_steps.insert(index);
                    if child.cancel_requested && index >= inv_start && newly_cancelled {
                        child.cancellation_seen = true;
                    }
                }
                if index >= inv_start {
                    if step["status"] == "CORTEX_STEP_STATUS_CANCELED" {
                        child.invocation_cancelled_seen = true;
                    }
                    if let Some(st) = step["status"].as_str()
                        && child
                            .last_step_status
                            .as_ref()
                            .is_none_or(|(prev_idx, _, _)| index >= *prev_idx)
                    {
                        let err = step["error"]["fullError"].as_str().map(str::to_owned);
                        child.last_step_status = Some((index, st.to_owned(), err));
                    }
                }
                child.steps.insert(index, step.clone());
            }
        }
        for metadata in
            update["mainTrajectoryUpdate"]["generatorMetadatasUpdate"]["generatorMetadatas"]
                .as_array()
                .into_iter()
                .flatten()
        {
            if let Some(model) = concrete_model(&metadata["chatModel"]["responseModel"]) {
                child.model = Some(model);
            }
        }
        let withdrawn: Vec<String> = child
            .inputs
            .iter()
            .filter(|(_, (index, _))| !child.steps.get(index).is_some_and(question_pending))
            .map(|(id, _)| id.clone())
            .collect();
        for request_id in withdrawn {
            child.inputs.remove(&request_id);
            Self::emit(
                &self.output,
                child,
                AgentEvent::UserInputResolved {
                    request_id,
                    answers: serde_json::Map::new(),
                },
            )
            .await;
        }
        let withdrawn_approvals: Vec<String> = child
            .approvals
            .iter()
            .filter(|(_, index)| !child.steps.get(index).is_some_and(permission_pending))
            .map(|(id, _)| id.clone())
            .collect();
        for request_id in withdrawn_approvals {
            child.approvals.remove(&request_id);
            Self::emit(
                &self.output,
                child,
                AgentEvent::ApprovalResolved {
                    request_id,
                    decision: ApprovalDecision::Cancel,
                },
            )
            .await;
        }
        for (&index, step) in &child.steps {
            for (item_id, content, done) in items(index, step)? {
                let item_id = format!("{id}:{item_id}");
                let mut content = content;
                if let Some(error) = step["error"]["fullError"].as_str() {
                    match &mut content {
                        ItemContent::CommandExecution { output, .. } if output.is_empty() => {
                            *output = error.into()
                        }
                        ItemContent::ToolCall { output, .. }
                            if output.as_ref().is_none_or(String::is_empty) =>
                        {
                            *output = Some(error.into())
                        }
                        _ => {}
                    }
                }
                let digest = item_digest(&content, done);
                if child
                    .items
                    .get(&item_id)
                    .is_some_and(|&previous| previous == digest)
                {
                    continue;
                }
                let existed = child
                    .items
                    .insert(item_id.clone(), digest)
                    .is_some();
                let item = ThreadItem {
                    id: item_id,
                    parent_item_id: Some(id.clone()),
                    content,
                };
                let event = if done {
                    AgentEvent::ItemCompleted(item)
                } else if existed {
                    AgentEvent::ItemUpdated(item)
                } else {
                    AgentEvent::ItemStarted(item)
                };
                Self::emit(&self.output, child, event).await;
            }
            if permission_pending(step) && !child.requested.contains(&index) {
                let request = permission_request(
                    step,
                    &child.trajectory,
                    index,
                    &child.parent_turn,
                    Some(id.clone()),
                )?;
                child.requested.insert(index);
                child.approvals.insert(request.id.clone(), index);
                Self::emit(&self.output, child, AgentEvent::ApprovalRequested(request)).await;
            }
        }
        for (&index, step) in &child.steps {
            if question_pending(step) && child.requested.insert(index) {
                let raw = step["requestedInteraction"]["askQuestion"]["questions"]
                    .as_array()
                    .ok_or_else(|| failure("Missing native child questions"))?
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
                let request_id = format!("agy-question-{}-{index}", child.trajectory);
                child.inputs.insert(request_id.clone(), (index, raw));
                Self::emit(
                    &self.output,
                    child,
                    AgentEvent::UserInputRequested {
                        request_id,
                        questions,
                        delivery: UserInputDelivery::Blocking,
                    },
                )
                .await;
            }
        }
        if let Some((&index, _)) = child
            .steps
            .iter()
            .find(|(_, step)| unsupported_interaction(step))
        {
            return Err(failure(format!(
                "Unsupported native child interaction at step {index}"
            )));
        }
        if let Some((rank, result)) = child.extract_result()
            && rank >= child.result_rank
        {
            child.result = Some(result);
            child.result_rank = rank;
        }
        let failure = child.invocation_failure();
        if idle && child.running && child.inputs.is_empty() {
            child.running = false;
            if let Some(message) = &failure {
                Self::emit(
                    &self.output,
                    child,
                    AgentEvent::TurnFailed {
                        code: "agy.native_child_failed".into(),
                        message: message.clone(),
                    },
                )
                .await;
            }
            Self::emit(
                &self.output,
                child,
                AgentEvent::TurnCompleted {
                    turn_id: child.trajectory.clone(),
                    status: if failure.is_some() {
                        TurnStatus::Failed
                    } else if child.invocation_cancelled() {
                        TurnStatus::Interrupted
                    } else {
                        TurnStatus::Completed
                    },
                    usage: None,
                },
            )
            .await;
        }
        if idle && child.cancel_requested && !child.cancellation_seen {
            child.cancellation_unconfirmed = true;
        }
        let unconfirmed_cancel = idle && child.cancellation_unconfirmed;
        if idle {
            child.cancel_requested = false;
        }
        let status = if idle && failure.is_some() {
            "failed"
        } else if unconfirmed_cancel {
            "unknown"
        } else if idle && (child.killed || child.invocation_cancelled()) {
            "cancelled"
        } else if idle {
            match child.kind {
                ChildKind::Swarm => "waiting",
                ChildKind::Subagent | ChildKind::Workflow => {
                    if child.has_run { "completed" } else { "pending" }
                }
            }
        } else {
            "running"
        };
        let is_terminal = matches!(status, "completed" | "failed" | "cancelled");
        let child_kind = child.kind;
        let child_pending_empty = child.inputs.is_empty() && child.approvals.is_empty();
        Self::patch(&self.output, child, status, if status == "unknown" && unconfirmed_cancel {
            Some("The provider became idle without reporting cancellation; termination was not confirmed")
        } else if idle { failure.as_deref() } else { None }).await;
        let native = child.native.clone();
        let steps = std::mem::take(&mut child.steps);
        let turn = child.parent_turn.clone();
        let res = self.discover(&native, &steps, &turn, Some(&id)).await;
        if is_terminal && child_kind != ChildKind::Swarm && child_pending_empty {
            if let Some(mut finished_child) = self.nodes.remove(&id) {
                if let Some(reader) = finished_child.reader.take() {
                    reader.abort();
                }
                finished_child.clear_heavy_state();
            }
            self.record_finished(id);
        } else if let Some(child) = self.nodes.get_mut(&id) {
            for (k, v) in steps {
                child.steps.entry(k).or_insert(v);
            }
            child.prune_terminal_steps();
            if idle || is_terminal {
                child.prune_requested_on_idle();
            }
        }
        res
    }

    pub(super) async fn answer(
        &mut self,
        request: &str,
        answers: &serde_json::Map<String, Value>,
    ) -> Result<bool, RuntimeError> {
        let Some(child) = self
            .nodes
            .values_mut()
            .find(|child| child.inputs.contains_key(request))
        else {
            return Ok(false);
        };
        let (index, questions) = &child.inputs[request];
        let responses: Vec<Value> = questions.iter().enumerate().map(|(i, question)| {
            let answer = answers.get(&i.to_string()).unwrap_or(&Value::Null);
            let texts: Vec<&str> = answer.as_array().into_iter().flatten().filter_map(Value::as_str).chain(answer.as_str()).collect();
            let options: Vec<&Value> = question["options"].as_array().into_iter().flatten().collect();
            let selected: Vec<Value> = options.iter().filter(|v| texts.iter().any(|t| v["text"] == *t || v["id"] == *t)).map(|v| v["id"].clone()).collect();
            let written: Vec<&str> = texts.into_iter().filter(|t| !options.iter().any(|v| v["text"] == *t || v["id"] == *t)).collect();
            json!({"question":question["question"],"selectedOptionIds":selected,"writeInResponse":written.join("\n"),"skipped":answer.is_null()})
        }).collect();
        if let Err(error) = child.native.interact(&child.trajectory, *index, json!({"askQuestion":{"responses":if answers.is_empty(){Vec::new()}else{responses},"cancelled":answers.is_empty()}})).await {
            Self::emit(&self.output, child, AgentEvent::ControlDelivery {request_id:request.into(),operation:"user_input".into(),status:"failed".into(),error:Some(json!({"code":error.code,"message":error.message}))}).await;
        } else {
            child.inputs.remove(request);
            Self::emit(&self.output, child, AgentEvent::UserInputResolved {request_id:request.into(),answers:answers.clone()}).await;
        }
        Ok(true)
    }

    pub(super) async fn cancel(&mut self, id: Option<&str>) {
        if let Some(id) = id
            && let Some(child) = self.nodes.get_mut(id)
            && !child.running
        {
            child.cancel_requested = false;
            self.output.send(AgentEvent::Origin {
                turn_id: child.parent_turn.clone(), agent_id: None,
                event: Box::new(AgentEvent::NativeAgentUpdate { patch: json!({
                    "agent_id":id,"cancel_requested":false,"cancel_supported":false,
                    "cancel_reason":"No active native invocation was observed when cancellation was delivered"
                }) }),
            }).await;
            return;
        }
        for child in self
            .nodes
            .values_mut()
            .filter(|child| id.is_none_or(|id| child.native.session == id) && child.running)
        {
            child.cancel_requested = true;
            child.cancellation_seen = false;
            child.cancellation_unconfirmed = false;
            Self::patch(&self.output, child, "running", None).await;
            if let Err(error) = child
                .native
                .call(
                    "CancelCascadeInvocation",
                    json!({"cascadeId":child.native.session,"killBackgroundTasks":true}),
                )
                .await
            {
                child.cancel_requested = false;
                Self::patch(&self.output, child, "unknown", Some(&error.message)).await;
            }
        }
    }

    pub(super) async fn disconnected(&mut self) {
        let output = self.output.clone();
        for child in self
            .nodes
            .values_mut()
            .filter(|child| child.has_unconfirmed_termination())
        {
            Self::patch(
                &output,
                child,
                "unknown",
                Some("The provider disconnected before native execution termination was confirmed"),
            )
            .await;
        }
    }

    pub(super) async fn approval(
        &mut self,
        request: &str,
        decision: &ApprovalDecision,
    ) -> Result<bool, RuntimeError> {
        let Some(child) = self
            .nodes
            .values_mut()
            .find(|child| child.approvals.contains_key(request))
        else {
            return Ok(false);
        };
        let index = child.approvals[request];
        let allow = matches!(decision, ApprovalDecision::Option(id) if id == "allow");
        if let Err(error) = child
            .native
            .interact(
                &child.trajectory,
                index,
                json!({"permission":{"allow":allow,"persistGrants":{}}}),
            )
            .await
        {
            Self::emit(
                &self.output,
                child,
                AgentEvent::ControlDelivery {
                    request_id: request.into(),
                    operation: "approval".into(),
                    status: "failed".into(),
                    error: Some(json!({"code":error.code,"message":error.message})),
                },
            )
            .await;
            return Ok(true);
        }
        child.approvals.remove(request);
        Self::emit(
            &self.output,
            child,
            AgentEvent::ApprovalResolved {
                request_id: request.into(),
                decision: decision.clone(),
            },
        )
        .await;
        Ok(true)
    }
}

pub(super) fn permission_request(
    step: &Value,
    trajectory: &str,
    index: usize,
    turn: &str,
    parent: Option<String>,
) -> Result<ApprovalRequest, RuntimeError> {
    let permission = &step["requestedInteraction"]["permission"];
    let call = &step["metadata"]["toolCall"];
    let input = arguments(call)?;
    let name = call["name"].as_str().unwrap_or("native_tool");
    let target = permission["resource"]["target"].as_str().unwrap_or("");
    let kind = match permission["resource"]["action"].as_str() {
        Some("command") => ApprovalKind::ExecCommand {
            command: target.into(),
            cwd: None,
            reason: None,
        },
        Some("write_file") => ApprovalKind::FileChange {
            changes: Vec::new(),
            reason: Some(target.into()),
        },
        Some("read_file") => ApprovalKind::FileRead {
            detail: target.into(),
        },
        _ => ApprovalKind::ToolUse {
            name: name.into(),
            input: input.clone(),
            detail: permission["actionDescription"]
                .as_str()
                .unwrap_or(name)
                .into(),
        },
    };
    Ok(ApprovalRequest {
        id: format!("agy-native-{trajectory}-{index}"),
        turn_id: Some(turn.into()),
        parent_item_id: parent,
        tool_call_id: call["id"].as_str().map(str::to_owned),
        native_execution: Some(
            json!({"tool_name":name,"action":name,"arguments":input,"resource_kind":match permission["resource"]["action"].as_str(){Some("command")=>"process",Some("read_file"|"write_file")=>"file",_=>"mcp"},"native_interaction":step["requestedInteraction"]}),
        ),
        kind,
        options: vec![
            ApprovalOption {
                id: "allow".into(),
                label: "Allow".into(),
                kind: ApprovalOptionKind::AllowOnce,
            },
            ApprovalOption {
                id: "deny".into(),
                label: "Deny".into(),
                kind: ApprovalOptionKind::RejectOnce,
            },
        ],
    })
}
