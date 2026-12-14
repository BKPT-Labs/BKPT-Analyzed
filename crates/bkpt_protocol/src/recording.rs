// SPDX-License-Identifier: GPL-3.0-or-later
//! File-only recording projections; never commands to a target.
use crate::results::{CoreState, FaultAnalysis, Registers, Stack};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub recording_id: String,
    pub format: String,
    pub metadata: Value,
    pub finalized: bool,
    pub complete: bool,
    pub committed_seq: u64,
    pub dropped_at_finalize: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stop {
    /// Database record sequence, not the engine event sequence or stop counter.
    pub seq: u64,
    pub elapsed_ns: String,
    pub session_id: String,
    pub core: CoreState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stops {
    pub schema_version: u32,
    pub recording: Status,
    pub stops: Vec<Stop>,
    /// Cursor advances over inspected records, including pages without stops.
    pub next_after: u64,
    pub has_more: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Captured,
    NotCaptured,
    Requested,
    Cancelled,
    Failed,
    Unsupported,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Observation<T> {
    pub status: Availability,
    pub record_seq: Option<u64>,
    pub request_seq: Option<u64>,
    pub value: Option<T>,
    pub message: Option<String>,
    pub request_args: Option<Value>,
    pub latest_attempt: Option<Attempt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub status: Availability,
    pub request_seq: u64,
    pub record_seq: Option<u64>,
    pub message: Option<String>,
}

impl<T> Default for Observation<T> {
    fn default() -> Self {
        Self {
            status: Availability::NotCaptured,
            record_seq: None,
            request_seq: None,
            value: None,
            request_args: None,
            latest_attempt: None,
            message: Some("Not captured for this stop revision".into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema_version: u32,
    pub recording: Status,
    pub stop: Stop,
    pub stack: Observation<Stack>,
    /// Captured debugger registers. Legacy replies do not identify the selected
    /// frame; consumers must not relabel them when browsing a stack frame.
    pub registers: Observation<Registers>,
    pub fault: Observation<FaultAnalysis>,
    pub scan_complete: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelinePoint {
    #[serde(default)]
    pub inspection_ns: Option<String>,
    pub seq: u64,
    pub elapsed_ns: String,
    pub label: String,
    pub core_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Timeline {
    #[serde(default)]
    pub supports_investigations: bool,
    pub schema_version: u32,
    pub recording: Status,
    pub start_ns: String,
    pub end_ns: String,
    pub points: Vec<TimelinePoint>,
    pub markers: Vec<Marker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compact_intervals: Vec<CompactInterval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_interval: Option<OpenInterval>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capture_regions: Vec<CaptureRegion>,
    pub warnings: Vec<String>,
}

/// Raw host observation times. Consumers may fold these intervals for presentation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompactInterval {
    pub start_ns: String,
    pub end_ns: String,
    pub kind: CompactIntervalKind,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompactIntervalKind {
    Halted,
    UncapturedRun,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpenInterval {
    pub start_ns: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_since_ns: Option<String>,
    pub kind: CompactIntervalKind,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptureRegion {
    pub start_ns: String,
    pub end_ns: String,
    pub kind: CaptureRegionKind,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRegionKind {
    NoEventsObserved,
    CaptureGap,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordedValue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    #[serde(default)]
    pub frame_level: Option<String>,
    pub seq: u64,
    pub elapsed_ns: String,
    pub op: String,
    pub core_id: Option<String>,
    pub request: Value,
    pub value: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Playback {
    pub schema_version: u32,
    pub recording: Status,
    pub cursor_ns: String,
    pub cursor_seq: u64,
    pub cores: Vec<Stop>,
    pub halted: Vec<Snapshot>,
    pub observations: Vec<RecordedValue>,
    pub samples: Vec<RecordedValue>,
    #[serde(default)]
    pub instruction_traces: Vec<InstructionTrace>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstructionTrace {
    pub seq: u64,
    pub elapsed_ns: String,
    pub session_id: String,
    pub core_id: String,
    pub stop_id: u64,
    pub stage: String,
    /// A growing live stream requires a bounded replay window, unlike an immutable snapshot.
    #[serde(default)]
    pub continuous: bool,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Paths are relative to the session folder, including after export/move.
    pub capture: Option<std::path::PathBuf>,
    pub recording: Option<std::path::PathBuf>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StreamPage {
    pub schema_version: u32,
    pub recording_id: String,
    pub through_seq: u64,
    pub next_after: u64,
    pub has_more: bool,
    pub samples: Vec<RecordedValue>,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkerSource {
    #[schemars(length(min = 1, max = 4096))]
    pub file: String,
    #[schemars(range(min = 1))]
    pub line: u32,
    #[serde(default)]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
}

impl MarkerSource {
    pub fn validate(&self) -> Result<(), String> {
        if self.file.is_empty()
            || self.file.len() > 4096
            || self.file.contains('\0')
            || self.line == 0
            || self.frame.is_some_and(|frame| frame > 127)
        {
            Err("Marker source requires a file path up to 4096 bytes, a positive line and frame 0..127".into())
        } else {
            Ok(())
        }
    }
}

/// A conclusion written by an investigator, anchored separately to a recorded observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Investigation {
    Hypothesis,
    Finding,
    Supports { claim: ClaimReference },
    Challenges { claim: ClaimReference },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaimReference {
    #[schemars(length(min = 32, max = 32))]
    pub marker_id: String,
    pub revision: u64,
    pub record_seq: u64,
}

impl Investigation {
    pub fn claim(&self) -> Option<&ClaimReference> {
        match self {
            Self::Supports { claim } | Self::Challenges { claim } => Some(claim),
            Self::Hypothesis | Self::Finding => None,
        }
    }
}

impl ClaimReference {
    pub fn validate(&self) -> Result<(), String> {
        if self.marker_id.len() != 32 || !self.marker_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            || self.revision == 0 || self.revision > i64::MAX as u64 {
            return Err("A citation requires a saved marker ID and a positive revision".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Marker {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investigation: Option<Investigation>,
    pub id: String,
    pub recording_id: String,
    pub elapsed_ns: String,
    pub record_seq: u64,
    pub core_id: Option<String>,
    #[serde(default)]
    pub source: Option<MarkerSource>,
    pub title: String,
    pub note: String,
    pub author: String,
    pub revision: u64,
    pub created_unix_ns: String,
    pub updated_unix_ns: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Markers {
    pub schema_version: u32,
    pub recording_id: String,
    pub markers: Vec<Marker>,
    pub changed: Option<Marker>,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Marked {
    pub schema_version: u32,
    pub marker: Marker,
}
