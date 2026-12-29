// SPDX-License-Identifier: GPL-3.0-or-later
//! Client-independent retained ETM queries. IDs use the native zero-based domain.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Part {
    Summary,
    Functions,
    NodesWindow,
    Children,
    Invocation,
    FirstInvocation,
    Stack,
    Branches,
    TaskSlices,
    TaskSwitches,
    VaEvents,
    Anchors,
    /// The time generator of the chip, as the core heard it. Cores that hear the same one can
    /// be put side by side with it.
    Timestamps,
    LineCoverage,
    Edges,
    StaticEdges,
    InterruptStats,
    Disassembly,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub recording: PathBuf,
    pub part: Part,
    #[serde(default)]
    #[schemars(range(max = 10000000))]
    pub offset: u32,
    #[serde(default = "page_size")]
    #[schemars(range(min = 1, max = 512))]
    pub limit: u32,
    #[schemars(range(max = 9007199254740991u64))]
    pub start: Option<u64>,
    #[schemars(range(max = 9007199254740991u64))]
    pub end: Option<u64>,
    #[schemars(range(min = 64, max = 4096))]
    pub pixels: Option<u32>,
    #[schemars(range(max = 1024))]
    pub max_depth: Option<u32>,
    #[schemars(range(max = 2147483647))]
    pub invocation: Option<u32>,
    #[schemars(range(max = 2147483647))]
    pub function: Option<u32>,
    #[schemars(length(min = 1, max = 2048))]
    pub file: Option<String>,
    pub pc: Option<u32>,
    pub toolchain_prefix: Option<String>,
}
fn page_size() -> u32 {
    512
}
pub fn validate(a: &Request) -> crate::Result<()> {
    let bad = || {
        crate::Error::new("bad_arguments", "ETM query needs bounded native IDs, offset <=10000000, limit 1..512; nodes-window needs 0<=start<end<=2^53-1, pixels 64..4096, max_depth <=1024; invocation/function/file/pc are required by their respective parts")
    };
    let path = a.recording.to_str().ok_or_else(bad)?;
    if path.is_empty()
        || path.len() > 4096
        || path.chars().any(char::is_control)
        || a.offset > 10_000_000
        || !(1..=512).contains(&a.limit)
        || a.start
            .into_iter()
            .chain(a.end)
            .any(|v| v > 9_007_199_254_740_991)
        || a.pixels.is_some_and(|v| !(64..=4096).contains(&v))
        || a.max_depth.is_some_and(|v| v > 1024)
        || a.invocation
            .into_iter()
            .chain(a.function)
            .any(|v| v > i32::MAX as u32)
        || a.file
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 2048 || s.chars().any(char::is_control))
        || a.toolchain_prefix
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 240 || s.chars().any(char::is_control))
    {
        return Err(bad());
    }
    match a.part {
        Part::NodesWindow if !matches!((a.start,a.end), (Some(s),Some(e)) if e>s) => Err(bad()),
        Part::Children | Part::Invocation | Part::Stack | Part::Branches
            if a.invocation.is_none() =>
        {
            Err(bad())
        }
        Part::FirstInvocation if a.function.is_none() => Err(bad()),
        Part::LineCoverage if a.file.is_none() => Err(bad()),
        Part::Disassembly if a.pc.is_none() => Err(bad()),
        _ => Ok(()),
    }
}

macro_rules! records {
    ($($name:ident { $($field:ident: $ty:ty),* $(,)? })*) => {$ (
        #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all="camelCase", deny_unknown_fields)]
        pub struct $name { $(pub $field: $ty),* }
    )*};
}
records! {
    Meta { format: String, version: u32, unit: String, cpu_hz: u64, total: u64,
        branches_recorded: bool, has_va: bool, elf: Option<String>, elf_sha256: Option<String>,
        capture_source: Option<String>, src_prefix: Option<String>, decoder: Option<String>,
        traceck_hz: Option<u64>, pcwalk: Option<bool>, rtos: Option<String>, timebase: Option<String>,
        capture_seconds: Option<f64>, snapshot_wrapped: Option<bool>, va_cpu_hz: Option<u64>,
        schema_va: Option<u64>, va_cycle_base: Option<u64>, has_dwt: Option<bool>, dwt_watches: Option<BTreeMap<String,String>> }
    Summary { path: PathBuf, name: String, invocations: u64, functions: u64, max_depth: u32, t0: u64, t1: u64, warning: Option<String> }
    Invocation { id: i32, r#fn: i32, parent: i32, depth: u32, t0: u64, t1: u64,
        site_pc: u32, site_file: String, site_line: i64, kind: u8, gap_reconstructed: bool }
    Branch { invocation: i32, t: u64, pc: u32, line: i64 }
    TaskSlice { thread: String, t0: u64, t1: u64 }
    TaskSwitch { t: u64, pc: u32, r#fn: i32 }
    Anchor { atom: u64, cycle: u64 }
    // The value is a decimal number of up to 64 bits, so a text.
    Timestamp { t: u64, value: String }
    LineHits { line: i64, hits: u64 }
    Edge { caller: i32, callee: i32, count: u64 }
    Interrupt { r#fn: i32, count: u64, total: u64, min_dur: u64, max_dur: u64, first_t: u64, last_t: u64 }
    VaEvent { id: u64, t_cycles: u64, t_atoms: Option<u64>, kind: String, start_end: i32,
        obj_name: String, obj_ns: String, value_i: Option<i64>, value_f: Option<f64>, text: String, obj_va_id: i64 }
    Instruction { address: u32, function: String, offset: u32, instruction: String, opcodes: String }
    Page { offset: u32, count: u32, done: bool, next_offset: Option<u32> }
    Window { start: u64, end: u64, pixels: u32, source_count: u32, returned: u32, decimated: bool,
        // Positions in the window where trace was lost (<=2048;
        // absent for recordings without gap marks).
        gaps: Option<Vec<u64>> }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Nodes {
    #[schemars(length(max = 8192))]
    pub id: Vec<i32>,
    #[schemars(length(max = 8192))]
    pub r#fn: Vec<i32>,
    #[schemars(length(max = 8192))]
    pub parent: Vec<i32>,
    #[schemars(length(max = 8192))]
    pub depth: Vec<u32>,
    #[schemars(length(max = 8192))]
    pub t0: Vec<u64>,
    #[schemars(length(max = 8192))]
    pub t1: Vec<u64>,
    #[schemars(length(max = 8192))]
    pub kind: Vec<u8>,
    #[schemars(length(max = 8192))]
    pub weight: Vec<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Function {
    pub id: i32,
    pub name: String,
    pub pc: u32,
    pub size: u32,
    pub file: String,
    pub line: i64,
    pub calls: u64,
    #[serde(rename = "self")]
    pub self_time: u64,
    pub incl: u64,
    pub kind: u8,
    pub exc_num: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Row {
    Function(Function),
    Invocation(Invocation),
    Branch(Branch),
    TaskSlice(TaskSlice),
    TaskSwitch(TaskSwitch),
    Anchor(Anchor),
    Timestamp(Timestamp),
    LineHits(LineHits),
    Edge(Edge),
    Interrupt(Interrupt),
    VaEvent(VaEvent),
    Instruction(Instruction),
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub part: Part,
    /// False distinguishes absent recording features from an observed empty set.
    pub supported: bool,
    pub reason: Option<String>,
    pub source: crate::etm::FrozenSource,
    pub metadata: BTreeMap<String, String>,
    #[schemars(length(max = 256))]
    pub health: Vec<crate::etm::Health>,
    pub meta: Option<Meta>,
    pub summary: Option<Summary>,
    /// Lists contain <=512 rows; an ancestor stack may contain <=1025.
    #[schemars(length(max = 1025))]
    pub rows: Vec<Row>,
    pub value: Option<Invocation>,
    pub nodes: Option<Nodes>,
    pub window: Option<Window>,
    pub page: Option<Page>,
}
