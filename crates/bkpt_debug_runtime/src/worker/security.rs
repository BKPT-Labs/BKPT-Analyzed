// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::security::{SecurityContext, SecurityObservation};

impl Worker {
    pub(super) fn read_security(&mut self) {
        if self.state.view.phase != Phase::Attached || self.can_read().is_err() { return; }
        let Some(connection) = self.state.model.connection() else { return; };
        let requests: Vec<_> = connection.cores().keys()
            .filter_map(|role| SecurityContext::capture(connection, role)).collect();
        for context in requests {
            let role = &context.role;
            if self.can_read_core(role).is_err()
                || self.state.require_operation(role, "security.read").is_err()
                || self.state.security_reads.attempted.get(role) == Some(&context)
                || self.state.security_reads.unsupported.get(role)
                    .is_some_and(|c| c.same_session(self.state.model.connection())) { continue; }
            let (Ok(client), Ok(options)) = (self.client(), self.scoped(role)) else { continue; };
            self.state.security_reads.attempted.insert(role.clone(), context.clone());
            self.tasks.spawn(async move {
                Job::Security(context, client.call::<op::SecurityRead>(a::Empty {}, options).await)
            });
        }
    }
    pub(super) fn finish_security(&mut self, context: SecurityContext, result: Result<Reply<r::Security>>) {
        if !context.current(self.state.model.connection()) { return; }
        let Ok(reply) = result else { return; };
        if !context.accepts(&reply) { return; }
        if !reply.result.implemented {
            self.state.view.security.remove(&context.role);
            self.state.security_reads.unsupported.insert(context.role.clone(), context);
        } else if let Some(observation) = SecurityObservation::from_reply(context.clone(), reply.result) {
            self.state.view.security.insert(context.role, observation);
        }
    }
}
