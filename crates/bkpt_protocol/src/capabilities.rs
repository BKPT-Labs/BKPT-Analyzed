// SPDX-License-Identifier: GPL-3.0-or-later
//! Target support is separate from the engine's operation directory.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Supported,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    NativeScan,
    NativeReadiness,
    SessionConnection,
    Toolkit,
    Unobserved,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Capability {
    pub state: Support,
    pub code: String,
    pub reason: String,
    pub evidence: Evidence,
    /// Implemented operations relevant to this feature, not permission to run
    /// them in the current state. Normal scope, halt and resource guards apply.
    pub operations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CoreCapabilities {
    /// An identity returned by scan/core.list, never a catalog alias.
    pub core_id: String,
    pub features: BTreeMap<String, Capability>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityReport {
    /// No extra target reads are performed to construct this report.
    pub target: BTreeMap<String, Capability>,
    pub cores: Vec<CoreCapabilities>,
}
