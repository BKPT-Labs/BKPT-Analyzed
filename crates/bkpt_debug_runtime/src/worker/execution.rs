// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::GroupAction;
use m::config::CoreRole;

fn step_wait_expired(action: &RunAction, error: &bkpt_client::Error) -> bool {
    matches!(action, RunAction::StepOver | RunAction::StepInto | RunAction::StepOut | RunAction::StepInstruction)
        && error.outcome == Outcome::Rejected
        && error.code == "timeout"
        && error.remote.as_ref().and_then(|error| error.details.as_ref())
            .and_then(|details| details["phase"].as_str()) == Some("wait_stop")
}

impl Worker {
    pub(super) fn start_run(
        &mut self,
        client: Client,
        role: CoreRole,
        action: RunAction,
    ) -> std::result::Result<(), String> {
        self.state.execution_availability(&role, &action).require()?;
        let options = self.scoped(&role)?;
        let starting_revision = options.expected_state_revision;
        let ticket = self.begin_execution(std::slice::from_ref(&role), &action);
        self.spawn_command_job(async move {
            let result = match action {
                RunAction::Continue => {
                    client
                        .call::<op::Continue>(a::Continue { wait: false }, options)
                        .await
                }
                RunAction::Pause => client.call::<op::Pause>(a::Empty {}, options).await,
                RunAction::RunTo { image, symbol } => {
                    client
                        .call::<op::RunTo>(
                            a::RunTo {
                                location: symbol,
                                image_id: Some(image),
                                wait: false,
                            },
                            options,
                        )
                        .await
                }
                step => {
                    let kind = match step {
                        RunAction::StepOver => a::StepKind::Over,
                        RunAction::StepInto => a::StepKind::Into,
                        RunAction::StepOut => a::StepKind::Out,
                        RunAction::StepInstruction => a::StepKind::Insn,
                        _ => unreachable!(),
                    };
                    client.call::<op::Step>(a::Step { kind }, options).await
                }
            };
            Job::Run {
                starting_revision,
                ticket,
                role,
                result,
            }
        });
        Ok(())
    }
    pub(super) fn start_group(
        &mut self,
        client: Client,
        action: GroupAction,
    ) -> std::result::Result<(), String> {
        let roles = self.state.group_roles(action)?;
        let endpoints = roles
            .iter()
            .map(|role| self.state.endpoint(role))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let ticket = self.begin_execution(&roles, &action.run());
        self.tasks.spawn(async move {
            let result = client
                .call::<op::Group>(
                    a::RunGroup {
                        action: match action {
                            GroupAction::Continue => a::GroupAction::Continue,
                            GroupAction::Pause => a::GroupAction::Pause,
                        },
                        core_ids: Some(endpoints),
                    },
                    CallOptions {
                        timeout_ms: Some(10_000),
                        ..Default::default()
                    },
                )
                .await;
            Job::Group {
                ticket,
                roles,
                action,
                result,
            }
        });
        Ok(())
    }
    pub(super) fn begin_execution(&mut self, roles: &[CoreRole], action: &RunAction) -> u64 {
        let ticket = self.state.execution.begin(roles, action);
        for role in roles {
            match action {
                RunAction::Pause => {}
                RunAction::Continue => { self.state.execution.run_until_stop.remove(role); }
                _ => {
                    if let Some(core) = self.state.model.connection().and_then(|c| c.cores().get(role)) {
                        self.state.execution.run_until_stop.insert(role.clone(), core.stop_id);
                    }
                }
            }
            let effects = self
                .state
                .model
                .invalidate_reads(Some(role), "Execution command pending");
            self.effects(effects);
            self.state.view.locations.remove(role);
            self.state.view.stopped_images.remove(role);
        }
        ticket
    }
    pub(super) fn finish_run(
        &mut self,
        ticket: u64,
        role: CoreRole,
        starting_revision: Option<u64>,
        result: Result<Reply<r::RunResult>>,
    ) {
        if let Some(pause) = self.state.execution.breakpoint_pauses.get_mut(&role).filter(|pause| pause.ticket == ticket) {
            let stop = result.as_ref().ok().and_then(|reply| {
                let context = &pause.context;
                let r::RunResult::Stop(stop) = &reply.result else { return None };
                (context.matches(self.state.model.connection()) && reply.session_id.as_ref() == Some(&context.session)
                    && reply.scope.as_ref().is_some_and(|scope| scope.core_id == context.endpoint && scope.context_id.is_none())
                    && reply.state_revision.is_some_and(|revision| revision > pause.starting_revision)
                    && crate::controls::BreakpointPause::is_interrupt(stop))
                    .then_some((reply.state_revision?, reply.stop_id?))
            });
            if let Some(stop) = stop {
                pause.stop = Some(stop);
            } else { self.state.execution.breakpoint_pauses.remove(&role); }
        }
        let Some(action) = self.state.execution.end(&role, ticket) else {
            return;
        };
        self.state.view.completed_actions = self.state.view.completed_actions.saturating_add(1);
        match result {
            Ok(reply) => {
                let observed = self
                    .state
                    .model
                    .connection()
                    .filter(|connection| {
                        reply.session_id.as_deref() == Some(connection.session_id())
                    })
                    .and_then(|connection| connection.cores().get(&role))
                    .filter(|core| {
                        reply.scope.as_ref().is_some_and(|scope| {
                            scope.core_id == core.endpoint && scope.context_id.is_none()
                        })
                    })
                    .map(|core| core.state_revision);
                match observed.zip(reply.state_revision) {
                    Some((observed, revision)) if revision > observed => {
                        // The reply watermark covers earlier wire events only.
                        // This revision's core event may still be on its way.
                        self.state.execution.await_revision(role, revision, action);
                    }
                    Some(_) => {}
                    None => self.execution_error(
                        &role,
                        "Execution reply did not match the observed core state".into(),
                        true,
                    ),
                }
            }
            Err(error) => {
                if step_wait_expired(&action, &error) {
                    // Toolkit observed a transition before entering wait_stop. Error
                    // replies have no event watermark, so the event may arrive later.
                    let core = self.state.model.connection().filter(|connection| connection.synchronized())
                        .and_then(|connection| connection.cores().get(&role));
                    if let (Some(core), Some(next)) = (core, starting_revision.and_then(|r| r.checked_add(1))) {
                        if core.state_revision < next {
                            self.state.execution.await_revision(role.clone(), next, action);
                        }
                        self.state.view.record_error(format!(
                            "{}: The step timed out waiting for a stop. Use Pause to inspect a running core.", role.0
                        ));
                        return;
                    }
                }
                self.execution_error(&role, format!("{error} ({:?} outcome)", error.outcome),
                    error.outcome != Outcome::NotSent);
            }
        }
    }
    pub(super) fn execution_error(&mut self, role: &CoreRole, reason: String, uncertain: bool) {
        self.state
            .execution
            .errors
            .insert(role.clone(), reason.clone());
        self.state.view.record_error(format!(
            "{}: {reason}{}",
            role.0,
            if uncertain {
                ". Refresh session status before controlling this core"
            } else {
                ""
            }
        ));
        if uncertain {
            self.state.execution.needs_refresh.insert(role.clone());
            self.state.view.locations.remove(role);
            self.state.view.stopped_images.remove(role);
            let effects = self
                .state
                .model
                .invalidate_reads(Some(role), "This core needs a fresh session status");
            self.effects(effects);
        }
    }
    pub(super) fn finish_group(
        &mut self,
        ticket: u64,
        roles: Vec<CoreRole>,
        action: GroupAction,
        result: Result<Reply<r::GroupResult>>,
    ) {
        for role in &roles {
            let _ = self.state.execution.end(role, ticket);
        }
        self.state.view.completed_actions = self.state.view.completed_actions.saturating_add(1);
        let group = match result {
            Ok(reply)
                if reply
                    .session_id
                    .as_ref()
                    .is_some_and(|id| id != &reply.result.session_id) =>
            {
                Err((
                    "Group envelope and result session identities disagree".into(),
                    true,
                ))
            }
            Ok(reply) => Ok(reply.result),
            Err(error) if error.code == "partial_failure" => error
                .remote
                .as_ref()
                .and_then(|remote| remote.details.as_ref())
                .ok_or_else(|| ("Toolkit omitted individual group outcomes".into(), true))
                .and_then(|details| {
                    serde_json::from_value::<r::GroupResult>(details.clone())
                        .map_err(|e| (format!("Invalid group outcomes: {e}"), true))
                }),
            Err(error) => Err((
                format!("{error} ({:?} outcome)", error.outcome),
                error.outcome != Outcome::NotSent,
            )),
        };
        let group = group.and_then(|group| {
            self.validate_group(&roles, action, &group)
                .map(|_| group)
                .map_err(|reason| (reason, true))
        });
        match group {
            Ok(group) => {
                for row in group.cores {
                    match row {
                        r::GroupCore::Success(row) => {
                            let (role, revision) = self
                                .state
                                .model
                                .connection()
                                .unwrap()
                                .cores()
                                .iter()
                                .find(|(_, core)| core.endpoint == row.core_id)
                                .map(|(role, core)| (role.clone(), core.state_revision))
                                .unwrap();
                            if revision < row.response.state_revision {
                                self.state.execution.await_revision(
                                    role,
                                    row.response.state_revision,
                                    action.run(),
                                );
                            }
                        }
                        r::GroupCore::Failure(row) => {
                            let role = roles
                                .iter()
                                .find(|role| {
                                    self.state
                                        .endpoint(role)
                                        .is_ok_and(|endpoint| endpoint == row.core_id)
                                })
                                .unwrap();
                            self.execution_error(role, row.error.to_string(), true);
                        }
                    }
                }
            }
            Err((reason, uncertain)) => {
                for role in roles {
                    self.execution_error(&role, reason.clone(), uncertain);
                }
            }
        }
    }
    fn validate_group(
        &self,
        roles: &[CoreRole],
        action: GroupAction,
        group: &r::GroupResult,
    ) -> std::result::Result<(), String> {
        let connection = self
            .state
            .model
            .connection()
            .ok_or("Group result arrived after disconnect")?;
        let expected: std::collections::BTreeSet<_> = roles
            .iter()
            .map(|role| self.state.endpoint(role))
            .collect::<std::result::Result<_, _>>()?;
        if group.session_id != connection.session_id()
            || !matches!(
                (action, group.action),
                (GroupAction::Continue, a::GroupAction::Continue)
                    | (GroupAction::Pause, a::GroupAction::Pause)
            )
        {
            return Err("Group result belongs to another session or action".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut complete = true;
        for row in &group.cores {
            let id = match row {
                r::GroupCore::Success(row) => {
                    if !row.ok
                        || row.response.session_id != group.session_id
                        || row.response.scope.core_id != row.core_id
                        || row.response.scope.context_id.is_some()
                    {
                        return Err("Group success omitted its actual core identity".into());
                    }
                    &row.core_id
                }
                r::GroupCore::Failure(row) => {
                    complete = false;
                    if row.ok {
                        return Err("Invalid group failure outcome".into());
                    }
                    &row.core_id
                }
            };
            if !expected.contains(id) || !seen.insert(id.clone()) {
                return Err("Group outcomes contain an unexpected or repeated core".into());
            }
        }
        if seen != expected || complete != group.complete {
            return Err("Group outcomes do not cover the requested cores".into());
        }
        Ok(())
    }
}
