// SPDX-License-Identifier: GPL-3.0-or-later
//! Bench instrument contracts, ported from the Toolkit's protocol crate. The
//! engine keeps one `bkpt-fw bench serve`
//! helper for session-less instrument reads: one-shot measurements, discovery
//! and watches the engine schedules itself. `bkpt-fw` stays the validator of
//! instruments, channels and quantities; the engine checks only shape and size.
use crate::results::EventType;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Version of the `bench.*` contract, reported by `bench.status`.
pub const SCHEMA: &str = "bkpt.bench-engine/1";
/// Session protocol the helper must greet with.
pub const SESSION_SCHEMA: &str = "bkpt.bench-session/1";
pub const MAX_WATCHES: usize = 16;
pub const MIN_INTERVAL_MS: u64 = 100;
pub const MAX_INTERVAL_MS: u64 = 30_000;
pub const MAX_FAILURE_LIMIT: u32 = 10;
/// Retained watch samples, all watches together.
pub const SAMPLE_RING: usize = 4096;
/// Retained manual readings, kept apart so watch ticks never push them out.
pub const READING_RING: usize = 256;
/// Manual jobs (discover, measure, release) that may wait behind the one in flight.
pub const QUEUE_LIMIT: usize = 8;
pub const HISTORY_LIMIT: u32 = 512;

/// Who asked for a read or a watch. Echoed, never interpreted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Requester {
    pub kind: RequesterKind,
    #[schemars(length(min = 1, max = 128))]
    pub id: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequesterKind {
    Human,
    Agent,
    Ci,
    Client,
}

/// `bench.measure`: one reading. A watch holding the resource lends its open
/// connection; otherwise the helper opens, reads and closes.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    /// The instrument ID `bench.discover` reported.
    #[schemars(length(min = 1, max = 2048))]
    pub instrument: String,
    /// Its VISA resource address.
    #[schemars(length(min = 1, max = 2048))]
    pub resource: String,
    #[schemars(length(min = 1, max = 2048))]
    pub channel: String,
    /// A quantity the channel lists, such as `frequency`; `bkpt-fw` checks it.
    #[schemars(regex(pattern = r"^[a-z0-9_]{1,32}$"))]
    pub quantity: String,
    /// Caller's label for where the probe is placed; echoed on the reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"^[A-Za-z0-9._:-]{1,128}$"))]
    pub placement_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<Requester>,
}

/// `bench.watch.start`: read one channel quantity again and again. The same
/// instrument, channel and quantity again updates only that watch's
/// `interval_ms` and `placement_tag`; its resource, failure limit and
/// requester stay as first started.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchStart {
    #[schemars(length(min = 1, max = 2048))]
    pub instrument: String,
    #[schemars(length(min = 1, max = 2048))]
    pub resource: String,
    #[schemars(length(min = 1, max = 2048))]
    pub channel: String,
    #[schemars(regex(pattern = r"^[a-z0-9_]{1,32}$"))]
    pub quantity: String,
    /// Time from one read's start to the next.
    #[serde(default = "interval_default")]
    #[schemars(range(min = 100, max = 30000))]
    pub interval_ms: u64,
    /// Consecutive failed reads after which the watch stops reading and stays `failed`.
    #[serde(default = "failure_limit_default")]
    #[schemars(range(min = 1, max = 10))]
    pub failure_limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"^[A-Za-z0-9._:-]{1,128}$"))]
    pub placement_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<Requester>,
}
/// An optional field that, when present, must hold a value: a `null` is
/// refused rather than read as absent.
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}
fn interval_default() -> u64 {
    500
}
fn failure_limit_default() -> u32 {
    3
}

/// `bench.watch.stop`: name exactly one of `watch_id` or `all:true`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchStop {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "String", length(min = 1, max = 64))]
    pub watch_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "bool")]
    pub all: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    /// Watch reads, failed ones included.
    #[default]
    Samples,
    /// Successful `bench.measure` readings.
    Readings,
}

/// `bench.history`: one page of retained samples after a sequence.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct History {
    #[serde(default)]
    pub stream: Stream,
    /// Only this watch's samples.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "String", length(min = 1, max = 64))]
    pub watch_id: Option<String>,
    #[serde(default)]
    pub after_sequence: u64,
    #[serde(default = "history_default")]
    #[schemars(range(min = 1, max = 512))]
    pub limit: u32,
}
fn history_default() -> u32 {
    128
}

/// `bench.release`: stop the watches on a resource and release it now; with no
/// resource, stop every watch, release everything and close the helper.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Release {
    /// Omitted: every resource. A null resource is refused.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "String", length(min = 1, max = 2048))]
    pub resource: Option<String>,
}

// ---------------------------------------------------------------- results

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HelperStateName {
    Stopped,
    Starting,
    Ready,
    Failed,
}

/// The one `bkpt-fw bench serve` process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Helper {
    pub state: HelperStateName,
    /// The executable `BKPT_FW`, the engine's folder or `PATH` gave; null when none was found.
    pub path: Option<String>,
    pub session_schema: String,
    /// Starts after the engine ended a failed helper.
    pub restarts: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Measure,
    Watch,
    Discover,
    Release,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Queue {
    pub in_flight: Option<JobKind>,
    pub waiting: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Range {
    pub min: u64,
    pub max: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Limits {
    pub watches: u32,
    pub interval_ms: Range,
    pub samples: u32,
    pub readings: u32,
    pub queue: u32,
}
impl Limits {
    pub fn current() -> Self {
        Self {
            watches: MAX_WATCHES as u32,
            interval_ms: Range {
                min: MIN_INTERVAL_MS,
                max: MAX_INTERVAL_MS,
            },
            samples: SAMPLE_RING as u32,
            readings: READING_RING as u32,
            queue: QUEUE_LIMIT as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchState {
    Scheduled,
    Reading,
    Backoff,
    Failed,
    Stopped,
}

/// One watch as the engine schedules it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Watch {
    pub watch_id: String,
    /// Raised by every update through `bench.watch.start`.
    pub revision: u64,
    pub instrument: String,
    pub resource: String,
    pub channel: String,
    pub quantity: String,
    pub interval_ms: u64,
    pub state: WatchState,
    pub placement_tag: Option<String>,
    pub requester: Option<Requester>,
    /// Samples published, failed reads included.
    pub samples: u64,
    pub last_sequence: Option<u64>,
    pub consecutive_failures: u32,
    pub failure_limit: u32,
    pub last_error: Option<String>,
    /// Smoothed time between successful samples; null until two arrive.
    pub reached_period_ms: Option<f64>,
    /// The reached period exceeds 1.25 times the interval.
    pub behind: bool,
    /// Until the next read is due; null when the watch is not waiting to read.
    pub next_due_in_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SampleSource {
    Watch,
    Measure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SampleStatus {
    Measured,
    Unavailable,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SampleError {
    pub message: String,
}

/// One instrument read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Sample {
    /// `<bench_epoch>:<sequence>`.
    pub sample_id: String,
    /// One engine-wide counter over watch and manual reads.
    pub sequence: u64,
    pub source: SampleSource,
    pub watch_id: Option<String>,
    pub watch_revision: Option<u64>,
    pub instrument: String,
    pub resource: String,
    pub channel: String,
    pub quantity: String,
    pub status: SampleStatus,
    pub value: Option<f64>,
    pub unit: Option<String>,
    /// The provider's UTC stamp, verbatim.
    pub observed_at: Option<String>,
    pub time_basis: Option<String>,
    pub acquisition_state: Option<String>,
    #[schemars(extend("const" = "engine_monotonic"))]
    pub clock: String,
    /// Engine monotonic microseconds since the engine started, when the
    /// helper request was written and when its reply was read.
    pub host_begin_us: u64,
    pub host_end_us: u64,
    pub elapsed_ms: u64,
    /// Time since the previous successful sample of the same watch.
    pub period_ms: Option<f64>,
    /// The tag in force when this read started.
    pub placement_tag: Option<String>,
    pub requester: Option<Requester>,
    pub error: Option<SampleError>,
    /// The helper's `bkpt.bench/1` packet, verbatim, when it is at most 8 KiB.
    pub provider: Option<Value>,
}

/// `bench.status` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    #[schemars(extend("const" = "bkpt.bench-engine/1"))]
    pub schema: String,
    /// Eight hex digits chosen when the engine started; a new one means drop cursors.
    pub bench_epoch: String,
    pub helper: Helper,
    /// Resources a watch keeps open.
    pub held: Vec<String>,
    #[schemars(length(max = 16))]
    pub watches: Vec<Watch>,
    pub queue: Queue,
    pub limits: Limits,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Issue {
    pub resource: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Channel {
    pub id: String,
    pub kind: String,
    #[schemars(length(max = 16))]
    pub quantities: Vec<String>,
}

/// One instrument as the helper reported it. Further provider fields pass through.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Instrument {
    pub id: String,
    pub label: String,
    pub resource: String,
    pub serial: String,
    pub category: String,
    pub manufacturer: String,
    pub model: String,
    pub firmware: String,
    #[schemars(length(max = 128))]
    pub channels: Vec<Channel>,
}

/// `bench.discover` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Discovery {
    pub bench_epoch: String,
    pub observed_at: String,
    pub elapsed_ms: u64,
    #[schemars(length(max = 64))]
    pub instruments: Vec<Instrument>,
    #[schemars(length(max = 65))]
    pub issues: Vec<Issue>,
}

/// `bench.measure` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Reading {
    pub reading: Sample,
}

/// `bench.watch.start` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WatchStarted {
    /// False when an existing watch of the same instrument, channel and quantity was updated.
    pub created: bool,
    pub watch: Watch,
}

/// `bench.watch.stop` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WatchStopped {
    #[schemars(length(max = 16))]
    pub stopped: Vec<Watch>,
}

/// `bench.history` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HistoryPage {
    pub bench_epoch: String,
    #[schemars(length(max = 512))]
    pub samples: Vec<Sample>,
    /// Oldest sequence still retained in the stream; one past the newest when empty.
    pub oldest_sequence: u64,
    pub newest_sequence: u64,
    /// Samples of this stream after the cursor that the ring already dropped,
    /// counted over every watch whatever `watch_id` selects.
    pub lost_before_cursor: u64,
    /// False when the cursor is older than the drop history the engine keeps
    /// (65536 runs of consecutive sequences): `lost_before_cursor` then counts
    /// every drop of the stream and is an upper bound.
    pub lost_exact: bool,
}

/// `bench.release` result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Released {
    #[schemars(length(max = 64))]
    pub released: Vec<String>,
    #[schemars(length(max = 64))]
    pub issues: Vec<Issue>,
    #[schemars(length(max = 16))]
    pub stopped: Vec<Watch>,
}

// ---------------------------------------------------------------- events

/// A successful `bench.measure` reading.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ReadingEvent {
    pub r#type: EventType,
    pub event: String,
    pub seq: String,
    pub bench_epoch: String,
    pub sample: Sample,
}

/// Watch reads, failed ones included. Bulk: a client may drop these under load.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SamplesEvent {
    pub r#type: EventType,
    pub event: String,
    pub seq: String,
    pub bench_epoch: String,
    #[schemars(length(min = 1, max = 64))]
    pub samples: Vec<Sample>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchChange {
    Started,
    Updated,
    Backoff,
    Resumed,
    Failed,
    Stopped,
}

/// A watch changed state; never sent per read.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WatchEvent {
    pub r#type: EventType,
    pub event: String,
    pub seq: String,
    pub bench_epoch: String,
    pub change: WatchChange,
    pub watch: Watch,
}

/// The helper changed state.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HelperEvent {
    pub r#type: EventType,
    pub event: String,
    pub seq: String,
    pub bench_epoch: String,
    pub helper: Helper,
}

// ---------------------------------------------------------------- validation

fn bad(message: &str) -> crate::Error {
    crate::Error::new("bad_arguments", message)
}
fn address(name: &str, value: &str) -> crate::Result<()> {
    if value.is_empty() || value.len() > 2048 {
        return Err(bad(&format!("{name} must be 1 to 2048 bytes")));
    }
    Ok(())
}
fn quantity(value: &str) -> crate::Result<()> {
    if value.is_empty()
        || value.len() > 32
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(bad(
            "quantity is 1 to 32 lowercase letters, digits or underscores",
        ));
    }
    Ok(())
}
fn placement_tag(value: Option<&str>) -> crate::Result<()> {
    if value.is_some_and(|tag| {
        tag.is_empty()
            || tag.len() > 128
            || !tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
    }) {
        return Err(bad(
            "placement_tag is 1 to 128 letters, digits, '.', '_', ':' or '-'",
        ));
    }
    Ok(())
}
fn requester(value: Option<&Requester>) -> crate::Result<()> {
    if value.is_some_and(|r| {
        r.id.is_empty() || r.id.chars().count() > 128 || r.id.chars().any(char::is_control)
    }) {
        return Err(bad(
            "requester.id is 1 to 128 characters without control characters",
        ));
    }
    Ok(())
}
pub fn watch_id(value: &str) -> crate::Result<()> {
    if value.is_empty() || value.len() > 64 || value.chars().any(char::is_control) {
        return Err(bad("watch_id is 1 to 64 bytes"));
    }
    Ok(())
}
pub fn validate_measure(a: &Measure) -> crate::Result<()> {
    address("instrument", &a.instrument)?;
    address("resource", &a.resource)?;
    address("channel", &a.channel)?;
    quantity(&a.quantity)?;
    placement_tag(a.placement_tag.as_deref())?;
    requester(a.requester.as_ref())
}
pub fn validate_watch_start(a: &WatchStart) -> crate::Result<()> {
    address("instrument", &a.instrument)?;
    address("resource", &a.resource)?;
    address("channel", &a.channel)?;
    quantity(&a.quantity)?;
    placement_tag(a.placement_tag.as_deref())?;
    requester(a.requester.as_ref())?;
    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&a.interval_ms)
        || !(1..=MAX_FAILURE_LIMIT).contains(&a.failure_limit)
    {
        return Err(bad("interval_ms is 100 to 30000 and failure_limit 1 to 10"));
    }
    Ok(())
}
pub fn validate_watch_stop(a: &WatchStop) -> crate::Result<()> {
    match (&a.watch_id, a.all) {
        (Some(id), None) => watch_id(id),
        (None, Some(true)) => Ok(()),
        _ => Err(bad("Name exactly one of watch_id or all:true")),
    }
}
pub fn validate_history(a: &History) -> crate::Result<()> {
    if let Some(id) = &a.watch_id {
        watch_id(id)?;
    }
    if !(1..=HISTORY_LIMIT).contains(&a.limit) {
        return Err(bad("History limit is 1 to 512"));
    }
    Ok(())
}
pub fn validate_release(a: &Release) -> crate::Result<()> {
    match &a.resource {
        Some(resource) => address("resource", resource),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Operation;
    use serde_json::json;

    fn parse(op: &str, args: Value) -> crate::Result<Operation> {
        Operation::parse(op, &args)
    }

    #[test]
    fn arguments_follow_the_published_bounds() {
        let measure = json!({"instrument":"scope/a/b/1","resource":"TCPIP0::scope::INSTR","channel":"CH1","quantity":"frequency"});
        assert!(parse("bench.measure", measure.clone()).is_ok());
        for (field, value) in [
            ("quantity", json!("Frequency")),
            ("quantity", json!("x".repeat(33))),
            ("instrument", json!("")),
            ("resource", json!("r".repeat(2049))),
            ("placement_tag", json!("has space")),
            ("requester", json!({"kind":"robot","id":"x"})),
            ("requester", json!({"kind":"agent","id":""})),
            ("hold", json!(true)),
        ] {
            let mut args = measure.clone();
            args[field] = value;
            assert_eq!(
                parse("bench.measure", args).unwrap_err().code,
                "bad_arguments",
                "{field}"
            );
        }
        let mut tagged = measure.clone();
        tagged["placement_tag"] = json!("TP1.lead:a-b_c");
        tagged["requester"] = json!({"kind":"agent","id":"conversation-7"});
        assert!(parse("bench.measure", tagged).is_ok());

        let mut watch = measure.clone();
        let Operation::BenchWatchStart(defaults) =
            parse("bench.watch.start", watch.clone()).unwrap()
        else {
            panic!()
        };
        assert_eq!((defaults.interval_ms, defaults.failure_limit), (500, 3));
        for (field, value) in [
            ("interval_ms", 99),
            ("interval_ms", 30001),
            ("failure_limit", 0),
            ("failure_limit", 11),
        ] {
            watch[field] = json!(value);
            assert!(
                parse("bench.watch.start", watch.clone()).is_err(),
                "{field}"
            );
            watch = measure.clone();
        }

        assert!(parse("bench.watch.stop", json!({"watch_id":"w1"})).is_ok());
        assert!(parse("bench.watch.stop", json!({"all":true})).is_ok());
        for args in [
            json!({}),
            json!({"all":false}),
            json!({"watch_id":"w1","all":true}),
        ] {
            assert!(parse("bench.watch.stop", args).is_err());
        }
        assert!(parse("bench.history", json!({"limit":0})).is_err());
        assert!(parse("bench.history", json!({"limit":513})).is_err());
        assert!(parse("bench.history", json!({"stream":"other"})).is_err());
        let Operation::BenchHistory(history) = parse("bench.history", json!({})).unwrap() else {
            panic!()
        };
        assert_eq!((history.stream, history.limit), (Stream::Samples, 128));
        assert!(parse("bench.release", json!({})).is_ok());
        assert!(parse("bench.release", json!({"resource":""})).is_err());
        // Release-all is only an omitted resource; a null one is refused.
        assert_eq!(
            parse("bench.release", json!({"resource":null}))
                .unwrap_err()
                .code,
            "bad_arguments"
        );
        assert!(parse("bench.history", json!({"watch_id":null})).is_err());
        assert!(parse("bench.watch.stop", json!({"watch_id":null,"all":true})).is_err());
        assert!(parse("bench.watch.stop", json!({"all":null})).is_err());
        let Operation::BenchRelease(release) = parse("bench.release", json!({})).unwrap() else {
            panic!()
        };
        assert!(release.resource.is_none());
        // The requester id limit counts characters, as the schema does.
        let mut wide = measure.clone();
        wide["requester"] = json!({"kind":"human","id":"\u{e9}".repeat(128)});
        assert!(parse("bench.measure", wide.clone()).is_ok());
        wide["requester"]["id"] = json!("\u{e9}".repeat(129));
        assert!(parse("bench.measure", wide).is_err());
        assert!(parse("bench.status", json!({"x":1})).is_err());
    }

    #[test]
    fn operations_are_session_less_with_their_lease_class() {
        let ops = crate::operations();
        for (name, effect) in [
            ("bench.status", "none"),
            ("bench.history", "none"),
            ("bench.discover", "enumerate"),
            ("bench.measure", "read_instrument"),
            ("bench.watch.start", "sample_instrument"),
            ("bench.watch.stop", "stop_acquisition"),
            ("bench.release", "release_instrument"),
        ] {
            let op = ops.iter().find(|op| op["name"] == name).unwrap();
            assert_eq!(op["scope"], "engine", "{name}");
            assert_eq!(op["requires_session"], false, "{name}");
            assert_eq!(op["requires_halt"], false, "{name}");
            assert_eq!(op["effect"], effect, "{name}");
        }
        // Published collection bounds match the runtime limits.
        let results = crate::results::result_schemas();
        let text = serde_json::to_string(&results["bench.status"]).unwrap();
        assert!(text.contains(r#""maxItems":16"#), "{text}");
        let release = serde_json::to_string(&crate::schemas()["operations"]).unwrap();
        assert!(release.contains("Omitted: every resource"));
        let history = &results["bench.history"]["properties"]["samples"];
        assert_eq!(history["maxItems"], 512);
        let released = &results["bench.release"]["properties"];
        assert_eq!(released["released"]["maxItems"], 64);
        assert_eq!(released["issues"]["maxItems"], 64);
        assert_eq!(released["stopped"]["maxItems"], 16);
        assert_eq!(
            results["bench.watch.stop"]["properties"]["stopped"]["maxItems"],
            16
        );
        let channel = &results["bench.discover"]["$defs"]["Channel"]["properties"]["quantities"];
        assert_eq!(channel["maxItems"], 16);
        let args = ops.iter().find(|op| op["name"] == "bench.release").unwrap();
        assert_eq!(
            args["arguments"]["properties"]["resource"]["type"],
            "string"
        );
        let events = crate::results::event_schemas();
        for name in [
            "bench_reading",
            "bench_samples",
            "bench_watch",
            "bench_helper",
        ] {
            assert_eq!(events[name]["properties"]["event"]["const"], name);
        }
    }
}
