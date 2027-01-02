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
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use util::ResultExt;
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
    settling: BTreeMap<CoreRole, Task<()>>,
    /// How PC sampling ran last, so that it starts again in the same way.
    resume: BTreeMap<CoreRole, (CaptureMode, u32)>,
    /// Cards whose numbers could not be used. Only they show a reason, so that it does not come while somebody types.
    refused: std::collections::BTreeSet<(CoreRole, NumberCard)>,
    subscriptions: Vec<Subscription>,
    off_requested: std::collections::BTreeSet<CoreRole>,
    itm: CaptureRows,
    pc: CaptureRows,
}
/// A card with numbers. They are used with its button "Apply" or with Enter, and never while somebody is typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NumberCard { Clocks, PcInterval, ItmMask, Probe }
impl NumberCard {
    fn name(self) -> &'static str {
        match self { Self::Clocks => "clocks", Self::PcInterval => "pc-interval", Self::ItmMask => "itm-mask", Self::Probe => "probe" }
    }
    fn fields(self) -> std::ops::Range<usize> {
        match self { Self::Clocks => 0..0, Self::ItmMask => 0..1, Self::PcInterval => 1..2, Self::Probe => 2..4 }
    }
    fn of_field(index: usize) -> Self {
        match index { 0 => Self::ItmMask, 1 => Self::PcInterval, _ => Self::Probe }
    }
}
/// What becomes of a change that cannot be used.
#[derive(Clone, Copy, PartialEq)]
enum CaptureEdit {
    /// It goes back to what was used before, and the reason is an error.
    Toggle,
    /// It stays, so that the fields of the new mode can be repaired.
    Mode,
    /// It stays, and the form shows the reason.
    Form,
}
/// Changes made in one go, such as three boxes one after the other, restart the capture once.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(350);
#[derive(PartialEq)]
struct CaptureAttempt {
    session: String,
    incarnation: u64,
    source_revision: u64,
    channels: TraceChannels,
    settings: TraceSettings,
    data_watches: Vec<(String, String, bkpt_debug_runtime::WatchSource)>,
}
fn data_watches_of<'a>(watches: impl Iterator<Item = &'a bkpt_debug_runtime::SymbolWatch>) -> Vec<(String, String, bkpt_debug_runtime::WatchSource)> {
    watches.filter(|watch| watch.enabled && watch.source.hardware()).map(|watch| (watch.image.clone(), watch.name.clone(), watch.source)).collect()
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
        CaptureMode::Sampling => "PC sampling",
        CaptureMode::Probe => "PC sampling by probe",
        CaptureMode::OnChip => "SWO trace",
    }
}
fn mode_help(mode: CaptureMode) -> &'static str {
    match mode {
        CaptureMode::Off => "Nothing is recorded over SWO and the probe takes no samples.",
        CaptureMode::Sampling => "Shows where the program spends its time. Uses the SWO pin when it can, otherwise the probe reads the program counter.",
        CaptureMode::Probe => "The probe reads the program counter over the debug connection. Needs no SWO pin and no clock.",
        CaptureMode::OnChip => "The chip itself sends program counters, interrupts, counters, variables and ITM text out of its SWO pin. Needs the core clock.",
    }
}
/// The name of a counter of the DWT and what it counts (DDI0403E C1.8.9 to C1.8.13, C1.8.1 for the timer).
pub(crate) fn counter_label(counter: CounterName) -> (&'static str, &'static str) {
    match counter {
        CounterName::Cpi => ("Instruction overhead (CPI)", "cycles in which no instruction finished"),
        CounterName::Exc => ("Exception overhead (cycles)", "cycles spent entering and leaving interrupts"),
        CounterName::Sleep => ("Sleep", "cycles asleep"),
        CounterName::Lsu => ("Load/store overhead", "extra cycles for memory accesses"),
        CounterName::Fold => ("Folded instructions", "instructions that took no cycle of their own"),
        CounterName::Cyc => ("Cycle timer", "one event each time the sampling timer runs out"),
    }
}
/// How much of a running trace is missing, and whether that changes what the trace shows.
pub(crate) struct TraceLoss {
    pub percent: f64,
    pub harmful: bool,
    /// Something of an unknown size is missing too.
    is_minimum: bool,
}
impl TraceLoss {
    pub(crate) fn text(&self) -> String {
        let percent = match (self.is_minimum, self.percent) {
            (true, percent) if percent < 0.01 => "a part of unknown size".into(),
            (true, percent) => format!("at least {percent:.2} %"),
            (false, percent) if percent < 0.01 => "less than 0.01 %".into(),
            (false, percent) => format!("about {percent:.2} %"),
        };
        if self.harmful {
            format!("Lost: {percent} of the trace. Texts, events or counts can be missing. Record less at once or raise the SWO speed.")
        } else {
            format!("Lost: {percent} of the samples. The profile stays usable.")
        }
    }
}
/// The longest source packet: a header and four bytes (DDI0403E D4.2.7). A lost packet has no known size.
const PACKET_BYTES: u64 = 5;
/// A PC profile is a statistic. Below this loss it stays usable.
const HARMFUL_SAMPLE_LOSS_PERCENT: f64 = 1.;
pub(crate) fn capture_health_warning(state: Option<&LiveWatches>) -> Option<TraceLoss> {
    let trace = state?.hardware.as_ref()?.trace.as_ref()?;
    // Both count bytes that never came, one before and one after the decoder.
    let mut lost = trace.native_dropped;
    let (mut packets, mut unsized_gaps) = (0u64, 0u64);
    if let Some(health) = &trace.decoder_health {
        // A resynchronization skips at least one byte, and `corrupt_bytes` has those that were counted.
        let uncounted_resyncs = health.resyncs.saturating_sub(health.corrupt_bytes);
        packets = [health.overflows, health.rejected, health.clipped, uncounted_resyncs].into_iter().fold(0, u64::saturating_add);
        unsized_gaps = health.unsized_gaps.unwrap_or(0).saturating_add(health.unjoinable_blocks.unwrap_or(0));
        lost = lost.max(health.missing_bytes.unwrap_or(0)).saturating_add(health.corrupt_bytes)
            .saturating_add(packets.saturating_mul(PACKET_BYTES));
    }
    if lost == 0 && unsized_gaps == 0 { return None; }
    let percent = 100. * lost as f64 / (trace.native_bytes as f64 + lost as f64).max(1.);
    let exact = (trace.itm_enabled && trace.itm_ports != 0) || trace.exceptions
        || !trace.counters.is_empty() || !trace.applied_watches.is_empty();
    Some(TraceLoss { percent, harmful: exact || unsized_gaps > 0 || percent >= HARMFUL_SAMPLE_LOSS_PERCENT, is_minimum: packets > 0 || unsized_gaps > 0 })
}
pub(crate) fn capture_health_color(state: Option<&LiveWatches>, p: &Palette) -> Rgba {
    if capture_health_warning(state).is_some_and(|loss| loss.harmful) { p.danger } else { p.text_dim }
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
const CYCLE_PC_CONFLICT: &str = "Cycle timer events and PC sampling share a timer. Turn one of them off.";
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
/// Why the text of one field cannot be used. The other fields and the counters have their own reasons.
fn capture_field_reason(index: usize, text: &str, channels: &TraceChannels) -> Option<String> {
    let channels = TraceChannels { counters: Vec::new(), ..channels.clone() };
    let mut fields = capture_field_values(&channels);
    *fields.get_mut(index)? = text.to_owned();
    parse_capture_fields(channels, fields.each_ref().map(String::as_str)).err()
}
fn clock_field(text: &str) -> Result<u32, &'static str> {
    if text.trim().is_empty() { return Ok(0); }
    text.trim().parse().map_err(|_| "Enter whole clock rates in Hz")
}
/// "Apply" for the text fields of a card. It stands out while one of them is not used yet.
pub(crate) fn apply_button(id: String, waits: bool, p: &Palette) -> Stateful<Div> {
    button(SharedString::from(id), "Apply", p)
        .when(waits, |button| button.bg(p.accent_soft).text_color(p.accent))
        .when(!waits, |button| button.text_color(p.text_faint))
        .tooltip(move |window, cx| Tooltip::new(if waits { "Use what stands in this card. Enter does the same." } else { "What stands in this card is in use." }).build(window, cx))
}
#[cfg(feature = "automation")]
const ALL_NUMBERS: [NumberCard; 4] = [NumberCard::Clocks, NumberCard::PcInterval, NumberCard::ItmMask, NumberCard::Probe];
impl AcquisitionUi {
    pub(crate) fn reset_session(&mut self) {
        self.attempts.clear();
        self.off_requested.clear();
    }
    /// The last request of this core was about its capture and is not done yet, or was refused.
    pub(crate) fn waits_for_capture(&self, role: &CoreRole) -> bool {
        self.attempts.contains_key(role)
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
                // A number that somebody has typed stays until it is used. The other fields follow the capture.
                if let Some(seeded) = self.live.trace_ui.acquisition.seeded_inputs.get_mut(&role) {
                    let used = capture_field_values(&channels);
                    for (index, input) in inputs.iter().enumerate() {
                        let mut current = seeded.clone();
                        current[index] = input.read(cx).value().to_string();
                        if current[index] == used[index] { seeded[index] = used[index].clone(); }
                        let Some(next) = capture_input_refresh(seeded, &current, &channels) else { continue };
                        if next[index] != seeded[index] {
                            input.update(cx, |input, cx| input.set_value(next[index].clone(), window, cx));
                            seeded[index] = next[index].clone();
                        }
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
            for (index, input) in inputs.iter().enumerate() { self.apply_with_enter(&role, NumberCard::of_field(index), input, cx); }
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
    /// A box of the form: shown at once, used when no other change follows for a moment.
    pub(crate) fn change_capture(
        &mut self,
        role: CoreRole,
        edit: impl FnOnce(&mut TraceChannels),
        cx: &mut Context<Self>,
    ) {
        if self.recordings.active() {
            self.recordings.error = Some("Close replay before changing trace acquisition.".into());
            cx.notify();
            return;
        }
        self.edit_capture(role.clone(), edit, cx);
        self.settle_capture(role, cx);
    }
    fn settle_capture(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        let target = role.clone();
        let workspace = self.watch_workspace();
        let settle = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            this.update(cx, |this, cx| {
                if this.watch_workspace() == workspace { this.save_capture_form(&target, cx); }
            }).log_err();
        });
        self.live.trace_ui.acquisition.settling.insert(role, settle);
    }
    pub(crate) fn apply_with_enter(&mut self, role: &CoreRole, card: NumberCard, input: &Entity<InputState>, cx: &mut Context<Self>) {
        let role = role.clone();
        let subscription = cx.subscribe(input, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) { this.apply_numbers(role.clone(), card, cx); }
        });
        self.live.trace_ui.acquisition.subscriptions.push(subscription);
    }
    /// Use the numbers of one card. A wrong one stays in its field, with its reason.
    pub(crate) fn apply_numbers(&mut self, role: CoreRole, card: NumberCard, cx: &mut Context<Self>) {
        self.apply_capture_edit(role, &[card], CaptureEdit::Form, cx);
    }
    /// Use the boxes if they are something new.
    fn save_capture_form(&mut self, role: &CoreRole, cx: &mut Context<Self>) {
        self.live.trace_ui.acquisition.settling.remove(role);
        if self.recordings.active() { return; }
        let saved = self.capture_preferences.0.get(&self.watch_workspace()).and_then(|cores| cores.get(role));
        if self.capture_form_values(role, &[], cx).is_ok_and(|(_, channels)| Some(&channels) == saved) {
            self.live.trace_ui.acquisition.drafts.remove(role);
            cx.notify();
        } else {
            self.apply_capture_edit(role.clone(), &[], CaptureEdit::Form, cx);
        }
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
        let interval = self.live.trace_ui.acquisition.resume.get(&role).map_or(16384, |(_, interval)| *interval);
        self.edit_capture(role.clone(), |channels| {
            channels.mode = mode;
            if matches!(mode, CaptureMode::Sampling | CaptureMode::Probe) && channels.pc_sample_cycles == 0 {
                channels.pc_sample_cycles = interval;
            }
        }, cx);
        self.apply_capture_edit(role, &[], CaptureEdit::Mode, cx);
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
            *value = clock_field(&input.read(cx).value())?;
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
        if self.recordings.active() || !self.live.trace_ui.inputs.contains_key(&role) {
            self.apply_capture(role, cx);
            return;
        }
        if let Err(reason) = self.capture_clock_fields(&role, cx) {
            self.live.snapshot.record_error(reason);
            cx.notify();
            return;
        }
        if self.capture_draft(&role).mode == CaptureMode::Off {
            if !self.symbol_watch_intents(&role).iter().any(|watch| watch.enabled && watch.source.hardware()) {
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
        self.apply_capture_edit(role, &[NumberCard::Clocks], CaptureEdit::Toggle, cx);
    }

    /// The boxes, with the numbers that were used before.
    pub(crate) fn apply_capture(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        self.apply_capture_edit(role, &[], CaptureEdit::Toggle, cx);
    }
    /// Everything that stands in the form of this core, as a script sets it.
    #[cfg(feature = "automation")]
    pub(crate) fn apply_whole_capture_form(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        self.apply_capture_edit(role, &ALL_NUMBERS, CaptureEdit::Toggle, cx);
    }

    /// The boxes of the form with the numbers of these cards. The other numbers are the ones in use.
    fn capture_form_values(&self, role: &CoreRole, cards: &[NumberCard], cx: &App) -> Result<(TraceSettings, TraceChannels), String> {
        let draft = self.capture_draft(role);
        let mut values = capture_field_values(&draft);
        if let Some(inputs) = self.live.trace_ui.acquisition.inputs.get(role) {
            for index in cards.iter().flat_map(|card| card.fields()) {
                if let Some((value, input)) = values.get_mut(index).zip(inputs.get(index)) { *value = input.read(cx).value().to_string(); }
            }
        }
        let channels = parse_capture_fields(draft, values.each_ref().map(String::as_str))?;
        let settings = if cards.contains(&NumberCard::Clocks) {
            self.capture_clock_fields(role, cx)?
        } else {
            self.trace_preferences.0.get(&self.watch_workspace()).and_then(|cores| cores.get(role))
                .or_else(|| self.live.snapshot.trace_settings.get(role)).cloned().unwrap_or_default()
        };
        Ok((settings, channels))
    }
    /// Something in this card is typed and not used.
    fn numbers_wait(&self, role: &CoreRole, card: NumberCard, cx: &App) -> bool {
        if card == NumberCard::Clocks {
            let used = self.trace_settings(role);
            return self.live.trace_ui.inputs.get(role).is_some_and(|inputs| inputs.iter().zip([used.cpu_hz, used.trace_hz, used.swo_hz])
                .any(|(input, used)| clock_field(&input.read(cx).value()) != Ok(used)));
        }
        let used = capture_field_values(&self.capture_draft(role));
        self.live.trace_ui.acquisition.inputs.get(role).is_some_and(|inputs| card.fields().any(|index|
            inputs.get(index).zip(used.get(index)).is_some_and(|(input, used)| {
                let typed = input.read(cx).value();
                typed.trim() != used && mask_value(&typed).ok() != mask_value(used).ok()
            })))
    }

    fn apply_capture_edit(&mut self, role: CoreRole, cards: &[NumberCard], kind: CaptureEdit, cx: &mut Context<Self>) {
        let boxes_wait = self.live.trace_ui.acquisition.settling.remove(&role).is_some();
        if self.recordings.active() {
            self.recordings.error = Some("Close replay before changing trace acquisition.".into());
            cx.notify();
            return;
        }
        let previous_mode = self.capture_preferences.0.get(&self.watch_workspace())
            .and_then(|cores| cores.get(&role)).map(|channels| channels.mode).unwrap_or(CaptureMode::Off);
        match self.capture_form_values(&role, cards, cx) {
            Ok((settings, channels)) => {
                let acquisition = &mut self.live.trace_ui.acquisition;
                for card in cards { acquisition.refused.remove(&(role.clone(), *card)); }
                if let Some((inputs, seeded)) = acquisition.inputs.get(&role).zip(acquisition.seeded_inputs.get_mut(&role)) {
                    for index in cards.iter().flat_map(|card| card.fields()) {
                        if let Some((seeded, input)) = seeded.get_mut(index).zip(inputs.get(index)) { *seeded = input.read(cx).value().to_string(); }
                    }
                }
                if channels.mode != CaptureMode::Off && channels.pc_sample_cycles != 0 {
                    acquisition.resume.insert(role.clone(), (channels.mode, channels.pc_sample_cycles));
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
                if kind == CaptureEdit::Toggle {
                    self.live.trace_ui.acquisition.drafts.remove(&role);
                }
                if kind != CaptureEdit::Form {
                    self.live.snapshot.record_error(error);
                }
                self.live.trace_ui.acquisition.refused.extend(cards.iter().map(|card| (role.clone(), *card)));
                // A wrong number must not hold back the boxes that were ticked before it.
                if boxes_wait && !cards.is_empty() { self.settle_capture(role, cx); }
                cx.notify();
            }
        }
    }
    pub(crate) fn restore_capture_command(&mut self, role: &CoreRole) -> Option<Command> {
        // Data watches need on-chip capture even with every capture channel off.
        let watches = self.symbol_watch_intents(role);
        let requested = data_watches_of(watches.iter());
        let data_watches = !requested.is_empty();
        let snapshot = &self.live.snapshot;
        let watch = snapshot.live_watches.get(role);
        if let Some(attempt) = self.live.trace_ui.acquisition.attempts.get_mut(role) {
            attempt.waiting |= watch.is_some_and(|watch| watch.pending);
            attempt.refused |= watch.is_some_and(|watch| watch.request_error.as_deref() == Some("Wait for this core's live-watch update"));
        }
        if snapshot.busy.is_some() || snapshot.needs_refresh || snapshot.controls.waits_to_start(role)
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
        // A core that could not be changed while it ran still has the old data watches in its comparators.
        let watches_refused = channels.mode == CaptureMode::OnChip && current.is_some_and(|watch| watch.request_error.is_some()
            && data_watches_of(watch.rows.iter().map(|row| &row.intent)) != requested);
        if (current.is_some_and(|watch| watch.channels == channels && watch.trace_settings == settings && active) && !watches_refused)
            || (!channels.enabled() && !data_watches && !active && accepted.is_none_or(|accepted| accepted == &channels))
        {
            self.live.trace_ui.acquisition.attempts.remove(role);
            self.live.trace_ui.acquisition.off_requested.remove(role);
            return None;
        }
        if core.state != bkpt_debug_model::RunState::Halted && !snapshot.captures_while_running(role) { return None; }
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
            data_watches: requested,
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
        let edit = self.pc_sampling_edit(&role, enabled);
        self.edit_capture(role.clone(), edit, cx);
        self.apply_capture(role, cx);
    }
    fn pc_sampling_edit(&self, role: &CoreRole, enabled: bool) -> impl FnOnce(&mut TraceChannels) + use<> {
        let data_watches = self.symbol_watch_intents(role).iter().any(|watch| watch.enabled && watch.source.hardware());
        let interval = self.live.trace_ui.acquisition.resume.get(role).map_or(16384, |(_, interval)| *interval);
        move |channels| {
            channels.pc_sample_cycles = if enabled {
                if channels.pc_sample_cycles == 0 { interval } else { channels.pc_sample_cycles }
            } else { 0 };
            if enabled && channels.mode == CaptureMode::Off { channels.mode = CaptureMode::OnChip; }
            if !enabled && matches!(channels.mode, CaptureMode::Sampling | CaptureMode::Probe) {
                channels.mode = if data_watches { CaptureMode::OnChip } else { CaptureMode::Off };
            }
            if !enabled && !channels.on_chip_enabled() && !data_watches { channels.mode = CaptureMode::Off; }
        }
    }
    /// One button for the PC Sampling view. How the samples are taken is chosen in Hardware Trace.
    pub(crate) fn switch_pc_sampling(&mut self, role: CoreRole, enabled: bool, cx: &mut Context<Self>) {
        let data_watches = self.symbol_watch_intents(&role).iter().any(|watch| watch.enabled && watch.source.hardware());
        let method = self.live.trace_ui.acquisition.resume.get(&role).map_or(CaptureMode::Sampling, |(mode, _)| *mode);
        if enabled && !data_watches && method != CaptureMode::OnChip && self.capture_draft(&role).mode != CaptureMode::OnChip {
            self.select_capture_mode(role, method, cx);
        } else {
            self.toggle_pc_capture(role, enabled, cx);
        }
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
            } else if !pc && saved.is_some_and(|channels| channels.mode == CaptureMode::OnChip) {
                "Nothing to record yet · tick what the chip should send"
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
        let recording = state.hardware.as_ref().is_some_and(|activity| activity.state == "running");
        if !halted && !self.live.snapshot.captures_while_running(role) && (saved.is_some_and(|channels| channels != &state.channels)
            || recording && self.trace_settings(role) != state.trace_settings) {
            return "Capture change saved · pause this core to apply".into();
        }
        if state
            .profile
            .as_ref()
            .is_some_and(|activity| activity.state == "running")
        {
            return format!(
                "By the probe · {}",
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
                    "Over SWO · {}",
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
    fn number_field(&self, id: String, label: &'static str, input: &Entity<InputState>, reason: Option<String>, p: &Palette) -> Div {
        div().debug_selector(move || id).flex().flex_col().gap(sp(3.)).min_w(sp(110.))
            .child(div().text_size(sp(10.)).text_color(p.text_faint).child(label))
            .child(Input::new(input).small())
            .when_some(reason, |field, reason| field.child(div().text_size(sp(10.)).text_color(p.danger).child(reason)))
    }
    fn capture_field(&self, role: &CoreRole, index: usize, channels: &TraceChannels, p: &Palette, cx: &App) -> Div {
        let Some((input, (id, label))) = self.live.trace_ui.acquisition.inputs.get(role).and_then(|inputs| inputs.get(index)).zip(
            [("itm-mask", "ITM port mask"), ("pc-interval", "PC interval (core cycles)"), ("probe-interval", "Interval (ms)"), ("probe-burst", "Burst (ms)")].get(index).copied())
        else { return div() };
        let reason = self.live.trace_ui.acquisition.refused.contains(&(role.clone(), NumberCard::of_field(index)))
            .then(|| capture_field_reason(index, &input.read(cx).value(), channels)).flatten();
        self.number_field(format!("capture-field-{id}-{}", role.0), label, input, reason, p)
    }
    /// The fields of a card and the button that uses them.
    fn number_card(&self, role: &CoreRole, card: NumberCard, fields: Vec<Div>, p: &Palette, cx: &mut Context<Self>) -> Div {
        let target = role.clone();
        div().flex().flex_wrap().items_start().gap(sp(6.)).children(fields)
            // The label of the fields has the same height.
            .child(div().pt(sp(16.)).child(apply_button(format!("capture-apply-{}-{}", card.name(), role.0), self.numbers_wait(role, card, cx), p)
                .on_click(cx.listener(move |this, _, _, cx| this.apply_numbers(target.clone(), card, cx)))))
    }
    pub(crate) fn trace_clock_fields(&self, role: &CoreRole, p: &Palette, cx: &mut Context<Self>) -> Div {
        let refused = self.live.trace_ui.acquisition.refused.contains(&(role.clone(), NumberCard::Clocks));
        let fields = self.live.trace_ui.inputs.get(role).into_iter().flatten().zip([("core", "Core Hz"), ("trace", "Trace Hz"), ("swo", "SWO Hz")])
            .map(|(input, (id, label))| {
                let reason = clock_field(&input.read(cx).value()).err().filter(|_| refused).map(str::to_owned);
                self.number_field(format!("trace-clock-{id}-{}", role.0), label, input, reason, p).w(sp(130.))
            }).collect();
        self.number_card(role, NumberCard::Clocks, fields, p, cx)
    }
    #[cfg(feature = "automation")]
    pub(crate) fn capture_form_snapshot(&self, role: &CoreRole, cx: &App) -> serde_json::Value {
        let channels = self.capture_draft(role);
        let text = |inputs: Option<&[Entity<InputState>]>| inputs.map(|inputs| inputs.iter().map(|input| input.read(cx).value().to_string()).collect::<Vec<_>>());
        let fields = text(self.live.trace_ui.acquisition.inputs.get(role).map(|inputs| inputs.as_slice()));
        let reasons = fields.iter().flatten().enumerate().map(|(index, text)| capture_field_reason(index, text, &channels)).collect::<Vec<_>>();
        serde_json::json!({
            "role": role.0, "draft": channels, "status": self.capture_status(role, false), "pcStatus": self.capture_status(role, true),
            "saved": self.capture_preferences.0.get(&self.watch_workspace()).and_then(|cores| cores.get(role)),
            "savedClocks": self.trace_settings(role), "settling": self.live.trace_ui.acquisition.settling.contains_key(role),
            "notUsed": self.capture_form_values(role, &ALL_NUMBERS, cx).err(),
            "waiting": ALL_NUMBERS.into_iter().filter(|card| self.numbers_wait(role, *card, cx)).map(NumberCard::name).collect::<Vec<_>>(), "fields": fields, "fieldReasons": reasons,
            "clocks": text(self.live.trace_ui.inputs.get(role).map(|inputs| inputs.as_slice())),
            "loss": capture_health_warning(self.live.snapshot.live_watches.get(role)).map(|loss| serde_json::json!({"percent": loss.percent, "harmful": loss.harmful})),
        })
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
                let summary = self.live.snapshot.target_summary(self.live.setup.as_ref())?;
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
            "A choice or a box is saved and used at once. Numbers are used with Apply or Enter. Each change starts a new recording. A core that cannot be changed while it runs takes the change at its next pause. Program counters by the probe add traffic to the debug connection. Everything in SWO trace shares the one pin."));
        let not_used = self.capture_form_values(role, &[], cx).err();
        let state = self.live.snapshot.live_watches.get(role);
        let failed = state.is_some_and(|state| state.request_error.is_some() || state.capture_error.is_some());
        let mut body = div().flex().flex_col().gap(sp(8.))
            .child(section("WHAT TO RECORD").child(modes)
                .child(div().text_color(p.text_dim).child(mode_help(channels.mode)))
                .child(div().flex().flex_wrap().items_center().gap(sp(6.))
                    .child(div().text_color(p.text).child(self.capture_status(role, false)))
                    .when(failed && channels.mode != CaptureMode::Off, |line| {
                        let target = role.clone();
                        line.child(button(SharedString::from(format!("capture-retry-{}", role.0)), "Try again", p)
                            .on_click(cx.listener(move |this, _, _, cx| this.apply_capture_edit(target.clone(), &[], CaptureEdit::Form, cx))))
                    }))
                .when_some(not_used.filter(|_| channels.mode != CaptureMode::Off), |card, reason|
                    card.child(div().text_color(p.danger).child(format!("Not used yet: {reason}")))));
        if channels.mode == CaptureMode::Off {
            return body.into_any_element();
        }
        if !self.live.trace_ui.acquisition.inputs.contains_key(role) {
            return body.into_any_element();
        }
        let pc = channels.mode != CaptureMode::Off && channels.pc_sample_cycles != 0;
        let target = role.clone();
        let exceptions = channels.exceptions;
        let exception_role = role.clone();
        let note = |text: &'static str| div().text_size(sp(10.)).text_color(p.text_dim).child(text);
        let (core_hz, cycles) = (self.trace_settings(role).cpu_hz, channels.pc_sample_cycles);
        let sample_rate = (core_hz > 0 && cycles > 0).then(|| div().text_size(sp(10.)).text_color(p.text_dim).child(format!("~{:.1} kHz at {:.1} MHz",
            f64::from(core_hz) / f64::from(cycles) / 1000., f64::from(core_hz) / 1_000_000.)));
        let dwt = section("PROGRAM COUNTER AND INTERRUPTS")
            .child(
                checkbox(
                    SharedString::from(format!("capture-pc-enabled-{}", role.0)),
                    "PC sampling",
                    pc,
                    p,
                )
                .debug_selector(|| format!("capture-pc-enabled-{}", role.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let edit = this.pc_sampling_edit(&target, !pc);
                    this.change_capture(target.clone(), edit, cx)
                })),
            )
            .when(pc, |card| card.child(self.number_card(role, NumberCard::PcInterval, vec![self.capture_field(role, 1, &channels, p, cx).flex_1()], p, cx)).children(sample_rate))
            .child(support("PC sampling on-chip (SWO)"))
            .child(
                checkbox(
                    SharedString::from(format!("capture-exceptions-{}", role.0)),
                    "Interrupt events",
                    exceptions,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change_capture(
                        exception_role.clone(),
                        |channels| channels.exceptions = !exceptions,
                        cx,
                    )
                })),
            )
            .child(note("One event for every entry, exit and return, with the number of the interrupt."))
            .child(support("Exception trace"));
        let mut counters = section("EVENT COUNTERS").child(support("Event counters"));
        let mut choices = div().flex().flex_col().gap(sp(4.));
        for counter in [CounterName::Cpi, CounterName::Exc, CounterName::Sleep, CounterName::Lsu, CounterName::Fold, CounterName::Cyc] {
            let (label, meaning) = counter_label(counter);
            let selected = channels.counters.contains(&counter);
            let target = role.clone();
            choices = choices.child(div().flex().flex_wrap().items_center().gap(sp(6.)).child(
                checkbox(
                    SharedString::from(format!("capture-counter-{}-{}", counter.name(), role.0)),
                    label,
                    selected,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change_capture(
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
            ).child(note(meaning)));
        }
        counters = counters.child(choices)
            .child(note("The first five send a packet after every 256 counts. On a fast core that alone can fill the SWO pin."))
            .when(cycle_pc_conflict(&channels), |card|
                card.child(div().text_color(p.danger).child(CYCLE_PC_CONFLICT)))
            .child(button(SharedString::from(format!("capture-counter-events-{}", role.0)), "View counter events…", p)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.live.events.show_target(Some(EventKind::Trace));
                    this.reveal_panel(PanelKind::Events, cx);
                })));
        if channels.mode == CaptureMode::OnChip {
            body = body.child(div().flex().flex_wrap().gap(sp(8.)).child(dwt).child(counters));
        } else if channels.mode == CaptureMode::Sampling {
            body = body.child(section("OVER SWO").child(self.number_card(role, NumberCard::PcInterval, vec![self.capture_field(role, 1, &channels, p, cx).flex_1()], p, cx)));
        }
        let mask = channels.itm_ports;
        let itm_enabled = channels.itm_ports != 0;
        let target = role.clone();
        let mut itm = section("ITM TEXT")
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
                    this.change_capture(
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change_capture(target.clone(), |channels| channels.itm_ports = mask ^ (1 << port), cx);
                    })),
                );
            }
            // A simulated core keeps running when a capture stops, so the engine
            // cannot write the ITM off again there.
            let simulated = self.live.setup.as_ref().is_some_and(|setup| setup.uses_simulator());
            itm = itm.child(ports).child(self.number_card(role, NumberCard::ItmMask, vec![self.capture_field(role, 0, &channels, p, cx).flex_1()], p, cx)).child(
                div().text_color(p.text_dim).child(if simulated {
                    "Capture takes ownership of selected ports. On a simulator ITM stays enabled after the capture stops."
                } else {
                    "Capture takes ownership of selected ports. Stopping leaves ITM disabled."
                }),
            );
        }
        if matches!(channels.mode, CaptureMode::Sampling | CaptureMode::Probe) {
            let probe = section("BY THE PROBE")
                .child(support("PC sampling (probe)"))
                .child(self.number_card(role, NumberCard::Probe, vec![self.capture_field(role, 2, &channels, p, cx).flex_1(), self.capture_field(role, 3, &channels, p, cx).flex_1()], p, cx)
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
        let view = self.live.trace_ui.acquisition.rows(pc);
        let count = view.rows.len();
        let samples = view.samples;
        let sources = view.sources.clone();
        let scroll = view.scroll.clone();
        let retained_health = view.health.clone();
        let palette = *p;
        let prefix = if pc { "pc-capture" } else { "itm-capture" };
        let help = if pc {
            "Shows in which functions the program spends its time. Start uses the SWO pin when it can, otherwise the probe. How the samples are taken is chosen in Hardware Trace. Totals remain after sampling stops."
        } else {
            "Text of the firmware arrives over the SWO pin. A newline completes each line. The clocks and ports are chosen in Hardware Trace."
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
                    .child(div().flex().items_center().gap(sp(6.))
                        .child(format!("{} · {} · {}", core.label, role.0, source_status))
                        .children(self.log_mark(if pc { PanelKind::PcSampling } else { PanelKind::ItmConsole }, Some(&role), p, cx)));
                let mut actions = div().flex().flex_wrap().gap(sp(6.)).items_center();
                if pc {
                    let channels = self.capture_draft(&role);
                    let sampling = channels.mode != CaptureMode::Off && channels.pc_sample_cycles != 0;
                    let target = role.clone();
                    actions = actions.child(
                        button(
                            SharedString::from(format!("{prefix}-switch-{}", role.0)),
                            if sampling { "Stop PC sampling" } else { "Start PC sampling" },
                            p,
                        )
                        .when(sampling, |button| button.bg(p.surface_hover).text_color(p.accent))
                        .on_click(cx.listener(move |this, _, _, cx| this.switch_pc_sampling(target.clone(), !sampling, cx))),
                    );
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
                if let Some(trace) = applied {
                    card = card.child(div().text_color(p.text_dim).child(if pc {
                        format!("SWO {} Hz · one sample every {} cycles", trace.applied_swo_hz, trace.applied_pc_sample_cycles)
                    } else {
                        format!("SWO {} Hz · ports 0x{:08x}", trace.applied_swo_hz, trace.itm_ports)
                    }));
                }
                controls = controls.child(card);
            }
        } else {
            controls = controls.child("Configure a session and run Connect & discover in Setup.");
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
                .when(retained_health.warnings > 0, |line| {
                    let detail = retained_health.notices.iter().map(|notice| format!("{} · {} · {}\n{}",
                        notice.scope.core.as_deref().unwrap_or("Core unknown"), notice.scope.capture.as_deref().unwrap_or("Capture unknown"),
                        notice.badge, notice.detail)).collect::<Vec<_>>().join("\n");
                    line.child(div().id(SharedString::from(format!("{prefix}-health"))).text_color(p.text_faint)
                        .child(format!("{} of {} captures not complete", retained_health.warnings, retained_health.captures))
                        .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)))
                })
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
                        let health_color = match badge { "Capture error" => palette.danger, "Incomplete" if !pc => palette.danger, _ => palette.text_faint };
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
    fn a_core_that_has_not_started_gets_its_saved_choices_when_it_has(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let connection = capture_connection("first", false, 1);
            let waits = |workspace: &mut crate::DebugWorkspace, role: &str, status: &str| {
                workspace.live.snapshot.controls.cores.entry(role.into()).or_default().status = status.into();
            };
            // Either core can be the one that is started by the other.
            for (late, other) in [("radio", "application"), ("application", "radio")] {
                workspace.live.watch_restored.clear();
                workspace.live.trace_ui.acquisition = Default::default();
                for role in [late, other] { workspace.configure_capture(role.into(), true, true, cx); }
                workspace.live.snapshot.connection = Some(connection.clone());
                waits(workspace, other, "halted");
                for status in ["waiting-for-boot", "reset-held"] {
                    waits(workspace, late, status);
                    assert!(workspace.restore_capture_command(&late.into()).is_none());
                    workspace.sync_symbols(cx);
                    assert!(!workspace.live.watch_restored.contains(&("first".into(), late.into())), "{late} {status}");
                    assert!(workspace.live.watch_restored.contains(&("first".into(), other.into())));
                }
                waits(workspace, late, "running");
                assert!(workspace.restore_capture_command(&late.into()).is_some(), "nothing was used up while it waited");
                workspace.sync_symbols(cx);
                assert!(workspace.live.watch_restored.contains(&("first".into(), late.into())));
                workspace.live.snapshot.connection = None;
            }
        });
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

    /// Two cores with SWO trace on and a window that shows them.
    fn two_traced_cores(cx: &mut gpui::TestAppContext) -> (gpui::Entity<crate::DebugWorkspace>, gpui::VisualTestContext) {
        cx.update(gpui_component::init);
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |ws, cx| {
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let mut second = setup.session.cores[0].clone();
            second.role = "second".into();
            setup.session.cores.push(second);
            ws.live.setup = Some(setup);
            for role in ["application", "second"] {
                ws.edit_capture(role.into(), |channels| {
                    channels.mode = CaptureMode::OnChip;
                    channels.pc_sample_cycles = 16384;
                    channels.itm_ports = 1;
                }, cx);
                ws.apply_capture(role.into(), cx);
            }
        });
        let content = cx.new(|_| TraceView(entity.clone()));
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
        (entity, gpui::VisualTestContext::from_window(window.into(), cx))
    }
    fn click(visual: &mut gpui::VisualTestContext, selector: &'static str) {
        let bounds = visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_element_bounds(selector).unwrap_or_else(|| panic!("{selector} is not on screen"))
        });
        visual.simulate_click(bounds.center(), Default::default());
        visual.run_until_parked();
    }
    fn settled(visual: &mut gpui::VisualTestContext) {
        visual.executor().advance_clock(super::SETTLE * 2);
        visual.run_until_parked();
    }

    #[gpui::test]
    fn a_trace_with_nothing_ticked_does_not_look_switched_off(cx: &mut gpui::TestAppContext) {
        let (entity, mut visual) = two_traced_cores(cx);
        click(&mut visual, "capture-pc-enabled-application");
        click(&mut visual, "capture-itm-enabled-application");
        settled(&mut visual);
        entity.read_with(&visual, |ws, _| {
            assert!(ws.capture_status(&"application".into(), false).starts_with("Nothing to record yet"));
            assert!(ws.capture_status(&"second".into(), false).starts_with("Enabled"));
        });
    }

    #[gpui::test]
    fn boxes_are_used_without_a_button_and_only_for_their_core(cx: &mut gpui::TestAppContext) {
        let (entity, mut visual) = two_traced_cores(cx);
        let role: bkpt_debug_model::config::CoreRole = "application".into();
        click(&mut visual, "capture-exceptions-application");
        click(&mut visual, "capture-counter-lsu-application");
        entity.read_with(&visual, |ws, _| {
            let before = saved(ws, "application");
            assert!(!before.exceptions && before.counters.is_empty(), "Quick changes must become one restart");
        });
        settled(&mut visual);
        entity.read_with(&visual, |ws, _| {
            let now = saved(ws, "application");
            assert!(now.exceptions, "A box alone must be used without a button");
            assert_eq!(now.counters, vec![CounterName::Lsu]);
        });
        click(&mut visual, "capture-itm-port-3-application");
        click(&mut visual, "capture-pc-enabled-application");
        settled(&mut visual);
        entity.read_with(&visual, |ws, _| {
            let now = saved(ws, "application");
            assert_eq!((now.itm_ports, now.pc_sample_cycles, now.mode), (1 | 1 << 3, 0, CaptureMode::OnChip));
            assert!(ws.live.trace_ui.acquisition.settling.is_empty());
            assert_eq!(saved(ws, "second"), super::TraceChannels { mode: CaptureMode::OnChip, pc_sample_cycles: 16384, itm_ports: 1, ..super::default_capture() });
        });
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            assert_eq!(entity.read(cx).live.trace_ui.acquisition.inputs[&role][0].read(cx).value(), "0x00000009", "The mask follows its boxes");
        });
    }
    fn saved(ws: &crate::DebugWorkspace, role: &str) -> super::TraceChannels {
        ws.capture_preferences.0[&ws.watch_workspace()][&role.into()].clone()
    }
    /// Fields 0 to 2 are the clocks, 3 to 6 the numbers of the capture.
    fn type_in(entity: &gpui::Entity<crate::DebugWorkspace>, visual: &mut gpui::VisualTestContext, field: usize, text: &'static str) {
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let role = "application".into();
            let forms = &entity.read(cx).live.trace_ui;
            let input = if field < 3 { forms.inputs[&role][field].clone() } else { forms.acquisition.inputs[&role][field - 3].clone() };
            input.update(cx, |input, cx| { input.set_value(text, window, cx); input.focus(window, cx); });
        });
    }

    #[gpui::test]
    fn numbers_are_used_with_their_apply_and_never_while_somebody_types(cx: &mut gpui::TestAppContext) {
        let (entity, mut visual) = two_traced_cores(cx);
        let role: bkpt_debug_model::config::CoreRole = "application".into();
        let waits = |ws: &crate::DebugWorkspace, card: super::NumberCard, cx: &gpui::App| ws.numbers_wait(&"application".into(), card, cx);
        type_in(&entity, &mut visual, 0, "4000");
        type_in(&entity, &mut visual, 4, "64");
        click(&mut visual, "capture-exceptions-application");
        settled(&mut visual);
        entity.read_with(&visual, |ws, cx| {
            let now = saved(ws, "application");
            assert!(now.exceptions, "Half a number must not hold back a box");
            assert_eq!((now.pc_sample_cycles, ws.trace_settings(&role).cpu_hz), (16384, 0), "Nobody has applied the numbers");
            assert_eq!(ws.live.trace_ui.inputs[&role][0].read(cx).value(), "4000", "The text must stay");
            assert!(waits(ws, super::NumberCard::Clocks, cx) && waits(ws, super::NumberCard::PcInterval, cx) && !waits(ws, super::NumberCard::ItmMask, cx));
        });
        type_in(&entity, &mut visual, 0, "400000000");
        type_in(&entity, &mut visual, 2, "2000000");
        click(&mut visual, "capture-apply-clocks-application");
        entity.read_with(&visual, |ws, cx| {
            assert_eq!((ws.trace_settings(&role).cpu_hz, ws.trace_settings(&role).swo_hz), (400_000_000, 2_000_000));
            assert_eq!(ws.trace_settings(&"second".into()).cpu_hz, 0);
            assert_eq!(saved(ws, "application").pc_sample_cycles, 16384, "This card is not the other one");
            assert!(!waits(ws, super::NumberCard::Clocks, cx) && waits(ws, super::NumberCard::PcInterval, cx));
        });
        type_in(&entity, &mut visual, 4, "2048");
        click(&mut visual, "capture-apply-pc-interval-application");
        entity.read_with(&visual, |ws, cx| {
            assert_eq!(saved(ws, "application").pc_sample_cycles, 2048);
            assert!(!waits(ws, super::NumberCard::PcInterval, cx));
        });
        // The field goes on following what others change.
        entity.update(&mut visual, |ws, cx| {
            ws.edit_capture("application".into(), |channels| channels.pc_sample_cycles = 4096, cx);
            ws.apply_capture("application".into(), cx);
        });
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            assert_eq!(entity.read(cx).live.trace_ui.acquisition.inputs[&role][1].read(cx).value(), "4096");
        });
    }

    #[gpui::test]
    fn a_number_that_cannot_be_used_keeps_its_text_and_shows_why_after_apply(cx: &mut gpui::TestAppContext) {
        let (entity, mut visual) = two_traced_cores(cx);
        let role: bkpt_debug_model::config::CoreRole = "application".into();
        type_in(&entity, &mut visual, 4, "1000");
        let refused = |ws: &crate::DebugWorkspace| !ws.live.trace_ui.acquisition.refused.is_empty();
        entity.read_with(&visual, |ws, _| assert!(!refused(ws), "No reason while somebody types"));
        click(&mut visual, "capture-counter-lsu-application");
        click(&mut visual, "capture-apply-pc-interval-application");
        settled(&mut visual);
        entity.read_with(&visual, |ws, cx| {
            assert!(refused(ws));
            assert!(super::capture_field_reason(1, "1000", &ws.capture_draft(&role)).is_some());
            assert_eq!(saved(ws, "application").pc_sample_cycles, 16384);
            assert_eq!(saved(ws, "application").counters, vec![CounterName::Lsu], "The box before it must not get lost");
            assert_eq!(ws.live.trace_ui.acquisition.inputs[&role][1].read(cx).value(), "1000");
            assert!(ws.live.snapshot.error.is_none(), "The reason stands at the field, not in a banner");
        });
        type_in(&entity, &mut visual, 4, "1024");
        click(&mut visual, "capture-apply-pc-interval-application");
        entity.read_with(&visual, |ws, _| {
            assert!(!refused(ws));
            assert_eq!(saved(ws, "application").pc_sample_cycles, 1024);
        });
    }

    #[gpui::test]
    fn sampling_starts_again_in_the_way_it_was_stopped_for_each_core(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let (first, second): (bkpt_debug_model::config::CoreRole, bkpt_debug_model::config::CoreRole) = ("application".into(), "radio".into());
            workspace.select_capture_mode(first.clone(), CaptureMode::Probe, cx);
            for method in [CaptureMode::Probe, CaptureMode::OnChip] {
                workspace.edit_capture(first.clone(), |channels| { channels.mode = method; channels.pc_sample_cycles = 2048; }, cx);
                workspace.apply_capture(first.clone(), cx);
                workspace.switch_pc_sampling(first.clone(), false, cx);
                assert_eq!(workspace.capture_draft(&first).mode, CaptureMode::Off);
                workspace.switch_pc_sampling(first.clone(), true, cx);
                let again = workspace.capture_draft(&first);
                assert_eq!((again.mode, again.pc_sample_cycles), (method, 2048));
            }
            workspace.switch_pc_sampling(second.clone(), true, cx);
            assert_eq!(workspace.capture_draft(&second).mode, CaptureMode::Sampling, "The other core has its own method");
        });
    }

    #[gpui::test]
    fn a_data_watch_that_could_not_be_removed_is_removed_at_the_next_halt(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.edit_capture(role.clone(), |channels| { channels.mode = CaptureMode::OnChip; channels.pc_sample_cycles = 16384; }, cx);
            workspace.apply_capture(role.clone(), cx);
            workspace.live.snapshot.connection = Some(capture_connection("first", false, 1));
            let intent: bkpt_debug_runtime::SymbolWatch = serde_json::from_value(serde_json::json!({
                "image":"app", "name":"ticks", "elf":"firmware.elf", "scalar":null,
                "interval_ms":100, "event_interval_ms":50, "enabled":true, "graph":true, "source":"data_write"
            })).unwrap();
            let state = bkpt_debug_runtime::LiveWatches {
                context: Some(workspace.catalog_context(&role)), channels: workspace.capture_draft(&role),
                hardware: Some(serde_json::from_value(serde_json::json!({
                    "activity_id":"data-trace", "session_id":"first", "core_id":"application", "kind":"hardware_trace", "state":"running",
                    "samples":0, "retained":0, "history_limit":128, "evicted":0, "discarded":0
                })).unwrap()),
                rows: vec![bkpt_debug_runtime::WatchRow { intent, value: None, series: Default::default(), hardware_value: None }],
                ..Default::default()
            };
            workspace.live.snapshot.live_watches.insert(role.clone(), state);
            assert!(workspace.restore_capture_command(&role).is_none(), "Its own command is still on the way");
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().request_error = Some("Pause this core first".into());
            let Some(bkpt_debug_runtime::Command::ConfigureCapture { watches, .. }) = workspace.restore_capture_command(&role) else {
                panic!("The comparator is still in use");
            };
            assert!(watches.is_empty());
            assert!(workspace.restore_capture_command(&role).is_none(), "One attempt is enough");
        });
    }

    #[test]
    fn a_small_loss_harms_exact_records_but_not_a_profile() {
        let state = |ports: u32, exceptions: bool, overflows: u64| -> bkpt_debug_runtime::LiveWatches {
            let mut state = bkpt_debug_runtime::LiveWatches::default();
            let health = serde_json::json!({"bytes_per_s":0.0,"share_pct":0.0,"overflows":overflows,"rejected":0,"clipped":0,"resyncs":0,"corrupt_bytes":0});
            let images = serde_json::json!({"primary_image":"app","images":[{"id":"app","elf":"app.elf"}]});
            state.hardware = Some(serde_json::from_value(serde_json::json!({
                "activity_id":"swo","session_id":"session","core_id":"ap0","kind":"swo_itm","state":"running",
                "samples":1,"retained":1,"history_limit":128,"evicted":0,"discarded":0,
                "trace":{"output":"trace","recording":"trace.vadb","finalized":false,"empty":false,"source_manifest":"sources.json","source_revision":1,
                    "image_set":images,"image_identities":{"app":"build"},"image_attribution":"unique",
                    "cpu_hz":64000000,"requested_swo_hz":2000000,"applied_swo_hz":2000000,"clock_core_id":"ap0","continuous":true,"timestamps":0,
                    "itm_port":0,"itm_ports":ports,"itm_enabled":ports != 0,"itm_adopted":false,"exceptions":exceptions,"counters":[],
                    "watches":[],"applied_watches":[],"pc_sample_cycles":16384,"applied_pc_sample_cycles":16384,"native_bytes":100000,"native_dropped":0,
                    "decoder_health":health}
            })).unwrap());
            state
        };
        assert!(super::capture_health_warning(Some(&state(0, false, 0))).is_none());
        let few = super::capture_health_warning(Some(&state(0, false, 20))).unwrap();
        assert!(!few.harmful && (few.percent - 0.0999).abs() < 0.001, "{}", few.percent);
        assert!(super::capture_health_warning(Some(&state(1, false, 20))).unwrap().harmful, "A lost text is a hole");
        assert!(super::capture_health_warning(Some(&state(0, true, 20))).unwrap().harmful, "A lost interrupt is a hole");
        assert!(super::capture_health_warning(Some(&state(0, false, 2000))).unwrap().harmful, "Nine per cent can bend a profile");
        assert!(few.text().contains("at least 0.10 %"), "{}", few.text());

        let with = |changed: serde_json::Value| {
            let mut health = serde_json::json!({"bytes_per_s":0.0,"share_pct":0.0,"overflows":0,"rejected":0,"clipped":0,"resyncs":0,"corrupt_bytes":0});
            health.as_object_mut().unwrap().extend(changed.as_object().unwrap().clone());
            let mut state = state(0, false, 0);
            state.hardware.as_mut().unwrap().trace.as_mut().unwrap().decoder_health = Some(serde_json::from_value(health).unwrap());
            super::capture_health_warning(Some(&state))
        };
        // One slipped byte is one resynchronization and one byte, not six.
        let slipped = with(serde_json::json!({"resyncs": 100, "corrupt_bytes": 100})).unwrap();
        assert!(!slipped.harmful && (slipped.percent - 0.0999).abs() < 0.001 && slipped.text().contains("about 0.10 %"), "{}", slipped.text());
        let gap = with(serde_json::json!({"unsized_gaps": 1})).unwrap();
        assert!(gap.harmful && gap.text().contains("a part of unknown size"), "{}", gap.text());
        assert!(with(serde_json::json!({"loss_not_reported": 9})).is_none(), "Not knowing of a loss is not a loss");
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
    fn a_new_clock_that_waits_for_a_pause_is_announced(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, _| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.live.snapshot.connection = Some(capture_connection("first", true, 1));
            let channels = workspace.capture_draft(&role);
            workspace.capture_preferences.0.entry(workspace.watch_workspace()).or_default().insert(role.clone(), channels.clone());
            workspace.live.snapshot.live_watches.insert(role.clone(), bkpt_debug_runtime::LiveWatches {
                context: Some(workspace.catalog_context(&role)), channels, trace_settings: workspace.trace_settings(&role),
                hardware: Some(serde_json::from_value(serde_json::json!({
                    "activity_id":"trace", "session_id":"first", "core_id":"application", "kind":"hardware_trace", "state":"running",
                    "samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0
                })).unwrap()), ..Default::default()
            });
            assert_eq!(workspace.capture_status(&role, false), "Over SWO · collecting");
            let faster = bkpt_debug_runtime::TraceSettings { swo_hz: 4_000_000, ..workspace.trace_settings(&role) };
            workspace.trace_preferences.0.entry(workspace.watch_workspace()).or_default().insert(role.clone(), faster.clone());
            assert!(workspace.capture_status(&role, false).contains("pause this core to apply"));
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().trace_settings = faster;
            assert_eq!(workspace.capture_status(&role, false), "Over SWO · collecting");
        });
    }
    #[gpui::test]
    fn a_refused_request_is_logged_under_the_view_that_asked(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, _| {
            let role: bkpt_debug_model::config::CoreRole = "application".into();
            workspace.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            let refuse = |workspace: &mut crate::DebugWorkspace, text: &str| {
                workspace.live.snapshot.live_watches.insert(role.clone(), bkpt_debug_runtime::LiveWatches {
                    request_error: Some(text.into()), ..Default::default()
                });
                workspace.sync_studio_log();
                workspace.live.studio_log.journal.rows().last().map(|row| row.source.clone())
            };
            assert_eq!(refuse(workspace, "The watched ELF changed").as_deref(), Some("Watch"));
            workspace.live.trace_ui.acquisition.attempts.insert(role.clone(), super::CaptureRestore {
                attempt: super::CaptureAttempt { session: "first".into(), incarnation: 1, source_revision: 1, channels: Default::default(), settings: Default::default(), data_watches: Vec::new() },
                waiting: false, refused: true, retried: false,
            });
            assert_eq!(refuse(workspace, "Set the core clock").as_deref(), Some("Hardware Trace"));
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
