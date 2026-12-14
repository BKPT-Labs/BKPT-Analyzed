// SPDX-License-Identifier: GPL-3.0-or-later
// The original BKPT inspection message definitions are also available under the following license.
// MIT License
//
// Copyright (c) 2026 BKPT, Inc.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
//! Local inspection protocol. Each child owns one immutable recording attachment.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MIN_VERSION: u32 = 4;
pub const VERSION: u32 = 4;
/// The native event index serves at most this many columns in one view.
pub const MAX_COLUMNS: usize = 4096;
/// Timing bounds shared by the native live clock and its prepared Timeline frames.
pub const LIVE_PRESENTATION_DELAY_NS: i64 = 100_000_000;
pub const LIVE_GLIDE_LAG_NS: i64 = 1_000_000_000;
pub const MAX_OCCUPANCY_CELLS: usize = 65_536;

/// The extrema and discontinuities for a screen column, or an exact point
/// with its original timestamp at sparse zoom levels.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TraceBin {
    pub at: Option<i64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub gap: bool,
}
/// Ordered messages from a debugger that already owns the recorder probe.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DebugInput {
    Bytes { offset: u64, data: Vec<u8>, dropped: u32 },
    Halt { stop_id: u64, offset: u64, dropped: u32 },
    MetadataSnapshot { offset: u64, wire_version: u8, dropped: u32, table: String, recovery: bool },
    MetadataCheckpoint { offset: u64, sequence: u32 },
    End,
    Failed { message: String },
}

/// A 64 KiB recorder metadata table is carried as hex plus its JSON envelope.
pub const MAX_DEBUG_METADATA_BYTES: usize = 2 * 65536 + 256;
pub const MAX_REQUEST_BYTES: usize = 32 * 1024;
pub const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PAGE: usize = 256;
/// A hidden Timeline stops requesting projections while scalar acquisition continues.
pub const LIVE_DEMAND_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// A cancellation has no separate reply. The original request still receives
/// exactly one result, which keeps response framing aligned during rapid seeks.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cancel {
    pub cancel: u64,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Input {
    Request(Request),
    Cancel(Cancel),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: u64,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Submit {
        ticket: u64,
        query: Box<Command>,
    },
    Poll {
        ticket: u64,
    },
    Abandon {
        ticket: u64,
    },
    Hello {
        min_version: u32,
        max_version: u32,
    },
    Open {
        path: PathBuf,
    },
    Lanes {
        offset: usize,
    },
    GutterChoices,
    Gutter {
        row: GutterKind,
        config: GutterConfig,
        start_ns: i64,
        end_ns: i64,
        columns: usize,
    },
    GutterValue {
        row: GutterKind,
        config: GutterConfig,
        at_ns: i64,
    },
    Timeline {
        start_ns: i64,
        end_ns: i64,
        columns: usize,
        actors: Vec<i64>,
        #[serde(default)]
        layer: Layer,
        #[serde(default = "all_markers")]
        integrity_mask: u8,
    },
    Channels {
        offset: usize,
    },
    Samples {
        channel: i64,
        at_ns: i64,
        limit: usize,
    },
    Envelope {
        channel: i64,
        start_ns: i64,
        end_ns: i64,
        columns: usize,
    },
    Summary {
        channel: i64,
        start_ns: i64,
        end_ns: i64,
        bins: usize,
    },
    Close,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub id: u64,
    pub result: Result<Data, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slice {
    pub actor: i64,
    pub event: i64,
    pub start_ns: i64,
    pub end_ns: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Lane {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub priority: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TimelineFrame {
    pub range: (i64, i64),
    pub events: usize,
    pub events_complete: bool,
    pub summary: bool,
    pub cells: Vec<(i64, i64, i64, f32)>,
    pub spans: Vec<Slice>,
    pub columns: usize,
    #[serde(deserialize_with = "read_states")]
    pub states: std::collections::HashMap<i64, Vec<(usize, usize, u8)>>,
    pub markers: Vec<(i64, u8, u64)>,
    #[serde(default)]
    pub names: Vec<(i64, String)>,
    pub inversions: Vec<(i64, i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>)>,
    pub contention_cells: Vec<(i64, bool, i64, i64, u64, f64)>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Channel {
    #[serde(default)]
    pub style: ChannelStyle,
    pub actor: i64,
    pub name: String,
    pub count: u64,
    pub first_ns: i64,
    pub last_ns: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Data {
    Working {
        ticket: u64,
    },
    Hello {
        version: u32,
    },
    Opened {
        path: PathBuf,
        events: u64,
        start_ns: i64,
        end_ns: i64,
        disk_backed: bool,
        #[serde(default)]
        settings: TimelineSettings,
    },
    Lanes {
        lanes: Vec<Lane>,
        next: Option<usize>,
        os: String,
    },
    GutterChoices {
        tasks: Vec<String>,
        intervals: Vec<String>,
    },
    Gutter {
        band: Band,
    },
    GutterValue {
        value: Option<f64>,
    },
    Timeline {
        frame: TimelineFrame,
    },
    Channels {
        channels: Vec<Channel>,
        next: Option<usize>,
    },
    Samples {
        channel: i64,
        points: Vec<(i64, Option<f64>)>,
    },
    Envelope {
        channel: i64,
        start_ns: i64,
        end_ns: i64,
        bins: Vec<TraceBin>,
    },
    Summary {
        channel: i64,
        start_ns: i64,
        end_ns: i64,
        statistics: [Option<f64>; 5],
        histogram: Vec<u64>,
    },
    Invalidated {
        message: String,
    },
    Closed,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChannelStyle {
    pub namespace: String,
    pub display: String,
    pub unit: String,
    pub domain: String,
    pub range: Option<(f64, f64, Option<f64>)>,
    pub enum_names: Vec<(i64, String)>,
    pub step: bool,
}

// Tagged JSON enums buffer their content. JSON object keys remain strings in
// that buffer, including signed synthetic actor IDs.
fn read_states<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<std::collections::HashMap<i64, Vec<(usize, usize, u8)>>, D::Error> {
    let rows = std::collections::HashMap::<String, Vec<(usize, usize, u8)>>::deserialize(input)?;
    rows.into_iter()
        .map(|(id, runs)| {
            id.parse()
                .map(|id| (id, runs))
                .map_err(serde::de::Error::custom)
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    #[default]
    All,
    Occupancy,
    States,
    Contentions,
}
pub const MASTER: &str = "Timeline Gutters";
pub const CPU: &str = "CPU Load";
pub const CPU_TASKS: &str = "CPU Load Per Task";
pub const STACK: &str = "Stack Usage";
pub const HEAP: &str = "Heap Usage";
pub const INTENSITY: &str = "Event Intensity";
pub const TIMING: &str = "Task Timing";
pub const INTERVAL: &str = "Event Interval";
pub const OVERVIEW: &str = "Overview Map";

pub const ROW_TOGGLES: &[&str] = &[CPU, STACK, HEAP, INTENSITY, TIMING, INTERVAL, OVERVIEW];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GutterKind {
    Cpu,
    Stack,
    Heap,
    Intensity,
    Timing,
    Interval,
    Overview,
}

impl GutterKind {
    pub fn toggle(self) -> &'static str {
        match self {
            Self::Cpu => CPU,
            Self::Stack => STACK,
            Self::Heap => HEAP,
            Self::Intensity => INTENSITY,
            Self::Timing => TIMING,
            Self::Interval => INTERVAL,
            Self::Overview => OVERVIEW,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Stack => "stack",
            Self::Heap => "heap",
            Self::Intensity => "intensity",
            Self::Timing => "timing",
            Self::Interval => "interval",
            Self::Overview => "overview",
        }
    }
}

pub const KINDS: &[GutterKind] = &[
    GutterKind::Cpu,
    GutterKind::Stack,
    GutterKind::Heap,
    GutterKind::Intensity,
    GutterKind::Timing,
    GutterKind::Interval,
    GutterKind::Overview,
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GutterConfig {
    pub window: i64,
    pub bands: bool,
    pub task: String,
    pub period: bool,
    pub from: String,
    pub to: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Band {
    pub points: Vec<(i64, Option<f64>)>,
    pub bands: Vec<(String, Vec<(i64, Option<f64>)>)>,
    pub failures: Vec<i64>,
    pub capacity: Option<i64>,
    pub scope: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineSettings {
    pub toggles: Vec<(String, bool)>,
    pub named: Vec<(String, String)>,
}

fn all_markers() -> u8 {
    3
}

/// A live view request uses the capture's own clock. Follow keeps advancing
/// within the rolling snapshot. Holding fixes the snapshot as well as the clock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveWindow {
    /// Debugger stop that supplied the displayed events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halt_id: Option<u64>,
    pub metrics: LiveMetricRequest,
    pub snapshot: u64,
    pub revision: u64,
    pub range: Option<(i64, i64)>,
    /// Display this halt interval from the newest live snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halt_range: Option<(i64, i64)>,
    pub span: i64,
    pub columns: usize,
    pub actors: Vec<i64>,
    pub states: bool,
    pub inversions: bool,
    pub integrity_mask: u8,
}

impl LiveWindow {
    /// Include the native clock's maximum one-second glide lag and its
    /// 100 ms presentation buffer. An explicit inspection range is exact.
    pub fn projection(&self, retained: (i64, i64), summary_lanes: Option<usize>) -> ((i64, i64), usize) {
        let columns = self.columns.clamp(1, MAX_COLUMNS);
        if let Some(range) = self.range.or(self.halt_range) {
            return (range, columns);
        }
        let span = self.span.max(1);
        // At tight zoom or high lane counts, preserve at least the previous
        // visible pixel density under both the column and occupancy budgets.
        let old_width = i128::from(span) + i128::from(LIVE_PRESENTATION_DELAY_NS);
        let glide_width = old_width + i128::from(LIVE_GLIDE_LAG_NS);
        let width = summary_lanes.map_or(glide_width, |lanes| {
            let capacity = MAX_COLUMNS.min(MAX_OCCUPANCY_CELLS / lanes.clamp(1, 128));
            glide_width.min(old_width * capacity as i128 / columns.min(capacity) as i128)
        });
        let width = width.min(i128::from(i64::MAX)) as i64;
        let left = retained.1.saturating_sub(width);
        let range = (left.max(retained.0), retained.1);
        // Preserve viewport density as far as the existing reply budget allows.
        let width = i128::from(range.1) - i128::from(range.0);
        let scaled = (width * columns as i128 + i128::from(span) - 1) / i128::from(span);
        (range, scaled.clamp(columns as i128, MAX_COLUMNS as i128) as usize)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LiveTimeline {
    /// Debugger stop that supplied the displayed events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halt_id: Option<u64>,
    pub settings: Option<TimelineSettings>,
    pub limited: bool,
    pub discontinuities: u64,
    pub metrics: LiveMetrics,
    pub snapshot: u64,
    pub revision: u64,
    pub source_range: (i64, i64),
    pub origin: i64,
    pub os: String,
    pub lanes: Vec<Lane>,
    pub frame: TimelineFrame,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveMetricRequest {
    pub choices: bool,
    pub config: Option<GutterConfig>,
    pub rows: Vec<GutterKind>,
    pub cursor: Option<i64>,
}
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LiveMetrics {
    pub config: Option<GutterConfig>,
    pub choices: Option<(Vec<String>, Vec<String>)>,
    pub rows: Vec<(GutterKind, Result<Band, String>, Option<f64>)>,
}

impl Command {
    /// Expensive derived rows and contention windows have dedicated workers.
    /// Occupancy, catalog and cursor reads can continue on the session.
    pub fn background(&self) -> bool {
        matches!(
            self,
            Self::Gutter { .. }
                | Self::GutterValue {
                    row: GutterKind::Timing | GutterKind::Interval,
                    ..
                }
                | Self::GutterChoices
                | Self::Timeline {
                    layer: Layer::Contentions,
                    ..
                }
        )
    }
}
