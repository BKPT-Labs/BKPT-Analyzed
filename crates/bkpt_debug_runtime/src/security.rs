// SPDX-License-Identifier: GPL-3.0-or-later
//! Observed execution world, independent of an ELF's declared security label.
use bkpt_client::{protocol::results as r, Reply};
use bkpt_debug_model::{config::CoreRole, Connection, RunState};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct HaltContext {
    pub session: String,
    pub incarnation: u64,
    pub role: CoreRole,
    pub endpoint: String,
    pub state_revision: u64,
    pub stop_id: u64,
}
pub type SecurityContext = HaltContext;

impl HaltContext {
    pub fn capture(connection: &Connection, role: &CoreRole) -> Option<Self> {
        let core = connection.cores().get(role)?;
        if !connection.synchronized() || core.state != RunState::Halted { return None; }
        Some(Self {
            session: connection.session_id().into(), incarnation: connection.incarnation(),
            role: role.clone(), endpoint: core.endpoint.clone(),
            state_revision: core.state_revision, stop_id: core.stop_id,
        })
    }
    pub fn same_session(&self, connection: Option<&Connection>) -> bool {
        connection.is_some_and(|c| c.session_id() == self.session && c.incarnation() == self.incarnation
            && c.cores().get(&self.role).is_some_and(|core| core.endpoint == self.endpoint))
    }
    pub fn current(&self, connection: Option<&Connection>) -> bool {
        connection.and_then(|c| Self::capture(c, &self.role)).as_ref() == Some(self)
    }
    pub(crate) fn accepts<T>(&self, reply: &Reply<T>) -> bool {
        reply.session_id.as_deref() == Some(&self.session)
            && reply.scope.as_ref().is_some_and(|s| s.core_id == self.endpoint && s.context_id.is_none())
            && reply.state_revision == Some(self.state_revision) && reply.stop_id == Some(self.stop_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionWorld { Secure, NonSecure }

#[derive(Clone, Debug, serde::Serialize)]
pub struct SecurityObservation {
    pub context: SecurityContext,
    pub world: ExecutionWorld,
    /// None means the backend did not establish the secure-debug policy.
    pub secure_debug: Option<bool>,
    pub dscsr: Option<String>,
}
impl SecurityObservation {
    pub(crate) fn from_reply(context: SecurityContext, result: r::Security) -> Option<Self> {
        if !result.implemented { return None; }
        let world = match result.state {
            r::SecurityState::Secure => ExecutionWorld::Secure,
            r::SecurityState::Nonsecure => ExecutionWorld::NonSecure,
            r::SecurityState::NotImplemented => return None,
        };
        Some(Self { context, world, dscsr: result.dscsr, secure_debug: match result.secure_debug {
            r::SecureDebug::Enabled => Some(true), r::SecureDebug::Disabled => Some(false),
            r::SecureDebug::NotImplemented => None,
        } })
    }
}

#[derive(Default)]
pub(crate) struct SecurityReads {
    // One attempt per halt: a refusal must not spin an automatic retry loop.
    pub attempted: std::collections::BTreeMap<CoreRole, SecurityContext>,
    pub unsupported: std::collections::BTreeMap<CoreRole, SecurityContext>,
}
