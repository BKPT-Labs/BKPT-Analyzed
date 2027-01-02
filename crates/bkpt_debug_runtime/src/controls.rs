// SPDX-License-Identifier: GPL-3.0-or-later
//! Control admission and presentation share the same capability/state decisions.
use crate::{state::State, RunAction};
use bkpt_debug_model::{config::CoreRole, RunState};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupAction {
    Continue,
    Pause,
}
impl GroupAction {
    pub(crate) fn run(self) -> RunAction {
        match self {
            Self::Continue => RunAction::Continue,
            Self::Pause => RunAction::Pause,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ActionAvailability {
    pub enabled: bool,
    pub reason: Option<String>,
}
impl ActionAvailability {
    pub(crate) fn allowed() -> Self {
        Self {
            enabled: true,
            reason: None,
        }
    }
    pub(crate) fn denied(reason: impl Into<String>) -> Self {
        Self {
            enabled: false,
            reason: Some(reason.into()),
        }
    }
    pub(crate) fn require(self) -> Result<(), String> {
        if self.enabled {
            Ok(())
        } else {
            Err(self.reason.unwrap_or_else(|| "Control unavailable".into()))
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CoreControls {
    /// Toolkit's observed status, including waiting-for-boot and reset-held.
    pub status: String,
    pub pending: Option<RunAction>,
    pub error: Option<String>,
    pub needs_refresh: bool,
    pub continue_: ActionAvailability,
    pub pause: ActionAvailability,
    pub step_over: ActionAvailability,
    pub step_into: ActionAvailability,
    pub step_out: ActionAvailability,
    pub step_instruction: ActionAvailability,
    pub run_to: ActionAvailability,
}
#[derive(Clone, Debug, Default)]
pub struct ControlState {
    pub cores: BTreeMap<CoreRole, CoreControls>,
    pub continue_all: ActionAvailability,
    pub pause_all: ActionAvailability,
    pub restart: ActionAvailability,
}
impl ControlState {
    /// This core has not started yet. What it is asked for now is refused, so it has to wait.
    pub fn waits_to_start(&self, role: &CoreRole) -> bool {
        self.cores.get(role).is_some_and(|core| waits_to_start(&core.status))
    }
}
pub(crate) fn waits_to_start(status: &str) -> bool {
    matches!(status, "waiting-for-boot" | "reset-held")
}

#[derive(Default)]
pub(crate) struct ExecutionState {
    next_ticket: u64,
    pub active: BTreeMap<CoreRole, BTreeMap<u64, RunAction>>,
    /// Replies can precede the core events they describe, including successful
    /// partial-group rows whose error envelope has no event watermark.
    pub awaiting: BTreeMap<CoreRole, (u64, RunAction)>,
    /// Starting stop of an action that owns its next halt, including a Run To
    /// whose nonblocking reply arrived while the core was still running.
    pub run_until_stop: BTreeMap<CoreRole, u64>,
    pub breakpoint_pauses: BTreeMap<CoreRole, BreakpointPause>,
    pub errors: BTreeMap<CoreRole, String>,
    pub needs_refresh: BTreeSet<CoreRole>,
    pub observed: BTreeMap<CoreRole, String>,
}
pub(crate) struct BreakpointPause {
    pub context: crate::SourceContext,
    pub ticket: u64,
    pub starting_revision: u64,
    pub stop: Option<(u64, u64)>,
}
impl BreakpointPause {
    pub fn is_interrupt(stop: &bkpt_client::protocol::results::Stop) -> bool {
        stop.reason == "signal" && stop.signal.as_deref() == Some("SIGINT")
            && stop.native_reason.as_deref() == Some("signal-received")
            && stop.breakpoint.is_none() && stop.breakpoint_location.is_none()
            && stop.watchpoint.is_none() && stop.temporary != Some(true)
    }
}
impl ExecutionState {
    pub fn begin(&mut self, roles: &[CoreRole], action: &RunAction) -> u64 {
        self.next_ticket += 1;
        for role in roles {
            self.errors.remove(role);
            self.active
                .entry(role.clone())
                .or_default()
                .insert(self.next_ticket, action.clone());
        }
        self.next_ticket
    }
    pub fn end(&mut self, role: &CoreRole, ticket: u64) -> Option<RunAction> {
        let active = self.active.get_mut(role)?;
        let action = active.remove(&ticket);
        if active.is_empty() {
            self.active.remove(role);
        }
        action
    }
    pub fn await_revision(&mut self, role: CoreRole, revision: u64, action: RunAction) {
        // Step and its interrupting Pause can finish in either order. An older
        // reply must not lower the revision still owed by the newer command.
        if self
            .awaiting
            .get(&role)
            .is_none_or(|(pending, _)| revision > *pending)
        {
            self.awaiting.insert(role, (revision, action));
        }
    }
    pub fn pending(&self, role: &CoreRole) -> Option<RunAction> {
        self.active
            .get(role)
            .and_then(|active| active.last_key_value().map(|(_, action)| action.clone()))
            .or_else(|| self.awaiting.get(role).map(|(_, action)| action.clone()))
    }
}

impl State {
    pub(crate) fn control_availability(
        &self,
        role: &CoreRole,
        action: &RunAction,
    ) -> ActionAvailability {
        if self.view.control.phase != crate::HandoffPhase::Ready {
            if matches!(action, RunAction::Pause) {
                return self.execution_availability(role, action);
            }
            return ActionAvailability::denied("Wait for control handoff to confirm the target state");
        }
        if matches!(self.view.control.driver, crate::DebugActor::Agent(_)) {
            return if matches!(action, RunAction::Pause) { ActionAvailability::allowed() }
                else { ActionAvailability::denied("Agent has control; take control before changing execution") };
        }
        self.execution_availability(role, action)
    }

    pub(crate) fn execution_availability(
        &self,
        role: &CoreRole,
        action: &RunAction,
    ) -> ActionAvailability {
        let operation = match action {
            RunAction::Continue => "run.continue",
            RunAction::Pause => "run.pause",
            RunAction::RunTo { .. } => "run.to",
            _ => "run.step",
        };
        self.execution_availability_for(role, action, operation)
    }

    pub(crate) fn execution_availability_for(
        &self,
        role: &CoreRole,
        action: &RunAction,
        operation: &str,
    ) -> ActionAvailability {
        if let Some(reason) = &self.view.busy {
            return ActionAvailability::denied(reason.clone());
        }
        if !matches!(action, RunAction::Pause)
            && self.view.live_watches.get(role).is_some_and(|watch| watch.capture_pending) {
            return ActionAvailability::denied("Wait for this core's capture update");
        }
        let Some(connection) = self.model.connection() else {
            return ActionAvailability::denied("Attach to a target first");
        };
        if self.view.needs_refresh
            || !connection.synchronized()
            || self.execution.needs_refresh.contains(role)
        {
            return ActionAvailability::denied(
                "Refresh session status before controlling this core",
            );
        }
        let Some(core) = connection.cores().get(role) else {
            return ActionAvailability::denied("Core is disconnected");
        };
        let Some(capabilities) = &self.capabilities else {
            return ActionAvailability::denied("Toolkit capabilities are unavailable");
        };
        if !capabilities.supports(operation) {
            return ActionAvailability::denied(format!("Toolkit does not advertise {operation}"));
        }
        if let Err(reason) = self.require_operation(role, operation) {
            return ActionAvailability::denied(reason);
        }
        if matches!(action, RunAction::RunTo { .. })
            && !capabilities.supports_argument(operation, "image_id")
        {
            return ActionAvailability::denied("Toolkit does not advertise image-qualified run to");
        }
        let expected = if matches!(action, RunAction::Pause) {
            RunState::Running
        } else {
            RunState::Halted
        };
        if core.state != expected {
            return ActionAvailability::denied(if expected == RunState::Running {
                "Core is not running"
            } else {
                "Core must be halted"
            });
        }
        if core.state == RunState::Halted && !matches!(action, RunAction::Pause)
            && ((self.view.control.driver == crate::DebugActor::Human
                && self.view.waiting_breakpoints.iter().any(|edit| &edit.context.role == role && edit.context.matches(Some(connection))))
                || self.view.source_breakpoints.get(role).is_some_and(|points| matches!(points.outcome, Some(crate::SourceBreakpointOutcome::Pending(_))))) {
            return ActionAvailability::denied("Applying breakpoint edits on this core");
        }
        if self.execution.awaiting.contains_key(role) {
            return ActionAvailability::denied("Waiting for the core's observed execution state");
        }
        if let Some(active) = self.execution.active.get(role) {
            // A real running event allows Pause even while a slow Step awaits
            // its reply. Never queue a second Pause or another execution command.
            if !matches!(action, RunAction::Pause)
                || active.values().any(|a| matches!(a, RunAction::Pause))
            {
                return ActionAvailability::denied("An execution command is pending on this core");
            }
        }
        ActionAvailability::allowed()
    }
    pub(crate) fn group_roles(&self, action: GroupAction) -> Result<Vec<CoreRole>, String> {
        if let Some(reason) = &self.view.busy {
            return Err(reason.clone());
        }
        if self.view.needs_refresh {
            return Err("Refresh session status before controlling cores".into());
        }
        if !self
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps.supports("run.group"))
        {
            return Err("Toolkit does not advertise grouped execution".into());
        }
        let connection = self.model.connection().ok_or("Attach to a target first")?;
        let roles: Vec<_> = connection
            .cores()
            .keys()
            .filter(|role| self.control_availability(role, &action.run()).enabled)
            .cloned()
            .collect();
        if roles.is_empty() {
            Err(match action {
                GroupAction::Continue => "No halted core is available to continue",
                GroupAction::Pause => "No running core is available to pause",
            }
            .into())
        } else {
            Ok(roles)
        }
    }
    pub(crate) fn describe_controls(&self) -> ControlState {
        let cores = self
            .setup
            .session
            .cores
            .iter()
            .map(|core| {
                let role = &core.role;
                let availability = |action| self.control_availability(role, &action);
                (
                    role.clone(),
                    CoreControls {
                        status: if self.model.connection().is_some() {
                            self.execution
                                .observed
                                .get(role)
                                .cloned()
                                .unwrap_or_else(|| "unknown".into())
                        } else {
                            "disconnected".into()
                        },
                        pending: self.execution.pending(role),
                        error: self.execution.errors.get(role).cloned(),
                        needs_refresh: self.view.needs_refresh
                            || self.execution.needs_refresh.contains(role),
                        continue_: availability(RunAction::Continue),
                        pause: availability(RunAction::Pause),
                        step_over: availability(RunAction::StepOver),
                        step_into: availability(RunAction::StepInto),
                        step_out: availability(RunAction::StepOut),
                        step_instruction: availability(RunAction::StepInstruction),
                        run_to: availability(RunAction::RunTo {
                            image: String::new(),
                            symbol: String::new(),
                        }),
                    },
                )
            })
            .collect();
        let group = |action| match self.group_roles(action) {
            Ok(_) => ActionAvailability::allowed(),
            Err(reason) => ActionAvailability::denied(reason),
        };
        ControlState {
            cores,
            continue_all: group(GroupAction::Continue),
            pause_all: group(GroupAction::Pause),
            restart: ActionAvailability::denied(
                "Target restart is not exposed by this Toolkit client version",
            ),
        }
    }
}
