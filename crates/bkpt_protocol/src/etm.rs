// SPDX-License-Identifier: GPL-3.0-or-later
//! On-chip rolling ETM history, with explicit offline decoding.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Sink {
    #[default]
    Auto,
    Etf,
    Etr,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Arm {
    #[serde(default)]
    pub decode: AutoDecode,
    /// New directory for the frozen ELF and subsequent snapshots. Never overwritten.
    pub output: PathBuf,
    #[serde(default)]
    pub sink: Sink,
    #[schemars(range(min = 1, max = 4000000000u64))]
    pub cpu_hz: u32,
    /// ETR reservation boundary symbols. Omit both to use catalog defaults.
    #[schemars(
        length(min = 1, max = 64),
        regex(pattern = r"^[A-Za-z_][A-Za-z0-9_]*$")
    )]
    pub buffer_start_symbol: Option<String>,
    #[schemars(
        length(min = 1, max = 64),
        regex(pattern = r"^[A-Za-z_][A-Za-z0-9_]*$")
    )]
    pub buffer_end_symbol: Option<String>,
    /// RISC-V N-Trace only: timestamps in trace messages (default on; about
    /// 20 percent more bytes for cycle-exact time).
    #[serde(default)]
    pub timestamps: Option<bool>,
    /// RISC-V N-Trace only: stop recording when the trace buffer fills instead
    /// of keeping the latest window (default: keep the latest window).
    #[serde(default)]
    pub stop_on_wrap: Option<bool>,
    /// RISC-V N-Trace only: drain the sink continuously while the core runs,
    /// so each stop's history covers everything since the previous stop.
    #[serde(default)]
    pub stream: Option<bool>,
    /// RISC-V N-Trace stream mode: most recent KiB kept (64 to 65536, default 4096).
    #[serde(default)]
    #[schemars(range(min = 64, max = 65536))]
    pub spool_kb: Option<u32>,
    /// RISC-V N-Trace only: live history. The trace is decoded while the core
    /// runs and the recording grows continuously (etm_history events with
    /// stage "live"); stops do not take snapshots.
    #[serde(default)]
    pub live: Option<bool>,
    /// Live history: seconds of history kept in the recording (default 10).
    #[serde(default)]
    #[schemars(range(min = 1, max = 3600))]
    pub keep_seconds: Option<u32>,
    /// Live history: disk budget for the recording in MiB; the oldest history
    /// is pruned to stay within it. 0 or absent: no size limit (the kept
    /// seconds still apply).
    #[serde(default)]
    #[schemars(range(max = 1048576))]
    pub keep_mb: Option<u32>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopTrigger {
    Pause,
    Breakpoint,
    Fault,
    Halt,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutoDecode {
    /// Halt selects every execution stop, including stepping and watchpoints.
    #[serde(default)]
    #[schemars(length(max = 4))]
    pub on: Vec<StopTrigger>,
    pub decoder: Option<PathBuf>,
    pub toolchain_prefix: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// Explicitly arm another rolling window after draining. Never resumes the CPU.
    #[serde(default)]
    pub rearm: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Decode {
    /// Snapshot directory returned by etm.snapshot.
    pub capture: PathBuf,
    /// New directory for the decoded recording. Failed runs retain their raw evidence.
    pub output: PathBuf,
    /// Optional decoder executable; otherwise BKPT_ETM_DECODER or bundled bkpt_capture.
    pub decoder: Option<PathBuf>,
    /// Optional full ARM binutils prefix, for example /tools/bin/arm-none-eabi-.
    pub toolchain_prefix: Option<String>,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Query {
    #[default]
    Calls,
    Branches,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Read {
    /// Decoded recording directory returned by etm.decode.
    pub recording: PathBuf,
    #[serde(default)]
    pub kind: Query,
    #[serde(default)]
    #[schemars(range(max = 9223372036854775807u64))]
    pub after: u64,
    #[serde(default = "limit")]
    #[schemars(range(min = 1, max = 512))]
    pub limit: u32,
}
fn limit() -> u32 {
    100
}

macro_rules! records {
    ($($name:ident { $($field:ident: $ty:ty),* $(,)? })*) => {$ (
        #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
        pub struct $name { $(pub $field: $ty),* }
    )*};
}
// Native.ntrace: RISC-V N-Trace facts (mode, timestamps, filters, stream
// statistics) from the RISC-V owner; absent from the ETM owner's status.
records! {
    FrozenSource { schema_version: u32, core_id: String, capture_id: String, source_revision: u64, image_set: crate::images::ImageSet, image_identities: BTreeMap<String,String>, load_ranges: BTreeMap<String,Vec<[u64;2]>> }
    Sinks { etf: bool, etr: bool }
    Catalog { rev: i32, row: Option<String>, backend: String }
    Source { architecture: String, ap: i32, base: String, idr0: String, idr1: String, idr2: String }
    NativeSink { kind: String, ap: i32, base: String }
    Route { funnel_input: i32, replicator_block_port: i32, verification: Option<String> }
    Buffer { base: String, capacity: u32, bytes_used: u32, rwp: String, wrapped: bool, status: String, mem_error: bool }
    Symbols { start: Option<String>, end: Option<String> }
    Region { start: String, end: String, alignment: u32 }
    Policies { requires_elf_reservation: bool, advanced_override: bool, buffer_symbols: Symbols, allowed_buffer_regions: Vec<Region> }
    Native { schema: u32, owned_cleanup: u32, state: String, frozen: bool, available: bool, cleanup_pending: bool,
        error: Option<String>, sinks: Sinks, catalog: Catalog, source: Source, sink: NativeSink,
        route: Route, buffer: Buffer, policies: Policies, ntrace: Option<serde_json::Value> }
    Status { native: Native, owned: bool, output: Option<PathBuf>, decode: AutoDecode, last_auto: Option<AutoResult> }
    AutoResult { stop_id: u64, stage: String, capture: Option<PathBuf>, recording: Option<PathBuf>, capture_ms: u64, error: Option<crate::Error> }
    HistoryEvent { r#type: crate::results::EventType, event: String, seq: String, session_id: String, scope: crate::Scope, result: AutoResult }
    SnapshotResult { capture: PathBuf, raw_bytes: u64, drained: Option<Native>, rearmed: bool, rearm_error: Option<crate::Error>, recording: Option<PathBuf> }
    DecodeResult { recording: PathBuf, calls: u64, branches: u64, total: u64, decoder: String, metadata: BTreeMap<String,String> }
    Health { stage: String, key: String, value: i64 }
    Call { id: u64, parent: Option<i64>, depth: i64, start: i64, end: i64, function: Option<String>,
        pc: Option<String>, file: Option<String>, line: Option<i64>, site_pc: Option<String>,
        gap_reconstructed: bool, attribution: crate::results::TraceAttribution }
    Branch { id: u64, invocation: i64, position: i64, pc: String, line: Option<i64>, attribution: crate::results::TraceAttribution }
    Page { kind: Query, calls: Vec<Call>, branches: Vec<Branch>, next: u64, has_more: bool,
        metadata: BTreeMap<String,String>, health: Vec<Health>, source: FrozenSource }
}

fn path_ok(path: &std::path::Path) -> bool {
    path.to_str()
        .is_some_and(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
}
fn symbol_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}
pub fn validate_arm(a: &Arm) -> crate::Result<()> {
    if !path_ok(&a.output)
        || a.cpu_hz == 0
        || a.cpu_hz > 4_000_000_000
        || a.buffer_start_symbol.is_some() != a.buffer_end_symbol.is_some()
        || a.buffer_start_symbol
            .iter()
            .chain(&a.buffer_end_symbol)
            .any(|s| !symbol_ok(s))
    {
        return Err(crate::Error::new("bad_arguments", "ETM needs a new UTF-8 output path without controls, cpu_hz 1..4000000000 and either both ETR boundary symbols or neither"));
    }
    validate_auto(&a.decode)
}
pub fn validate_decode(a: &Decode) -> crate::Result<()> {
    if !path_ok(&a.capture)
        || !path_ok(&a.output)
        || a.decoder.as_ref().is_some_and(|p| !path_ok(p))
        || a.toolchain_prefix
            .as_ref()
            .is_some_and(|p| p.is_empty() || p.len() > 240 || p.chars().any(char::is_control))
    {
        return Err(crate::Error::new("bad_arguments", "ETM decode paths must be nonempty UTF-8 without controls; toolchain prefix is at most 240 bytes"));
    }
    Ok(())
}
pub fn validate_read(a: &Read) -> crate::Result<()> {
    if !path_ok(&a.recording) || a.after > i64::MAX as u64 || !(1..=512).contains(&a.limit) {
        return Err(crate::Error::new(
            "bad_arguments",
            "ETM read requires a recording path, nonnegative signed 64-bit cursor and limit 1..512",
        ));
    }
    Ok(())
}

pub fn validate_auto(a: &AutoDecode) -> crate::Result<()> {
    if a.on.len() > 4 || a.on.iter().enumerate().any(|(i, t)| a.on[..i].contains(t)) {
        return Err(crate::Error::new(
            "bad_arguments",
            "Choose distinct ETM triggers from pause, breakpoint, fault and halt",
        ));
    }
    validate_decode(&Decode {
        capture: "capture".into(),
        output: "output".into(),
        decoder: a.decoder.clone(),
        toolchain_prefix: a.toolchain_prefix.clone(),
    })
}
