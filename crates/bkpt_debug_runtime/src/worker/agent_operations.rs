// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    agent_operations::{self as operations, Decoded, Reduced},
    agent_policy::{Contract, Family},
};
use serde_json::{Value, json};

pub(super) struct Pending {
    id: u64,
    request: crate::AgentOperationRequest,
    contract: Contract,
    frame: u32,
    starting_revision: Option<u64>,
    image: Option<String>,
    source: Option<m::SourceLocation>,
    context_id: Option<String>,
    halt: Option<crate::RtosHalt>,
    answered: Option<crate::AgentReplyEvidence>,
    execution: Option<(u64, Vec<m::config::CoreRole>, Option<crate::GroupAction>)>,
    deadline: tokio::time::Instant,
    result: Option<Result<Value>>,
    pub(super) encoding: bool,
}

impl Worker {
    pub(super) fn fail_agent_operation(&mut self, reason: String) {
        if let Some(pending) = self.agent_operation.take() {
            if pending.request.reply.send(Err(reason)).is_err() {
                log::debug!("Agent operation recipient closed during cleanup");
            }
        }
    }

    pub(super) fn spawn_command_job(
        &mut self,
        future: impl std::future::Future<Output = Job> + Send + 'static,
    ) -> AbortHandle {
        self.tasks.spawn(future)
    }

    pub(super) async fn agent_execute(&mut self, mut request: crate::AgentOperationRequest) {
        self.state.prune_agent_contexts();
        let admitted = self.admit_agent(&mut request);
        let (contract, options, roles, frame, image) = match admitted {
            Ok(value) => value,
            Err(reason) => {
                if request.reply.send(Err(reason)).is_err() {
                    log::debug!("Agent admission recipient closed");
                }
                return;
            }
        };
        let client = match self.client() {
            Ok(client) => client,
            Err(reason) => {
                if request.reply.send(Err(reason)).is_err() {
                    log::debug!("Agent admission recipient closed");
                }
                return;
            }
        };
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let group = (contract.family == Family::Group).then(|| {
            if request.arguments["action"] == "pause" {
                crate::GroupAction::Pause
            } else {
                crate::GroupAction::Continue
            }
        });
        let execution = if matches!(
            contract.effect.as_str(),
            "execute" | "halt" | "execute_or_halt"
        ) || contract.family == Family::Run
        {
            let pauses = contract.effect == "halt" || group == Some(crate::GroupAction::Pause);
            let action = if request.name == "run.step" {
                match serde_json::from_value::<a::Step>(request.arguments.clone()) {
                    Ok(step) => match step.kind {
                        a::StepKind::Over => RunAction::StepOver,
                        a::StepKind::Into => RunAction::StepInto,
                        a::StepKind::Out => RunAction::StepOut,
                        a::StepKind::Insn => RunAction::StepInstruction,
                    },
                    Err(error) => {
                        let _ = request.reply.send(Err(error.to_string()));
                        return;
                    }
                }
            } else if request.name == "run.to" {
                let destination = match serde_json::from_value::<a::RunTo>(request.arguments.clone()) {
                    Ok(destination) => destination,
                    Err(error) => {
                        let _ = request.reply.send(Err(error.to_string()));
                        return;
                    }
                };
                RunAction::RunTo { image: destination.image_id.unwrap_or_default(), symbol: destination.location }
            } else if pauses {
                RunAction::Pause
            } else {
                RunAction::Continue
            };
            if !pauses && contract.effect != "none" {
                self.agent_resumed.extend(roles.iter().cloned());
            }
            let ticket = if contract.effect == "none" {
                // A wait observes execution; it must not invalidate a current halt.
                self.state.execution.begin(&roles, &action)
            } else {
                self.begin_execution(&roles, &action)
            };
            Some((ticket, roles, group))
        } else {
            None
        };
        let halt = request
            .role
            .as_ref()
            .and_then(|role| self.rtos_halt(role).ok());
        let context_id = request.context_id.clone();
        let name = request.name.clone();
        let arguments = request.arguments.clone();
        let generation = request.fence.revocation;
        let revocations = self.revocations.clone();
        let family = contract.family;
        if activity_creation(&contract) {
            if let Some(role) = &request.role {
                let watch = self.state.view.live_watches.entry(role.clone()).or_default();
                watch.pending = true;
                watch.capture_pending = contract.effect != "sample_memory";
            }
        }
        if matches!(family, Family::Trace | Family::TraceSnapshot) {
            if let Some(role) = &request.role {
                let context = self.symbol_context(role).ok();
                let capture = self.state.view.history.capture_mut(role);
                capture.context = context;
                if let Some(output) = request.arguments.get("output").and_then(Value::as_str) {
                    capture.begin(output.into());
                }
                capture.reconcile_on_error = contract.mutates();
                self.state.view.history.pending_core = Some(role.clone());
                self.state.view.history.pending = Some(
                    if contract.mutates() {
                        "Configuring capture"
                    } else {
                        "Agent reading history"
                    }
                    .into(),
                );
            }
        }
        if matches!(
            family,
            Family::RtosDetect | Family::RtosTasks | Family::RtosOpen
        ) {
            if let Some(role) = &request.role {
                let state = self.state.view.rtos.entry(role.clone()).or_default();
                state.busy = Some("Agent reading RTOS state".into());
                state.error = None;
                state.revision += 1;
            }
        }
        self.agent_operation = Some(Pending {
            starting_revision: options.expected_state_revision,
            id,
            request,
            contract,
            frame,
            image,
            source: None,
            context_id,
            halt,
            answered: None,
            execution,
            deadline: tokio::time::Instant::now() + Duration::from_secs(35),
            result: None,
            encoding: false,
        });
        self.tasks.spawn(async move {
            // No await between this fence and call_dynamic's initial enqueue.
            // Worker-accepted work must still refuse a grant revoked before its first poll.
            let result = if revocations.borrow().generation != generation {
                Err(operations::error(
                    "cancelled_by_human: Grant revoked before enqueue",
                    Outcome::NotSent,
                ))
            } else {
                client.call_dynamic(&name, arguments, options).await
            };
            let sequence = result.as_ref().map_or(0, |reply| reply.event_sequence);
            let result = match result {
                Ok(reply) => {
                    tokio::task::spawn_blocking(move || operations::decode(reply, family, frame))
                        .await
                        .unwrap_or_else(|error| {
                            Err(operations::error(error.to_string(), Outcome::Unknown))
                        })
                }
                Err(error) => {
                    Err(
                        tokio::task::spawn_blocking(move || operations::bounded_error(error))
                            .await
                            .unwrap_or_else(|error| {
                                operations::error(error.to_string(), Outcome::Unknown)
                            }),
                    )
                }
            };
            Job::AgentResult(id, sequence, Box::new(result))
        });
    }

    fn admit_agent(
        &self,
        request: &mut crate::AgentOperationRequest,
    ) -> std::result::Result<
        (
            Contract,
            CallOptions,
            Vec<m::config::CoreRole>,
            u32,
            Option<String>,
        ),
        String,
    > {
        if request.reply.is_closed() {
            return Err("cancelled_by_human: Tool request closed".into());
        }
        let contract = self
            .state
            .view
            .agent_policy
            .get(&request.name)
            .ok_or("unsupported: Toolkit does not advertise this operation")?
            .as_ref()
            .map_err(Clone::clone)?
            .clone();
        if !contract.offline() && !self.state.view.control.owned_by(&request.conversation) {
            return Err("not_owner: Request a new human grant".into());
        }
        if request.fence != self.state.control_fence()
            || request.fence.revocation != self.revocations.borrow().generation
        {
            return Err("context_changed: Read current status before retrying".into());
        }
        if self.agent_operation.is_some() || self.agent_takeover.is_some() {
            return Err("busy: Another agent operation is still settling".into());
        }
        if self.state.view.busy.is_some() || self.launch_pending {
            return Err("busy: Wait for the current debug action".into());
        }
        let arguments = request
            .arguments
            .as_object_mut()
            .ok_or("Arguments must be an object")?;
        if contract.wait {
            if arguments.get("wait").and_then(Value::as_bool) == Some(true) {
                return Err("Use wait:false; observe status or use a bounded wait command".into());
            }
            arguments.insert("wait".into(), json!(false));
        }
        if contract.frame {
            arguments.entry("frame").or_insert(json!(0));
        }
        if contract.family == Family::RtosTasks {
            arguments.insert("limit".into(), json!(256));
        }
        let frame = arguments
            .get(if contract.family == Family::Frame {
                "level"
            } else {
                "frame"
            })
            .map(|value| {
                value
                    .as_u64()
                    .filter(|frame| *frame <= 127)
                    .ok_or("Frame must be 0..127")
            })
            .transpose()?
            .unwrap_or(0) as u32;
        let image = arguments
            .get("image_id")
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 64)
                    .map(str::to_string)
                    .ok_or("Invalid image_id")
            })
            .transpose()?;
        if contract.batch {
            let batch = arguments
                .get("event_interval_ms")
                .and_then(Value::as_u64)
                .unwrap_or(50);
            arguments.insert("event_interval_ms".into(), json!(batch.max(50)));
        }
        if contract.family == Family::Marker {
            if self.state.view.recording_directory.is_none() {
                return Err(
                    "Recording is not enabled for this session; it must be chosen at attach".into(),
                );
            }
            arguments.insert(
                "author".into(),
                json!(format!("agent:{}", request.conversation)),
            );
        }
        if matches!(
            contract.effect.as_str(),
            "sample_memory" | "sample_pc" | "configure_trace"
        ) && self
            .state
            .view
            .agent_resources
            .values()
            .filter(|resource| resource.active())
            .count()
            >= 64
        {
            return Err("Resource ledger is full; stop an existing activity first".into());
        }
        let mut options = CallOptions {
            timeout_ms: Some(10_000),
            ..Default::default()
        };
        let mut roles = Vec::new();
        if contract.offline() {
            if request.role.is_some() || request.context_id.is_some() {
                return Err("Engine queries are roleless; omit core_role and context_id".into());
            }
            return Ok((contract, options, roles, frame, image));
        }
        self.can_read()?;
        if self.state.view.recorded_mode {
            return Err("Leave recorded mode before live debugging".into());
        }
        let connection = self
            .state
            .model
            .connection()
            .ok_or("Attach using BKPT views first")?;
        if !connection.synchronized() {
            return Err("Refresh session status before another command".into());
        }
        if contract.scope == "core" {
            let role = request
                .role
                .as_ref()
                .ok_or("Choose core_role from status")?;
            let core = connection.cores().get(role).ok_or("Core is disconnected")?;
            self.can_read_core(role)?;
            self.state.require_operation(role, &request.name)?;
            if contract.requires_halt && core.state != m::RunState::Halted
                && !self.state.view.runs_without_halt(&core.endpoint, &request.name)
            {
                return Err("requires_halt: Pause this core first".into());
            }
            if contract.family == Family::FaultConfiguration
                && self.state.view.faults.get(role).is_some_and(|fault| fault.pending.is_some())
            {
                return Err("Wait for this core's current fault request".into());
            }
            if contract.family == Family::Run && contract.mutates() {
                let action = if contract.effect == "halt" { RunAction::Pause } else { RunAction::Continue };
                self.state.execution_availability_for(role, &action, &request.name).require()?;
            }
            if matches!(contract.family, Family::Trace | Family::TraceSnapshot) {
                let history = &self.state.view.history;
                let capture = history.captures.get(role);
                if history.pending.is_some() || capture.is_some_and(|capture| capture.configuration_pending) {
                    return Err("busy: Wait for the current instruction-history action".into());
                }
                if contract.effect == "configure_trace" && capture.is_some_and(|capture| capture.cleanup_uncertain) {
                    return Err("Instruction history cleanup is uncertain; disarm and reconcile it before configuring another capture".into());
                }
                if let Some(output) = arguments.get("output") {
                    if capture.and_then(|capture| capture.status.as_ref()).is_some_and(|status| status.owned) {
                        return Err("Stop instruction history before starting a replacement capture".into());
                    }
                    let output = output.as_str().filter(|output| !output.is_empty() && output.len() <= 4096
                        && !output.chars().any(char::is_control)).ok_or("Invalid capture output path")?;
                    if !std::path::Path::new(output).is_absolute() {
                        return Err("Instruction capture output must be an absolute path".into());
                    }
                }
            }
            if self
                .state
                .view
                .live_watches
                .get(role)
                .is_some_and(|watch| watch.capture_pending || (activity_creation(&contract) && watch.pending))
            {
                return Err("busy: Wait for this core's capture update".into());
            }
            if matches!(
                contract.effect.as_str(),
                "sample_memory" | "sample_pc" | "configure_trace"
            ) && self
                .state
                .view
                .live_watches
                .get(role)
                .is_some_and(|watch| watch.cleanup_uncertain)
            {
                return Err("Capture cleanup is uncertain; inspect its status or end the session before starting another capture".into());
            }
            if contract.family == Family::Activity {
                if let Some(watch) = self.state.view.live_watches.get(role) {
                    let owners: Vec<_> = match contract.effect.as_str() {
                        "sample_memory" => watch.activity.iter().collect(),
                        "sample_pc" | "configure_trace" => watch.profile.iter().chain(watch.hardware.iter()).collect(),
                        _ => vec![],
                    };
                    if let Some(owner) = owners.into_iter().find(|owner| owner.cleanup_error.is_some()
                        || !matches!(owner.state.as_str(), "stopped" | "completed" | "failed")) {
                        return Err(format!("capture_conflict: Explicitly activity.stop {} before starting a replacement capture", owner.activity_id));
                    }
                }
            }
            if image
                .as_ref()
                .is_some_and(|image| !core.artifacts.contains_key(&image.as_str().into()))
            {
                return Err("Unknown image_id for this core".into());
            }
            if contract.family == Family::Breakpoint
                && !arguments.contains_key("number")
                && image.is_none()
            {
                return Err("Breakpoint creation requires an explicit image_id".into());
            }
            if let Some(context) = &request.context_id {
                if (contract.mutates() && contract.family != Family::Frame)
                    || !matches!(contract.family, Family::Read | Family::Frame)
                {
                    return Err("Saved contexts support read-only inspection".into());
                }
                let saved = self
                    .state
                    .view
                    .agent_contexts
                    .get(context)
                    .is_some_and(|saved| {
                        &saved.role == role && saved.halt.current(Some(connection), role)
                    })
                    || self
                        .state
                        .view
                        .rtos
                        .get(role)
                        .and_then(|state| state.saved.as_ref())
                        .is_some_and(|saved| {
                            &saved.context_id == context
                                && saved.halt.current(Some(connection), role)
                        });
                if !saved {
                    return Err(
                        "context_changed: Saved context is no longer bound to this core and halt"
                            .into(),
                    );
                }
            }
            if matches!(contract.family, Family::ContextOpen | Family::RtosOpen)
                && self.state.view.agent_contexts.len() >= 64
            {
                return Err("Close an existing saved context before opening another".into());
            }
            if matches!(
                contract.family,
                Family::RtosDetect | Family::RtosTasks | Family::RtosOpen
            ) && self
                .state
                .view
                .rtos
                .get(role)
                .is_some_and(|state| state.busy.is_some())
            {
                return Err("busy: Wait for the current RTOS operation".into());
            }
            options = self.scoped(role)?;
            options.timeout_ms = Some(10_000);
            if let Some(scope) = &mut options.scope {
                scope.context_id = request.context_id.clone();
            }
            if contract.family == Family::ContextClose || self.state.view.runs_without_halt(&core.endpoint, &request.name) {
                options.expected_state_revision = None;
            }
            roles.push(role.clone());
        } else if contract.scope == "target" {
            if let Some(feature) = self
                .state
                .view
                .target_capabilities
                .as_ref()
                .into_iter()
                .flat_map(|report| report.target.values())
                .find(|feature| {
                    feature.state == p::capabilities::Support::Unsupported
                        && feature.operations.contains(&request.name)
                })
            {
                return Err(format!(
                    "{}: {} ({})",
                    request.name, feature.reason, feature.code
                ));
            }
            if request.role.is_some() || request.context_id.is_some() {
                return Err("Target operations are roleless; omit core_role and context_id".into());
            }
            if contract.family == Family::Group {
                let action = match arguments.get("action").and_then(Value::as_str) {
                    Some("pause") => crate::GroupAction::Pause,
                    Some("continue") => crate::GroupAction::Continue,
                    _ => return Err("Group action must be pause or continue".into()),
                };
                let endpoints = arguments
                    .get("core_ids")
                    .filter(|value| !value.is_null())
                    .map(|value| {
                        value
                            .as_array()
                            .ok_or("core_ids must be an array")
                            .and_then(|values| {
                                values
                                    .iter()
                                    .map(|value| value.as_str().ok_or("Invalid core_id"))
                                    .collect::<std::result::Result<Vec<_>, _>>()
                            })
                    })
                    .transpose()?;
                for (role, core) in connection.cores() {
                    if endpoints
                        .as_ref()
                        .is_none_or(|endpoints| endpoints.contains(&core.endpoint.as_str()))
                    {
                        self.can_read_core(role)?;
                        self.state.require_operation(role, &request.name)?;
                        if !self
                            .state
                            .execution_availability(role, &action.run())
                            .enabled
                        {
                            if endpoints.is_some() {
                                return Err(
                                    "A requested core is not available for this group action"
                                        .into(),
                                );
                            }
                            continue;
                        }
                        roles.push(role.clone());
                    }
                }
                if roles.is_empty()
                    || endpoints
                        .as_ref()
                        .is_some_and(|endpoints| endpoints.len() != roles.len())
                {
                    return Err("Group must name distinct connected core IDs from status".into());
                }
                arguments.insert(
                    "core_ids".into(),
                    json!(
                        roles
                            .iter()
                            .filter_map(|role| connection
                                .cores()
                                .get(role)
                                .map(|core| core.endpoint.clone()))
                            .collect::<Vec<_>>()
                    ),
                );
                if !matches!(
                    arguments.get("action").and_then(Value::as_str),
                    Some("pause" | "continue")
                ) {
                    return Err("Group action must be pause or continue".into());
                }
            }
        } else {
            return Err("unsupported_contract: Unknown shared scope".into());
        }
        Ok((contract, options, roles, frame, image))
    }

    pub(super) fn finish_agent_result(&mut self, id: u64, result: Result<Decoded>) {
        if self
            .agent_operation
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(mut pending) = self.agent_operation.take() else {
            return;
        };
        let result = result.and_then(|decoded| self.reduce_agent(&mut pending, decoded));
        if activity_creation(&pending.contract) {
            if let Err(error) = &result {
                self.fail_agent_activity_start(pending.request.role.as_ref(), &pending.request.conversation, &pending.request.arguments, error,
                    pending.contract.effect != "sample_memory");
            }
            if let Some(watch) = pending.request.role.as_ref().and_then(|role| self.state.view.live_watches.get_mut(role)) {
                watch.pending = false;
                watch.capture_pending = false;
            }
        }
        if let Err(error) = &result {
            if let Some(role) = pending.request.role.as_ref().filter(|_| {
                pending.contract.family == Family::FaultConfiguration
                    && self.state.model.connection().is_some_and(|c| {
                        pending.request.fence.session.as_deref() == Some(c.session_id())
                            && pending.request.fence.incarnation == Some(c.incarnation())
                    })
            }) {
                let state = self.state.view.faults.entry(role.clone()).or_default();
                if error.outcome != Outcome::NotSent {
                    state.catches_initialized = true;
                    state.configuration = None;
                }
                state.error = Some(error.message.clone());
            }
            if matches!(
                pending.contract.family,
                Family::Trace | Family::TraceSnapshot
            ) {
                if error.outcome == Outcome::NotSent {
                    self.state.view.history.pending = None;
                    if let Some(role) = self.state.view.history.pending_core.take() {
                        self.state.view.history.capture_mut(&role).reconcile_on_error = false;
                    }
                } else {
                    self.finish_history(self.state.view.history.generation, Err(error.clone()));
                }
            }
            if pending.contract.family == Family::Activity
                && pending.contract.effect == "stop_acquisition"
            {
                self.fail_agent_activity_stop(&pending.request.arguments, error);
            }
            if let Some((ticket, roles, group)) = &pending.execution {
                if error.outcome == Outcome::NotSent || pending.contract.effect == "none" {
                    for role in roles {
                        let _ = self.state.execution.end(role, *ticket);
                    }
                } else if let Some(action) = group {
                    self.finish_group(*ticket, roles.clone(), *action, Err(error.clone()));
                } else {
                    for role in roles {
                        self.finish_run(*ticket, role.clone(), pending.starting_revision, Err(error.clone()));
                    }
                }
            } else if pending.contract.mutates()
                && pending.contract.family != Family::ContextClose
                && (error.outcome == Outcome::Unknown || error.code == "cleanup_incomplete")
            {
                for role in pending.request.role.iter() {
                    self.execution_error(role, error.to_string(), true);
                }
            }
            if matches!(
                pending.contract.family,
                Family::RtosDetect | Family::RtosTasks | Family::RtosOpen
            ) {
                if let Some(role) = &pending.request.role {
                    let state = self.state.view.rtos.entry(role.clone()).or_default();
                    state.busy = None;
                    state.error = Some(error.to_string());
                    state.retryable = true;
                    state.revision += 1;
                }
            }
        }
        pending.result = Some(result);
        self.agent_operation = Some(pending);
        self.pump_agent_operation();
    }

    fn reduce_agent(&mut self, pending: &mut Pending, decoded: Decoded) -> Result<Value> {
        let Decoded {
            mut reply,
            data,
            source,
            inspection,
        } = decoded;
        if !pending.contract.offline() {
            let connection = self.state.model.connection().ok_or_else(|| {
                operations::error("Session ended before delivery", Outcome::Unknown)
            })?;
            // Recorder replies are correlated by the existing connection but
            // omit core-session metadata. Still reject an explicit foreign ID.
            let session_matches = match reply.session_id.as_deref() {
                Some(session) => session == connection.session_id(),
                None => pending.contract.family == Family::Marker,
            };
            if !session_matches
                || pending.request.fence.session.as_deref() != Some(connection.session_id())
                || pending.request.fence.incarnation != Some(connection.incarnation())
            {
                return Err(operations::error(
                    "Reply belongs to another session",
                    Outcome::Unknown,
                ));
            }
            if let Some(role) = &pending.request.role {
                let core = connection
                    .cores()
                    .get(role)
                    .ok_or_else(|| operations::error("Core disconnected", Outcome::Unknown))?;
                if pending
                    .request
                    .fence
                    .cores
                    .iter()
                    .find(|asked| &asked.role == role)
                    .is_none_or(|asked| {
                        asked.source_revision != core.source_revision
                            || asked.artifacts != core.artifacts
                    })
                {
                    return Err(operations::error(
                        "Source images changed before delivery",
                        Outcome::Unknown,
                    ));
                }
                if !reply.scope.as_ref().is_some_and(|scope| {
                    scope.core_id == core.endpoint && scope.context_id == pending.request.context_id
                }) {
                    return Err(operations::error(
                        "Reply belongs to another core or saved context",
                        Outcome::Unknown,
                    ));
                }
                if !pending.contract.mutates()
                    && pending.contract.requires_halt
                    && !self.state.view.runs_without_halt(&core.endpoint, &pending.request.name)
                    && (reply.stop_id != Some(core.stop_id)
                        || reply.state_revision != Some(core.state_revision)
                        || pending
                            .halt
                            .as_ref()
                            .is_none_or(|halt| !halt.current(Some(connection), role)))
                {
                    return Err(operations::error(
                        "context_changed: Core moved before delivery",
                        Outcome::Rejected,
                    ));
                }
                if matches!(
                    pending.contract.family,
                    Family::RtosOpen | Family::ContextOpen
                ) && (reply.stop_id != Some(core.stop_id)
                    || pending
                        .halt
                        .as_ref()
                        .is_none_or(|halt| !halt.current(Some(connection), role)))
                {
                    return Err(operations::error(
                        "Context opened at an earlier halt",
                        Outcome::Unknown,
                    ));
                }
                if pending.contract.frame && pending.frame != 0 && inspection.is_none() {
                    return Err(operations::error(
                        "Toolkit omitted the effective inspection frame",
                        Outcome::Rejected,
                    ));
                }
                if let Some(inspection) = inspection {
                    if inspection.frame != pending.frame
                        || inspection.source_revision != core.source_revision
                    {
                        return Err(operations::error(
                            "Inspection frame or source identity changed",
                            Outcome::Rejected,
                        ));
                    }
                }
            }
        }
        pending.source = source;
        pending.answered = Some(crate::AgentReplyEvidence {
            receive_order: reply.order,
            event_watermark: reply.event_sequence,
            state_revision: reply.state_revision,
            stop_id: reply.stop_id,
        });
        let reduced = std::mem::replace(&mut reply.result, Reduced::Read);
        let role = pending.request.role.clone();
        match reduced {
            Reduced::Run(result) => {
                if let Some((ticket, roles, _)) = &pending.execution {
                    if let Some(role) = roles.first() {
                        self.finish_run(
                            *ticket,
                            role.clone(),
                            pending.starting_revision,
                            Ok(operations::map_reply(reply, result)),
                        );
                    }
                }
            }
            Reduced::Group(result) => {
                if let Some((ticket, roles, Some(action))) = &pending.execution {
                    self.finish_group(
                        *ticket,
                        roles.clone(),
                        *action,
                        Ok(operations::map_reply(reply, result)),
                    );
                }
            }
            Reduced::Detect(result) => {
                if let Some(role) = role {
                    let core = pending
                        .request
                        .fence
                        .cores
                        .iter()
                        .find(|core| core.role == role)
                        .ok_or_else(|| {
                            operations::error("Missing core identity", Outcome::Unknown)
                        })?;
                    self.finish_rtos(
                        role,
                        rtos::RtosJob::Detect {
                            session_id: pending.request.fence.session.clone().unwrap_or_default(),
                            source_revision: core.source_revision,
                            result: Ok(operations::map_reply(reply, result)),
                        },
                    );
                }
            }
            Reduced::Tasks(result) => {
                if let (Some(role), Some(halt)) = (role, pending.halt.clone()) {
                    self.finish_rtos(
                        role,
                        rtos::RtosJob::Tasks {
                            halt,
                            stack_usage: pending.request.arguments["stack_usage"]
                                .as_bool()
                                .unwrap_or(false),
                            result: Ok(Box::new(operations::map_reply(reply, result))),
                        },
                    );
                }
            }
            Reduced::Task(result) => {
                if let (Some(role), Some(halt)) = (role, pending.halt.clone()) {
                    validate_context_id(&result.context_id)?;
                    self.remember_agent_context(
                        pending,
                        &role,
                        &halt,
                        &result.context_id,
                        result.label.clone(),
                    );
                    pending.context_id = Some(result.context_id.clone());
                    // Agent inspection must not replace the engineer's selected task.
                    // Both contexts remain usable at this halt; Follow selects the ledger entry.
                    let previous = self
                        .state
                        .view
                        .rtos
                        .get_mut(&role)
                        .map(|state| (state.saved.take(), state.open_outcome.take()));
                    self.finish_rtos(
                        role.clone(),
                        rtos::RtosJob::Open {
                            halt,
                            ticket: pending.id,
                            result: Ok(Box::new(operations::map_reply(reply, result))),
                        },
                    );
                    if let Some((saved, outcome)) = previous {
                        let state = self.state.view.rtos.entry(role).or_default();
                        state.saved = saved;
                        state.open_outcome = outcome;
                    }
                }
            }
            Reduced::Context(result) => {
                if let (Some(role), Some(halt)) = (role, pending.halt.clone()) {
                    validate_context_id(&result.context_id)?;
                    self.remember_agent_context(
                        pending,
                        &role,
                        &halt,
                        &result.context_id,
                        result.label,
                    );
                    pending.context_id = Some(result.context_id);
                }
            }
            Reduced::Closed(result) => {
                if let Some(role) = role {
                    let expected = pending.request.arguments["context_id"].as_str();
                    if expected != Some(result.context_id.as_str()) {
                        return Err(operations::error(
                            "Context close replied for another ID",
                            Outcome::Unknown,
                        ));
                    }
                    if self
                        .state
                        .view
                        .agent_contexts
                        .get(&result.context_id)
                        .is_some_and(|context| context.role == role)
                    {
                        self.state.view.agent_contexts.remove(&result.context_id);
                    }
                    if let Some(state) = self.state.view.rtos.get_mut(&role) {
                        if state
                            .saved
                            .as_ref()
                            .is_some_and(|saved| saved.context_id == result.context_id)
                        {
                            state.saved = None;
                            state.revision += 1;
                        }
                    }
                }
            }
            Reduced::Breakpoint(result) => {
                if let Some(role) = role {
                    let number = pending
                        .request
                        .arguments
                        .get("number")
                        .and_then(Value::as_str);
                    if number.is_some_and(|number| result.breakpoint.number != number) {
                        return Err(operations::error(
                            "Breakpoint edit replied for another handle",
                            Outcome::Unknown,
                        ));
                    }
                    let context = pending
                        .image
                        .as_ref()
                        .and_then(|image| {
                            self.state.model.connection().and_then(|connection| {
                                crate::SourceContext::capture(connection, &role, image)
                            })
                        })
                        .or_else(|| {
                            number.and_then(|number| {
                                self.state
                                    .view
                                    .source_breakpoints
                                    .get(&role)
                                    .and_then(|points| points.bindings.get(number))
                                    .map(|binding| binding.context.clone())
                            })
                        });
                    let busy = self.state.view.busy.take();
                    self.finish_breakpoint_add(
                        role,
                        context,
                        Ok(operations::map_reply(reply, result)),
                    );
                    self.state.view.busy = busy;
                }
            }
            Reduced::FaultConfiguration(config) => {
                let core = pending.request.fence.cores.iter().find(|core| {
                    Some(&core.role) == role.as_ref() && reply.stop_id == Some(core.stop_id)
                        && reply.state_revision == Some(core.state_revision)
                }).ok_or_else(|| operations::error("Fault settings were returned for another halt", Outcome::Unknown))?;
                let state = self.state.view.faults.entry(core.role.clone()).or_default();
                state.configuration = Some(std::sync::Arc::new(config));
                state.error = None;
            }
            Reduced::Resource => {
                if let Some(role) = role {
                    self.state.view.resources.remove(&role);
                    let busy = self.state.view.busy.take();
                    self.finish_breakpoint_mutation(role, Ok(reply.event_sequence));
                    self.state.view.busy = busy;
                }
            }
            Reduced::Frame(frame) => {
                if let Some(role) = role {
                    if frame.level != pending.frame {
                        return Err(operations::error(
                            "Frame selection returned another level",
                            Outcome::Unknown,
                        ));
                    }
                    let effects = self.state.model.invalidate_reads(
                        Some(&role),
                        "Agent changed the inspection frame; read again",
                    );
                    self.effects(effects);
                    self.state.view.completed_actions =
                        self.state.view.completed_actions.saturating_add(1);
                }
            }
            Reduced::Write => {
                if let Some(role) = role {
                    let effects = self.state.model.invalidate_reads(
                        Some(&role),
                        "Agent changed the value or inspection frame; read again",
                    );
                    self.effects(effects);
                    self.state.view.completed_actions =
                        self.state.view.completed_actions.saturating_add(1);
                }
            }
            Reduced::Resources(resources) => {
                if let Some(role) = role {
                    let context = self
                        .symbol_context(&role)
                        .map_err(|error| operations::error(error, Outcome::Unknown))?;
                    let request = crate::ResourceSnapshot {
                        context,
                        state_revision: reply.state_revision.unwrap_or(0),
                        breakpoint_revision: self
                            .state
                            .view
                            .breakpoint_revisions
                            .get(&role)
                            .copied()
                            .unwrap_or(0),
                        pending: false,
                        resources: None,
                        error: None,
                    };
                    self.finish_resources(request, Ok(operations::map_reply(reply, resources)));
                }
            }
            Reduced::Activity(status) => {
                let created = matches!(
                    pending.contract.effect.as_str(),
                    "sample_memory" | "sample_pc" | "configure_trace"
                );
                if let Some(expected) = pending
                    .request
                    .arguments
                    .get("activity_id")
                    .and_then(Value::as_str)
                {
                    if expected != status.activity_id {
                        return Err(operations::error(
                            "Reply names another activity",
                            Outcome::Unknown,
                        ));
                    }
                }
                self.finish_agent_activity(
                    status,
                    reply.order,
                    role.as_ref(),
                    &pending.request.conversation,
                    created,
                    &pending.request.arguments,
                )?;
            }
            Reduced::Activities(list) => {
                for status in list.activities {
                    self.finish_agent_activity(
                        status,
                        reply.order,
                        None,
                        &pending.request.conversation,
                        false,
                        &json!({}),
                    )?;
                }
            }
            Reduced::ActivityRead(result) => {
                if pending.request.arguments["activity_id"].as_str()
                    != Some(result.activity_id.as_str())
                {
                    return Err(operations::error(
                        "Read returned another activity",
                        Outcome::Unknown,
                    ));
                }
                self.finish_agent_activity(
                    result,
                    reply.order,
                    None,
                    &pending.request.conversation,
                    false,
                    &json!({}),
                )?;
            }
            Reduced::Trace(status) => {
                if let Some(role) = role {
                    let context = self.symbol_context(&role)
                        .map_err(|error| operations::error(error, Outcome::Unknown))?;
                    self.state.view.history.capture_mut(&role).context = Some(context);
                    self.remember_agent_resource(
                        &format!("etm:{}", role.0),
                        &role,
                        "instruction_history",
                        if status.native.cleanup_pending {
                            "cleanup_pending"
                        } else if status.owned {
                            "running"
                        } else {
                            "disarmed"
                        },
                        &pending.request.conversation,
                        pending.contract.effect == "configure_trace",
                    )?;
                    let sequence = reply.event_sequence;
                    self.finish_history(
                        self.state.view.history.generation,
                        Ok((
                            sequence,
                            history::HistoryReply::Status(
                                operations::map_reply(reply, status),
                                None,
                            ),
                        )),
                    );
                }
            }
            Reduced::TraceSnapshot(snapshot) => {
                if let Some(role) = role {
                    let context = self.symbol_context(&role)
                        .map_err(|error| operations::error(error, Outcome::Unknown))?;
                    self.state.view.history.capture_mut(&role).context = Some(context);
                    let sequence = reply.event_sequence;
                    self.finish_history(
                        self.state.view.history.generation,
                        Ok((
                            sequence,
                            history::HistoryReply::Snapshot(operations::map_reply(reply, snapshot)),
                        )),
                    );
                }
            }
            Reduced::Marker(marked) => {
                if marked.marker.author != format!("agent:{}", pending.request.conversation) {
                    return Err(operations::error(
                        "Marker author did not match this conversation",
                        Outcome::Unknown,
                    ));
                }
            }
            Reduced::Read => {}
        }
        Ok(data)
    }

    fn remember_agent_context(
        &mut self,
        pending: &Pending,
        role: &m::config::CoreRole,
        halt: &crate::RtosHalt,
        id: &str,
        label: Option<String>,
    ) {
        if halt.current(self.state.model.connection(), role) {
            self.state.view.agent_contexts.insert(
                id.into(),
                crate::AgentContext {
                    conversation: pending.request.conversation.clone(),
                    role: role.clone(),
                    context_id: id.into(),
                    halt: halt.clone(),
                    label: label.map(|label| label.chars().take(256).collect()),
                },
            );
        }
    }

    pub(super) fn pump_agent_operation(&mut self) {
        let Some(pending) = &self.agent_operation else {
            return;
        };
        if pending.request.reply.is_closed()
            && self
                .state
                .view
                .control
                .owned_by(&pending.request.conversation)
        {
            self.defer_agent_takeover(Command::ReleaseAgent(None));
        }
        let Some(pending) = &mut self.agent_operation else {
            return;
        };
        if pending.encoding {
            return;
        }
        let expired = tokio::time::Instant::now() >= pending.deadline;
        let executing = pending.execution.as_ref().is_some_and(|(_, roles, _)| {
            roles
                .iter()
                .any(|role| self.state.execution.pending(role).is_some())
        });
        if !expired && (pending.result.is_none() || executing) {
            return;
        }
        // Do not forget an admitted operation on the reporting deadline: a late
        // resource-creation reply still belongs to this session and must reconcile.
        if pending.result.is_none() {
            self.state.view.control.reason =
                Some("Agent command is still draining; awaiting its confirmed outcome".into());
            return;
        }
        let mut result = pending.result.take().unwrap_or_else(|| {
            Err(operations::error(
                "Operation did not settle",
                Outcome::Unknown,
            ))
        });
        if executing {
            result = Err(operations::error(
                "pending: Execution still awaits its observed state; inspect status before another command",
                Outcome::Unknown,
            ));
        }
        if result.is_ok()
            && pending
                .request
                .role
                .as_ref()
                .is_some_and(|role| self.state.execution.needs_refresh.contains(role))
        {
            result = Err(operations::error(
                "needs_refresh: The operation's outcome is not confirmed; refresh before retrying",
                Outcome::Unknown,
            ));
        }
        let cancelled = (!pending.contract.offline()
            && !self
                .state
                .view
                .control
                .owned_by(&pending.request.conversation))
            || pending.request.fence.revocation != self.revocations.borrow().generation;
        let fence = &pending.request.fence;
        let requested_core = pending.request.role.as_ref()
            .and_then(|role| fence.cores.iter().find(|core| &core.role == role));
        let current_core = self.state.model.connection()
            .filter(|connection| fence.session.as_deref() == Some(connection.session_id())
                && fence.incarnation == Some(connection.incarnation()))
            .and_then(|connection| connection.cores().get(&requested_core?.role));
        let current_image = current_core.filter(|current| requested_core.is_some_and(|requested|
            current.source_revision == requested.source_revision && current.artifacts == requested.artifacts
        ));
        // A later halt can settle the command's execution watermark without witnessing
        // the particular stop named by its reply.
        let confirmed = pending.answered.filter(|reply| result.is_ok() && !cancelled
            && (pending.execution.is_none() || current_image.is_some_and(|core|
                reply.state_revision == Some(core.state_revision) && reply.stop_id == Some(core.stop_id)
            )));
        let source = confirmed.and_then(|reply| pending.source.clone().or_else(|| {
            (pending.frame == 0
                && pending.context_id.is_none()
                && current_image.is_some_and(|core| {
                    reply.state_revision == Some(core.state_revision) && reply.stop_id == Some(core.stop_id)
                }))
            .then(|| {
                pending
                    .request
                    .role
                    .as_ref()
                    .and_then(|role| self.state.view.locations.get(role).cloned())
            })
            .flatten()
        }));
        let observation = crate::AgentObservation {
            id: pending.id,
            conversation: pending.request.conversation.clone(),
            operation: pending.request.name.clone(),
            arguments: pending.request.arguments.clone(),
            epoch: pending.request.fence.epoch,
            session: if pending.contract.offline() {
                None
            } else {
                fence.session.clone()
            },
            core: pending.request.role.clone(),
            endpoint: requested_core.map(|core| core.endpoint.clone()),
            context_id: pending.context_id.clone(),
            engine_reply: pending.answered,
            stop_id: confirmed.and_then(|reply| reply.stop_id),
            state_revision: confirmed.and_then(|reply| reply.state_revision),
            source_revision: confirmed.filter(|reply| reply.state_revision.is_some() || reply.stop_id.is_some())
                .and(current_image).map(|core| core.source_revision),
            image_id: pending.image.clone(),
            frame: pending.frame,
            source,
            outcome: if cancelled {
                "cancelled_by_human"
            } else if result.is_ok() {
                "completed"
            } else {
                "failed"
            }
            .into(),
            data: result.unwrap_or_else(|error| {
                json!({"error":format!("{error} ({:?} outcome)", error.outcome),
                "code":error.code,"outcome":format!("{:?}",error.outcome),
                "details":error.remote.and_then(|remote| remote.details)})
            }),
            encoded: Default::default(),
        };
        pending.encoding = true;
        let id = pending.id;
        self.tasks.spawn(async move {
            let result = tokio::task::spawn_blocking(move || operations::encode(observation))
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
            Job::AgentObservation(id, result)
        });
    }

    pub(super) fn finish_agent_observation(
        &mut self,
        id: u64,
        result: std::result::Result<crate::AgentObservation, String>,
    ) {
        if self
            .agent_operation
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.agent_operation.take() else {
            return;
        };
        if let Ok(observation) = &result {
            self.state
                .view
                .agent_observations
                .push_back(std::sync::Arc::new(observation.clone()));
            while self.state.view.agent_observations.len() > 64 {
                self.state.view.agent_observations.pop_front();
            }
        }
        self.publish();
        if pending.request.reply.send(result).is_err() {
            log::debug!("Agent observation recipient closed");
        }
    }
}

fn activity_creation(contract: &Contract) -> bool {
    contract.family == Family::Activity
        && matches!(contract.effect.as_str(), "sample_memory" | "sample_pc" | "configure_trace")
}

fn validate_context_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 256 {
        Err(operations::error(
            "Invalid saved context identity",
            Outcome::Unknown,
        ))
    } else {
        Ok(())
    }
}
