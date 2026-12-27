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
    /// True when these operations also work while the core runs in this session. Without it,
    /// `requires_halt` of the operation directory says whether a halt is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub while_running: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CoreCapabilities {
    /// An identity returned by scan/core.list, never a catalog alias.
    pub core_id: String,
    pub features: BTreeMap<String, Capability>,
}

/// What this Toolkit can do with one kind of probe, before anybody has opened one. What a
/// certain probe and chip can do is in the answers about them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProbeSupport {
    /// `probe.kind` of a configuration. A client keeps going with a kind that it does not know.
    pub kind: String,
    /// Values for `arch` of a configuration.
    pub architectures: Vec<String>,
    /// `target.scan` finds the cores behind it.
    pub scan: bool,
    /// `target.scan` takes `trace_features`.
    pub trace_scan: bool,
    /// A session can name any core that a scan has found, and several at once. Otherwise it
    /// has the one core `default`.
    pub explicit_cores: bool,
    /// It works through the library of its maker, which has to be installed, and a session
    /// needs `probe.device`.
    pub vendor_library: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityReport {
    /// No extra target reads are performed to construct this report.
    pub target: BTreeMap<String, Capability>,
    pub cores: Vec<CoreCapabilities>,
}
