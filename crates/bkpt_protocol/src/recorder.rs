// SPDX-License-Identifier: GPL-3.0-or-later
//! `recorder.start`: drain a ViewAlyzer recorder RAM ring buffer through the
//! core's live-memory channel while a debug session runs.
//!
//! The recorder firmware keeps a 48-byte control block (`_VA_RAMBUF`, magic
//! `ViewAlyzerRB01`) with a target-owned write offset and a host-owned read
//! offset over a ring in RAM. Toolkit reads the ring in bounded chunks while
//! the core runs, publishes each chunk as an event and only then the read
//! offset, finishes the drain once at every halt and then leaves the channel to
//! the debugger until the core runs again. The bytes reach the client unchanged as
//! `recorder_bytes` events: they are the recorder's wire stream, and decoding
//! them is ViewAlyzer's job.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `recorder.start`: drain the recorder ring of this core.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    /// Control-block data symbol in the loaded image.
    #[serde(default = "symbol_default")]
    #[schemars(length(min = 1, max = 256))]
    pub symbol: String,
    /// Image that defines `symbol` in a multi-image session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    /// Control-block address (`0x...`) used instead of the symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_block: Option<String>,
    /// Read once per debugger stop. The default also drains while the core runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub halt_only: bool,
    /// Receive ordered metadata snapshots and acknowledgements, with a final drain at each stop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub metadata_checkpoints: bool,
    /// Poll period while the core runs, 1..1000 ms.
    #[serde(default = "poll_default")]
    #[schemars(range(min = 1, max = 1000))]
    pub poll_ms: u64,
    /// Largest native read per request, 16..4096 bytes.
    #[serde(default = "chunk_default")]
    #[schemars(range(min = 16, max = 4096))]
    pub chunk_bytes: u32,
    /// Start at the write offset: whatever a ring that is already valid at start
    /// holds is skipped. A ring that appears later (the firmware boots after the
    /// start) is drained from its beginning, setup bundle included.
    #[serde(default)]
    pub skip_backlog: bool,
    /// Upper bound on the spacing of `recorder_bytes` events (10..1000 ms). Every
    /// chunk read from the ring is published as its own event before its space is
    /// acknowledged to the firmware, so events arrive at the chunk rate in practice.
    #[serde(default = "event_interval_default")]
    #[schemars(range(min = 10, max = 1000))]
    pub event_interval_ms: u64,
}
fn symbol_default() -> String {
    "_VA_RAMBUF".into()
}
fn poll_default() -> u64 {
    5
}
fn chunk_default() -> u32 {
    4096
}
fn event_interval_default() -> u64 {
    50
}

/// The `recorder` member of a recorder activity's status.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    /// `searching` (no valid control block at the address yet, or the firmware
    /// is restarting), `draining` (the core runs and the ring is polled) or
    /// `paused` (the core is halted and the ring was drained for this stop).
    pub observation: String,
    /// The symbol the control block was resolved from, when not given by address.
    pub symbol: Option<String>,
    pub control_block: String,
    /// Ring address and capacity from the control block; absent while searching.
    pub buffer: Option<String>,
    pub buffer_size: Option<u32>,
    /// The recorder's timestamp tick rate; the stream's setup packets are authoritative.
    pub tick_hz: Option<u32>,
    pub wire_version: Option<u8>,
    pub ts_bytes: Option<u8>,
    pub recorder_version: Option<String>,
    pub flags: Option<u32>,
    /// Packets the firmware dropped because the ring was full, from the control block.
    pub dropped_packets: Option<u32>,
    /// Bytes published so far (the next event's `offset`).
    pub bytes: u64,
    pub chunks: u64,
    pub reads: u64,
    pub writes: u64,
    /// Times the firmware reset its read offset underneath the drain (a target restart).
    pub restarts: u64,
    /// The stop whose final drain completed, while `paused`.
    pub drained_stop_id: Option<u64>,
    /// Host time the last drain pass took.
    pub last_pass_us: u64,
    /// Bytes skipped at attach by `skip_backlog`.
    pub backlog_skipped: u32,
    pub poll_ms: u64,
    pub chunk_bytes: u32,
    pub event_interval_ms: u64,
}

/// Metadata sideband at a byte boundary. Table bytes use lowercase hex.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Metadata {
    Snapshot { wire_version: u8, dropped: u32, table: String, recovery: bool },
    Checkpoint { sequence: u32 },
}
