// SPDX-License-Identifier: GPL-3.0-or-later
//! The instruction recorder of each core: its saved choices and the form for them.
use crate::{trace_capture::trace_help, workspace::{button, checkbox}, DebugWorkspace, PanelKind};
use bkpt_debug_model::{config::CoreRole, RunState};
use bkpt_debug_runtime::history_protocol::{Access, Area, Cycles, Only, Range, SettingSupport, Sink, Timestamps, Trigger};
use bkpt_debug_runtime::{CaptureCommand, Command, HistoryCapture, HistoryCommand as H, HistorySettings, TargetSupport};
use gpui::{prelude::*, *};
use gpui_component::{input::{Input, InputEvent, InputState}, Sizable};
use std::collections::{BTreeMap, BTreeSet};
use va_gpui_kit::theme::{sp, Palette};

#[derive(Clone, Default, Debug)]
pub(crate) struct HistoryPreferences {
    /// One entry for each workspace, from before every core had its own. The first core starts
    /// with it, and its `follow` is the choice for the whole view.
    pub workspaces: BTreeMap<String, HistorySettings>,
    pub cores: BTreeMap<String, BTreeMap<CoreRole, HistorySettings>>,
}
impl HistoryPreferences {
    pub fn validate(&self) -> Result<(), String> {
        let is_large = |(root, cores): (&String, &BTreeMap<_, _>)| root.len() > 8192 || cores.len() > 256;
        if self.workspaces.len() > 128 || self.cores.len() > 128 || self.cores.iter().any(is_large) {
            return Err("Too many saved history workspaces".into());
        }
        Ok(())
    }
    fn of(&self, workspace: &str, role: &CoreRole, is_first: bool) -> HistorySettings {
        match self.cores.get(workspace) {
            Some(cores) => cores.get(role),
            None => self.workspaces.get(workspace).filter(|_| is_first),
        }.cloned().unwrap_or_default()
    }
    /// With the first choice for a core, the older one goes to the core that had it until then.
    /// Otherwise it would move to another core as soon as their order changes.
    fn remember(&mut self, workspace: String, role: &CoreRole, first: Option<CoreRole>, settings: HistorySettings) {
        let older = self.workspaces.get(&workspace).cloned();
        let cores = self.cores.entry(workspace)
            .or_insert_with(|| first.zip(older).into_iter().collect());
        cores.insert(role.clone(), settings);
    }
}

#[derive(Default)]
pub(crate) struct HistorySetupUi {
    inputs: BTreeMap<CoreRole, BTreeMap<Field, Entity<InputState>>>,
    subscriptions: Vec<Subscription>,
    restored: Option<(String, u64)>,
    discovered: BTreeSet<CoreRole>,
    expanded: BTreeSet<CoreRole>,
    /// Fields whose text could not be used. Only they show a reason, so that it does not come while somebody types.
    refused: BTreeSet<(CoreRole, Field)>,
}

/// A text field of the form. Its text and its setting are two forms of one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    CoreClock, BufferStart, BufferEnd, KeepSeconds, KeepMegabytes, CycleSpacing, TimestampSpacing,
    StartAt, StopAt, OnlyIn, TriggerAt, TriggerBytes, KeepAfter, TriggerLimit, Registers,
}
impl Field {
    const ALL: [Self; 15] = [
        Self::CoreClock, Self::BufferStart, Self::BufferEnd, Self::KeepSeconds, Self::KeepMegabytes, Self::CycleSpacing,
        Self::TimestampSpacing, Self::StartAt, Self::StopAt, Self::OnlyIn, Self::TriggerAt, Self::TriggerBytes,
        Self::KeepAfter, Self::TriggerLimit, Self::Registers,
    ];
    /// The fields that one "Apply" uses together. What is not on the screen cannot be corrected, so it does not count.
    fn card(self, settings: &HistorySettings) -> Vec<Self> {
        let record = &settings.record;
        match self {
            Self::CoreClock | Self::KeepSeconds | Self::KeepMegabytes => if settings.continuous { vec![Self::CoreClock, Self::KeepSeconds, Self::KeepMegabytes] } else { vec![Self::CoreClock] },
            Self::BufferStart | Self::BufferEnd => vec![Self::BufferStart, Self::BufferEnd],
            Self::StartAt | Self::StopAt | Self::OnlyIn => vec![Self::StartAt, Self::StopAt, Self::OnlyIn],
            Self::CycleSpacing | Self::TimestampSpacing => vec![Self::CycleSpacing, Self::TimestampSpacing],
            Self::TriggerAt | Self::TriggerBytes | Self::KeepAfter | Self::TriggerLimit => {
                let has_size = record.trigger.as_ref().is_some_and(|trigger| trigger.on != Access::Executes);
                [(Self::TriggerAt, true), (Self::TriggerBytes, has_size), (Self::KeepAfter, true), (Self::TriggerLimit, settings.on_trigger)]
                    .into_iter().filter(|(_, is_shown)| *is_shown).map(|(field, _)| field).collect()
            }
            Self::Registers => vec![Self::Registers],
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::CoreClock => "Core Hz (optional)",
            Self::BufferStart => "ETR start symbol",
            Self::BufferEnd => "ETR end symbol",
            Self::KeepSeconds => "Rolling history (s)",
            Self::KeepMegabytes => "Disk budget (MiB)",
            Self::CycleSpacing => "At least every (cycles)",
            Self::TimestampSpacing => "About every (cycles)",
            Self::StartAt => "Start at",
            Self::StopAt => "Pause at",
            Self::OnlyIn => "Record only in",
            Self::TriggerAt => "Place, variable or address",
            Self::TriggerBytes => "Bytes",
            Self::KeepAfter => "Keep after (%)",
            Self::TriggerLimit => "Save at most",
            Self::Registers => "ETM registers",
        }
    }
    fn placeholder(self) -> &'static str {
        match self {
            Self::CoreClock => "Unknown",
            Self::BufferStart | Self::BufferEnd => "Catalog default",
            Self::KeepSeconds => "Seconds",
            Self::KeepMegabytes => "0: no size limit",
            Self::CycleSpacing | Self::TimestampSpacing => "Automatic",
            Self::StartAt | Self::StopAt => "main, file.c:120, 0x08001234",
            Self::OnlyIn => "control_step, 0x08001000-0x08002000",
            Self::TriggerAt => "fault_count",
            Self::TriggerBytes => "Whole variable",
            Self::KeepAfter => "50",
            Self::TriggerLimit => "10",
            Self::Registers => "TRCCCCTLR=0x100",
        }
    }
    fn width(self) -> f32 {
        match self {
            Self::StartAt | Self::StopAt | Self::OnlyIn | Self::TriggerAt | Self::Registers => 230.,
            Self::BufferStart | Self::BufferEnd => 170.,
            _ => 135.,
        }
    }
    fn read(self, settings: &HistorySettings) -> String {
        let number = |value: u32| if value == 0 { String::new() } else { value.to_string() };
        let record = &settings.record;
        match self {
            Self::CoreClock => number(settings.cpu_hz),
            Self::BufferStart => settings.start_symbol.clone(),
            Self::BufferEnd => settings.end_symbol.clone(),
            Self::KeepSeconds => settings.keep_seconds.to_string(),
            Self::KeepMegabytes => settings.keep_mb.to_string(),
            Self::CycleSpacing => match record.cycles { Some(Cycles::AtLeast(cycles)) => cycles.to_string(), _ => String::new() },
            Self::TimestampSpacing => match record.timestamps { Some(Timestamps::Every(cycles)) => cycles.to_string(), _ => String::new() },
            Self::StartAt => record.start_at.join(", "),
            Self::StopAt => record.stop_at.join(", "),
            Self::OnlyIn => record.only_in.iter().map(|area| match area {
                Area::Function(name) => name.clone(),
                Area::Range(range) => format!("{}-{}", range.start, range.end),
            }).collect::<Vec<_>>().join(", "),
            Self::TriggerAt => record.trigger.as_ref().map(|trigger| trigger.at.clone()).unwrap_or_default(),
            Self::TriggerBytes => record.trigger.as_ref().and_then(|trigger| trigger.bytes).map(number).unwrap_or_default(),
            Self::KeepAfter => record.trigger.as_ref().and_then(|trigger| trigger.keep_after).map(|percent| percent.to_string()).unwrap_or_default(),
            Self::TriggerLimit => settings.trigger_limit.to_string(),
            Self::Registers => record.registers.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join(", "),
        }
    }
    /// Fields of something that is off do not count. What a core takes, it says itself.
    fn write(self, settings: &mut HistorySettings, text: &str, reported: Option<&BTreeMap<String, SettingSupport>>) -> Result<(), String> {
        let text = text.trim();
        let number = |least: u32, most: u32| -> Result<Option<u32>, String> {
            if text.is_empty() { return Ok(None); }
            text.parse::<u32>().ok().filter(|value| (least..=most).contains(value)).map(Some)
                .ok_or_else(|| if most == u32::MAX { format!("{}: enter a whole number of at least {least}", self.label()) }
                    else { format!("{}: enter a whole number from {least} to {most}", self.label()) })
        };
        let spacing = |name: &str| {
            let support = reported.and_then(|all| all.get(name));
            let limit = |value: Option<u64>, unknown: u32| value.map_or(unknown, |value| u32::try_from(value).unwrap_or(u32::MAX));
            number(limit(support.and_then(|support| support.least), 1), limit(support.and_then(|support| support.most), u32::MAX))
        };
        let record = &mut settings.record;
        match self {
            Self::CoreClock => settings.cpu_hz = if text.is_empty() { 0 } else {
                text.parse().map_err(|_| "Enter a whole core clock rate in Hz")?
            },
            Self::BufferStart => settings.start_symbol = text.into(),
            Self::BufferEnd => settings.end_symbol = text.into(),
            Self::KeepSeconds => settings.keep_seconds = text.parse().ok().filter(|seconds| (1..=3600).contains(seconds))
                .ok_or("Enter the rolling live history duration in seconds (1–3600)")?,
            Self::KeepMegabytes => settings.keep_mb = text.parse().ok().filter(|size| *size <= 1_048_576)
                .ok_or("Enter the live history disk budget in MiB (0–1048576, 0 for no size limit)")?,
            Self::CycleSpacing => if record.cycles.is_some() {
                record.cycles = Some(spacing("cycles")?.map_or(Cycles::On(true), Cycles::AtLeast));
            },
            Self::TimestampSpacing => if record.timestamps.is_some() {
                record.timestamps = Some(spacing("timestamps")?.map_or(Timestamps::On(true), Timestamps::Every));
            },
            Self::StartAt => record.start_at = entries(text),
            Self::StopAt => record.stop_at = entries(text),
            Self::OnlyIn => record.only_in = entries(text).into_iter().map(|entry| match entry.split_once('-') {
                Some((start, end)) if entry.starts_with("0x") => Area::Range(Range { start: start.trim().into(), end: end.trim().into() }),
                _ => Area::Function(entry),
            }).collect(),
            Self::TriggerAt => if let Some(trigger) = &mut record.trigger { trigger.at = text.into(); },
            Self::TriggerBytes => if let Some(trigger) = &mut record.trigger { trigger.bytes = number(1, u32::MAX)?; },
            Self::KeepAfter => if let Some(trigger) = &mut record.trigger { trigger.keep_after = number(0, 100)?.map(|percent| percent as u8); },
            Self::TriggerLimit => settings.trigger_limit = number(1, 1000)?.unwrap_or(HistorySettings::default().trigger_limit),
            Self::Registers => record.registers = entries(text).into_iter().map(|entry| {
                let (name, value) = entry.split_once('=').ok_or_else(|| format!("{entry}: write a register as NAME=0x…"))?;
                Ok((name.trim().to_owned(), value.trim().to_owned()))
            }).collect::<Result<_, String>>()?,
        }
        Ok(())
    }
}
/// Split at commas and semicolons, but not inside the brackets of a C++ name.
fn entries(text: &str) -> Vec<String> {
    let mut depth = 0i32;
    text.split(|character| {
        match character {
            '(' | '<' => depth += 1,
            ')' | '>' => depth = (depth - 1).max(0),
            _ => {}
        }
        depth == 0 && matches!(character, ',' | ';')
    }).map(str::trim).filter(|entry| !entry.is_empty()).map(str::to_owned).collect()
}
/// What goes to Toolkit. A trigger counts once it has a place, only data has a size, and
/// only the ETR has a buffer in the program.
fn ready(mut settings: HistorySettings) -> HistorySettings {
    if matches!(settings.sink, Sink::Etf) {
        settings.start_symbol.clear();
        settings.end_symbol.clear();
    }
    settings.record.trigger = settings.record.trigger.filter(|trigger| !trigger.at.trim().is_empty())
        .map(|trigger| Trigger { bytes: trigger.bytes.filter(|_| trigger.on != Access::Executes), ..trigger });
    settings
}
/// What is different from recording every instruction.
fn summary(settings: &HistorySettings) -> Vec<String> {
    let record = &settings.record;
    let mut out = Vec::new();
    match record.only {
        Some(Only::Program) => out.push("without interrupts".to_owned()),
        Some(Only::Interrupts) => out.push("only interrupts".to_owned()),
        None => {}
    }
    let places = [(Field::StartAt, "from"), (Field::StopAt, "until"), (Field::OnlyIn, "only in")];
    out.extend(places.into_iter().filter_map(|(field, word)| {
        let text = field.read(settings);
        (!text.is_empty()).then(|| format!("{word} {text}"))
    }));
    let switches = [
        (record.cycles.is_some(), "cycle counts"), (record.timestamps.is_some(), "timestamps"), (record.return_stack, "return stack"),
        (record.all_targets, "all branch targets"), (record.always_faults, "always faults"), (record.always_resets, "always resets"),
        (record.stall.is_some(), "own overflow rule"), (!record.registers.is_empty(), "own ETM registers"), (settings.take_over, "takes over trace units"),
    ];
    out.extend(switches.into_iter().filter(|(is_on, _)| *is_on).map(|(_, name)| name.to_owned()));
    if let Some(trigger) = record.trigger.as_ref().filter(|trigger| !trigger.at.trim().is_empty()) {
        out.push(format!("trigger when the core {} {}", access_label(trigger.on).to_lowercase(), trigger.at));
    }
    out
}
fn access_label(access: Access) -> &'static str {
    match access {
        Access::Executes => "Executes",
        Access::Reads => "Reads",
        Access::Writes => "Writes",
        Access::Accesses => "Reads or writes",
    }
}

/// Why a core does not take a setting, in the words of Toolkit.
fn refusal(support: &SettingSupport) -> Option<String> {
    let reason = support.reason.as_deref().unwrap_or("Toolkit gives no reason");
    let cause = match (&support.state, support.cause.as_deref()) {
        (TargetSupport::Supported, _) => return None,
        (_, Some("not_implemented")) => "Not implemented yet",
        (_, Some("hardware")) => "Not in this hardware",
        (_, Some("vendor_api")) => "Not offered by the vendor's software",
        (_, Some("policy")) => "Left out on purpose",
        (_, Some("current_state")) => "Not right now",
        (TargetSupport::Unsupported, _) => "Not available",
        _ => "Not known",
    };
    Some(format!("{cause}: {reason}"))
}

impl DebugWorkspace {
    /// With one core chosen for the session, it is that one.
    fn first_core(&self) -> Option<CoreRole> {
        let cores = &self.live.setup.as_ref()?.session.cores;
        self.live.single_core.clone().or_else(|| cores.first().map(|core| core.role.clone()))
    }
    /// The core that an automation command without a core means.
    #[cfg(feature = "automation")]
    pub(crate) fn history_core(&self, named: &str) -> Result<CoreRole, String> {
        let setup = self.live.setup.as_ref().ok_or("Open the project in Setup first")?;
        if named.is_empty() { return self.first_core().ok_or_else(|| "The project has no core".into()); }
        let role = CoreRole(named.into());
        setup.session.core(&role).map(|_| role).ok_or_else(|| format!("The project has no core {named}"))
    }
    fn is_ntrace(&self, role: &CoreRole) -> bool {
        let source = self.live.snapshot.history.captures.get(role).and_then(|capture| capture.status.as_ref())
            .map(|status| status.native.source.architecture.as_str()).filter(|architecture| !architecture.is_empty());
        source.unwrap_or(self.target_architecture()).starts_with("riscv")
    }
    pub(crate) fn history_settings(&self, role: &CoreRole) -> HistorySettings {
        let is_first = self.first_core().as_ref() == Some(role);
        let mut settings = self.history_preferences.of(&self.watch_workspace(), role, is_first);
        if !self.is_ntrace(role) { settings.continuous = false; }
        settings
    }
    /// The settings as they go to Toolkit. A clock that somebody has entered for SWO counts here too.
    fn history_request(&self, role: &CoreRole) -> HistorySettings {
        let mut settings = ready(self.history_settings(role));
        if settings.cpu_hz == 0 { settings.cpu_hz = self.trace_settings(role).cpu_hz; }
        settings
    }
    pub(crate) fn remember_history_settings(&mut self, role: &CoreRole, mut settings: HistorySettings) {
        let workspace = self.watch_workspace();
        if !self.is_ntrace(role) {
            let is_first = self.first_core().as_ref() == Some(role);
            settings.continuous = self.history_preferences.of(&workspace, role, is_first).continuous;
        }
        let first = self.first_core();
        self.history_preferences.remember(workspace, role, first, settings);
    }
    fn history_follow(&self) -> bool {
        self.history_preferences.workspaces.get(&self.watch_workspace()).is_none_or(|settings| settings.follow)
    }
    fn remember_history_follow(&mut self, follow: bool) {
        self.history_preferences.workspaces.entry(self.watch_workspace()).or_default().follow = follow;
    }
    fn history_captures(&self, role: &CoreRole) -> Option<&HistoryCapture> {
        self.live.snapshot.history.captures.get(role)
    }
    pub(crate) fn history_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let roles: Vec<_> = self.live.setup.iter().flat_map(|setup| &setup.session.cores).map(|core| core.role.clone()).collect();
        for role in roles {
            if self.live.trace_ui.history.setup.inputs.contains_key(&role) { continue; }
            let settings = self.history_settings(&role);
            let inputs: BTreeMap<_, _> = Field::ALL.into_iter().map(|field| (field, cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(field.placeholder());
                input.set_value(field.read(&settings), window, cx);
                input
            }))).collect();
            for (field, input) in &inputs {
                let (role, field) = (role.clone(), *field);
                let subscription = cx.subscribe(input, move |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) { this.apply_history_fields(&role, field, cx); }
                });
                self.live.trace_ui.history.setup.subscriptions.push(subscription);
            }
            self.live.trace_ui.history.setup.inputs.insert(role, inputs);
        }
    }
    pub(crate) fn restore_history(&mut self, cx: &mut Context<Self>) {
        if self.recordings.active() || !self.target_feature_visible("etm") { return; }
        let Some(connection) = &self.live.snapshot.connection else {
            self.live.trace_ui.history.setup.restored = None;
            self.live.trace_ui.history.setup.discovered.clear();
            return;
        };
        let key = (connection.session_id().to_owned(), connection.incarnation());
        let roles: Vec<_> = connection.cores().keys().cloned().collect();
        if self.live.trace_ui.history.setup.restored.as_ref() != Some(&key) {
            self.live.trace_ui.history.setup.restored = Some(key);
            // A new status of the same session must not start a running recorder again.
            let records = |role: &CoreRole| self.history_captures(role).is_some_and(|capture| capture.records_in(connection.session_id()));
            let enabled: Vec<_> = roles.iter().filter(|role| !records(role)).map(|role| (role, self.history_request(role)))
                .filter(|(role, settings)| settings.enabled && self.core_feature_visible(Some(role), "etm")).collect();
            if !enabled.is_empty() { self.command(Command::History(H::SetFollow(self.history_follow())), cx); }
            for (role, settings) in enabled {
                self.command(Command::History(CaptureCommand::Configure(Some(settings)).on(role.clone())), cx);
            }
        }
        self.discover_history(cx);
    }
    /// Ask each core what its recorder can do, while its form is on the screen.
    pub(crate) fn discover_history(&mut self, cx: &mut Context<Self>) {
        let ui = &self.live.trace_ui;
        let snapshot = &self.live.snapshot;
        if !ui.acquisition.etm_tab || !self.panel_is_active(PanelKind::HardwareTrace) || self.recordings.active()
            || snapshot.busy.is_some() || snapshot.history.pending.is_some() { return; }
        let Some(connection) = &snapshot.connection else { return };
        let next = connection.cores().iter().find(|(role, core)| {
            !ui.history.setup.discovered.contains(*role)
                && !snapshot.controls.waits_to_start(role)
                && self.core_feature_visible(Some(role), "etm")
                && snapshot.works_while_running(&core.endpoint, "etm")
                && snapshot.history.captures.get(*role).is_none_or(|capture| capture.status.is_none() && !capture.configuration_pending)
        }).map(|(role, _)| role.clone());
        if let Some(role) = next {
            self.live.trace_ui.history.setup.discovered.insert(role.clone());
            self.command(Command::History(CaptureCommand::Discover.on(role)), cx);
        }
    }
    /// What the text of a field makes out of these settings.
    fn write_history_field(&self, role: &CoreRole, field: Field, settings: &mut HistorySettings, cx: &App) -> Result<(), String> {
        let Some(input) = self.live.trace_ui.history.setup.inputs.get(role).and_then(|inputs| inputs.get(&field)) else { return Ok(()) };
        let reported = self.history_captures(role).and_then(|capture| capture.status.as_ref()).and_then(|status| status.native.settings.as_ref());
        field.write(settings, &input.read(cx).value(), reported)
    }
    /// The text of this field is not the setting in use.
    fn history_field_waits(&self, role: &CoreRole, field: Field, settings: &HistorySettings, cx: &App) -> bool {
        let mut typed = settings.clone();
        self.write_history_field(role, field, &mut typed, cx).is_err() || &typed != settings
    }
    /// Save a choice, and use it at once if there is a session. Text waits for its "Apply".
    pub(crate) fn edit_history(&mut self, role: &CoreRole, edit: impl FnOnce(&mut HistorySettings), cx: &mut Context<Self>) {
        let previous = self.history_settings(role);
        let mut settings = previous.clone();
        edit(&mut settings);
        // What stood in the fields of a choice before it was switched off counts again with it.
        let mut fields = Vec::new();
        if previous.record.cycles.is_none() { fields.push(Field::CycleSpacing); }
        if previous.record.timestamps.is_none() { fields.push(Field::TimestampSpacing); }
        if previous.record.trigger.is_none() { fields.extend([Field::TriggerAt, Field::TriggerBytes, Field::KeepAfter]); }
        for field in fields {
            let mut filled = settings.clone();
            if self.write_history_field(role, field, &mut filled, cx).is_ok() { settings = filled; }
        }
        if settings != previous { self.apply_history_settings(role, settings, cx); }
        cx.notify();
    }
    /// Use the text of a card. A wrong one stays in its field, with its reason.
    fn apply_history_fields(&mut self, role: &CoreRole, field: Field, cx: &mut Context<Self>) {
        let previous = self.history_settings(role);
        let mut settings = previous.clone();
        let mut usable = true;
        for field in field.card(&previous) {
            let entry = (role.clone(), field);
            if self.write_history_field(role, field, &mut settings, cx).is_ok() {
                self.live.trace_ui.history.setup.refused.remove(&entry);
            } else {
                self.live.trace_ui.history.setup.refused.insert(entry);
                usable = false;
            }
        }
        if usable && settings != previous { self.apply_history_settings(role, settings, cx); }
        cx.notify();
    }
    /// Back to the common case, also for choices that this core or Toolkit does not take.
    fn reset_history(&mut self, role: &CoreRole, cx: &mut Context<Self>) {
        // The fields are made again from the settings.
        self.live.trace_ui.history.setup.inputs.remove(role);
        self.edit_history(role, |settings| {
            settings.record = Default::default();
            settings.take_over = false;
        }, cx);
    }
    pub(crate) fn apply_history_settings(&mut self, role: &CoreRole, settings: HistorySettings, cx: &mut Context<Self>) {
        let starts = settings.enabled && !self.history_settings(role).enabled;
        self.remember_history_settings(role, settings);
        self.save_layout();
        if starts {
            let form = PanelKind::HardwareTrace.primary();
            let in_form = self.layout.is_active(form);
            self.reveal_panel(PanelKind::EtmHistory, cx);
            // The other cores are switched on in the same form, so the history does not cover it.
            if in_form && !self.layout.is_active(form) {
                self.layout.open(form, true);
            }
            self.history_action(H::SetFollow(self.history_follow()), cx);
        }
        if self.live.snapshot.connection.as_ref().is_some_and(|connection| connection.cores().contains_key(role)) {
            let settings = self.history_request(role);
            self.history_action(CaptureCommand::Configure(settings.enabled.then_some(settings)).on(role.clone()), cx);
        }
        cx.notify();
    }
    /// The same change as in the form, for one core. The fields show it afterwards.
    #[cfg(feature = "automation")]
    pub(crate) fn automate_history_settings(&mut self, role: &CoreRole, change: &serde_json::Value, cx: &mut Context<Self>) -> Result<(), String> {
        let mut settings = serde_json::to_value(self.history_settings(role)).map_err(|error| error.to_string())?;
        let (Some(settings_fields), Some(change)) = (settings.as_object_mut(), change.as_object()) else {
            return Err("Settings must be an object".into());
        };
        settings_fields.extend(change.clone());
        let settings = serde_json::from_value(settings).map_err(|error| error.to_string())?;
        self.live.trace_ui.history.setup.inputs.remove(role);
        self.apply_history_settings(role, settings, cx);
        Ok(())
    }
    #[cfg(feature = "automation")]
    pub(crate) fn history_setup_snapshot(&self, cx: &App) -> serde_json::Value {
        let cores = self.live.setup.iter().flat_map(|setup| &setup.session.cores).map(|core| {
            let settings = self.history_settings(&core.role);
            let fields = self.live.trace_ui.history.setup.inputs.get(&core.role).into_iter().flatten()
                .map(|(field, input)| (format!("{field:?}"), input.read(cx).value().to_string())).collect::<BTreeMap<_, _>>();
            let waiting = Field::ALL.into_iter().filter(|field| self.history_field_waits(&core.role, *field, &settings, cx))
                .map(|field| format!("{field:?}")).collect::<Vec<_>>();
            serde_json::json!({"role": core.role.0, "visible": self.core_feature_visible(Some(&core.role), "etm"), "waiting": waiting,
                "summary": summary(&settings), "settings": settings, "fields": fields,
                "expanded": self.live.trace_ui.history.setup.expanded.contains(&core.role)})
        }).collect::<Vec<_>>();
        serde_json::json!(cores)
    }
    /// Scripts from before every core had a recorder read the one of the first core here.
    #[cfg(feature = "automation")]
    pub(crate) fn add_first_capture(&self, history: &mut serde_json::Value) {
        let first = self.first_core().and_then(|role| history["captures"].get(&role.0).cloned());
        let capture = first.unwrap_or_else(|| serde_json::json!(HistoryCapture::default()));
        let (Some(history), Some(capture)) = (history.as_object_mut(), capture.as_object()) else { return };
        for (name, value) in capture {
            if history.get(name).is_none_or(serde_json::Value::is_null) { history.insert(name.clone(), value.clone()); }
        }
    }
    pub(crate) fn history_setup(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.live.snapshot.history;
        let mut body = div().min_w_0().w_full().flex().flex_col().gap(sp(10.));
        let Some(setup) = &self.live.setup else {
            return body.child("Configure a session in Setup.").into_any_element();
        };
        for core in &setup.session.cores {
            body = body.child(self.history_core_form(&core.role, &core.label, p, cx));
        }
        // The session learns the choice with the first recorder that is switched on.
        let records = setup.session.cores.iter().any(|core| self.history_settings(&core.role).enabled);
        let follow = if records && self.live.snapshot.connection.is_some() { state.follow } else { self.history_follow() };
        body = body.child(checkbox("history-follow", "Show newest capture automatically", follow, p)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.remember_history_follow(!follow);
                this.save_layout();
                this.history_action(H::SetFollow(!follow), cx);
            })))
            .child(div().text_color(p.text_faint).child("Display only; capture triggers are unchanged. Turn off to keep the current capture while inspecting it."));
        if let Some(pending) = &state.pending {
            body = body.child(div().text_color(p.text_dim).child(pending.clone()));
        }
        body.children(self.log_mark(PanelKind::HardwareTrace, None, p, cx)).child(self.history_recordings(p, cx)).into_any_element()
    }
    fn history_field(&self, role: &CoreRole, field: Field, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.live.trace_ui.history.setup.inputs.get(role).and_then(|inputs| inputs.get(&field)) else {
            return div().into_any_element();
        };
        let selector = format!("history-field-{field:?}-{}", role.0);
        let reason = self.live.trace_ui.history.setup.refused.contains(&(role.clone(), field))
            .then(|| self.write_history_field(role, field, &mut self.history_settings(role), cx).err()).flatten();
        div().debug_selector(move || selector).w(sp(field.width()))
            .child(div().text_color(p.text_faint).text_size(sp(10.)).child(field.label()))
            .child(Input::new(input).small())
            .when_some(reason, |line, reason| line.child(div().text_size(sp(10.)).text_color(p.danger).child(reason))).into_any_element()
    }
    /// The button that uses the text of a card, named by its first field.
    fn history_apply(&self, role: &CoreRole, field: Field, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let settings = self.history_settings(role);
        let waits = field.card(&settings).into_iter().any(|field| self.history_field_waits(role, field, &settings, cx));
        let target = role.clone();
        // The label of the fields has the same height.
        div().pt(sp(16.)).child(crate::trace_capture::apply_button(format!("history-apply-{field:?}-{}", role.0), waits, p)
            .on_click(cx.listener(move |this, _, _, cx| this.apply_history_fields(&target, field, cx)))).into_any_element()
    }
    fn history_toggle(&self, role: &CoreRole, id: &str, label: &'static str, on: bool, p: &Palette, cx: &mut Context<Self>,
        change: impl Fn(&mut HistorySettings) + 'static) -> AnyElement {
        let target = role.clone();
        checkbox(SharedString::from(format!("history-{id}-{}", role.0)), label, on, p)
            .on_click(cx.listener(move |this, _, _, cx| this.edit_history(&target, &change, cx))).into_any_element()
    }
    fn history_choice(&self, role: &CoreRole, id: &str, label: &'static str, selected: bool, p: &Palette, cx: &mut Context<Self>,
        change: impl Fn(&mut HistorySettings) + 'static) -> AnyElement {
        let target = role.clone();
        button(SharedString::from(format!("history-{id}-{}", role.0)), label, p)
            .when(selected, |button| button.bg(p.surface_hover).text_color(p.accent))
            .on_click(cx.listener(move |this, _, _, cx| this.edit_history(&target, &change, cx))).into_any_element()
    }
    fn history_core_form(&self, role: &CoreRole, label: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let riscv = self.is_ntrace(role);
        let mut card = div().min_w_0().w_full().flex().flex_col().gap(sp(6.)).p(sp(8.)).border_1().border_color(p.border)
            .child(div().flex().items_center().gap(sp(6.)).text_color(p.text).child(format!("{label} · {}", role.0))
                .children(self.log_mark(PanelKind::HardwareTrace, Some(role), p, cx)));
        if !self.core_feature_visible(Some(role), "etm") {
            return card.child(div().text_color(p.text_dim).child("This core has no instruction trace.")).into_any_element();
        }
        let settings = self.history_settings(role);
        let capture = self.history_captures(role);
        let core = self.live.snapshot.connection.as_ref().and_then(|connection| connection.cores().get(role));
        let while_running = core.is_some_and(|core| self.live.snapshot.works_while_running(&core.endpoint, "etm"));
        card = card.child(self.history_toggle(role, "enabled", if riscv { "Enable N-Trace" } else { "Enable ETM" }, settings.enabled, p, cx,
            |settings| settings.enabled = !settings.enabled));
        card = card.child(div().text_color(p.text_dim).child(if riscv && settings.continuous {
            "Decode N-Trace while the core runs. Enabling arms automatically; disabling releases capture at the next halt."
        } else if while_running {
            "Capture the on-chip instruction window at the selected stops. Changes apply at once, also while the core runs."
        } else {
            "Capture the on-chip instruction window at the selected stops. Enabling arms capture automatically; disabling releases it at the next halt."
        }));
        if riscv {
            let modes = [(false, "at-stops", "At stops"), (true, "continuous", "Continuous")].map(|(continuous, id, label)|
                self.history_choice(role, id, label, settings.continuous == continuous, p, cx, move |settings| settings.continuous = continuous));
            card = card.child(div().flex().gap(sp(4.)).items_center().child("Capture").children(modes));
        }
        if self.live.snapshot.controls.waits_to_start(role) {
            card = card.child(div().text_color(p.text_dim).child(if settings.enabled {
                "This CPU has not started yet. Recording begins when it has."
            } else {
                "This CPU has not started yet. Its trace unit can be read when it has."
            }));
        } else {
            card = self.history_recorder_state(card, capture, while_running, core.is_some_and(|core| core.state == RunState::Running), p);
        }
        let mut fields = vec![Field::CoreClock];
        if riscv && settings.continuous { fields.extend([Field::KeepSeconds, Field::KeepMegabytes]); }
        card = card.child(div().flex().flex_wrap().items_start().gap(sp(6.)).children(fields.into_iter().map(|field| self.history_field(role, field, p, cx)))
            .child(self.history_apply(role, Field::CoreClock, p, cx)));
        if settings.cpu_hz == 0 {
            card = card.child(div().text_color(p.text_faint).child(match self.trace_settings(role).cpu_hz {
                0 if riscv && settings.continuous => "Enter Core Hz: a rolling history counts its seconds with it.".to_owned(),
                0 => "Recording needs no core clock. With one, counts and timestamps become seconds.".to_owned(),
                known => format!("Uses the core clock of the SWO settings, {known} Hz."),
            }));
        }
        let mut stops = div().flex().flex_wrap().gap(sp(4.));
        if !(riscv && settings.continuous) {
            stops = stops
                .child(self.history_toggle(role, "pause", "Pause", settings.pause, p, cx, |settings| settings.pause = !settings.pause))
                .child(self.history_toggle(role, "breakpoint", "Breakpoint", settings.breakpoint, p, cx, |settings| settings.breakpoint = !settings.breakpoint))
                .child(self.history_toggle(role, "fault", if riscv { "Trap" } else { "Fault" }, settings.fault, p, cx, |settings| settings.fault = !settings.fault))
                .child(self.history_toggle(role, "every-halt", "Every halt", settings.every_halt, p, cx, |settings| settings.every_halt = !settings.every_halt));
        }
        if riscv {
            stops = stops.child(self.history_toggle(role, "ntrace-timestamps", "Timestamps", settings.timestamps, p, cx, |settings| settings.timestamps = !settings.timestamps));
            if !settings.continuous {
                stops = stops.child(self.history_toggle(role, "stop-when-full", "Stop when full", settings.stop_when_full, p, cx, |settings| settings.stop_when_full = !settings.stop_when_full));
            }
        }
        card = card.child(stops).child(div().text_color(p.text_faint).child(match (riscv, settings.continuous) {
            (true, true) => "Rolling live history discards older data at the selected limits. Stops finish the current window without taking separate snapshots. It can be reopened from its recording. Debug Timeline replay currently supports captures at stops.",
            (true, false) => "Circular mode keeps the latest on-chip window. Every halt also captures steps and watchpoints.",
            (false, _) => "Every halt captures pauses, breakpoints, faults, steps, and watchpoints.",
        }));
        if !riscv { card = card.child(self.history_details(role, &settings, capture, p, cx)); }
        for note in capture.iter().flat_map(|capture| &capture.notes) {
            card = card.child(div().text_color(p.text_dim).child(note.clone()));
        }
        for event in capture.iter().flat_map(|capture| capture.events.iter().rev().take(4)) {
            card = card.child(div().text_ellipsis().text_color(p.text_dim).child(format!(
                "{} {} · {} · {} ms{}", if event.trigger == Some(true) { "Trigger after stop" } else { "Stop" }, event.stop_id, event.stage, event.capture_ms,
                if event.error.is_some() { " · failed, see the log" } else { "" })));
        }
        card.into_any_element()
    }
    fn history_recorder_state(&self, mut card: Div, capture: Option<&HistoryCapture>, while_running: bool, is_running: bool, p: &Palette) -> Div {
        let Some(capture) = capture else {
            return card.child(div().text_color(p.text_faint).child("Enable instruction trace to detect the target's trace sink and buffer."));
        };
        if capture.configuration_pending {
            card = card.child(div().text_color(p.text_dim).child(if is_running && !while_running {
                "Applying settings when the target is paused and the current capture finishes…"
            } else {
                "Applying settings when the current capture finishes…"
            }));
        }
        let Some(status) = &capture.status else {
            return card.child(div().text_color(p.text_faint).child("Enable instruction trace to detect the target's trace sink and buffer."));
        };
        let native = &status.native;
        card = card.child(div().text_color(p.text_dim).child(format!(
            "{} · {} · {} buffer · {} used{}", native.state, native.sink.kind,
            crate::history::bytes(native.buffer.capacity as u64), crate::history::bytes(native.buffer.bytes_used as u64),
            if native.buffer.wrapped { " · wrapped" } else { "" })));
        if status.owned && native.state == "off" {
            card = card.child(div().text_color(p.text).child("Capture stopped. Disable and enable instruction trace to retry."));
        }
        if native.policies.requires_elf_reservation {
            card = card.child(div().text_color(p.text_dim).child("ETR requires a buffer reserved by the loaded ELF. Use both boundary symbols, or leave both blank for the target defaults."));
        }
        card
    }
    /// Everything beyond the common case. It stays folded until somebody wants it.
    fn history_details(&self, role: &CoreRole, settings: &HistorySettings, capture: Option<&HistoryCapture>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let expanded = self.live.trace_ui.history.setup.expanded.contains(role);
        let chosen = summary(settings);
        let target = role.clone();
        let mut body = div().flex().flex_col().gap(sp(8.)).child(div().flex().flex_wrap().items_center().gap(sp(6.))
            .child(button(SharedString::from(format!("history-more-{}", role.0)), if expanded { "Hide trace settings" } else { "Trace settings…" }, p)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let expanded = &mut this.live.trace_ui.history.setup.expanded;
                    if !expanded.remove(&target) { expanded.insert(target.clone()); }
                    cx.notify();
                })))
            .when(!chosen.is_empty(), |line| {
                let target = role.clone();
                line.child(button(SharedString::from(format!("history-reset-{}", role.0)), "Record every instruction", p)
                    .on_click(cx.listener(move |this, _, _, cx| this.reset_history(&target, cx))))
            })
            .child(div().flex_1().min_w_0().text_color(p.text_dim).child(if chosen.is_empty() { "Records every instruction".to_owned() } else { format!("Records {}", chosen.join(" · ")) })));
        if !expanded { return body.into_any_element(); }
        let status = capture.and_then(|capture| capture.status.as_ref());
        let supports = status.and_then(|status| status.native.settings.as_ref());
        let section = |title: &'static str, help: &'static str| div().flex().flex_col().gap(sp(6.)).p(sp(8.)).border_1().border_color(p.border)
            .child(div().flex().items_center().child(div().flex_1().text_color(p.text_faint).child(title))
                .child(trace_help(format!("history-help-{title}-{}", role.0), help)));
        // Without a report nothing is refused here: Toolkit answers when it is used.
        let refused = |name: &str| supports.and_then(|all| all.get(name)).and_then(refusal);
        let line = |text: String| div().text_size(sp(10.)).text_color(p.text_dim).child(text);
        let row = || div().flex().flex_wrap().items_end().gap(sp(6.));
        let fields_row = || div().flex().flex_wrap().items_start().gap(sp(6.));

        let mut sinks = section("TRACE MEMORY", "Automatic takes the memory that this chip has for the trace. The ETR writes into the RAM of the chip and needs a buffer that the program keeps free.")
            .child(row().children([("sink-auto", "Automatic", Sink::Auto), ("sink-etf", "ETF", Sink::Etf), ("sink-etr", "ETR", Sink::Etr)].map(|(id, label, sink)|
                self.history_choice(role, id, label, std::mem::discriminant(&settings.sink) == std::mem::discriminant(&sink), p, cx, move |settings| settings.sink = sink))));
        if !matches!(settings.sink, Sink::Etf) {
            sinks = sinks.child(fields_row().child(self.history_field(role, Field::BufferStart, p, cx)).child(self.history_field(role, Field::BufferEnd, p, cx))
                .child(self.history_apply(role, Field::BufferStart, p, cx)));
        }
        body = body.child(sinks);
        if status.is_some() && supports.is_none() {
            return body.child(line("This Toolkit always records every instruction. A newer one can take more settings.".into())).into_any_element();
        }
        if status.is_none() {
            body = body.child(line("Connect to see which of these settings this core has.".into()));
        }

        let record = &settings.record;
        let mut what = section("WHAT TO RECORD", "Places are functions, source lines or addresses, with commas between them. Start and pause places, areas and the trigger share two to eight comparators with watchpoints and traced variables.");
        what = what.child(match refused("only") {
            Some(reason) => line(format!("Only a part · {reason}")),
            None => row().children([("only-all", "Everything", None), ("only-program", "Without interrupts", Some(Only::Program)), ("only-interrupts", "Only interrupts", Some(Only::Interrupts))].map(|(id, label, only)|
                self.history_choice(role, id, label, record.only == only, p, cx, move |settings| settings.record.only = only))),
        });
        let mut places = fields_row();
        let mut reasons = Vec::new();
        for (name, field) in [("start_at", Field::StartAt), ("stop_at", Field::StopAt), ("only_in", Field::OnlyIn)] {
            match refused(name) {
                Some(reason) => reasons.push(line(format!("{} · {reason}", field.label()))),
                None => places = places.child(self.history_field(role, field, p, cx)),
            }
        }
        if reasons.len() < 3 { places = places.child(self.history_apply(role, Field::StartAt, p, cx)); }
        what = what.child(places).children(reasons);
        let mut always = row();
        for (name, id, label, on, change) in [
            ("always_faults", "always-faults", "Faults in any case", record.always_faults, (|settings| settings.record.always_faults ^= true) as fn(&mut HistorySettings)),
            ("always_resets", "always-resets", "Resets in any case", record.always_resets, |settings| settings.record.always_resets ^= true),
        ] {
            always = always.child(match refused(name) {
                Some(reason) => line(format!("{label} · {reason}")).into_any_element(),
                None => self.history_toggle(role, id, label, on, p, cx, change),
            });
        }
        body = body.child(what.child(always));

        let mut times = section("TIMES", "Cycle counts give real times and need more trace memory, so the history gets shorter. Timestamps need little and let you put the histories of several cores side by side.");
        times = times.child(match refused("cycles") {
            Some(reason) => line(format!("Cycle counts · {reason}")),
            None => row().child(self.history_toggle(role, "cycles", "Cycle counts", record.cycles.is_some(), p, cx,
                    |settings| settings.record.cycles = settings.record.cycles.is_none().then_some(Cycles::On(true))))
                .when(record.cycles.is_some(), |row| row.child(self.history_field(role, Field::CycleSpacing, p, cx))),
        });
        times = times.child(match refused("timestamps") {
            Some(reason) => line(format!("Timestamps · {reason}")),
            None => row().child(self.history_toggle(role, "timestamps", "Timestamps", record.timestamps.is_some(), p, cx,
                    |settings| settings.record.timestamps = settings.record.timestamps.is_none().then_some(Timestamps::On(true))))
                .when(record.timestamps.is_some(), |row| row.child(self.history_field(role, Field::TimestampSpacing, p, cx))),
        });
        if (record.cycles.is_some() && refused("cycles").is_none()) || (record.timestamps.is_some() && refused("timestamps").is_none()) {
            times = times.child(div().flex().child(self.history_apply(role, Field::CycleSpacing, p, cx)));
        }
        body = body.child(times);

        let mut room = section("ROOM AND SPEED", "The return stack leaves out where a function returns to when that is no surprise, so more calls fit into the same memory. All branch targets needs more, and in a tight loop it can fill the trace without a place to start reading, so record only in the functions of interest with it. When the trace gets too much, the core can wait a little instead of losing a part.");
        let mut toggles = row();
        for (name, id, label, on, change) in [
            ("return_stack", "return-stack", "Return stack (longer history)", record.return_stack, (|settings| settings.record.return_stack ^= true) as fn(&mut HistorySettings)),
            ("all_targets", "all-targets", "All branch targets", record.all_targets, |settings| settings.record.all_targets ^= true),
        ] {
            toggles = toggles.child(match refused(name) {
                Some(reason) => line(format!("{label} · {reason}")).into_any_element(),
                None => self.history_toggle(role, id, label, on, p, cx, change),
            });
        }
        room = room.child(toggles).child(match refused("stall") {
            Some(reason) => line(format!("Hold the core before something gets lost · {reason}")),
            None => row().child(div().child("Hold the core before something gets lost")).children(
                [("stall-auto", "Automatic", None), ("stall-0", "Never", Some(0)), ("stall-1", "Late", Some(1)), ("stall-2", "Medium", Some(2)), ("stall-3", "Early", Some(3))]
                    .map(|(id, label, stall)| self.history_choice(role, id, label, record.stall == stall, p, cx, move |settings| settings.record.stall = stall))),
        });
        body = body.child(room);

        let mut trigger = section("TRIGGER", "The recorder stops a little after this happens and saves the history. The core goes on running.");
        if let Some(reason) = refused("trigger") {
            trigger = trigger.child(line(reason));
        } else {
            let current = record.trigger.as_ref();
            trigger = trigger.child(row()
                .child(self.history_choice(role, "trigger-off", "Off", current.is_none(), p, cx, |settings| settings.record.trigger = None))
                .children([("trigger-executes", Access::Executes), ("trigger-reads", Access::Reads), ("trigger-writes", Access::Writes), ("trigger-accesses", Access::Accesses)].map(|(id, on)|
                    self.history_choice(role, id, access_label(on), current.is_some_and(|trigger| trigger.on == on), p, cx, move |settings| {
                        settings.record.trigger.get_or_insert_with(|| Trigger { on, at: String::new(), bytes: None, keep_after: None }).on = on;
                    }))));
            if let Some(current) = current {
                trigger = trigger.child(row()
                        .child(self.history_toggle(role, "on-trigger", "Save the history", settings.on_trigger, p, cx, |settings| settings.on_trigger = !settings.on_trigger)))
                    .child(fields_row().children(Field::TriggerAt.card(settings).into_iter().map(|field| self.history_field(role, field, p, cx)))
                        .child(self.history_apply(role, Field::TriggerAt, p, cx)));
                if current.at.trim().is_empty() {
                    trigger = trigger.child(div().text_color(p.warn).child("Enter a place, variable or address and use Apply. The trigger is off until then."));
                }
            }
        }
        body = body.child(trigger);

        let mut expert = section("EXPERT", "Registers have the names from the manual of the ETM and count more than the settings above. Taking over uses trace units that the program or another tool has left on.");
        expert = expert.child(match refused("registers") {
            Some(reason) => line(format!("ETM registers · {reason}")).into_any_element(),
            None => fields_row().child(self.history_field(role, Field::Registers, p, cx)).child(self.history_apply(role, Field::Registers, p, cx)).into_any_element(),
        });
        expert = expert.child(match refused("take_over") {
            Some(reason) => line(format!("Take over trace units that are in use · {reason}")).into_any_element(),
            None => row().child(self.history_toggle(role, "take-over", "Take over trace units that are in use", settings.take_over, p, cx, |settings| settings.take_over = !settings.take_over)).into_any_element(),
        });
        body.child(expert).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{ready, refusal, summary, Field, HistoryPreferences};
    use crate::PanelKind;
    use bkpt_debug_model::config::CoreRole;
    use bkpt_debug_runtime::history_protocol::{Access, Area, Cycles, Range, SettingSupport, Settings, Sink, Timestamps, Trigger};
    use bkpt_debug_runtime::{HistorySettings, TargetSupport};

    fn full() -> HistorySettings {
        HistorySettings {
            cpu_hz: 400_000_000, start_symbol: "_trace_start".into(), end_symbol: "_trace_end".into(), keep_seconds: 30, keep_mb: 5, trigger_limit: 3,
            record: Settings {
                cycles: Some(Cycles::AtLeast(16)), timestamps: Some(Timestamps::Every(500)), start_at: vec!["main".into(), "app.c:120".into()],
                stop_at: vec!["0x08001234".into()],
                only_in: vec![Area::Function("ring<int, 3>::push(int, int)".into()), Area::Range(Range { start: "0x08001000".into(), end: "0x08002000".into() })],
                trigger: Some(Trigger { on: Access::Writes, at: "count".into(), bytes: Some(2), keep_after: Some(0) }),
                registers: [("TRCCCCTLR".to_owned(), "0x100".to_owned())].into(), ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn every_field_gives_back_the_setting_that_it_shows() {
        for settings in [full(), HistorySettings::default()] {
            // The switches come from the buttons. The fields only fill in the rest.
            let mut read = settings.clone();
            read.record.cycles = settings.record.cycles.map(|_| Cycles::On(true));
            read.record.timestamps = settings.record.timestamps.map(|_| Timestamps::On(true));
            for field in Field::ALL {
                let text = field.read(&settings);
                field.write(&mut read, "", None).ok();
                field.write(&mut read, &text, None).unwrap();
            }
            assert_eq!(read, settings);
        }
    }

    #[test]
    fn wrong_text_names_its_field_and_a_field_of_something_off_changes_nothing() {
        let mut settings = full();
        let limits = |most| SettingSupport { state: TargetSupport::Supported, cause: None, reason: None, least: Some(1), most: Some(most) };
        let reported = [("cycles".to_owned(), limits(4095)), ("timestamps".to_owned(), limits(65535))].into();
        for (field, text) in [(Field::CycleSpacing, "0"), (Field::CycleSpacing, "5000"), (Field::TimestampSpacing, "65536"), (Field::KeepAfter, "101"),
            (Field::TriggerLimit, "0"), (Field::TriggerBytes, "0"), (Field::TriggerBytes, "two")] {
            assert!(field.write(&mut settings, text, Some(&reported)).unwrap_err().contains(field.label()), "{field:?}");
        }
        for (field, text) in [(Field::CoreClock, "fast"), (Field::KeepSeconds, ""), (Field::KeepSeconds, "3601"), (Field::KeepMegabytes, "1048577"), (Field::Registers, "TRCCCCTLR")] {
            assert!(field.write(&mut settings, text, None).is_err(), "{field:?}");
        }
        assert_eq!(settings, full());
        // Another core takes more, and before it has said anything Studio makes up no limit.
        for reported in [Some([("cycles".to_owned(), limits(8000))].into()), None] {
            Field::CycleSpacing.write(&mut settings, "5000", reported.as_ref()).unwrap();
            assert_eq!(settings.record.cycles, Some(Cycles::AtLeast(5000)));
        }
        let mut off = HistorySettings::default();
        for field in [Field::CycleSpacing, Field::TimestampSpacing, Field::TriggerAt, Field::TriggerBytes, Field::KeepAfter] {
            field.write(&mut off, "7", None).unwrap();
        }
        assert_eq!(off, HistorySettings::default());
    }

    #[gpui::test]
    fn switching_on_one_core_leaves_the_form_of_the_others_in_front(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let role = setup.session.cores[0].role.clone();
            workspace.live.setup = Some(setup);
            let (form, history) = (PanelKind::HardwareTrace.primary(), PanelKind::EtmHistory.primary());
            workspace.layout = va_gpui_kit::layout::Layout::empty();
            let tile = workspace.layout.new_tile(vec![form, history]);
            workspace.layout.root = Some(tile);
            let settings = HistorySettings { enabled: true, ..Default::default() };
            workspace.apply_history_settings(&role, settings.clone(), cx);
            assert!(workspace.layout.is_active(form) && workspace.layout.is_open(history));
            // From anywhere else the history comes to the front.
            workspace.layout.open(history, true);
            workspace.remember_history_settings(&role, HistorySettings::default());
            workspace.apply_history_settings(&role, settings, cx);
            assert!(workspace.layout.is_active(history));
        });
    }
    #[gpui::test]
    fn a_choice_is_used_at_once_and_text_with_the_apply_of_its_card(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        cx.update(gpui_component::init);
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        let role = entity.update(cx, |workspace, _| {
            let setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let role = setup.session.cores[0].role.clone();
            workspace.live.setup = Some(setup);
            role
        });
        let window = cx.add_empty_window();
        let write = |window: &mut gpui::VisualTestContext, field: Field, text: &'static str| window.update(|window, cx| {
            entity.update(cx, |workspace, cx| {
                workspace.history_inputs(window, cx);
                let input = workspace.live.trace_ui.history.setup.inputs[&role][&field].clone();
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            });
        });
        write(window, Field::StartAt, "main");
        write(window, Field::CoreClock, "4000");
        entity.update(window, |workspace, cx| {
            workspace.edit_history(&role, |settings| settings.record.return_stack = true, cx);
            let settings = workspace.history_settings(&role);
            assert!(settings.record.return_stack);
            assert!(settings.record.start_at.is_empty() && settings.cpu_hz == 0, "Nobody has applied the text");
            workspace.apply_history_fields(&role, Field::OnlyIn, cx);
            let settings = workspace.history_settings(&role);
            assert_eq!((settings.record.start_at.as_slice(), settings.cpu_hz), (["main".to_owned()].as_slice(), 0), "One card is not the others");
            workspace.edit_history(&role, |settings| settings.record.trigger = Some(Trigger { on: Access::Writes, at: String::new(), bytes: None, keep_after: None }), cx);
        });
        write(window, Field::TriggerAt, "count");
        write(window, Field::TriggerBytes, "two");
        entity.update(window, |workspace, cx| {
            workspace.apply_history_fields(&role, Field::TriggerAt, cx);
            assert_eq!(workspace.history_settings(&role).record.trigger.unwrap().at, "", "A card is used as a whole or not at all");
            assert_eq!(workspace.live.trace_ui.history.setup.refused.iter().map(|(_, field)| *field).collect::<Vec<_>>(), [Field::TriggerBytes]);
            assert!(workspace.live.snapshot.error.is_none(), "The reason stands at the field");
            // An instruction has no size, so its field goes away and must not hold back the others.
            workspace.edit_history(&role, |settings| settings.record.trigger.as_mut().unwrap().on = Access::Executes, cx);
            workspace.apply_history_fields(&role, Field::KeepAfter, cx);
            assert_eq!(workspace.history_settings(&role).record.trigger.unwrap().at, "count");
            // Off and on again: the place is still in its field.
            workspace.edit_history(&role, |settings| settings.record.trigger = None, cx);
            workspace.edit_history(&role, |settings| settings.record.trigger = Some(Trigger { on: Access::Reads, at: String::new(), bytes: None, keep_after: None }), cx);
            assert_eq!(workspace.history_settings(&role).record.trigger.unwrap().at, "count");
        });
    }
    #[gpui::test]
    fn a_core_without_a_clock_of_its_own_uses_the_one_of_its_swo(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let left = setup.session.cores[0].role.clone();
            let right = CoreRole("right".into());
            let mut twin = setup.session.cores[0].clone();
            twin.role = right.clone();
            setup.session.cores.push(twin);
            workspace.live.setup = Some(setup);
            let clocks = bkpt_debug_runtime::TraceSettings { cpu_hz: 170_000_000, ..Default::default() };
            workspace.trace_preferences.0.entry(workspace.watch_workspace()).or_default().insert(right.clone(), clocks);
            assert_eq!(workspace.history_request(&left).cpu_hz, 0, "The clock of another core says nothing about this one");
            assert_eq!(workspace.history_request(&right).cpu_hz, 170_000_000);
            assert_eq!(workspace.history_settings(&right).cpu_hz, 0, "It is only used, not saved as a choice");
            workspace.remember_history_settings(&right, HistorySettings { cpu_hz: 80_000_000, ..Default::default() });
            assert_eq!(workspace.history_request(&right).cpu_hz, 80_000_000);
        });
    }

    #[test]
    fn nothing_chosen_is_every_instruction_and_a_trigger_without_a_place_does_not_count() {
        assert!(summary(&HistorySettings::default()).is_empty());
        let mut settings = full();
        assert!(summary(&settings).iter().any(|text| text == "trigger when the core writes count"));
        assert_eq!(ready(settings.clone()), settings);
        settings.sink = Sink::Etf;
        let sent = ready(settings.clone());
        assert!(sent.start_symbol.is_empty() && sent.end_symbol.is_empty(), "The fields of the buffer are hidden now");
        settings.record.trigger.as_mut().unwrap().on = Access::Executes;
        assert_eq!(ready(settings.clone()).record.trigger.unwrap().bytes, None, "Only data has a size, and its field is hidden now");
        settings.record.trigger.as_mut().unwrap().at = " ".into();
        assert!(!summary(&settings).iter().any(|text| text.contains("trigger")));
        assert!(ready(settings).record.trigger.is_none());
    }

    #[test]
    fn every_core_has_its_own_choices_and_the_first_one_starts_with_the_older_ones() {
        let (left, right) = (CoreRole("left".into()), CoreRole("right".into()));
        let older = HistorySettings { enabled: true, cpu_hz: 64_000_000, ..Default::default() };
        let mut saved = HistoryPreferences { workspaces: [("demo".to_owned(), older.clone())].into(), ..Default::default() };
        assert_eq!(saved.of("demo", &left, true), older);
        assert_eq!(saved.of("demo", &right, false), HistorySettings::default());
        // A change of the other core leaves the older choices with the core that had them, in any order.
        let mut reordered = saved.clone();
        reordered.remember("demo".into(), &right, Some(left.clone()), full());
        for is_first in [false, true] {
            assert_eq!(reordered.of("demo", &left, is_first), older);
            assert_eq!(reordered.of("demo", &right, is_first), full());
        }
        let mut off = saved.clone();
        off.remember("demo".into(), &left, Some(left.clone()), HistorySettings { enabled: false, ..older.clone() });
        assert_eq!(off.of("demo", &right, true), HistorySettings::default(), "Nobody has enabled this one");
        saved.cores.entry("demo".into()).or_default().insert(right.clone(), full());
        assert_eq!(saved.of("demo", &right, false), full());
        // A new order of the cores does not hand the choices of one to the other.
        assert_eq!(saved.of("demo", &right, true), full());
        assert_eq!(saved.of("other", &left, true), HistorySettings::default());
    }

    #[test]
    fn a_missing_setting_keeps_the_cause_that_toolkit_gives() {
        let support = |state, cause: Option<&str>| SettingSupport {
            state, cause: cause.map(Into::into), reason: Some("this ETM counts no cycles".into()), least: None, most: None,
        };
        assert_eq!(refusal(&support(TargetSupport::Supported, None)), None);
        assert_eq!(refusal(&support(TargetSupport::Unsupported, Some("hardware"))).unwrap(), "Not in this hardware: this ETM counts no cycles");
        assert_eq!(refusal(&support(TargetSupport::Unsupported, Some("not_implemented"))).unwrap(), "Not implemented yet: this ETM counts no cycles");
        assert_eq!(refusal(&support(TargetSupport::Unknown, None)).unwrap(), "Not known: this ETM counts no cycles");
    }
}
