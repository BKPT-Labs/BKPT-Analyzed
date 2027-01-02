// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{FaultCapture, FaultCommand, HaltContext};
use std::sync::Arc;

pub(super) enum FaultResult {
    Configuration(Result<Reply<r::FaultConfiguration>>, bool),
    Analysis(u64, Result<FaultCapture>),
}

impl FaultResult {
    pub(super) fn sequence(&self) -> u64 {
        match self {
            Self::Configuration(Ok(reply), _) => reply.event_sequence,
            Self::Configuration(Err(_), _) => 0,
            Self::Analysis(sequence, _) => *sequence,
        }
    }

    pub(super) fn error(&self) -> Option<&bkpt_client::Error> {
        match self {
            Self::Configuration(result, _) => result.as_ref().err(),
            Self::Analysis(_, result) => result.as_ref().err(),
        }
    }
}

impl Worker {
    pub(super) fn observe_faults(&mut self) {
        if self.state.view.phase != Phase::Attached || self.can_read().is_err() { return; }
        let Some(connection) = self.state.model.connection() else { return; };
        let halts: Vec<_> = connection.cores().keys().filter_map(|role| HaltContext::capture(connection, role)).collect();
        for context in halts {
            let role = &context.role;
            if self.can_read_core(role).is_err() { continue; }
            let state = self.state.view.faults.entry(role.clone()).or_default();
            if state.pending.is_some() { continue; }
            let caught = self.state.fault_stops.get(role) == Some(&(context.state_revision, context.stop_id));
            let analyzed = state.capture.as_ref().is_some_and(|capture| capture.current(self.state.model.connection()));
            let command = if caught && !analyzed && state.attempted.as_ref() != Some(&context) {
                state.attempted = Some(context.clone());
                FaultCommand::Analyze
            } else if state.configuration.is_none() && !state.catches_initialized
                && self.state.view.control.driver == crate::DebugActor::Human
                && self.state.view.control.phase == crate::HandoffPhase::Ready {
                // Initialization belongs to the session. A later halt must not
                // clear user choices after a write with an uncertain outcome.
                state.catches_initialized = true;
                let classes = self.state.view.fault_preferences.classes(&self.state.setup, &context.endpoint);
                FaultCommand::Configure(classes)
            } else {
                continue;
            };
            let role = role.clone();
            if let Err(reason) = self.request_fault(context, command, false) {
                self.state.view.faults.entry(role).or_default().error = Some(reason);
            }
        }
    }

    pub(super) fn request_fault(&mut self, context: HaltContext, command: FaultCommand, manual: bool) -> std::result::Result<(), String> {
        self.can_read()?;
        self.can_read_core(&context.role)?;
        if !context.current(self.state.model.connection()) {
            return Err("Select a halted core to inspect or configure faults.".into());
        }
        if self.state.view.faults.get(&context.role).is_some_and(|state| state.pending.is_some()) {
            return Err("Wait for the current fault request.".into());
        }
        let client = self.client()?;
        let options = self.scoped(&context.role)?;
        let source_revision = self.state.model.connection().and_then(|c| c.cores().get(&context.role))
            .ok_or("The faulting core disconnected")?.source_revision;
        match command {
            FaultCommand::Configure(classes) => {
                self.state.require_operation(&context.role, "fault.configure")?;
                let args: a::FaultConfigure = serde_json::from_value(serde_json::json!({"classes":classes})).map_err(|e| e.to_string())?;
                let request = context.clone();
                self.tasks.spawn(async move {
                    Job::Fault(request, FaultResult::Configuration(client.call::<op::FaultConfigure>(args, options).await, manual))
                });
            }
            FaultCommand::Analyze => {
                self.state.require_operation(&context.role, "fault.analyze")?;
                let request = context.clone();
                self.tasks.spawn(async move {
                    let mut sequence = 0;
                    let result = analyze(&client, &request, source_revision, options, manual, &mut sequence).await;
                    Job::Fault(request, FaultResult::Analysis(sequence, result))
                });
            }
        }
        let state = self.state.view.faults.entry(context.role.clone()).or_default();
        state.pending = Some(context);
        state.error = None;
        Ok(())
    }

    pub(super) fn finish_fault(&mut self, context: HaltContext, result: FaultResult) {
        let connection = self.state.model.connection();
        let Some(state) = self.state.view.faults.get_mut(&context.role) else { return; };
        if state.pending.as_ref() != Some(&context) { return; }
        state.pending = None;
        if !context.same_session(connection) { return; }
        match result {
            FaultResult::Configuration(Ok(reply), manual) if context.accepts(&reply) => {
                // Save the confirmed selection, never a pending or failed request.
                if manual {
                    Arc::make_mut(&mut self.state.view.fault_preferences)
                        .remember(&self.state.setup, &context.endpoint, &reply.result.enabled_classes);
                }
                state.configuration = Some(Arc::new(reply.result));
            }
            FaultResult::Configuration(Ok(_), _) => state.error = Some("Toolkit returned fault settings for another stop.".into()),
            FaultResult::Configuration(Err(error), _) => state.error = Some(error.to_string()),
            FaultResult::Analysis(_, result) if context.current(connection) => match result {
                Ok(capture) if connection.and_then(|c| c.cores().get(&context.role)).is_some_and(|c| c.source_revision == capture.source_revision) => {
                    state.capture = Some(Arc::new(capture));
                }
                Ok(_) => state.error = Some("Source images changed during fault analysis.".into()),
                Err(error) => state.error = Some(error.to_string()),
            },
            FaultResult::Analysis(..) => {}
        }
    }
}

fn invalid(message: String) -> bkpt_client::Error {
    bkpt_client::Error { code: "fault_report".into(), message, outcome: Outcome::Rejected, remote: None }
}

async fn analyze(client: &Client, context: &HaltContext, source_revision: u64, options: CallOptions, fresh: bool, sequence: &mut u64) -> Result<FaultCapture> {
    let reply = client.call::<op::FaultAnalyze>(a::FaultAnalyze { fresh }, options.clone()).await?;
    *sequence = reply.event_sequence;
    if !context.accepts(&reply) { return Err(invalid("Toolkit returned fault data for another stop.".into())); }
    let mut capture = FaultCapture::from_analysis(context.clone(), source_revision, &reply.result).map_err(invalid)?;
    if capture.report.frame.trust == "none" || !client.capabilities().supports("memory.disassemble") {
        return Ok(capture);
    }
    let addresses = [&capture.report.frame.pc, &capture.report.frame.lr].map(|value|
        value.as_deref().and_then(crate::parse_address).map(|address| address & !1));
    for address in addresses.into_iter().flatten() {
        let Some(end) = address.checked_add(2).filter(|end| *end <= u64::from(u32::MAX)) else { continue; };
        let range = a::Disassemble { start: format!("0x{address:x}"), end: format!("0x{end:x}") };
        let reply = match client.call::<op::Disassemble>(range, options.clone()).await {
            Ok(reply) => reply,
            Err(error) if crate::toolkit::terminal_error(&error.code) => return Err(error),
            Err(_) => continue,
        };
        *sequence = (*sequence).max(reply.event_sequence);
        if !context.accepts(&reply) { continue; }
        let Some(row) = reply.result.instructions.into_iter().find(|i| crate::parse_address(&i.address) == Some(address)) else { continue; };
        capture.resolve(row);
    }
    Ok(capture)
}
