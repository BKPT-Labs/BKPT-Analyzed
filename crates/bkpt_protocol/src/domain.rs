// SPDX-License-Identifier: GPL-3.0-or-later
//! Trace Domain contracts. A domain is a `.vadomain` descriptor (ViewAlyzer's
//! shared format) that names firmware objects and peripheral registers to
//! observe, how to decode them and which conditions are findings. The engine
//! samples the inputs through the core's live-memory channel and the packaged
//! `bkpt-domain` helper does the decoding and judging. Nothing here names a
//! view or a product.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Sampling choices for one domain. The descriptor supplies the defaults;
/// `domain.plan` reports what a choice disables.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SamplingOptions {
    /// Requested polls per second for every input, 1..1000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 1000))]
    pub rate_hz: Option<f64>,
    /// Inputs not to read. Guards other selected inputs need stay read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub disabled_inputs: Vec<String>,
}

/// `domain.validate`: the descriptor's own text, so the parser can diagnose
/// duplicate keys and syntax with positions.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Validate {
    #[schemars(length(min = 1, max = 1048576))]
    pub text: String,
}

/// `domain.plan`: which inputs, derived values and checks a sampling choice keeps.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// A validated descriptor object, as `domain.validate` returned it.
    pub descriptor: Value,
    #[serde(default)]
    pub options: SamplingOptions,
}

/// `domain.start`: observe a domain on this core.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    /// A validated descriptor object, as `domain.validate` returned it.
    pub descriptor: Value,
    /// ELF for firmware inputs (symbols, rings, structured members) and action
    /// destinations. Omitted: the core's primary loaded image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elf: Option<PathBuf>,
    /// CMSIS-SVD for register inputs and guards. Required when the domain
    /// reads registers; relative paths use the engine working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svd: Option<PathBuf>,
    #[serde(default)]
    pub options: SamplingOptions,
    /// Analysis frames kept for `activity.read`.
    #[serde(default = "history_default")]
    #[schemars(range(min = 1, max = 512))]
    pub history_limit: usize,
}
fn history_default() -> usize {
    256
}

/// `domain.action`: validate or send a typed action the descriptor declares.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Action {
    #[schemars(length(min = 1, max = 4095))]
    pub activity_id: String,
    /// The action's `id` in the descriptor.
    #[schemars(length(min = 1, max = 256))]
    pub action: String,
    /// The typed value as text: a number, a choice value, bytes as hex or UTF-8 text.
    #[schemars(length(max = 1024))]
    pub value: String,
    /// false validates the draft and writes nothing; true sends it once.
    #[serde(default)]
    pub send: bool,
}

/// `domain.validate` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Validation {
    /// The parsed descriptor; pass it to `domain.plan` and `domain.start`.
    pub descriptor: Value,
    /// The descriptor API generation the helper implements.
    pub domain_api: u32,
    pub helper: Helper,
}

/// The packaged analysis helper that answered.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Helper {
    pub name: String,
    pub version: String,
    pub domain_protocol: u32,
    pub domain_api: u32,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PlanInput {
    pub name: String,
    /// `register` or `memory`.
    pub kind: String,
    pub enabled: bool,
    /// Guard registers (`PERIPHERAL.REGISTER`) read before this input.
    pub guards: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PlanDependency {
    pub name: String,
    pub inputs: Vec<String>,
    /// Inputs the options disable; the value cannot be computed while any is listed.
    pub missing: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PlanCheck {
    pub id: String,
    pub name: String,
    pub inputs: Vec<String>,
    pub missing: Vec<String>,
    pub evidence_inputs: Vec<String>,
    pub missing_evidence: Vec<String>,
}
/// `domain.plan` result: the sampling plan a choice produces.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SamplingPlan {
    pub rate_hz: f64,
    pub default_rate_hz: f64,
    pub inputs: Vec<PlanInput>,
    pub derived: Vec<PlanDependency>,
    pub checks: Vec<PlanCheck>,
    /// Guard registers still read for the selected inputs.
    pub required_registers: Vec<String>,
}

/// One declared input and how the engine reads it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Input {
    pub name: String,
    /// `register`, `symbol`, `ring`, `structured` or `unavailable`.
    pub kind: String,
    /// What is read: `PERIPHERAL.REGISTER`, `symbol + offset`, `symbol (N descriptors)`
    /// or `symbol . member path`.
    pub label: String,
    /// Sample type: u8, i8, u16, i16, u32, i32 or f32.
    pub r#type: String,
    /// Resolved start address; absent for structured inputs (walked each read) and unavailable ones.
    pub address: Option<String>,
    pub length: u32,
    pub enabled: bool,
    /// Why the input is not read now; empty while it is.
    pub reason: String,
    pub note: String,
    pub guards: Vec<String>,
    /// Values read so far.
    pub samples: u64,
    /// Observed read rate from the last reads; absent before two reads.
    pub actual_hz: Option<f64>,
}

/// One declared action and whether it can be sent now.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ActionStatus {
    pub id: String,
    pub label: String,
    /// The descriptor's input declaration (type, bounds, choices).
    pub input: Value,
    /// Execution policy in words: what the engine does and does not do for it.
    pub policy: String,
    /// Why it cannot be sent now; empty when it can.
    pub reason: String,
    /// `pending`, `accepted`, `rejected` or `unknown` after a send; absent before one.
    pub status: Option<String>,
    pub message: Option<String>,
}

/// Domain fields of an activity status.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    pub id: String,
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub domain_api: u32,
    pub rate_hz: f64,
    pub elf: PathBuf,
    pub svd: Option<PathBuf>,
    /// `observing` (reading), `paused` (core not running), `partially_available`
    /// (some inputs unavailable), `no_inputs` (every input disabled) or
    /// `unavailable` (nothing can be read; see `error` on the activity).
    pub observation: String,
    pub inputs: Vec<Input>,
    pub plan: SamplingPlan,
    /// The descriptor's `presentation` block, unchanged.
    pub presentation: Option<Value>,
    pub actions: Vec<ActionStatus>,
    /// Findings of this activity, oldest first, at most 1000. A finding that
    /// continues extends its end time rather than repeating.
    pub findings: Vec<Value>,
    /// The latest analysis frame, as published in the activity's samples.
    pub analysis: Option<Frame>,
    pub helper: Helper,
}

/// Decoded values and verdicts for one analysis tick. Times are the
/// activity's monotonic microseconds, the same axis as `host_begin_us`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Frame {
    pub t_us: u64,
    /// Latest decoded value per channel: `{value, label, metadata}`.
    pub values: Value,
    /// Raw input samples read since the previous frame: `{name: [{t_us, value}]}`.
    pub raw: Value,
    /// Derived series points since the previous frame: `{name: [{t_us, value}]}`.
    pub derived: Value,
    /// Each verdict rule: `{id, name, status: ready|collecting|unavailable, missing}`.
    pub rules: Vec<Value>,
    /// Findings active at this tick, with evidence.
    pub findings: Vec<Value>,
    /// Inputs that could not be read this tick, with the reason.
    pub unavailable: Vec<Unavailable>,
    /// Read counts and observed rates of the inputs, as of this tick.
    pub inputs: Vec<InputStat>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Unavailable {
    pub name: String,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InputStat {
    pub name: String,
    pub samples: u64,
    pub actual_hz: Option<f64>,
}

/// `domain.action` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ActionResult {
    pub action: String,
    /// `validated` (nothing written), `accepted`, `rejected` or `unknown`
    /// (the write may have executed; nothing was retried).
    pub status: String,
    pub message: String,
}

pub fn validate_options(options: &SamplingOptions) -> crate::Result<()> {
    if options
        .rate_hz
        .is_some_and(|hz| !hz.is_finite() || !(1.0..=1000.0).contains(&hz))
        || options.disabled_inputs.len() > 64
        || options
            .disabled_inputs
            .iter()
            .any(|name| name.is_empty() || name.len() > 128 || name.chars().any(char::is_control))
    {
        return Err(crate::Error::new(
            "bad_arguments",
            "Domain sampling options take rate_hz 1..1000 and at most 64 input names",
        ));
    }
    Ok(())
}
fn descriptor_ok(descriptor: &Value) -> bool {
    descriptor.is_object()
        && descriptor["id"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 256)
        && serde_json::to_vec(descriptor).is_ok_and(|bytes| bytes.len() <= 1_048_576)
}
fn path_ok(path: Option<&PathBuf>) -> bool {
    path.is_none_or(|p| {
        p.to_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
    })
}
pub fn validate_validate(a: &Validate) -> crate::Result<()> {
    if a.text.is_empty() || a.text.len() > 1_048_576 {
        return Err(crate::Error::new(
            "bad_arguments",
            "Domain validation takes descriptor text of 1..1048576 bytes",
        ));
    }
    Ok(())
}
pub fn validate_plan(a: &Plan) -> crate::Result<()> {
    if !descriptor_ok(&a.descriptor) {
        return Err(crate::Error::new(
            "bad_arguments",
            "Domain plan takes a validated descriptor object with an id, at most 1 MiB",
        ));
    }
    validate_options(&a.options)
}
pub fn validate_start(a: &Start) -> crate::Result<()> {
    if !descriptor_ok(&a.descriptor)
        || !path_ok(a.elf.as_ref())
        || !path_ok(a.svd.as_ref())
        || !(1..=512).contains(&a.history_limit)
    {
        return Err(crate::Error::new(
            "bad_arguments",
            "Domain start takes a validated descriptor object, optional elf and svd paths of at most 4096 bytes and history_limit 1..512",
        ));
    }
    validate_options(&a.options)
}
pub fn validate_action(a: &Action) -> crate::Result<()> {
    if a.activity_id.is_empty()
        || a.activity_id.len() > 4095
        || a.action.is_empty()
        || a.action.len() > 256
        || a.value.len() > 1024
        || a.value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(crate::Error::new(
            "bad_arguments",
            "Domain action takes an activity_id, an action id of at most 256 bytes and a value of at most 1024 bytes",
        ));
    }
    Ok(())
}
