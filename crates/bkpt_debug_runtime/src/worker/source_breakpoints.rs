// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    SourceBreakpointAction, SourceBreakpointOutcome,
    SourceBreakpointRequest, SourceContext,
};

impl Worker {
    pub(super) fn cancel_waiting_breakpoint(&mut self, request: SourceBreakpointRequest) -> std::result::Result<(), String> {
        if !request.context.matches(self.state.model.connection()) { return Ok(()); }
        if let Some(index) = self.state.view.waiting_breakpoints.iter().position(|queued|
            queued.ticket == request.ticket && queued.context == request.context) {
            self.state.view.waiting_breakpoints.remove(index);
            return Ok(());
        }
        if let Some(points) = self.state.view.source_breakpoints.get_mut(&request.context.role) {
            if matches!(&points.outcome, Some(SourceBreakpointOutcome::Pending(p)) if p.ticket == request.ticket && p.context == request.context && matches!(p.action, SourceBreakpointAction::Add { .. })) {
                points.cancel_after_add = Some(request.ticket);
                return Ok(());
            }
        }
        let bound = self.state.view.source_breakpoints.get(&request.context.role).and_then(|points|
            points.bindings.values().find(|binding| binding.source_ticket == Some(request.ticket) && binding.context == request.context));
        if let Some(binding) = bound {
            let action = SourceBreakpointAction::Remove { number: binding.point.number.clone() };
            self.source_breakpoint(SourceBreakpointRequest { action, ..request });
            return Ok(());
        }
        Err("Breakpoint installation has started. Check the Breakpoints view before removing it".into())
    }

    pub(super) fn send_waiting_breakpoint(&mut self, request: SourceBreakpointRequest) -> std::result::Result<(), String> {
        if !self.state.view.waiting_breakpoints.iter().any(|queued| queued.ticket == request.ticket && queued.context == request.context)
            || !request.context.matches(self.state.model.connection()) { return Err("This breakpoint is no longer waiting".into()); }
        let role = request.context.role.clone();
        if self.state.execution.breakpoint_pauses.contains_key(&role) || self.state.execution.active.contains_key(&role)
            || self.state.execution.awaiting.contains_key(&role) {
            return Err("A core control operation is already in progress".into());
        }
        let core = &self.state.model.connection().ok_or("Disconnected")?.cores()[&role];
        if core.state == m::RunState::Halted {
            return Ok(());
        }
        if self.state.execution.run_until_stop.get(&role) == Some(&core.stop_id) {
            return Err("This core is stepping or running to a destination. Breakpoints will apply at its next halt".into());
        }
        let starting_revision = core.state_revision;
        self.start_run(self.client()?, role.clone(), RunAction::Pause)?;
        let ticket = *self.state.execution.active.get(&role).and_then(|tickets| tickets.keys().next_back())
            .ok_or("Pause request has no execution ticket")?;
        self.state.execution.breakpoint_pauses.insert(role, crate::controls::BreakpointPause {
            context: request.context, ticket, starting_revision, stop: None,
        });
        Ok(())
    }

    fn pump_waiting_breakpoints(&mut self) {
        let connection = self.state.model.connection();
        if !connection.is_some_and(|c| c.synchronized()) || self.state.view.needs_refresh {
            self.state.execution.breakpoint_pauses.clear();
            return;
        }
        self.state.view.waiting_breakpoints.retain(|request| request.context.matches(connection));
        if self.state.view.control.driver != crate::DebugActor::Human || self.state.view.control.phase != crate::HandoffPhase::Ready {
            self.state.execution.breakpoint_pauses.clear();
            return;
        }
        let mut index = 0;
        while index < self.state.view.waiting_breakpoints.len() && self.can_read().is_ok() {
            let role = &self.state.view.waiting_breakpoints[index].context.role;
            let ready = self.state.model.connection().and_then(|c| c.cores().get(role)).is_some_and(|c| c.state == m::RunState::Halted)
                && self.can_read_core(role).is_ok()
                && !self.state.view.source_breakpoints.get(role).is_some_and(|points|
                    matches!(points.outcome, Some(SourceBreakpointOutcome::Pending(_))));
            if ready {
                let request = self.state.view.waiting_breakpoints.remove(index);
                self.source_breakpoint(request);
            } else {
                index += 1;
            }
        }
        let connection = self.state.model.connection();
        let mut resume = Vec::new();
        self.state.execution.breakpoint_pauses.retain(|role, pause| {
            if !pause.context.matches(connection) { return false; }
            let Some((revision, stop)) = pause.stop else { return true };
            let Some(core) = connection.and_then(|c| c.cores().get(role)) else { return false };
            if core.state_revision < revision { return true; }
            if core.state_revision != revision || core.stop_id != stop || core.state != m::RunState::Halted { return false; }
            if self.state.view.waiting_breakpoints.iter().any(|request| &request.context.role == role)
                || self.state.view.source_breakpoints.get(role).is_some_and(|s| matches!(s.outcome, Some(SourceBreakpointOutcome::Pending(_)))) {
                return true;
            }
            resume.push(role.clone());
            false
        });
        for role in resume {
            let result = self.client().and_then(|client| self.start_run(client, role, RunAction::Continue));
            if let Err(error) = result { self.state.view.record_error(error); }
        }
    }

    pub(super) async fn pump_breakpoint_edits(&mut self) {
        if self.state.view.busy.is_some() { return; }
        self.pump_waiting_breakpoints();
        if let Some(queued) = self.deferred_breakpoints.pop_front() {
            let DeferredBreakpoint { epoch, session, incarnation, core, command } = queued;
            if let Command::SourceBreakpoint(request) = &command {
                if let Some(points) = self.state.view.source_breakpoints.get_mut(&request.context.role) {
                    if matches!(&points.outcome, Some(SourceBreakpointOutcome::Pending(pending))
                        if pending.ticket == request.ticket && pending.context == request.context)
                    { points.outcome = None; }
                }
            }
            if self.state.model.connection().is_none_or(|connection|
                connection.session_id() != session || connection.incarnation() != incarnation
                    || connection.cores().get(&core.role) != Some(&core))
            {
                self.state.view.record_error("Core or image changed while the breakpoint edit was waiting; retry it in the current session".into());
                return;
            }
            if let Err(reason) = self.command_at(epoch, command).await {
                self.state.view.record_error(reason);
            }
        }
    }

    pub(super) fn finish_breakpoint_add(
        &mut self,
        role: m::config::CoreRole,
        context: Option<SourceContext>,
        result: Result<Reply<r::Breakpoint>>,
    ) {
        let result = result.and_then(|reply| {
            if let Some(context) = context {
                let mut point = reads::breakpoint(&reply.result.breakpoint);
                if !context.matches(self.state.model.connection())
                    || reply.session_id.as_deref() != Some(&context.session)
                    || !reply.scope.as_ref().is_some_and(|scope| scope.core_id == context.endpoint && scope.context_id.is_none())
                    || point.number.is_empty()
                    || point.image_id.as_deref().is_some_and(|image| image != context.image) {
                    return Err(Error { code: "stale_state".into(),
                        message: "Breakpoint reply context or identity does not match the request".into(),
                        outcome: Outcome::Unknown, remote: None });
                }
                point.image_id = Some(context.image.clone());
                let points = self.state.view.source_breakpoints.entry(role.clone()).or_default();
                // Rejected adds leave the displayed image and its in-flight list intact.
                // Only a confirmed receipt fences lists which could predate the mutation.
                points.read_ticket += 1;
                points.pending_read = false;
                points.bindings.retain(|_, binding| binding.context.matches(self.state.model.connection()));
                if points.context.as_ref().is_none_or(|context| !context.matches(self.state.model.connection())) {
                    points.points.clear();
                    points.outcome = None;
                    points.context = Some(context.clone());
                }
                points.remember(context, point, None);
            }
            Ok(reply.event_sequence)
        });
        self.finish_breakpoint_mutation(role, result);
    }

    pub(super) fn breakpoints_changed(&mut self, role: &m::config::CoreRole) {
        let revision = self.state.view.breakpoint_revisions.entry(role.clone()).or_default();
        *revision = revision.saturating_add(1);
    }

    pub(super) fn finish_breakpoint_mutation(&mut self, role: m::config::CoreRole, result: Result<u64>) {
        self.state.view.busy = None;
        self.state.view.completed_actions = self.state.view.completed_actions.saturating_add(1);
        match result {
            Ok(_) => self.breakpoints_changed(&role),
            Err(error) => {
                self.state.view.record_error(error.to_string());
                if error.outcome == Outcome::Unknown {
                    let reason = "Breakpoint outcome unconfirmed; refresh session status before retrying";
                    self.state.execution.needs_refresh.insert(role.clone());
                    self.state.execution.errors.insert(role.clone(), reason.into());
                    let effects = self.state.model.invalidate_reads(Some(&role), reason);
                    self.effects(effects);
                }
            }
        }
    }

    pub(super) fn read_source_breakpoints(
        &mut self,
        context: SourceContext,
    ) -> std::result::Result<(), String> {
        if !context.matches(self.state.model.connection()) {
            return Err("Source context changed; select the current core and image".into());
        }
        if self.state.view.busy.as_deref() == Some("Configuring instruction history") {
            self.deferred_source_reads.insert(context.role.clone(), (self.state.view.session_epoch, context));
            return Ok(());
        }
        self.can_read()?;
        self.can_read_core(&context.role)?;
        if self.state.model.connection().and_then(|connection| connection.cores().get(&context.role))
            .is_none_or(|core| core.state != m::RunState::Halted)
        {
            self.deferred_source_reads.insert(context.role.clone(), (self.state.view.session_epoch, context));
            return Ok(());
        }
        self.state
            .require_operation(&context.role, "breakpoint.list")?;
        if self
            .state
            .view
            .source_breakpoints
            .get(&context.role)
            .is_some_and(|s| {
                (s.pending_read && s.context.as_ref() == Some(&context))
                    || matches!(&s.outcome, Some(SourceBreakpointOutcome::Pending(p)) if p.context.matches(self.state.model.connection()))
            })
        {
            if self.state.view.source_breakpoints.get(&context.role)
                .is_some_and(|points| matches!(points.outcome, Some(SourceBreakpointOutcome::Pending(_))))
            {
                self.deferred_source_reads.insert(context.role.clone(), (self.state.view.session_epoch, context));
            }
            return Ok(());
        }
        let client = self.client()?;
        let options = self.scoped(&context.role)?;
        let state = self
            .state
            .view
            .source_breakpoints
            .entry(context.role.clone())
            .or_default();
        state.read_ticket += 1;
        let ticket = state.read_ticket;
        state
            .bindings
            .retain(|_, b| b.context.matches(self.state.model.connection()));
        if state
            .context
            .as_ref()
            .is_some_and(|c| !c.matches(self.state.model.connection()))
        {
            state.points.clear();
            state.outcome = None;
        }
        state.context = Some(context.clone());
        state.pending_read = true;
        state.error = None;
        self.tasks.spawn(async move {
            Job::SourceRead(
                context,
                ticket,
                client.call::<op::Breakpoints>(a::Empty {}, options).await,
            )
        });
        Ok(())
    }
    pub(super) fn source_breakpoint(&mut self, request: SourceBreakpointRequest) {
        let running = request.context.matches(self.state.model.connection())
            && self.state.model.connection().and_then(|c| c.cores().get(&request.context.role)).is_some_and(|core| core.state == m::RunState::Running);
        if running && self.state.view.waiting_breakpoints.len() < 512 {
            if !self.state.view.waiting_breakpoints.iter().any(|edit| edit.context == request.context && edit.ticket == request.ticket) {
                self.record_saved_source_result(&request, None, None);
                self.state.view.waiting_breakpoints.push(request);
            }
            return;
        }
        let result = if running { Err("Pending breakpoint limit reached".into()) }
            else { self.start_source_breakpoint(request.clone()) };
        if request.context.matches(self.state.model.connection()) {
            self.record_saved_source_result(&request, None, result.as_ref().err().cloned());
        }
        if let Err(reason) = result {
            self.state.execution.breakpoint_pauses.remove(&request.context.role);
            if request.context.matches(self.state.model.connection()) {
                let role = request.context.role.clone();
                let state = self.state.view.source_breakpoints.entry(role).or_default();
                if matches!(&state.outcome, Some(SourceBreakpointOutcome::Pending(p)) if p.context.matches(self.state.model.connection()))
                {
                    self.state.view.record_error(reason);
                } else {
                    state.context = Some(request.context.clone());
                    state.outcome = Some(SourceBreakpointOutcome::Rejected { request, reason });
                }
            }
        }
    }
    fn record_saved_source_result(
        &mut self,
        request: &SourceBreakpointRequest,
        point: Option<m::Breakpoint>,
        error: Option<String>,
    ) {
        let Some(id) = &request.saved_id else { return };
        if !matches!(request.action, SourceBreakpointAction::Add { .. }) { return }
        self.state.view.saved_breakpoints.retain(|row| {
            row.id != *id || row.context != request.context
        });
        self.state.view.saved_breakpoints.push(crate::SavedBreakpointResult {
            id: id.clone(),
            context: request.context.clone(),
            requested: request.source.clone(),
            point,
            error,
        });
    }
    fn start_source_breakpoint(
        &mut self,
        request: SourceBreakpointRequest,
    ) -> std::result::Result<(), String> {
        self.can_read()?;
        self.can_read_core(&request.context.role)?;
        if !request.context.matches(self.state.model.connection()) {
            return Err("Source context changed; select the current core and image".into());
        }
        if request.source.line == 0
            || request.source.path.is_empty()
            || request.source.path.len() > 4000
            || request.source.path.contains(['\n', '\r', '\0'])
        {
            return Err("Invalid source breakpoint location".into());
        }
        let role = &request.context.role;
        if self
            .state
            .view
            .source_breakpoints
            .get(role)
            .is_some_and(|s| matches!(&s.outcome, Some(SourceBreakpointOutcome::Pending(p)) if p.context.matches(self.state.model.connection())))
        {
            return Err("A source breakpoint request is already pending on this core".into());
        }
        if matches!(request.action, SourceBreakpointAction::Add { .. })
            && self
                .state
                .view
                .source_breakpoints
                .get(role)
                .is_some_and(|s| {
                    s.bindings
                        .values()
                        .filter(|b| b.context.matches(self.state.model.connection()))
                        .count()
                        >= 512
                        || (s
                            .context
                            .as_ref()
                            .is_some_and(|c| c.matches(self.state.model.connection()))
                            && s.points.len() >= 512)
                })
        {
            return Err(
                "Source breakpoint limit reached; remove an existing breakpoint first".into(),
            );
        }
        let operation = match &request.action {
            SourceBreakpointAction::Add { .. } => "breakpoint.add",
            SourceBreakpointAction::Remove { number } => {
                let known = self
                    .state
                    .view
                    .source_breakpoints
                    .get(role)
                    .is_some_and(|state| {
                        state.bindings.get(number).is_some_and(|binding| {
                            binding.context == request.context
                                && match state.points.iter().find(|point| point.number == *number) {
                                    Some(point) => binding.matches(point)
                                        && point.image_id.as_deref() == Some(&request.context.image),
                                    // A failed list is not evidence that an acknowledged add disappeared.
                                    None => state.error.is_some(),
                                }
                        })
                    });
                if !known {
                    return Err("Breakpoint image ownership is unknown; remove it from the Breakpoints view".into());
                }
                "breakpoint.remove"
            }
        };
        self.state.require_operation(role, operation)?;
        if operation == "breakpoint.add"
            && !self
                .state
                .capabilities
                .as_ref()
                .is_some_and(|c| c.supports_argument(operation, "image_id"))
        {
            return Err("Toolkit does not advertise image-qualified breakpoints".into());
        }
        let client = self.client()?;
        let options = self.scoped(role)?;
        let state = self
            .state
            .view
            .source_breakpoints
            .entry(role.clone())
            .or_default();
        state.read_ticket += 1;
        state.pending_read = false;
        state
            .bindings
            .retain(|_, b| b.context.matches(self.state.model.connection()));
        if state
            .context
            .as_ref()
            .is_some_and(|c| !c.matches(self.state.model.connection()))
        {
            state.points.clear();
        }
        state.context = Some(request.context.clone());
        state.outcome = Some(SourceBreakpointOutcome::Pending(request.clone()));
        let setup = self.state.setup.clone();
        self.tasks.spawn(async move {
            let location = if matches!(request.action, SourceBreakpointAction::Add { .. }) && setup.launch_artifacts.is_some() {
                let source = request.source.clone();
                let target = m::config::ImageTarget { core_role: request.context.role.clone(), image_id: request.context.image.as_str().into() };
                // A source edited since the build keeps its built line numbers;
                // Studio warns where they may differ instead of refusing.
                tokio::task::spawn_blocking(move || {
                    setup.breakpoint_path(&target, &source.path).map(|path| format!("{}:{}", path.display(), source.line))
                }).await.map_err(|error| error.to_string()).and_then(|result| result)
            } else { Ok(format!("{}:{}", request.source.path, request.source.line)) };
            let location = match location {
                Ok(location) => location,
                Err(message) => return Job::SourceMutation(request, Err(Error { code: "source_changed".into(), message, outcome: Outcome::NotSent, remote: None })),
            };
            let result = match &request.action {
                SourceBreakpointAction::Add { condition } => client
                    .call::<op::BreakpointAdd>(
                        a::Breakpoint {
                            location,
                            image_id: Some(request.context.image.clone()),
                            condition: condition.clone(),
                        },
                        options,
                    )
                    .await
                    .map(|r| {
                        (
                            r.event_sequence,
                            r.session_id,
                            r.scope,
                            SourceMutationResult::Added(reads::breakpoint(&r.result.breakpoint)),
                        )
                    }),
                SourceBreakpointAction::Remove { number } => client
                    .call::<op::BreakpointRemove>(
                        a::Number {
                            number: number.clone(),
                        },
                        options,
                    )
                    .await
                    .map(|r| {
                        (
                            r.event_sequence,
                            r.session_id,
                            r.scope,
                            SourceMutationResult::Removed(r.result.removed),
                        )
                    }),
            };
            Job::SourceMutation(request, result)
        });
        Ok(())
    }
    pub(super) fn finish_source_read(
        &mut self,
        context: SourceContext,
        ticket: u64,
        result: Result<Reply<r::Breakpoints>>,
    ) {
        if !context.matches(self.state.model.connection()) {
            return;
        }
        let core = &self.state.model.connection().unwrap().cores()[&context.role];
        let revision = core.state_revision;
        let state = self
            .state
            .view
            .source_breakpoints
            .entry(context.role.clone())
            .or_default();
        if state.context.as_ref() != Some(&context) || state.read_ticket != ticket {
            return;
        }
        state.pending_read = false;
        match result {
            Ok(reply)
                if reply.session_id.as_deref() == Some(&context.session)
                    && reply.scope.as_ref().is_some_and(|s| {
                        s.core_id == context.endpoint && s.context_id.is_none()
                    })
                    && reply.state_revision == Some(revision)
                    && reply.result.breakpoints.len() <= 512 =>
            {
                state.points = reply
                    .result
                    .breakpoints
                    .iter()
                    .map(|wire| {
                        let mut point = reads::breakpoint(wire);
                        if let Some(owned) = state.bindings.get(&point.number).filter(|b| {
                            b.context.matches(self.state.model.connection()) && b.matches(&point)
                        }) {
                            point.image_id = Some(owned.context.image.clone());
                            if point.source.is_none() {
                                point.source = owned.point.source.clone();
                            }
                        }
                        point
                    })
                    .collect();
                state.bindings.retain(|number, _| {
                    state
                        .points
                        .iter()
                        .any(|p| &p.number == number && p.image_id.is_some())
                });
                state.revision = revision;
                state.error = None;
                if matches!(state.outcome, Some(SourceBreakpointOutcome::Unknown { .. })) {
                    state.outcome = None;
                }
            }
            Ok(_) => {
                state.points.clear();
                state.error = Some("Breakpoint reply is stale; refresh source breakpoints".into());
            }
            Err(error) => {
                state.points.clear();
                state.error = Some(error.to_string());
            }
        }
    }
    pub(super) fn finish_source_mutation(
        &mut self,
        request: SourceBreakpointRequest,
        result: Result<SourceMutationReply>,
    ) {
        if !request.context.matches(self.state.model.connection()) {
            return;
        }
        let state = self
            .state
            .view
            .source_breakpoints
            .entry(request.context.role.clone())
            .or_default();
        if !matches!(&state.outcome, Some(SourceBreakpointOutcome::Pending(p)) if p.ticket == request.ticket)
        {
            return;
        }
        let cancelled = state.cancel_after_add.take() == Some(request.ticket);
        let mut remove_after_add = None;
        match result {
            Ok((_, session, scope, point))
                if session.as_deref() == Some(&request.context.session)
                    && scope.as_ref().is_some_and(|s| {
                        s.core_id == request.context.endpoint && s.context_id.is_none()
                    })
                    && match (&request.action, &point) {
                        (SourceBreakpointAction::Add { .. }, SourceMutationResult::Added(p)) => {
                            !p.number.is_empty() && p.image_id.as_deref().is_none_or(|image| image == request.context.image)
                        }
                        (
                            SourceBreakpointAction::Remove { number },
                            SourceMutationResult::Removed(removed),
                        ) => number == removed,
                        _ => false,
                    } =>
            {
                if let SourceMutationResult::Added(mut point) = point {
                    if !point.verified || point.pending || !point.enabled {
                        self.state.execution.breakpoint_pauses.remove(&request.context.role);
                    }
                    point.image_id = Some(request.context.image.clone());
                    // Pending GDB points may have no resolved source; retain the
                    // explicitly submitted location, never invent an address.
                    if point.source.is_none() {
                        point.source = Some(request.source.clone());
                    }
                    if cancelled { remove_after_add = Some(point.number.clone()); }
                    state.remember(request.context.clone(), point.clone(), Some(request.ticket));
                    if let Some(id) = &request.saved_id {
                        if let Some(saved) = self.state.view.saved_breakpoints.iter_mut()
                            .find(|saved| saved.id == *id && saved.context == request.context)
                        {
                            saved.point = Some(point);
                            saved.error = None;
                        }
                    }
                } else if let SourceBreakpointAction::Remove { number } = &request.action {
                    state.points.retain(|p| &p.number != number);
                    state.bindings.remove(number);
                }
                state.outcome = None;
                state.revision = self.state.model.connection().unwrap().cores()
                    [&request.context.role]
                    .state_revision;
                self.breakpoints_changed(&request.context.role);
            }
            result => {
                self.state.execution.breakpoint_pauses.remove(&request.context.role);
                let uncertain = result.as_ref().err().is_none_or(|e| {
                    e.outcome == Outcome::Unknown
                        || e.code == "partial_failure"
                        || e.code == "timeout"
                });
                let reason = result.err().map(|e| e.to_string()).unwrap_or_else(|| {
                    "Breakpoint reply context or identity does not match the request".into()
                });
                if let Some(id) = &request.saved_id {
                    if let Some(saved) = self.state.view.saved_breakpoints.iter_mut()
                        .find(|saved| saved.id == *id && saved.context == request.context)
                    {
                        saved.error = Some(reason.clone());
                    }
                }
                if uncertain {
                    let role = request.context.role.clone();
                    let reason = format!("Breakpoint outcome unconfirmed: {reason}. Refresh session status before retrying");
                    state.outcome = Some(SourceBreakpointOutcome::Unknown {
                        request: request.clone(),
                        reason: reason.clone(),
                    });
                    self.state.execution.needs_refresh.insert(role);
                    self.state.view.record_error(reason);
                } else {
                    state.outcome = Some(SourceBreakpointOutcome::Rejected { request: request.clone(), reason });
                }
            }
        }
        self.state.view.completed_actions += 1;
        if let Some(number) = remove_after_add {
            self.source_breakpoint(SourceBreakpointRequest { action: SourceBreakpointAction::Remove { number }, ..request });
        }
    }
}
