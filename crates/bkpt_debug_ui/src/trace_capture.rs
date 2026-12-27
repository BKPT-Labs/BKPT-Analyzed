// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelKind, workspace::{button, checkbox}};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::{
    CaptureHealth, CaptureHealthStore, CaptureMode, Command, CounterName, EventJournal, EventKind,
    EventScope, JournalEvent, LiveWatches, PcProfiles, TargetSupport, TraceChannels, TraceSettings,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable, IconName,
    button::{Button, ButtonVariants},
    popover::Popover,
    input::{Input, InputState},
    tooltip::Tooltip,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use va_gpui_kit::theme::{MONO_FONT, Palette, sp};
pub(crate) fn trace_help(id: impl Into<SharedString>, help: &'static str) -> impl IntoElement {
    let id = id.into();
    Popover::new(id.clone())
        .anchor(Anchor::TopRight)
        .trigger(Button::new(SharedString::from(format!("{id}-button")))
            .ghost().xsmall().icon(IconName::Info))
        .content(move |_, _, _| div().w(sp(295.)).p(sp(10.)).text_size(sp(12.))
            .child(help).into_any_element())
}

#[derive(Clone)]
struct CaptureRow {
    event: Arc<JournalEvent>,
    samples: u64,
    share: f32,
}
#[derive(Default)]
pub(crate) struct CaptureRows {
    journal_instance: Option<u64>,
    key: Option<(u64, u64, u64)>,
    after: u64,
    rows: Vec<CaptureRow>,
    samples: u64,
    sources: Vec<String>,
    health_scopes: Vec<EventScope>,
    health_revision: Option<u64>,
    health: Arc<RetainedHealthSummary>,
    scroll: UniformListScrollHandle,
}
#[derive(Clone, Default, Serialize)]
struct RetainedHealthSummary {
    captures: usize,
    incomplete: usize,
    errors: usize,
    unavailable: usize,
    warnings: usize,
    notices: Vec<RetainedHealthNotice>,
}
#[derive(Clone, Serialize)]
struct RetainedHealthNotice {
    scope: EventScope,
    badge: &'static str,
    detail: String,
}
fn retained_health_badge(health: Option<&CaptureHealth>) -> &'static str {
    match health {
        Some(health) if health.has_loss() => "Incomplete",
        Some(health) if health.acquisition_error.is_some() || health.cleanup_error.is_some() => {
            "Capture error"
        }
        Some(health)
            if (health.terminal && !health.final_status_known)
                || (health.kind == "hardware_trace" && health.decoder_health.is_none()) =>
        {
            "Health unavailable"
        }
        Some(_) => "",
        None => "Health unavailable",
    }
}
fn retained_health_details(health: Option<&CaptureHealth>) -> String {
    let Some(health) = health else {
        return "Capture health is unavailable for this retained source; completeness is unknown."
            .into();
    };
    let mut text = format!("Native dropped {}", health.native_dropped);
    if let Some(loss) = &health.decoder_health {
        text.push_str(&format!(
            " · overflow {} · rejected {} · clipped {} · resync {} · corrupt {}",
            loss.overflows, loss.rejected, loss.clipped, loss.resyncs, loss.corrupt_bytes
        ));
    } else if health.kind == "hardware_trace" {
        text.push_str(" · decoder health unavailable");
    }
    text.push_str(if health.final_status_known {
        "\nFinal status received."
    } else if health.terminal {
        "\nFinal status unavailable; last reported counters retained."
    } else {
        "\nNo final status yet; counters may still change."
    });
    for (label, error) in [
        ("Acquisition", &health.acquisition_error),
        ("Cleanup", &health.cleanup_error),
    ] {
        if let Some(error) = error {
            text.push_str(&format!("\n{label}: {error}"));
        }
    }
    text
}
fn capture_projection(rows: &[CaptureRow]) -> (u64, Vec<String>, Vec<EventScope>) {
    let mut samples = 0u64;
    let mut sources = std::collections::BTreeSet::new();
    let mut scopes = BTreeMap::new();
    // Gather metadata in the existing projection pass. Multiple functions,
    // images and security domains from one capture share its health receipt.
    for row in rows {
        samples = samples.saturating_add(row.samples);
        sources.insert(row.event.observation.as_str());
        let scope = &row.event.scope;
        scopes
            .entry((
                scope.session.as_deref(),
                scope.incarnation,
                scope.core.as_deref(),
                scope.endpoint.as_deref(),
                scope.capture.as_deref(),
                scope.source_revision,
            ))
            .or_insert(scope);
    }
    (
        samples,
        sources.into_iter().map(str::to_owned).collect(),
        scopes.into_values().cloned().collect(),
    )
}
impl RetainedHealthSummary {
    fn observe(&mut self, scope: &EventScope, record: Option<&CaptureHealth>) {
        self.captures += 1;
        let badge = retained_health_badge(record);
        self.incomplete += usize::from(record.is_some_and(CaptureHealth::has_loss));
        self.errors += usize::from(
            record.is_some_and(|h| h.acquisition_error.is_some() || h.cleanup_error.is_some()),
        );
        self.unavailable += usize::from(record.is_none_or(|h| {
            (h.terminal && !h.final_status_known)
                || (h.kind == "hardware_trace" && h.decoder_health.is_none())
        }));
        if !badge.is_empty() {
            self.warnings += 1;
            if self.notices.len() < 4 {
                self.notices.push(RetainedHealthNotice {
                    scope: scope.clone(),
                    badge,
                    detail: retained_health_details(record),
                });
            }
        }
    }
}
impl CaptureRows {
    fn clear_itm(&mut self, journal: &EventJournal) {
        self.journal_instance = Some(journal.instance_id());
        self.after = journal.rows().last().map_or(0, |row| row.id);
        self.key = None;
    }
    fn refresh(
        &mut self,
        journal: &EventJournal,
        profiles: &PcProfiles,
        pc: bool,
        health: &CaptureHealthStore,
    ) {
        if self.journal_instance != Some(journal.instance_id()) {
            // Selecting another target/core can replace runtime state without
            // replacing this view. Its restarted IDs must not inherit a clear
            // cursor or an equal-revision PC projection from the old store.
            self.journal_instance = Some(journal.instance_id());
            self.after = 0;
            self.key = None;
        }
        let key = if pc {
            (profiles.revision, profiles.generation, 0)
        } else {
            (journal.revision, journal.generation, self.after)
        };
        if self.key.as_ref() != Some(&key) {
            self.rows = project(journal, profiles, pc, self.after);
            (self.samples, self.sources, self.health_scopes) = capture_projection(&self.rows);
            self.key = Some(key);
            self.health_revision = None;
        }
        self.refresh_health(health.revision, |scope| health.get(scope));
    }
    fn refresh_health<'a>(
        &mut self,
        revision: u64,
        mut lookup: impl FnMut(&EventScope) -> Option<&'a CaptureHealth>,
    ) {
        // Health-only delivery reuses captured scopes, never rescans the event
        // journal. Unchanged renders reuse this bounded presentation cache.
        if self.health_revision != Some(revision) {
            let mut summary = RetainedHealthSummary::default();
            for scope in &self.health_scopes {
                summary.observe(scope, lookup(scope));
            }
            self.health = Arc::new(summary);
            self.health_revision = Some(revision);
        }
    }
}
#[derive(Default)]
pub(crate) struct AcquisitionUi {
    pub inputs: BTreeMap<CoreRole, [Entity<InputState>; 4]>,
    pub drafts: BTreeMap<CoreRole, TraceChannels>,
    seeded_inputs: BTreeMap<CoreRole, [String; 4]>,
    pub etm_tab: bool,
    pub show_line_hits: bool,
    attempts: BTreeMap<CoreRole, CaptureRestore>,
    off_requested: std::collections::BTreeSet<CoreRole>,
    itm: CaptureRows,
    pc: CaptureRows,
}
#[derive(PartialEq)]
struct CaptureAttempt {
    session: String,
    incarnation: u64,
    source_revision: u64,
    channels: TraceChannels,
    settings: TraceSettings,
}
struct CaptureRestore {
    attempt: CaptureAttempt,
    waiting: bool,
    refused: bool,
    retried: bool,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct CapturePreferences(pub BTreeMap<String, BTreeMap<CoreRole, TraceChannels>>);
impl CapturePreferences {
    pub fn validate(&self) -> Result<(), String> {
        if self.0.len() > 128
            || self.0.iter().any(|(root, cores)| {
                root.len() > 8192
                    || cores.len() > 256
                    || cores.keys().any(|role| role.0.len() > 1024)
            })
        {
            return Err("Invalid saved capture workspaces".into());
        }
        for channels in self.0.values().flat_map(|cores| cores.values()) {
            channels.validate()?;
        }
        Ok(())
    }
}
/// Nothing selected: turning on one channel (ITM text, say) must not bring PC
/// sampling along, which a target may refuse and which costs SWO bandwidth.
pub(crate) fn default_capture() -> TraceChannels {
    TraceChannels {
        mode: CaptureMode::Off,
        pc_sample_cycles: 0,
        ..Default::default()
    }
}
pub(crate) fn mode_label(mode: CaptureMode) -> &'static str {
    match mode {
        CaptureMode::Off => "Off",
        CaptureMode::Sampling => "Sampling",
        CaptureMode::Probe => "Probe sampling",
        CaptureMode::OnChip => "On-chip trace",
    }
}
const INCOMPLETE_TRACE: &str = "Some trace data is incomplete. Reduce the PC sampling rate or active trace channels and check the capture transport.";
pub(crate) fn capture_health_color(state: Option<&LiveWatches>, p: &Palette) -> Rgba {
    if capture_health_warning(state).is_some() { p.danger } else { p.text_dim }
}
pub(crate) fn capture_health_warning(state: Option<&LiveWatches>) -> Option<&'static str> {
    let trace = state
        .and_then(|state| state.hardware.as_ref())
        .and_then(|activity| activity.trace.as_ref());
    trace.is_some_and(|trace| {
        trace.native_dropped > 0
            || trace.decoder_health.as_ref().is_some_and(|health| {
                health.overflows > 0
                    || health.rejected > 0
                    || health.clipped > 0
                    || health.resyncs > 0
                    || health.corrupt_bytes > 0
            })
    }).then_some(INCOMPLETE_TRACE)
}
fn capture_field_values(channels: &TraceChannels) -> [String; 4] {
    [
        format!("0x{:08x}", channels.itm_ports.max(1)),
        (if channels.pc_sample_cycles == 0 {
            16384
        } else {
            channels.pc_sample_cycles
        })
        .to_string(),
        channels.probe_interval_ms.to_string(),
        channels.probe_burst_ms.to_string(),
    ]
}
fn capture_input_refresh(
    seeded: &[String; 4],
    current: &[String; 4],
    channels: &TraceChannels,
) -> Option<[String; 4]> {
    let next = capture_field_values(channels);
    (current == seeded && &next != seeded).then_some(next)
}
const CYCLE_PC_CONFLICT: &str = "On-chip Cycle events and PC sampling share a timer. Turn PC sampling off to use the Cycle counter.";
fn cycle_pc_conflict(channels: &TraceChannels) -> bool {
    channels.mode == CaptureMode::OnChip
        && channels.pc_sample_cycles != 0
        && channels.counters.contains(&CounterName::Cyc)
}
fn parse_capture_fields(
    mut channels: TraceChannels,
    fields: [&str; 4],
) -> Result<TraceChannels, String> {
    // Off must remain available while a user is partway through editing any field.
    if channels.mode == CaptureMode::Off {
        return Ok(channels);
    }
    if channels.mode == CaptureMode::OnChip && channels.itm_ports != 0 {
        channels.itm_ports = parse_mask(fields[0])?;
    }
    if channels.mode == CaptureMode::Sampling
        || (channels.mode == CaptureMode::OnChip && channels.pc_sample_cycles != 0)
    {
        channels.pc_sample_cycles = fields[1]
            .trim()
            .parse()
            .map_err(|_| "Enter a PC sampling interval in core cycles")?;
        if channels.pc_sample_cycles == 0 {
            return Err("PC sampling interval must be greater than zero".into());
        }
    }
    if matches!(channels.mode, CaptureMode::Sampling | CaptureMode::Probe) {
        channels.probe_interval_ms = fields[2]
            .trim()
            .parse()
            .map_err(|_| "Enter a whole probe sampling interval in milliseconds")?;
        channels.probe_burst_ms = fields[3]
            .trim()
            .parse()
            .map_err(|_| "Enter a whole probe sampling burst in milliseconds")?;
    }
    channels.validate()?;
    if cycle_pc_conflict(&channels) {
        return Err(CYCLE_PC_CONFLICT.into());
    }
    Ok(channels)
}
impl AcquisitionUi {
    pub(crate) fn reset_session(&mut self) {
        self.attempts.clear();
        self.off_requested.clear();
    }
    fn rows(&self, pc: bool) -> &CaptureRows {
        if pc { &self.pc } else { &self.itm }
    }
    fn rows_mut(&mut self, pc: bool) -> &mut CaptureRows {
        if pc { &mut self.pc } else { &mut self.itm }
    }
}
fn project(journal: &EventJournal, profiles: &PcProfiles, pc: bool, after: u64) -> Vec<CaptureRow> {
    if !pc {
        return journal
            .rows()
            .filter(|event| event.kind == EventKind::Itm && event.id > after)
            .cloned()
            .map(|event| CaptureRow { event, samples: 0, share: 0. })
            .collect();
    }
    let mut rows: Vec<_> = profiles
        .rows()
        .map(|row| CaptureRow {
            event: row.event.clone(),
            samples: row.samples,
            share: 0.,
        })
        .collect();
    let capture_key = |event: &JournalEvent| {
        let mut scope = event.scope.clone();
        scope.image = None;
        scope.security = None;
        scope
    };
    let mut totals = BTreeMap::<EventScope, u64>::new();
    for row in &rows {
        let total = totals.entry(capture_key(&row.event)).or_default();
        *total = total.saturating_add(row.samples);
    }
    for row in &mut rows {
        row.share = row.samples as f32 / totals[&capture_key(&row.event)].max(1) as f32;
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.samples));
    rows
}
fn scope_label(event: &JournalEvent) -> String {
    format!(
        "{} · {} · {}",
        event.scope.core.as_deref().unwrap_or("Core unknown"),
        event.scope.image.as_deref().unwrap_or("Image unresolved"),
        event
            .scope
            .security
            .as_deref()
            .unwrap_or("Security unknown")
    )
}
fn details(row: &CaptureRow) -> String {
    let event = &row.event;
    format!(
        "{}\n{} · {}\nSession: {} · capture: {} · source revision: {}\nEndpoint: {} · clock: {} · producer time: {}",
        scope_label(event),
        event.observation,
        if event.pc.is_some() {
            format!(
                "{} retained samples in {}{}",
                row.samples,
                event.source,
                event.pc.as_ref().and_then(|pc| pc.source.as_ref()).map_or(
                    String::new(),
                    |source| format!("\n{}:{}", source.file, source.line)
                )
            )
        } else {
            event.detail.clone()
        },
        event.scope.session.as_deref().unwrap_or("unknown"),
        event.scope.capture.as_deref().unwrap_or("unknown"),
        event
            .scope
            .source_revision
            .map_or("unknown".into(), |r| r.to_string()),
        event.scope.endpoint.as_deref().unwrap_or("unknown"),
        event.scope.clock.as_deref().unwrap_or("unknown"),
        event
            .source_time_us
            .map_or("unavailable".into(), |t| format!("{t} µs"))
    )
}
fn mask_value(text: &str) -> Result<u32, String> {
    let text = text.trim();
    let value = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        text.parse::<u32>()
    };
    value.map_err(|_| "Enter an ITM port mask from 0 to 0xffffffff (bit 0 selects port 0).".into())
}
pub(crate) fn parse_mask(text: &str) -> Result<u32, String> {
    mask_value(text).and_then(|value| {
        if value == 0 {
            Err("Select at least one ITM port.".into())
        } else {
            Ok(value)
        }
    })
}
impl DebugWorkspace {
    fn accepted_capture(&self, role: &CoreRole) -> Option<&TraceChannels> {
        self.live
            .snapshot
            .live_watches
            .get(role)
            .filter(|watch| {
                self.live.snapshot.connection.is_some()
                    && watch.context.as_ref().is_some_and(|context| {
                        context.role == *role
                            && context.current(self.live.snapshot.connection.as_ref())
                    })
                    && [&watch.hardware, &watch.profile]
                        .into_iter()
                        .flatten()
                        .any(|activity| activity.state == "running")
            })
            .map(|watch| &watch.channels)
            .or_else(|| self.live.snapshot.trace_channels.get(role))
    }
    pub(crate) fn capture_draft(&self, role: &CoreRole) -> TraceChannels {
        self.live
            .trace_ui
            .acquisition
            .drafts
            .get(role)
            .cloned()
            .or_else(|| {
                self.capture_preferences
                    .0
                    .get(&self.watch_workspace())
                    .and_then(|cores| cores.get(role))
                    .cloned()
            })
            .or_else(|| self.accepted_capture(role).cloned())
            .unwrap_or_else(default_capture)
    }
    pub(crate) fn capture_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trace_inputs(window, cx);
        let roles: Vec<_> = self.live.trace_ui.inputs.keys().cloned().collect();
        for role in roles {
            // Once accepted, subsequent changes from Symbol Watches are the form's
            // source of truth. A different local draft remains an unsaved edit.
            if self
                .live
                .trace_ui
                .acquisition
                .drafts
                .get(&role)
                .is_some_and(|draft| self.accepted_capture(&role) == Some(draft))
            {
                self.live.trace_ui.acquisition.drafts.remove(&role);
            }
            let channels = self.capture_draft(&role);
            if let Some(inputs) = self.live.trace_ui.acquisition.inputs.get(&role) {
                if self.live.trace_ui.acquisition.drafts.contains_key(&role) {
                    continue;
                }
                if let Some(seeded) = self.live.trace_ui.acquisition.seeded_inputs.get(&role) {
                    let current = inputs
                        .each_ref()
                        .map(|input| input.read(cx).value().to_string());
                    if let Some(values) = capture_input_refresh(seeded, &current, &channels) {
                        for (input, value) in inputs.iter().zip(&values) {
                            input
                                .update(cx, |input, cx| input.set_value(value.clone(), window, cx));
                        }
                        self.live
                            .trace_ui
                            .acquisition
                            .seeded_inputs
                            .insert(role, values);
                    }
                }
                continue;
            }
            let values = capture_field_values(&channels);
            let inputs = values.clone().map(|value| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx);
                    input.set_value(value, window, cx);
                    input
                })
            });
            self.live
                .trace_ui
                .acquisition
                .seeded_inputs
                .insert(role.clone(), values);
            self.live.trace_ui.acquisition.inputs.insert(role, inputs);
        }
    }
    pub(crate) fn edit_capture(
        &mut self,
        role: CoreRole,
        edit: impl FnOnce(&mut TraceChannels),
        cx: &mut Context<Self>,
    ) {
        let mut channels = self.capture_draft(&role);
        edit(&mut channels);
        self.live.trace_ui.acquisition.drafts.insert(role, channels);
        cx.notify();
    }
    pub(crate) fn select_capture_mode(
        &mut self,
        role: CoreRole,
        mode: CaptureMode,
        cx: &mut Context<Self>,
    ) {
        if mode == CaptureMode::Off {
            self.live.trace_ui.acquisition.off_requested.insert(role.clone());
        }
        self.edit_capture(role.clone(), |channels| {
            channels.mode = mode;
            if matches!(mode, CaptureMode::Sampling | CaptureMode::Probe) && channels.pc_sample_cycles == 0 {
                channels.pc_sample_cycles = 16384;
            }
        }, cx);
        self.apply_capture_edit(role, true, cx);
    }
    pub(crate) fn capture_clock_fields(
        &self,
        role: &CoreRole,
        cx: &App,
    ) -> Result<TraceSettings, String> {
        let inputs = self
            .live
            .trace_ui
            .inputs
            .get(role)
            .ok_or("Configure this core in Setup")?;
        let mut values = [0; 3];
        for (value, input) in values.iter_mut().zip(inputs) {
            let text = input.read(cx).value();
            *value = if text.trim().is_empty() {
                0
            } else {
                text.trim()
                    .parse::<u32>()
                    .map_err(|_| "Enter whole clock rates in Hz")?
            };
        }
        Ok(TraceSettings {
            cpu_hz: values[0],
            trace_hz: values[1],
            swo_hz: values[2],
        })
    }
    /// Only the explicit clock button can arm data watches from Off. A normal
    /// Off edit still stops capture, even if a clock input is invalid.
    pub(crate) fn apply_trace_clocks(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        if !self.recordings.active() && self.capture_draft(&role).mode == CaptureMode::Off {
            if !self.symbol_watch_intents(&role).iter().any(|watch| watch.enabled && watch.source.hardware()) {
                return;
            }
            if let Err(reason) = self.capture_clock_fields(&role, cx) {
                self.live.snapshot.record_error(reason);
                cx.notify();
                return;
            }
            self.edit_capture(role.clone(), |channels| {
                *channels = TraceChannels {
                    mode: CaptureMode::OnChip,
                    probe_interval_ms: channels.probe_interval_ms,
                    probe_burst_ms: channels.probe_burst_ms,
                    ..Default::default()
                };
            }, cx);
        }
        self.apply_capture(role, cx);
    }

    pub(crate) fn apply_capture(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        self.apply_capture_edit(role, false, cx);
    }

    fn apply_capture_edit(&mut self, role: CoreRole, selecting_mode: bool, cx: &mut Context<Self>) {
        if self.recordings.active() {
            self.recordings.error = Some("Close replay before changing trace acquisition.".into());
            cx.notify();
            return;
        }
        let previous_mode = self.capture_preferences.0.get(&self.watch_workspace())
            .and_then(|cores| cores.get(&role)).map(|channels| channels.mode).unwrap_or(CaptureMode::Off);
        let result: Result<(TraceSettings, TraceChannels), String> = (|| {
            let draft = self.capture_draft(&role);
            let values = self
                    .live
                    .trace_ui
                    .acquisition
                    .inputs
                    .get(&role)
                    .map(|inputs| inputs.each_ref().map(|input| input.read(cx).value().to_string()))
                    .unwrap_or_else(|| capture_field_values(&draft));
            let channels = parse_capture_fields(draft, values.each_ref().map(String::as_str))?;
            let settings = if matches!(channels.mode, CaptureMode::Off | CaptureMode::Probe) {
                self.live
                    .snapshot
                    .trace_settings
                    .get(&role)
                    .cloned()
                    .unwrap_or_else(|| self.trace_settings(&role))
            } else if self.live.trace_ui.inputs.contains_key(&role) {
                self.capture_clock_fields(&role, cx)?
            } else {
                self.trace_settings(&role)
            };
            Ok((settings, channels))
        })();
        match result {
            Ok((settings, channels)) => {
                if let Some(inputs) = self.live.trace_ui.acquisition.inputs.get(&role) {
                    let values = inputs
                        .each_ref()
                        .map(|input| input.read(cx).value().to_string());
                    self.live
                        .trace_ui
                        .acquisition
                        .seeded_inputs
                        .insert(role.clone(), values);
                }
                self.live
                    .trace_ui
                    .acquisition
                    .drafts
                    .insert(role.clone(), channels.clone());
                self.capture_preferences
                    .0
                    .entry(self.watch_workspace())
                    .or_default()
                    .insert(role.clone(), channels.clone());
                self.trace_preferences
                    .0
                    .entry(self.watch_workspace())
                    .or_default()
                    .insert(role.clone(), settings.clone());
                self.save_layout();
                if channels.mode == CaptureMode::Off && previous_mode != CaptureMode::Off {
                    self.live.trace_ui.acquisition.off_requested.insert(role.clone());
                } else if channels.mode != CaptureMode::Off {
                    self.live.trace_ui.acquisition.off_requested.remove(&role);
                }
                self.live.trace_ui.acquisition.attempts.remove(&role);
                if let Some(command) = self.restore_capture_command(&role) {
                    self.command(command, cx);
                }
                cx.notify();
            }
            Err(error) => {
                // A rejected mode change must leave its invalid fields reachable.
                // A rejected quick toggle still rolls back to the saved channels.
                if !selecting_mode {
                    self.live.trace_ui.acquisition.drafts.remove(&role);
                }
                self.live.snapshot.record_error(error);
                cx.notify();
            }
        }
    }
    pub(crate) fn restore_capture_command(&mut self, role: &CoreRole) -> Option<Command> {
        // Data watches need on-chip capture even with every capture channel off.
        let data_watches = self.symbol_watch_intents(role).iter().any(|watch| watch.enabled && watch.source.hardware());
        let snapshot = &self.live.snapshot;
        let watch = snapshot.live_watches.get(role);
        if let Some(attempt) = self.live.trace_ui.acquisition.attempts.get_mut(role) {
            attempt.waiting |= watch.is_some_and(|watch| watch.pending);
            attempt.refused |= watch.is_some_and(|watch| watch.request_error.as_deref() == Some("Wait for this core's live-watch update"));
        }
        if snapshot.busy.is_some() || snapshot.needs_refresh
            || snapshot.controls.cores.get(role).is_some_and(|control| control.pending.is_some() || control.needs_refresh)
        {
            return None;
        }
        let connection = snapshot.connection.as_ref()?;
        let core = connection.cores().get(role)?;
        let channels = self.capture_preferences.0.get(&self.watch_workspace())?.get(role)?.clone();
        // Saved Off means no automatic capture; an explicit Off edit still stops
        // this session. Independent data watches may own trace in a later session.
        if channels.mode == CaptureMode::Off && !self.live.trace_ui.acquisition.off_requested.contains(role) { return None; }
        let settings = self.trace_settings(role);
        if watch.is_some_and(|watch| watch.pending || watch.cleanup_uncertain) { return None; }
        let current = watch.filter(|watch| watch.context.as_ref().is_some_and(|context|
            context.role == *role && context.current(Some(connection))));
        let active = current.is_some_and(|watch| [&watch.profile, &watch.hardware].into_iter().flatten()
            .any(|activity| activity.state == "running"));
        let accepted = snapshot.trace_channels.get(role).or_else(|| current.map(|watch| &watch.channels));
        if current.is_some_and(|watch| watch.channels == channels && watch.trace_settings == settings && active)
            || (!channels.enabled() && !data_watches && !active && accepted.is_none_or(|accepted| accepted == &channels))
        {
            self.live.trace_ui.acquisition.attempts.remove(role);
            self.live.trace_ui.acquisition.off_requested.remove(role);
            return None;
        }
        if core.state != bkpt_debug_model::RunState::Halted && !snapshot.captures_while_running(role) { return None; }
        let watches = self.symbol_watch_intents(role);
        // A current context or refusal proves the initial watch restore reached
        // the worker. Do not compare paths: SVD admission canonicalizes them.
        if !watches.is_empty() && current.is_none()
            && !watch.is_some_and(|watch| watch.request_error.is_some()) { return None; }
        let attempt = CaptureAttempt {
            session: connection.session_id().to_owned(),
            incarnation: connection.incarnation(),
            source_revision: core.source_revision,
            channels: channels.clone(),
            settings: settings.clone(),
        };
        // Retry a raced watch admission once; permanent refusals wait for a new
        // session/configuration instead of adding a failed start to every step.
        if let Some(previous) = self.live.trace_ui.acquisition.attempts.get_mut(role)
            .filter(|previous| previous.attempt == attempt)
        {
            let completed_other_update = previous.waiting && watch.is_some_and(|watch| watch.request_error.is_none()
                && watch.error.is_none() && watch.capture_error.is_none());
            if previous.retried || !(previous.refused || completed_other_update) { return None; }
            previous.retried = true;
        } else {
            self.live.trace_ui.acquisition.attempts.insert(role.clone(), CaptureRestore {
                attempt, waiting: false, refused: false, retried: false,
            });
        }
        Some(Command::ConfigureCapture {
            watches, role: role.clone(), settings, channels,
        })
    }
    fn toggle_pc_capture(&mut self, role: CoreRole, enabled: bool, cx: &mut Context<Self>) {
        let data_watches = self.symbol_watch_intents(&role).iter().any(|watch| watch.enabled && watch.source.hardware());
        self.edit_capture(role.clone(), |channels| {
            channels.pc_sample_cycles = if enabled {
                if channels.pc_sample_cycles == 0 { 16384 } else { channels.pc_sample_cycles }
            } else { 0 };
            if enabled && channels.mode == CaptureMode::Off { channels.mode = CaptureMode::OnChip; }
            if !enabled && matches!(channels.mode, CaptureMode::Sampling | CaptureMode::Probe) {
                channels.mode = if data_watches { CaptureMode::OnChip } else { CaptureMode::Off };
            }
            if !enabled && !channels.on_chip_enabled() && !data_watches { channels.mode = CaptureMode::Off; }
        }, cx);
        self.apply_capture(role, cx);
    }
    pub(crate) fn configure_capture(
        &mut self,
        role: CoreRole,
        pc: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let data_watches = self.symbol_watch_intents(&role).iter().any(|watch| watch.enabled && watch.source.hardware());
        self.edit_capture(
            role.clone(),
            |channels| {
                if enabled {
                    channels.mode = CaptureMode::OnChip;
                }
                if pc {
                    channels.pc_sample_cycles = if enabled {
                        if channels.pc_sample_cycles == 0 {
                            16384
                        } else {
                            channels.pc_sample_cycles
                        }
                    } else {
                        0
                    };
                } else {
                    channels.itm_ports = if enabled {
                        channels.itm_ports.max(1)
                    } else {
                        0
                    };
                }
                if !channels.on_chip_enabled() && !data_watches {
                    channels.mode = CaptureMode::Off;
                }
            },
            cx,
        );
        self.apply_capture(role, cx);
    }
    pub(crate) fn capture_status(&self, role: &CoreRole, pc: bool) -> String {
        let saved = self.capture_preferences.0.get(&self.watch_workspace()).and_then(|cores| cores.get(role));
        let waiting = || {
            if saved.is_some_and(|channels| channels.enabled() && (!pc || channels.pc_sample_cycles != 0)) {
                if self.live.snapshot.connection.is_none() {
                    "Enabled · waiting for a debug session"
                } else if self.live.snapshot.connection.as_ref().and_then(|connection| connection.cores().get(role))
                    .is_some_and(|core| core.state == bkpt_debug_model::RunState::Running) && !self.live.snapshot.captures_while_running(role) {
                    "Enabled · pause this core to arm"
                } else {
                    "Enabled · not armed; check capture setup"
                }
            } else { "Off" }.to_owned()
        };
        let Some(state) = self.live.snapshot.live_watches.get(role) else {
            return waiting();
        };
        if state.cleanup_uncertain {
            return "Cleanup uncertain: resolve the capture error before starting again".into();
        }
        if state.pending {
            return "Updating capture…".into();
        }
        if state
            .context
            .as_ref()
            .is_none_or(|context| !context.current(self.live.snapshot.connection.as_ref()))
        {
            return waiting();
        }
        let halted = self
            .live
            .snapshot
            .connection
            .as_ref()
            .and_then(|connection| connection.cores().get(role))
            .is_some_and(|core| core.state == bkpt_debug_model::RunState::Halted);
        if !halted && !self.live.snapshot.captures_while_running(role) && saved.is_some_and(|channels| channels != &state.channels) {
            return "Capture change saved · pause this core to apply".into();
        }
        if state
            .profile
            .as_ref()
            .is_some_and(|activity| activity.state == "running")
        {
            return format!(
                "Probe sampled · {}",
                if halted {
                    "armed; Continue to collect"
                } else {
                    "collecting"
                }
            );
        }
        if let Some(activity) = state
            .hardware
            .as_ref()
            .filter(|activity| activity.state == "running")
        {
            if !pc
                || activity
                    .trace
                    .as_ref()
                    .is_some_and(|trace| trace.applied_pc_sample_cycles != 0)
            {
                return format!(
                    "On-chip SWO · {}",
                    if halted {
                        "armed; Continue to collect"
                    } else {
                        "collecting"
                    }
                );
            }
        }
        waiting()
    }
    pub(crate) fn capture_form(
        &self,
        role: &CoreRole,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let channels = self.capture_draft(role);
        let features = self
            .live
            .snapshot
            .scan
            .as_ref()
            .and_then(|_| {
                let endpoint = self
                    .live
                    .snapshot
                    .connection
                    .as_ref()
                    .and_then(|connection| connection.cores().get(role))
                    .map(|core| core.endpoint.as_str());
                let summary = self.live.snapshot.target_summary(self.live.setup.as_ref(), self.live.single_core.as_ref())?;
                let single = summary.cores.len() == 1;
                summary.cores.into_iter().find(|core| {
                    endpoint == Some(core.id.as_str())
                        || (single && endpoint.is_none_or(|id| id == "default"))
                })
            })
            .map(|core| core.features)
            .unwrap_or_default();
        let support = |label: &str| {
            let feature = features.iter().find(|feature| feature.label == label);
            let (text, color) = match feature {
                Some(feature) if feature.state == TargetSupport::Supported => {
                    return div().hidden();
                }
                Some(feature) if feature.state == TargetSupport::Unsupported => {
                    (format!("Unavailable: {}", feature.reason), p.warn)
                }
                Some(feature) => (
                    format!("Not yet determined: {}", feature.reason),
                    p.text_dim,
                ),
                None if self.live.setup.as_ref().is_some_and(|setup| setup.uses_jlink_library()) => (
                    "Scan target to check support.".into(),
                    p.text_dim,
                ),
                None => (
                    "Support unknown.".into(),
                    p.text_dim,
                ),
            };
            div().text_size(sp(10.)).text_color(color).child(text)
        };
        let section = |title: &str| {
            div()
                .flex()
                .flex_col()
                .gap(sp(6.))
                .flex_1()
                .min_w(sp(210.))
                .p(sp(8.))
                .border_1()
                .border_color(p.border)
                .child(div().text_color(p.text_faint).child(title.to_owned()))
        };
        let mut modes = div().flex().flex_wrap().gap(sp(6.));
        for mode in [CaptureMode::Off, CaptureMode::Sampling, CaptureMode::Probe, CaptureMode::OnChip] {
            let selected = channels.mode == mode;
            let target = role.clone();
            modes = modes.child(
                button(
                    SharedString::from(format!("capture-mode-{:?}-{}", mode, role.0)),
                    mode_label(mode),
                    p,
                )
                .debug_selector(|| format!("capture-mode-{:?}-{}", mode, role.0))
                .when(selected, |button| {
                    button.bg(p.surface_hover).text_color(p.accent)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_capture_mode(target.clone(), mode, cx)
                })),
            );
        }
        modes = modes.child(trace_help(format!("capture-help-{}", role.0),
            "Sampling uses SWO when possible and can fall back to the probe. Probe sampling adds debug-bus traffic. On-chip channels share the SWO stream. Choices persist per core and arm when paused. Continue to collect."));
        let mut body = div().flex().flex_col().gap(sp(8.))
            .child(section("CAPTURE MODE").child(modes)
                .child(div().text_color(p.text_dim).child(self.capture_status(role, false))));
        if channels.mode == CaptureMode::Off {
            return body.into_any_element();
        }
        let Some(inputs) = self.live.trace_ui.acquisition.inputs.get(role) else {
            return body.into_any_element();
        };
        let field = |index: usize, label: &str| {
            div()
                .flex()
                .flex_col()
                .gap(sp(3.))
                .min_w(sp(110.))
                .flex_1()
                .child(
                    div()
                        .text_size(sp(10.))
                        .text_color(p.text_faint)
                        .child(label.to_owned()),
                )
                .child(Input::new(&inputs[index]).small())
        };
        let pc = channels.mode != CaptureMode::Off && channels.pc_sample_cycles != 0;
        let target = role.clone();
        let exceptions = channels.exceptions;
        let exception_role = role.clone();
        let mut dwt = section("DWT SAMPLING")
            .child(
                checkbox(
                    SharedString::from(format!("capture-pc-enabled-{}", role.0)),
                    "PC sampling",
                    pc,
                    p,
                )
                .debug_selector(|| format!("capture-pc-enabled-{}", role.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_pc_capture(target.clone(), !pc, cx)
                })),
            )
            .child(field(1, "PC interval (core cycles)"))
            .child(support("PC sampling on-chip (SWO)"))
            .child(
                checkbox(
                    SharedString::from(format!("capture-exceptions-{}", role.0)),
                    "Exception entry / exit / return",
                    exceptions,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_capture(
                        exception_role.clone(),
                        |channels| channels.exceptions = !exceptions,
                        cx,
                    )
                })),
            )
            .child(support("Exception trace"));
        if let Ok(settings) = self.capture_clock_fields(role, cx) {
            if let Ok(cycles) = inputs[1].read(cx).value().trim().parse::<u32>() {
                if settings.cpu_hz > 0 && cycles > 0 {
                    dwt = dwt.child(div().text_color(p.text_dim).child(format!(
                        "~{:.1} kHz at {:.1} MHz",
                        f64::from(settings.cpu_hz) / f64::from(cycles) / 1000.,
                        f64::from(settings.cpu_hz) / 1_000_000.
                    )));
                }
            }
        }
        let mut counters = section("EVENT COUNTERS").child(support("Event counters"));
        let mut choices = div().flex().flex_wrap().gap(sp(4.));
        for (counter, label) in [
            (CounterName::Cpi, "CPI"),
            (CounterName::Exc, "Exception"),
            (CounterName::Sleep, "Sleep"),
            (CounterName::Lsu, "LSU"),
            (CounterName::Fold, "Fold"),
            (CounterName::Cyc, "Cycle"),
        ] {
            let selected = channels.counters.contains(&counter);
            let target = role.clone();
            choices = choices.child(
                checkbox(
                    SharedString::from(format!("capture-counter-{}-{}", counter.name(), role.0)),
                    label,
                    selected,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_capture(
                        target.clone(),
                        |channels| {
                            channels.counters.retain(|value| value != &counter);
                            if !selected {
                                channels.counters.push(counter);
                            }
                        },
                        cx,
                    )
                })),
            );
        }
        counters = counters.child(choices)
            .when(cycle_pc_conflict(&channels), |card|
                card.child(div().text_color(p.danger).child(CYCLE_PC_CONFLICT)))
            .child(button(SharedString::from(format!("capture-counter-events-{}", role.0)), "View counter events…", p)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.live.events.kind = Some(EventKind::Trace);
                    this.reveal_panel(PanelKind::Events, cx);
                })));
        if channels.mode == CaptureMode::OnChip {
            body = body.child(div().flex().flex_wrap().gap(sp(8.)).child(dwt).child(counters));
        } else if channels.mode == CaptureMode::Sampling {
            body = body.child(section("ON-CHIP INTERVAL").child(field(1, "PC interval (core cycles)")));
        }
        let mask = mask_value(&inputs[0].read(cx).value()).unwrap_or(channels.itm_ports);
        let itm_enabled = channels.itm_ports != 0;
        let target = role.clone();
        let mut itm = section("ITM STIMULUS")
            .child(
                checkbox(
                    SharedString::from(format!("capture-itm-enabled-{}", role.0)),
                    "ITM Console",
                    itm_enabled,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if !itm_enabled && mask == 0 {
                        if let Some(inputs) = this.live.trace_ui.acquisition.inputs.get(&target) {
                            inputs[0].update(cx, |input, cx| input.set_value("0x00000001", window, cx));
                        }
                    }
                    this.edit_capture(
                        target.clone(),
                        |channels| channels.itm_ports = if itm_enabled { 0 } else { mask.max(1) },
                        cx,
                    )
                })),
            )
            .child(support("ITM console"));
        if itm_enabled && channels.mode == CaptureMode::OnChip {
            let mut ports = div().flex().flex_wrap().gap(sp(3.)).max_w(sp(400.));
            for port in 0..32u32 {
                let selected = mask & (1 << port) != 0;
                let target = role.clone();
                ports = ports.child(
                    checkbox(
                        SharedString::from(format!("capture-itm-port-{port}-{}", role.0)),
                        port.to_string(),
                        selected,
                        p,
                    )
                    .min_w(sp(44.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let next = mask ^ (1 << port);
                        if let Some(inputs) = this.live.trace_ui.acquisition.inputs.get(&target) {
                            inputs[0].update(cx, |input, cx| {
                                // A zero draft disables ITM and hides the mask. Leave a
                                // valid seed for Start in the console or automation.
                                input.set_value(format!("0x{:08x}", next.max(1)), window, cx)
                            });
                        }
                        this.edit_capture(target.clone(), |channels| channels.itm_ports = next, cx);
                    })),
                );
            }
            // A simulated core keeps running when a capture stops, so the engine
            // cannot write the ITM off again there.
            let simulated = self.live.setup.as_ref().is_some_and(|setup| setup.uses_simulator());
            itm = itm.child(ports).child(field(0, "ITM port mask")).child(
                div().text_color(p.text_dim).child(if simulated {
                    "Capture takes ownership of selected ports. On a simulator ITM stays enabled after the capture stops."
                } else {
                    "Capture takes ownership of selected ports. Stopping leaves ITM disabled."
                }),
            );
        }
        if matches!(channels.mode, CaptureMode::Sampling | CaptureMode::Probe) {
            let probe = section("PROBE SAMPLING")
                .child(support("PC sampling (probe)"))
                .child(div().flex().flex_wrap().gap(sp(6.)).child(field(2, "Interval (ms)")).child(field(3, "Burst (ms)"))
                    .child(trace_help(format!("probe-help-{}", role.0),
                        "Reads the program counter over the debug bus without SWO. Use intervals of 20–60000 ms and bursts of 1–5 ms.")));
            body = body.child(probe);
        } else {
            body = body.child(itm);
        }
        body.into_any_element()
    }
    fn refresh_capture_rows(&mut self, pc: bool) {
        let snapshot = &self.live.snapshot;
        self.live.trace_ui.acquisition.rows_mut(pc).refresh(
            &snapshot.events,
            &snapshot.pc_profiles,
            pc,
            &snapshot.capture_health,
        );
    }
    #[cfg(feature = "automation")]
    pub(crate) fn capture_health_view_snapshot(
        &mut self,
        pc: bool,
        limit: usize,
    ) -> serde_json::Value {
        self.refresh_capture_rows(pc);
        let view = self.live.trace_ui.acquisition.rows(pc);
        serde_json::json!({"source":if pc {"pc"} else {"itm"}, "count":view.rows.len(), "after":view.after,
            "summary":view.health, "rows":view.rows.iter().take(limit.min(100)).map(|row| {
                let health=self.live.snapshot.capture_health.get(&row.event.scope);
                serde_json::json!({"id":row.event.id,"scope":row.event.scope,
                    "badge":retained_health_badge(health),"detail":retained_health_details(health),"health":health})
            }).collect::<Vec<_>>()})
    }
    pub(crate) fn capture_view(
        &mut self,
        pc: bool,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.capture_inputs(window, cx);
        self.refresh_capture_rows(pc);
        let profiles = &self.live.snapshot.pc_profiles;
        let view = self.live.trace_ui.acquisition.rows(pc);
        let count = view.rows.len();
        let samples = view.samples;
        let sources = view.sources.clone();
        let scroll = view.scroll.clone();
        let retained_health = view.health.clone();
        let palette = *p;
        let prefix = if pc { "pc-capture" } else { "itm-capture" };
        let help = if pc {
            "Statistical PC samples come from the probe or on-chip SWO. Pause to configure, then continue to collect. Totals remain after capture stops."
        } else {
            "Firmware text arrives over SWO. A newline completes each line. Pause to select clocks and ports in Hardware Trace, then continue to collect."
        };
        let mut controls = div().flex().flex_col().gap(sp(7.)).p(sp(8.)).flex_shrink_0();
        if pc {
            let selected = self.live.trace_ui.acquisition.show_line_hits;
            controls = controls.child(self.scan_target_control("pc-scan-target", p, cx))
                .child(checkbox("pc-line-hits", "Show line hits in code", selected, p)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.live.trace_ui.acquisition.show_line_hits = !selected;
                        this.sync_source_markers(cx); cx.notify();
                    })));
        }
        if pc && !sources.is_empty() {
            controls = controls.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(sp(5.))
                    .child("Retained sources:")
                    .children(sources.into_iter().map(|source| {
                        div()
                            .px(sp(5.))
                            .border_1()
                            .border_color(p.border)
                            .rounded(sp(2.))
                            .text_color(p.text_dim)
                            .child(source)
                    })),
            );
        }
        if let Some(setup) = &self.live.setup {
            for core in &setup.session.cores {
                let role = core.role.clone();
                let state = self.live.snapshot.live_watches.get(&role);
                let applied = state
                    .and_then(|state| state.hardware.as_ref())
                    .and_then(|activity| activity.trace.as_ref());
                let source_status = if !pc
                    && state.is_some_and(|state| !state.pending && !state.cleanup_uncertain)
                    && !applied.is_some_and(|trace| trace.itm_enabled && trace.itm_ports != 0)
                {
                    "Off: no ITM source is armed".to_owned()
                } else {
                    self.capture_status(&role, pc)
                };
                let mut card = div()
                    .flex()
                    .flex_col()
                    .gap(sp(4.))
                    .border_b_1()
                    .border_color(p.border)
                    .pb(sp(6.))
                    .child(format!("{} · {} · {}", core.label, role.0, source_status));
                let mut actions = div().flex().flex_wrap().gap(sp(6.)).items_center();
                if pc {
                    for (mode, label) in [
                        (CaptureMode::Sampling, "Sampling (auto)"),
                        (CaptureMode::Probe, "Sample via probe"),
                        (CaptureMode::OnChip, "Sample on-chip"),
                    ] {
                        let channels = self.capture_draft(&role);
                        let chosen = channels.mode == mode && (mode != CaptureMode::OnChip || channels.pc_sample_cycles != 0);
                        let selected = role.clone();
                        actions = actions.child(
                            button(
                                SharedString::from(format!("{prefix}-{:?}-{}", mode, role.0)),
                                format!("{} {label}", if chosen { "●" } else { "○" }),
                                p,
                            )
                            .debug_selector(|| format!("{prefix}-{:?}-{}", mode, role.0))
                            .when(chosen, |button| button.bg(p.surface_hover).text_color(p.accent))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if mode == CaptureMode::OnChip {
                                        this.configure_capture(selected.clone(), true, true, cx);
                                    } else {
                                        this.select_capture_mode(selected.clone(), mode, cx);
                                    }
                                },
                            )),
                        );
                    }
                } else {
                    let start = role.clone();
                    actions = actions.child(
                        button(
                            SharedString::from(format!("{prefix}-start-{}", role.0)),
                            "Start ITM",
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.configure_capture(start.clone(), false, true, cx)
                        })),
                    );
                }
                let stop = role.clone();
                actions = actions
                    .when(!pc, |actions| actions.child(
                        button(
                            SharedString::from(format!("{prefix}-stop-{}", role.0)),
                            "Disable ITM",
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.configure_capture(stop.clone(), false, false, cx)
                        })),
                    ))
                    .child(
                        button(
                            SharedString::from(format!("{prefix}-setup-{}", role.0)),
                            "Hardware Trace setup…",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.live.trace_ui.acquisition.etm_tab = false;
                            this.reveal_panel(PanelKind::HardwareTrace, cx);
                        })),
                    );
                card = card.child(actions);
                if let Some(reason) = state.and_then(|state| state.capture_reason.as_ref()) {
                    card = card.child(div().text_color(p.text_dim).child(reason.clone()));
                }
                if let Some(trace) = applied {
                    let health_color = capture_health_color(state, p);
                    // A simulator has no native receiver: no byte counters, and
                    // its ITM stays enabled once the capture stops.
                    let simulated = self.live.setup.as_ref().is_some_and(|setup| setup.uses_simulator());
                    if trace.itm_adopted {
                        card = card.child(div().text_color(p.warn).child(if simulated {
                            "ITM was already enabled and was taken over; on a simulator it stays enabled after the capture stops."
                        } else {
                            "Existing ITM output was adopted; stopping leaves ITM disabled."
                        }));
                    }
                    let receiver = if simulated {
                        String::new()
                    } else {
                        format!(" · {} received bytes · {} dropped", trace.native_bytes, trace.native_dropped)
                    };
                    card = card.child(div().text_color(health_color).child(format!("SWO {} Hz · clock source {} · ports 0x{:08x} · PC interval {} cycles{receiver}",
                        trace.applied_swo_hz, trace.clock_core_id, trace.itm_ports, trace.applied_pc_sample_cycles)));
                    if let Some(health) = &trace.decoder_health {
                        card = card.child(div().text_color(health_color).child(format!(
                            "{:.0} B/s · {:.1}% · Decoder overflow {} · rejected {} · clipped {} · resync {} · corrupt {}",
                            health.bytes_per_s, health.share_pct, health.overflows, health.rejected,
                            health.clipped, health.resyncs, health.corrupt_bytes
                        )));
                    }
                    if let Some(warning) = capture_health_warning(state) {
                        card = card.child(div().text_color(p.danger).child(warning));
                    }
                }
                // The capture's own failure; a memory watch's shows with that watch.
                if let Some(error) = state.and_then(|state| state.request_error.as_ref().or(state.capture_error.as_ref())
                        .or(state.error.as_ref().filter(|_| state.cleanup_uncertain)))
                {
                    card = card.child(div().text_color(p.danger).child(error.clone()));
                }
                controls = controls.child(card);
            }
        } else {
            controls = controls.child("Configure a session and run Connect & discover in Setup.");
        }
        if retained_health.warnings > 0 {
            let color = if retained_health.incomplete > 0 || retained_health.errors > 0 { p.danger } else { p.warn };
            let mut notice = div().flex().flex_col().gap(sp(3.)).text_color(color)
                .child(format!("Retained capture health · {} incomplete · {} with errors · {} unavailable",
                    retained_health.incomplete, retained_health.errors, retained_health.unavailable));
            if retained_health.incomplete > 0 {
                notice = notice.child(INCOMPLETE_TRACE);
            }
            for (index, entry) in retained_health.notices.iter().enumerate() {
                let detail = entry.detail.clone();
                notice = notice.child(div().id(SharedString::from(format!("{prefix}-health-{index}"))).flex().flex_col().child(div().text_ellipsis().child(format!("{} · {} · {}",
                    entry.scope.core.as_deref().unwrap_or("Core unknown"),
                    entry.scope.capture.as_deref().unwrap_or("Capture unknown"), entry.badge)))
                    .child(div().text_size(sp(9.)).child(entry.detail.lines().next().unwrap_or_default().to_owned()))
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)));
            }
            if retained_health.warnings > retained_health.notices.len() {
                notice = notice.child(format!("{} more captures with warnings; each row retains its own health details.", retained_health.warnings-retained_health.notices.len()));
            }
            controls = controls.child(notice);
        }
        if pc && profiles.evicted_rows > 0 {
            controls = controls.child(div().text_color(p.warn).child(format!("{} older function/capture rows evicted ({} samples). Clear view starts new totals.", profiles.evicted_rows, profiles.evicted_samples)));
        }
        controls = controls.child(
            div()
                .flex()
                .items_center()
                .gap(sp(8.))
                .child(div().flex_1().text_color(p.text_faint).child(if pc {
                    format!("{samples} samples · {count} locations")
                } else {
                    format!("{count} lines")
                }))
                .child(trace_help(format!("{prefix}-help"), help))
                .child(
                    button(
                        SharedString::from(format!("{prefix}-clear")),
                        "Clear view",
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if pc {
                            this.command(Command::ClearPcProfiles, cx);
                            return;
                        }
                        this.live.trace_ui.acquisition.itm.clear_itm(&this.live.snapshot.events);
                        cx.notify();
                    })),
                ),
        );
        let list = uniform_list(
            SharedString::from(format!("{prefix}-rows")),
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, _| {
                range
                    .filter_map(|index| this.live.trace_ui.acquisition.rows(pc).rows.get(index))
                    .map(|row| {
                        let event = &row.event;
                        let health = this.live.snapshot.capture_health.get(&event.scope);
                        let badge = retained_health_badge(health);
                        let health_color = match badge { "Incomplete" | "Capture error" => palette.danger, "Health unavailable" => palette.warn, _ => palette.text_faint };
                        let portion = if pc { format!("\n{:.1}% of retained samples in this capture", row.share * 100.) } else { String::new() };
                        let detail = format!("{}{portion}\nCapture health\n{}", details(row), retained_health_details(health));
                        div()
                            .id(ElementId::Name(format!("{prefix}-row-{}", event.id).into()))
                            .h(sp(if pc { 28. } else { 42. }))
                            .w_full()
                            .px(sp(8.))
                            .py(sp(2.))
                            .flex()
                            .flex_col()
                            .border_b_1()
                            .border_color(palette.border_faint)
                            .when(!pc, |row| {
                                let detail = detail.clone();
                                row.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                            })
                            .when(!pc, |row| row.child(
                                div()
                                    .text_size(sp(9.))
                                    .text_color(health_color)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(format!(
                                        "{}{} · {} · {}",
                                        if badge.is_empty() {String::new()} else {format!("{badge} · ")},
                                        scope_label(event),
                                        event.observation,
                                        event.scope.capture.as_deref().unwrap_or("Capture unknown")
                                    )),
                            ))
                            .child(
                                div()
                                    .text_color(palette.text)
                                    .font_family(MONO_FONT)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .flex().items_center().gap(sp(8.))
                                    .child(div().flex_1().min_w_0().text_ellipsis().child(if pc {
                                        format!(
                                            "{}{}",
                                            event.source,
                                            event
                                                .pc
                                                .as_ref()
                                                .and_then(|pc| pc.source.as_ref())
                                                .map_or(String::new(), |source| format!(
                                                    " · {}:{}",
                                                    source
                                                        .file
                                                        .rsplit(['/', '\\'])
                                                        .next()
                                                        .unwrap_or(&source.file),
                                                    source.line
                                                ))
                                        )
                                    } else {
                                        format!("{} · {}", event.source, event.detail)
                                    }))
                                    .when(pc, |line| line
                                        .child(Popover::new(SharedString::from(format!("pc-info-{}", event.id)))
                                            .anchor(Anchor::TopRight)
                                            .trigger(Button::new(SharedString::from(format!("pc-info-button-{}", event.id)))
                                                .ghost().xsmall().icon(IconName::Info).text_color(health_color))
                                            .content(move |_, _, _| div().id("pc-sample-details")
                                                .debug_selector(|| "pc-sample-details".into())
                                                .w(sp(390.)).max_h(sp(320.)).overflow_y_scroll().p(sp(10.))
                                                .text_size(sp(11.)).text_color(palette.text)
                                                .flex().flex_col().gap(sp(4.))
                                                .children(detail.lines().map(|line| div().child(line.to_owned())))
                                                .into_any_element()))
                                        .child(div().flex_shrink_0().child(row.samples.to_string()))
                                        .child(div().w(sp(64.)).h(sp(6.)).flex_shrink_0().bg(palette.border_faint)
                                            .child(div().h_full().w(relative(row.share.clamp(0., 1.))).bg(palette.accent)))),
                            )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&scroll)
        .flex_1()
        .min_h_0();
        div().id(SharedString::from(format!("{prefix}-view"))).size_full().flex().flex_col().min_w_0().min_h_0().bg(p.well).text_size(sp(11.))
            .child(div().id(SharedString::from(format!("{prefix}-controls"))).max_h(sp(310.)).overflow_y_scroll().child(controls))
            .when(count == 0, |body| body.child(div().p(sp(8.)).text_color(p.text_dim).child(if pc { "No samples yet." } else { "No ITM output yet." })))
            .child(list).into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use super::{
        CapturePreferences, default_capture, mask_value, parse_capture_fields, parse_mask, project,
    };
    use bkpt_debug_runtime::{
        CaptureMode, CounterName, EventJournal, EventKind, JournalEvent, PcProfiles,
    };
    use gpui::AppContext;

    struct PcView(gpui::Entity<crate::DebugWorkspace>);
    impl gpui::Render for PcView {
        fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::{prelude::*, div, px};
            let view = self.0.update(cx, |workspace, cx| workspace.capture_view(true, &va_gpui_kit::theme::current_palette(cx), window, cx));
            div().w(px(700.)).h(px(500.)).flex().child(view)
        }
    }
    #[gpui::test]
    fn pc_details_open_only_when_the_info_button_is_clicked(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut event = JournalEvent::new(EventKind::Pc, "prvIdleTask", "PC sample", Default::default());
            event.pc = Some(serde_json::from_value(serde_json::json!({"pc":"0x08000100","count":123})).unwrap());
            workspace.live.snapshot.pc_profiles.record(event);
        });
        let content = cx.new(|_| PcView(workspace));
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
        cx.update_window(window.into(), |_, window, cx| {
            window.refresh(); window.draw(cx).clear(cx);
            let info = window.debug_element_bounds("pc-info-button-1").expect("visible info button");
            assert!(window.debug_element_bounds("pc-sample-details").is_none());
            window.simulate_mouse_move(info.center(), cx);
            window.refresh(); window.draw(cx).clear(cx);
            assert!(window.debug_element_bounds("pc-sample-details").is_none(), "hover must not open the details");
            window.simulate_input(gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: info.center(), button: gpui::MouseButton::Left, click_count: 1, ..Default::default()
            }), cx);
            window.refresh(); window.draw(cx).clear(cx);
            assert!(window.debug_element_bounds("pc-sample-details").is_some());
        }).unwrap();
    }
    fn health_fixture() -> bkpt_debug_runtime::CaptureHealth {
        serde_json::from_value(serde_json::json!({
            "key":{"session":"session","incarnation":1,"core":"core","endpoint":"default","capture":"old","source_revision":1},
            "kind":"hardware_trace","native_dropped":0,"decoder_health":{"overflows":0,"rejected":0,"clipped":9,"resyncs":0,"corrupt_bytes":0},
            "terminal":true,"finalized":true,"final_status_known":true,"acquisition_error":null,"cleanup_error":null
        })).unwrap()
    }
    fn health_scope(capture: &str) -> bkpt_debug_runtime::EventScope {
        bkpt_debug_runtime::EventScope {
            session: Some("session".into()),
            incarnation: Some(1),
            core: Some("core".into()),
            endpoint: Some("default".into()),
            capture: Some(capture.into()),
            source_revision: Some(1),
            ..Default::default()
        }
    }
    #[test]
    fn retained_loss_keeps_exact_counts_without_tainting_a_clean_new_capture() {
        use super::*;
        let old = health_fixture();
        let mut new = old.clone();
        Arc::make_mut(&mut new.key).capture = "new".into();
        new.decoder_health.as_mut().unwrap().clipped = 0;
        assert!(
            capture_health_warning(None).is_none(),
            "Off has no live owner"
        );
        assert_eq!(retained_health_badge(Some(&old)), "Incomplete");
        assert!(retained_health_details(Some(&old)).contains("clipped 9"));
        assert!(retained_health_details(Some(&old)).contains("Final status received"));
        assert_eq!(retained_health_badge(Some(&new)), "");
        let mut summary = RetainedHealthSummary::default();
        summary.observe(&health_scope("old"), Some(&old));
        summary.observe(&health_scope("new"), Some(&new));
        assert_eq!(
            (summary.captures, summary.incomplete, summary.warnings),
            (2, 1, 1)
        );
        assert_eq!(summary.notices[0].scope.capture.as_deref(), Some("old"));
        for capture in 0..8 {
            summary.observe(&health_scope(&format!("old-{capture}")), Some(&old));
        }
        assert_eq!(summary.warnings, 9);
        assert_eq!(
            summary.notices.len(),
            4,
            "retained notices are bounded independently of row count"
        );
    }
    #[test]
    fn retained_health_distinguishes_loss_unknown_final_status_and_errors() {
        use super::*;
        let mut health = health_fixture();
        health.decoder_health = Some(Default::default());
        health.final_status_known = false;
        assert_eq!(retained_health_badge(Some(&health)), "Health unavailable");
        assert!(retained_health_details(Some(&health)).contains("last reported counters retained"));
        health.acquisition_error = Some("receiver failed".into());
        health.cleanup_error = Some("cleanup unresolved".into());
        assert_eq!(retained_health_badge(Some(&health)), "Capture error");
        let detail = retained_health_details(Some(&health));
        assert!(detail.contains("receiver failed") && detail.contains("cleanup unresolved"));
        health.native_dropped = u64::MAX;
        let loss = health.decoder_health.as_mut().unwrap();
        loss.overflows = u64::MAX;
        loss.rejected = u64::MAX;
        loss.clipped = u64::MAX;
        loss.resyncs = u64::MAX;
        loss.corrupt_bytes = u64::MAX;
        assert_eq!(retained_health_badge(Some(&health)), "Incomplete");
        for label in [
            "dropped", "overflow", "rejected", "clipped", "resync", "corrupt",
        ] {
            assert!(
                retained_health_details(Some(&health)).contains(&format!("{label} {}", u64::MAX))
            );
        }
        assert_eq!(retained_health_badge(None), "Health unavailable");
        assert!(retained_health_details(None).contains("completeness is unknown"));
        health.native_dropped = 0;
        health.decoder_health = None;
        health.final_status_known = true;
        health.acquisition_error = None;
        health.cleanup_error = None;
        health.kind = "pc_profile".into();
        assert_eq!(
            retained_health_badge(Some(&health)),
            "",
            "probe PC capture does not require SWO decoder health"
        );
    }
    #[test]
    fn retained_scope_projection_and_clear_preserve_capture_identity() {
        use super::*;
        let row = |mut scope: EventScope, image: &str| {
            scope.image = Some(image.into());
            CaptureRow {
                event: Arc::new(JournalEvent::new(EventKind::Itm, "firmware", "text", scope)),
                samples: 1,
                share: 0.,
            }
        };
        let old = health_scope("old");
        let mut other_session = old.clone();
        other_session.session = Some("another-session".into());
        let mut other_revision = old.clone();
        other_revision.source_revision = Some(2);
        let rows = vec![
            row(old.clone(), "secure"),
            row(old.clone(), "nonsecure"),
            row(health_scope("new"), "app"),
            row(other_session, "app"),
            row(other_revision, "app"),
        ];
        let (samples, _, scopes) = capture_projection(&rows);
        assert_eq!(
            (samples, scopes.len()),
            (5, 4),
            "image rows share health, different captures/sessions/revisions do not"
        );
        let mut journal = EventJournal::default();
        for row in rows {
            journal.push(row.event.as_ref().clone());
        }
        let profiles = PcProfiles::default();
        let health = CaptureHealthStore::default();
        let mut view = CaptureRows::default();
        view.refresh(&journal, &profiles, false, &health);
        assert_eq!(view.health.captures, 4);
        assert_eq!(view.health.unavailable, 4);
        let cached = view.health.clone();
        let rows_ptr = view.rows.as_ptr();
        view.refresh(&journal, &profiles, false, &health);
        assert!(Arc::ptr_eq(&cached, &view.health));
        assert_eq!(rows_ptr, view.rows.as_ptr());
        let mut changed_health = health.clone();
        changed_health.revision = 1;
        view.refresh(&journal, &profiles, false, &changed_health);
        assert!(!Arc::ptr_eq(&cached, &view.health));
        assert_eq!(
            rows_ptr,
            view.rows.as_ptr(),
            "health-only refresh reuses projected rows"
        );
        view.after = journal.rows().last().unwrap().id;
        view.refresh(&journal, &profiles, false, &changed_health);
        assert_eq!(
            (view.rows.len(), view.health.captures, view.health.warnings),
            (0, 0, 0)
        );
        journal.push(JournalEvent::new(
            EventKind::Itm,
            "firmware",
            "new text",
            health_scope("new"),
        ));
        view.refresh(&journal, &profiles, false, &changed_health);
        assert_eq!(view.health.captures, 1);
        assert_eq!(view.health_scopes[0].capture.as_deref(), Some("new"));
    }
    #[test]
    fn retained_loss_projection_survives_off_and_new_capture_until_each_view_is_cleared() {
        use super::*;
        let old = health_fixture();
        let mut new = old.clone();
        Arc::make_mut(&mut new.key).capture = "new".into();
        new.decoder_health = Some(Default::default());
        new.terminal = false;
        new.final_status_known = false;
        let lookup = |scope: &EventScope| match scope.capture.as_deref() {
            Some("old") => Some(&old),
            Some("new") => Some(&new),
            _ => None,
        };
        let mut journal = EventJournal::default();
        let mut profiles = PcProfiles::default();
        for capture in ["old", "new"] {
            journal.push(JournalEvent::new(
                EventKind::Itm,
                "firmware",
                "text",
                health_scope(capture),
            ));
            let mut event =
                JournalEvent::new(EventKind::Pc, "function", "sample", health_scope(capture));
            event.pc = Some(
                serde_json::from_value(serde_json::json!({"pc":"0x08000100","count":3})).unwrap(),
            );
            profiles.record(event);
        }
        let health = CaptureHealthStore::default();
        let mut itm = CaptureRows::default();
        let mut pc = CaptureRows::default();
        // No live watch owner is needed: the projected records select their
        // own receipt, including an old final loss beside a new clean owner.
        for (view, is_pc) in [(&mut itm, false), (&mut pc, true)] {
            view.refresh(&journal, &profiles, is_pc, &health);
            view.refresh_health(1, lookup);
            assert_eq!(
                (
                    view.health.captures,
                    view.health.incomplete,
                    view.health.unavailable
                ),
                (2, 1, 0)
            );
            assert_eq!(view.health.notices[0].scope.capture.as_deref(), Some("old"));
            assert!(view.health.notices[0].detail.contains("clipped 9"));
            assert_eq!(retained_health_badge(lookup(&health_scope("new"))), "");
        }
        itm.after = journal.rows().last().unwrap().id;
        itm.refresh(&journal, &profiles, false, &health);
        itm.refresh_health(1, lookup);
        assert_eq!((itm.rows.len(), itm.health.warnings), (0, 0));
        assert_eq!(
            pc.health.incomplete, 1,
            "clearing ITM must not erase PC loss provenance"
        );
        profiles.clear();
        pc.refresh(&journal, &profiles, true, &health);
        pc.refresh_health(1, lookup);
        assert_eq!(
            (pc.rows.len(), pc.health.captures, pc.health.warnings),
            (0, 0, 0)
        );
        journal.push(JournalEvent::new(
            EventKind::Itm,
            "firmware",
            "later text",
            health_scope("new"),
        ));
        itm.refresh(&journal, &profiles, false, &health);
        itm.refresh_health(1, lookup);
        assert_eq!(
            (itm.rows.len(), itm.health.captures, itm.health.warnings),
            (1, 1, 0)
        );
        assert_eq!(
            old.decoder_health.as_ref().unwrap().clipped,
            9,
            "a local clear does not rewrite retained receipts"
        );
    }
    #[test]
    fn replacement_store_resets_itm_cursor_and_equal_revision_pc_projection() {
        use super::*;
        let fill = |capture: &str| {
            let mut journal = EventJournal::default();
            for _ in 0..2 {
                journal.push(JournalEvent::new(EventKind::Itm, capture, "text", health_scope(capture)));
            }
            let mut profiles = PcProfiles::default();
            let mut event = JournalEvent::new(EventKind::Pc, capture, "sample", health_scope(capture));
            event.pc = Some(serde_json::from_value(serde_json::json!({"pc":"0x08000100","count":3})).unwrap());
            profiles.record(event);
            (journal, profiles)
        };
        let (old_journal, old_profiles) = fill("old");
        let health = CaptureHealthStore::default();
        let mut itm = CaptureRows::default();
        let mut pc = CaptureRows::default();
        let mut not_yet_rendered = CaptureRows::default();
        not_yet_rendered.clear_itm(&old_journal);
        not_yet_rendered.refresh(&old_journal, &old_profiles, false, &health);
        assert_eq!(not_yet_rendered.after, 2);
        assert!(not_yet_rendered.rows.is_empty(), "clear before first render must stay cleared");
        itm.refresh(&old_journal, &old_profiles, false, &health);
        pc.refresh(&old_journal, &old_profiles, true, &health);
        itm.clear_itm(&old_journal);
        itm.refresh(&old_journal, &old_profiles, false, &health);
        assert!(itm.rows.is_empty());
        itm.refresh(&old_journal.clone(), &old_profiles.clone(), false, &health);
        assert_eq!(itm.after, 2, "snapshot cloning must preserve a local clear");
        assert!(itm.rows.is_empty());
        let (mut new_journal, new_profiles) = fill("new");
        assert_eq!((new_journal.revision, new_journal.generation), (old_journal.revision, old_journal.generation));
        assert_eq!((new_profiles.revision, new_profiles.generation), (old_profiles.revision, old_profiles.generation));
        itm.refresh(&new_journal, &new_profiles, false, &health);
        pc.refresh(&new_journal, &new_profiles, true, &health);
        assert_eq!((itm.after, itm.rows.len()), (0, 2));
        for view in [&itm, &pc] {
            assert!(view.rows.iter().all(|row| row.event.source == "new"));
            assert_eq!(view.health_scopes.len(), 1);
            assert_eq!(view.health_scopes[0].capture.as_deref(), Some("new"));
        }
        itm.after = new_journal.rows().last().unwrap().id;
        new_journal.clear();
        new_journal.push(JournalEvent::new(EventKind::Itm, "later", "text", health_scope("new")));
        itm.refresh(&new_journal, &new_profiles, false, &health);
        assert_eq!(itm.after, 2, "clearing events preserves the instance and monotonic row IDs");
        assert_eq!(itm.rows.len(), 1);
        assert_eq!(itm.rows[0].event.source, "later");
    }
    #[test]
    fn capture_health_warns_for_each_loss_counter_in_every_theme() {
        use bkpt_debug_runtime::LiveWatches;
        use serde_json::{Value, json};
        use va_gpui_kit::theme::{Palette, ThemeKind};

        let mut activity = json!({
            "activity_id":"trace", "session_id":"session", "core_id":"core",
            "kind":"hardware_trace", "state":"running", "samples":1, "retained":1,
            "history_limit":128, "evicted":0, "discarded":0,
            "trace": {
                "output":"trace", "recording":"trace.vadb", "finalized":false, "empty":false,
                "source_manifest":"sources.json", "source_revision":1,
                "image_set":{"primary_image":"app", "images":[{"id":"app", "elf":"app.elf"}]},
                "image_identities":{"app":"build"}, "image_attribution":"unique",
                "cpu_hz":64000000, "requested_swo_hz":2000000, "applied_swo_hz":2000000,
                "itm_port":0, "itm_ports":1, "itm_enabled":true, "itm_adopted":false,
                "exceptions":false, "counters":[], "watches":[], "applied_watches":[],
                "pc_sample_cycles":16384, "applied_pc_sample_cycles":16384, "timestamps":0,
                "continuous":true, "clock_core_id":"core", "native_bytes":1024,
                "native_dropped":0
            }
        });
        for theme in [ThemeKind::Dark, ThemeKind::Graphite, ThemeKind::Light] {
            let palette = Palette::for_theme(theme);
            let color = |activity: &Value| {
                super::capture_health_color(
                    Some(&LiveWatches {
                        hardware: Some(serde_json::from_value(activity.clone()).unwrap()),
                        ..Default::default()
                    }),
                    &palette,
                )
            };
            assert_eq!(super::capture_health_color(None, &palette), palette.text_dim);
            activity["trace"]["native_dropped"] = json!(0);
            activity["trace"]["decoder_health"] = Value::Null;
            assert_eq!(color(&activity), palette.text_dim);
            activity["trace"]["native_dropped"] = json!(1);
            assert_eq!(color(&activity), palette.danger);
            activity["trace"]["native_dropped"] = json!(0);
            let healthy = json!({
                "bytes_per_s":8192.0, "share_pct":3.0, "overflows":0, "rejected":0,
                "clipped":0, "resyncs":0, "corrupt_bytes":0
            });
            activity["trace"]["decoder_health"] = healthy.clone();
            assert_eq!(color(&activity), palette.text_dim);
            for counter in ["overflows", "rejected", "clipped", "resyncs", "corrupt_bytes"] {
                activity["trace"]["decoder_health"] = healthy.clone();
                activity["trace"]["decoder_health"][counter] = json!(1);
                assert_eq!(color(&activity), palette.danger, "{counter}");
            }
            activity["trace"]["decoder_health"] = healthy;
            activity["trace"]["native_dropped"] = json!(1);
            assert_eq!(color(&activity), palette.danger);
            activity["trace"]["native_dropped"] = json!(u64::MAX);
            for counter in ["overflows", "rejected", "clipped", "resyncs", "corrupt_bytes"] {
                activity["trace"]["decoder_health"][counter] = json!(u64::MAX);
            }
            assert_eq!(color(&activity), palette.danger);
            activity["trace"]["native_dropped"] = json!(0);
            assert_eq!(color(&activity), palette.danger);
        }
    }
    #[cfg(feature = "automation")]
    #[gpui::test]
    fn health_hook_uses_the_visible_projection_and_bounds_evidence(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            for index in 0..105 {
                let scope = health_scope(&format!("capture-{index}"));
                workspace.live.snapshot.events.push(JournalEvent::new(
                    EventKind::Itm,
                    "ITM",
                    "text",
                    scope.clone(),
                ));
                let mut event = JournalEvent::new(EventKind::Pc, "function", "sample", scope);
                event.pc = Some(
                    serde_json::from_value(serde_json::json!({"pc":"0x08000100","count":1}))
                        .unwrap(),
                );
                workspace.live.snapshot.pc_profiles.record(event);
            }
            for pc in [false, true] {
                let output = workspace.capture_health_view_snapshot(pc, usize::MAX);
                assert_eq!(output["source"], if pc { "pc" } else { "itm" });
                assert_eq!(output["count"], 105);
                assert_eq!(output["rows"].as_array().unwrap().len(), 100);
                assert_eq!(
                    output["summary"]["unavailable"], 105,
                    "missing receipts must not be reported clean"
                );
                assert_eq!(output["summary"]["notices"].as_array().unwrap().len(), 4);
                assert!(output["rows"][0]["health"].is_null());
                let cached = workspace.live.trace_ui.acquisition.rows(pc).health.clone();
                let counts_only = workspace.capture_health_view_snapshot(pc, 0);
                assert!(counts_only["rows"].as_array().unwrap().is_empty());
                assert_eq!(counts_only["summary"], output["summary"]);
                assert!(std::sync::Arc::ptr_eq(
                    &cached,
                    &workspace.live.trace_ui.acquisition.rows(pc).health
                ));
            }
            workspace.live.trace_ui.acquisition.itm.after =
                workspace.live.snapshot.events.rows().last().unwrap().id;
            let itm = workspace.capture_health_view_snapshot(false, 100);
            assert_eq!(
                (itm["count"].as_u64(), itm["summary"]["warnings"].as_u64()),
                (Some(0), Some(0))
            );
            assert_eq!(
                workspace.capture_health_view_snapshot(true, 100)["count"],
                105
            );
            workspace.live.snapshot.pc_profiles.clear();
            let pc = workspace.capture_health_view_snapshot(true, 100);
            assert_eq!(
                (pc["count"].as_u64(), pc["summary"]["warnings"].as_u64()),
                (Some(0), Some(0))
            );
        });
    }
    #[gpui::test]
    fn disconnected_mode_changes_do_not_admit_capture(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            for mode in [
                CaptureMode::OnChip,
                CaptureMode::Sampling,
                CaptureMode::Probe,
                CaptureMode::Off,
            ] {
                workspace.select_capture_mode("core".into(), mode, cx);
                assert_eq!(workspace.capture_draft(&"core".into()).mode, mode);
                assert!(workspace.live.snapshot.error.is_none());
                assert!(workspace.live.snapshot.trace_channels.is_empty());
                assert!(workspace.live.snapshot.live_watches.is_empty());
            }
            workspace.apply_capture("core".into(), cx);
            assert!(workspace.live.snapshot.error.is_none());
            assert_eq!(workspace.capture_preferences.0[&workspace.watch_workspace()][&"core".into()].mode, CaptureMode::Off);
            assert!(workspace.live.snapshot.trace_channels.is_empty());
        });
    }
    #[gpui::test]
    fn accepted_data_watch_capture_seeds_form_without_replacing_local_choices(
        cx: &mut gpui::TestAppContext,
    ) {
        use bkpt_debug_model::{CoreState, DebugSession, RunState};
        use bkpt_debug_runtime::{LiveWatches, SymbolContext, TraceChannels, config::Setup};
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            let mut model = DebugSession::new(Setup::draft(std::env::temp_dir()).session).unwrap();
            model
                .connect(
                    "session".into(),
                    0,
                    vec![CoreState {
                        role: role.clone(),
                        endpoint: "ap0".into(),
                        state: RunState::Halted,
                        state_revision: 1,
                        stop_id: 1,
                        source_revision: 2,
                        artifacts: [("app".into(), "build".into())].into(),
                        capabilities: Default::default(),
                    }],
                )
                .unwrap();
            workspace.live.snapshot.connection = model.connection().cloned();
            workspace
                .capture_preferences
                .0
                .entry(workspace.watch_workspace())
                .or_default()
                .insert(role.clone(), default_capture());
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::Off);
            let accepted = TraceChannels {
                mode: CaptureMode::OnChip,
                pc_sample_cycles: 0,
                ..Default::default()
            };
            workspace.live.snapshot.live_watches.insert(
                role.clone(),
                LiveWatches {
                    channels: accepted.clone(),
                    context: Some(SymbolContext {
                        role: role.clone(),
                        session: Some("session".into()),
                        source_revision: Some(2),
                        identities: [("app".into(), "build".into())].into(),
                    }),
                    hardware: Some(
                        serde_json::from_value(serde_json::json!({
                            "activity_id":"data-trace", "session_id":"session", "core_id":"ap0",
                            "kind":"hardware_trace", "state":"running", "samples":0, "retained":0,
                            "history_limit":128, "evicted":0, "discarded":0
                        }))
                        .unwrap(),
                    ),
                    ..Default::default()
                },
            );
            // The first SetLiveWatches result does not publish trace_channels.
            assert!(workspace.live.snapshot.trace_channels.is_empty());
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::Off, "Explicit saved choices take precedence over transient capture state");
            assert!(workspace.restore_capture_command(&role).is_none(), "Saved Off must not stop independent data watches in a new session");
            workspace.apply_capture(role.clone(), cx);
            assert!(!workspace.live.trace_ui.acquisition.off_requested.contains(&role));
            workspace.configure_capture(role.clone(), false, false, cx);
            assert!(!workspace.live.trace_ui.acquisition.off_requested.contains(&role), "Disabling ITM while already Off must not stop independent trace");
            workspace.live.trace_ui.acquisition.drafts.clear();
            workspace.capture_preferences.0.clear();
            assert_eq!(workspace.capture_draft(&role), accepted);
            workspace
                .live
                .snapshot
                .live_watches
                .get_mut(&role)
                .unwrap()
                .context
                .as_mut()
                .unwrap()
                .session = Some("old".into());
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::Off);
            workspace
                .live
                .snapshot
                .live_watches
                .get_mut(&role)
                .unwrap()
                .context
                .as_mut()
                .unwrap()
                .session = Some("session".into());
            workspace.edit_capture(role.clone(), |channels| channels.exceptions = true, cx);
            workspace
                .live
                .snapshot
                .live_watches
                .get_mut(&role)
                .unwrap()
                .channels = default_capture();
            let edited = workspace.capture_draft(&role);
            assert_eq!(edited.mode, CaptureMode::OnChip);
            assert!(edited.exceptions);
            workspace.live.trace_ui.acquisition.drafts.clear();
            workspace.live.snapshot.connection = None;
            workspace
                .live
                .snapshot
                .live_watches
                .get_mut(&role)
                .unwrap()
                .channels = accepted;
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::Off);
        });
    }
    #[test]
    fn accepted_capture_refreshes_untouched_fields_and_preserves_partial_input() {
        let seeded = super::capture_field_values(&default_capture());
        let mut accepted = default_capture();
        accepted.itm_ports = 0x80000001;
        accepted.pc_sample_cycles = 8192;
        accepted.probe_interval_ms = 250;
        assert_eq!(
            super::capture_input_refresh(&seeded, &seeded, &accepted),
            Some(super::capture_field_values(&accepted))
        );
        let mut editing = seeded.clone();
        editing[0] = "0x".into();
        assert!(super::capture_input_refresh(&seeded, &editing, &accepted).is_none());
    }
    #[gpui::test]
    fn convenience_buttons_preserve_the_saved_per_core_setup(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "core".into();
            let saved = bkpt_debug_runtime::TraceChannels {
                mode: CaptureMode::Off,
                itm_ports: 0x80000001,
                pc_sample_cycles: 8192,
                exceptions: true,
                counters: vec![CounterName::Exc],
                probe_interval_ms: 250,
                probe_burst_ms: 3,
            };
            workspace
                .capture_preferences
                .0
                .entry(workspace.watch_workspace())
                .or_default()
                .insert(role.clone(), saved.clone());
            for pc in [false, true] {
                workspace.live.trace_ui.acquisition.drafts.clear();
                workspace.configure_capture(role.clone(), pc, true, cx);
                let mut expected = saved.clone();
                expected.mode = CaptureMode::OnChip;
                assert_eq!(workspace.capture_draft(&role), expected);
                assert!(workspace.live.snapshot.trace_channels.is_empty());
            }
            workspace.configure_capture(role.clone(), true, false, cx);
            let mut expected = saved;
            expected.mode = CaptureMode::OnChip;
            expected.pc_sample_cycles = 0;
            assert_eq!(workspace.capture_draft(&role), expected);
        });
    }
    fn capture_connection(session: &str, running: bool, revision: u64) -> bkpt_debug_model::Connection {
        use bkpt_debug_model::{CoreState, DebugSession, RunState};
        let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
        setup.session.cores = ["application", "radio"].into_iter().map(|role| {
            let mut core = setup.session.cores[0].clone();
            core.role = role.into();
            core
        }).collect();
        let mut model = DebugSession::new(setup.session).unwrap();
        model.connect(session.into(), 0, ["application", "radio"].into_iter().map(|role| CoreState {
            role: role.into(), endpoint: role.into(),
            state: if running { RunState::Running } else { RunState::Halted },
            state_revision: revision, stop_id: revision, source_revision: 2,
            artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
        }).collect()).unwrap();
        model.connection().cloned().unwrap()
    }
    #[gpui::test]
    fn saved_capture_rearms_per_core_and_session_without_retrying_every_snapshot(cx: &mut gpui::TestAppContext) {
        use bkpt_debug_runtime::{Command, LiveWatches};
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.configure_capture(role.clone(), true, true, cx);
            let requested = workspace.capture_draft(&role);
            assert!(workspace.capture_status(&role, true).contains("waiting for a debug session"));
            assert!(workspace.restore_capture_command(&role).is_none());
            workspace.live.trace_ui.acquisition.drafts.clear();
            workspace.live.snapshot.connection = Some(capture_connection("first", true, 1));
            assert_eq!(workspace.capture_draft(&role), requested);
            assert!(workspace.restore_capture_command(&role).is_none());
            assert!(workspace.capture_status(&role, true).contains("pause this core"));
            workspace.live.snapshot.connection = Some(capture_connection("first", false, 2));
            let Some(Command::ConfigureCapture { role: target, channels, .. }) = workspace.restore_capture_command(&role) else { panic!("Capture should restore at a halt"); };
            assert_eq!(target, role);
            assert_eq!(channels, requested);
            assert!(workspace.restore_capture_command(&"radio".into()).is_none());
            workspace.live.snapshot.live_watches.insert(role.clone(), LiveWatches {
                request_error: Some("Unsupported capture".into()), ..Default::default()
            });
            for _ in 0..20 { assert!(workspace.restore_capture_command(&role).is_none()); }
            workspace.live.snapshot.connection = Some(capture_connection("first", false, 4));
            assert!(workspace.restore_capture_command(&role).is_none(), "Stepping must not repeatedly retry a permanent refusal");
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().request_error = Some("Wait for this core's live-watch update".into());
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().pending = true;
            assert!(workspace.restore_capture_command(&role).is_none());
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().pending = false;
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().request_error = None;
            assert!(workspace.restore_capture_command(&role).is_some(), "Retry raced admission once even when completion overwrites the refusal");
            assert!(workspace.restore_capture_command(&role).is_none());
            workspace.live.snapshot.connection = Some(capture_connection("second", false, 1));
            assert!(workspace.restore_capture_command(&role).is_some(), "A new session retries the saved request");
            let context = workspace.catalog_context(&role);
            workspace.live.snapshot.live_watches.insert(role.clone(), LiveWatches {
                context: Some(context), channels: requested.clone(), trace_settings: workspace.trace_settings(&role),
                hardware: Some(serde_json::from_value(serde_json::json!({
                    "activity_id":"trace", "session_id":"second", "core_id":"application", "kind":"hardware_trace", "state":"running",
                    "samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0
                })).unwrap()), ..Default::default()
            });
            workspace.live.snapshot.connection = Some(capture_connection("second", true, 2));
            assert!(workspace.restore_capture_command(&role).is_none());
            workspace.live.snapshot.connection = Some(capture_connection("second", false, 3));
            assert!(workspace.restore_capture_command(&role).is_none(), "Pausing a healthy capture must not restart it");
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().hardware.as_mut().unwrap().state = "stopped".into();
            assert!(workspace.restore_capture_command(&role).is_some(), "A capture stopped at a new halt is rearmed");
            assert!(workspace.restore_capture_command(&role).is_none());
            let mut disabled = requested.clone();
            disabled.mode = CaptureMode::Off;
            workspace.capture_preferences.0.get_mut(&workspace.watch_workspace()).unwrap().insert(role.clone(), disabled);
            workspace.live.trace_ui.acquisition.off_requested.insert(role.clone());
            assert!(workspace.restore_capture_command(&role).is_some(), "Disabling a stopped capture must also clear the runtime's remembered channels");
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().cleanup_uncertain = true;
            workspace.live.snapshot.connection = Some(capture_connection("second", false, 5));
            assert!(workspace.restore_capture_command(&role).is_none());
        });
    }
    #[gpui::test]
    fn pc_toggle_persists_while_running_and_preserves_other_on_chip_channels(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.edit_capture(role.clone(), |channels| {
                channels.mode = CaptureMode::OnChip;
                channels.itm_ports = 0x80;
                channels.exceptions = true;
                channels.pc_sample_cycles = 8192;
            }, cx);
            workspace.apply_capture(role.clone(), cx);
            workspace.live.snapshot.connection = Some(capture_connection("first", true, 1));
            workspace.toggle_pc_capture(role.clone(), false, cx);
            workspace.live.trace_ui.acquisition.drafts.clear();
            let disabled = workspace.capture_draft(&role);
            assert_eq!(disabled.pc_sample_cycles, 0);
            assert_eq!(disabled.mode, CaptureMode::OnChip);
            assert_eq!(disabled.itm_ports, 0x80);
            assert!(disabled.exceptions);
            assert!(workspace.live.snapshot.error.is_none());
            assert!(workspace.restore_capture_command(&role).is_none());
            workspace.select_capture_mode(role.clone(), CaptureMode::Probe, cx);
            assert_ne!(workspace.capture_draft(&role).pc_sample_cycles, 0);
            workspace.toggle_pc_capture(role.clone(), false, cx);
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::Off);
            workspace.live.snapshot.connection = Some(capture_connection("second", false, 1));
            assert!(workspace.restore_capture_command(&role).is_none(), "Disabled sampling must stay off after reconnect");
            workspace.toggle_pc_capture(role.clone(), true, cx);
            assert_ne!(workspace.capture_draft(&role).pc_sample_cycles, 0);
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::OnChip);
        });
    }
    struct TraceView(gpui::Entity<crate::DebugWorkspace>);
    impl gpui::Render for TraceView {
        fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::{prelude::*, div, px};
            let view = self.0.update(cx, |ws, cx| {
                ws.hardware_trace_view(&va_gpui_kit::theme::current_palette(cx), window, cx)
            });
            div().w(px(980.)).h(px(900.)).flex().child(view)
        }
    }

    #[gpui::test]
    fn apply_clocks_from_off_arms_only_data_watches(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        let role: bkpt_debug_model::config::CoreRole = "application".into();
        entity.update(cx, |ws, cx| {
            ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            ws.edit_capture(role.clone(), |draft| {
                draft.mode = CaptureMode::Off;
                draft.itm_ports = 1;
                draft.pc_sample_cycles = 16384;
            }, cx);
            ws.apply_capture(role.clone(), cx);
            ws.symbol_preferences.0.entry(ws.watch_workspace()).or_default().insert(role.clone(), vec![
                serde_json::from_value(serde_json::json!({
                    "image":"app", "name":"ticks", "elf":"firmware.elf", "scalar":null,
                    "interval_ms":100, "event_interval_ms":50, "enabled":true, "graph":true, "source":"data_write"
                })).unwrap()
            ]);
        });
        let content = cx.new(|_| TraceView(entity.clone()));
        let window = cx.add_window(move |w, cx| gpui_component::Root::new(content, w, cx));
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let apply = visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let clock = entity.read(cx).live.trace_ui.inputs[&role][0].clone();
            clock.update(cx, |input, cx| input.set_value("oops", window, cx));
            entity.update(cx, |ws, cx| {
                ws.apply_trace_clocks(role.clone(), cx);
                assert!(ws.live.snapshot.error.take().unwrap().contains("whole clock"));
                let draft = ws.capture_draft(&role);
                assert_eq!(draft.mode, CaptureMode::Off);
                assert_eq!((draft.itm_ports, draft.pc_sample_cycles), (1, 16384));
            });
            clock.update(cx, |input, cx| input.set_value("64000000", window, cx));
            window.debug_element_bounds("trace-apply-application").unwrap()
        });
        visual.simulate_click(apply.center(), Default::default());
        visual.run_until_parked();
        entity.update(cx, |ws, _| {
            assert_eq!(ws.trace_settings(&role).cpu_hz, 64_000_000);
            ws.live.snapshot.connection = Some(capture_connection("first", false, 1));
            ws.live.snapshot.live_watches.insert(role.clone(), bkpt_debug_runtime::LiveWatches {
                context: Some(ws.catalog_context(&role)), ..Default::default()
            });
            let Some(bkpt_debug_runtime::Command::ConfigureCapture { channels, settings, watches, .. }) =
                ws.restore_capture_command(&role) else { panic!("Expected data watch capture") };
            assert_eq!(settings.cpu_hz, 64_000_000);
            assert_eq!(channels.mode, CaptureMode::OnChip);
            assert!(!channels.on_chip_enabled());
            assert_eq!(watches.len(), 1);
            assert!(watches[0].source.hardware());
        });
    }

    #[gpui::test]
    fn console_restarts_after_clearing_the_last_itm_port(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        let role: bkpt_debug_model::config::CoreRole = "application".into();
        entity.update(cx, |ws, cx| {
            ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            ws.configure_capture(role.clone(), true, true, cx);
            ws.configure_capture(role.clone(), false, true, cx);
        });
        let content = cx.new(|_| TraceView(entity.clone()));
        let window = cx.add_window(move |w, cx| gpui_component::Root::new(content, w, cx));
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let port = visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_element_bounds("capture-itm-port-0-application").unwrap()
        });
        visual.simulate_click(port.center(), Default::default());
        visual.run_until_parked();
        entity.update(cx, |ws, cx| {
            assert_eq!(ws.capture_draft(&role).itm_ports, 0);
            ws.configure_capture(role.clone(), false, true, cx);
            assert!(ws.live.snapshot.error.is_none(), "{:?}", ws.live.snapshot.error);
            assert_eq!(ws.capture_draft(&role).itm_ports, 1);
            assert_eq!(ws.capture_draft(&role).pc_sample_cycles, 16384);
        });
    }

    #[gpui::test]
    fn data_watches_alone_still_ask_for_on_chip_capture(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.edit_capture(role.clone(), |channels| {
                channels.mode = CaptureMode::OnChip;
                channels.itm_ports = 0;
                channels.pc_sample_cycles = 0;
                channels.exceptions = false;
                channels.counters = vec![];
            }, cx);
            workspace.apply_capture(role.clone(), cx);
            workspace.live.snapshot.connection = Some(capture_connection("first", false, 1));
            assert!(workspace.restore_capture_command(&role).is_none(), "Nothing to capture without a data watch");
            workspace.symbol_preferences.0.entry(workspace.watch_workspace()).or_default().insert(role.clone(), vec![
                serde_json::from_value(serde_json::json!({
                    "image":"app", "name":"ticks", "elf":"firmware.elf", "scalar":null,
                    "interval_ms":100, "event_interval_ms":50, "enabled":true, "graph":true, "source":"data_write"
                })).unwrap()
            ]);
            // The capture for that data watch failed: Retry (apply) asks for it again.
            workspace.live.snapshot.live_watches.insert(role.clone(), bkpt_debug_runtime::LiveWatches {
                context: Some(workspace.catalog_context(&role)),
                capture_error: Some("On-chip capture is not available".into()), ..Default::default()
            });
            workspace.live.trace_ui.acquisition.attempts.clear();
            let Some(bkpt_debug_runtime::Command::ConfigureCapture { channels, watches, .. }) = workspace.restore_capture_command(&role) else {
                panic!("A data watch alone must still ask for its capture");
            };
            assert!(!channels.enabled());
            assert_eq!(channels.mode, CaptureMode::OnChip);
            assert!(watches.iter().any(|watch| watch.source.hardware()));
        });
    }
    #[gpui::test]
    fn capture_waits_for_watch_restore_receipt_before_arming(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.configure_capture(role.clone(), true, true, cx);
            workspace.symbol_preferences.0.entry(workspace.watch_workspace()).or_default().insert(role.clone(), vec![
                serde_json::from_value(serde_json::json!({
                    "image":"app", "name":"ticks", "elf":"firmware.elf", "scalar":null,
                    "interval_ms":100, "event_interval_ms":50, "enabled":true, "graph":true
                })).unwrap()
            ]);
            workspace.live.snapshot.connection = Some(capture_connection("first", false, 1));
            workspace.sync_symbols(cx);
            assert!(workspace.live.trace_ui.acquisition.attempts.is_empty());
            for _ in 0..3 {
                workspace.sync_symbols(cx);
                assert!(workspace.live.trace_ui.acquisition.attempts.is_empty(), "A stale pre-command snapshot must not admit capture");
            }
            workspace.live.snapshot.live_watches.insert(role.clone(), bkpt_debug_runtime::LiveWatches {
                request_error: Some("Pause this core before changing capture".into()), ..Default::default()
            });
            assert!(workspace.restore_capture_command(&role).is_some(), "A refused running watch restore must not block capture once halted");
            workspace.live.trace_ui.acquisition.attempts.clear();
            let context = workspace.catalog_context(&role);
            let intents = workspace.symbol_watch_intents(&role);
            workspace.live.snapshot.live_watches.insert(role.clone(), bkpt_debug_runtime::LiveWatches {
                context: Some(context), rows: intents.iter().cloned().map(|mut intent| {
                    intent.elf = std::path::PathBuf::from("canonical-watch-path");
                    bkpt_debug_runtime::WatchRow {
                        intent, value: None, series: Default::default(), hardware_value: None,
                    }
                }).collect(), ..Default::default()
            });
            let Some(bkpt_debug_runtime::Command::ConfigureCapture { watches, .. }) = workspace.restore_capture_command(&role) else { panic!("Accepted watch rows should permit capture"); };
            assert_eq!(watches, intents);
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().request_error = Some("Capture unavailable".into());
            assert!(workspace.restore_capture_command(&role).is_none());
            assert_eq!(workspace.live.snapshot.live_watches[&role].rows.len(), 1);
        });
    }
    #[gpui::test]
    fn invalid_mode_exposes_fields_for_repair_without_saving(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.edit_capture(role.clone(), |channels| {
                channels.mode = CaptureMode::OnChip;
                channels.pc_sample_cycles = 0;
                channels.counters = vec![CounterName::Cyc];
            }, cx);
            workspace.apply_capture(role.clone(), cx);
            workspace.select_capture_mode(role.clone(), CaptureMode::Sampling, cx);
            workspace.select_capture_mode(role.clone(), CaptureMode::OnChip, cx);
            assert!(workspace.live.snapshot.error.as_deref().unwrap().contains("share a timer"));
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::OnChip);
            let key = workspace.watch_workspace();
            assert_eq!(workspace.capture_preferences.0[&key][&role].mode, CaptureMode::Sampling);
            workspace.toggle_pc_capture(role.clone(), false, cx);
            let saved = &workspace.capture_preferences.0[&key][&role];
            assert_eq!(saved.mode, CaptureMode::OnChip);
            assert_eq!(saved.pc_sample_cycles, 0);
            assert_eq!(saved.counters, vec![CounterName::Cyc]);
        });
    }

    #[gpui::test]
    fn rejected_toggle_keeps_saved_intent_and_itm_disable_preserves_pc(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.edit_capture(role.clone(), |channels| {
                channels.mode = CaptureMode::OnChip;
                channels.pc_sample_cycles = 0;
                channels.counters = vec![CounterName::Cyc];
            }, cx);
            workspace.apply_capture(role.clone(), cx);
            workspace.toggle_pc_capture(role.clone(), true, cx);
            assert_eq!(workspace.capture_draft(&role).pc_sample_cycles, 0);
            assert!(workspace.live.snapshot.error.as_deref().unwrap().contains("share a timer"));
            workspace.edit_capture(role.clone(), |channels| channels.counters.clear(), cx);
            workspace.configure_capture(role.clone(), true, true, cx);
            workspace.configure_capture(role.clone(), false, true, cx);
            workspace.configure_capture(role.clone(), false, false, cx);
            let channels = workspace.capture_draft(&role);
            assert_eq!(channels.itm_ports, 0);
            assert_ne!(channels.pc_sample_cycles, 0);
            assert_eq!(channels.mode, CaptureMode::OnChip);
            workspace.toggle_pc_capture(role.clone(), false, cx);
            assert_eq!(workspace.capture_draft(&role).mode, CaptureMode::Off);
        });
    }
    #[test]
    fn masks_reject_empty_or_overflow_but_allow_all_32_ports() {
        assert_eq!(parse_mask("0xffffffff").unwrap(), u32::MAX);
        assert_eq!(parse_mask("3").unwrap(), 3);
        assert_eq!(mask_value("0x0").unwrap(), 0);
        for invalid in ["", "0", "0x100000000", "-1"] {
            assert!(parse_mask(invalid).is_err());
        }
    }
    #[test]
    fn nothing_is_selected_until_asked_so_one_channel_never_brings_pc_sampling() {
        let channels = default_capture();
        assert_eq!((channels.mode, channels.pc_sample_cycles, channels.itm_ports), (CaptureMode::Off, 0, 0));
        // Turning ITM on (on-chip, port 0) leaves PC sampling off.
        let itm = bkpt_debug_runtime::TraceChannels { mode: CaptureMode::OnChip, itm_ports: 1, ..channels };
        assert!(itm.on_chip_enabled());
        assert_eq!(itm.pc_sample_cycles, 0);
    }
    #[test]
    fn off_ignores_partial_fields_and_probe_ignores_swo_only_fields() {
        let off = default_capture();
        assert_eq!(parse_capture_fields(off.clone(), ["bad"; 4]).unwrap(), off);
        let mut probe = off;
        probe.mode = CaptureMode::Probe;
        let parsed = parse_capture_fields(probe.clone(), ["bad", "bad", "250", "3"]).unwrap();
        assert_eq!(parsed.probe_interval_ms, 250);
        assert_eq!(parsed.probe_burst_ms, 3);
        assert!(parse_capture_fields(probe.clone(), ["bad", "bad", "19", "3"]).is_err());
        assert!(parse_capture_fields(probe, ["bad", "bad", "250", "6"]).is_err());
    }
    #[test]
    fn on_chip_validates_only_selected_channels_and_sampling_needs_pc_interval() {
        let mut channels = default_capture();
        channels.mode = CaptureMode::OnChip;
        channels.itm_ports = 1;
        channels.pc_sample_cycles = 16384;
        channels.exceptions = true;
        channels.counters = vec![CounterName::Exc, CounterName::Cpi];
        let parsed =
            parse_capture_fields(channels.clone(), ["0x80000001", "8192", "bad", "bad"]).unwrap();
        assert_eq!(parsed.itm_ports, 0x80000001);
        assert_eq!(parsed.pc_sample_cycles, 8192);
        assert!(parsed.exceptions);
        assert_eq!(parsed.counters, [CounterName::Exc, CounterName::Cpi]);
        assert!(parse_capture_fields(channels.clone(), ["0", "8192", "100", "5"]).is_err());
        channels.itm_ports = 0;
        channels.pc_sample_cycles = 0;
        assert!(parse_capture_fields(channels.clone(), ["bad"; 4]).is_ok());
        channels.mode = CaptureMode::Sampling;
        for interval in ["0", "65", "bad"] {
            assert!(parse_capture_fields(channels.clone(), ["bad", interval, "100", "5"]).is_err());
        }
    }
    #[test]
    fn on_chip_cycle_counter_conflict_is_actionable_and_other_modes_keep_choices() {
        let mut channels = default_capture();
        channels.mode = CaptureMode::OnChip;
        channels.pc_sample_cycles = 16384;
        channels.counters = vec![CounterName::Cyc];
        let fields = ["1", "8192", "100", "5"];
        assert_eq!(
            parse_capture_fields(channels.clone(), fields).unwrap_err(),
            super::CYCLE_PC_CONFLICT
        );
        assert_eq!(channels.counters, [CounterName::Cyc]);
        assert_eq!(channels.pc_sample_cycles, 16384);
        channels.counters = vec![CounterName::Exc];
        let compatible = parse_capture_fields(channels.clone(), fields).unwrap();
        assert_eq!(compatible.counters, [CounterName::Exc]);
        assert_eq!(compatible.pc_sample_cycles, 8192);
        channels.counters = vec![CounterName::Cyc];
        channels.pc_sample_cycles = 0;
        assert_eq!(
            parse_capture_fields(channels.clone(), fields)
                .unwrap()
                .counters,
            [CounterName::Cyc]
        );
        channels.pc_sample_cycles = 16384;
        for mode in [CaptureMode::Sampling, CaptureMode::Probe, CaptureMode::Off] {
            channels.mode = mode;
            assert_eq!(
                parse_capture_fields(channels.clone(), fields)
                    .unwrap()
                    .counters,
                [CounterName::Cyc]
            );
        }
        assert!(parse_capture_fields(channels, ["partial"; 4]).is_ok());
    }
    #[test]
    fn capture_preferences_are_bounded_and_validate_the_contract() {
        let mut preferences = CapturePreferences::default();
        preferences
            .0
            .entry("project".into())
            .or_default()
            .insert("core".into(), default_capture());
        assert!(preferences.validate().is_ok());
        preferences
            .0
            .get_mut("project")
            .unwrap()
            .get_mut(&"core".into())
            .unwrap()
            .probe_burst_ms = 6;
        assert!(preferences.validate().is_err());
        preferences.0.clear();
        preferences.0.insert("x".repeat(8193), Default::default());
        assert!(preferences.validate().is_err());
    }
    #[test]
    fn profile_projection_keeps_core_image_capture_and_revision_identity() {
        let journal = EventJournal::default();
        let mut profiles = PcProfiles::default();
        for (core, image, capture, revision, count) in [
            ("a", "app", "one", 1, 2),
            ("a", "app", "one", 1, 3),
            ("b", "app", "one", 1, 7),
            ("a", "boot", "one", 1, 11),
            ("a", "app", "two", 1, 13),
            ("a", "app", "one", 2, 17),
        ] {
            let mut event = JournalEvent::new(
                EventKind::Pc,
                "shared_function",
                "sample",
                bkpt_debug_runtime::EventScope {
                    core: Some(core.into()),
                    image: Some(image.into()),
                    capture: Some(capture.into()),
                    source_revision: Some(revision),
                    ..Default::default()
                },
            );
            event.pc = Some(
                serde_json::from_value(
                    serde_json::json!({"pc":"0x08000100", "count":count, "image_id":image,
                "function":"shared_function", "function_start":"0x08000100"}),
                )
                .unwrap(),
            );
            profiles.record(event);
        }
        let rows = project(&journal, &profiles, true, 0);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows.iter().map(|r| r.samples).sum::<u64>(), 53);
        assert!(rows.iter().any(|r| r.samples == 5));
        // Only the two images of capture one / core a / revision 1 share a denominator.
        for row in &rows {
            let expected = match row.samples { 5 => 5. / 16., 11 => 11. / 16., _ => 1. };
            assert!((row.share - expected).abs() < 0.0001);
        }
        profiles.clear();
        assert!(project(&journal, &profiles, true, 0).is_empty());
    }
}
