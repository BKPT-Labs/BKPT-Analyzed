// SPDX-License-Identifier: GPL-3.0-or-later
//! Provenance for shared resources. Explicit edits use the current driver grant;
//! this ledger constrains automatic cleanup, never a second ownership prompt.
use bkpt_debug_model::config::CoreRole;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct AgentResource {
    pub id: String,
    pub session: String,
    pub role: CoreRole,
    pub kind: String,
    pub state: String,
    pub created_by: Option<String>,
    pub retained: bool,
}

impl AgentResource {
    pub(crate) fn active(&self) -> bool {
        !matches!(
            self.state.as_str(),
            "stopped" | "completed" | "failed" | "disarmed"
        )
    }
}
