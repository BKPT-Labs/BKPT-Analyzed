// SPDX-License-Identifier: GPL-3.0-or-later
//! Connect native ViewAlyzer panels to bounded updates from one installed recording engine.
use va_presentation::integrity::IntegrityHighlightMode;
use va_presentation::traces::{chart_types, window as trace_window};
use va_presentation::{applog, integrity, log_view, theme};
use va_view_data::{
    headroom,
    timeline::{ActorKind, Span},
};
pub use va_view_data::{itm_line::ItmLine, wire};
type Ns = i64;
mod envelopes;
mod gutters;
mod hosted_log;
mod live;
mod presentation_session;
mod saved;
mod timeline;
pub use hosted_log::HostedLog;
pub use presentation_session::HostedTraces;
pub use presentation_session::{Channel, PresentationSession, Sample};
pub use saved::{slot as query_slot, RecordingSource, Slot as QuerySlot};
pub use timeline::{HostedTimeline, PreparedLiveTimeline};
pub use va_presentation::applog::{
    Level as LogLevel, Line as LogLine, LogStore, MAX_PENDING as MAX_PENDING_LOGS,
};
