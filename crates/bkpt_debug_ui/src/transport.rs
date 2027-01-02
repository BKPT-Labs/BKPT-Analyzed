// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent transport chrome for both hosts. Availability comes from the runtime.
use crate::DebugWorkspace;
use bkpt_debug_model::{RunState, config::CoreRole};
use bkpt_debug_runtime::{Command, DebugActor, GroupAction, HandoffPhase, RunAction};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
};
use va_gpui_kit::theme::{Palette, alpha, mix, sp};

const BAR_H: f32 = 44.;

pub const TRANSPORT_ICON_SIZE: f32 = 12.;

pub(crate) fn transport_glyph(path: impl Into<SharedString>) -> Icon {
    Icon::default().path(path).with_size(sp(TRANSPORT_ICON_SIZE))
}

pub fn transport_icon_button(id: impl Into<ElementId>, path: impl Into<SharedString>) -> Button {
    let id = id.into();
    Button::new(id.clone())
        .ghost()
        .xsmall()
        .size(sp(24.))
        .p_0()
        .child(
            div()
                .debug_selector(move || format!("{id}-icon"))
                .flex_none()
                .size(sp(TRANSPORT_ICON_SIZE))
                .child(transport_glyph(path)),
        )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StartAction {
    #[default]
    Start,
    Attach,
    AttachHalted,
}
impl StartAction {
    fn action(self) -> &'static str {
        match self { Self::Start => "start", Self::Attach => "attach", Self::AttachHalted => "attach-halted" }
    }
    fn label(self) -> &'static str {
        match self { Self::Start => "Start", Self::Attach => "Attach", Self::AttachHalted => "Attach & halt" }
    }
    fn description(self) -> &'static str {
        match self {
            Self::Start => "Reset and stop at Run to",
            Self::Attach => "Attach without resetting or halting",
            Self::AttachHalted => "Attach and halt without resetting",
        }
    }
}

impl DebugWorkspace {
    pub fn debug_control(&mut self, action: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active() {
            return Err("Leave Recorded mode before controlling a target".into());
        }
        if matches!(action, "start" | "attach" | "attach-halted" | "disconnect") {
            return self.target_action(action, cx);
        }
        if action == "continue" && self.live.snapshot.connection.is_none() {
            return self.target_action("start", cx);
        }
        let role = self
            .presentations
            .views
            .get(&crate::PanelKind::Source)
            .and_then(|view| view.selected.clone())
            .or_else(|| self.live.single_core.clone())
            .ok_or("Select a core in the Code view first")?;
        let controls = self
            .live
            .snapshot
            .controls
            .cores
            .get(&role)
            .ok_or("Start or attach a debug session first")?;
        let (command, available) = match action {
            "continue" => (RunAction::Continue, &controls.continue_),
            "pause" => (RunAction::Pause, &controls.pause),
            "over" => (RunAction::StepOver, &controls.step_over),
            "into" => (RunAction::StepInto, &controls.step_into),
            "out" => (RunAction::StepOut, &controls.step_out),
            "instruction" => (RunAction::StepInstruction, &controls.step_instruction),
            _ => return Err("Unknown debug control".into()),
        };
        if !available.enabled {
            return Err(available
                .reason
                .clone()
                .unwrap_or_else(|| "Wait for the target to be ready".into()));
        }
        self.run_core(role, command, cx);
        Ok(())
    }

    pub fn show_debug_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.live.snapshot.record_error(error);
        cx.notify();
    }

    pub fn set_update_badge(&mut self, update: Option<(SharedString, &'static str)>, cx: &mut Context<Self>) {
        if self.update_badge != update {
            self.update_badge = update;
            cx.notify();
        }
    }

    pub(crate) fn update_button(&self, p: &Palette, cx: &App) -> Option<impl IntoElement + use<>> {
        let (version, url) = self.update_badge.clone()?;
        let (background, foreground, hover, active) = match p.kind {
            va_gpui_kit::theme::ThemeKind::Light => (0x1261cc, 0xffffff, 0x0e52af, 0x0b438f),
            _ => (0xffbd29, 0x251800, 0xffce5c, 0xefa411),
        };
        let style = ButtonCustomVariant::new(cx)
            .color(rgb(background).into()).foreground(rgb(foreground).into())
            .hover(rgb(hover).into()).active(rgb(active).into());
        Some(div().flex_none().child(
            Button::new("studio-update").custom(style).small().rounded(sp(14.))
                .px(sp(14.)).font_weight(FontWeight::SEMIBOLD).label("Update")
                .tooltip(format!("Studio {version} is available. Open the download page."))
                .on_click(move |_, _, cx| cx.open_url(url)),
        ))
    }

    pub(crate) fn transport(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.recordings.active() {
            return self.recording_transport(p, cx);
        }
        let snapshot = &self.live.snapshot;
        let bar = div()
            .id("debug-transport")
            .flex()
            .flex_wrap()
            .items_stretch()
            .flex_shrink_0()
            .min_h(sp(BAR_H))
            .bg(p.surface_2)
            .text_size(sp(11.));
        let roles = self.transport_roles();
        let multiple_cores = roles.len() > 1;
        // A group is as tall as its row, so its trailing border divides the bar edge to edge.
        let group = |id: &'static str| div().id(id).flex().flex_wrap().items_center()
            .max_w_full().min_h(sp(BAR_H)).px(sp(8.)).gap(sp(4.));
        let divider = || div().flex_shrink_0().w(sp(1.)).h(sp(18.)).mx(sp(4.))
            .bg(mix(p.text, p.surface_2, 0.3));
        let prepare = group("debug-prepare-tray").border_r_1().border_color(p.border)
            .child(self.architecture_choice("transport-target", true, p, cx))
            .child(self.core_choice("transport-core-choice", true, p, cx))
            .child(transport_icon_button("transport-targets", "icons/settings.svg")
                .tooltip("Project setup, debug targets and tools")
                .on_click(cx.listener(|this, _, _, cx| this.open_project_setup(cx))))
            .child(divider())
            .when_some(self.build_toolbar.as_ref(), |group, button| group.child(button()))
            .child(self.flash_menu(cx));
        let mut execution = group("debug-execution-tray").border_r_1().border_color(p.border)
            .child(self.start_control(&roles, p, cx))
            .child(divider());
        let mut all = div()
            .id("debug-session-actions")
            .debug_selector(|| "debug-session-actions".into())
            .flex()
            .items_center()
            .gap(sp(2.))
            .px(sp(6.))
            .h(sp(28.))
            .when(multiple_cores, |group| {
                group
                    .child(
                        div()
                            .id("debug-all-label")
                            .debug_selector(|| "debug-all-label".into())
                            .text_color(p.text_dim)
                            .child("All"),
                    )
            });
        for (action, icon, available) in [
            (GroupAction::Continue, "debug_continue", &snapshot.controls.continue_all),
            (GroupAction::Pause, "debug_pause", &snapshot.controls.pause_all),
        ]
        .into_iter()
        .filter(|_| multiple_cores)
        {
            let verb = match action {
                GroupAction::Continue => "Continue all halted cores",
                GroupAction::Pause => "Pause all running cores",
            };
            all = all.child(
                transport_icon_button(SharedString::from(format!("group-{action:?}")), format!("icons/{icon}.svg"))
                    .disabled(snapshot.connection.is_none() || !available.enabled)
                    .when(
                        self.live
                            .watch_controls
                            .as_ref()
                            .is_some_and(|(_, c)| match action {
                                GroupAction::Continue => c.continue_all.enabled,
                                GroupAction::Pause => c.pause_all.enabled,
                            }),
                        |b| b.text_color(p.text),
                    )
                    .tooltip(available.reason.as_ref().map_or_else(|| verb.into(), |reason| format!("{verb}: {reason}")))
                    .on_click(cx.listener(move |this, _, _, cx| this.run_group(action, cx))),
            );
        }
        all = all.when(multiple_cores, |all| {
            all.child(
                transport_icon_button("restart-target", "icons/arrow_circle.svg")
                    .disabled(true)
                    .tooltip(snapshot.controls.restart.reason.clone().unwrap_or_else(|| {
                        "Restart is not available in this Toolkit adapter".into()
                    })),
            )
        });
        let cleanup = self.live.setup.as_ref().map_or("End session", |s| {
            if s.local.hardware.leave_halted {
                "End session and leave cores halted"
            } else {
                "End session and resume cores"
            }
        });
        all = all.child(
            transport_icon_button("end-debug-session", "icons/stop.svg")
                .tooltip(cleanup)
                .when_some(cx.build_action("bkpt::Stop", None).ok(), |button, action| {
                    button.tooltip_with_action(cleanup, action.as_ref(), Some("Workspace"))
                })
                .disabled((snapshot.connection.is_none() && !(snapshot.debug_probe_reserved && snapshot.phase == bkpt_debug_runtime::Phase::Failed)) || snapshot.control.can_end(&DebugActor::Human).is_err()
                    || (snapshot.busy.is_some() && snapshot.control.driver == DebugActor::Human
                        && snapshot.control.phase == HandoffPhase::Ready))
                .when(self.live.watch_controls.is_some(), |b| b.text_color(p.text))
                .on_click(cx.listener(|this, _, _, cx| this.command(Command::Disconnect, cx))),
        );
        let middle = roles.len().div_ceil(2);
        for role in &roles[..middle] {
            execution = execution.child(self.core_transport(role.clone(), p, cx));
        }
        execution = execution
            .when(!roles.is_empty(), |execution| execution.child(divider()))
            .child(all)
            .when(multiple_cores, |execution| execution.child(divider()));
        for role in &roles[middle..] {
            execution = execution.child(self.core_transport(role.clone(), p, cx));
        }
        // The host's tools pad and divide themselves and draw nothing while they
        // are switched off. Every part on the right brings the line at its left.
        let controls = div()
            .id("debug-transport-controls").debug_selector(|| "debug-transport-controls".into())
            .flex().flex_wrap().items_stretch().flex_1().min_w_0()
            .child(prepare)
            .child(execution)
            .child(div().flex_1().min_w(sp(8.)).when_some(self.update_button(p, cx), |space, button| {
                space.flex().flex_auto().flex_shrink_0().px(sp(5.)).items_center()
                    .justify_center().min_h(sp(BAR_H)).child(button)
            }))
            .children(self.transport_tools.clone().map(|tools| {
                div().id("debug-host-tools").flex().items_stretch().max_w_full().min_h(sp(BAR_H)).child(tools)
            }));
        // What the activity row shows of a connected session, right of the
        // chat badges.
        // The badges take only the room left over, so they give way first;
        // when even the session controls do not fit, they scroll rather
        // than being clipped, and stay reachable at any width.
        let mut collaboration = div()
            .id("debug-collaboration-session")
            .flex_shrink(1.)
            .min_w_0()
            .overflow_x_scroll()
            .flex()
            .flex_nowrap()
            .items_center()
            .gap(sp(6.));
        if snapshot.connection.is_some() {
            let control = &snapshot.control;
            let status = match control.phase {
                HandoffPhase::Draining => "Taking control…",
                HandoffPhase::Blocked => "Handoff needs attention",
                HandoffPhase::Ready => match control.driver {
                    DebugActor::Human => "You control debugging",
                    DebugActor::Agent(_) => "Agent controls debugging",
                },
            };
            collaboration = collaboration.child(div().flex_shrink(1.).min_w(sp(40.)).truncate().text_color(p.text_dim).child(status));
            if matches!(control.driver, DebugActor::Agent(_)) {
                collaboration = collaboration.child(Button::new("release-debug-agent")
                    .debug_selector(|| "release-debug-agent".into())
                    .ghost().xsmall().label("Take control")
                    .tooltip("Take control and keep each core in its current run state")
                    .on_click(cx.listener(|this, _, _, cx| this.command(Command::ReleaseAgent(None), cx))));
            }
            collaboration = collaboration.child(Button::new("debug-agent-activity").ghost().xsmall().label("Agent activity")
                    .on_click(cx.listener(|this, _, window, cx| this.open_agent_activity(window, cx))));
            if let Some(request) = &control.pending {
                let id = request.id;
                collaboration = collaboration.child(Button::new("grant-debug-agent")
                    .debug_selector(|| "grant-debug-agent".into())
                    .ghost().xsmall().label(if request.cleanup_only { "Allow creator to end" } else { "Give control" })
                    .tooltip(format!("Conversation {}: {}", request.conversation, request.reason))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let Some(runtime) = this.live.runtime.clone() else { return; };
                        let result = runtime.grant_agent_control(id);
                        cx.spawn(async move |this, cx| {
                            let result = match result {
                                Ok(reply) => reply.await.unwrap_or_else(|_| Err("Debugger closed during handoff".into())),
                                Err(error) => Err(error),
                            };
                            if let Err(error) = result {
                                this.update(cx, |this, cx| this.show_debug_error(error, cx)).ok();
                            }
                        }).detach();
                    })))
                    .child(Button::new("deny-debug-agent").ghost().xsmall().label("Deny")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(runtime) = &this.live.runtime {
                                if let Err(error) = runtime.deny_agent_control(id) { this.show_debug_error(error, cx); }
                            }
                        })));
            }
            if snapshot.needs_refresh || snapshot.controls.cores.values().any(|c| c.needs_refresh)
                || (snapshot.control.phase == HandoffPhase::Blocked && snapshot.control.driver == DebugActor::Human) {
                collaboration = collaboration.child(
                    Button::new("transport-refresh")
                        .ghost()
                        .xsmall()
                        .label("Refresh status")
                        .disabled(snapshot.busy.is_some())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.command(Command::RefreshStatus, cx)),
                        ),
                );
            }
        }
        let bar = bar.child(controls)
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_stretch()
                .when(cfg!(debug_assertions), |toolbar| toolbar.child(div().flex().items_center().px(sp(8.)).border_l_1().border_color(p.border).child(
                    toolbar_button("transport-performance", "Perf", "bkpt-component/chart-pie", p)
                        .tooltip(
                            "Performance overlay: frame cost, input latency and debugger workload",
                        )
                        .when(self.perf.enabled(), |button| button.text_color(p.accent))
                        .on_click(
                            cx.listener(|_, _, _, cx| {
                                cx.emit(crate::DebugEvent::TogglePerformance)
                            }),
                        ),
                )))
                .child(self.layout_controls(p, cx)),
        )
        .into_any_element();
        // The activity row: always there at one height, between the
        // toolbar and the panels, so a badge coming or going moves nothing.
        // Chat badges from the left, clipped when there are too many; the
        // session's handoff controls at the right.
        let activity = div()
            .id("debug-collaboration")
            .debug_selector(|| "debug-collaboration".into())
            .flex_shrink_0()
            .h(sp(28.))
            .flex()
            .flex_nowrap()
            .items_center()
            .gap(sp(8.))
            .px(sp(8.))
            .overflow_hidden()
            .bg(p.surface_2)
            .border_t_1()
            .border_color(p.border)
            .text_size(sp(11.))
            .child(div().flex_1().min_w_0().h_full().overflow_hidden().children(self.agent_strip()))
            .child(collaboration);
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .child(bar)
            .child(activity)
            .into_any_element()
    }
    /// "Follow agent" in the views menu: follow the agent's core, source
    /// and frame. Saved for this project.
    pub(crate) fn toggle_follow_agent(&mut self, cx: &mut Context<Self>) {
        self.live.follow_agent = !self.live.follow_agent;
        self.live.followed_observation = None;
        self.follow_agent_observation(cx);
        self.save_layout();
        cx.notify();
    }

    /// "AI highlights" in the views menu. Saved for this project.
    pub(crate) fn toggle_agent_highlights(&mut self, cx: &mut Context<Self>) {
        self.live.agent_feedback.enabled = !self.live.agent_feedback.enabled;
        self.live.agent_feedback.clear();
        if let Some(strip) = self.agent_strip() {
            let moving = self.live.agent_feedback.enabled;
            strip.update(cx, |strip, cx| {
                strip.moving = moving;
                strip.sync_ticker(cx);
                cx.notify();
            });
        }
        self.save_layout();
        cx.notify();
    }

    fn transport_roles(&self) -> Vec<CoreRole> {
        self.live.setup.as_ref().map(|setup| setup.session.cores.iter()
            .filter(|core| self.live.snapshot.connection.as_ref().map_or_else(
                || self.live.single_core.as_ref().is_none_or(|role| role == &core.role),
                |connection| connection.cores().contains_key(&core.role)))
            .map(|core| core.role.clone()).collect())
            .unwrap_or_else(|| self.live.snapshot.connection.as_ref()
                .map(|connection| connection.cores().keys().cloned().collect()).unwrap_or_default())
    }

    /// Start is the bar's primary action. Its face names what pressing it does:
    /// the mode, where a reset will stop, and whether the session is recorded.
    fn start_control(&self, roles: &[CoreRole], p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let blocker = self.session_blocker();
        let ready = blocker.is_none();
        let selected = self.live.start_action;
        let run_to = match roles {
            [role] if selected == StartAction::Start => self.run_to_destination(role).map(|run| run.symbol.clone()),
            _ => None,
        };
        let recording = self.session_recording(cx);
        let tint = if ready { p.accent } else { p.text_dim };
        div().id("transport-start-group").flex().items_center().flex_shrink_0()
            .rounded(sp(va_gpui_kit::theme::R_MD)).border_1()
            .border_color(alpha(tint, 0.38)).bg(alpha(tint, 0.12))
            .child(Button::new("transport-start").small().ghost().text_color(tint)
                .icon(Icon::default().path("icons/debug.svg"))
                .label(selected.label())
                .when_some(run_to, |button, symbol| button.child(
                    div().max_w(sp(120.)).truncate().text_color(p.text_dim).child(format!("→ {symbol}"))))
                .when(recording.on, |button| button.child(
                    div().flex_shrink_0().size(sp(7.)).rounded_full().bg(p.err)))
                .disabled(!ready)
                .tooltip(blocker.unwrap_or_else(|| format!("Debug: {}{}", selected.description(),
                    if recording.on { "; this session is recorded" } else { "" })))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Err(error) = this.target_action(this.live.start_action.action(), cx) {
                        this.live.snapshot.record_error(error); cx.notify();
                    }
                })))
            .child(div().flex_shrink_0().w(sp(1.)).h(sp(16.)).bg(alpha(tint, 0.38)))
            .child(self.start_options(recording.error, p, cx))
            .into_any_element()
    }

    fn start_options(&self, recording_error: Option<String>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        Button::new("transport-start-options").ghost().xsmall()
            .icon(IconName::ChevronDown)
            .when(recording_error.is_some(), |button| button.text_color(p.err))
            .tooltip(recording_error.map(|error| format!("Recording settings: {error}"))
                .unwrap_or_else(|| "Start mode, Run to and session recording".into()))
            .dropdown_menu(move |mut menu, window, cx| {
                let Some(view) = owner.upgrade() else { return menu; };
                // A project with many cores must still reach the recording items.
                menu = menu.scrollable(true);
                // Closing the menu hands focus back to its previous owner, so a dialog
                // opened from here restores focus to something still on screen.
                if let Some(focused) = window.focused(cx) { menu = menu.action_context(focused); }
                let view = view.read(cx);
                let selected = view.live.start_action;
                let session_open = view.live.snapshot.connection.is_some() || view.live.snapshot.busy.is_some();
                menu = menu.label("Start mode");
                for mode in [StartAction::Start, StartAction::Attach, StartAction::AttachHalted] {
                    let owner = owner.clone();
                    menu = menu.item(PopupMenuItem::element(move |_, _| {
                        div().debug_selector(move || format!("transport-mode-{}", mode.action()))
                            .child(format!("{} · {}", mode.label(), mode.description()))
                    }).checked(mode == selected).disabled(session_open).on_click(move |_, _, cx| {
                        if let Err(error) = owner.update(cx, |this, cx| {
                            let snapshot = &this.live.snapshot;
                            if snapshot.connection.is_some() || snapshot.busy.is_some() { return; }
                            this.live.start_action = mode;
                            cx.notify();
                        }) { log::debug!("Start mode menu closed with workspace: {error}"); }
                    }));
                }
                let roles = view.transport_roles();
                let run_to_blocker = view.run_to_edit_blocker();
                menu = menu.separator().label(run_to_blocker.as_ref()
                    .map_or_else(|| "Run to".to_owned(), |reason| format!("Run to · {reason}")));
                for role in &roles {
                    let destination = view.run_to_destination(role).map_or_else(
                        || "Choose a function…".to_owned(),
                        |run| format!("{}:{}…", run.image_id.0, run.symbol));
                    let title = if roles.len() > 1 { format!("{} · {destination}", view.core_label(role)) } else { destination };
                    let (owner, role) = (owner.clone(), role.clone());
                    let selector = format!("transport-{}-set-run-to", role.0);
                    menu = menu.item(PopupMenuItem::element(move |_, _| {
                        let selector = selector.clone();
                        div().debug_selector(move || selector.clone()).child(title.clone())
                    }).disabled(run_to_blocker.is_some()).on_click(move |_, window, cx| {
                        // Deferred until the menu has closed and returned focus.
                        let (owner, role) = (owner.clone(), role.clone());
                        window.defer(cx, move |window, cx| {
                            if let Err(error) = owner.update(cx, |this, cx| this.run_to_picker(role, window, cx)) {
                                log::debug!("Run to menu closed with workspace: {error}");
                            }
                        });
                    }));
                }
                let recording = view.session_recording(cx);
                menu = menu.separator().label(if view.live.snapshot.connection.is_some() {
                    "Session recording · change it before starting a session"
                } else {
                    "Session recording"
                });
                let toggle_owner = owner.clone();
                menu = menu.item(PopupMenuItem::element(|_, _| {
                    div().debug_selector(|| "transport-recording-switch".into()).child("Record debug sessions")
                }).checked(recording.on).disabled(recording.locked).on_click(move |_, window, cx| {
                    if let Err(error) = toggle_owner.update(cx, |this, cx| this.toggle_session_recording(window, cx)) {
                        log::debug!("Recording menu closed with workspace: {error}");
                    }
                }));
                let options_owner = owner.clone();
                menu.item(PopupMenuItem::element(|_, _| {
                    div().debug_selector(|| "transport-recording".into()).child("Recording options…")
                }).disabled(!recording.configurable).on_click(move |_, window, cx| {
                    let options_owner = options_owner.clone();
                    window.defer(cx, move |window, cx| {
                        if let Err(error) = options_owner.update(cx, |this, cx| this.open_recording_settings(window, cx)) {
                            log::debug!("Recording menu closed with workspace: {error}");
                        }
                    });
                }))
            }).into_any_element()
    }

    pub(crate) fn run_group(&mut self, action: GroupAction, cx: &mut Context<Self>) {
        let roles = self
            .live
            .snapshot
            .controls
            .cores
            .iter()
            .filter(|(_, core)| match action {
                GroupAction::Continue => core.continue_.enabled,
                GroupAction::Pause => core.pause.enabled,
            })
            .map(|(role, _)| role.clone())
            .collect::<Vec<_>>();
        for (id, input) in &self.live.inputs {
            if roles.contains(&input.selection.core_role) {
                self.live.intents.hide(*id);
                if let Some(pane) = self.live.registers.get(id) {
                    self.live.intents.hide(pane.secondary);
                }
            }
        }
        self.live
            .snapshot
            .panels
            .retain(|_, panel| !roles.contains(&panel.selection().core_role));
        self.command(Command::RunGroup(action), cx);
    }
    fn core_transport(&self, role: CoreRole, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let snapshot = &self.live.snapshot;
        let idle_controls = bkpt_debug_runtime::CoreControls { status: "idle".into(), ..Default::default() };
        let controls = snapshot.connection.as_ref().and_then(|_| snapshot.controls.cores.get(&role)).unwrap_or(&idle_controls);
        let running = snapshot
            .connection
            .as_ref()
            .and_then(|c| c.cores().get(&role))
            .is_some_and(|c| c.state == RunState::Running);
        let halted = snapshot.connection.as_ref().and_then(|c| c.cores().get(&role))
            .is_some_and(|c| c.state == RunState::Halted);
        let tone = if running { p.ok } else if halted { p.warn } else { p.text_dim };
        let status = if controls.pending.is_some() { "working" } else { controls.status.as_str() };
        let (label, detail) = match status {
            "waiting-for-boot" => ("Boot wait", "Waiting for firmware to release this core from boot hold."),
            "reset-held" => ("Reset held", "This core is held in reset."),
            other => (other, other),
        };
        let detail = format!("{} · {detail}", self.core_label(&role));
        let status_id = format!("transport-{}-status", role.0);
        let mut group =
            div()
                .flex()
                .flex_wrap()
                .max_w_full()
                .items_center()
                .gap(sp(1.))
                .px(sp(4.))
                .min_h(sp(28.))
                .when(snapshot.connection.is_none(), |group| group.text_color(p.text_dim))
                .child(div().flex_shrink_0().size(sp(7.)).rounded_full().bg(tone))
                .child(
                    div()
                        .px(sp(4.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.core_label(&role)),
                )
                .child(div().id(SharedString::from(status_id.clone()))
                    .debug_selector(move || status_id.clone())
                    .flex_none().w(sp(76.)).pr(sp(4.)).truncate().text_color(tone)
                    .child(label.to_owned())
                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(detail.clone()).build(window, cx)));
        let toggle = if running {
            ("debug_pause", "Pause", "bkpt::Pause", RunAction::Pause, &controls.pause)
        } else {
            ("debug_continue", "Continue", "bkpt::Continue", RunAction::Continue, &controls.continue_)
        };
        for (icon, name, key_action, action, available) in [
            toggle,
            ("debug_step_over", "Step over", "bkpt::StepOver", RunAction::StepOver, &controls.step_over),
            ("debug_step_into", "Step into", "bkpt::StepInto", RunAction::StepInto, &controls.step_into),
            ("debug_step_out", "Step out", "bkpt::StepOut", RunAction::StepOut, &controls.step_out),
            (
                "forward_arrow",
                "Step instruction",
                "bkpt::StepInstruction",
                RunAction::StepInstruction,
                &controls.step_instruction,
            ),
        ] {
            let role = role.clone();
            let tooltip = format!("{} · {name}{}", self.core_label(&role),
                available.reason.as_ref().map_or(String::new(), |reason| format!("\n{reason}")));
            group = group.child(
                transport_icon_button(SharedString::from(format!("transport-{}-{name}", role.0)), format!("icons/{icon}.svg"))
                    .tooltip(tooltip.clone())
                    .when_some(cx.build_action(key_action, None).ok(), |button, action| {
                        button.tooltip_with_action(tooltip, action.as_ref(), Some("Workspace"))
                    })
                    .disabled(snapshot.connection.is_none() || !available.enabled)
                    .when(
                        self.live
                            .watch_controls
                            .as_ref()
                            .and_then(|(_, c)| c.cores.get(&role))
                            .is_some_and(|c| match action {
                                RunAction::Continue => c.continue_.enabled,
                                RunAction::Pause => c.pause.enabled,
                                RunAction::StepOver => c.step_over.enabled,
                                RunAction::StepInto => c.step_into.enabled,
                                RunAction::StepOut => c.step_out.enabled,
                                RunAction::StepInstruction => c.step_instruction.enabled,
                                RunAction::RunTo { .. } => c.run_to.enabled,
                            }),
                        |b| b.text_color(p.text),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_core(role.clone(), action.clone(), cx)
                    })),
            );
        }
        if let Some(destination) = self
            .live
            .setup
            .as_ref()
            .and_then(|s| s.session.core(&role))
            .and_then(|core| core.run_to.as_ref())
        {
            let action = RunAction::RunTo {
                image: destination.image_id.0.clone(),
                symbol: destination.symbol.clone(),
            };
            let role = role.clone();
            group = group.child(
                transport_icon_button(SharedString::from(format!("transport-{}-run-to", role.0)), "icons/arrow_down_right.svg")
                    .tooltip(format!("Run to {}:{}{}", destination.image_id.0, destination.symbol,
                        controls.run_to.reason.as_ref().map_or(String::new(), |reason| format!("\n{reason}"))))
                    .disabled(!controls.run_to.enabled)
                    .when(
                        self.live
                            .watch_controls
                            .as_ref()
                            .and_then(|(_, c)| c.cores.get(&role))
                            .is_some_and(|c| c.run_to.enabled),
                        |b| b.text_color(p.text),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_core(role.clone(), action.clone(), cx)
                    })),
            );
        }
        if let Some(reason) = &controls.error {
            group = group.child(
                Button::new(SharedString::from(format!("control-error-{}", role.0)))
                    .ghost()
                    .xsmall()
                    .label("!")
                    .text_color(p.err)
                    .tooltip(reason.clone()),
            );
        }
        group.into_any_element()
    }
}

fn toolbar_button(id: &'static str, label: &'static str, icon: &'static str, p: &Palette) -> Button {
    Button::new(id).ghost().xsmall().label(label)
        .icon(Icon::default().path(format!("icons/{icon}.svg")))
        .border_1().border_color(p.border).rounded(sp(4.))
}

#[cfg(test)]
mod tests {
    use super::{DebugWorkspace, StartAction};
    use bkpt_debug_model::config::CoreRole;
    use gpui::{prelude::*, div, px, App, AppContext, Context, Entity, IntoElement, MouseButton,
        MouseDownEvent, MouseUpEvent, PlatformInput, Render, TestAppContext, Window};

    struct ToolbarView(Entity<DebugWorkspace>, f32);
    impl Render for ToolbarView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let toolbar = self.0.update(cx, |workspace, cx| workspace.transport(&va_gpui_kit::theme::current_palette(cx), cx));
            div().w(px(self.1)).h(px(400.)).child(toolbar)
        }
    }

    fn click(window: &mut Window, cx: &mut App, selector: &str) {
        window.refresh(); window.draw(cx).clear(cx);
        let position = window.debug_element_bounds(selector).unwrap_or_else(|| panic!("Missing control: {selector}")).center();
        window.simulate_mouse_move(position, cx);
        window.simulate_input(PlatformInput::MouseDown(MouseDownEvent {
            position, button: MouseButton::Left, click_count: 1, ..Default::default()
        }), cx);
        window.simulate_input(PlatformInput::MouseUp(MouseUpEvent {
            position, button: MouseButton::Left, click_count: 1, ..Default::default()
        }), cx);
        window.refresh(); window.draw(cx).clear(cx);
    }

    #[gpui::test]
    fn studio_update_opens_downloads_from_live_and_replay_controls(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        let downloads = "https://bkptlabs.com/analyzed#download";
        for replay in [false, true] {
            for width in [400., 920., 1400.] {
                workspace.update(cx, |workspace, cx| {
                    workspace.recordings.path = replay.then(|| "session.sqlite".into());
                    workspace.set_update_badge(Some(("0.2.0".into(), downloads)), cx);
                });
                let content = cx.new(|_| ToolbarView(workspace.clone(), width));
                let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
                cx.update_window(window.into(), |_, window, cx| {
                    cx.open_url("about:blank");
                    click(window, cx, "studio-update");
                    let badge = window.debug_element_bounds("studio-update").expect("Update");
                    assert!(badge.left() >= px(0.) && badge.right() <= px(width));
                    if width > 1000. {
                        assert!(badge.center().x > px(width * 0.3) && badge.center().x < px(width * 0.7), "{badge:?}");
                    }
                    let views = window.debug_element_bounds("debug-layout-trigger").expect("Views");
                    assert!(!badge.intersects(&views));
                    if !replay {
                        let actions = window.debug_element_bounds("debug-session-actions").expect("Actions");
                        assert!(!badge.intersects(&actions));
                    }
                    workspace.update(cx, |workspace, cx| workspace.set_update_badge(None, cx));
                    window.refresh();
                    window.draw(cx).clear(cx);
                    assert!(window.debug_element_bounds("studio-update").is_none());
                }).expect("render toolbar");
                assert_eq!(cx.opened_url().as_deref(), Some(downloads));
            }
        }
    }

    #[gpui::test]
    fn a_narrow_dock_keeps_its_host_tools_inside_the_transport(cx: &mut TestAppContext) {
        struct HostTools;
        impl Render for HostTools {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().debug_selector(|| "test-host-tools".into())
                    .flex_shrink_0().w(px(390.)).max_w_full().h(px(36.))
            }
        }

        cx.update(gpui_component::init);
        let tools = cx.new(|_| HostTools);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let mut second = setup.session.cores[0].clone();
            second.role = "worker".into();
            second.label = "Worker".into();
            setup.session.cores.push(second);
            workspace.live.setup = Some(setup);
            workspace.set_transport_tools(tools.into(), cx);
        });
        for width in [920., 400.] {
            let content = cx.new(|_| ToolbarView(workspace.clone(), width));
            let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let tray = window.debug_element_bounds("debug-transport-controls").unwrap();
                let tools = window.debug_element_bounds("test-host-tools").unwrap();
                let picker = window.debug_element_bounds("debug-layout-trigger").unwrap();
                let modes = window.debug_element_bounds("workspace-modes").unwrap();
                assert!(!tray.intersects(&modes) && modes.right() < picker.left(), "the layouts are left of Views");
                assert_eq!(tray.intersect(&tools), tools, "the tools are wholly inside the tray");
                assert!(!tray.intersects(&picker) && picker.right() <= px(width));
            }).unwrap();
        }
    }

    #[gpui::test]
    fn selecting_start_mode_never_launches_and_idle_controls_are_inert(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let executable = std::env::current_exe().unwrap();
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            setup.app_toolkit = Some(executable.clone());
            let binding = setup.local.cores.entry("application".into()).or_default();
            binding.endpoint = Some("ap0:0xe000e000".into());
            binding.cpuid = Some(0x410fc241);
            binding.image_paths.insert("app".into(), executable.to_string_lossy().into_owned());
            workspace.live.file_readiness.found = crate::readiness::inspect_files(&setup);
            workspace.live.setup = Some(setup);
            assert!(workspace.session_blocker().is_none());
        });
        let content = cx.new(|_| ToolbarView(workspace.clone(), 1800.));
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
        for mode in [StartAction::Attach, StartAction::AttachHalted, StartAction::Start, StartAction::Attach] {
            cx.update_window(window.into(), |_, window, cx| click(window, cx, "transport-start-options")).unwrap();
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| click(window, cx, &format!("transport-mode-{}", mode.action()))).unwrap();
            cx.run_until_parked();
            workspace.read_with(cx, |workspace, _| {
                let state = &workspace.live;
                assert_eq!(state.start_action, mode);
                assert!(state.snapshot.error.is_none(), "Selecting a mode must not attempt to connect");
                assert!(!state.saving && !state.session_saving);
                assert!(state.snapshot.connection.is_none());
            });
        }
        cx.update_window(window.into(), |_, window, cx| {
            for selector in ["transport-application-Continue", "transport-application-Step over",
                "transport-application-Step into", "transport-application-Step out",
                "transport-application-Step instruction", "end-debug-session"] {
                click(window, cx, selector);
                assert!(workspace.read(cx).live.snapshot.error.is_none(), "Idle controls must be disabled");
            }
            click(window, cx, "transport-start");
            let state = &workspace.read(cx).live;
            assert!(state.session_saving, "The bug button must attempt the selected action");
            assert_eq!(state.snapshot.error.as_deref(), Some("Debug workspace is not ready"));
        }).unwrap();
    }

    #[gpui::test]
    fn agent_view_preferences_work_before_attach_without_requesting_control(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            assert!(workspace.live.follow_agent, "New state follows the agent");
            workspace.live.follow_agent = false;
        });
        let content = cx.new(|_| ToolbarView(workspace.clone(), 1800.));
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
        cx.update_window(window.into(), |_, window, cx| {
            // The two choices live in the views menu, beside Styling.
            click(window, cx, "debug-layout-trigger");
            click(window, cx, "follow-debug-agent");
            click(window, cx, "debug-agent-highlights");
            let workspace = workspace.read(cx);
            assert!(workspace.live.follow_agent);
            assert!(!workspace.live.agent_feedback.enabled);
            assert!(workspace.live.runtime.is_none());
            assert!(workspace.live.snapshot.connection.is_none());
            assert!(workspace.live.snapshot.control.pending.is_none());
            assert!(workspace.live.snapshot.error.is_none());
            assert!(window.debug_element_bounds("release-debug-agent").is_none());
            assert!(window.debug_element_bounds("grant-debug-agent").is_none());
            let mut restored = DebugWorkspace::new();
            restored.restore_layout(workspace.saved_layout()).unwrap();
            assert!(restored.live.follow_agent);
            assert!(!restored.live.agent_feedback.enabled);
            let mut old = serde_json::to_value(workspace.saved_layout()).unwrap();
            old.as_object_mut().unwrap().remove("follow_agent");
            restored.restore_layout(serde_json::from_value(old).unwrap()).unwrap();
            assert!(!restored.live.follow_agent, "Old layouts must not opt into automatic navigation");
        }).unwrap();
    }

    #[gpui::test]
    fn recording_switch_saves_next_session_without_clearing_retained_samples(cx: &mut TestAppContext) {
        use bkpt_debug_runtime::{EventKind, JournalEvent, app_settings::AppSettings, config::Setup};
        cx.update(gpui_component::init);
        let root = std::env::temp_dir().join(format!("bkpt-toolbar-recording-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("settings.json");
        let executable = std::env::current_exe().unwrap();
        AppSettings::save_paths(&path, executable.to_str().unwrap(), Default::default()).unwrap();
        AppSettings::save_recording_options(&path, false, true, true, true).unwrap();
        let workspace = cx.new(|cx| {
            let mut workspace = DebugWorkspace::new();
            workspace.configure_app_settings(path.clone(), cx);
            let mut setup = Setup::draft(root.clone());
            setup.app_toolkit = Some(executable.clone());
            setup.record_full_stack_frames = true;
            setup.record_rtos_tasks = true;
            setup.record_instruction_trace = true;
            workspace.live.setup = Some(setup);
            workspace.live.generation = 42;
            let mut event = JournalEvent::new(EventKind::Pc, "retained_function", "sample", Default::default());
            event.pc = Some(serde_json::from_value(serde_json::json!({
                "pc":"0x100", "count":17, "source":{"file":"main.c","line":7}
            })).unwrap());
            workspace.live.snapshot.pc_profiles.record(event);
            workspace
        });
        let content = cx.new(|_| ToolbarView(workspace.clone(), 1800.));
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
        for enabled in [true, false] {
            cx.update_window(window.into(), |_, window, cx| click(window, cx, "transport-start-options")).unwrap();
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| click(window, cx, "transport-recording-switch")).unwrap();
            cx.run_until_parked();
            let saved = AppSettings::load(&path).unwrap();
            assert_eq!(saved.record_sessions, enabled);
            assert!(saved.record_full_stack_frames && saved.record_rtos_tasks && saved.record_instruction_trace);
            assert_eq!(saved.toolkit_path, Some(executable.clone()));
            workspace.update(cx, |workspace, cx| {
                assert!(!workspace.apply_app_settings(cx), "Recording preferences must not replace the runtime receiver");
                assert_eq!(workspace.live.setup.as_ref().unwrap().record_sessions, enabled);
                assert_eq!(workspace.live.generation, 42);
                let snapshot = &workspace.live.snapshot;
                assert!(snapshot.connection.is_none() && snapshot.error.is_none());
                assert!(!workspace.live.session_saving);
                assert_eq!(snapshot.pc_profiles.rows().next().unwrap().samples, 17);
                assert_eq!(*snapshot.pc_profiles.lines().next().unwrap().1, 17);
            });
        }
        workspace.update(cx, |workspace, _| workspace.live.session_saving = true);
        cx.update_window(window.into(), |_, window, cx| click(window, cx, "transport-start-options")).unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| click(window, cx, "transport-recording-switch")).unwrap();
        cx.run_until_parked();
        assert!(!AppSettings::load(&path).unwrap().record_sessions, "Do not change options during session start");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn idle_multicore_toolbar_retains_both_core_controls(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let mut second = setup.session.cores[0].clone();
            second.role = "worker".into(); second.label = "Worker".into();
            setup.session.cores.push(second);
            workspace.live.setup = Some(setup);
        });
        let content = cx.new(|_| ToolbarView(workspace.clone(), 1800.));
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
        cx.update_window(window.into(), |_, window, cx| {
            for selector in ["transport-application-Continue", "transport-worker-Continue", "group-Continue", "group-Pause"] {
                click(window, cx, selector);
                assert!(workspace.read(cx).live.snapshot.error.is_none());
            }
            assert_eq!(workspace.read(cx).transport_roles(), vec![CoreRole::from("application"), CoreRole::from("worker")]);
        }).unwrap();
    }
}
