// SPDX-License-Identifier: GPL-3.0-or-later
//! On-chip rolling ETM history, with explicit offline decoding.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
    /// Clock of the core in Hz, if somebody knows it. Recording does not need it. Without it
    /// nothing says how long something took. `live` counts its seconds with it and needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 4000000000u64))]
    pub cpu_hz: Option<u32>,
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
    /// Arm ETM with the new probe host only: what is recorded, and how much it tells.
    /// `etm.discover` says for each setting whether this core has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    /// Arm ETM with the new probe host only: use trace units that the program or another
    /// tool has left on. They are switched off first and stay off at the end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub take_over: bool,
}

/// What an ETM records, and how much it tells. Without a setting it records every
/// instruction, and nothing else. A place in the program is the name of a function, a source
/// line (`file.c:120`) or an address (`0x08001234`).
///
/// `start_at`, `stop_at`, `only_in` and `trigger` need comparators of the core (DWT).
/// Watchpoints and traced variables use the same ones, and a core has two to eight.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Count the clock cycles, so that times come from the core: true for as many counts as
    /// it can give, or the least number of cycles between two of them. More counts need more
    /// room, so the history gets shorter.
    pub cycles: Option<Cycles>,
    /// Write down the time of the chip: true for now and then, or a number for about every so
    /// many cycles. All cores of a chip use one clock for that, so their histories can be put
    /// side by side. With `cpu_hz`, a core that cannot count cycles gets its times from them.
    pub timestamps: Option<Timestamps>,
    /// Leave out where a function returns to when that is no surprise. Saves room.
    pub return_stack: bool,
    /// Say where every branch goes, also when the ELF shows it. Needs more room.
    pub all_targets: bool,
    /// Hold the core for a moment before something gets lost: 0 never, 3 early. Without it,
    /// an ETMv4 that can do it uses 2, and the others never do it.
    #[schemars(range(max = 3))]
    pub stall: Option<u8>,
    /// Record only this part.
    pub only: Option<Only>,
    /// Record faults also where nothing else is recorded.
    pub always_faults: bool,
    /// Record resets also where nothing else is recorded.
    pub always_resets: bool,
    /// Begin when the core gets to one of these places.
    #[schemars(length(max = 8), inner(length(min = 1, max = 1024)))]
    pub start_at: Vec<String>,
    /// Pause when the core gets to one of these places.
    #[schemars(length(max = 8), inner(length(min = 1, max = 1024)))]
    pub stop_at: Vec<String>,
    /// Record only these parts of the program. What they call is not recorded.
    #[schemars(length(max = 8))]
    pub only_in: Vec<Area>,
    /// Stop the recorder a little after this happens. The core goes on.
    pub trigger: Option<Trigger>,
    /// Registers of the ETM by the name in its manual, for example
    /// `{"TRCCCCTLR":"0x00000100"}`. They count more than the other settings.
    #[schemars(length(max = 32))]
    pub registers: BTreeMap<String, String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Cycles {
    On(bool),
    AtLeast(#[schemars(range(min = 1, max = 4095))] u32),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Timestamps {
    On(bool),
    Every(#[schemars(range(min = 1, max = 65535))] u32),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Only {
    /// Everything but interrupt and fault handlers.
    Program,
    /// Interrupt and fault handlers.
    Interrupts,
}
/// A function, or addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Area {
    Function(#[schemars(length(min = 1, max = 1024))] String),
    Range(Range),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub start: String,
    /// The first address behind it.
    pub end: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    pub on: Access,
    /// A place in the program for `executes`. Otherwise a variable or an address.
    #[schemars(length(min = 1, max = 1024))]
    pub at: String,
    /// How many bytes from there on count, for data. Without it, the whole variable, or four
    /// bytes at an address.
    #[serde(default)]
    #[schemars(range(min = 1))]
    pub bytes: Option<u32>,
    /// How much of the memory is for what comes after it, in percent (default 50). With 0
    /// everything is from before, and with 100 everything is from after it.
    #[serde(default)]
    #[schemars(range(max = 100))]
    pub keep_after: Option<u8>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Executes,
    Reads,
    Writes,
    /// It reads or writes.
    Accesses,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopTrigger {
    Pause,
    Breakpoint,
    Fault,
    Halt,
    /// The recorder has stopped because of the trigger in `settings`, of this core or of one
    /// that shares its trace memory. The core still runs.
    Trigger,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutoDecode {
    /// Halt selects every execution stop, including stepping and watchpoints.
    #[serde(default)]
    #[schemars(length(max = 5))]
    pub on: Vec<StopTrigger>,
    /// How many times `trigger` saves the history (default 10), so that something which
    /// happens all the time does not fill the disk. After that the recorder stays as the next
    /// trigger has left it, and `etm.snapshot` reads it. Arming and `etm.configure` count
    /// from the start again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 1000))]
    pub trigger_limit: Option<u32>,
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
    /// Optional decoder executable; otherwise BKPT_ETM_DECODER or bundled bkpt-capture.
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
/// Whether this core has one of the [`Settings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingSupport {
    pub state: crate::capabilities::Support,
    /// Why it is not there: `hardware`, `vendor_api`, `not_implemented`, `policy` or
    /// `current_state`.
    pub cause: Option<String>,
    pub reason: Option<String>,
    /// The smallest and the largest number for it. For places, how many there can be.
    pub least: Option<u64>,
    pub most: Option<u64>,
}
// Native.ntrace: RISC-V N-Trace facts (mode, timestamps, filters, stream
// statistics) from the RISC-V owner; absent from the ETM owner's status.
// Native.settings and .triggered: only from the new probe host. Triggered means that a
// trigger has stopped the recorder since the last read.
// AutoResult.trigger: true when a trigger has saved it and not a stop. Several of them can have
// the same stop, because a trigger does not halt the core.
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
        route: Route, buffer: Buffer, policies: Policies, ntrace: Option<serde_json::Value>,
        settings: Option<BTreeMap<String, SettingSupport>>, triggered: Option<bool> }
    Status { native: Native, owned: bool, output: Option<PathBuf>, decode: AutoDecode, last_auto: Option<AutoResult>,
        settings: Option<Settings> }
    AutoResult { stop_id: u64, stage: String, capture: Option<PathBuf>, recording: Option<PathBuf>, capture_ms: u64, error: Option<crate::Error>,
        trigger: Option<bool> }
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
        || a.cpu_hz.is_some_and(|hz| hz == 0 || hz > 4_000_000_000)
        || a.buffer_start_symbol.is_some() != a.buffer_end_symbol.is_some()
        || a.buffer_start_symbol
            .iter()
            .chain(&a.buffer_end_symbol)
            .any(|s| !symbol_ok(s))
    {
        return Err(crate::Error::new("bad_arguments", "ETM needs a new UTF-8 output path without controls, cpu_hz 1..4000000000 and either both ETR boundary symbols or neither"));
    }
    if a.live == Some(true) && a.cpu_hz.is_none() {
        return Err(crate::Error::new(
            "bad_arguments",
            "A live history keeps the last seconds and counts them with the clock of the core: give cpu_hz",
        ));
    }
    if let Some(settings) = &a.settings {
        validate_settings(settings)?;
    }
    validate_auto(&a.decode)
}
fn validate_settings(own: &Settings) -> crate::Result<()> {
    let text = |s: &String| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control);
    let is_range = |range: &Range| {
        let at = |s: &str| crate::operations::address(s).ok();
        at(&range.start) < at(&range.end) && at(&range.start).is_some()
    };
    let is_area = |area: &Area| match area {
        Area::Function(name) => text(name),
        Area::Range(range) => is_range(range),
    };
    let is_register = |(name, value): (&String, &String)| {
        let is_name = (1..=32).contains(&name.len());
        is_name
            && name.bytes().all(|b| b.is_ascii_alphanumeric())
            && crate::operations::address(value).is_ok()
    };
    let places = [&own.start_at, &own.stop_at];
    let problem = if matches!(own.cycles, Some(Cycles::AtLeast(n)) if !(1..=4095).contains(&n)) {
        "cycles is true, or a number from 1 to 4095"
    } else if matches!(own.timestamps, Some(Timestamps::Every(n)) if !(1..=65535).contains(&n)) {
        "timestamps is true, or a number from 1 to 65535"
    } else if own.stall.is_some_and(|n| n > 3) {
        "stall is a number from 0 to 3"
    } else if places.iter().any(|all| all.len() > 8) || own.only_in.len() > 8 {
        "start_at, stop_at and only_in have at most 8 entries each"
    } else if !places.iter().all(|all| all.iter().all(text)) {
        "start_at and stop_at need functions, source lines or addresses"
    } else if !own.only_in.iter().all(is_area) {
        "only_in needs functions, or a start and a larger end, each 0x followed by 1..8 hex digits"
    } else if own.trigger.as_ref().is_some_and(|t| !text(&t.at)) {
        "trigger.at needs a function, a source line, a variable or an address"
    } else if own.trigger.as_ref().is_some_and(|t| t.bytes == Some(0)) {
        "trigger.bytes is at least 1"
    } else if own
        .trigger
        .as_ref()
        .is_some_and(|t| t.keep_after > Some(100))
    {
        "trigger.keep_after is a number from 0 to 100"
    } else if own.registers.len() > 32 || !own.registers.iter().all(is_register) {
        "registers has at most 32 names from the manual of the ETM, each with 0x and 1..8 hex digits"
    } else {
        return Ok(());
    };
    Err(crate::Error::new("bad_arguments", problem))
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
    if a.on.len() > 5 || a.on.iter().enumerate().any(|(i, t)| a.on[..i].contains(t)) {
        return Err(crate::Error::new(
            "bad_arguments",
            "Choose distinct ETM triggers from pause, breakpoint, fault, halt and trigger",
        ));
    }
    if a.trigger_limit.is_some_and(|n| !(1..=1000).contains(&n)) {
        return Err(crate::Error::new(
            "bad_arguments",
            "decode.trigger_limit is a number from 1 to 1000",
        ));
    }
    validate_decode(&Decode {
        capture: "capture".into(),
        output: "output".into(),
        decoder: a.decoder.clone(),
        toolchain_prefix: a.toolchain_prefix.clone(),
    })
}
