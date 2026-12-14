// SPDX-License-Identifier: GPL-3.0-or-later
//! Identity reported by the running Toolkit engine; never synthesized by the host.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Identity {
    pub package_version: String,
    pub build_id: String,
    pub protocol: crate::operations::ProtocolVersion,
    pub schema_version: u32,
    pub schema_id: String,
}
