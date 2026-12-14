// SPDX-License-Identifier: GPL-3.0-or-later
//! Mutations carry the exact inspection that produced the user's control.
use bkpt_debug_model::{Connection, InspectionContext, RunState};

#[derive(Clone, Debug, serde::Serialize)]
pub enum ValueAction {
    Write(String),
    WriteByte { address: u32, value: u8, bit: Option<u8>, allow_side_effects: bool },
    Watch(String),
    RemoveWatch(String),
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct ValueRequest {
    pub ticket: u64,
    pub context: InspectionContext,
    pub expression: String,
    pub action: ValueAction,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct ValueOutcome {
    pub ticket: u64,
    pub role: bkpt_debug_model::config::CoreRole,
    pub changed: bool,
    pub values_changed: bool,
    pub result: Result<String, String>,
}
pub(crate) fn current(context: &InspectionContext, connection: Option<&Connection>) -> bool {
    connection.is_some_and(|c| {
        c.synchronized()
            && c.session_id() == context.session_id
            && c.incarnation() == context.incarnation
            && c.cores()
                .get(&context.selection.core_role)
                .is_some_and(|core| {
                    core.state == RunState::Halted
                        && core.endpoint == context.endpoint
                        && core.stop_id == context.stop_id
                        && core.state_revision == context.state_revision
                        && core.source_revision == context.source_revision
                        && core.artifacts == context.artifacts
                })
    })
}
