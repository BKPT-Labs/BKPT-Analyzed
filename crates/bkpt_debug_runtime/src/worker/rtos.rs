// SPDX-License-Identifier: GPL-3.0-or-later
//! RTOS commands: one engine call each, fenced to the halt that asked for it.
use super::*;
use crate::rtos::{RtosCommand, RtosDetected, RtosHalt, RtosInventory, RtosOpenOutcome, RtosState, SavedTask};
use std::sync::Arc;

/// Each job carries the identity it was asked under; a reply is kept only
/// while the core is still exactly there.
pub(super) enum RtosJob {
    Detect {
        session_id: String,
        source_revision: u64,
        result: Result<Reply<r::RtosDetection>>,
    },
    Tasks {
        halt: RtosHalt,
        stack_usage: bool,
        /// Boxed, like the context reply: an inventory is hundreds of bytes.
        result: Result<Box<Reply<r::RtosTasks>>>,
    },
    Open {
        halt: RtosHalt,
        ticket: u64,
        /// Boxed: a context reply carries the task, its registers and frames.
        result: Result<Box<Reply<r::RtosTaskContext>>>,
    },
    Closed(Result<Reply<r::ContextClosed>>),
}
impl RtosJob {
    /// A lost engine ends the session from an RTOS reply like from any other.
    pub(super) fn terminal_failure(&self) -> Option<String> {
        let error = match self {
            Self::Detect { result: Err(e), .. } => e,
            Self::Tasks { result: Err(e), .. } => e,
            Self::Open { result: Err(e), .. } => e,
            Self::Closed(Err(e)) => e,
            _ => return None,
        };
        crate::toolkit::terminal_error(&error.code).then(|| error.to_string())
    }
    /// The event order the reply belongs after, like every other reply.
    pub(super) fn sequence(&self) -> u64 {
        match self {
            Self::Detect { result: Ok(reply), .. } => reply.event_sequence,
            Self::Tasks { result: Ok(reply), .. } => reply.event_sequence,
            Self::Open { result: Ok(reply), .. } => reply.event_sequence,
            Self::Closed(Ok(reply)) => reply.event_sequence,
            _ => 0,
        }
    }
}

impl Worker {
    fn rtos_state(&mut self, role: &m::config::CoreRole) -> &mut RtosState {
        self.state.view.rtos.entry(role.clone()).or_default()
    }
    /// The halt the core is at now, as the identity a reply must match.
    pub(super) fn rtos_halt(&self, role: &m::config::CoreRole) -> std::result::Result<RtosHalt, String> {
        let connection = self.state.model.connection().ok_or("Disconnected")?;
        let core = connection.cores().get(role).ok_or("Core is disconnected")?;
        if core.state != m::RunState::Halted {
            return Err("Pause this core to read its tasks".into());
        }
        Ok(RtosHalt {
            session_id: connection.session_id().into(),
            incarnation: connection.incarnation(),
            stop_id: core.stop_id,
            source_revision: core.source_revision,
        })
    }
    pub(super) fn rtos_command(&mut self, command: RtosCommand) -> std::result::Result<(), String> {
        match command {
            RtosCommand::Detect { role } => {
                self.can_read()?;
                self.state.require_operation(&role, "rtos.detect")?;
                if self.rtos_state(&role).busy.is_some() {
                    return Err("Wait for the current RTOS read".into());
                }
                let connection = self.state.model.connection().ok_or("Disconnected")?;
                let session_id = connection.session_id().to_owned();
                let source_revision = connection.cores().get(&role).ok_or("Core is disconnected")?.source_revision;
                let client = self.client()?;
                let mut options = self.scoped(&role)?;
                options.expected_state_revision = None;
                let state = self.rtos_state(&role);
                state.busy = Some("Identifying the kernel".into());
                state.error = None;
                state.revision += 1;
                self.tasks.spawn(async move {
                    let result = client.call::<op::RtosDetect>(a::Empty {}, options).await;
                    Job::Rtos(role, RtosJob::Detect { session_id, source_revision, result })
                });
            }
            RtosCommand::Tasks { role, stack_usage } => {
                // A refused read is the strip's status, where the asker looks for it. A
                // refusal because another action is still settling may be asked again.
                let settling = self.can_read().and_then(|()| self.can_read_core(&role)).err();
                let refused = match settling {
                    Some(reason) => Some((reason, true)),
                    None => self.rtos_tasks(role.clone(), stack_usage).err().map(|reason| (reason, false)),
                };
                if let Some((reason, retryable)) = refused {
                    let state = self.rtos_state(&role);
                    state.error = Some(reason);
                    state.retryable = retryable;
                    state.revision += 1;
                }
            }
            RtosCommand::OpenTask { role, task, ticket, halt } => {
                // A refused open answers its ticket too, so the asker never waits for it.
                if let Err(reason) = self.rtos_open(role.clone(), task, ticket, halt) {
                    let state = self.rtos_state(&role);
                    state.open_outcome = Some(RtosOpenOutcome { ticket, context_id: None });
                    state.revision += 1;
                    return Err(reason);
                }
            }
            RtosCommand::LiveCore { role } => {
                let state = self.rtos_state(&role);
                let Some(saved) = state.saved.take() else {
                    return Ok(());
                };
                state.revision += 1;
                // Ending the context is a courtesy: the engine ends it at the next run anyway.
                if let (Ok(client), Ok(mut options)) = (self.client(), self.scoped(&role)) {
                    options.expected_state_revision = None;
                    self.tasks.spawn(async move {
                        let result = client
                            .call::<op::ContextClose>(
                                a::ContextClose { context_id: saved.context_id },
                                options,
                            )
                            .await;
                        Job::Rtos(role, RtosJob::Closed(result))
                    });
                }
            }
        }
        Ok(())
    }

    fn rtos_tasks(&mut self, role: m::config::CoreRole, stack_usage: bool) -> std::result::Result<(), String> {
        self.can_read()?;
        self.can_read_core(&role)?;
        self.state.require_operation(&role, "rtos.tasks")?;
        let halt = self.rtos_halt(&role)?;
        let client = self.client()?;
        let mut options = self.scoped(&role)?;
        options.timeout_ms = Some(30_000);
        let state = self.rtos_state(&role);
        if state.busy.is_some() {
            // The halt is the same; the newer request simply runs after this one.
            state.queued_tasks = Some(stack_usage);
            return Ok(());
        }
        state.busy = Some("Reading tasks".into());
        state.error = None;
        state.retryable = false;
        state.revision += 1;
        self.tasks.spawn(async move {
            let result = client
                .call::<op::RtosTasks>(a::RtosTasks { stack_usage, limit: 256 }, options)
                .await
                .map(Box::new);
            Job::Rtos(role, RtosJob::Tasks { halt, stack_usage, result })
        });
        Ok(())
    }

    fn rtos_open(&mut self, role: m::config::CoreRole, task: String, ticket: u64, asked: RtosHalt) -> std::result::Result<(), String> {
        self.can_read()?;
        self.can_read_core(&role)?;
        self.state.require_operation(&role, "rtos.task.open")?;
        let halt = self.rtos_halt(&role)?;
        if halt != asked {
            return Err("The core moved on since these tasks were listed; read them again at this halt".into());
        }
        let client = self.client()?;
        let mut options = self.scoped(&role)?;
        options.timeout_ms = Some(60_000);
        let state = self.rtos_state(&role);
        if state.busy.is_some() {
            return Err("Wait for the current RTOS read".into());
        }
        state.busy = Some("Reading the saved call stack".into());
        state.error = None;
        state.open_outcome = None;
        state.revision += 1;
        self.tasks.spawn(async move {
            let result = client
                .call::<op::RtosTaskOpen>(a::RtosTaskOpen { task, frames: 48 }, options)
                .await
                .map(Box::new);
            Job::Rtos(role, RtosJob::Open { halt, ticket, result })
        });
        Ok(())
    }

    pub(super) fn finish_rtos(&mut self, role: m::config::CoreRole, job: RtosJob) {
        // A courtesy close owns no busy state and queues nothing: it changes nothing shown.
        if matches!(job, RtosJob::Closed(_)) {
            return;
        }
        let now = self.rtos_halt(&role);
        let connection = self.state.model.connection();
        let current_source = connection
            .and_then(|c| c.cores().get(&role))
            .map(|c| c.source_revision);
        let current_session = connection.map(|c| c.session_id().to_owned());
        let identities = connection.and_then(|c| c.cores().get(&role)).map(|c| c.artifacts.clone()).unwrap_or_default();
        let role_key = role.clone();
        let state = self.state.view.rtos.entry(role).or_default();
        state.busy = None;
        state.revision += 1;
        // A reply describes the halt it was asked at: the core must still be there,
        // with the same images, and the engine must say it answered that halt.
        let answered = |asked: &RtosHalt, reply_session: &Option<String>, stop: Option<u64>| -> std::result::Result<(), String> {
            let now = now.clone()?;
            if now != *asked || reply_session.as_deref() != Some(asked.session_id.as_str()) || stop != Some(asked.stop_id) {
                return Err("The core moved on; its tasks were read at an earlier halt".into());
            }
            Ok(())
        };
        match job {
            RtosJob::Detect { session_id, source_revision, result: Ok(reply) } => {
                let same = current_session.as_deref() == Some(session_id.as_str())
                    && current_source == Some(source_revision)
                    && reply.session_id.as_deref().is_none_or(|s| s == session_id);
                if same {
                    state.detection = Some(RtosDetected { session_id, source_revision, result: Arc::new(reply.result) });
                } else {
                    state.error = Some("The images changed; identify the kernel again".into());
                }
            }
            RtosJob::Tasks { halt, stack_usage, result: Ok(reply) } => match answered(&halt, &reply.session_id, reply.stop_id) {
                Ok(()) => {
                    state.inventory = Some(RtosInventory {
                        halt,
                        role: role_key.clone(),
                        identities,
                        stack_usage,
                        generation: state.revision,
                        result: Arc::new(reply.result),
                    });
                }
                Err(reason) => state.error = Some(reason),
            },
            RtosJob::Open { halt, ticket, result: Ok(reply) } => match answered(&halt, &reply.session_id, reply.stop_id) {
                Ok(()) => {
                    let context = reply.result;
                    state.open_outcome = Some(RtosOpenOutcome { ticket, context_id: Some(context.context_id.clone()) });
                    state.saved = Some(SavedTask {
                        halt,
                        context_id: context.context_id,
                        task: context.task,
                        registers: Arc::new(context.registers),
                        frames: context.frames.len(),
                    });
                }
                Err(reason) => {
                    // The engine opened a context at a halt that is gone; it ends with the next run.
                    state.error = Some(reason);
                    state.open_outcome = Some(RtosOpenOutcome { ticket, context_id: None });
                }
            },
            // The engine keeps the task that was open when a replacement fails to open.
            RtosJob::Open { ticket, result: Err(error), .. } => {
                state.error = Some(error.to_string());
                state.open_outcome = Some(RtosOpenOutcome { ticket, context_id: None });
            }
            RtosJob::Closed(_) => {}
            RtosJob::Detect { result: Err(error), .. } | RtosJob::Tasks { result: Err(error), .. } => {
                state.error = Some(error.to_string());
            }
        }
        let queued = state.queued_tasks.take();
        if let Some(stack_usage) = queued {
            if let Err(reason) = self.rtos_command(RtosCommand::Tasks { role: role_key.clone(), stack_usage }) {
                self.state.view.rtos.entry(role_key).or_default().error = Some(reason);
            }
        }
    }
}
