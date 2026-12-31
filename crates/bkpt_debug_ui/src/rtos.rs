// SPDX-License-Identifier: GPL-3.0-or-later
//! RTOS controls in Watch, the kernel's tasks in Call Stack at a halt, one
//! task's saved call stack as a read-only context, and the running task as a
//! Traces lane. Kernel knowledge stays in Toolkit; this view asks and shows.
//! Inventories refresh at halts; enabled activity shares the live-watch sampler.
use crate::trace_charts::{EnumNames, Ns};
use crate::{stack_preferences::StackPreference, workspace::{button, checkbox}, DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::{config::CoreRole, Connection, PanelId, RunState};
use bkpt_debug_runtime::{Command, RtosCommand, RtosHalt, RtosInventory, RtosTask, ScalarType, SymbolWatch, WatchHistoryLimit, WatchSource};
use gpui::{prelude::*, *};
use gpui_component::scroll::{Scrollbar, ScrollbarShow};
use gpui_component::tooltip::Tooltip;
use gpui_component::{button::{Button, ButtonVariants}, menu::{DropdownMenu, PopupMenu, PopupMenuItem}, Disableable, IconName, Sizable};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use va_gpui_kit::theme::{alpha, sp, Palette, MONO_FONT, R_SM};

/// Task row height in unscaled pixels and how many rows show before scrolling.
const ROW_H: f32 = 22.;
const VISIBLE_ROWS: usize = 7;

fn change_watch(owner: &WeakEntity<DebugWorkspace>, cx: &mut App,
    change: impl FnOnce(&mut DebugWorkspace, &mut Context<DebugWorkspace>)) {
    if let Err(error) = owner.update(cx, change) {
        log::debug!("Watch settings view closed: {error}");
    }
}

fn choices<T: Copy + Eq + 'static>(mut menu: PopupMenu, owner: &WeakEntity<DebugWorkspace>, current: T, values: &[T],
    busy: bool, text: impl Fn(T) -> String, apply: impl Fn(&mut DebugWorkspace, T, &mut Context<DebugWorkspace>) + Copy + 'static) -> PopupMenu {
    for &value in values {
        let owner = owner.clone();
        menu = menu.item(PopupMenuItem::new(text(value)).checked(value == current).disabled(busy)
            .on_click(move |_, _, cx| change_watch(&owner, cx, |this, cx| apply(this, value, cx))));
    }
    menu
}

#[derive(Default)]
pub(crate) struct RtosUi {
    pub activity: BTreeMap<CoreRole, Vec<SymbolWatch>>,
    /// A dismissal belongs to this attachment and image set. Toggling Activity restores all slots.
    pub dismissed_slots: BTreeMap<CoreRole, Vec<bkpt_debug_runtime::RtosActivityBinding>>,
    /// Reuse validated inventory bindings between halts and changes to the watch budget.
    activity_generation: BTreeMap<CoreRole, (u64, usize)>,
    pub activity_retried: BTreeSet<CoreRole>,
    /// The session the maps below describe; a new session starts them over.
    pub session: Option<String>,
    /// The halt (with stack usage) each core's inventory was asked for.
    pub requested: BTreeMap<CoreRole, (RtosHalt, bool)>,
    /// Runtime revision of the refusal a request was asked again after.
    pub retried: BTreeMap<CoreRole, u64>,
    /// The saved task context the core's Call Stack lanes are pinned to.
    pub pinned: BTreeMap<CoreRole, String>,
    /// The task whose context was asked for and the ticket of that ask; the
    /// runtime answers the ticket, and the answer pins the lanes or is dropped.
    pub opening: BTreeMap<CoreRole, (String, u64)>,
    pub open_ticket: u64,
    /// Inventory generation whose task names were handed to the lane last.
    pub named: BTreeMap<CoreRole, u64>,
    /// Current-task pointer names by generation: each inventory names the
    /// samples taken after its halt; the samples before it keep the names of the
    /// previous inventory, which learns the tasks created since.
    pub names: BTreeMap<CoreRole, Rc<EnumNames>>,
    /// Cores where an address changed hands between two halts.
    pub renamed: BTreeSet<CoreRole>,
    /// Recreating a removed lane allocates a new chart ID and needs its default again.
    pub styled: BTreeMap<String, u64>,
    /// A lane just changed context: when its frames arrive, the Code view goes
    /// to their first frame (the saved task's, or the live core's again).
    pub navigate: BTreeMap<CoreRole, Option<String>>,
    /// Row text formatted once per inventory generation, not per frame.
    pub rows: BTreeMap<CoreRole, (u64, Rc<Vec<TaskRow>>)>,
    /// Where each core's task list is scrolled to, kept across frames.
    pub scroll: BTreeMap<CoreRole, UniformListScrollHandle>,
}

/// One task row's text, formatted when the inventory arrives.
pub(crate) struct TaskRow {
    address: String,
    current: bool,
    inspectable: bool,
    name: SharedString,
    detail: SharedString,
    priority: SharedString,
    stack: SharedString,
    stack_percent: Option<u32>,
    tip: SharedString,
}
impl TaskRow {
    fn new(task: &RtosTask) -> Self {
        let detail = task.detail.clone().unwrap_or_else(|| task.state.clone());
        let stack = match &task.stack {
            Some(stack) => match (stack.used, stack.size) {
                (Some(used), Some(size)) => format!("{used}/{size} B"),
                (None, Some(size)) => format!("{size} B"),
                _ => "? B".into(),
            },
            None => String::new(),
        };
        let mut tip = format!("{} · {} · {}", task.name, task.address, detail);
        if let Some(priority) = task.priority {
            tip.push_str(&format!("\nPriority: {priority}"));
        }
        if let Some(wait) = &task.wait {
            tip.push_str(&format!("\nwaiting on {} {}", wait.kind, wait.name.clone().unwrap_or_else(|| wait.address.clone())));
        }
        if let Some(stack) = &task.stack {
            tip.push_str(&format!("\nstack {} · pointer {}", stack.base, stack.pointer.clone().unwrap_or_else(|| "unknown".into())));
            match (stack.used, stack.size) {
                (Some(used), Some(size)) => tip.push_str(&format!("\nPeak stack usage: {used}/{size} bytes · high-water mark, refreshed at a halt")),
                _ => tip.push_str("\nPeak stack usage: unavailable"),
            }
        }
        for warning in &task.warnings {
            tip.push('\n');
            tip.push_str(warning);
        }
        tip.push_str(if task.slot_watch.is_some() { "\nProbe-sampled task slot" } else if task.current { "\nThe running task: the live core shows its call stack" } else { "\nClick to inspect its saved call stack and variables" });
        Self {
            address: task.address.clone(),
            current: task.current,
            inspectable: task.slot_watch.is_none(),
            name: task.name.clone().into(),
            detail: detail.into(),
            priority: task.priority.map_or(String::new(), |prio| format!("p{prio}")).into(),
            stack: stack.into(),
            stack_percent: task.stack.as_ref().and_then(|stack| stack.usage_percent),
            tip: tip.into(),
        }
    }
}

fn kernel_label(inventory: &RtosInventory) -> String {
    inventory.result.version.clone().unwrap_or_else(|| match inventory.result.kernel.as_str() {
        "freertos" => "FreeRTOS".into(),
        "threadx" => "ThreadX".into(),
        "embassy" => "Embassy".into(),
        "zephyr" => "Zephyr".into(),
        other => other.into(),
    })
}

/// The halt a core is at, as the runtime identifies it.
fn halt_of(connection: &Connection, role: &CoreRole) -> Option<RtosHalt> {
    let core = connection.cores().get(role)?;
    Some(RtosHalt {
        session_id: connection.session_id().to_owned(),
        incarnation: connection.incarnation(),
        stop_id: core.stop_id,
        source_revision: core.source_revision,
    })
}

impl DebugWorkspace {
    fn lane_role(&self, panel: PanelId) -> Option<CoreRole> {
        self.live.inputs.get(&panel).map(|i| i.selection.core_role.clone())
    }
    fn core_halted(&self, role: &CoreRole) -> bool {
        self.live.snapshot.connection.as_ref().is_some_and(|c| {
            c.synchronized() && c.cores().get(role).is_some_and(|core| core.state == RunState::Halted)
        }) && !self.live.snapshot.needs_refresh
            && self.live.snapshot.busy.is_none()
            && !self
            .live
            .snapshot
            .controls
            .cores
            .get(role)
            .is_some_and(|c| c.pending.is_some() || c.needs_refresh)
    }
    pub(crate) fn update_stack_preference(&mut self, parent: PanelId, change: impl FnOnce(&mut StackPreference), cx: &mut Context<Self>) {
        if self.recordings.active() {
            if let Some(role) = self.lane_role(parent) {
                let mut preference = self.stack_preference(parent);
                change(&mut preference);
                self.recordings.preferences.insert(role, preference);
            }
            cx.notify();
            return;
        }
        let Some(scope) = self.stack_scope(parent) else { return };
        let mut preference = self.stack_preference(parent);
        change(&mut preference);
        self.stack_preferences.0.insert(scope, preference);
        self.save_layout();
        self.sync_rtos(cx);
        cx.notify();
    }
    /// The saved task a core's Call Stack lanes are pinned to, while its halt lasts.
    pub(crate) fn pinned_saved_context(&self, role: &CoreRole) -> Option<String> {
        let id = self.live.rtos.pinned.get(role)?;
        let saved = self.live.snapshot.rtos.get(role)
            .and_then(|state| state.saved_at(self.live.snapshot.connection.as_ref(), role))
            .is_some_and(|saved| &saved.context_id == id);
        let generic = self.live.snapshot.agent_contexts.get(id).is_some_and(|saved|
            &saved.role == role && saved.halt.current(self.live.snapshot.connection.as_ref(), role));
        (saved || generic).then(|| id.clone())
    }
    /// Ask the runtime for the inventory at the core's current halt.
    fn request_tasks(&mut self, role: CoreRole, stack_usage: bool, cx: &mut Context<Self>) {
        let Some(connection) = self.live.snapshot.connection.as_ref() else { return };
        let Some(halt) = halt_of(connection, &role) else { return };
        self.live.rtos.requested.insert(role.clone(), (halt, stack_usage));
        self.command(Command::Rtos(RtosCommand::Tasks { role, stack_usage }), cx);
    }

    /// Ask for what the preferences want and what the halt does not have yet;
    /// pin or release the lanes; hand task names to the activity lane.
    pub(crate) fn sync_rtos(&mut self, cx: &mut Context<Self>) {
        if self.recordings.active() { return; }
        let Some(connection) = self.live.snapshot.connection.clone() else {
            return;
        };
        if !connection.synchronized() {
            return;
        }
        if self.live.rtos.session.as_deref() != Some(connection.session_id()) {
            // Everything below describes one session's halts and inventories.
            self.live.rtos = RtosUi { session: Some(connection.session_id().to_owned()), ..Default::default() };
        }
        let roles: Vec<_> = connection.cores().keys().cloned().collect();
        for role in roles {
            let preference = self.core_stack_preference(&role);
            let halted = self.core_halted(&role);
            let Some(halt) = halt_of(&connection, &role) else { continue };
            self.live.rtos.scroll.entry(role.clone()).or_default();
            if (preference.rtos || preference.activity) && halted {
                let key = (halt, preference.stack_usage);
                let state = self.live.snapshot.rtos.get(&role);
                let have = state
                    .and_then(|s| s.inventory_at(Some(&connection), &role))
                    .is_some_and(|i| i.stack_usage || !preference.stack_usage);
                let busy = state.is_some_and(|s| s.busy.is_some());
                // A refusal because another action was settling is asked again once
                // that action settled (the halt gate above), once per such refusal.
                let retry = state
                    .filter(|s| s.retryable && s.busy.is_none())
                    .map(|s| s.revision)
                    .filter(|revision| self.live.rtos.retried.get(&role) != Some(revision));
                if let Some(revision) = retry {
                    self.live.rtos.retried.insert(role.clone(), revision);
                    self.live.rtos.requested.remove(&role);
                }
                if !have && !busy && self.live.rtos.requested.get(&role) != Some(&key) {
                    self.request_tasks(role.clone(), preference.stack_usage, cx);
                }
            }
            self.sync_rtos_activity(&role, preference.activity, cx);
            self.name_activity_lane(&role, cx);
        }
        let lanes: Vec<_> = self.presentations.views.get(&PanelKind::CallStack)
            .into_iter().flat_map(|v| v.slots.clone()).collect();
        for (role, lane) in lanes {
            let preference = self.core_stack_preference(&role);
            let halted = self.core_halted(&role);
            // The runtime answered the click's ticket: pin the lanes to the context, or forget the ask.
            let answered = self.live.rtos.opening.get(&role).and_then(|(_, ticket)| {
                self.live
                    .snapshot
                    .rtos
                    .get(&role)
                    .and_then(|s| s.open_outcome.as_ref())
                    .filter(|outcome| outcome.ticket == *ticket)
                    .map(|outcome| outcome.context_id.clone())
            });
            if let Some(context_id) = answered {
                self.live.rtos.opening.remove(&role);
                let arrived = context_id.filter(|id| {
                    self.live
                        .snapshot
                        .rtos
                        .get(&role)
                        .and_then(|s| s.saved_at(Some(&connection), &role))
                        .is_some_and(|saved| &saved.context_id == id)
                });
                if let Some(id) = arrived {
                    self.live.rtos.pinned.insert(role.clone(), id);
                }
            }
            if !preference.rtos && !self.live.follow_agent {
                self.live.rtos.pinned.remove(&role);
                self.live.rtos.opening.remove(&role);
            }
            let wanted = self.pinned_saved_context(&role);
            let changed = self
                .live
                .inputs
                .get(&lane.id)
                .is_some_and(|input| input.selection.saved_context != wanted);
            if changed {
                if let Some(input) = self.live.inputs.get_mut(&lane.id) {
                    input.selection.saved_context = wanted.clone();
                    input.selection.frame = 0;
                }
                self.live.intents.hide(lane.id);
                self.live.snapshot.panels.remove(&lane.id);
                self.code_sources.selected_frames.remove(&role);
                self.live.rtos.navigate.insert(role.clone(), wanted.clone());
                if halted {
                    self.refresh(lane, cx);
                }
                let followers = self.sync_frame_followers();
                self.refresh_frame_followers(followers, cx);
            }
            // The frames of the new context arrived: show where it stopped.
            if let Some(pending) = self.live.rtos.navigate.get(&role).cloned() {
                let first = match self.live.snapshot.panels.get(&lane.id).map(|p| p.status()) {
                    Some(bkpt_debug_model::PanelStatus::Ready { context, data: bkpt_debug_model::InspectionData::Stack(frames) })
                        if context.selection.saved_context == pending => frames.first().cloned(),
                    _ => None,
                };
                if let Some(frame) = first {
                    self.live.rtos.navigate.remove(&role);
                    self.select_stack_frame(role.clone(), frame, cx);
                }
            }
        }
    }

    /// Task names for the activity lane, merged in only when an inventory arrived.
    pub(crate) fn name_activity_lane(&mut self, role: &CoreRole, _cx: &mut Context<Self>) {
        let Some(state) = self.live.snapshot.rtos.get(role) else { return };
        let Some(inventory) = state.inventory.as_ref() else { return };
        let Some(watches) = self.live.snapshot.live_watches.get(role) else { return };
        let mut charts = self.live.trace_ui.charts.borrow_mut();
        for row in &watches.rows {
            let intent = &row.intent;
            let Some(binding) = intent.rtos.as_ref().filter(|b| b.current(self.live.snapshot.connection.as_ref(), role)) else { continue };
            let key = serde_json::to_string(&(role, &intent.image, &intent.elf, &intent.name, intent.scalar)).unwrap();
            let Some(signal) = charts.signals.values().find(|s| s.key == key) else { continue };
            let id = signal.id;
            let chart_clock = signal.clock.clone();
            let frozen = charts.is_held(&chart_clock);
            let style = charts.styles.entry(id).or_default();
            if self.live.rtos.styled.insert(key.clone(), id) != Some(id) {
                style.kind = crate::trace_chart_types::ChartType::Rtos;
            }
            if let Some(slot) = &binding.slot {
                if style.names.as_deref().and_then(|n| n.slot.as_ref()) != Some(slot) {
                    style.names = Some(Rc::new(EnumNames::slot(slot)));
                }
                continue;
            }
            let clock = if frozen { crate::trace_charts::acquisition_clock(role, watches, row) }
                else { chart_clock };
            let clock_changed = !self.live.rtos.names.get(role).is_some_and(|names| names.clock_matches(&clock));
            if self.live.rtos.named.get(role) != Some(&inventory.generation) || clock_changed {
                // A halt can rename a task while the user is examining older samples.
                // Date that inventory against acquisition, independent of the held viewport.
                let ns = |point: &bkpt_debug_runtime::TracePoint| point.time_us.saturating_mul(1000).min(Ns::MAX as u64) as Ns;
                let last_sample = row.series.last().map_or(0, ns);
                let oldest_sample = row.series.points().next().map_or(0, ns);
                let new: HashMap<i64, String> = inventory.pointer_names().into_iter().map(|(a, n)| (a as i64, n)).collect();
                let table = self.live.rtos.names.entry(role.clone()).or_default();
                if clock_changed { self.live.rtos.renamed.remove(role); }
                if Rc::make_mut(table).observe_tasks(&clock, last_sample, oldest_sample, new) {
                    self.live.rtos.renamed.insert(role.clone());
                }
                self.live.rtos.named.insert(role.clone(), inventory.generation);
            }
            if !frozen {
                style.names = self.live.rtos.names.get(role).cloned();
            }
        }
    }

    fn activity_watches(&self, role: &CoreRole, inventory: &RtosInventory) -> Vec<SymbolWatch> {
        let bindings = inventory.activity_bindings(self.live.snapshot.connection.as_ref(), role);
        if bindings.is_empty() { return vec![]; }
        let Some(setup) = self.live.setup.as_ref() else { return vec![] };
        let Ok(config) = setup.effective_config() else { return vec![] };
        let Some(core) = config.core(role) else { return vec![] };
        let preference = self.core_stack_preference(role);
        bindings.into_iter().filter_map(|binding| {
            let image_id = binding.slot.as_ref().map_or(core.primary_image.0.as_str(), |s| s.image_id.as_str());
            let image = core.images.iter().find(|i| i.id.0 == image_id)?;
            Some(SymbolWatch {
                image: image.id.0.clone(),
                name: binding.slot.as_ref().map_or("RTOS activity", |s| s.name.as_str()).into(),
                rtos: Some(binding), peripheral: None, elf: setup.path(&image.elf),
                scalar: Some(ScalarType::U32), interval_ms: preference.activity_interval_ms,
                event_interval_ms: preference.delivery_interval_ms,
                enabled: true, source: WatchSource::Poll, graph: true,
            })
        }).collect()
    }

    fn available_activity_entries(&self, role: &CoreRole) -> usize {
        let ordinary = self.symbol_preferences.0.get(&self.watch_workspace())
            .and_then(|p| p.get(role)).map_or(0, Vec::len);
        16usize.saturating_sub(ordinary)
    }

    fn sync_rtos_activity(&mut self, role: &CoreRole, enabled: bool, cx: &mut Context<Self>) {
        // An accepted agent acquisition is live session state, not saved intent.
        // Defer automatic sampling until it stops; never persist its rows here.
        if self.active_agent_symbol_watches(role).is_some() { return; }
        if self.live.snapshot.busy.is_some() || self.live.snapshot.needs_refresh
            || self.live.snapshot.live_watches.get(role).is_some_and(|w| w.pending) {
            return;
        }
        let previous = self.live.rtos.activity.get(role).map(Vec::as_slice).unwrap_or_default();
        let inventory = self.live.snapshot.rtos.get(role).and_then(|s| s.inventory.as_ref()).filter(|_| enabled);
        if inventory.is_none() && previous.is_empty() { return; }
        let budget = self.available_activity_entries(role);
        let signature = inventory.map(|i| (i.generation, budget));
        let refused = self.live.snapshot.live_watches.get(role).is_some_and(|w|
            !w.cleanup_uncertain && w.request_error.as_deref() == Some("Wait for this core's live-watch update"));
        if !refused && signature.is_some() && signature.as_ref() == self.live.rtos.activity_generation.get(role)
            && previous.first().and_then(|p| p.rtos.as_ref()).is_some_and(|b| b.current(self.live.snapshot.connection.as_ref(), role)) {
            return;
        }
        let mut wanted = inventory.filter(|_| budget > 0).map(|i| self.activity_watches(role, i)).unwrap_or_default();
        if let Some(dismissed) = self.live.rtos.dismissed_slots.get_mut(role) {
            dismissed.retain(|b| b.current(self.live.snapshot.connection.as_ref(), role));
            wanted.retain(|w| w.rtos.as_ref().is_none_or(|b| !dismissed.contains(b)));
        }
        wanted.truncate(budget);
        if let Some(signature) = signature { self.live.rtos.activity_generation.insert(role.clone(), signature); }
        else { self.live.rtos.activity_generation.remove(role); }
        for watch in &mut wanted {
            if let Some(old) = previous.iter().find(|p| p.rtos == watch.rtos) {
                watch.enabled = old.enabled;
                watch.graph = old.graph;
            }
        }
        if previous == wanted.as_slice() {
            // Another watch edit can win admission before its pending snapshot arrives.
            if !refused || !self.live.rtos.activity_retried.insert(role.clone()) { return; }
        } else {
            self.live.rtos.activity_retried.remove(role);
        }
        if wanted.is_empty() { self.live.rtos.activity.remove(role); }
        else { self.live.rtos.activity.insert(role.clone(), wanted); }
        self.live.rtos.named.remove(role);
        let watches = self.symbol_watch_intents(role);
        self.set_symbol_watches(role.clone(), watches, cx);
    }

    fn rtos_activity_status(&self, role: &CoreRole) -> String {
        if self.recordings.active() {
            let endpoint = self.live.snapshot.connection.as_ref().and_then(|connection| connection.cores().get(role)).map(|core| &core.endpoint);
            return if self.recordings.timeline.streams.series.iter().any(|series| series.core_id.as_ref() == endpoint && series.rtos) {
                "Recorded activity · live samples".into()
            } else { "Activity was not captured".into() };
        }
        if self.live.snapshot.connection.is_none() {
            return "Activity enabled · discovery starts when connected".into();
        }
        let watches = self.live.snapshot.live_watches.get(role);
        if let Some(error) = watches.and_then(|w| w.request_error.as_ref().or(w.error.as_ref())) {
            return format!("Activity: {error}");
        }
        if let Some(intents) = self.live.rtos.activity.get(role) {
            if !intents.iter().any(|i| i.enabled) { return "Activity paused · enable its watch in Traces to resume".into(); }
            if watches.is_some_and(|w| w.pending) { return "Starting activity sampling…".into(); }
            if watches.is_some_and(|w| w.rows.iter().any(|r| intents.contains(&r.intent)) && w.activity.is_some()) {
                // Names come from a halt-time task list; samples before one are unnamed.
                let rtos = self.live.snapshot.rtos.get(role);
                let listed = rtos.and_then(|state| state.inventory.as_ref())
                    .is_some_and(|inventory| !inventory.result.tasks.is_empty());
                // Samples are taken while the core runs; at a halt the watch waits.
                let sampling = if self.core_halted(role) { "Activity · resumes when the core runs" } else { "Activity · sampling live" };
                if intents.iter().any(|i| i.rtos.as_ref().is_some_and(|b| b.slot.is_some())) {
                    let slots = rtos.and_then(|s| s.inventory.as_ref()).map_or(0,
                        |i| i.result.tasks.iter().filter(|t| t.slot_watch.is_some()).count());
                    let enabled = intents.iter().filter(|i| i.enabled).count();
                    return format!("{sampling} · {enabled}/{slots} task slots");
                }
                return if listed {
                    format!("{sampling}; task names refresh automatically at halts")
                } else if let Some(error) = rtos.and_then(|state| state.error.as_ref()) {
                    format!("{sampling}; task names unavailable: {error}")
                } else {
                    format!("{sampling}; tasks show as Unknown until a halt lists them (pause outside the scheduler, after tasks start)")
                };
            }
            return "Activity waiting to start · check live watches in Traces".into();
        }
        if self.active_agent_symbol_watches(role).is_some() {
            return "Activity waiting for the active agent watch".into();
        }
        if self.available_activity_entries(role) == 0 {
            return "Activity waiting · all 16 watch entries are in use".into();
        }
        if self.core_halted(role) {
            "Discovering activity automatically…".into()
        } else {
            "Activity enabled · discovers tasks at the next halt, then samples on resume".into()
        }
    }

    pub(crate) fn rtos_toggle(&mut self, parent: PanelId, cx: &mut Context<Self>) {
        let on = !self.stack_preference(parent).rtos;
        if !on {
            if let Some(role) = self.lane_role(parent) {
                self.live.rtos.pinned.remove(&role);
                self.live.rtos.opening.remove(&role);
                self.live.rtos.requested.remove(&role);
            }
        }
        // The preference update synchronizes once; that sends the one request.
        self.update_stack_preference(parent, |p| p.rtos = on, cx);
    }
    /// Turning RTOS off also ends the activity sampling: its switch is no longer in sight.
    fn set_rtos(&mut self, parent: PanelId, on: bool, cx: &mut Context<Self>) {
        let preference = self.stack_preference(parent);
        if preference.rtos != on { self.rtos_toggle(parent, cx); }
        if !on && preference.activity { self.rtos_toggle_activity(parent, cx); }
    }
    /// Read the tasks again at this halt, whatever was read before.
    pub(crate) fn rtos_refresh(&mut self, parent: PanelId, cx: &mut Context<Self>) {
        let preference = self.stack_preference(parent);
        if let Some(role) = self.lane_role(parent) {
            if (preference.rtos || preference.activity) && self.core_halted(&role) {
                self.request_tasks(role, preference.stack_usage, cx);
            }
        }
        cx.notify();
    }
    pub(crate) fn rtos_toggle_stack_usage(&mut self, parent: PanelId, cx: &mut Context<Self>) {
        self.update_stack_preference(parent, |p| p.stack_usage = !p.stack_usage, cx);
    }
    pub(crate) fn rtos_open_task(&mut self, role: CoreRole, address: String, cx: &mut Context<Self>) {
        if self.recordings.active() {
            self.recorded_task_for_role(role, Some(address), cx);
            return;
        }
        // The task is the one the shown inventory lists at its halt; the open names that halt.
        let Some(inventory) = self
            .live
            .snapshot
            .rtos
            .get(&role)
            .and_then(|s| s.inventory_at(self.live.snapshot.connection.as_ref(), &role))
        else {
            return;
        };
        let halt = inventory.halt.clone();
        let task = inventory.task(&address);
        if task.is_some_and(|task| task.slot_watch.is_some()) { return; }
        if task.is_some_and(|task| task.current) {
            self.rtos_live_core(role, cx);
            return;
        }
        if self.live.rtos.pinned.get(&role).is_some_and(|_| {
            self.live.snapshot.rtos.get(&role)
                .and_then(|s| s.saved_at(self.live.snapshot.connection.as_ref(), &role))
                .is_some_and(|s| s.task.address == address)
        }) {
            return;
        }
        // One open at a time: the runtime answers each ticket, and a second click
        // before that answer would orphan the first.
        if self.live.rtos.opening.contains_key(&role) {
            return;
        }
        self.live.rtos.open_ticket += 1;
        let ticket = self.live.rtos.open_ticket;
        self.live.rtos.opening.insert(role.clone(), (address.clone(), ticket));
        self.command(Command::Rtos(RtosCommand::OpenTask { role, task: address, ticket, halt }), cx);
        cx.notify();
    }
    pub(crate) fn rtos_live_core(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        if self.recordings.active() { self.recorded_task_for_role(role, None, cx); return; }
        self.live.rtos.pinned.remove(&role);
        self.live.rtos.opening.remove(&role);
        self.sync_rtos(cx);
        cx.notify();
    }
    pub(crate) fn rtos_back_to_saved(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        if self.recordings.active() {
            let task = self.live.snapshot.rtos.get(&role).and_then(|state| state.saved.as_ref()).map(|saved| saved.task.address.clone());
            if task.is_some() { self.recorded_task_for_role(role, task, cx); }
            return;
        }
        let saved = self
            .live
            .snapshot
            .rtos
            .get(&role)
            .and_then(|s| s.saved_at(self.live.snapshot.connection.as_ref(), &role))
            .map(|s| s.context_id.clone());
        if let Some(id) = saved {
            self.live.rtos.pinned.insert(role, id);
            self.sync_rtos(cx);
            cx.notify();
        }
    }
    pub(crate) fn rtos_toggle_activity(&mut self, parent: PanelId, cx: &mut Context<Self>) {
        let on = !self.stack_preference(parent).activity;
        if let Some(role) = self.lane_role(parent) { self.live.rtos.dismissed_slots.remove(&role); }
        self.update_stack_preference(parent, |p| p.activity = on, cx);
        if on {
            self.reveal_panel(PanelKind::Traces, cx);
        }
    }

    /// The rows of the inventory a core shows, formatted once per generation.
    fn task_rows(&mut self, role: &CoreRole, generation: u64) -> Option<Rc<Vec<TaskRow>>> {
        if let Some((cached, rows)) = self.live.rtos.rows.get(role) {
            if *cached == generation {
                return Some(rows.clone());
            }
        }
        let inventory = self.live.snapshot.rtos.get(role)?.inventory.as_ref()?;
        if inventory.generation != generation {
            return None;
        }
        let rows = Rc::new(inventory.result.tasks.iter().map(TaskRow::new).collect::<Vec<_>>());
        self.live.rtos.rows.insert(role.clone(), (generation, rows.clone()));
        Some(rows)
    }

    /// One visible task row.
    #[allow(clippy::too_many_arguments)]
    fn task_row(row: &TaskRow, index: usize, count: usize, parent: PanelId, role: &CoreRole, shown: Option<&str>, opening: Option<&str>, busy: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let viewing = shown == Some(row.address.as_str());
        let pending = opening == Some(row.address.as_str());
        let role_for_click = role.clone();
        let address = row.address.clone();
        let tip = row.tip.clone();
        div()
            .id(SharedString::from(format!("rtos-task-{}-{index}", parent.0)))
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(sp(6.))
            .px(sp(6.))
            .h(sp(ROW_H))
            .text_size(sp(11.))
            .when(row.inspectable, |d| d.cursor_pointer().hover(|s| s.bg(p.surface_hover)))
            .when(viewing, |d| d.bg(p.surface_hover))
            .when(index + 1 < count, |d| d.border_b_1().border_color(p.border))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .when(row.inspectable, |d| d.on_click(cx.listener(move |this, _, _, cx| {
                if busy {
                    return;
                }
                this.rtos_open_task(role_for_click.clone(), address.clone(), cx)
            })))
            .child(div().w(sp(10.)).flex_shrink_0().text_color(p.text_dim).child(if row.current { "▶" } else if viewing { "◆" } else if pending { "…" } else { "" }))
            .child(div().flex_1().min_w(sp(64.)).text_ellipsis().overflow_hidden().font_family(MONO_FONT).child(row.name.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(sp(9.))
                    .text_color(p.text_dim)
                    .border_1()
                    .border_color(p.border)
                    .rounded(sp(2.))
                    .px(sp(4.))
                    .w(sp(68.))
                    .text_ellipsis()
                    .overflow_hidden()
                    .child(row.detail.clone()),
            )
            .when(row.inspectable, |d| d.child(div().w(sp(34.)).flex_shrink_0().text_right().text_color(p.text_dim).font_family(MONO_FONT).text_ellipsis().overflow_hidden().child(row.priority.clone()))
            .child(div().relative().w(sp(54.)).h(sp(16.)).flex_shrink_0().rounded(sp(2.)).overflow_hidden().bg(p.surface_2)
                .when_some(row.stack_percent, |bar, percent| bar.child(div().absolute().left_0().top_0().h_full().w(relative(percent.min(100) as f32 / 100.)).bg(alpha(p.accent, 0.35))))
                .child(div().relative().size_full().flex().items_center().justify_center().font_family(MONO_FONT).text_size(sp(10.)).text_color(p.text)
                    .child(row.stack_percent.map_or_else(|| "—".into(), |percent| format!("{percent}%")))))
            .child(div().w(sp(106.)).min_w_0().flex_shrink(1.).text_right().text_color(p.text_dim).font_family(MONO_FONT).text_ellipsis().overflow_hidden().child(row.stack.clone())))
            .into_any_element()
    }

    /// The settings of Watch for one core. They are in its toolbar, so that the view itself
    /// holds what is watched.
    pub(crate) fn watch_settings_menu(&self, parent: PanelId, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let preference = self.stack_preference(parent);
        let rtos = preference.rtos_enabled();
        let live = !self.recordings.active();
        let busy = self.watch_update_pending(parent);
        let owner = cx.weak_entity();
        Button::new(("watch-settings", parent.0)).debug_selector(move || format!("watch-settings-{}", parent.0)).ghost().xsmall().icon(IconName::Settings)
            .text_color(p.text_dim)
            .tooltip("Watch settings")
            .dropdown_menu(move |menu, window, cx| {
                let toggle = owner.clone();
                let menu = menu.item(PopupMenuItem::new("RTOS").checked(rtos)
                    .on_click(move |_, _, cx| change_watch(&toggle, cx, |this, cx| this.set_rtos(parent, !rtos, cx))));
                if !live { return menu; }
                let history = owner.clone();
                let delivery = owner.clone();
                let redraw = owner.clone();
                menu.separator()
                    .submenu("History per signal", window, cx, move |menu, _, _| choices(
                        menu.label("Samples kept. A lower limit drops older ones."), &history,
                        preference.watch_history, &WatchHistoryLimit::CHOICES, false,
                        |limit| format!("{} samples", limit.samples()),
                        move |this, limit, cx| this.set_watch_history(parent, limit, cx)))
                    .submenu("Sample delivery", window, cx, move |menu, _, _| choices(
                        menu.label("How often Toolkit sends new samples"), &delivery,
                        preference.delivery_interval_ms, &[0, 5, 10, 20, 50, 100, 250, 1000], busy,
                        |ms| if ms == 0 { "Immediate".into() } else { format!("{ms} ms") },
                        move |this, ms, cx| this.set_watch_timing(parent, "watch-delivery", ms, cx)))
                    .submenu("UI refresh", window, cx, move |menu, _, _| choices(
                        menu.label("How often the values are drawn"), &redraw,
                        preference.ui_interval_ms, &[0, 16, 33, 50, 100, 250, 1000], busy,
                        |ms| if ms == 0 { "Display frames".into() } else { format!("{ms} ms") },
                        move |this, ms, cx| this.set_watch_timing(parent, "watch-ui-refresh", ms, cx)))
            })
            .into_any_element()
    }

    fn watch_update_pending(&self, parent: PanelId) -> bool {
        self.lane_role(parent).is_some_and(|role| self.live.snapshot.live_watches.get(&role).is_some_and(|watch| watch.pending))
    }

    /// The RTOS settings and their state, while this core uses them.
    pub(crate) fn rtos_card(&self, parent: PanelId, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let role = self.lane_role(parent)?;
        let preference = self.stack_preference(parent);
        if !preference.rtos_enabled() { return None; }
        let open = preference.rtos_card_open();
        let error = self.live.snapshot.rtos.get(&role).and_then(|state| state.error.as_ref());
        let header = div().id(("rtos-card", parent.0))
            .debug_selector(move || format!("rtos-card-{}", parent.0))
            .flex().items_center().gap(sp(6.)).px(sp(7.)).py(sp(5.))
            .cursor_pointer().bg(p.surface).hover(|s| s.bg(p.surface_hover))
            .child(if open { "▾" } else { "▸" }).child("RTOS")
            .when(!open, |row| row.child(match error {
                Some(_) => div().text_size(sp(10.)).text_color(p.danger).child("Task inspection failed"),
                None => div().text_size(sp(10.)).text_color(p.text_dim)
                    .child(if preference.activity { self.rtos_activity_status(&role) } else { "Task inspection on".into() }),
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_rtos_card_open(parent, !open, cx);
            }));
        Some(div().flex().flex_col().flex_shrink_0().rounded(sp(R_SM)).border_1().border_color(p.border).mb(sp(8.))
            .child(header).when(open, |card| card.child(self.rtos_card_body(parent, &role, &preference, p, cx)))
            .into_any_element())
    }

    pub(crate) fn set_rtos_card_open(&mut self, parent: PanelId, open: bool, cx: &mut Context<Self>) {
        if self.recordings.active() {
            if let Some(role) = self.lane_role(parent) {
                let mut preference = self.stack_preference(parent);
                preference.rtos_card_open = Some(open);
                self.recordings.preferences.insert(role, preference);
            }
        } else if let Some(scope) = self.stack_scope(parent) {
            self.stack_preferences.0.entry(scope).or_default().rtos_card_open = Some(open);
            self.save_layout();
        }
        cx.notify();
    }

    pub(crate) fn set_watch_history(&mut self, parent: PanelId, limit: WatchHistoryLimit, cx: &mut Context<Self>) {
        if self.recordings.active() { return; }
        let Some(role) = self.lane_role(parent) else { return };
        let Some(scope) = self.core_stack_scope(&role) else { return };
        self.stack_preferences.0.entry(scope).or_default().watch_history = limit;
        self.save_layout();
        if self.live.snapshot.live_watches.contains_key(&role) ||
            self.live.snapshot.connection.as_ref().is_some_and(|connection| connection.cores().contains_key(&role)) {
            self.command(Command::SetWatchHistory { role, limit }, cx);
        }
        cx.notify();
    }

    fn rtos_card_body(&self, parent: PanelId, role: &CoreRole, preference: &StackPreference, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let toggle = checkbox(("rtos-toggle", parent.0), "RTOS tasks", preference.rtos, p)
            .tooltip(|window, cx| Tooltip::new("Read the kernel's tasks from memory at each halt. One engine read per halt; the kernel needs no hooks.").build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| this.rtos_toggle(parent, cx)));
        let slots = self.live.snapshot.rtos.get(role).and_then(|s| s.inventory.as_ref())
            .is_some_and(|i| i.result.tasks.iter().any(|t| t.slot_watch.is_some()));
        let activity_tip = if slots {
            "Sample each Embassy slot's spawned and run-queue flags in Traces. Brief transitions can occur between samples."
        } else {
            "Discover tasks at a halt, then sample task activity in Traces at the selected interval."
        };
        let mut header = div().flex().flex_wrap().items_center().gap(sp(6.)).px(sp(2.)).child(toggle);
        header = header.child(
            checkbox(("rtos-activity", parent.0), "Activity", preference.activity, p)
                .tooltip(move |window, cx| Tooltip::new(activity_tip).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| this.rtos_toggle_activity(parent, cx))),
        );
        let activity_status = preference.activity.then(|| div().id(("rtos-activity-status", parent.0))
            .text_size(sp(10.5)).text_color(p.text_dim).child(self.rtos_activity_status(role)));
        header = header
            .when(!slots, |d| d.child(checkbox(("rtos-stack-usage", parent.0), "Stack use", preference.stack_usage, p)
                .tooltip(|window, cx| Tooltip::new("Read stack high-water marks with the task inventory at each halt. Up to 64 KiB per task.").build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| this.rtos_toggle_stack_usage(parent, cx)))))
            .child(button(("rtos-refresh", parent.0), "Refresh tasks", p)
                .on_click(cx.listener(move |this, _, _, cx| this.rtos_refresh(parent, cx))));
        let error = self.live.snapshot.rtos.get(role).and_then(|s| s.error.clone());
        div().flex().flex_col().gap(sp(4.)).p(sp(6.)).child(header).children(activity_status)
            .when(!self.recordings.active(), |body| body.child(self.rtos_sampling_menu(parent, preference.activity_interval_ms, p, cx)))
            .when_some(error, |d, e| d.child(div().text_size(sp(10.5)).text_color(p.danger).child(e)))
            .into_any_element()
    }

    fn rtos_sampling_menu(&self, parent: PanelId, current: u64, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let text = |ms| format!("{ms} ms ({} Hz)", 1000. / ms as f64);
        let owner = cx.weak_entity();
        div().flex().items_center().justify_between().gap(sp(6.))
            .child(div().id(("rtos-sampling-help", parent.0)).text_color(p.text_dim).child("RTOS sampling")
                .tooltip(|window, cx| Tooltip::new("Time between probe reads. Faster sampling increases probe traffic.").build(window, cx)))
            .child(Button::new(("rtos-sampling", parent.0)).small().ghost()
                .label(text(current)).dropdown_caret(true).disabled(self.watch_update_pending(parent))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| choices(
                    menu, &owner, current, &[1, 2, 4, 10, 20, 50, 100, 250, 1000], false, text,
                    move |this, ms, cx| this.set_watch_timing(parent, "rtos-sampling", ms, cx))))
            .into_any_element()
    }

    fn set_watch_timing(&mut self, parent: PanelId, id: &str, ms: u64, cx: &mut Context<Self>) {
        let Some(role) = self.lane_role(parent) else { return };
        if self.active_agent_symbol_watches(&role).is_some() && id != "watch-ui-refresh" {
            self.live.snapshot.record_error("Stop the current agent watch before changing acquisition timing".into());
            cx.notify();
            return;
        }
        if self.live.snapshot.live_watches.get(&role).is_some_and(|w| w.pending) { return; }
        let Some(scope) = self.core_stack_scope(&role) else { return };
        let preference = self.stack_preferences.0.entry(scope).or_default();
        match id {
            "rtos-sampling" if (1..=60000).contains(&ms) => preference.activity_interval_ms = ms,
            "watch-delivery" if ms <= 1000 => preference.delivery_interval_ms = ms,
            "watch-ui-refresh" if ms <= 1000 => preference.ui_interval_ms = ms,
            _ => return,
        }
        self.save_layout();
        if id != "watch-ui-refresh" {
            for activity in self.live.rtos.activity.get_mut(&role).into_iter().flatten() {
                if id == "rtos-sampling" { activity.interval_ms = ms; }
                else { activity.event_interval_ms = ms; }
            }
            let watches = self.symbol_watch_intents(&role);
            self.set_symbol_watches(role, watches, cx);
        }
        cx.notify();
    }

    pub(crate) fn live_ui_interval(&self) -> std::time::Duration {
        let ms = self.live.snapshot.live_watches.iter()
            .filter(|(_, w)| w.rows.iter().any(|r| r.intent.enabled))
            .map(|(role, _)| self.core_stack_scope(role).and_then(|scope| self.stack_preferences.0.get(&scope))
                .map_or(0, |p| p.ui_interval_ms)).min().unwrap_or(0);
        std::time::Duration::from_millis(ms)
    }

    pub(crate) fn rtos_strip(&self, panel: PanelInstance, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(role) = self.lane_role(panel.id) else { return div().into_any_element() };
        let preference = self.stack_preference(panel.id);
        let parent = panel.id;
        if !preference.rtos { return div().into_any_element(); }
        let connection = self.live.snapshot.connection.as_ref();
        let state = self.live.snapshot.rtos.get(&role);
        let inventory = state.and_then(|s| s.inventory_at(connection, &role));
        let saved = state.and_then(|s| s.saved_at(connection, &role));
        let halted = self.core_halted(&role);
        let mut notes = inventory.map(|i| i.result.notes.join("\n")).unwrap_or_default();
        let status: String = if let Some(busy) = state.and_then(|s| s.busy.clone()) {
            format!("{busy}…")
        } else if let Some(inventory) = inventory {
            let r = &inventory.result;
            let slots = r.tasks.iter().any(|t| t.slot_watch.is_some());
            let unit = if slots { "task slots" } else { "tasks" };
            let mut text = format!("{} · {} {unit} · {} ms", kernel_label(inventory), r.tasks.len(), r.elapsed_ms);
            if !slots && !r.scheduler_running {
                text.push_str(" · scheduler not started");
            } else if r.scheduler_suspended {
                text.push_str(" · scheduler suspended");
            }
            if preference.activity && self.live.rtos.renamed.contains(&role) {
                text.push_str(" · task names changed");
                if !notes.is_empty() {
                    notes.push('\n');
                }
                notes.push_str("A task address changed hands between two halts: samples from that interval carry both names");
            }
            text
        } else if let Some(error) = state.and_then(|s| s.error.clone()) {
            error
        } else if self.recordings.active() {
            "Task inventory was not captured at this time".into()
        } else if halted {
            "Reading tasks at this halt".into()
        } else {
            "Tasks are read at a halt".into()
        };
        let status_line = div()
            .id(("rtos-status", parent.0))
            .min_w_0()
            .text_ellipsis()
            .overflow_hidden()
            .px(sp(2.))
            .text_size(sp(10.5))
            .text_color(if state.is_some_and(|s| s.error.is_some() && s.busy.is_none()) && inventory.is_none() { p.danger } else { p.text_dim })
            .when(!notes.is_empty(), |d| d.tooltip(move |window, cx| Tooltip::new(notes.clone()).build(window, cx)))
            .child(status);
        let mut strip = div().flex().flex_col().gap(sp(3.)).pb(sp(4.)).child(status_line);
        let Some(inventory) = inventory else {
            return strip.into_any_element();
        };
        let count = inventory.result.tasks.len();
        let frame = |d: Div| d.border_1().border_color(p.border).rounded(sp(R_SM));
        let rows: AnyElement = if count == 0 {
            frame(div()).child(div().px(sp(6.)).py(sp(4.)).text_color(p.text_dim).child("No tasks have been created yet")).into_any_element()
        } else {
            // Only the rows in view are built; their text was formatted when the inventory arrived.
            let generation = inventory.generation;
            let shown = saved.map(|s| s.task.address.clone());
            let opening = self.live.rtos.opening.get(&role).map(|(address, _)| address.clone());
            let busy = state.is_some_and(|s| s.busy.is_some());
            let palette = *p;
            let role_for_rows = role.clone();
            let handle = self.live.rtos.scroll.get(&role).cloned().unwrap_or_default();
            let list = uniform_list(
                ("rtos-rows", parent.0),
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                    let Some(rows) = this.task_rows(&role_for_rows, generation) else {
                        return vec![];
                    };
                    range
                        .filter_map(|index| rows.get(index).map(|row| (index, row)))
                        .map(|(index, row)| {
                            Self::task_row(row, index, count, parent, &role_for_rows, shown.as_deref(), opening.as_deref(), busy, &palette, cx)
                        })
                        .collect()
                }),
            )
            .track_scroll(&handle)
            .size_full();
            // A uniform list needs its viewport given: seven rows at most, then it
            // scrolls inside this frame. The wheel stays with the list so the panel
            // behind it keeps still, and a bar shows where the list is.
            div()
                .id(("rtos-list-frame", parent.0))
                .relative()
                .h(sp(ROW_H * count.min(VISIBLE_ROWS) as f32 + 2.))
                .border_1()
                .border_color(p.border)
                .rounded(sp(R_SM))
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .when(count > VISIBLE_ROWS, |frame| frame.pr(Scrollbar::width()))
                .child(list)
                .when(count > VISIBLE_ROWS, |frame| {
                    frame.child(div().absolute().top_0().left_0().right_0().bottom_0().child(
                        Scrollbar::vertical(&handle).id(("rtos-scrollbar", parent.0)).scrollbar_show(ScrollbarShow::Always),
                    ))
                })
                .into_any_element()
        };
        strip = strip.child(rows);
        if let Some(error) = state.and_then(|s| s.error.clone()) {
            strip = strip.child(div().text_color(p.danger).text_size(sp(10.5)).child(error));
        }
        strip.into_any_element()
    }

    /// The caption above the frame cards: which context they come from.
    pub(crate) fn stack_caption(&self, role: &CoreRole, saved_context: Option<&str>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let connection = self.live.snapshot.connection.as_ref();
        let saved = self.live.snapshot.rtos.get(role).and_then(|s| s.saved_at(connection, role));
        let mut caption = div().flex().items_center().gap(sp(6.)).pb(sp(4.)).text_size(sp(10.)).text_color(p.text_faint);
        match (saved_context, saved) {
            (Some(id), Some(saved)) if id == saved.context_id => {
                let role = role.clone();
                caption = caption
                    .child(div().text_color(p.text_dim).child(format!("Saved task: {} · read-only", saved.task.name)))
                    .child(div().child(format!("{} frames · {}", saved.frames, saved.registers.layout)))
                    .child(div().flex_1())
                    .child(
                        button(SharedString::from(format!("rtos-live-core-{}", role.0)), "Live core", p)
                            .tooltip(|window, cx| Tooltip::new("Show the live core's call stack again. The saved task stays available until the core runs.").build(window, cx))
                            .on_click(cx.listener(move |this, _, _, cx| this.rtos_live_core(role.clone(), cx))),
                    );
            }
            (Some(id), _) => {
                let label = self.live.snapshot.agent_contexts.get(id)
                    .and_then(|context| context.label.as_deref()).unwrap_or("Saved context");
                caption = caption.child(format!("{label} · read-only"));
            }
            (_, Some(saved)) => {
                let role = role.clone();
                let label = format!("Back to saved task: {}", saved.task.name);
                caption = caption
                    .child("Live core · halt snapshot")
                    .child(div().flex_1())
                    .child(button(SharedString::from(format!("rtos-back-{}", role.0)), label, p).on_click(cx.listener(move |this, _, _, cx| this.rtos_back_to_saved(role.clone(), cx))));
            }
            _ => {
                caption = caption.child("Live core · halt snapshot");
            }
        }
        caption.into_any_element()
    }

    /// Automation: `{"action":"rtos","role":..,"do":"enable|disable|refresh|open|live|back|activity|stack-usage","task":"0x.."}`.
    #[cfg(feature = "automation")]
    pub(crate) fn automate_rtos(&mut self, v: &serde_json::Value, cx: &mut Context<Self>) -> Result<serde_json::Value, String> {
        let role = CoreRole(v["role"].as_str().unwrap_or("application").into());
        let parent = self
            .presentations
            .views
            .get(&PanelKind::Watch)
            .and_then(|view| view.slots.iter().find(|(r, _)| *r == role))
            .map(|(_, panel)| panel.id)
            .ok_or("Open Watch for this core first")?;
        match v["do"].as_str().unwrap_or("") {
            "enable" => {
                if !self.stack_preference(parent).rtos {
                    self.rtos_toggle(parent, cx);
                }
            }
            "disable" => {
                if self.stack_preference(parent).rtos {
                    self.rtos_toggle(parent, cx);
                }
            }
            "refresh" => self.rtos_refresh(parent, cx),
            "stack-usage" => self.rtos_toggle_stack_usage(parent, cx),
            "activity" => self.rtos_toggle_activity(parent, cx),
            "open" => {
                let task = v["task"].as_str().ok_or("Missing task address")?.to_owned();
                self.rtos_open_task(role.clone(), task, cx);
            }
            "live" => self.rtos_live_core(role.clone(), cx),
            "back" => self.rtos_back_to_saved(role.clone(), cx),
            "" => {}
            other => return Err(format!("Unknown rtos action {other}")),
        }
        Ok(self.rtos_snapshot(&role))
    }
    #[cfg(feature = "automation")]
    pub(crate) fn rtos_snapshot(&self, role: &CoreRole) -> serde_json::Value {
        let connection = self.live.snapshot.connection.as_ref();
        let state = self.live.snapshot.rtos.get(role);
        let parent = self
            .presentations
            .views
            .get(&PanelKind::CallStack)
            .and_then(|view| view.slots.iter().find(|(r, _)| r == role))
            .map(|(_, panel)| panel.id);
        serde_json::json!({
            "preference": self.core_stack_preference(role),
            "activityStatus": self.rtos_activity_status(role),
            "state": state,
            "inventoryCurrent": state.and_then(|s| s.inventory_at(connection, role)).is_some(),
            "savedCurrent": state.and_then(|s| s.saved_at(connection, role)).is_some(),
            "pinned": self.live.rtos.pinned.get(role),
            "opening": self.live.rtos.opening.get(role).map(|(address, _)| address),
            "renamed": self.live.rtos.renamed.contains(role),
            "laneSavedContext": parent.and_then(|p| self.live.inputs.get(&p)).and_then(|i| i.selection.saved_context.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: with gpui's names comes its `test` macro, which then expands without end.
    use super::WatchHistoryLimit;
    use crate::{CorePresentation, DebugWorkspace, PanelKind};
    use gpui::{div, prelude::*, Bounds, Context, Entity, IntoElement, Pixels, Render, TestAppContext, VisualTestContext, Window};

    struct WatchPane(Entity<DebugWorkspace>);

    impl Render for WatchPane {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = va_gpui_kit::theme::current_palette(cx);
            div().size_full().child(self.0.update(cx, |workspace, cx| {
                workspace.comparison(PanelKind::Watch.primary(), &palette, cx)
            }))
        }
    }

    fn bounds(visual: &mut VisualTestContext, selector: &str) -> Option<Bounds<Pixels>> {
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_element_bounds(selector)
        })
    }

    fn click(visual: &mut VisualTestContext, selector: &str) {
        let position = bounds(visual, selector).expect(selector).center();
        visual.simulate_click(position, Default::default());
        visual.run_until_parked();
    }

    #[gpui::test]
    fn watch_keeps_its_settings_in_a_menu_of_each_core(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| {
            let mut workspace = DebugWorkspace::new();
            let mut setup = bkpt_debug_runtime::config::Setup::draft("watch-settings-test".into());
            let mut peer = setup.session.cores[0].clone();
            peer.role = "peer".into();
            setup.session.cores.push(peer);
            workspace.live.setup = Some(setup);
            workspace.layout.open(PanelKind::Watch.primary(), true);
            workspace
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.inputs(window, cx);
                    workspace.set_presentation(PanelKind::Watch, CorePresentation::SideBySide, cx);
                });
                let pane = cx.new(|_| WatchPane(workspace));
                gpui_component::Root::new(pane, window, cx)
            }
        });
        let lanes = workspace.read_with(cx, |workspace, _| workspace.presentations.views[&PanelKind::Watch].visible());
        let [first, second] = [lanes[0].id, lanes[1].id];
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        for lane in [first, second] {
            for control in ["rtos-card", "watch-history", "watch-delivery", "watch-ui-refresh"] {
                assert!(bounds(&mut visual, &format!("{control}-{}", lane.0)).is_none(), "{control} is in the view");
            }
        }

        let settings = format!("watch-settings-{}", second.0);
        let card = format!("rtos-card-{}", second.0);
        click(&mut visual, &settings);
        click(&mut visual, "popup-menu-item-0");
        assert!(bounds(&mut visual, &card).is_some(), "RTOS was turned on for this core");
        assert!(bounds(&mut visual, &format!("rtos-card-{}", first.0)).is_none(), "the other core did not ask for it");
        workspace.update(&mut visual, |workspace, cx| workspace.rtos_toggle_activity(second, cx));

        click(&mut visual, &settings);
        click(&mut visual, "popup-menu-item-0");
        assert!(bounds(&mut visual, &card).is_none(), "RTOS was turned off");
        let preference = workspace.read_with(&visual, |workspace, _| workspace.stack_preference(second));
        assert!(!preference.rtos && !preference.activity, "nothing keeps running out of sight");

        click(&mut visual, &settings);
        click(&mut visual, "popup-menu-item-2");
        click(&mut visual, "popup-menu-item-1");
        workspace.read_with(&visual, |workspace, _| {
            assert_eq!(workspace.stack_preference(second).watch_history, WatchHistoryLimit::CHOICES[0]);
            assert_eq!(workspace.stack_preference(first).watch_history, WatchHistoryLimit::default());
        });
    }
}
