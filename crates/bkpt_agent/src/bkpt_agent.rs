// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Zed tools route into the already-owned BKPT runtime. No probe subprocess here.
use agent::{
    AgentTool, Thread, ToolCallEventStream, ToolInput, ToolPermissionContext,
    ToolPermissionDecision, decide_permission_from_settings,
};
use agent_client_protocol::v2::schema as acp;
use agent_settings::AgentSettings;
use futures::{FutureExt, future::Either};
use acp_thread::AcpThread;
use gpui::{App, AsyncApp, Context, EntityId, SharedString, Task, TaskExt as _, WeakEntity};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use settings::Settings;
use std::cell::RefCell;
use std::sync::Arc;

fn core_status(snapshot: &bkpt_debug_runtime::Snapshot) -> Vec<serde_json::Value> {
    snapshot.connection.as_ref().into_iter().flat_map(|connection| connection.cores())
        .map(|(role, core)| json!({"role":role,"endpoint":core.endpoint,"state":format!("{:?}",core.state),
            "stop_id":core.stop_id,"state_revision":core.state_revision,"source_revision":core.source_revision,
            "images":core.artifacts.keys().map(|image| &image.0).collect::<Vec<_>>()})).collect()
}

mod bench_tool;
mod external_bridge;
mod firmware_tool;
mod setup_tool;
mod system_tool;
mod viewalyzer_tool;
mod views_tool;

pub use external_bridge::relay_main;

pub fn init(cx: &mut App) {
    external_bridge::init(cx);
    cx.observe_new(|thread: &mut Thread, _, cx: &mut Context<Thread>| {
        if thread.is_subagent() {
            return;
        }
        thread.add_tool(system_tool::SystemTool { project: thread.project().entity_id(), conversation:thread.id().to_string() });
        thread.add_tool(setup_tool::SetupTool { project: thread.project().entity_id() });
        thread.add_tool(firmware_tool::FirmwareTool {
            project: thread.project().downgrade(),
        });
        thread.add_tool(bench_tool::BenchTool::new(thread.project().entity_id(), thread.id().to_string()));
        thread.add_tool(viewalyzer_tool::ViewAlyzerTool::new(thread.project().entity_id()));
        thread.add_tool(views_tool::ViewsTool::new(thread.project().entity_id()));
        let project = thread.project().entity_id();
        let conversation = thread.id().to_string();
        thread.add_tool(DebugTool {
            project,
            conversation: conversation.clone(),
            thread: TurnOwner::Native(cx.entity().downgrade()),
            monitor: RefCell::new(None),
        });
        let stopping_conversation = conversation.clone();
        let entity = cx.entity();
        cx.subscribe(&entity, move |_, _, _: &agent::CancellationStarted, cx| {
            agent_turn_stopped(project, &stopping_conversation, cx);
        })
        .detach();
        cx.on_release(move |_, cx| agent_conversation_ended(project, conversation, cx))
            .detach();
    })
    .detach();
}

/// The agent's turn was stopped: end its bench requests and take back the
/// debug session it drives or is waiting for.
fn agent_turn_stopped(project: EntityId, conversation: &str, cx: &mut App) {
    bkpt_host::agent_bench_conversation_ended(project, conversation, cx);
    if let Ok(runtime) = bkpt_host::debug_runtime_for_project(project, cx) {
        let snapshot = runtime.snapshots().borrow().agent_view();
        if runtime.control_changes().borrow().generation == snapshot.control.revocation
            && (snapshot.control.driven_by(conversation)
                || snapshot
                    .control
                    .pending
                    .as_ref()
                    .is_some_and(|request| request.conversation == conversation))
        {
            runtime.take_control("Agent turn stopped");
        }
    }
}

fn agent_conversation_ended(project: EntityId, conversation: String, cx: &mut App) {
    bkpt_host::agent_bench_conversation_ended(project, &conversation, cx);
    if let Ok(runtime) = bkpt_host::debug_runtime_for_project(project, cx) {
        if let Err(error) = runtime.agent_conversation(conversation, false) {
            log::warn!("{error}");
        }
    }
}

/// The conversation whose turn `bkpt_debug` interrupts when a human takes control.
#[derive(Clone)]
enum TurnOwner {
    Native(WeakEntity<Thread>),
    External(WeakEntity<AcpThread>),
}

impl TurnOwner {
    /// False once the conversation is gone.
    fn interrupt(&self, cx: &mut AsyncApp) -> bool {
        match self {
            TurnOwner::Native(thread) => thread
                .update(cx, |thread, cx| thread.request_cancel(cx).detach())
                .is_ok(),
            TurnOwner::External(thread) => thread
                .update(cx, |thread, cx| thread.cancel(cx).detach_and_log_err(cx))
                .is_ok(),
        }
    }
}

/// Debug the target already attached in BKPT views. Call status first, then
/// request_control with a reason and wait for the human to grant control. A grant
/// lasts across tool calls until released or taken over. Never silently reacquire
/// after a human takeover. Use catalog for the complete Toolkit directory (including
/// operations this host cannot execute), discover for keyword search across categories,
/// describe for its argument schema, and execute for ordinary stepping,
/// inspection and breakpoint edits through the same handlers as BKPT buttons.
/// For run.step, count can perform up to 10 consecutive steps without another
/// reasoning turn; every stop is published to the views and interruption stops
/// the sequence. Choose ordinary commands from the negotiated directory. Never
/// launch a second debugger, GDB script, or Toolkit CLI against this probe. Read
/// the bkpt-debug skill. Observation outcome and truncation are authoritative; an
/// unrelated stop or an unknown outcome is inconclusive. attach asks the human
/// before attaching and halting the configured target, with optional record:true.
/// Recording starts at attach; never disconnect an existing session to enable it.
/// end is allowed only for the exact creator conversation while it holds control.
/// flash programs the board with the configured flash command, without asking the
/// human; use it after a successful build and before attach. It is refused on
/// simulated targets and during a debug session. start resets and starts the IDE-selected cores with configured launch settings.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DebugInput {
    action: DebugAction,
    /// Core operations: use a role from status (optional with one connected core).
    /// Engine and target operations: omit this field.
    core_role: Option<String>,
    /// Optional saved context from context.open or rtos.task.open, for inspection.
    context_id: Option<String>,
    /// Required for request_control. Explain the investigation to the human.
    reason: Option<String>,
    /// Required by describe and execute. Choose from catalog.
    operation: Option<String>,
    /// Toolkit arguments for execute, as described by describe.
    arguments: Option<serde_json::Value>,
    /// Optional repetition for execute/run.step only; 1 to 10.
    count: Option<u32>,
    /// Attach-time session recording preference; omit to use BKPT settings.
    record: Option<bool>,
    /// Optional discovery category; omit to search or browse across all families.
    category: Option<String>,
    /// Required for discover: keywords or an operation name, up to 512 bytes.
    query: Option<String>,
    /// Catalog/search page offset, returned as next_offset.
    offset: Option<usize>,
    /// Page size 1..128; catalog defaults to 128, discover to 5.
    limit: Option<usize>,
    /// flash only: the flash command name, required when several are configured.
    profile: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum DebugAction {
    Status,
    Catalog,
    Discover,
    Describe,
    Execute,
    Start,
    Attach,
    End,
    RequestControl,
    Release,
    Flash,
}

impl DebugInput {
    fn validate(&self) -> Result<(), String> {
        if self.profile.as_ref().is_some_and(|profile| {
            !matches!(self.action, DebugAction::Flash) || profile.trim().is_empty() || profile.len() > 128
        }) {
            return Err("Only flash accepts a profile of 1..128 bytes".into());
        }
        if self.context_id.is_some() && (!matches!(self.action, DebugAction::Execute)
            || self.context_id.as_ref().is_some_and(|id| id.is_empty() || id.len() > 256)) {
            return Err("Only execute accepts a context_id of 1..256 bytes".into());
        }
        if matches!(self.action, DebugAction::Catalog | DebugAction::Discover) {
            if self.reason.is_some() || self.operation.is_some()
                || self.arguments.is_some() || self.count.is_some() || self.record.is_some() {
                return Err("Discovery accepts only category, query, offset, limit and core_role".into());
            }
            if self.limit.is_some_and(|limit| !(1..=128).contains(&limit))
                || self.offset.is_some_and(|offset| offset > 100000)
                || self.category.as_ref().is_some_and(|category| category.is_empty() || category.len()>64)
                || self.core_role.as_ref().is_some_and(|role| role.is_empty() || role.len()>128) {
                return Err("Invalid discovery page, category or core role".into());
            }
            if matches!(self.action, DebugAction::Discover) {
                if self.query.as_ref().is_none_or(|query| query.trim().is_empty() || query.len()>512) {
                    return Err("discover requires query of 1..512 bytes".into());
                }
            } else if self.query.is_some() { return Err("Use discover for a query".into()); }
            return Ok(());
        }
        if self.category.is_some() || self.query.is_some() || self.offset.is_some() || self.limit.is_some() {
            return Err("Only catalog and discover accept discovery arguments".into());
        }
        if self.record.is_some() && !matches!(self.action, DebugAction::Attach | DebugAction::Start) {
            return Err(
                "Recording is selected at attach; an existing session stays connected".into(),
            );
        }
        if matches!(self.action, DebugAction::Describe | DebugAction::Execute) {
            if self.reason.is_some()
                || self
                    .operation
                    .as_ref()
                    .is_none_or(|name| name.is_empty() || name.len() > 128)
            {
                return Err(
                    "describe and execute require operation and do not accept reason"
                        .into(),
                );
            }
            if matches!(self.action, DebugAction::Describe)
                && (self.arguments.is_some() || self.count.is_some())
            {
                return Err("describe accepts only operation and core_role".into());
            }
            if self.count.is_some_and(|count| {
                count == 0 || count > 10 || self.operation.as_deref() != Some("run.step")
            }) {
                return Err("count must be 1 to 10 and is supported only for run.step".into());
            }
            return Ok(());
        }
        if self.operation.is_some() || self.arguments.is_some() || self.count.is_some() {
            return Err("Only describe and execute accept operation arguments".into());
        }
        match self.action {
            DebugAction::RequestControl => {
                if self.core_role.is_some()
                    || self
                        .reason
                        .as_ref()
                        .is_none_or(|reason| reason.trim().is_empty() || reason.len() > 1024)
                {
                    return Err(
                        "request_control requires a reason and accepts no core_role"
                            .into(),
                    );
                }
            }
            _ if self.core_role.is_some() || self.reason.is_some() => {
                return Err("This action accepts neither core_role nor reason".into());
            }
            _ => {}
        }
        Ok(())
    }
}

fn writer_choices() -> Vec<acp::PermissionOption> {
    vec![
        acp::PermissionOption::new("allow", "Allow once", acp::PermissionOptionKind::AllowOnce),
        acp::PermissionOption::new("deny", "Deny", acp::PermissionOptionKind::RejectOnce),
    ]
}

/// False when the engineer's tool permission settings allow this call
/// without asking (the agent panel's YOLO toggle sets that for every tool).
fn asks_first(context: &ToolPermissionContext, cx: &App) -> bool {
    !matches!(
        decide_permission_from_settings(
            &context.tool_name,
            &context.input_values,
            AgentSettings::get_global(cx),
        ),
        ToolPermissionDecision::Allow
    )
}

/// What a rule is matched against for a flash: the profile, programmer and
/// probe serial that would run, never only what the agent typed.
fn flash_permission(plan: &bkpt_debug_runtime::flash::FlashPlan) -> ToolPermissionContext {
    let mut values = vec![
        "flash".into(),
        plan.profile.name.clone(),
        plan.executable.display().to_string(),
        plan.kind.clone(),
        plan.serial.clone(),
    ];
    // The resolved arguments, so a rule can match the script or file the programmer is given.
    values.extend(plan.arguments.iter().cloned());
    ToolPermissionContext::new(DebugTool::NAME, values)
}

/// The reading actions, checked against a deny rule before any debugger work.
fn read_permission(input: &DebugInput) -> Option<ToolPermissionContext> {
    let values = match input.action {
        DebugAction::Status => vec!["status".into()],
        DebugAction::Release => vec!["release".into()],
        DebugAction::Catalog | DebugAction::Discover => {
            let verb = if matches!(input.action, DebugAction::Catalog) { "catalog" } else { "discover" };
            [Some(verb.to_owned()), input.category.clone(), input.query.clone()].into_iter().flatten().collect()
        }
        DebugAction::Describe => {
            [Some("describe".to_owned()), input.operation.clone()].into_iter().flatten().collect()
        }
        _ => return None,
    };
    Some(ToolPermissionContext::new(DebugTool::NAME, values))
}

fn reject_writer_denial(context: &ToolPermissionContext, cx: &App) -> Result<(), String> {
    match decide_permission_from_settings(
        &context.tool_name,
        &context.input_values,
        AgentSettings::get_global(cx),
    ) {
        ToolPermissionDecision::Deny(reason) => Err(reason),
        _ => Ok(()),
    }
}

struct DebugTool {
    project: EntityId,
    conversation: String,
    thread: TurnOwner,
    monitor: RefCell<Option<(std::sync::Weak<bkpt_debug_runtime::Runtime>, Task<()>)>>,
}

struct PendingControl {
    runtime: Arc<bkpt_debug_runtime::Runtime>,
    request_id: Option<u64>,
}
impl Drop for PendingControl {
    fn drop(&mut self) {
        if let Some(id) = self.request_id {
            if let Err(error) = self.runtime.deny_agent_control(id) {
                log::warn!("{error}");
            }
        }
    }
}

impl DebugTool {
    fn observe_control(&self, runtime: Arc<bkpt_debug_runtime::Runtime>, cx: &mut App) {
        if self
            .monitor
            .borrow()
            .as_ref()
            .and_then(|(previous, _)| previous.upgrade())
            .is_some_and(|previous| Arc::ptr_eq(&previous, &runtime))
        {
            return;
        }
        if let Err(error) = runtime.agent_conversation(self.conversation.clone(), true) {
            log::warn!("{error}");
        }
        let weak = Arc::downgrade(&runtime);
        let thread = self.thread.clone();
        let conversation = self.conversation.clone();
        let mut changes = runtime.control_changes();
        let mut snapshots = runtime.snapshots();
        let task = cx.spawn(async move |cx| {
            let mut interruption = snapshots.borrow().control.interruption.clone();
            loop {
                let signal_changed = {
                    let signal = changes.changed().fuse();
                    let state = snapshots.changed().fuse();
                    futures::pin_mut!(signal, state);
                    match futures::future::select(signal, state).await {
                        Either::Left((Ok(()), _)) => true,
                        Either::Right((Ok(()), _)) => false,
                        _ => break,
                    }
                };
                let affected = if signal_changed {
                    let change = changes.borrow_and_update().clone();
                    change.cancel_turn
                        && change.affected_conversation.as_deref() == Some(conversation.as_str())
                } else {
                    let snapshot = snapshots.borrow_and_update().clone();
                    let revoked = snapshot.control.interruption != interruption
                        && snapshot
                            .control
                            .interruption
                            .as_ref()
                            .is_some_and(|(_, affected)| affected == &conversation);
                    interruption = snapshot.control.interruption.clone();
                    revoked
                };
                if affected && !thread.interrupt(cx) {
                    break;
                }
            }
        });
        *self.monitor.borrow_mut() = Some((weak, task));
    }
}
impl AgentTool for DebugTool {
    type Input = DebugInput;
    type Output = String;
    const NAME: &'static str = "bkpt_debug";
    fn kind() -> acp::ToolKind {
        acp::ToolKind::Execute
    }
    fn allow_in_restricted_mode() -> bool {
        false
    }
    fn initial_title(
        &self,
        input: Result<Self::Input, serde_json::Value>,
        _: &mut App,
    ) -> SharedString {
        match input {
            Ok(DebugInput { action: DebugAction::Catalog | DebugAction::Discover, .. }) => "Browse Toolkit capabilities".into(),
            Ok(DebugInput { action: DebugAction::Describe, operation: Some(operation), .. }) => format!("Describe Toolkit {operation}").into(),
            Ok(DebugInput { action: DebugAction::Start, .. }) => "Start the configured debug session".into(),
            Ok(DebugInput {
                action: DebugAction::Attach,
                ..
            }) => "Attach BKPT debugger and halt configured cores".into(),
            Ok(DebugInput {
                action: DebugAction::End,
                ..
            }) => "End the session created by this agent".into(),
            Ok(DebugInput {
                action: DebugAction::Execute,
                operation: Some(operation),
                count,
                ..
            }) => format!(
                "BKPT: {operation}{}",
                count
                    .filter(|count| *count > 1)
                    .map(|count| format!(" × {count}"))
                    .unwrap_or_default()
            )
            .into(),
            Ok(DebugInput {
                action: DebugAction::RequestControl,
                ..
            }) => "Request control of the BKPT debug session".into(),
            Ok(DebugInput {
                action: DebugAction::Release,
                ..
            }) => "Release BKPT agent control".into(),
            Ok(DebugInput {
                action: DebugAction::Flash,
                profile,
                ..
            }) => match profile {
                Some(profile) => format!("Flash the configured firmware with {profile}").into(),
                None => "Flash the configured firmware".into(),
            },
            _ => "Inspect BKPT debugger status".into(),
        }
    }
    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let input = input.recv().await.map_err(|error| error.to_string())?;
            input.validate()?;
            if matches!(input.action, DebugAction::Flash) {
                // The owner chose unattended flashing for agent runs, so there is no
                // decision prompt; a deny rule in the tool permissions still applies,
                // checked against the profile and probe Studio resolved.
                let permitted = Box::new(|plan: &bkpt_debug_runtime::flash::FlashPlan, cx: &App| {
                    reject_writer_denial(&flash_permission(plan), cx)
                });
                return cx.update(|cx| bkpt_host::agent_flash(self.project, input.profile, permitted, cx))?.await;
            }
            if let Some(context) = read_permission(&input) {
                cx.update(|cx| reject_writer_denial(&context, cx))?;
            }
            let runtime = cx.update(|cx| bkpt_host::debug_runtime_for_project(self.project, cx))?;
            cx.update(|cx| self.observe_control(runtime.clone(), cx));
            if matches!(input.action, DebugAction::Catalog | DebugAction::Discover | DebugAction::Describe) {
                runtime.load_agent_catalog()?.await.map_err(|_| "Debugger closed before directory negotiation completed")??;
            }
            let approved = runtime.snapshots().borrow().agent_view();
            match input.action {
                DebugAction::Attach | DebugAction::Start => {
                    let start = matches!(input.action, DebugAction::Start);
                    if approved.connection.is_some() { return Err("A session already exists. Request control of it; do not reconnect it for recording".into()); }
                    let launch = if start { Some(cx.update(|cx| bkpt_host::configured_agent_launch(self.project, cx))?) } else { None };
                    let setup = approved.configuration.as_ref().ok_or("Configure a target in BKPT views first")?;
                    let hardware = &launch.as_ref().unwrap_or(setup).local.hardware;
                    let record = input.record.unwrap_or(launch.as_ref().unwrap_or(setup).record_sessions);
                    let context = ToolPermissionContext::new(Self::NAME, vec![if start { "start" } else { "attach" }.into(), hardware.serial.clone()]);
                    cx.update(|cx| reject_writer_denial(&context, cx))?;
                    let asked = cx.update(|cx| asks_first(&context, cx));
                    if asked {
                        let decision = cx.update(|cx| event_stream.prompt_for_decision(Some(format!(
                            "{} configured target {} with {} probe {}? Recording: {}. This conversation will create and initially control the session.",
                            if start { "Reset and start" } else { "Attach and halt" },
                            hardware.board, hardware.probe_kind, hardware.serial, if record { "on" } else { "off" }
                        )), None, writer_choices(), cx));
                        if decision.await.map_err(|error| error.to_string())?.0.as_ref() != "allow" { return Err("Attach denied".into()); }
                    }
                    cx.update(|cx| reject_writer_denial(&context, cx))?;
                    let allowed_by = if asked { bkpt_debug_runtime::GrantedBy::Human } else { bkpt_debug_runtime::GrantedBy::Settings };
                    if let Some(expected) = &launch {
                        let current = cx.update(|cx| bkpt_host::configured_agent_launch(self.project, cx))?;
                        if expected != &current { return Err("Launch selection changed during approval. Request start again.".into()); }
                    }
                    let result = runtime.agent_open_at(self.conversation.clone(), input.record, allowed_by, &approved, launch)?
                        .await.map_err(|_| "Debugger closed before attach completed")??;
                    Ok(result.to_string())
                }
                DebugAction::End => {
                    let context = ToolPermissionContext::new(Self::NAME, vec!["end".into()]);
                    cx.update(|cx| reject_writer_denial(&context, cx))?;
                    let cleanup = runtime.agent_end_at(self.conversation.clone(), &approved)?
                        .await.map_err(|_| "Debugger closed before End cleanup was delivered")??;
                    serde_json::to_string(&cleanup).map_err(|error| error.to_string())
                }
                DebugAction::Catalog | DebugAction::Discover => {
                    bkpt_debug_runtime::agent_discovery::catalog(&approved, &self.conversation,
                        input.core_role.as_deref(), input.category.as_deref(), input.query.as_deref(),
                        input.offset.unwrap_or(0), input.limit.unwrap_or(if matches!(input.action, DebugAction::Discover) {5} else {128}))
                        .map(|value| value.to_string())
                }
                DebugAction::Describe => {
                    let name = input.operation.ok_or("operation is required")?;
                    bkpt_debug_runtime::agent_discovery::describe(&approved, &self.conversation,
                        input.core_role.as_deref(), &name).map(|value| value.to_string())
                }
                DebugAction::Execute => {
                    let name = input.operation.ok_or("operation is required")?;
                    let arguments = input.arguments.unwrap_or_else(|| json!({}));
                    let description = approved.toolkit_operations.iter().find(|operation| operation.name == name)
                        .ok_or("Describe an operation from the current catalog first")?;
                    let role = match input.core_role {
                        Some(role) => Some(role.as_str().into()),
                        None if description.scope != "core" => None,
                        None => {
                            let connection = approved.connection.as_ref().ok_or("Attach using BKPT views first")?;
                            if connection.cores().len() != 1 { return Err("Choose core_role from status".into()); }
                            Some(connection.cores().keys().next().ok_or("No connected core")?.clone())
                        }
                    };
                    let permission = ToolPermissionContext::new(Self::NAME, vec![name.clone(), arguments.to_string()]);
                    let mut steps = Vec::new();
                    let mut last = None;
                    for _ in 0..input.count.unwrap_or(1) {
                        cx.update(|cx| reject_writer_denial(&permission, cx))?;
                        if let Some(edit) = approved.agent_policy.breakpoint_edit(&name, &arguments)? {
                            let persistence = cx.update(|cx| bkpt_host::prepare_agent_breakpoint_edit(
                                self.project, &runtime, &self.conversation, role.as_ref().ok_or("Choose core_role")?, &edit, &approved, cx))?;
                            persistence.await?;
                        }
                        let current = runtime.snapshots().borrow().agent_view();
                        if current.session_epoch != approved.session_epoch || current.control.generation != approved.control.generation {
                            return Err(json!({"outcome":"cancelled_by_human","completed":steps,"message":"Session control changed; remaining steps were not sent"}).to_string());
                        }
                        let result = runtime.agent_execute_scoped_at(self.conversation.clone(), role.clone(), input.context_id.clone(), name.clone(), arguments.clone(), &current)?
                            .await.map_err(|_| "Debugger closed before the observation was delivered; inspect cleanup status")??;
                        steps.push(json!({"id":result.id,"outcome":result.outcome,"stop_id":result.stop_id,"state_revision":result.state_revision}));
                        let complete = result.outcome == "completed";
                        last = Some(result.encoded);
                        if !complete { break; }
                    }
                    Ok(format!("{{\"steps\":{},\"last\":{}}}", json!(steps), last.as_deref().unwrap_or("null")))
                }
                DebugAction::Status => {
                    let cores = core_status(&approved);
                    Ok(json!({"phase":format!("{:?}",approved.phase),"session_epoch":approved.session_epoch,
                        "cores":cores,"control":approved.control,"busy":approved.busy,"error":approved.error,
                        "recording_directory":approved.recording_directory,
                        "recording_active":approved.connection.is_some() && approved.recording_directory.is_some(),
                        "record_next_session":approved.configuration.as_ref().map(|setup| setup.record_sessions),
                        "configured_probe":approved.configuration.as_ref().map(|setup| json!({"kind":setup.local.hardware.probe_kind,"serial":setup.local.hardware.serial,"board":setup.local.hardware.board})),
                        "operations":approved.agent_operations.iter().map(|operation| &operation.name).collect::<Vec<_>>(),
                        "saved_contexts":approved.agent_contexts,
                        "shared_resources":approved.agent_resources,
                        "instruction":"Use the existing session and request_control when the human drives. If disconnected, attach requires human confirmation and supports record:true. Takeover invalidates prior control; request again before further debugging."}).to_string())
                }
                DebugAction::RequestControl => {
                    if approved.control.driven_by(&self.conversation) {
                        return Ok(json!({"granted":true,"control":approved.control}).to_string());
                    }
                    let reason = input.reason.ok_or("A reason is required")?;
                    let context = ToolPermissionContext::new(Self::NAME, vec!["request_control".into(), reason.clone()]);
                    cx.update(|cx| reject_writer_denial(&context, cx))?;
                    let request = runtime.request_agent_control_at(self.conversation.clone(), reason.clone(), &approved)?
                        .await.map_err(|_| "Debugger closed before the control request was registered")??;
                    let mut pending = PendingControl { runtime: runtime.clone(), request_id: Some(request.id) };
                    if cx.update(|cx| asks_first(&context, cx)) {
                    let decision = cx.update(|cx| event_stream.prompt_for_decision(
                        Some(if request.cleanup_only { format!("Give the creator control only to end this blocked session? {reason}") }
                            else { format!("Give this conversation control of the current BKPT debug session? {reason}") }),
                        None, writer_choices(), cx));
                    let mut snapshots = runtime.snapshots();
                    let granted_elsewhere = async {
                        let mut seen_request = false;
                        loop {
                            let snapshot = snapshots.borrow_and_update().clone();
                            if snapshot.session_epoch != approved.session_epoch {
                                return Err("stale_grant: The debug session changed".to_string());
                            }
                            if snapshot.control.driven_by(&self.conversation)
                                && snapshot.control.granted_request == Some(request.id) {
                                return Ok(());
                            }
                            if snapshot.control.pending.as_ref().is_some_and(|pending| pending.id == request.id) {
                                seen_request = true;
                            } else if seen_request || snapshot.control.generation != approved.control.generation {
                                return Err("Control request was denied, cancelled or superseded".into());
                            }
                            snapshots.changed().await.map_err(|_| "Debugger closed while requesting control")?;
                        }
                    };
                    let expiry = cx.background_executor().timer(std::time::Duration::from_secs(90));
                    let granted_elsewhere = async {
                        futures::pin_mut!(granted_elsewhere, expiry);
                        match futures::future::select(granted_elsewhere, expiry).await {
                            Either::Left((result, _)) => result,
                            Either::Right(_) => Err("Control request expired; request control again".into()),
                        }
                    };
                    futures::pin_mut!(decision, granted_elsewhere);
                    match futures::future::select(decision, granted_elsewhere).await {
                        Either::Left((selected, _)) => {
                            if selected.map_err(|error| error.to_string())?.0.as_ref() != "allow" {
                                return Err("Control request denied".into());
                            }
                            cx.update(|cx| reject_writer_denial(&context, cx))?;
                            let current = runtime.snapshots().borrow().agent_view();
                            if !(current.control.driven_by(&self.conversation) && current.control.granted_request == Some(request.id)) {
                                runtime.grant_agent_control(request.id)?.await
                                    .map_err(|_| "Debugger closed before the grant was confirmed")??;
                            }
                        }
                        Either::Right((result, _)) => {
                            result?;
                            cx.update(|cx| reject_writer_denial(&context, cx))?;
                        }
                    }
                    } else {
                        // The settings stand in for the engineer's click: grant the registered request.
                        let current = runtime.snapshots().borrow().agent_view();
                        if !(current.control.driven_by(&self.conversation) && current.control.granted_request == Some(request.id)) {
                            runtime.grant_agent_control_by(request.id, bkpt_debug_runtime::GrantedBy::Settings)?.await
                                .map_err(|_| "Debugger closed before the grant was confirmed")??;
                        }
                    }
                    cx.update(|cx| reject_writer_denial(&context, cx))?;
                    let current = runtime.snapshots().borrow().agent_view();
                    if !current.control.driven_by(&self.conversation)
                        || runtime.control_changes().borrow().generation != current.control.revocation {
                        return Err("stale_grant: Control was revoked during handoff".into());
                    }
                    pending.request_id = None;
                    Ok(json!({"granted":true,"control":runtime.snapshots().borrow().control,
                        "instruction":"Use the current observed session state. Human takeover revokes this grant immediately."}).to_string())
                }
                DebugAction::Release => {
                    let observed = runtime.release_agent_confirmed(self.conversation.clone()).await?;
                    Ok(json!({"release_requested":true,"released":true,"session_epoch":observed.session_epoch,
                        "handoff_complete":observed.control.phase == bkpt_debug_runtime::HandoffPhase::Ready,
                        "control":observed.control,"cores":core_status(&observed)}).to_string())
                }
                DebugAction::Flash => Err("flash is handled before the debug runtime".into()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_schema_has_an_object_root_and_inputs_are_action_specific() {
        let schema = serde_json::to_value(DebugTool::input_schema()).unwrap();
        assert_eq!(schema["type"], "object");
        assert!(schema.get("oneOf").is_none());
        assert!(schema["properties"]["action"].is_object());
        for value in [
            json!({"action":"run"}),
            json!({"action":"status","core_role":"application"}),
            json!({"action":"release","recipe":{"name":"inspect.stop"}}),
            json!({"action":"status","record":true}),
            json!({"action":"execute","operation":"run.continue","count":3}),
            json!({"action":"execute","operation":"run.step","count":11}),
            json!({"action":"describe","operation":"run.step","arguments":{}}),
            json!({"action":"discover"}),
            json!({"action":"catalog","query":"memory"}),
            json!({"action":"catalog","limit":129}),
            json!({"action":"execute","operation":"run.step","query":"step"}),
            json!({"action":"flash","core_role":"application"}),
            json!({"action":"flash","reason":"program the board"}),
            json!({"action":"flash","record":true}),
            json!({"action":"flash","operation":"run.step"}),
            json!({"action":"flash","profile":""}),
            json!({"action":"flash","profile":"x".repeat(129)}),
            json!({"action":"flash","image":"app.elf"}),
            json!({"action":"status","profile":"app"}),
            json!({"action":"attach","profile":"app"}),
        ] {
            assert!(
                serde_json::from_value::<DebugInput>(value)
                    .map_err(|error| error.to_string())
                    .and_then(|input| input.validate())
                    .is_err()
            );
        }
        for value in [
            json!({"action":"status"}),
            json!({"action":"catalog","category":"rtos","core_role":"application"}),
            json!({"action":"discover","query":"saved task registers","limit":5}),
            json!({"action":"describe","operation":"run.step","core_role":"application"}),
            json!({"action":"attach","record":true}),
            json!({"action":"execute","operation":"run.step","arguments":{"kind":"over"},"count":3}),
            json!({"action":"request_control","reason":"Inspect the halted loop"}),
            json!({"action":"flash"}),
            json!({"action":"flash","profile":"Both cores"}),
        ] {
            serde_json::from_value::<DebugInput>(value)
                .unwrap()
                .validate()
                .unwrap();
        }
    }

    fn settings(default: settings::ToolPermissionMode, deny: &[&str], cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            if !cx.has_global::<settings::SettingsStore>() {
                let store = settings::SettingsStore::test(cx);
                cx.set_global(store);
            }
            let mut settings = AgentSettings::get_global(cx).clone();
            settings.tool_permissions.default = default;
            let rules = agent_settings::ToolRules {
                always_deny: deny.iter().filter_map(|pattern| agent_settings::CompiledRegex::new(pattern, false)).collect(),
                ..Default::default()
            };
            settings.tool_permissions.tools.insert(DebugTool::NAME.into(), rules);
            AgentSettings::override_global(settings, cx);
        });
    }

    #[gpui::test]
    fn a_deny_rule_on_the_only_profile_blocks_a_flash_that_omits_profile(cx: &mut gpui::TestAppContext) {
        settings(settings::ToolPermissionMode::Allow, &["^bootloader$"], cx);
        // The agent wrote {"action":"flash"}; Studio resolved its only profile.
        let input: DebugInput = serde_json::from_value(json!({"action":"flash"})).unwrap();
        assert!(input.profile.is_none());
        let plan = bkpt_debug_runtime::flash::FlashPlan {
            target_key: [0; 32],
            profile: bkpt_debug_runtime::flash::FlashProfile { name: "bootloader".into(), ..Default::default() },
            root: "project".into(),
            executable: "STM32_Programmer_CLI".into(),
            arguments: vec![],
            images: vec![],
            kind: "stlink".into(),
            serial: "0671FF".into(),
            build: None,
        };
        cx.update(|cx| {
            let refused = reject_writer_denial(&flash_permission(&plan), cx);
            assert!(refused.is_err(), "the resolved profile name is matched");
            let other = bkpt_debug_runtime::flash::FlashPlan {
                profile: bkpt_debug_runtime::flash::FlashProfile { name: "application".into(), ..Default::default() },
                ..plan.clone()
            };
            assert!(reject_writer_denial(&flash_permission(&other), cx).is_ok());
        });
        settings(settings::ToolPermissionMode::Allow, &["0671FF"], cx);
        cx.update(|cx| assert!(reject_writer_denial(&flash_permission(&plan), cx).is_err(), "the probe serial is matched"));
        settings(settings::ToolPermissionMode::Allow, &[r"flash_script\.py$"], cx);
        let scripted = bkpt_debug_runtime::flash::FlashPlan {
            arguments: vec!["-u".into(), "D:/project/flash_script.py".into()],
            ..plan.clone()
        };
        cx.update(|cx| {
            assert!(reject_writer_denial(&flash_permission(&scripted), cx).is_err(), "a resolved argument is matched");
            assert!(reject_writer_denial(&flash_permission(&plan), cx).is_ok());
        });
    }

    #[gpui::test]
    async fn a_denied_read_is_refused_before_any_debugger_work(cx: &mut gpui::TestAppContext) {
        settings(settings::ToolPermissionMode::Allow, &["^status$"], cx);
        let tool = Arc::new(DebugTool {
            project: EntityId::from(1u64),
            conversation: "conversation-1".into(),
            thread: TurnOwner::Native(WeakEntity::new_invalid()),
            monitor: RefCell::new(None),
        });
        let input: DebugInput = serde_json::from_value(json!({"action":"status"})).unwrap();
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx.update(|cx| tool.clone().run(ToolInput::resolved(input), stream, cx)).await;
        // This test registers no Studio host, so reaching the debugger lookup
        // would fail differently; the rule refuses first.
        let refused = refused.expect_err("denied");
        assert!(!refused.contains("BKPT views"), "refused by the rule: {refused}");
        assert!(read_permission(&serde_json::from_value(json!({"action":"discover","query":"memory"})).unwrap())
            .is_some_and(|context| context.input_values == ["discover", "memory"]));
    }

    #[test]
    fn removed_recipes_are_absent_from_the_tool_schema() {
        let schema = serde_json::to_value(DebugTool::input_schema()).unwrap();
        assert!(schema["properties"].get("recipe").is_none());
        assert!(serde_json::from_value::<DebugInput>(json!({"action":"run","recipe":{"name":"inspect.stop"}})).is_err());
    }

}
