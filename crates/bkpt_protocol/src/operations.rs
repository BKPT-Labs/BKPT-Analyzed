// SPDX-License-Identifier: GPL-3.0-or-later
//! One command directory drives argument decoding, schemas, help and preflight.
use crate::{CloseState, DebugConfig, Error, Request, Result, Script};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordingMark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investigation: Option<crate::recording::Investigation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::recording::MarkerSource>,
    #[serde(default)]
    #[schemars(length(max = 256))]
    pub core_id: Option<String>,
    #[schemars(length(min = 1, max = 256))]
    pub title: String,
    #[serde(default)]
    #[schemars(length(max = 16384))]
    pub note: String,
    #[serde(default)]
    #[schemars(length(max = 128))]
    pub author: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Recover {
    #[serde(default)]
    pub preserve_debug_setup: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceRefresh {
    pub elf: Option<std::path::PathBuf>,
    /// Required when replacing one ELF in a multi-image core.
    pub image_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrameSelect {
    #[schemars(range(max = 127))]
    pub level: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Locals {
    /// Request-local frame; omission retains the legacy selected frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegisterRead {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Disassemble {
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,8}$"))]
    pub start: String,
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,8}$"))]
    pub end: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Children {
    /// Request-local frame in the live core or scope.context_id debugger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
    pub image_id: Option<String>,
    #[schemars(length(min = 1, max = 4095))]
    pub expression: String,
    #[serde(default)]
    #[schemars(range(max = 1000000))]
    pub from: u32,
    #[serde(default = "sixteen")]
    #[schemars(range(min = 1, max = 128))]
    pub limit: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchRange {
    /// Optional little-endian scalar interpretation; size must equal length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#type: Option<crate::inspection::ScalarType>,
    /// User-facing name carried with each sample, including offline recordings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub label: Option<String>,
    /// Requested entry cadence; omitted entries inherit watch.start interval_ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60000))]
    pub interval_ms: Option<u64>,
    /// Read this entry once at each halt and never while the core runs: a
    /// snapshot of the stop. It is read again after a debugger write.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub halted_only: bool,
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,8}$"))]
    pub address: String,
    #[schemars(range(min = 1, max = 64))]
    pub length: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchSymbol {
    /// Requested entry cadence; omitted entries inherit watch.start interval_ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60000))]
    pub interval_ms: Option<u64>,
    /// Read this entry once at each halt and never while the core runs: a
    /// snapshot of the stop. It is read again after a debugger write.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub halted_only: bool,
    /// Optional explicit interpretation, bounded by the ELF object size.
    pub r#type: Option<crate::inspection::ScalarType>,
    /// Exact ELF data symbol, not an expression or a frame-local variable.
    #[schemars(
        length(min = 1, max = 1024),
        regex(pattern = r"^[A-Za-z_][A-Za-z0-9_]*$")
    )]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
    pub image_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SvdRegisters {
    #[schemars(length(min = 1, max = 4096))]
    pub svd: String,
    #[serde(default)]
    #[schemars(length(max = 1024))]
    pub filter: String,
    #[serde(default)]
    #[schemars(range(max = 20000))]
    pub offset: u32,
    #[serde(default = "hundred")]
    #[schemars(range(min = 1, max = 128))]
    pub limit: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchPeripheral {
    /// Requested entry cadence; omitted entries inherit watch.start interval_ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60000))]
    pub interval_ms: Option<u64>,
    /// Read this entry once at each halt and never while the core runs: a
    /// snapshot of the stop. It is read again after a debugger write.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub halted_only: bool,
    /// Optional identity from svd.registers; refuse changed metadata before any read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub svd_identity: Option<String>,
    /// Local CMSIS-SVD file. Relative paths use the engine working directory.
    #[schemars(length(min = 1, max = 4096))]
    pub svd: String,
    #[schemars(length(min = 1, max = 1024))]
    pub peripheral: String,
    /// Exact register name, with dot-separated scalar cluster names if needed.
    #[schemars(length(min = 1, max = 1024))]
    pub register: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("anyOf" = [
    {"required":["ranges"],"properties":{"ranges":{"minItems":1}}},
    {"required":["symbols"],"properties":{"symbols":{"minItems":1}}},
    {"required":["peripherals"],"properties":{"peripherals":{"minItems":1}}},
    {"required":["on_demand"],"properties":{"on_demand":{"const":true}}}
]))]
pub struct WatchStart {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 16))]
    pub ranges: Vec<WatchRange>,
    /// At most 16 entries across ranges, symbols and peripherals together.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 16))]
    pub symbols: Vec<WatchSymbol>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 16))]
    pub peripherals: Vec<WatchPeripheral>,
    /// Zero polls as fast as the probe and other active consumers permit.
    #[serde(default = "hundred")]
    #[schemars(range(min = 0, max = 60000))]
    pub interval_ms: u64,
    /// Transport only: 0 emits individual samples; positive values batch all samples.
    /// Batches also flush at 64 samples or 256 KiB of sample JSON, and on stop.
    #[serde(default)]
    #[schemars(range(min = 0, max = 60000))]
    pub event_interval_ms: u64,
    /// Save every completed sample independently of event delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording: Option<WatchRecording>,
    #[serde(default = "history_default")]
    #[schemars(range(min = 1, max = 512))]
    pub history_limit: usize,
    #[schemars(range(min = 1, max = 86400000))]
    pub duration_ms: Option<u64>,
    #[schemars(range(min = 1, max = 1000000))]
    pub sample_limit: Option<u64>,
    /// Keep polling halted memory (for example peripherals or DMA). Default:
    /// one initial/stop snapshot, then wait for execution to resume.
    #[serde(default)]
    pub sample_while_halted: bool,
    #[serde(default)]
    pub allow_side_effects: bool,
    /// A watch for `watch.read` alone: it may have no entries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_demand: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchRecording {
    /// New JSONL file; parent directory must exist. Existing files are refused.
    pub path: std::path::PathBuf,
    /// Zero retains the complete recording; otherwise stop at this explicit byte budget.
    #[schemars(schema_with = "watch_recording_budget")]
    pub max_bytes: u64,
    /// Accepted only for old callers; never decimates events. Use event_interval_ms.
    #[serde(default, rename = "preview_interval_ms", skip_serializing)]
    #[schemars(skip)]
    pub legacy_preview_interval_ms: Option<u64>,
}
fn watch_recording_budget(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"anyOf":[{"const":0},{"type":"integer","minimum":4096,"maximum":68719476736u64}]})
}
/// A saved ITM/DWT capture to summarize: the capture directory or its recording.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TraceSummary {
    pub recording: std::path::PathBuf,
    /// Sampled addresses and functions listed, hottest first.
    #[serde(default = "sixty_four")]
    #[schemars(range(min = 1, max = 512))]
    pub limit: u32,
}
fn sixty_four() -> u32 {
    64
}
/// One read through the core's running watch, at any core state.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchRead {
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,8}$"))]
    pub address: String,
    #[serde(default = "four")]
    #[schemars(range(min = 1, max = 64))]
    pub length: u32,
    #[serde(default)]
    pub allow_side_effects: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileStart {
    #[serde(default = "hundred")]
    #[schemars(range(min = 20, max = 60000))]
    pub interval_ms: u64,
    #[serde(default = "history_default")]
    #[schemars(range(min = 1, max = 512))]
    pub history_limit: usize,
    #[schemars(range(min = 1, max = 86400000))]
    pub duration_ms: Option<u64>,
    #[schemars(range(min = 1, max = 1000000))]
    pub sample_limit: Option<u64>,
    #[serde(default = "burst_default")]
    #[schemars(range(min = 1, max = 5))]
    pub burst_ms: u32,
}
fn burst_default() -> u32 {
    5
}
fn hundred() -> u64 {
    100
}
fn history_default() -> usize {
    256
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TraceStart {
    /// A new directory. Existing paths are never overwritten.
    pub output: std::path::PathBuf,
    #[schemars(range(min = 1, max = 4000000000u64))]
    pub cpu_hz: u32,
    /// Required for explicit AP endpoints, including a single explicit core.
    #[schemars(range(min = 1, max = 4000000000u64))]
    pub trace_hz: Option<u32>,
    #[serde(default = "swo_default")]
    #[schemars(range(min = 1, max = 50000000))]
    pub swo_hz: u32,
    #[serde(default)]
    #[schemars(range(max = 31))]
    pub itm_port: u32,
    /// Stimulus ports to enable and report as console text, as a 32-bit mask
    /// (bit n is port n). When given it replaces `itm_port`.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub itm_ports: Option<u32>,
    /// Keep the legacy ITM console enabled unless explicitly disabled.
    #[serde(default = "trace_itm_enabled")]
    pub itm_enabled: bool,
    /// Take over an ITM that firmware or another tool left enabled: it is
    /// disabled first and stays disabled when the capture stops. Without this
    /// an ITM found enabled is refused.
    #[serde(default)]
    pub adopt_itm: bool,
    #[serde(default)]
    pub exceptions: bool,
    #[serde(default)]
    #[schemars(length(max = 6))]
    pub counters: Vec<CounterName>,
    #[serde(default)]
    #[schemars(length(max = 4))]
    pub watches: Vec<crate::dwt::Watch>,
    /// DWT periodic PC sampling interval in CPU cycles, a power of two from
    /// 64 to 16384. 0 leaves PC sampling off.
    #[serde(default)]
    #[schemars(range(max = 16384))]
    pub pc_sample_cycles: u32,
    /// ITM local timestamps: 0 for none, or the prescaler 1, 4, 16 or 64.
    #[serde(default = "trace_timestamps")]
    #[schemars(range(max = 64))]
    pub timestamps: u32,
    /// Disable the collection timer and collect until stop. At a recording
    /// limit saving stops and the live capture goes on.
    #[serde(default)]
    pub continuous: bool,
    /// Bounded duration; ignored when continuous is true.
    #[serde(default = "trace_duration")]
    #[schemars(range(min = 100, max = 600000))]
    pub duration_ms: u64,
    #[serde(default = "history_default")]
    #[schemars(range(min = 1, max = 512))]
    pub history_limit: usize,
}
fn trace_itm_enabled() -> bool {
    true
}
fn trace_timestamps() -> u32 {
    1
}
/// Counter order and names ported from BKPT-Debug's hwtrace.ts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CounterName {
    Cpi,
    Exc,
    Sleep,
    Lsu,
    Fold,
    Cyc,
}
impl CounterName {
    pub fn name(self) -> &'static str {
        match self {
            Self::Cpi => "cpi",
            Self::Exc => "exc",
            Self::Sleep => "sleep",
            Self::Lsu => "lsu",
            Self::Fold => "fold",
            Self::Cyc => "cyc",
        }
    }
}
impl TraceStart {
    pub fn hardware(&self) -> bool {
        self.exceptions
            || !self.counters.is_empty()
            || !self.watches.is_empty()
            || self.pc_sample_cycles > 0
    }
    pub fn ports(&self) -> u32 {
        if self.itm_enabled {
            self.itm_ports.unwrap_or(1u32 << self.itm_port)
        } else {
            0
        }
    }
}
fn swo_default() -> u32 {
    2000000
}
fn trace_duration() -> u64 {
    10000
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActivityId {
    #[schemars(length(min = 1, max = 4095))]
    pub activity_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActivityRead {
    #[schemars(length(min = 1, max = 4095))]
    pub activity_id: String,
    #[serde(default)]
    pub after_sequence: u64,
    #[serde(default = "read_default")]
    #[schemars(range(min = 1, max = 128))]
    pub limit: usize,
}
fn read_default() -> usize {
    128
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Initialize {
    pub protocol: ProtocolVersion,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Close {
    /// Omit to use the session configuration's final-state policy.
    #[serde(default)]
    pub after: Option<CloseState>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Continue {
    #[serde(default)]
    pub wait: bool,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupAction {
    Pause,
    Continue,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunGroup {
    pub action: GroupAction,
    /// Omit to select all still-attached cores. An explicit selection is exact.
    #[schemars(length(min = 1, max = 16))]
    pub core_ids: Option<Vec<String>>,
}
impl RunGroup {
    pub fn validate_selection(&self, config: &DebugConfig) -> Result<()> {
        if self.core_ids.as_ref().is_some_and(|ids| {
            ids.iter()
                .any(|id| !config.cores.iter().any(|c| &c.id == id))
        }) {
            return Err(Error::new("bad_arguments", "Unknown group core identity"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunTo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
    pub image_id: Option<String>,
    /// Destination in the forms breakpoint.add accepts.
    #[schemars(length(min = 1, max = 4095))]
    pub location: String,
    #[serde(default)]
    pub wait: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    #[default]
    Over,
    Into,
    Out,
    Insn,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default)]
    pub kind: StepKind,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stack {
    #[serde(default = "sixteen")]
    #[schemars(range(min = 1, max = 128))]
    pub limit: u32,
}
fn sixteen() -> u32 {
    16
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ValueFormat {
    Natural,
    Hexadecimal,
    Decimal,
    Binary,
    Octal,
}
impl ValueFormat {
    pub fn mi(self) -> &'static str {
        match self {
            Self::Natural => "natural",
            Self::Hexadecimal => "hexadecimal",
            Self::Decimal => "decimal",
            Self::Binary => "binary",
            Self::Octal => "octal",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Expression {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<ValueFormat>,
    /// Request-local frame; omission retains the legacy selected frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
    pub image_id: Option<String>,
    #[schemars(length(min = 1, max = 4095))]
    pub expression: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,8}$"))]
    pub address: String,
    #[serde(default = "four")]
    #[schemars(range(min = 1, max = 65536))]
    pub length: u32,
    #[serde(default)]
    pub allow_side_effects: bool,
}
fn four() -> u32 {
    4
}
/// A register context to inspect in place of the live core's, such as the one
/// a blocked RTOS task saved on its stack. Nothing is written to the target.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextOpen {
    /// r0 to r12, sp, lr, pc, xpsr. `null` marks a register the context does not hold.
    #[schemars(length(min = 17, max = 17))]
    pub core: Vec<Option<u32>>,
    /// d0 to d15 as 32 words, low word first, when floating-point state was saved.
    #[serde(default)]
    #[schemars(length(max = 32))]
    pub fp: Vec<Option<u32>>,
    #[serde(default)]
    pub fpscr: Option<u32>,
    /// A name for the context, returned as given.
    #[serde(default)]
    #[schemars(length(max = 64))]
    pub label: Option<String>,
    /// Frames of the backtrace returned with the context.
    #[serde(default = "context_frames")]
    #[schemars(range(min = 1, max = 128))]
    pub frames: u32,
}
fn context_frames() -> u32 {
    48
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextClose {
    #[schemars(length(min = 1, max = 64))]
    pub context_id: String,
}
/// The kernel's task inventory at this halt, read from memory. Nothing is written.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtosTasks {
    /// Also read every task's stack to measure how much of it was ever used.
    /// One read of each stack; off by default because it costs as much as the
    /// inventory itself.
    #[serde(default)]
    pub stack_usage: bool,
    #[serde(default = "rtos_task_limit")]
    #[schemars(range(min = 1, max = 256))]
    pub limit: u32,
}
fn rtos_task_limit() -> u32 {
    64
}
/// Decode the registers a task saved on its stack and open them as a context.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RtosTaskOpen {
    /// The task's address as `rtos.tasks` lists it.
    #[schemars(length(min = 1, max = 10))]
    pub task: String,
    /// Frames of the backtrace returned with the context.
    #[serde(default = "context_frames")]
    #[schemars(range(min = 1, max = 128))]
    pub frames: u32,
}
/// One page of the source files the loaded images were compiled from.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceFiles {
    /// Text the path contains, without regard to case or to the direction of
    /// its separators. Empty lists every file.
    #[serde(default)]
    #[schemars(length(max = 256))]
    pub filter: String,
    #[serde(default)]
    #[schemars(range(max = 100000))]
    pub offset: u32,
    #[serde(default = "two_hundred")]
    #[schemars(range(min = 1, max = 512))]
    pub limit: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Globals {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    /// Text the variable's name contains, case-sensitive. Empty lists the
    /// first `limit` in the debugger's order.
    #[serde(default)]
    #[schemars(length(max = 128))]
    pub filter: String,
    #[serde(default = "two_hundred")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: u32,
}
fn two_hundred() -> u32 {
    200
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpressionWrite {
    /// Resolve, assign and read back in this frame without changing legacy selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
    pub image_id: Option<String>,
    /// One lvalue: a variable, member, element, dereference or `$register`.
    #[schemars(length(min = 1, max = 4095))]
    pub expression: String,
    /// One numeric, boolean or character literal, never an expression.
    #[schemars(length(min = 1, max = 128), regex(pattern = LITERAL_PATTERN))]
    pub value: String,
}
/// The literal rule BKPT Debug applied to edits, with its case-insensitive
/// flag spelled out: schema patterns have no flags. `write_literal` is the
/// runtime form; change both together.
const LITERAL_PATTERN: &str = r"^(?:[+-]?(?:0[xX][0-9a-fA-F]+|0[bB][01]+|(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)[uUlLfF]*|[tT][rR][uU][eE]|[fF][aA][lL][sS][eE]|[nN][uU][lL][lL]|'(?:[^'\\\x00-\x1f\x7f]|\\[^\x00-\x1f\x7f])')$";
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryWrite {
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,8}$"))]
    pub address: String,
    /// Two hex digits per byte in increasing address order: 1 to 4096 bytes.
    #[schemars(length(min = 2, max = 8192), regex(pattern = r"^(?:[0-9a-fA-F]{2})+$"))]
    pub data: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Breakpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
    pub image_id: Option<String>,
    #[schemars(length(min = 1, max = 4095))]
    pub location: String,
    /// The core stays stopped here only while this expression is non-zero.
    /// Comparisons are allowed; assignments and calls are not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 1024))]
    pub condition: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BreakpointCondition {
    #[schemars(regex(pattern = r"^[0-9]+$"))]
    pub number: String,
    /// Absent clears the condition: the breakpoint stops the core on every hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 1024))]
    pub condition: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Number {
    #[schemars(regex(pattern = r"^[0-9]+(\.[0-9]+)?$"))]
    pub number: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    Write,
    Read,
    ReadWrite,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Watchpoint {
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,8}$"))]
    pub address: String,
    /// Bytes watched from `address`, which must be aligned to this size. More
    /// than 4 is one comparator with an address mask, where the core's DWT has
    /// one (Armv7-M); a core without it refuses the watchpoint.
    #[serde(default = "four")]
    #[schemars(range(min = 1, max = 32), extend("enum" = [1, 2, 4, 8, 16, 32]))]
    pub size: u32,
    #[serde(default)]
    pub access: Access,
    /// GDB may read the watched location to report values. Consent is required
    /// until memory-region/SVD access policies are part of the engine.
    #[serde(default)]
    pub allow_side_effects: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FaultClass {
    All,
    Hard,
    Bus,
    Mem,
    Usage,
    State,
    Chk,
    Nocp,
    Int,
    Sf,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FaultConfigure {
    pub classes: Vec<FaultClass>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FaultAnalyze {
    #[serde(default)]
    pub fresh: bool,
}

macro_rules! directory {
    ($(($variant:ident,$name:literal,$args:ty,$scope:literal,$halt:literal,$effect:literal,$description:literal)),* $(,)?)=>{
        #[derive(Debug,Clone,Serialize,Deserialize,JsonSchema)]
        #[serde(tag="op",content="args",deny_unknown_fields)]
        pub enum Operation {$(#[serde(rename=$name)] $variant($args)),*}
        impl Operation {
            pub fn names()->&'static [&'static str] {&[$($name),*]}
            pub fn scope(&self)->&'static str {match self {$(Self::$variant(_)=>$scope),*}}
            pub fn parse(name:&str,args:&Value)->Result<Self> {
                if !Self::names().contains(&name) {return Err(Error::new("unsupported_op",format!("Operation {name} is not implemented")));}
                let args=if args.is_null() {json!({})} else {args.clone()};
                let op:Self=serde_json::from_value(json!({"op":name,"args":args}))
                    .map_err(|e|Error::new("bad_arguments",format!("{name}: {e}")))?;
                op.validate()?;
                Ok(op)
            }
            pub fn arguments(&self)->Value {match self {$(Self::$variant(v)=>serde_json::to_value(v).expect("serializable command arguments")),*}}
        }
        pub fn operations()->Vec<Value> {
            static DIRECTORY:OnceLock<Vec<Value>>=OnceLock::new();
            DIRECTORY.get_or_init(||vec![$(json!({"name":$name,"introduced":"1.0","scope":$scope,
                "requires_session":$scope=="core"||$scope=="target","requires_halt":$halt,
                "effect":$effect,"description":$description,"arguments":schema_for!($args),
                "result":crate::results::result_schema($name).expect("operation needs a result contract")})),*]).clone()
        }
    }
}
pub use crate::domain::{
    Action as DomainAction, Plan as DomainPlan, Start as DomainStart, Validate as DomainValidate,
};
pub use crate::recorder::Start as RecorderStart;
directory!(
    (NtraceCapture, "ntrace.capture", crate::ntrace::Capture, "engine", false, "capture_trace", "Capture real N-Trace through an exclusive external adapter, release hardware, and decode the retained bytes"),
    (NtraceDecode, "ntrace.decode", crate::ntrace::Decode, "engine", false, "write_recording", "Decode a retained N-Trace capture without opening hardware"),
    (BenchStatus, "bench.status", Empty, "engine", false, "none", "Report the bench instrument helper, watches, held resources and queue without starting the helper"),
    (BenchHistory, "bench.history", crate::bench::History, "engine", false, "none", "Read retained bench watch samples or manual readings after a sequence with explicit loss information"),
    (BenchDiscover, "bench.discover", Empty, "engine", false, "enumerate", "Identify connected bench instruments through the bkpt-fw helper; pass timeout_ms up to 60000"),
    (BenchMeasure, "bench.measure", crate::bench::Measure, "engine", false, "read_instrument", "Read one instrument channel quantity once without changing instrument settings"),
    (BenchWatchStart, "bench.watch.start", crate::bench::WatchStart, "engine", false, "sample_instrument", "Read an instrument channel quantity at an interval the engine schedules, or update that watch"),
    (BenchWatchStop, "bench.watch.stop", crate::bench::WatchStop, "engine", false, "stop_acquisition", "Stop one bench watch or all of them; a resource no watch reads is released"),
    (BenchRelease, "bench.release", crate::bench::Release, "engine", false, "release_instrument", "Stop the watches on a resource, or all, and release the instruments now so another application can use them"),
    (DomainValidate, "domain.validate", DomainValidate, "engine", false, "none", "Validate a Trace Domain descriptor without a session or target access"),
    (DomainPlan, "domain.plan", DomainPlan, "engine", false, "none", "Report which inputs, derived values and checks a sampling choice keeps"),
    (DomainStart, "domain.start", DomainStart, "core", false, "sample_memory", "Observe a Trace Domain: sample its inputs while the core runs and publish decoded values and findings"),
    (DomainActionOp, "domain.action", DomainAction, "core", false, "write_memory", "Validate or send a typed action a domain declares"),
    (EtmConfigure, "etm.configure", crate::etm::AutoDecode, "core", true, "configure_trace", "Select automatic snapshot/decode triggers for an armed ETM history session"),
    (EtmDiscover, "etm.discover", Empty, "core", true, "discover_trace", "Discover the instruction trace source of a core, the sinks on the chip and the catalog policy"),
    (EtmArm, "etm.arm", crate::etm::Arm, "core", true, "configure_trace", "Verify firmware, freeze source provenance and arm rolling on-chip history without resuming"),
    (EtmStatus, "etm.status", Empty, "core", true, "inspect", "Read the state of the instruction history and its cleanup ownership"),
    (EtmSnapshot, "etm.snapshot", crate::etm::Snapshot, "core", true, "drain_trace", "Save raw history and frozen source; optionally rearm without resuming"),
    (EtmDisarm, "etm.disarm", Empty, "core", true, "stop_acquisition", "Restore owned ETM registers; failed cleanup remains retryable"),
    (EtmDecode, "etm.decode", crate::etm::Decode, "engine", false, "write_recording", "Decode a retained snapshot offline into a new recording directory"),
    (SymbolsList, "symbols.list", crate::inspection::SymbolsList, "core", false, "none", "List bounded ELF symbols and supported scalar types for one core"),
    (SymbolInfo, "symbol.info", crate::inspection::SymbolInfo, "core", false, "none", "Inspect a named ELF symbol with optional halted value"),
    (ElfMemory, "elf.memory", crate::inspection::ElfMemory, "engine", false, "none", "Report an ELF's flash and RAM use by section, optionally with its linker MAP"),
    (ElfDisassemble, "elf.disassemble", crate::inspection::ElfDisassemble, "engine", false, "none", "Disassemble sorted non-overlapping ranges totaling up to 4096 bytes in a linked ELF without target access"),
    (ElfSymbols, "elf.symbols", crate::inspection::ElfSymbols, "engine", false, "none", "List a bounded page of symbols and supported scalar types from an ELF file without a session or target access"),
    (MemoryResolve, "memory.resolve", crate::inspection::ResolveAddress, "core", false, "none", "Resolve a literal, symbol address, lvalue address or pointer expression"),
    (EtmRecordings, "etm.recordings", crate::etm_catalog::Request, "engine", false, "none", "List persisted ETM recordings under bounded caller-supplied roots without target access"),
    (EtmQuery, "etm.query", crate::etm_query::Request, "engine", false, "none", "Query bounded retained ETM viewports, functions, invocation paths, coverage and frozen-image disassembly"),
    (EtmRead, "etm.read", crate::etm::Read, "engine", false, "none", "Read bounded historical calls or branch PCs with capture health and frozen attribution"),
    (SvdRegisters, "svd.registers", SvdRegisters, "engine", false, "none", "Browse a bounded page of SVD register metadata and sampling decisions without target access"),
    (LicenseStatus, "license.status", Empty, "engine", false, "none", "Check the optional host license without opening hardware"),
    (Wait, "run.wait", Empty, "core", false, "none", "Wait for a halt, or return the current stop, without resuming, pausing or resetting execution"),
    (ContextOpen, "context.open", ContextOpen, "core", true, "inspect", "Open a read-only debugger on saved registers, such as a blocked RTOS task's"),
    (ContextClose, "context.close", ContextClose, "core", false, "none", "End a saved register context"),
    (RtosDetect, "rtos.detect", Empty, "core", false, "none", "Identify the kernel in the loaded images and which RTOS inspection this engine implements for it"),
    (RtosTasks, "rtos.tasks", RtosTasks, "core", true, "inspect", "List the kernel's tasks with state, priority and stack information read from halted memory"),
    (RtosTaskOpen, "rtos.task.open", RtosTaskOpen, "core", true, "inspect", "Decode a task's saved registers from its stack and open them as a read-only context"),
    (SourceFiles, "source.files", SourceFiles, "core", true, "inspect", "List source files of the loaded images"),
    (FrameSelect, "frame.select", FrameSelect, "core", true, "inspection_context", "Select a stack frame and invalidate prior inspection references on this core"),
    (Disassemble, "memory.disassemble", Disassemble, "core", true, "inspect", "Decode a bounded instruction range with opcodes from this core's GDB/ELF"),
    (Children, "variables.children", Children, "core", true, "inspect", "Inspect one bounded page of aggregate children without retaining a GDB variable object"),
    (ProfileStart, "profile.start", ProfileStart, "core", true, "sample_pc", "Verify firmware and start statistical PC sampling with bounded history and optional lifetime limits alongside debugging"),
    (TraceStart, "trace.start", TraceStart, "core", true, "configure_trace", "Verify firmware and start ITM/DWT capture through the shared SWO receiver; bounded by default, explicit continuous mode; does not resume the core"),
    (WatchStart, "watch.start", WatchStart, "core", false, "sample_memory", "Start raw-range, data-symbol or SVD-register sampling with bounded history and optional lifetime limits through the shared native connection"),
    (WatchRead, "watch.read", WatchRead, "core", false, "read_memory", "Read memory now through this core's running watch"),
    (RecorderStart, "recorder.start", RecorderStart, "core", false, "drain_recorder", "Drain a ViewAlyzer recorder RAM buffer through the shared live-memory channel continuously or only at debugger stops and publish the bytes unchanged"),
    (TraceSummary, "trace.summary", TraceSummary, "engine", false, "none", "Summarize a saved ITM/DWT capture without target access"),
    (ActivityList, "activity.list", Empty, "target", false, "none", "List persistent activities and retained-history bounds"),
    (ActivityWait, "activity.wait", ActivityId, "target", false, "none", "Wait for completion or failure without blocking debugging or stopping acquisition on timeout"),
    (ActivityRead, "activity.read", ActivityRead, "target", false, "none", "Read retained samples after a sequence with explicit loss information"),
    (ActivityStop, "activity.stop", ActivityId, "target", false, "stop_acquisition", "Stop one activity without disturbing peer activities or debugger resources"),
    (Restart, "target.restart", Empty, "target", false, "halt_verify_reset_execute", "Verify firmware, reset the target once and apply each core's launch policy"),
    (Recover, "session.recover", Recover, "target", false, "release_reconnect_halt", "Reconnect and verify without resuming; optionally preserve owned debug setup through a confirmed halted release for explicit restoration"),
    (RecoveryStatus, "session.recovery", Empty, "engine", false, "none", "Inspect the retained recovery setup and each restoration outcome, including after failed reconnect"),
    (Restore, "session.restore", Empty, "target", true, "restore_debug_setup", "Verify firmware and explicitly restore preserved breakpoints, watchpoints and fault catch without resuming"),
    (SourceRefresh, "source.refresh", SourceRefresh, "core", true, "verify_symbols", "Verify firmware samples, reload ELF symbols and refresh the current source frame"),
    (FirmwareVerify, "firmware.verify", Empty, "core", true, "inspect", "Compare deterministic ELF signature bytes against target memory"),
    (RunGroup, "run.group", RunGroup, "target", false, "execute_or_halt", "Pause or continue selected cores; report each outcome independently"),
    (DetachCore, "core.detach", Close, "core", false, "halt_release", "Clean and release one core with its requested run/halt policy while preserving peers; omit after to use the session policy"),
    (ProbeList, "probe.list", crate::discovery::ListProbes, "engine", false, "enumerate", "Enumerate connected probes without attaching to a target"),
    (SimulatorProviders, "simulator.providers", Empty, "engine", false, "none", "List the simulator providers this engine can run, for registering a simulator on this machine"),
    (SimulatorInspect, "simulator.inspect", crate::simulator::Inspect, "engine", false, "enumerate", "Run a registered simulator's version and model queries without opening a session"),
    (TargetScan, "target.scan", crate::discovery::Scan, "engine", false, "discovery", "Discover core access paths without target writes; optionally prepare an attach configuration"),
    (
        Initialize,
        "initialize",
        Initialize,
        "engine",
        false,
        "none",
        "Negotiate protocol 1.0 without hardware access"
    ),
    (
        Capabilities,
        "capabilities",
        Empty,
        "engine",
        false,
        "none",
        "List implemented commands and limits"
    ),
    (
        Open,
        "session.open",
        DebugConfig,
        "engine",
        false,
        "attach_or_launch",
        "Attach and halt, or verify firmware and apply explicit launch policies"
    ),
    (
        Status,
        "session.status",
        Empty,
        "target",
        false,
        "none",
        "Read cached target/core state"
    ),
    (RecordingMark, "recording.mark", RecordingMark, "target", false, "write_recording", "Mark this moment in the active session recording with a title and note"),
    (
        Close,
        "session.close",
        Close,
        "engine",
        false,
        "release",
        "Clean resources and release the target with the requested run/halt policy; omit after to use the session policy"
    ),
    (
        Exit,
        "engine.exit",
        Close,
        "engine",
        false,
        "release",
        "Close and exit the engine process"
    ),
    (
        Cores,
        "core.list",
        Empty,
        "target",
        false,
        "none",
        "Read cached per-core state"
    ),
    (
        Resources,
        "core.resources",
        Empty,
        "core",
        true,
        "none",
        "Read which breakpoint and watchpoint comparators of the halted core are in use, and by whom"
    ),
    (
        Continue,
        "run.continue",
        Continue,
        "core",
        true,
        "execute",
        "Resume, optionally waiting for a stop"
    ),
    (
        Pause,
        "run.pause",
        Empty,
        "core",
        false,
        "halt",
        "Interrupt and wait for an observed halt"
    ),
    (
        Step,
        "run.step",
        Step,
        "core",
        true,
        "execute",
        "Step over, into, out or one instruction"
    ),
    (
        RunTo,
        "run.to",
        RunTo,
        "core",
        true,
        "execute",
        "Resume to a location through a temporary hardware breakpoint"
    ),
    (
        Registers,
        "registers.read",
        RegisterRead,
        "core",
        true,
        "inspect",
        "Read core registers at the current stop"
    ),
    (
        Stack,
        "stack.list",
        Stack,
        "core",
        true,
        "inspect",
        "Read a bounded backtrace"
    ),
    (
        Locals,
        "variables.locals",
        Locals,
        "core",
        true,
        "inspect",
        "Read local variable summaries"
    ),
    (
        Globals,
        "variables.globals",
        Globals,
        "core",
        true,
        "inspect",
        "List global and static variables of the loaded images"
    ),
    (
        Expression,
        "expression.read",
        Expression,
        "core",
        true,
        "inspect",
        "Evaluate with target function calls disabled"
    ),
    (
        ExpressionWrite,
        "expression.write",
        ExpressionWrite,
        "core",
        true,
        "write_value",
        "Assign one literal to a variable or register"
    ),
    (
        Memory,
        "memory.read",
        Memory,
        "core",
        true,
        "read_memory",
        "Read raw addresses with explicit side-effect consent"
    ),
    (
        MemoryWrite,
        "memory.write",
        MemoryWrite,
        "core",
        true,
        "write_memory",
        "Write raw bytes and report their readback"
    ),
    (
        Breakpoint,
        "breakpoint.add",
        Breakpoint,
        "core",
        true,
        "debug_resource",
        "Insert a hardware breakpoint"
    ),
    (
        BreakpointCondition,
        "breakpoint.condition",
        BreakpointCondition,
        "core",
        true,
        "debug_resource",
        "Set or clear the condition of a breakpoint"
    ),
    (
        Breakpoints,
        "breakpoint.list",
        Empty,
        "core",
        true,
        "none",
        "List this core's breakpoints"
    ),
    (
        RemoveBreakpoint,
        "breakpoint.remove",
        Number,
        "core",
        true,
        "debug_resource",
        "Remove a breakpoint by native number"
    ),
    (
        Watchpoint,
        "watchpoint.add",
        Watchpoint,
        "core",
        true,
        "debug_resource",
        "Watch an aligned 1, 2 or 4 byte location using hardware"
    ),
    (
        Watchpoints,
        "watchpoint.list",
        Empty,
        "core",
        true,
        "none",
        "List this core's data watchpoints"
    ),
    (
        RemoveWatchpoint,
        "watchpoint.remove",
        Number,
        "core",
        true,
        "debug_resource",
        "Remove a data watchpoint by native number"
    ),
    (
        FaultConfigure,
        "fault.configure",
        FaultConfigure,
        "core",
        true,
        "debug_resource",
        "Set fault vector-catch classes"
    ),
    (
        SecurityRead,
        "security.read",
        Empty,
        "core",
        true,
        "inspect",
        "Observe hardware security state and accessible banked registers while halted"
    ),
    (
        SystemRegisters,
        "registers.system",
        Empty,
        "core",
        true,
        "inspect",
        "Read the selected halted Cortex-M system register bank"
    ),
    (
        FaultAnalyze,
        "fault.analyze",
        FaultAnalyze,
        "core",
        true,
        "inspect",
        "Read what the halted core and its stack tell about a fault"
    ),
);

impl Operation {
    fn validate(&self) -> Result<()> {
        let bad = |message: &str| Err(Error::new("bad_arguments", message));
        match self {
            Self::RecordingMark(a) => {
                if let Some(claim) = a.investigation.as_ref().and_then(|kind| kind.claim()) {
                    claim.validate().map_err(|message| Error::new("bad_arguments", message))?;
                }
                if let Some(source) = &a.source {
                    source
                        .validate()
                        .map_err(|message| Error::new("bad_arguments", message))?;
                }
                if a.core_id
                    .as_ref()
                    .is_some_and(|id| id.is_empty() || id.len() > 256)
                {
                    return Err(Error::new(
                        "bad_arguments",
                        "Marker core ID must contain 1..256 UTF-8 bytes",
                    ));
                }
                if a.title.trim().is_empty()
                    || a.title.len() > 256
                    || a.note.len() > 16384
                    || a.author.len() > 128
                {
                    bad("Marker limits: title 1..256, note 0..16384, author 0..128 UTF-8 bytes")
                } else {
                    Ok(())
                }
            }
            Self::NtraceCapture(a) => crate::ntrace::validate_capture(a),
            Self::NtraceDecode(a) => crate::ntrace::validate_decode(a),
            Self::BenchHistory(a) => crate::bench::validate_history(a),
            Self::BenchMeasure(a) => crate::bench::validate_measure(a),
            Self::BenchWatchStart(a) => crate::bench::validate_watch_start(a),
            Self::BenchWatchStop(a) => crate::bench::validate_watch_stop(a),
            Self::BenchRelease(a) => crate::bench::validate_release(a),
            Self::DomainValidate(a) => crate::domain::validate_validate(a),
            Self::DomainPlan(a) => crate::domain::validate_plan(a),
            Self::DomainStart(a) => crate::domain::validate_start(a),
            Self::DomainActionOp(a) => crate::domain::validate_action(a),
            Self::EtmConfigure(a) => crate::etm::validate_auto(a),
            Self::EtmArm(a) => crate::etm::validate_arm(a),
            Self::EtmDecode(a) => crate::etm::validate_decode(a),
            Self::SymbolsList(a) => crate::inspection::validate_list(a),
            Self::SymbolInfo(a) => crate::inspection::validate_info(a),
            Self::ElfDisassemble(a) => a.validate(),
            Self::ElfSymbols(a) => crate::inspection::validate_file(a),
            Self::ElfMemory(a) => crate::inspection::validate_memory(a),
            Self::MemoryResolve(a) => crate::inspection::validate_address(a),
            Self::EtmRecordings(a) => crate::etm_catalog::validate(a),
            Self::EtmQuery(a) => crate::etm_query::validate(a),
            Self::EtmRead(a) => crate::etm::validate_read(a),
            Self::SvdRegisters(a) => {
                if a.svd.is_empty()
                    || a.svd.len() > 4096
                    || a.svd.chars().any(char::is_control)
                    || a.filter.len() > 1024
                    || a.filter.chars().any(char::is_control)
                    || a.offset > 20000
                    || !(1..=128).contains(&a.limit)
                {
                    bad("SVD listing requires a path of 1..4096 bytes, filter up to 1024 bytes without controls, offset 0..20000 and limit 1..128")
                } else {
                    Ok(())
                }
            }
            Self::TraceStart(a) => {
                if a.output.as_os_str().is_empty()
                    || a.cpu_hz == 0
                    || a.cpu_hz > 4000000000
                    || a.trace_hz.is_some_and(|n| n == 0 || n > 4000000000)
                    || !(1..=50000000).contains(&a.swo_hz)
                    || a.itm_port > 31
                    || a.itm_ports == Some(0)
                    || (!a.itm_enabled && !a.hardware())
                    || a.counters.len() > 6
                    || a.watches.len() > 4
                    || a.watches.iter().any(|w| !w.valid())
                    || a.counters
                        .iter()
                        .enumerate()
                        .any(|(i, c)| a.counters[..i].contains(c))
                    || !(100..=600000).contains(&a.duration_ms)
                    || !(1..=512).contains(&a.history_limit)
                    || !(a.pc_sample_cycles == 0
                        || ((64..=16384).contains(&a.pc_sample_cycles)
                            && a.pc_sample_cycles.is_power_of_two()))
                    || ![0, 1, 4, 16, 64].contains(&a.timestamps)
                {
                    bad("Trace needs a new output directory, positive clocks, ITM port 0..31, an enabled source, unique counters, up to four aligned hexadecimal DWT watches of size 1/2/4 with names at most 47 UTF-8 bytes, a PC sampling interval of 0 or a power of two from 64 to 16384 cycles, timestamps 0/1/4/16/64, duration 100..600000 ms and history 1..512")
                } else {
                    Ok(())
                }
            }
            Self::FrameSelect(a) if a.level > 127 => bad("Frame level must be 0..127"),
            Self::Locals(a) if a.frame.is_some_and(|n| n > 127) => {
                bad("Frame level must be 0..127")
            }
            Self::Registers(a) if a.frame.is_some_and(|n| n > 127) => {
                bad("Frame level must be 0..127")
            }
            Self::Disassemble(a) => {
                let start = address(&a.start)?;
                let end = address(&a.end)?;
                if end <= start || end - start > 4096 {
                    bad("Disassembly range must cover 1..4096 bytes")
                } else {
                    Ok(())
                }
            }
            Self::Children(a) => {
                if a.frame.is_some_and(|n| n > 127) {
                    return bad("Frame level must be 0..127");
                }
                image_id(a.image_id.as_deref())?;
                inspection_expression(&a.expression)?;
                if a.from > 1000000 || !(1..=128).contains(&a.limit) {
                    bad("Children require an offset up to 1000000 and limit 1..128")
                } else {
                    Ok(())
                }
            }
            Self::ProfileStart(a) => {
                if !(20..=60000).contains(&a.interval_ms)
                    || !(1..=512).contains(&a.history_limit)
                    || !(1..=5).contains(&a.burst_ms)
                    || a.duration_ms.is_some_and(|n| !(1..=86400000).contains(&n))
                    || a.sample_limit.is_some_and(|n| !(1..=1000000).contains(&n))
                {
                    bad("Profile requires interval 20..60000 ms, history 1..512, burst 1..5 ms and bounded optional limits")
                } else {
                    Ok(())
                }
            }
            Self::WatchStart(a) => {
                if (a.ranges.len() + a.symbols.len() + a.peripherals.len() == 0 && !a.on_demand)
                    || a.ranges.len() + a.symbols.len() + a.peripherals.len() > 16
                    || a.interval_ms > 60000
                    || a.event_interval_ms > 60000
                    || (a.interval_ms == 0
                        && a.ranges.is_empty()
                        && a.symbols.is_empty()
                        && a.peripherals.is_empty())
                    || !(1..=512).contains(&a.history_limit)
                    || a.duration_ms.is_some_and(|n| !(1..=86400000).contains(&n))
                    || a.sample_limit.is_some_and(|n| !(1..=1000000).contains(&n))
                {
                    return bad("Watch needs 1..16 total ranges/symbols/peripherals (none with on_demand:true), interval 0..60000 ms (0 = maximum rate with entries), history 1..512 and bounded optional duration/sample limits");
                }
                if let Some(recording) = &a.recording {
                    if recording.path.as_os_str().is_empty()
                        || (recording.max_bytes != 0
                            && !(4096..=68719476736).contains(&recording.max_bytes))
                    {
                        return bad("Watch recording requires a new file path and max_bytes 0 (unlimited) or 4096..68719476736");
                    }
                }
                if a.ranges
                    .iter()
                    .map(|r| r.interval_ms)
                    .chain(a.symbols.iter().map(|s| s.interval_ms))
                    .chain(a.peripherals.iter().map(|p| p.interval_ms))
                    .flatten()
                    .any(|ms| !(1..=60000).contains(&ms))
                {
                    return bad("Watch entry intervals must be 1..60000 ms");
                }
                for range in &a.ranges {
                    let start = address(&range.address)?;
                    if range
                        .r#type
                        .is_some_and(|kind| kind.bytes() != range.length)
                        || range.label.as_ref().is_some_and(|label| {
                            label.is_empty() || label.len() > 128 || label.contains('\0')
                        })
                    {
                        return bad("Range scalar size must equal length and label must contain 1..128 bytes");
                    }
                    if !(1..=64).contains(&range.length)
                        || start as u64 + range.length as u64 > 0x1_0000_0000
                    {
                        return bad("Watch ranges require 1..64 bytes without address wrap");
                    }
                }
                for symbol in &a.symbols {
                    image_id(symbol.image_id.as_deref())?;
                    if symbol.name.is_empty()
                        || symbol.name.len() > 1024
                        || !symbol.name.bytes().enumerate().all(|(i, b)| {
                            b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                        })
                    {
                        return bad(
                            "Watch symbols require exact C data-symbol names, not expressions",
                        );
                    }
                }
                for peripheral in &a.peripherals {
                    if peripheral.svd_identity.as_ref().is_some_and(|id| {
                        id.is_empty() || id.len() > 128 || id.chars().any(char::is_control)
                    }) {
                        return bad(
                            "SVD identity must contain 1..128 bytes without control characters",
                        );
                    }
                    if peripheral.svd.is_empty()
                        || peripheral.svd.len() > 4096
                        || peripheral.svd.chars().any(char::is_control)
                    {
                        return bad(
                            "SVD path must contain 1..4096 bytes without control characters",
                        );
                    }
                    for name in [&peripheral.peripheral, &peripheral.register] {
                        if name.is_empty()
                            || name.len() > 1024
                            || name.chars().any(char::is_control)
                        {
                            return bad(
                                "SVD names require 1..1024 bytes without control characters",
                            );
                        }
                    }
                }
                if !a.ranges.is_empty() || !a.symbols.is_empty() {
                    consent(a.allow_side_effects)?;
                }
                Ok(())
            }
            Self::ActivityStop(a) | Self::ActivityWait(a) => bounded_text(&a.activity_id),
            Self::ActivityRead(a) => {
                bounded_text(&a.activity_id)?;
                if !(1..=128).contains(&a.limit) {
                    bad("Read limit must be 1..128")
                } else {
                    Ok(())
                }
            }
            Self::RunGroup(a) => {
                if let Some(ids) = &a.core_ids {
                    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
                    if ids.is_empty() || ids.len() > 16 || unique.len() != ids.len() {
                        return bad("Group selection requires 1..16 distinct core IDs");
                    }
                    for id in ids {
                        bounded_text(id)?;
                    }
                }
                Ok(())
            }
            Self::TargetScan(a) => a.validate(),
            Self::SimulatorInspect(a) => a.validate(),
            Self::Stack(a) if !(1..=128).contains(&a.limit) => bad("limit must be 1..128"),
            Self::Expression(a) => {
                if a.frame.is_some_and(|n| n > 127) {
                    return bad("Frame level must be 0..127");
                }
                image_id(a.image_id.as_deref())?;
                inspection_expression(&a.expression)
            }
            Self::ExpressionWrite(a) => {
                if a.frame.is_some_and(|n| n > 127) {
                    return bad("Frame level must be 0..127");
                }
                image_id(a.image_id.as_deref())?;
                write_target(&a.expression)?;
                write_literal(&a.value)
            }
            Self::Breakpoint(a) => {
                image_id(a.image_id.as_deref())?;
                if let Some(condition) = &a.condition {
                    breakpoint_condition(condition)?;
                }
                bounded_text(&a.location)
            }
            Self::ContextOpen(a) => {
                if a.core.len() != 17 || !(a.fp.is_empty() || a.fp.len() == 32) {
                    return bad("Supply 17 core registers (r0 to r12, sp, lr, pc, xpsr) and either no floating-point words or all 32");
                }
                if a.core[13].is_none() || a.core[15].is_none() {
                    return bad("A register context needs at least its sp and pc");
                }
                if a.label
                    .as_deref()
                    .is_some_and(|l| l.len() > 64 || l.chars().any(char::is_control))
                {
                    return bad("Use a single-line label of at most 64 bytes");
                }
                if !(1..=128).contains(&a.frames) {
                    return bad("Return 1 to 128 frames");
                }
                Ok(())
            }
            Self::ContextClose(a) => {
                if a.context_id.is_empty() || a.context_id.len() > 64 {
                    return bad("Name the context returned by context.open");
                }
                Ok(())
            }
            Self::RtosDetect(_) => Ok(()),
            Self::RtosTasks(a) => {
                if !(1..=256).contains(&a.limit) {
                    return bad("List 1 to 256 tasks");
                }
                Ok(())
            }
            Self::RtosTaskOpen(a) => {
                address(&a.task)?;
                if !(1..=128).contains(&a.frames) {
                    return bad("Return 1 to 128 frames");
                }
                Ok(())
            }
            Self::SourceFiles(a) => {
                if a.filter.len() > 256 || a.filter.contains(['\0', '\r', '\n']) {
                    return bad("Use a single-line path filter of at most 256 bytes");
                }
                if a.offset > 100000 || !(1..=512).contains(&a.limit) {
                    return bad("List 1 to 512 files at an offset up to 100000");
                }
                Ok(())
            }
            Self::Globals(a) => {
                image_id(a.image_id.as_deref())?;
                if a.filter.len() > 128 || a.filter.contains(['\0', '\r', '\n']) {
                    return bad("Use a single-line name filter of at most 128 bytes");
                }
                if !(1..=200).contains(&a.limit) {
                    return bad("List 1 to 200 variables at a time");
                }
                Ok(())
            }
            Self::BreakpointCondition(a) => {
                if a.number.is_empty() || !a.number.bytes().all(|b| b.is_ascii_digit()) {
                    return bad("Invalid breakpoint number");
                }
                match &a.condition {
                    Some(condition) => breakpoint_condition(condition),
                    None => Ok(()),
                }
            }
            Self::RunTo(a) => {
                image_id(a.image_id.as_deref())?;
                bounded_text(&a.location)
            }
            Self::RemoveBreakpoint(a) | Self::RemoveWatchpoint(a) => {
                let parts: Vec<_> = a.number.split('.').collect();
                if parts.len() > 2
                    || parts
                        .iter()
                        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
                {
                    bad("Invalid breakpoint/watchpoint number")
                } else {
                    bounded_text(&a.number)
                }
            }
            Self::Memory(a) => {
                let addr = address(&a.address)?;
                if !(1..=65536).contains(&a.length) || addr as u64 + a.length as u64 > 0x1_0000_0000
                {
                    return bad("Memory length must be 1..65536 without address wrap");
                }
                consent(a.allow_side_effects)
            }
            Self::TraceSummary(a) => {
                if !a.recording.to_str().is_some_and(|s| {
                    !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
                }) || !(1..=512).contains(&a.limit)
                {
                    return bad(
                        "Trace summary requires a recording path of 1..4096 bytes and limit 1..512",
                    );
                }
                Ok(())
            }
            Self::RecorderStart(a) => {
                if a.symbol.is_empty()
                    || a.symbol.len() > 256
                    || !(1..=1000).contains(&a.poll_ms)
                    || !(16..=4096).contains(&a.chunk_bytes)
                    || !(10..=1000).contains(&a.event_interval_ms)
                {
                    return bad("Recorder drain needs a symbol name, poll 1..1000 ms, chunk 16..4096 bytes and event interval 10..1000 ms");
                }
                if a.metadata_checkpoints && a.control_block.is_some() {
                    return bad("Metadata checkpoints require an ELF symbol");
                }
                if let Some(block) = &a.control_block {
                    address(block)?;
                }
                Ok(())
            }
            Self::WatchRead(a) => {
                let addr = address(&a.address)?;
                if !(1..=64).contains(&a.length) || addr as u64 + a.length as u64 > 0x1_0000_0000 {
                    return bad("Watch reads require 1..64 bytes without address wrap");
                }
                consent(a.allow_side_effects)
            }
            Self::MemoryWrite(a) => {
                let addr = address(&a.address)?;
                let bytes = a.data.len() / 2;
                if a.data.len() % 2 != 0
                    || !(1..=4096).contains(&bytes)
                    || !a.data.bytes().all(|b| b.is_ascii_hexdigit())
                    || addr as u64 + bytes as u64 > 0x1_0000_0000
                {
                    return bad("Memory data must be 1..4096 bytes as pairs of hex digits without address wrap");
                }
                Ok(())
            }
            Self::Watchpoint(a) => {
                let addr = address(&a.address)?;
                if ![1, 2, 4, 8, 16, 32].contains(&a.size)
                    || !addr.is_multiple_of(a.size)
                    || addr as u64 + a.size as u64 > 0x1_0000_0000
                {
                    return bad(
                        "Hardware watchpoints require an aligned 1, 2, 4, 8, 16 or 32 byte address range",
                    );
                }
                consent(a.allow_side_effects)
            }
            Self::FaultConfigure(a) if a.classes.len() > 10 => {
                bad("At most 10 fault classes are allowed")
            }
            _ => Ok(()),
        }
    }
}
pub fn image_id(id: Option<&str>) -> Result<()> {
    if id.is_some_and(|s| {
        s.is_empty()
            || s.len() > 64
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    }) {
        Err(Error::new(
            "bad_arguments",
            "image_id requires 1..64 letters, digits, underscore or hyphen",
        ))
    } else {
        Ok(())
    }
}
fn consent(allowed: bool) -> Result<()> {
    if allowed {
        Ok(())
    } else {
        Err(Error::new("unsafe_read","Raw memory access requires allow_side_effects:true until memory/SVD metadata is available"))
    }
}
fn bounded_text(s: &str) -> Result<()> {
    if s.is_empty() || s.len() >= 4096 || s.contains(['\0', '\r', '\n']) {
        Err(Error::new(
            "bad_arguments",
            "Use a nonempty single-line string under 4096 bytes",
        ))
    } else {
        Ok(())
    }
}
pub fn inspection_expression(s: &str) -> Result<()> {
    bounded_text(s)?;
    if s.contains(['=', ';']) || s.contains("++") || s.contains("--") {
        Err(Error::new(
            "bad_arguments",
            "Only side-effect-free inspection expressions are supported",
        ))
    } else {
        Ok(())
    }
}
/// A breakpoint condition is evaluated by the debugger at every hit, so it is
/// a read like any other: comparisons are what it is for, and it can neither
/// assign nor chain statements.
pub fn breakpoint_condition(s: &str) -> Result<()> {
    bounded_text(s)?;
    let refuse = || {
        Err(Error::new(
            "bad_arguments",
            "A breakpoint condition compares values; it cannot assign or chain statements",
        ))
    };
    if s.len() > 1024 || s.contains(';') || s.contains("++") || s.contains("--") {
        return refuse();
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            let previous = if i > 0 { bytes[i - 1] } else { 0 };
            let before = if i > 1 { bytes[i - 2] } else { 0 };
            if bytes.get(i + 1) == Some(&b'=') {
                // ==, and not the tail of an assignment such as `a = = b`.
                i += 2;
                continue;
            }
            // != <= >= compare; <<= and >>= assign.
            let compares = previous == b'!'
                || (previous == b'<' && before != b'<')
                || (previous == b'>' && before != b'>');
            if !compares {
                return refuse();
            }
        }
        i += 1;
    }
    Ok(())
}
/// The same exclusions as a read: the assignment itself is the engine's, so
/// the target cannot carry a second one or a statement separator.
fn write_target(s: &str) -> Result<()> {
    bounded_text(s)?;
    if s.contains(['=', ';']) || s.contains("++") || s.contains("--") {
        Err(Error::new(
            "bad_arguments",
            "Name one variable, element or register to write; the new value goes in value",
        ))
    } else {
        Ok(())
    }
}
/// A written value is one literal, so a write can never evaluate an
/// expression of the caller's. Runtime form of `LITERAL_PATTERN`.
pub fn write_literal(s: &str) -> Result<()> {
    if s.len() <= 128 && literal(s) {
        Ok(())
    } else {
        Err(Error::new(
            "bad_arguments",
            "Enter a numeric, boolean or character literal.",
        ))
    }
}
fn literal(s: &str) -> bool {
    let printable = |c: char| c >= ' ' && c != '\x7f';
    if let Some(body) = s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        let mut chars = body.chars();
        return match (chars.next(), chars.next(), chars.next()) {
            (Some(c), None, None) => c != '\'' && c != '\\' && printable(c),
            (Some('\\'), Some(c), None) => printable(c),
            _ => false,
        };
    }
    let s = s.to_ascii_lowercase();
    if matches!(s.as_str(), "true" | "false" | "null") {
        return true;
    }
    let s = s.strip_prefix(['+', '-']).unwrap_or(&s);
    let digits = |s: &str, radix: u32| s.chars().take_while(|c| c.is_digit(radix)).count();
    let rest = if let Some(hex) = s.strip_prefix("0x") {
        match digits(hex, 16) {
            0 => return false,
            n => &hex[n..],
        }
    } else if let Some(binary) = s.strip_prefix("0b") {
        match digits(binary, 2) {
            0 => return false,
            n => &binary[n..],
        }
    } else {
        let whole = digits(s, 10);
        let mut rest = &s[whole..];
        if let Some(fraction) = rest.strip_prefix('.') {
            let n = digits(fraction, 10);
            if whole == 0 && n == 0 {
                return false;
            }
            rest = &fraction[n..];
        } else if whole == 0 {
            return false;
        }
        if let Some(exponent) = rest.strip_prefix('e') {
            let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            match digits(exponent, 10) {
                0 => return false,
                n => rest = &exponent[n..],
            }
        }
        rest
    };
    rest.bytes().all(|b| b"ulf".contains(&b))
}
pub fn address(s: &str) -> Result<u32> {
    let value = s
        .strip_prefix("0x")
        .filter(|v| !v.is_empty() && v.len() <= 8 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            Error::new(
                "bad_arguments",
                "Address must be 0x followed by 1..8 hex digits",
            )
        })?;
    u32::from_str_radix(value, 16)
        .map_err(|_| Error::new("bad_arguments", "Invalid Cortex-M address"))
}
impl Request {
    pub fn normalized(&self) -> Result<Self> {
        self.deadline_ms()?;
        let operation = Operation::parse(&self.op, &self.args)?;
        if operation.scope() != "core"
            && (self.scope.is_some() || self.expected_state_revision.is_some())
        {
            return Err(Error::new(
                "bad_arguments",
                "Only core operations accept scope or state preconditions",
            ));
        }
        if let Some(scope) = &self.scope {
            bounded_text(&scope.core_id)?;
        }
        let mut request = self.clone();
        request.args = operation.arguments();
        Ok(request)
    }
}
impl Script {
    pub fn validate(&self, config: &DebugConfig) -> Result<()> {
        if self.script_version != 1 || self.steps.len() > 1000 {
            return Err(Error::new(
                "bad_arguments",
                "Script version must be 1 with at most 1000 steps",
            ));
        }
        for (i, step) in self.steps.iter().enumerate() {
            let request = Request {
                id: format!("step-{i}"),
                op: step.op.clone(),
                args: step.args.clone(),
                scope: step.scope.clone(),
                expected_state_revision: None,
                timeout_ms: step.timeout_ms,
            };
            request.normalized()?;
            if let Operation::RunGroup(group) = Operation::parse(&step.op, &step.args)? {
                group.validate_selection(config)?;
            }
            if [
                "initialize",
                "session.open",
                "session.close",
                "engine.exit",
                "probe.list",
                "target.scan",
                "session.recover",
                "session.restore",
            ]
            .contains(&step.op.as_str())
            {
                return Err(Error::new(
                    "bad_arguments",
                    "A script cannot change its enclosing session lifecycle",
                ));
            }
            if Operation::parse(&step.op, &step.args)?.scope() == "core" {
                match &step.scope {
                    Some(scope) if !config.cores.iter().any(|c| c.id == scope.core_id) => {
                        return Err(Error::new(
                            "bad_arguments",
                            format!("Unknown script core {}", scope.core_id),
                        ))
                    }
                    None if config.cores.len() != 1 => {
                        return Err(Error::new(
                            "bad_arguments",
                            "Multicore script operations require scope.core_id",
                        ))
                    }
                    _ => {}
                }
            }
            if let Some(expect) = &step.expect {
                if !expect.path.is_empty() && !expect.path.starts_with('/') {
                    return Err(Error::new(
                        "bad_arguments",
                        "Expectation path must be a JSON Pointer",
                    ));
                }
                let mut chars = expect.path.chars();
                while let Some(c) = chars.next() {
                    if c == '~' && !matches!(chars.next(), Some('0' | '1')) {
                        return Err(Error::new("bad_arguments", "Invalid JSON Pointer escape"));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schemas_defaults_and_runtime_validation_share_the_directory() {
        assert_eq!(
            Operation::parse("run.step", &json!({}))
                .unwrap()
                .arguments(),
            json!({"kind":"over"})
        );
        assert!(Operation::parse("run.step", &json!({"kind":"teleport"})).is_err());
        assert!(Operation::parse("registers.read", &json!({"typo":true})).is_err());
        assert!(Operation::parse("stack.list", &json!({"limit":129})).is_err());
        assert!(Operation::parse("breakpoint.remove", &json!({"number":".."})).is_err());
        assert_eq!(operations().len(), Operation::names().len());
        assert!(operations().iter().all(|o| o["arguments"].is_object()));
    }
    #[test]
    fn breakpoint_conditions_compare_and_never_assign() {
        for condition in [
            "counter == 5",
            "a != b",
            "x <= 3 && y >= 4",
            "(flags & 0x10) != 0",
            "ptr->len > 16",
            "a<<2 == 8",
            "a >> 1 >= 2",
            "!done",
            "table[3].state == RUNNING",
        ] {
            assert!(breakpoint_condition(condition).is_ok(), "{condition}");
        }
        for condition in [
            "",
            "a = 1",
            "a += 1",
            "a <<= 1",
            "a >>= 2",
            "a == 1; b",
            "i++",
            "--i",
            "a |= 2",
            "a ^= b",
            "x = y == z",
            "a\nb",
        ] {
            assert!(breakpoint_condition(condition).is_err(), "{condition}");
        }
        assert!(breakpoint_condition(&format!("a == {}", "1".repeat(1019))).is_ok());
        assert!(breakpoint_condition(&format!("a == {}", "1".repeat(1020))).is_err());
        let add = |args| Operation::parse("breakpoint.add", &args);
        assert!(add(json!({"location":"main","condition":"n > 3"})).is_ok());
        assert!(add(json!({"location":"main","condition":"n = 3"})).is_err());
        assert!(add(json!({"location":"main","condition":""})).is_err());
        let set = |args| Operation::parse("breakpoint.condition", &args);
        assert!(set(json!({"number":"4","condition":"n > 3"})).is_ok());
        assert!(set(json!({"number":"4"})).is_ok());
        assert!(set(json!({"number":"4.1","condition":"n > 3"})).is_err());
        assert!(set(json!({"number":"4","condition":"n = 3"})).is_err());
    }
    #[test]
    fn writes_take_one_literal_and_a_bounded_range() {
        for value in [
            "5", "-3", "+7", "0x1F", "0XfFuL", "0b101", "1.5", ".5", "1.", "1e5", "1.5E-3f",
            "10UL", "1f", "true", "FALSE", "Null", "'a'", "'\\n'", "'\\''", "'\\\\'",
        ] {
            assert!(write_literal(value).is_ok(), "{value}");
        }
        for value in [
            "", "counter", "1+1", "f()", "0x", "0b2", "1e", "1e+", ".", "--5", " 5", "5 ", "5;",
            "x=1", "true1", "'ab'", "''", "'''", "'\\'", "'\\x41'", "'\n'", "0x1g", "1.2.3",
        ] {
            let error = write_literal(value).unwrap_err();
            assert_eq!(
                error.message, "Enter a numeric, boolean or character literal.",
                "{value}"
            );
        }
        assert!(write_literal(&"1".repeat(128)).is_ok());
        assert!(write_literal(&"1".repeat(129)).is_err());
        let write = |expression: &str| {
            Operation::parse(
                "expression.write",
                &json!({"expression":expression,"value":"1"}),
            )
        };
        for target in ["counter", "$pc", "table[2].field", "*pointer"] {
            assert!(write(target).is_ok(), "{target}");
        }
        for target in ["a=b", "a;b", "a++", "--a", "a\nb", "a\0b", ""] {
            assert!(write(target).is_err(), "{target}");
        }
        let memory = |address: &str, data: &str| {
            Operation::parse("memory.write", &json!({"address":address,"data":data}))
        };
        assert!(memory("0xffffffff", "00").is_ok());
        assert!(memory("0x0", &"ab".repeat(4096)).is_ok());
        for (address, data) in [
            ("0xffffffff", "0000"),
            ("0x20000000", ""),
            ("0x20000000", "abc"),
            ("0x20000000", "zz"),
            ("0x0", &"ab".repeat(4097)),
            ("20000000", "00"),
        ] {
            assert!(memory(address, data).is_err(), "{address} {}", data.len());
        }
        assert_eq!(
            Operation::parse("run.to", &json!({"location":"main"}))
                .unwrap()
                .arguments(),
            json!({"location":"main","wait":false})
        );
        assert!(Operation::parse("run.to", &json!({"location":""})).is_err());
    }
    #[test]
    fn watch_ranges_and_raw_reads_require_explicit_consent() {
        let mut range =
            json!({"address":"0x20000000","length":4,"type":"u32","label":"RTOS activity"});
        assert!(Operation::parse(
            "watch.start",
            &json!({"ranges":[range.clone()],"allow_side_effects":true})
        )
        .is_ok());
        for invalid in [json!("u64"), json!("u8")] {
            range["type"] = invalid;
            assert!(Operation::parse(
                "watch.start",
                &json!({"ranges":[range.clone()],"allow_side_effects":true})
            )
            .is_err());
        }
        range["type"] = json!("u32");
        for invalid in [json!(""), json!("x".repeat(129)), json!("bad\0label")] {
            range["label"] = invalid;
            assert!(Operation::parse(
                "watch.start",
                &json!({"ranges":[range.clone()],"allow_side_effects":true})
            )
            .is_err());
        }
        for (address, size) in [
            ("0x20000001", 2),
            ("0x20000000", 3),
            ("0x100000000", 1),
            ("0x20000004", 8),
            ("0x20000010", 32),
            ("0x20000000", 64),
        ] {
            assert!(Operation::parse(
                "watchpoint.add",
                &json!({"address":address,"size":size,"allow_side_effects":true})
            )
            .is_err());
        }
        for (address, size) in [("0x20000008", 8), ("0x20000010", 16), ("0xffffffe0", 32)] {
            assert!(Operation::parse(
                "watchpoint.add",
                &json!({"address":address,"size":size,"allow_side_effects":true})
            )
            .is_ok());
        }
        assert!(Operation::parse("watchpoint.add", &json!({"address":"0x20000000"})).is_err());
        assert!(Operation::parse(
            "memory.read",
            &json!({"address":"0xffffffff","length":2,"allow_side_effects":true})
        )
        .is_err());
    }
}
