// SPDX-License-Identifier: GPL-3.0-or-later
//! ELF catalog identity is independent of the current stop and selected frame.
pub use bkpt_client::protocol::inspection::Symbol;
use bkpt_client::protocol::results as r;
use bkpt_debug_model::{
    config::{CoreRole, ImageId},
    Connection,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

pub use bkpt_client::protocol::inspection::ScalarType;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchSource {
    #[default]
    Poll,
    Halt,
    DataWrite,
    DataRead,
    DataAccess,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolContext {
    pub role: CoreRole,
    pub session: Option<String>,
    pub source_revision: Option<u64>,
    pub identities: BTreeMap<ImageId, String>,
}
impl SymbolContext {
    pub fn current(&self, connection: Option<&Connection>) -> bool {
        match (&self.session, connection) {
            (None, None) => true,
            (None, Some(c)) => !c.cores().contains_key(&self.role),
            (Some(session), Some(c)) if session == c.session_id() => {
                c.cores().get(&self.role).is_some_and(|core| {
                    Some(core.source_revision) == self.source_revision
                        && core.artifacts == self.identities
                })
            }
            _ => false,
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct SymbolCatalog {
    pub context: SymbolContext,
    pub filter: String,
    pub image: Option<String>,
    pub generation: u64,
    pub loading: bool,
    // Catalogs are immutable after publication. UI/watch snapshots share their
    // strings and paths instead of copying the full catalog on every sample.
    pub symbols: Arc<Vec<Symbol>>,
    pub truncated: bool,
    pub error: Option<String>,
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn snapshots_share_catalog_storage_without_merging_core_or_image_identity() {
        let symbols = ["secure", "nonsecure"].map(|image| Symbol {
            name: "counter".into(), address: 0x2000_0000, size: 4,
            r#type: "object".into(), image_id: image.into(), elf: format!("{image}.elf").into(),
            function: false, section: Some("bss".into()),
        });
        let mut state = crate::Snapshot::default();
        for (index, role) in ["control", "radio"].into_iter().enumerate() {
            state.symbols.insert(bkpt_debug_model::PanelId(index as u64), SymbolCatalog {
                context: SymbolContext { role: role.into(), session: None, source_revision: None, identities: BTreeMap::new() },
                filter: String::new(), image: None, generation: 1, loading: false,
                symbols: Arc::new(symbols.to_vec()), truncated: false, error: None,
            });
        }
        let previous = state.clone();
        for (id, catalog) in &state.symbols {
            assert!(Arc::ptr_eq(&catalog.symbols, &previous.symbols[id].symbols));
            assert_eq!(catalog.context, previous.symbols[id].context);
        }
        let first = state.symbols.values_mut().next().unwrap();
        Arc::make_mut(&mut first.symbols).remove(0);
        let old = previous.symbols.values().next().unwrap();
        assert_eq!(old.symbols.len(), 2);
        assert_eq!(old.symbols[0].image_id, "secure");
        assert_eq!(old.symbols[1].image_id, "nonsecure");
        assert_ne!(previous.symbols.values().next().unwrap().context.role,
            previous.symbols.values().last().unwrap().context.role);
        assert!(serde_json::to_value(old).unwrap()["symbols"].is_array());
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolWatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtos: Option<crate::rtos::RtosActivityBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peripheral: Option<crate::PeripheralWatch>,
    pub image: String,
    pub name: String,
    /// Exact configured artifact, retained with the intent; never guess from a filename.
    pub elf: PathBuf,
    pub scalar: Option<ScalarType>,
    pub interval_ms: u64,
    /// Polling watches on a core share delivery; the shortest requested interval wins.
    #[serde(default = "default_event_interval")]
    pub event_interval_ms: u64,
    pub enabled: bool,
    #[serde(default)]
    pub source: WatchSource,
    #[serde(default)]
    pub graph: bool,
}
fn default_event_interval() -> u64 { 50 }
impl SymbolWatch {
    pub fn from_symbol(symbol: &Symbol) -> Self {
        Self {
            rtos: None,
            peripheral: None,
            image: symbol.image_id.clone(),
            name: symbol.name.clone(),
            elf: symbol.elf.clone(),
            scalar: None,
            interval_ms: 10,
            event_interval_ms: default_event_interval(),
            enabled: true,
            source: WatchSource::Poll,
            graph: false,
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.rtos.is_some() && (self.peripheral.is_some() || self.source != WatchSource::Poll
            || self.scalar != Some(ScalarType::U32)) {
            return Err("RTOS activity uses the discovered state address and probe sampling".into());
        }
        if let Some(p) = &self.peripheral {
            if p.svd_identity.is_empty() || p.peripheral.is_empty() || p.register.is_empty()
                || ![8, 16, 32].contains(&p.size_bits) || p.address % u64::from(p.size_bits / 8) != 0
                || self.name != format!("{}.{}", p.peripheral, p.register) || self.image != "SVD" {
                return Err("Invalid SVD register watch".into());
            }
            if self.enabled && !self.source.hardware() && !p.read_safe {
                return Err("This SVD register cannot be sampled safely. Choose data trace or a hardware watchpoint.".into());
            }
        }
        if self.image.is_empty()
            || self.name.is_empty()
            || self.name.len() > 4096
            || self.elf.as_os_str().is_empty()
            || self.name.chars().any(char::is_control)
            || !(1..=60000).contains(&self.interval_ms)
            || self.event_interval_ms > 1000
        {
            return Err("Invalid symbol watch, polling interval (1–60000 ms), or delivery interval (0–1000 ms)".into());
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct LiveValue {
    pub sample: r::Sample,
    pub value: r::SampleValue,
}
#[derive(Clone, Debug, Serialize)]
pub struct WatchRow {
    pub intent: SymbolWatch,
    pub value: Option<LiveValue>,
    pub series: crate::TraceSeries,
    pub hardware_value: Option<crate::HardwareValue>,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct LiveWatches {
    pub history_limit: crate::WatchHistoryLimit,
    pub channels: crate::TraceChannels,
    pub trace_settings: crate::TraceSettings,
    pub context: Option<SymbolContext>,
    pub rows: Vec<WatchRow>,
    pub activity: Option<r::ActivityStatus>,
    #[serde(skip)]
    pub poll_status_order: u64,
    pub hardware: Option<r::ActivityStatus>,
    #[serde(skip)]
    pub hardware_status_order: u64,
    pub profile: Option<r::ActivityStatus>,
    pub capture_reason: Option<String>,
    #[serde(skip)]
    pub profile_status_order: u64,
    pub hardware_bindings: Vec<crate::HardwareBinding>,
    pub hardware_sequence: u64,
    pub pending: bool,
    pub capture_pending: bool,
    /// The memory poller's own failure; a capture failure is kept apart in
    /// `capture_error`, so one never reads as the other.
    pub error: Option<String>,
    /// Why PC sampling or on-chip capture is not running: refused for this
    /// target, or failed. Memory watches run regardless.
    pub capture_error: Option<String>,
    pub cleanup_uncertain: bool,
    pub request_error: Option<String>,
    pub last_sequence: u64,
}
impl LiveWatches {
    pub(crate) fn set_history_limit(&mut self, limit: crate::WatchHistoryLimit) {
        self.history_limit = limit;
        for row in &mut self.rows {
            row.series.set_limit(limit);
        }
    }

    /// The accepted row of a watch, which holds its value.
    pub fn row(&self, intent: &SymbolWatch) -> Option<&WatchRow> {
        self.rows.iter().find(|row| row.intent.matches_intent(intent))
    }

    /// Saved intent is not evidence that the requested acquisition was applied.
    pub fn watch_status(&self, intent: &SymbolWatch, connection: Option<&Connection>) -> &'static str {
        if !intent.enabled { return "Paused"; }
        if self.context.as_ref().is_none_or(|c| !c.current(connection)) || connection.is_none() { return "Not started"; }
        if self.pending { return "Updating…"; }
        if self.row(intent).is_none() { return "Not applied"; }
        if self.cleanup_uncertain { return "Cleanup uncertain"; }
        let failed = if intent.source.hardware() {
            self.error.is_some() || self.capture_error.is_some()
        } else {
            self.error.is_some() && self.activity.as_ref()
                .is_none_or(|activity| activity.state != "running" || activity.error.is_some())
        };
        if failed { return "Capture failed"; }
        let activity = if intent.source.hardware() { self.hardware.as_ref() } else { self.activity.as_ref() };
        match activity.map(|a| a.state.as_str()) {
            Some("running") if intent.source.hardware() => {
                if self.context.as_ref().and_then(|c| connection.and_then(|live| live.cores().get(&c.role))).is_some_and(|c| c.state == bkpt_debug_model::RunState::Halted) {
                    "Armed · core halted"
                } else { "Waiting for CPU access" }
            },
            Some("running") if intent.source == WatchSource::Halt => "On halt",
            Some("running") => "Polling",
            Some("starting") => "Starting…",
            Some("failed") => "Capture failed",
            Some(_) => "Stopped",
            None => "Not started",
        }
    }
    pub(crate) fn sample(
        &mut self,
        activity: &str,
        sample: &r::Sample,
        connection: Option<&Connection>,
    ) {
        let Some(context) = &self.context else {
            return;
        };
        let Some(core) = connection.and_then(|c| c.cores().get(&context.role)) else {
            return;
        };
        // Accepted polling rows stay live while an independent SWO capture is
        // reconfigured. Only this activity's failure invalidates its samples.
        if !context.current(connection)
            || self
                .activity
                .as_ref()
                .is_none_or(|a| a.activity_id != activity || a.error.is_some() || a.cleanup_error.is_some())
            || Some(&sample.session_id) != context.session.as_ref()
            || sample.core_id != core.endpoint
            || Some(sample.source_revision) != context.source_revision
            || sample.sequence <= self.last_sequence
        {
            return;
        }
        if self.last_sequence != 0 && sample.sequence > self.last_sequence.saturating_add(1) {
            for row in &mut self.rows {
                if row.intent.rtos.as_ref().is_some_and(|b| b.slot.is_some()) { row.series.break_segment(); }
            }
        }
        self.last_sequence = sample.sequence;
        let mut metadata = sample.clone();
        metadata.values.clear();
        for value in &sample.values {
            if let Some(row) = self.rows.iter_mut().find(|r| {
                r.intent.enabled
                    && !r.intent.source.hardware()
                    && r.intent.matches_value(value)
            }) {
                // Keep the engine's source, image identities and clock with each value
                // so future traces never conflate samples from different ELF layouts.

                let mut value = value.clone();
                if let Some(binding) = &row.intent.rtos {
                    value.scalar = binding.scalar(&value);
                    if binding.slot.is_some() && (value.scalar.is_none() || row.value.as_ref()
                        .is_some_and(|old| old.sample.state_revision != sample.state_revision)) {
                        row.series.break_segment();
                    }
                }
                if row.intent.graph {
                    if let Some(scalar) = &value.scalar {
                        row.series.push(value.host_end_us, scalar.value);
                    }
                }
                row.value = Some(LiveValue {
                    sample: metadata.clone(),
                    value,
                });
            }
        }
    }
    pub(crate) fn disconnected(&mut self) {
        self.channels = Default::default();
        self.activity = None;
        self.poll_status_order = 0;
        self.hardware = None;
        self.hardware_status_order = 0;
        self.profile = None;
        self.profile_status_order = 0;
        self.capture_reason = None;
        self.capture_error = None;
        self.hardware_bindings.clear();
        self.hardware_sequence = 0;
        self.context = None;
        self.pending = false;
        self.capture_pending = false;
        self.error = None;
        self.cleanup_uncertain = false;
        self.request_error = None;
        self.last_sequence = 0;
        for row in &mut self.rows {
            row.value = None;
            row.hardware_value = None;
            row.series.break_segment();
        }
    }
}
