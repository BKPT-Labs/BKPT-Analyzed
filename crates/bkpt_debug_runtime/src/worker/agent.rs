// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
pub(super) struct Takeover {
    pub(super) after: Option<Command>,
    pub(super) deadline: tokio::time::Instant,
    pause_roles: std::collections::BTreeSet<m::config::CoreRole>,
}

impl Takeover {
    fn request_pauses(&mut self, roles: impl IntoIterator<Item = m::config::CoreRole>) {
        self.pause_roles.extend(roles);
        self.deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    }
}

impl Worker {
    // Saved view sampling remains an observer while the agent drives execution.
    // Do not treat every watch edit as read-only: the same command can otherwise
    // replace an agent acquisition, program hardware, or read peripheral registers.
    pub(super) fn observer_watch_update(&self, command: &Command) -> bool {
        let Command::SetSymbolWatches { role, watches } = command else { return false; };
        if !matches!(self.state.view.control.driver, crate::DebugActor::Agent(_))
            || self.state.view.control.phase != crate::HandoffPhase::Ready {
            return false;
        }
        let polling = |watch: &crate::SymbolWatch|
            watch.source == crate::WatchSource::Poll && watch.peripheral.is_none();
        if !watches.iter().all(polling)
            || self.state.view.trace_channels.get(role).is_some_and(|channels| channels.enabled()) {
            return false;
        }
        if self.state.view.live_watches.get(role).is_some_and(|previous|
            previous.capture_pending || previous.cleanup_uncertain || previous.channels.enabled()
                || previous.hardware.is_some() || previous.profile.is_some()
                || previous.rows.iter().any(|row| !polling(&row.intent))) {
            return false;
        }
        !self.state.view.agent_resources.values().any(|resource|
            &resource.role == role && resource.kind == "live_memory" && resource.created_by.is_some()
                && self.state.model.connection().is_some_and(|connection| resource.session == connection.session_id())
                && !matches!(resource.state.as_str(), "stopped" | "completed" | "failed"))
    }

    pub(super) async fn agent_attach(&mut self, request: crate::agent::AgentAttach) {
        let admitted = (|| {
            if request.reply.is_closed() { return Err("cancelled_by_human: Attach request closed".to_string()); }
            if request.conversation.is_empty() || request.conversation.len() > 256 { return Err("Invalid conversation identity".into()); }
            if self.state.model.connection().is_some() || self.state.view.phase != Phase::Idle
                || self.state.view.busy.is_some() || self.launch_pending || self.agent_opening.is_some() || self.state.view.recorded_mode {
                return Err("busy: Use the existing session or wait until the debugger is idle".into());
            }
            if request.fence != crate::ControlFence::capture(&self.state.snapshot())
                || request.fence.revocation != self.revocations.borrow().generation || request.setup.as_ref() != &self.state.setup {
                return Err("context_changed: Target configuration changed while attach approval was pending".into());
            }
            Ok(())
        })();
        if let Err(reason) = admitted {
            if request.reply.send(Err(reason)).is_err() { log::debug!("Agent attach recipient closed"); }
            return;
        }
        let mode = if request.launch.is_some() { crate::SessionMode::Start } else { crate::SessionMode::AttachHalted };
        let mut setup = request.launch.clone().unwrap_or_else(|| request.setup.as_ref().clone());
        if let Some(record) = request.record { setup.record_sessions = record; }
        self.state.view.control.establish_by(crate::DebugActor::Agent(request.conversation.clone()), request.allowed_by);
        self.agent_opening = Some(request);
        if let Err(reason) = self.open(setup, mode).await {
            if self.state.model.connection().is_none() && !self.launch_pending {
                self.state.view.control.clear();
            }
            if let Some(request) = self.agent_opening.take() {
                if request.reply.send(Err(reason)).is_err() { log::debug!("Agent attach recipient closed"); }
            }
        }
        self.publish();
    }

    pub(super) fn pump_agent_opening(&mut self) {
        if self.agent_opening.is_none() || self.launch_pending || self.state.view.busy.is_some() { return; }
        let request = self.agent_opening.take().expect("checked opening request");
        let connected = self.state.model.connection().is_some();
        if !connected { self.state.view.control.clear(); }
        let result = if self.state.view.phase == Phase::Attached && connected {
            Ok(serde_json::json!({"attached":true,"control":self.state.view.control,
                "recording_directory":self.state.view.recording_directory,
                "instruction":if request.launch.is_some() { "Started with the configured launch policies. Read status for each core." }
                    else { "Attached and halted through BKPT views. Read status for core and image identities." }}))
        } else { Err(self.state.view.error.clone().unwrap_or_else(|| "Attach did not establish a live session".into())) };
        self.publish();
        if request.reply.send(result).is_err() { log::debug!("Agent attach completed after its recipient closed"); }
    }

    pub(super) async fn agent_end(&mut self, request: crate::agent::AgentEnd) {
        let admitted = self.state.view.control.can_end(&crate::DebugActor::Agent(request.conversation.clone()))
            .and_then(|()| {
                if request.reply.is_closed() { return Err("cancelled_by_human: End request closed".into()); }
                if request.fence != crate::ControlFence::capture(&self.state.snapshot())
                    || request.fence.revocation != self.revocations.borrow().generation { return Err("stale_grant: Control changed before End".into()); }
                if self.agent_operation.is_some() || self.agent_opening.is_some() { return Err("busy: Wait for the current agent operation to drain before End".into()); }
                Ok(())
            });
        let result = match admitted { Ok(()) => Ok(self.close().await), Err(reason) => Err(reason) };
        self.publish();
        if request.reply.send(result).is_err() { log::debug!("Agent End recipient closed"); }
    }

    pub(super) fn control_command(&mut self, command: crate::ControlCommand) {
        use crate::{ControlCommand, ControlFence, DebugActor, HandoffPhase};
        match command {
            ControlCommand::Request { conversation, reason, fence, reply } => {
                let result = if self.state.view.phase != Phase::Attached || self.state.view.recorded_mode {
                    Err("Attach to a live session before requesting control".into())
                } else if fence != ControlFence::capture(&self.state.snapshot())
                    || fence.revocation != self.revocations.borrow().generation {
                    Err("stale_grant: Debug context changed before the request was admitted".into())
                } else {
                    self.state.view.control.request(conversation, reason, fence)
                };
                self.publish();
                if let Err(undelivered) = reply.send(result) {
                    if let Ok(request) = undelivered { self.state.view.control.deny(request.id); }
                }
            }
            ControlCommand::Grant { id, by, reply } => {
                if self.state.view.control.granted_request == Some(id)
                    && matches!(self.state.view.control.driver, DebugActor::Agent(_))
                    && self.state.view.control.revocation == self.revocations.borrow().generation {
                    if reply.send(Ok(())).is_err() { log::debug!("Duplicate grant recipient closed"); }
                    return;
                }
                let current = ControlFence::capture(&self.state.snapshot());
                let cleanup_only = self.state.view.control.pending.as_ref().is_some_and(|request| request.id == id && request.cleanup_only);
                let result = if current.revocation != self.revocations.borrow().generation
                    || self.agent_operation.is_some() || self.agent_opening.is_some()
                    || self.state.view.busy.is_some()
                    || (!cleanup_only && (self.agent_takeover.is_some() || self.state.view.needs_refresh
                        || !self.state.execution.active.is_empty() || !self.state.execution.awaiting.is_empty()
                        || self.state.view.source_breakpoints.values().any(|s| matches!(s.outcome, Some(crate::SourceBreakpointOutcome::Pending(_))))
                        || !self.state.execution.needs_refresh.is_empty())) {
                    Err("busy: Wait for debugger work to settle before granting control".into())
                } else {
                    self.state.view.control.grant_by(id, &current, by).map(|_| ())
                };
                self.publish();
                let granted = result.is_ok();
                if granted { self.state.execution.breakpoint_pauses.clear(); }
                if reply.send(result).is_err() && granted && matches!(self.state.view.control.driver, DebugActor::Agent(_)) {
                    self.state.view.control.revoke(current.revocation, "Grant recipient closed");
                    self.state.view.control.phase = if cleanup_only { HandoffPhase::Blocked } else { HandoffPhase::Ready };
                }
            }
            ControlCommand::Deny(id) => {
                if self.state.view.control.granted_request == Some(id) {
                    self.begin_takeover("Control grant cancelled", true);
                } else { self.state.view.control.deny(id); }
            }
            ControlCommand::Conversation { conversation, available } => {
                if available { self.state.view.control.conversation_opened(&conversation); }
                else {
                    if let Some(request) = &mut self.agent_opening {
                        if request.conversation == conversation { request.available = false; }
                    }
                    if self.state.view.control.driver == DebugActor::Agent(conversation.clone()) {
                        self.begin_takeover("Controlling conversation closed", true);
                    }
                    self.state.view.control.conversation_closed(&conversation);
                }
            }
        }
    }

    pub(super) fn observe_revocation(&mut self) {
        let revocation = self.revocations.borrow_and_update().clone();
        if revocation.generation == self.state.view.control.revocation { return; }
        self.state.view.control.revocation = revocation.generation;
        if revocation.epoch != self.state.view.session_epoch
            || revocation.conversation.as_ref().is_some_and(|conversation|
                self.state.view.control.driver != crate::DebugActor::Agent(conversation.clone())
                    && self.state.view.control.pending.as_ref().is_none_or(|request| &request.conversation != conversation)) {
            return;
        }
        self.begin_takeover(&revocation.reason, revocation.cancel_turn);
        if let Some(takeover) = &mut self.agent_takeover {
            if revocation.pause_all {
                takeover.request_pauses(self.state.model.connection().into_iter()
                    .flat_map(|connection| connection.cores().keys().cloned()));
            } else if !revocation.pause_roles.is_empty() {
                takeover.request_pauses(revocation.pause_roles);
            }
        }
    }

    fn begin_takeover(&mut self, reason: &str, cancel_turn: bool) {
        self.state.execution.breakpoint_pauses.clear();
        for resource in self.state.view.agent_resources.values_mut() { resource.retained = true; }
        self.state.view.control.revoke_control(self.state.view.control.revocation, reason, cancel_turn);
        self.state.view.agent_generation = self.state.view.agent_generation.wrapping_add(1);
        if self.agent_takeover.is_none() {
            self.agent_takeover = Some(Takeover {
                after: None,
                deadline: tokio::time::Instant::now() + Duration::from_secs(45),
                pause_roles: Default::default(),
            });
        }
    }

    pub(super) fn retry_agent_takeover(&mut self) {
        if self.state.view.control.phase == crate::HandoffPhase::Blocked {
            if let Some(takeover) = &mut self.agent_takeover {
                takeover.deadline = tokio::time::Instant::now() + Duration::from_secs(45);
                self.state.view.control.phase = crate::HandoffPhase::Draining;
                self.state.view.control.reason = Some("Status refreshed; confirming handoff".into());
            }
        }
    }

    pub(super) async fn pump_agent_takeover(&mut self) -> bool {
        let Some(takeover) = &self.agent_takeover else { return false; };
        if matches!(takeover.after, Some(Command::Disconnect))
            && self.agent_operation.is_none() {
            self.agent_takeover = None;
            self.close().await;
            return true;
        }
        if self.state.view.control.phase == crate::HandoffPhase::Blocked { return false; }
        let expired = tokio::time::Instant::now() >= takeover.deadline;
        let pause_roles = takeover.pause_roles.clone();
        let mut settled = true;
        let mut changed = false;
        let roles: Vec<_> = self.agent_resumed.union(&pause_roles).cloned().collect();
        let uncertain = self.state.view.needs_refresh
            || roles.iter().any(|role| self.state.execution.needs_refresh.contains(role));
        for role in roles {
            let state = self.state.model.connection().and_then(|connection| connection.cores().get(&role))
                .map(|core| core.state.clone());
            match state {
                Some(m::RunState::Halted) if self.state.execution.pending(&role).is_none() => {}
                Some(m::RunState::Running) if !pause_roles.contains(&role) => {}
                Some(m::RunState::Running) => {
                    settled = false;
                    if !expired && self.state.execution_availability(&role, &RunAction::Pause).enabled {
                        match self.client().and_then(|client| self.start_run(client, role, RunAction::Pause)) {
                            Ok(()) => { changed = true; }
                            Err(reason) => { changed = true; self.state.view.record_error(reason); }
                        }
                    }
                }
                None if self.state.model.connection().is_none() => {}
                _ => settled = false,
            }
        }
        let pause_pending = pause_roles.iter().any(|role| self.state.execution.pending(role).is_some()
            && !self.state.execution.needs_refresh.contains(role));
        if expired || (uncertain && !pause_pending) {
            let reason = "Control handoff could not confirm the target state. Refresh status to retry, or use End to disconnect and confirm cleanup";
            self.state.view.control.phase = crate::HandoffPhase::Blocked;
            self.state.view.control.reason = Some(reason.into());
            self.state.view.record_error(reason.into());
            return true;
        }
        if settled && self.agent_operation.is_none()
            && self.state.execution.active.is_empty() && self.state.execution.awaiting.is_empty() {
            self.agent_takeover = None;
            self.agent_resumed.clear();
            self.state.view.control.phase = crate::HandoffPhase::Ready;
            return true;
        }
        changed
    }

    /// Keep the owner connected while already-admitted commands settle.
    pub(super) fn defer_agent_takeover(&mut self, command: Command) {
        let human = !matches!(&command, Command::ReleaseAgent(Some(_)));
        self.begin_takeover(if human { "Human took control" } else { "Agent released control" }, human);
        if let Some(takeover) = &mut self.agent_takeover {
            match command {
                Command::Disconnect => takeover.after = Some(Command::Disconnect),
                Command::Run(role, RunAction::Pause) => takeover.request_pauses([role]),
                Command::RunGroup(crate::GroupAction::Pause) => {
                    takeover.request_pauses(self.state.model.connection().into_iter()
                        .flat_map(|connection| connection.cores().keys().cloned()));
                }
                _ => {}
            }
        }
    }

    pub(super) async fn drain_agent_before_close(&mut self) {
        self.agent_takeover = None;
        self.state.view.agent_generation = self.state.view.agent_generation.wrapping_add(1);
    }

}

impl Command {
    pub(super) fn agent_read_only(&self) -> bool {
        matches!(
            self,
            Self::UpdateConfiguration(_)
                | Self::ClearEvents
                | Self::ClearPcProfiles
                | Self::SetWatchHistory { .. }
                | Self::Pin(..)
                | Self::Inspect(..)
                | Self::InspectAt { .. }
                | Self::Expand(..)
                | Self::ExpandAt { .. }
                | Self::ClosePanel(_)
                | Self::ReadResources(_)
                | Self::Fault(_, crate::FaultCommand::Analyze)
                | Self::ReadSourceBreakpoints(_)
                | Self::DisassembleElf(..)
                | Self::Symbols { .. }
                | Self::Peripherals { .. }
                | Self::Rtos(crate::RtosCommand::Detect { .. } | crate::RtosCommand::Tasks { .. })
                | Self::History(crate::HistoryCommand::EachCore(_) | crate::HistoryCommand::ReplayBeside { .. })
        )
    }
}
