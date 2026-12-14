// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelKind};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::{AgentObservation, Runtime, Snapshot};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable, WindowExt,
    button::{Button, ButtonVariants},
};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc, time::Duration};
use va_gpui_kit::theme::{MONO_FONT, alpha, current_palette, sp};

const HIGHLIGHT_DURATION: Duration = Duration::from_millis(1800);

pub(crate) struct AgentFeedback {
    pub enabled: bool,
    generation: Option<u64>,
    seen: Option<u64>,
    highlights: BTreeMap<PanelKind, ViewHighlight>,
    /// The badges of the host's agent chats, once it pushed any.
    strip: Option<Entity<AgentStrip>>,
}

struct ViewHighlight {
    role: Option<CoreRole>,
    // Host actions such as bench instrument reads are not tied to a debug
    // runtime, so replacing the runtime or session must not clear them.
    from_runtime: bool,
    icon: Entity<AgentHighlight>,
    bar: Entity<AgentHighlight>,
}

impl Default for AgentFeedback {
    fn default() -> Self {
        Self { enabled: true, generation: None, seen: None, highlights: BTreeMap::new(), strip: None }
    }
}

impl AgentFeedback {
    // Snapshots can coalesce several operations. Consume the whole unseen suffix,
    // including failures, so unrelated snapshots never replay a successful action.
    pub fn take(&mut self, generation: u64, snapshot: &Snapshot) -> Vec<Arc<AgentObservation>> {
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.seen = None;
            self.clear_runtime();
        }
        let observations = snapshot.agent_observations.iter()
            .filter(|item| self.seen.is_none_or(|seen| item.id > seen)).cloned().collect();
        if let Some(last) = snapshot.agent_observations.back() { self.seen = Some(last.id); }
        observations
    }

    pub fn clear(&mut self) { self.highlights.clear(); }

    pub fn clear_runtime(&mut self) { self.highlights.retain(|_, highlight| !highlight.from_runtime); }
}

// Keep animation invalidation inside a cached title ornament. No timer notifies
// the workspace, its inspectors, or the streaming charts on animation frames.
struct AgentHighlight {
    bar: bool,
    sequence: u64,
    operation: String,
    active: bool,
    expiry: Option<Task<()>>,
}

impl AgentHighlight {
    fn new(bar: bool) -> Self {
        Self { bar, sequence: 0, operation: String::new(), active: false, expiry: None }
    }

    fn start(&mut self, operation: &str, cx: &mut Context<Self>) {
        self.sequence += 1;
        self.operation = operation.into();
        self.active = true;
        self.expiry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HIGHLIGHT_DURATION).await;
            this.update(cx, |this, cx| { this.active = false; cx.notify(); }).ok();
        }));
        cx.notify();
    }
}

impl Render for AgentHighlight {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ornament = div().size_full().flex().items_center().justify_center();
        if !self.active { return ornament.into_any_element(); }
        let blue = rgb(0x4da3ff);
        let tooltip = format!("AI updated this view · {}", self.operation);
        let ornament = if self.bar {
            ornament.id("agent-view-bar-highlight")
                .debug_selector(|| "agent-view-bar-highlight".into())
                .bg(alpha(blue, 0.24)).border_b_1().border_color(alpha(blue, 0.8))
        } else {
            ornament.id("agent-view-highlight")
            .debug_selector(|| "agent-view-highlight".into())
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx))
            .rounded(sp(5.)).bg(alpha(blue, 0.22))
            .child(svg().path("icons/sparkle.svg").size(sp(16.)).text_color(blue))
        };
        if cx.reduce_motion() { return ornament.into_any_element(); }
        ornament.with_animation(("agent-spark", self.sequence),
            Animation::new(HIGHLIGHT_DURATION).with_max_fps(30.),
            |ornament, progress| {
                let beat = (progress * std::f32::consts::TAU).sin().powi(2);
                let glow = 0.4 + 0.6 * beat;
                let fade = ((1. - progress) / 0.2).clamp(0., 1.);
                ornament.opacity(glow * fade)
            }).into_any_element()
    }
}

/// What a chat badge shows of its chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentCardState {
    /// Nothing sent yet.
    New,
    Idle,
    Generating,
    /// The agent waits for the engineer to approve a tool call.
    Waiting,
    Failed,
}

impl AgentCardState {
    pub fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Idle => "idle",
            Self::Generating => "generating",
            Self::Waiting => "waiting_for_permission",
            Self::Failed => "error",
        }
    }
}

/// One open agent chat of the host, as a badge in the activity strip.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentCard {
    /// The host's id of the chat, returned in the events a badge raises.
    pub key: SharedString,
    /// What the chat is about: its modules.
    pub module: SharedString,
    pub title: SharedString,
    /// The module to show when the badge is clicked.
    pub instance: Option<String>,
    pub state: AgentCardState,
    /// The chat its panel shows now.
    pub current: bool,
}

/// The badges of the activity row under the toolbar. Their own entity, so
/// a moving border redraws them and not the panels.
pub(crate) struct AgentStrip {
    owner: WeakEntity<DebugWorkspace>,
    cards: Vec<AgentCard>,
    overflow: usize,
    /// "AI highlights" is on: a running chat's border moves.
    pub(crate) moving: bool,
    epoch: std::time::Instant,
    /// Redraws the strip while a running chat's border moves.
    ticker: Option<Task<()>>,
}

impl AgentStrip {
    fn emit(&self, event: crate::DebugEvent, cx: &mut App) {
        if let Err(error) = self.owner.update(cx, |_, cx| cx.emit(event)) {
            log::debug!("Activity strip owner closed: {error}");
        }
    }

    fn animated(&self, cx: &App) -> bool {
        self.moving && !cx.reduce_motion() && self.cards.iter().any(|card| card.state == AgentCardState::Generating)
    }

    /// At most 30 redraws a second, of this strip only, while a border moves.
    pub(crate) fn sync_ticker(&mut self, cx: &mut Context<Self>) {
        if !self.animated(cx) {
            self.ticker = None;
            return;
        }
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(crate::running_border::FRAME).await;
                let going = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.animated(cx)
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
            }
            this.update(cx, |this, _| this.ticker = None).ok();
        }));
    }
}

impl Render for AgentStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let moving = self.animated(cx);
        let phase = crate::running_border::phase(self.epoch.elapsed());
        // The corners follow the Styling menu's radius, like the panels.
        let radius = sp(self.owner.upgrade().map_or(va_gpui_kit::theme::PANE_RADIUS, |owner| owner.read(cx).view_style.radius));
        let mut row = div()
            .id("agent-activity-strip")
            .debug_selector(|| "agent-activity-strip".into())
            .h_full()
            .min_w_0()
            .flex()
            .flex_nowrap()
            .items_center()
            .justify_start()
            .gap(sp(6.))
            .overflow_hidden();
        for (index, card) in self.cards.iter().enumerate() {
            let key = card.key.clone();
            let archive_key = card.key.clone();
            let tip = format!("{}\n{}", card.module, card.title);
            let running = card.state == AgentCardState::Generating;
            let (border, width) = match card.state {
                AgentCardState::Generating if moving => (alpha(p.accent, 0.), 2.),
                AgentCardState::Generating => (p.accent, 2.),
                AgentCardState::Waiting => (p.warn, 1.5),
                AgentCardState::Failed => (p.danger, 1.5),
                // The current chat is marked even while it rests.
                AgentCardState::Idle | AgentCardState::New if card.current => (p.accent, 1.5),
                AgentCardState::Idle | AgentCardState::New => (p.border_strong, 1.),
            };
            let badge = div()
                .id(("agent-activity-card", index))
                .debug_selector(move || format!("agent-activity-card-{index}"))
                .group("agent-activity-card")
                .relative()
                .flex_none()
                .flex()
                .items_center()
                .gap(sp(5.))
                .max_w(sp(220.))
                .h(sp(22.))
                .px(sp(8.))
                .rounded(radius)
                .border(px(width))
                .border_color(border)
                .bg(if card.current { p.accent_soft } else { p.surface })
                .text_size(sp(11.))
                .cursor_pointer()
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .when(card.current, |badge| badge.font_weight(FontWeight::SEMIBOLD))
                .child(div().min_w_0().truncate().child(card.module.clone()))
                .when(card.state == AgentCardState::Waiting, |badge| {
                    badge.child(div().flex_none().text_color(p.warn).child("?"))
                })
                .child(
                    div()
                        .id(("agent-activity-card-archive", index))
                        .debug_selector(move || format!("agent-activity-card-archive-{index}"))
                        .flex_none()
                        .invisible()
                        .group_hover("agent-activity-card", |close| close.visible())
                        .text_color(p.text_dim)
                        .hover(|close| close.text_color(p.text))
                        .child("\u{00d7}")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.emit(crate::DebugEvent::ArchiveAgentChat(archive_key.clone()), cx);
                        })),
                )
                // The rainbow runs along the badge's own rounded outline.
                .when(running && moving, |badge| {
                    badge.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                crate::running_border::paint_rounded_rectangle(
                                    bounds,
                                    radius,
                                    phase,
                                    crate::running_border::STROKE,
                                    window,
                                )
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.emit(crate::DebugEvent::OpenAgentChat(key.clone()), cx);
                }));
            row = row.child(badge);
        }
        if self.overflow > 0 {
            row = row.child(
                div()
                    .id("agent-activity-card-more")
                    .debug_selector(|| "agent-activity-card-more".into())
                    .flex_none()
                    .h(sp(22.))
                    .px(sp(8.))
                    .flex()
                    .items_center()
                    .rounded(radius)
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.surface)
                    .text_size(sp(11.))
                    .cursor_pointer()
                    .child(format!("+{}", self.overflow))
                    .on_click(cx.listener(|this, _, _, cx| this.emit(crate::DebugEvent::ShowAgentChats, cx))),
            );
        }
        row
    }
}

fn current_observation(observation: &AgentObservation, snapshot: &Snapshot) -> bool {
    if observation.outcome != "completed" || observation.epoch != snapshot.session_epoch { return false; }
    let Some(connection) = snapshot.connection.as_ref() else { return false; };
    if observation.session.as_deref() != Some(connection.session_id()) { return false; }
    // A committed marker is recording-wide, including when another stop has
    // already arrived. Inspection feedback must match the displayed halt.
    if observation.operation == "recording.mark" { return true; }
    observation.core.as_ref().is_none_or(|role| connection.cores().get(role).is_some_and(|core|
        observation.stop_id == Some(core.stop_id)
            && observation.state_revision == Some(core.state_revision)
            && observation.source_revision == Some(core.source_revision)))
}

fn affected_views(observation: &AgentObservation, follow: bool) -> BTreeSet<PanelKind> {
    use PanelKind::*;
    let views: &[PanelKind] = match observation.operation.as_str() {
        "recording.mark" => &[Evidence, DebugTimeline],
        "run.step" | "run.to" | "run.pause" | "run.continue" | "run.wait" | "run.group"
        | "expression.write" | "memory.write" | "registers.write" =>
            &[Source, CallStack, Watch, Registers, Memory, Peripherals],
        "breakpoint.add" | "breakpoint.remove" | "breakpoint.condition" => &[Breakpoints, Source],
        "watchpoint.add" | "watchpoint.remove" | "core.resources" => &[Breakpoints],
        "fault.configure" => &[FaultAnalyzer, Breakpoints],
        "fault.analyze" => &[FaultAnalyzer],
        "rtos.detect" | "rtos.tasks" => &[Watch, CallStack, Traces],
        "watch.start" => &[Watch, Symbols, Traces],
        "profile.start" => &[PcSampling, HardwareTrace],
        "trace.start" => &[ItmConsole, HardwareTrace, Traces],
        "activity.stop" | "activity.read" => match observation.data["kind"].as_str() {
            Some("live_memory") => &[Watch, Symbols, Traces],
            Some("pc_profile") => &[PcSampling, HardwareTrace],
            Some("hardware_trace" | "itm_text") => &[HardwareTrace, ItmConsole, Traces],
            _ => &[],
        },
        "etm.arm" | "etm.configure" | "etm.disarm" | "etm.snapshot" =>
            &[EtmHistory, EtmFunctions, EtmCallGraph, CodeImpact],
        _ => &[],
    };
    let mut views: BTreeSet<_> = views.iter().copied().collect();
    if follow && observation.core.is_some() {
        views.extend([Source, CallStack]);
    }
    views
}

impl DebugWorkspace {
    pub(crate) fn sync_agent_view_feedback(&mut self, cx: &mut Context<Self>) {
        let observations = self.live.agent_feedback.take(self.live.generation, &self.live.snapshot);
        if self.recordings.active() { return; }
        let mut marker_added = false;
        for observation in observations {
            if !current_observation(&observation, &self.live.snapshot) { continue; }
            marker_added |= observation.operation == "recording.mark";
            if observation.operation == "recording.mark" && self.live.follow_agent {
                self.reveal_agent_marker(observation.data["marker"]["id"].as_str(), cx);
            }
            if !self.live.agent_feedback.enabled { continue; }
            for kind in affected_views(&observation, self.live.follow_agent) {
                self.start_agent_highlight(kind, observation.core.clone(), true, &observation.operation, cx);
            }
        }
        if marker_added && !self.live.follow_agent {
            self.refresh_live_evidence(cx);
        }
    }

    /// Marks views changed by an agent action outside the debug runtime, such
    /// as a bench instrument measurement, with the same highlight debugger
    /// actions get. `reveal` is honoured only while "Follow agent" is on.
    pub fn agent_updated_views(&mut self, panels: &[PanelKind], operation: &str, reveal: Option<PanelKind>, cx: &mut Context<Self>) {
        if self.recordings.active() { return; }
        if let Some(kind) = reveal.filter(|_| self.live.follow_agent) {
            self.reveal_panel_for_agent(kind, cx);
        }
        if !self.live.agent_feedback.enabled { return; }
        for &kind in panels {
            self.start_agent_highlight(kind, None, false, operation, cx);
        }
    }

    /// Makes `kind` the shown tab of its tile, opening it on the Code tile when
    /// it is closed. Only the layout changes, never keyboard focus, so the
    /// engineer keeps typing in the agent chat.
    fn reveal_panel_for_agent(&mut self, kind: PanelKind, cx: &mut Context<Self>) {
        if !self.panel_available(kind) { return; }
        crate::layout::reveal_agent_panel(&mut self.layout, kind);
        cx.notify();
    }

    /// An agent breakpoint edit shows Breakpoints, unless that would put it in
    /// front of the Code view in the same tile: the source the agent is about
    /// to stop in matters more.
    fn front_agent_breakpoints(&mut self, cx: &mut Context<Self>) {
        let code = self.layout.find_tile_of(PanelKind::Source.primary());
        match (code, self.layout.find_tile_of(PanelKind::Breakpoints.primary())) {
            (None, _) => self.reveal_panel_for_agent(PanelKind::Breakpoints, cx),
            (Some(code), Some(breakpoints)) if code != breakpoints => {
                self.layout.open(PanelKind::Breakpoints.primary(), true);
                cx.notify();
            }
            _ => {}
        }
    }

    /// After the agent's stop, Code is in front at the stop and Call Stack is
    /// shown when it has a tile of its own.
    fn front_agent_stop(&mut self, cx: &mut Context<Self>) {
        let code = self.layout.find_tile_of(PanelKind::Source.primary());
        if self.layout.find_tile_of(PanelKind::CallStack.primary()).is_some_and(|tile| Some(tile) != code) {
            self.layout.open(PanelKind::CallStack.primary(), true);
        }
        self.reveal_panel_for_agent(PanelKind::Source, cx);
    }

    fn start_agent_highlight(&mut self, kind: PanelKind, role: Option<CoreRole>, from_runtime: bool, operation: &str, cx: &mut Context<Self>) {
        if !self.layout.is_open(kind.primary()) { return; }
        // A new ornament exists only once the workspace re-renders the title that
        // mounts it; later starts invalidate just the mounted ornament.
        if !self.live.agent_feedback.highlights.contains_key(&kind) {
            cx.notify();
        }
        let entry = self.live.agent_feedback.highlights.entry(kind).or_insert_with(|| ViewHighlight {
            role: None,
            from_runtime,
            icon: cx.new(|_| AgentHighlight::new(false)),
            bar: cx.new(|_| AgentHighlight::new(true)),
        });
        entry.role = role;
        entry.from_runtime = from_runtime;
        for highlight in [&entry.icon, &entry.bar] {
            highlight.update(cx, |highlight, cx| highlight.start(operation, cx));
        }
    }

    /// The host's open agent chats, as badges. Called when they change,
    /// never per frame.
    pub fn set_agent_cards(&mut self, cards: Vec<AgentCard>, overflow: usize, cx: &mut Context<Self>) {
        let moving = self.live.agent_feedback.enabled;
        // The row mounts the strip on the workspace's next draw.
        let created = self.live.agent_feedback.strip.is_none();
        let owner = cx.weak_entity();
        let strip = self
            .live
            .agent_feedback
            .strip
            .get_or_insert_with(|| {
                cx.new(|_| AgentStrip {
                    owner,
                    cards: Vec::new(),
                    overflow: 0,
                    moving,
                    epoch: std::time::Instant::now(),
                    ticker: None,
                })
            })
            .clone();
        strip.update(cx, |strip, cx| {
            strip.cards = cards;
            strip.overflow = overflow;
            strip.moving = moving;
            strip.sync_ticker(cx);
            cx.notify();
        });
        if created {
            cx.notify();
        }
    }

    /// The corner radius the views menu's Styling sets, for host views
    /// that draw their own chips and badges.
    pub fn view_radius(&self) -> f32 {
        self.view_style.radius
    }

    /// Whether views and chats may show agent highlights ("AI highlights").
    pub fn agent_highlights_enabled(&self) -> bool {
        self.live.agent_feedback.enabled
    }

    /// The badges of the host's chats, once it pushed any.
    pub(crate) fn agent_strip(&self) -> Option<Entity<AgentStrip>> {
        self.live.agent_feedback.strip.clone()
    }

    pub(crate) fn agent_view_highlight(&self, kind: PanelKind) -> AnyElement {
        let slot = div().w(sp(20.)).h(sp(20.)).flex_shrink_0();
        slot.when_some(self.displayed_agent_highlight(kind), |slot, highlight|
            slot.child(highlight.icon.clone().cached(StyleRefinement::default().size_full()))).into_any_element()
    }

    pub(crate) fn agent_view_bar_highlight(&self, kind: PanelKind) -> AnyElement {
        div().absolute().inset_0().size_full()
            .when_some(self.displayed_agent_highlight(kind), |slot, highlight|
                slot.child(highlight.bar.clone().cached(StyleRefinement::default().size_full()))).into_any_element()
    }

    fn displayed_agent_highlight(&self, kind: PanelKind) -> Option<&ViewHighlight> {
        if !self.live.agent_feedback.enabled || self.recordings.active() { return None; }
        let highlight = self.live.agent_feedback.highlights.get(&kind)?;
        if kind.inspection() && highlight.role.as_ref().is_some_and(|role|
            self.presentations.views.get(&kind).is_some_and(|view|
                view.mode == crate::CorePresentation::Selected && view.selected.as_ref() != Some(role))) {
            return None;
        }
        Some(highlight)
    }

    pub(crate) fn follow_agent_observation(&mut self, cx: &mut Context<Self>) {
        if !self.live.follow_agent || self.recordings.active() {
            return;
        }
        let Some(observation) = self.live.snapshot.agent_observations.back().cloned() else {
            return;
        };
        if self.live.followed_observation == Some(observation.id) {
            return;
        }
        self.live.followed_observation = Some(observation.id);
        if observation.outcome != "completed"
            || observation.epoch != self.live.snapshot.session_epoch
        {
            return;
        }
        let Some(connection) = self.live.snapshot.connection.as_ref() else {
            return;
        };
        let Some(role) = observation.core.as_ref() else { return; };
        let Some(core) = connection.cores().get(role) else {
            return;
        };
        let stopped = core.state == bkpt_debug_model::RunState::Halted
            && matches!(observation.operation.as_str(),
                "run.step" | "run.to" | "run.pause" | "run.continue" | "run.wait" | "run.group");
        if observation.session.as_deref() != Some(connection.session_id())
            || observation.stop_id != Some(core.stop_id)
            || observation.state_revision != Some(core.state_revision)
            || observation.source_revision != Some(core.source_revision)
        {
            return;
        }
        // Only an edit of the current stop brings Breakpoints forward.
        if matches!(observation.operation.as_str(), "breakpoint.add" | "breakpoint.remove") {
            self.front_agent_breakpoints(cx);
        }
        let role = role.clone();
        if let Some(context_id) = &observation.context_id {
            self.live.rtos.pinned.insert(role.clone(), context_id.clone());
        } else {
            self.live.rtos.pinned.remove(&role);
        }
        // Bind the new saved-context lanes before selecting the agent's frame;
        // their initial bind resets frame zero. Suppress subsequent auto-navigation.
        self.sync_rtos(cx);
        self.live.rtos.navigate.remove(&role);
        let source = observation.source.clone();
        self.select_stack_frame(
            role.clone(),
            bkpt_debug_model::StackFrame {
                level: observation.frame,
                address: String::new(),
                function: String::new(),
                presentation: None,
                source,
                image_id: observation.image_id.clone(),
            },
            cx,
        );
        if stopped {
            self.front_agent_stop(cx);
        }
    }

    pub(crate) fn open_agent_activity(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(runtime) = self.live.runtime.clone() else {
            return;
        };
        let activity = cx.new(|cx| AgentActivity::new(runtime, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("Agent debug activity")
                .w(sp(850.))
                .child(activity.clone())
        });
    }
}

struct AgentActivity {
    observations: Vec<Arc<AgentObservation>>,
    selected: Option<u64>,
    text: String,
    follow: bool,
    scroll: UniformListScrollHandle,
    _updates: Task<()>,
}
impl AgentActivity {
    fn new(runtime: Arc<Runtime>, cx: &mut Context<Self>) -> Self {
        let mut snapshots = runtime.snapshots();
        let updates = cx.spawn(async move |this, cx| {
            loop {
                let observations = snapshots
                    .borrow_and_update()
                    .agent_observations
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>();
                if this
                    .update(cx, |this, cx| {
                        if this.observations.last().map(|item| item.id)
                            == observations.last().map(|item| item.id)
                        {
                            return;
                        }
                        this.observations = observations;
                        if this.follow {
                            this.select(this.observations.last().map(|item| item.id));
                            this.scroll.scroll_to_bottom();
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                if snapshots.changed().await.is_err() {
                    break;
                }
            }
        });
        Self {
            observations: vec![],
            selected: None,
            text: String::new(),
            follow: true,
            scroll: Default::default(),
            _updates: updates,
        }
    }
    fn select(&mut self, id: Option<u64>) {
        self.selected = id;
        self.text = self
            .observations
            .iter()
            .find(|item| Some(item.id) == id)
            .map(|item| {
                item.encoded.to_string()
            })
            .unwrap_or_default();
    }
}
impl Render for AgentActivity {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = current_palette(cx);
        let list = uniform_list(
            "agent-observations",
            self.observations.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|index| this.observations.get(index).cloned())
                    .map(|item| {
                        let id = item.id;
                        div()
                            .id(ElementId::Name(format!("agent-observation-{id}").into()))
                            .h(sp(28.))
                            .px(sp(6.))
                            .flex()
                            .items_center()
                            .bg(if this.selected == Some(id) {
                                palette.accent_soft
                            } else {
                                palette.well
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.follow = false;
                                this.select(Some(id));
                                cx.notify();
                            }))
                            .child(format!(
                                "#{id} · {} · {} · stop {} · {}",
                                item.operation,
                                item.core.as_ref().map_or("engine/target", |role| role.0.as_str()),
                                item.stop_id
                                    .map(|id| id.to_string())
                                    .unwrap_or_else(|| "—".into()),
                                item.outcome
                            ))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .h(sp(150.));
        div().flex().flex_col().gap(sp(6.)).h(sp(540.)).text_size(sp(11.)).text_color(palette.text)
            .child("Exact observations delivered to the agent. The latest 64 are retained; older stops remain historical and do not claim to be current.")
            .child(div().flex().gap(sp(6.))
                .child(Button::new("agent-activity-follow").ghost().small().label(if self.follow { "✓ Latest" } else { "Latest" })
                    .on_click(cx.listener(|this, _, _, cx| { this.follow = true; this.select(this.observations.last().map(|item| item.id)); this.scroll.scroll_to_bottom(); cx.notify(); })))
                .child(Button::new("agent-activity-copy").ghost().small().label("Copy observation")
                    .on_click(cx.listener(|this, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(this.text.clone()))))))
            .child(list)
            .child(div().id("agent-observation-detail").flex_1().min_h_0().overflow_y_scroll().p(sp(8.)).bg(palette.well)
                .font_family(MONO_FONT).child(if self.text.is_empty() { "Agent debug operations will appear here.".to_string() } else { self.text.clone() }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use core::prelude::v1::test;
    use bkpt_debug_model::{CoreState, DebugSession, RunState};
    use bkpt_debug_runtime::config::Setup;

    pub(crate) fn snapshot() -> Snapshot {
        let mut model = DebugSession::new(Setup::draft(std::env::temp_dir()).session).unwrap();
        model.connect("session".into(), 0, vec![CoreState {
            role: "application".into(), endpoint: "ap0".into(), state: RunState::Halted,
            state_revision: 3, stop_id: 2, source_revision: 1,
            artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
        }]).unwrap();
        Snapshot { connection: model.connection().cloned(), session_epoch: 4, ..Default::default() }
    }

    pub(crate) fn observation(id: u64, operation: &str) -> AgentObservation {
        AgentObservation {
            id, operation: operation.into(), conversation: "test-agent".into(),
            arguments: serde_json::json!({}), epoch: 4, session: Some("session".into()),
            core: Some("application".into()), endpoint: Some("ap0".into()), context_id: None,
            engine_reply: None, stop_id: Some(2), state_revision: Some(3), source_revision: Some(1), image_id: Some("app".into()),
            frame: 0, source: None, outcome: "completed".into(), data: serde_json::json!({}), encoded: "".into(),
        }
    }

    #[test]
    fn feedback_rejects_old_stops_sessions_and_failed_or_cancelled_actions() {
        let snapshot = snapshot();
        let action = observation(1, "run.step");
        assert!(current_observation(&action, &snapshot));
        for outcome in ["failed", "cancelled_by_human"] {
            let mut stale = action.clone(); stale.outcome = outcome.into();
            assert!(!current_observation(&stale, &snapshot));
        }
        let mut stale = action.clone(); stale.stop_id = Some(1);
        assert!(!current_observation(&stale, &snapshot));
        let mut stale = action.clone(); stale.state_revision = Some(2);
        assert!(!current_observation(&stale, &snapshot));
        let mut stale = action.clone(); stale.source_revision = Some(0);
        assert!(!current_observation(&stale, &snapshot));
        let mut stale = action.clone(); stale.epoch = 3;
        assert!(!current_observation(&stale, &snapshot));
        let mut stale = action.clone(); stale.session = Some("previous".into());
        assert!(!current_observation(&stale, &snapshot));
        let mut marker = action; marker.operation = "recording.mark".into(); marker.core = None;
        marker.stop_id = None; marker.state_revision = None; marker.source_revision = None;
        assert!(current_observation(&marker, &snapshot), "Target-scoped markers have no core fence");
        marker.epoch -= 1;
        assert!(!current_observation(&marker, &snapshot));
    }

    #[test]
    fn coalesced_markers_are_consumed_once_and_runtime_replacement_resets_ids() {
        let mut snapshot = snapshot();
        snapshot.agent_observations = [Arc::new(observation(4, "recording.mark")), Arc::new(observation(5, "run.step"))].into();
        let mut feedback = AgentFeedback::default();
        assert_eq!(feedback.take(1, &snapshot).iter().map(|item| item.id).collect::<Vec<_>>(), vec![4, 5]);
        assert!(feedback.take(1, &snapshot).is_empty());
        snapshot.agent_observations.push_back(Arc::new(observation(6, "rtos.tasks")));
        assert_eq!(feedback.take(1, &snapshot).len(), 1);
        snapshot.agent_observations = [Arc::new(observation(1, "recording.mark"))].into();
        assert_eq!(feedback.take(2, &snapshot).len(), 1);
    }

    #[gpui::test]
    fn highlights_expire_without_notifying_workspace_or_replaying_old_actions(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        let highlight = workspace.update(cx, |workspace, cx| {
            workspace.live.snapshot = snapshot();
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(1, "run.step")));
            workspace.sync_agent_view_feedback(cx);
            let highlight = workspace.live.agent_feedback.highlights[&PanelKind::Source].icon.clone();
            workspace.sync_agent_view_feedback(cx);
            assert_eq!(highlight.read(cx).sequence, 1);
            highlight
        });
        cx.run_until_parked();
        let workspace_updates = std::rc::Rc::new(std::cell::Cell::new(0));
        let _subscription = cx.update({
            let updates = workspace_updates.clone();
            |cx| cx.observe(&workspace, move |_, _| updates.set(updates.get() + 1))
        });
        cx.executor().advance_clock(HIGHLIGHT_DURATION);
        cx.run_until_parked();
        assert!(!highlight.read_with(cx, |highlight, _| highlight.active));
        assert_eq!(workspace_updates.get(), 0, "The ornament must not invalidate inspector bodies");
        cx.executor().advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        assert_eq!(workspace_updates.get(), 0);
        workspace.update(cx, |workspace, cx| {
            workspace.sync_agent_view_feedback(cx);
            assert_eq!(highlight.read(cx).sequence, 1);
            assert!(!highlight.read(cx).active);
            workspace.live.agent_feedback.enabled = false;
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(2, "run.step")));
            workspace.sync_agent_view_feedback(cx);
            workspace.live.agent_feedback.enabled = true;
            workspace.sync_agent_view_feedback(cx);
            assert_eq!(highlight.read(cx).sequence, 1, "Disabled actions must not replay when enabled");
        });
    }

    #[gpui::test]
    fn host_actions_highlight_open_views_and_survive_runtime_snapshots(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        let highlight = workspace.update(cx, |workspace, cx| {
            workspace.layout.open(PanelKind::Traces.primary(), true);
            workspace.layout.open(PanelKind::Source.primary(), true);
            workspace.layout.close(PanelKind::Instruments.primary());
            workspace.live.follow_agent = false;
            workspace.agent_updated_views(&[PanelKind::Traces, PanelKind::Instruments], "bench watch",
                Some(PanelKind::Instruments), cx);
            assert!(!workspace.layout.is_open(PanelKind::Instruments.primary()), "Reveal needs Follow agent");
            assert!(!workspace.live.agent_feedback.highlights.contains_key(&PanelKind::Instruments),
                "Closed views are not marked");
            let highlight = workspace.live.agent_feedback.highlights[&PanelKind::Traces].icon.clone();
            assert!(highlight.read(cx).active);
            assert_eq!(highlight.read(cx).operation, "bench watch");
            assert!(!workspace.live.agent_feedback.highlights.contains_key(&PanelKind::CapabilityGraph),
                "A bench action marks Traces and Instruments, never System Graph");

            // The first snapshot of a runtime, a later runtime and a debugger
            // action must not wipe the host highlight.
            workspace.live.snapshot = snapshot();
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(1, "run.step")));
            workspace.sync_agent_view_feedback(cx);
            assert!(workspace.live.agent_feedback.highlights.contains_key(&PanelKind::Source));
            workspace.live.snapshot.agent_observations.clear();
            workspace.live.generation += 1;
            workspace.sync_agent_view_feedback(cx);
            assert!(!workspace.live.agent_feedback.highlights.contains_key(&PanelKind::Source),
                "A replaced runtime still clears its own highlights");
            assert!(workspace.displayed_agent_highlight(PanelKind::Traces).is_some());
            assert_eq!(highlight.read(cx).sequence, 1);
            assert!(highlight.read(cx).active);

            workspace.live.follow_agent = true;
            workspace.agent_updated_views(&[PanelKind::Instruments], "bench read", Some(PanelKind::Instruments), cx);
            assert!(workspace.layout.is_open(PanelKind::Instruments.primary()));
            let instruments = workspace.live.agent_feedback.highlights[&PanelKind::Instruments].icon.clone();
            assert_eq!(instruments.read(cx).operation, "bench read");

            workspace.live.agent_feedback.enabled = false;
            workspace.agent_updated_views(&[PanelKind::Traces], "bench watch", None, cx);
            assert_eq!(highlight.read(cx).sequence, 1, "AI highlights off must not start a highlight");
            workspace.live.agent_feedback.enabled = true;
            highlight
        });
        cx.executor().advance_clock(HIGHLIGHT_DURATION);
        cx.run_until_parked();
        assert!(!highlight.read_with(cx, |highlight, _| highlight.active));
    }

    fn tile(workspace: &DebugWorkspace, kind: PanelKind) -> Option<u64> {
        workspace.layout.find_tile_of(kind.primary())
    }

    fn shown(workspace: &DebugWorkspace, kind: PanelKind) -> bool {
        workspace.layout.is_active(kind.primary())
    }

    #[gpui::test]
    fn an_agent_stop_fronts_code_and_call_stack_until_the_engineer_picks_a_tab(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.live.follow_agent, "New state follows the agent");
            let code = tile(workspace, PanelKind::Source).unwrap();
            workspace.layout.add_to_tile(PanelKind::Memory.primary(), code);
            let stack = tile(workspace, PanelKind::CallStack).unwrap();
            workspace.layout.add_to_tile(PanelKind::Watch.primary(), stack);
            let breakpoints = tile(workspace, PanelKind::Breakpoints).unwrap();
            workspace.layout.add_to_tile(PanelKind::Peripherals.primary(), breakpoints);
            let tiles = workspace.layout.tile_count();
            assert!(!shown(workspace, PanelKind::Source) && !shown(workspace, PanelKind::CallStack));

            workspace.live.snapshot = snapshot();
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(1, "run.continue")));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Source), "The breakpoint hit brings Code forward");
            assert!(shown(workspace, PanelKind::CallStack));
            assert_eq!(workspace.layout.tile_count(), tiles, "Fronting never rearranges tiles");

            workspace.layout.open(PanelKind::Memory.primary(), true);
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Memory), "A later snapshot keeps the engineer's tab");

            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(2, "breakpoint.add")));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Breakpoints), "Breakpoints has its own tile");
            assert!(shown(workspace, PanelKind::Memory), "A breakpoint edit is not a stop");

            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(3, "run.step")));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Source), "The next agent stop decides again");

            workspace.layout.open(PanelKind::Memory.primary(), true);
            workspace.layout.open(PanelKind::Watch.primary(), true);
            workspace.live.follow_agent = false;
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(4, "run.step")));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Memory) && shown(workspace, PanelKind::Watch), "Reveal needs Follow agent");
        });
    }

    #[gpui::test]
    fn a_breakpoint_edit_never_hides_code_in_the_same_tile(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let code = tile(workspace, PanelKind::Source).unwrap();
            workspace.layout.move_to_tile(PanelKind::Breakpoints.primary(), code);
            workspace.layout.open(PanelKind::Source.primary(), true);
            workspace.live.snapshot = snapshot();
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(1, "breakpoint.remove")));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Source));
        });
    }

    #[gpui::test]
    fn a_stale_or_failed_breakpoint_edit_brings_nothing_forward(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let breakpoints = tile(workspace, PanelKind::Breakpoints).unwrap();
            workspace.layout.add_to_tile(PanelKind::Peripherals.primary(), breakpoints);
            assert!(shown(workspace, PanelKind::Peripherals));
            workspace.live.snapshot = snapshot();
            let mut stale = observation(1, "breakpoint.add");
            stale.stop_id = Some(1);
            workspace.live.snapshot.agent_observations.push_back(Arc::new(stale));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Peripherals), "an edit of an earlier stop");
            let mut failed = observation(2, "breakpoint.add");
            failed.outcome = "failed".into();
            workspace.live.snapshot.agent_observations.push_back(Arc::new(failed));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Peripherals), "a failed edit");
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(3, "breakpoint.add")));
            workspace.follow_agent_observation(cx);
            assert!(shown(workspace, PanelKind::Breakpoints), "a current edit");
        });
    }

    #[gpui::test]
    fn agent_views_open_as_tabs_on_the_code_tile_and_traces_below_it(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let code = tile(workspace, PanelKind::Source).unwrap();
            let tiles = workspace.layout.tile_count();
            for kind in [PanelKind::CapabilityGraph, PanelKind::Instruments, PanelKind::Traces] {
                assert!(!workspace.panel_is_open(kind));
            }

            workspace.live.follow_agent = false;
            workspace.agent_updated_views(&[PanelKind::CapabilityGraph], "system open", Some(PanelKind::CapabilityGraph), cx);
            workspace.agent_updated_views(&[PanelKind::Traces], "bench watch", Some(PanelKind::Traces), cx);
            assert!(!workspace.panel_is_open(PanelKind::CapabilityGraph), "Reveal needs Follow agent");
            assert!(!workspace.panel_is_open(PanelKind::Traces), "Reveal needs Follow agent");
            workspace.live.follow_agent = true;

            workspace.agent_updated_views(&[PanelKind::CapabilityGraph], "system open", Some(PanelKind::CapabilityGraph), cx);
            assert_eq!(tile(workspace, PanelKind::CapabilityGraph), Some(code));
            assert!(shown(workspace, PanelKind::CapabilityGraph));
            assert_eq!(workspace.layout.tile_count(), tiles, "A tab, not a new split");

            workspace.agent_updated_views(&[PanelKind::Instruments], "bench measure", Some(PanelKind::Instruments), cx);
            assert_eq!(tile(workspace, PanelKind::Instruments), Some(code));
            assert!(shown(workspace, PanelKind::Instruments));
            assert_eq!(workspace.layout.tile_count(), tiles);

            workspace.layout.open(PanelKind::Source.primary(), true);
            workspace.agent_updated_views(&[PanelKind::Traces, PanelKind::Instruments], "bench watch", Some(PanelKind::Traces), cx);
            let traces = tile(workspace, PanelKind::Traces).unwrap();
            assert_ne!(traces, code, "Traces gets its own tile below Code");
            assert_eq!(workspace.layout.tile_count(), tiles + 1);
            assert!(shown(workspace, PanelKind::Traces) && shown(workspace, PanelKind::Source),
                "Source and the plot stay visible together");
            let order = workspace.layout.tile_ids();
            assert_eq!(order.iter().position(|id| *id == traces), order.iter().position(|id| *id == code).map(|index| index + 1));

            // The engineer's choice stands until the next agent event.
            workspace.layout.open(PanelKind::Memory.primary(), true);
            workspace.layout.open(PanelKind::Source.primary(), true);
            assert!(shown(workspace, PanelKind::Source));
            workspace.agent_updated_views(&[PanelKind::CapabilityGraph], "system open", Some(PanelKind::CapabilityGraph), cx);
            assert!(shown(workspace, PanelKind::CapabilityGraph));

            // Setup opens in its own column, as the engineer's Setup does, never on Code.
            let tiles = workspace.layout.tile_count();
            workspace.agent_updated_views(&[PanelKind::Targets], "setup status", Some(PanelKind::Targets), cx);
            let setup = tile(workspace, PanelKind::Targets).unwrap();
            assert_ne!(setup, code);
            assert_eq!(workspace.layout.tile_items(setup).unwrap(), vec![PanelKind::Targets.primary()]);
            assert_eq!(workspace.layout.tile_count(), tiles + 1);
            assert!(shown(workspace, PanelKind::CapabilityGraph), "Code's tile keeps its tab");
        });
    }

    #[gpui::test]
    fn an_open_agent_view_is_fronted_in_place_and_code_closed_falls_back_to_the_largest_tile(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let breakpoints = tile(workspace, PanelKind::Breakpoints).unwrap();
            workspace.layout.add_to_tile(PanelKind::Instruments.primary(), breakpoints);
            workspace.layout.open(PanelKind::Breakpoints.primary(), true);
            let tiles = workspace.layout.tile_count();
            workspace.agent_updated_views(&[PanelKind::Instruments], "bench assign", Some(PanelKind::Instruments), cx);
            assert_eq!(tile(workspace, PanelKind::Instruments), Some(breakpoints), "The engineer's placement stays");
            assert!(shown(workspace, PanelKind::Instruments));
            assert_eq!(workspace.layout.tile_count(), tiles);

            workspace.layout.close(PanelKind::Source.primary());
            workspace.reveal_panel(PanelKind::Targets, cx);
            let largest = tile(workspace, PanelKind::EtmHistory).unwrap();
            workspace.agent_updated_views(&[PanelKind::CapabilityGraph], "system open", Some(PanelKind::CapabilityGraph), cx);
            assert_eq!(tile(workspace, PanelKind::CapabilityGraph), Some(largest),
                "Without Code the largest tile takes the tab, never the Setup column");
            assert!(shown(workspace, PanelKind::CapabilityGraph));
        });
    }

    // Re-renders only when the workspace notifies, like the workspace's own pane titles.
    struct ObservingTitle {
        workspace: Entity<DebugWorkspace>,
        _observe: Subscription,
    }
    impl Render for ObservingTitle {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let workspace = self.workspace.read(cx);
            div().relative().w(sp(320.)).h(sp(28.)).flex().items_center()
                .child("Traces")
                .child(workspace.agent_view_highlight(PanelKind::Traces))
                .child(workspace.agent_view_bar_highlight(PanelKind::Traces))
        }
    }
    struct CachedTitle(Entity<ObservingTitle>);
    impl Render for CachedTitle {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone().cached(StyleRefinement::default().size_full()))
        }
    }

    #[gpui::test]
    fn host_highlight_appears_on_an_already_rendered_title_and_disappears(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            workspace.layout.open(PanelKind::Traces.primary(), true);
            workspace.live.follow_agent = false;
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, cx| {
                let title = cx.new(|cx| ObservingTitle {
                    _observe: cx.observe(&workspace, |_, _, cx| cx.notify()),
                    workspace,
                });
                CachedTitle(title)
            }
        });
        let rendered = |cx: &mut TestAppContext| cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            (window.debug_element_bounds("agent-view-highlight").is_some(),
                window.debug_element_bounds("agent-view-bar-highlight").is_some())
        }).unwrap();
        assert_eq!(rendered(cx), (false, false));
        workspace.update(cx, |workspace, cx| workspace.agent_updated_views(&[PanelKind::Traces], "bench watch", None, cx));
        cx.run_until_parked();
        assert_eq!(rendered(cx), (true, true), "The first host highlight must reach a title that is already drawn");
        cx.executor().advance_clock(HIGHLIGHT_DURATION);
        cx.run_until_parked();
        assert_eq!(rendered(cx), (false, false));
    }

    #[test]
    fn highlights_follow_shared_results_and_do_not_claim_reads_changed_unfollowed_views() {
        assert_eq!(affected_views(&observation(1, "recording.mark"), false), [PanelKind::Evidence, PanelKind::DebugTimeline].into());
        assert!(affected_views(&observation(1, "rtos.tasks"), false).contains(&PanelKind::CallStack));
        assert!(affected_views(&observation(1, "memory.read"), false).is_empty());
        assert!(affected_views(&observation(1, "stack.list"), true).contains(&PanelKind::Source));
        let mut activity = observation(1, "activity.stop");
        activity.data = serde_json::json!({"kind":"live_memory"});
        let views = affected_views(&activity, false);
        assert!(views.contains(&PanelKind::Traces));
        assert!(!views.contains(&PanelKind::PcSampling));
    }

    struct HighlightFixture(Entity<DebugWorkspace>, std::rc::Rc<std::cell::Cell<usize>>);
    impl Render for HighlightFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.1.clone();
            div().id("fixture-title").relative().w(sp(320.)).h(sp(28.)).flex().items_center()
                .child("Registers")
                .child(self.0.read(cx).agent_view_highlight(PanelKind::Registers))
                .child(div().id("fixture-control").debug_selector(|| "fixture-control".into())
                    .w(sp(24.)).h_full().child("×")
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)))
                .child(self.0.read(cx).agent_view_bar_highlight(PanelKind::Registers))
        }
    }

    #[gpui::test]
    fn title_highlight_renders_only_for_the_displayed_core_and_disappears(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            workspace.live.snapshot = snapshot();
            workspace.layout.open(PanelKind::Registers.primary(), true);
            workspace.presentations.ensure(PanelKind::Registers, &["application".into(), "worker".into()]);
            workspace.presentations.views.get_mut(&PanelKind::Registers).unwrap().selected = Some("worker".into());
            workspace.live.snapshot.agent_observations.push_back(Arc::new(observation(1, "run.step")));
            workspace.sync_agent_view_feedback(cx);
        });
        let clicks = std::rc::Rc::new(std::cell::Cell::new(0));
        let window = cx.add_window({
            let workspace = workspace.clone(); let clicks = clicks.clone();
            move |_, _| HighlightFixture(workspace, clicks)
        });
        let visible = |cx: &mut TestAppContext| cx.update_window(window.into(), |_, window, cx| {
            window.refresh(); window.draw(cx).clear(cx);
            let icon = window.debug_element_bounds("agent-view-highlight");
            let bar = window.debug_element_bounds("agent-view-bar-highlight");
            assert_eq!(icon.is_some(), bar.is_some());
            if let Some(bar) = bar { assert_eq!(bar.size.width, sp(320.)); }
            icon.is_some()
        }).unwrap();
        assert!(!visible(cx), "An application-core action must not flash the worker-core title");
        workspace.update(cx, |workspace, _| {
            workspace.presentations.views.get_mut(&PanelKind::Registers).unwrap().selected = Some("application".into());
        });
        assert!(visible(cx));
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let control = visual.update(|window, _| window.debug_element_bounds("fixture-control").unwrap());
        visual.simulate_click(control.center(), Default::default());
        assert_eq!(clicks.get(), 1, "The title wash must not intercept pane controls");
        cx.run_until_parked();
        cx.executor().advance_clock(HIGHLIGHT_DURATION);
        cx.run_until_parked();
        assert!(!visible(cx));
    }

    #[test]
    fn highlight_preference_survives_reload_and_old_layouts_default_on() {
        let mut workspace = DebugWorkspace::new();
        workspace.live.agent_feedback.enabled = false;
        let mut saved = serde_json::to_value(workspace.saved_layout()).unwrap();
        let mut restored = DebugWorkspace::new();
        restored.restore_layout(serde_json::from_value(saved.clone()).unwrap()).unwrap();
        assert!(!restored.live.agent_feedback.enabled);
        saved.as_object_mut().unwrap().remove("agent_highlights");
        restored.restore_layout(serde_json::from_value(saved).unwrap()).unwrap();
        assert!(restored.live.agent_feedback.enabled);
    }
}
