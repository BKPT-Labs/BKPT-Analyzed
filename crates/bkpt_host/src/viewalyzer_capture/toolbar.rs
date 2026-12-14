// SPDX-License-Identifier: GPL-3.0-or-later
//! Window-local dock state paired with project-owned capture controls.
use super::{debug_feed::DebugSession, CaptureControls, ShowLog, ShowTraces, ShowTimeline};
use bkpt_debug_ui::{DebugWorkspace, PanelKind, TRANSPORT_ICON_SIZE, ViewAlyzerTools, transport_icon_button};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Icon, Selectable, Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
};
use va_gpui_kit::theme::{alpha, sp};
use va_presentation::topbar;

pub(crate) struct CaptureToolbar {
    capture: Entity<CaptureControls>,
    dock: WeakEntity<DebugWorkspace>,
    open: [bool; 3],
    held: bool,
    role: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl CaptureToolbar {
    pub(super) fn capture_id(&self) -> EntityId { self.capture.entity_id() }
    fn open_views(dock: &DebugWorkspace) -> [bool; 3] {
        [
            dock.panel_is_open(PanelKind::ViewAlyzerTraces),
            dock.panel_is_open(PanelKind::ViewAlyzerLog),
            dock.panel_is_open(PanelKind::ViewAlyzerTimeline),
        ]
    }

    pub(crate) fn new(
        capture: Entity<CaptureControls>,
        role: Option<String>,
        sources: &Entity<super::CaptureSources>,
        settings: Option<Entity<CaptureControls>>,
        dock: &Entity<DebugWorkspace>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let chart = capture.read(cx).session.clone();
        let held = chart.read(cx).is_held();
        let mut subscriptions = vec![
            cx.observe(&chart, |this, chart, cx| {
                let held = chart.read(cx).is_held();
                if this.held != held {
                    this.held = held;
                    cx.notify();
                }
            }),
            cx.observe_global::<ViewAlyzerTools>(move |this, cx| {
                if let Some(dock) = this.dock.upgrade() {this.sync_debug(&dock, window, cx);}
                cx.notify();
            }),
            cx.observe(&capture, move |this, _, cx| {
                if let Some(dock) = this.dock.upgrade() {this.sync_debug(&dock, window, cx);}
                cx.notify();
            }),
            cx.observe(dock, move |this, dock, cx| {
                this.sync_debug(&dock, window, cx);
                let open = Self::open_views(dock.read(cx));
                if this.open != open {
                    this.open = open;
                    cx.notify();
                }
            }),
        ];
        subscriptions.push(cx.observe(sources, |_, _, cx| cx.notify()));
        if let Some(settings) = settings {
            subscriptions.push(cx.observe(&settings, |_, _, cx| cx.notify()));
        }
        Self {
            held,
            role,
            open: Self::open_views(dock.read(cx)),
            capture,
            dock: dock.downgrade(),
            _subscriptions: subscriptions,
        }
    }
    fn sync_debug(&self, dock: &Entity<DebugWorkspace>, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let capture = self.capture.read(cx);
        let workspace = dock.read(cx);
        let snapshot = workspace.snapshot();
        let replay_enabled = snapshot.recorded_mode && self.role.is_none()
            && ViewAlyzerTools::enabled(cx) && ViewAlyzerTools::configured_for(self.capture.read(cx).root(), cx);
        if capture.replay_stop.is_some() && !replay_enabled {
            self.capture.update(cx, |c, cx| c.select_recorded_halt(None, Vec::new(), cx));
            return;
        }
        if self.role.is_none() && !snapshot.recorded_mode && workspace.recorder_cores().len() > 1 { return; }
        if self.role.is_some() && snapshot.recorded_mode { return; }
        if replay_enabled {
            // The regular chart is also the replay chart in single-core sessions.
            // Its capture completion notifies this toolbar when it can open a recording.
            if capture.stop_file.is_some() { return; }
            let stop=workspace.recorded_viewalyzer_stop().map(super::stop_history::Stop::from);
            if capture.replay_stop!=stop {
                let archives = capture.sources.as_ref().and_then(WeakEntity::upgrade)
                    .map(|sources| sources.read(cx).archive_finalizations(cx)).unwrap_or_default();
                self.capture.update(cx,|c,cx|c.select_recorded_halt(stop,archives,cx));
            }
            return;
        }
        if capture.debug_stop.is_some() && !capture.finalizing &&
            (!ViewAlyzerTools::enabled(cx) || (snapshot.connection.as_ref().is_some_and(|c| Some(c.session_id()) == capture.debug_session_id.as_deref()) && !workspace.recorder_enabled())) {
            self.capture.update(cx, |capture,cx| capture.stop(cx));
            return;
        }
        if capture.debug_stop.is_some() && !capture.finalizing && !capture.failed && capture.stream_error.is_none() {
            let status = match &self.role {
                Some(role) => snapshot.recorders.iter().find(|(key, _)| key.0 == *role).map(|(_, rec)| rec),
                None => snapshot.recorders.values().next(),
            };
            let guidance = status.and_then(|rec| match rec.observation.as_str() {
                "waiting_for_checkpoint" if capture.last_halt.is_some() => Some("Refreshing trace metadata. If halted, continue so the firmware can acknowledge it."),
                "waiting_for_checkpoint" => Some("Waiting for a firmware checkpoint. If halted, continue to start collecting trace."),
                "awaiting_firmware" => Some("Waiting for the firmware checkpoint. Pause to collect the trace."),
                "searching" => Some("Waiting for the RAM recorder. Run past VA_Init and pause. Check the firmware transport and ELF if this persists."),
                "draining" | "armed" => Some("Collecting trace. Pause to view it."),
                _ => None,
            });
            if let Some(message) = guidance.filter(|message| *message != capture.message) {
                self.capture.update(cx, |c, cx| { c.message = message.into(); cx.notify(); });
            }
            return;
        }
        if !capture.debug_mode || capture.stop_file.is_some() || snapshot.recorded_mode
            || snapshot.phase != bkpt_debug_runtime::Phase::Attached || !workspace.recorder_enabled()
            || !ViewAlyzerTools::enabled(cx) || !ViewAlyzerTools::configured_for(self.capture.read(cx).root(), cx) { return; }
        let Some(connection) = snapshot.connection.as_ref() else {return};
        let id = connection.session_id();
        if capture.debug_session_id.as_deref() == Some(id) { return; }
        let Some((role, image, elf)) = workspace.recorder_target(self.role.as_deref()) else {return};
        let Some(core) = connection.cores().get(&role.as_str().into()) else { return };
        let wait = if snapshot.needs_refresh || !connection.synchronized() {
            Some(format!("Refresh debugger status to check {role}."))
        } else if core.state == bkpt_debug_model::RunState::Unknown {
            let observed = snapshot.controls.cores.get(&core.role).map(|c| c.status.as_str());
            Some(if observed == Some("waiting-for-boot") {
                format!("Waiting for {role} to boot. Capture will start automatically.")
            } else {
                format!("Capture armed for {role}. Debugger state: {}.", observed.unwrap_or("unknown"))
            })
        } else {
            snapshot.busy.as_ref().map(|action| format!("Waiting for the debugger: {action}."))
        };
        if let Some(message) = wait {
            if capture.message != message {
                self.capture.update(cx, |capture, cx| { capture.message = message; cx.notify(); });
            }
            return;
        }
        let Some(runtime) = workspace.debug_runtime() else {return};
        let session = DebugSession { runtime, epoch: snapshot.session_epoch,
            archive: snapshot.recording_directory.clone().map(|dir|
                super::stop_history::Writer::new(dir, core.endpoint.clone(), uuid::Uuid::new_v4())),
            role, image, elf, stop: Default::default() };
        let id = id.to_owned();
        self.capture.update(cx, |capture, cx| {
            capture.debug_session_id = Some(id);
            capture.start_session(Some(window), None, Some(session), None, cx);
        });
    }

    fn toggle(&mut self, kind: PanelKind, window: &mut Window, cx: &mut Context<Self>) {
        let open = match kind {
            PanelKind::ViewAlyzerTraces => self.open[0],
            PanelKind::ViewAlyzerLog => self.open[1],
            PanelKind::ViewAlyzerTimeline => self.open[2],
            _ => return,
        };
        if open {
            if let Err(error) = self.dock.update(cx, |dock, cx| {
                dock.close_panel(kind.primary(), cx);
            }) {
                log::debug!("Capture toolbar dock closed: {error}");
            }
        } else {
            self.capture.update(cx, |_, cx| match kind {
                PanelKind::ViewAlyzerTraces => cx.emit(ShowTraces(window.window_handle())),
                PanelKind::ViewAlyzerTimeline => cx.emit(ShowTimeline(window.window_handle())),
                PanelKind::ViewAlyzerLog => cx.emit(ShowLog(window.window_handle())),
                _ => (),
            });
        }
    }
}

impl Render for CaptureToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let capture = self.capture.read(cx);
        let busy = capture.stop_file.is_some();
        if !ViewAlyzerTools::enabled(cx) && !busy {
            return div().into_any_element();
        }
        let p = va_presentation::theme::current_palette(cx);
        let owner = capture.sources.as_ref().and_then(WeakEntity::upgrade);
        let group = owner.clone().filter(|_| self.role.is_some());
        let settings = group.as_ref().map(|s| s.read(cx).settings()).unwrap_or_else(|| self.capture.clone());
        let group_running = group.as_ref().is_some_and(|s| s.read(cx).group_running());
        let debug_mode = group.as_ref().map_or(capture.debug_mode, |s| s.read(cx).debug_follow());
        let can_record = if let Some(owner) = &group {
            group_running || (!debug_mode && owner.read(cx).has_selection() && !owner.read(cx).core_armed(cx)
                && settings.read(cx).config.is_some() && !settings.read(cx).binding_busy && ViewAlyzerTools::configured_for(self.capture.read(cx).root(), cx)
                && self.dock.upgrade().is_some_and(|d| d.read(cx).snapshot().connection.is_none()))
        } else {
            (busy && (capture.debug_stop.is_none() || capture.finalizing))
                || (capture.regular_allowed(cx) && !debug_mode && ViewAlyzerTools::configured_for(self.capture.read(cx).root(), cx)
                    && capture.config.is_some() && !capture.binding_busy)
        };
        let force_stop = group.as_ref().map_or(capture.finalizing, |s| s.read(cx).group_finalizing(cx));
        let can_toggle_debug = group.as_ref().map_or_else(
            || debug_mode || ((!busy || capture.finalizing) && capture.debug_allowed(cx)),
            |owner| owner.read(cx).can_switch_mode(cx),
        );
        let message = if force_stop {
            "Force stop ViewAlyzer during finalization".into()
        } else if !ViewAlyzerTools::configured_for(self.capture.read(cx).root(), cx) {
            "Choose the ViewAlyzer executable in Setup under Tools".into()
        } else if group.as_ref().is_some_and(|s| !s.read(cx).has_selection()) {
            "Select one or more recording cores".into()
        } else if !debug_mode && !group_running && group.is_some() && self.dock.upgrade().is_some_and(|d| d.read(cx).snapshot().connection.is_some()) {
            "End the debug session to record Live, or select Debug".into()
        } else if settings.read(cx).config.is_none() && !debug_mode {
            "Choose capture settings in the ViewAlyzer menu".into()
        } else if debug_mode && !busy && !capture.failed && capture.message.is_empty() {
            "Waiting for a debugger halt. Select Live for continuous recording.".into()
        } else if capture.message.is_empty() {
            "Start ViewAlyzer capture".into()
        } else if let Some(path) = &capture.last {
            format!("{} · {}", capture.message, path.display())
        } else {
            capture.message.clone()
        };
        let held = capture.session.read(cx).is_held();
        let (hold_hint, glyph) = if held {
            ("Follow the newest trace samples", "play")
        } else {
            ("Hold the trace view while recording continues", "pause")
        };
        let view_toggle = |id: &'static str, title: &'static str, glyph: &'static str, active: bool| {
            transport_icon_button(id, format!("va/icons/{glyph}.svg"))
                .selected(active)
                .text_color(if active { p.accent_blue } else { p.text_muted })
                .when(active, |button| button.bg(p.card_active_bg).border_1().border_color(alpha(p.card_active_border, 0.55)))
                .tooltip(title)
        };
        let rec_text = if force_stop {
            "FORCE STOP"
        } else if capture.failed && !busy && !group_running {
            "ERROR"
        } else if debug_mode || capture.debug_stop.is_some() {
            "HALT ONLY"
        } else if busy || group_running {
            "STOP"
        } else {
            "REC"
        };
        let recording = group_running || (busy && capture.debug_stop.is_none());
        let mut segments = Vec::new();
        for (id, title, follow) in [("va-live-mode", "Live", false), ("va-debug-mode", "Debug", true)] {
            let active = debug_mode == follow;
            let segment = Button::new(id).ghost().xsmall().h(sp(22.)).px(sp(6.))
                .debug_selector(move || id.into())
                .child(div().text_size(sp(11.)).child(title))
                .disabled(!active && !can_toggle_debug)
                .tooltip(if active && follow && force_stop { "Saving the recording. Start the debugger when HALT ONLY appears." }
                    else if !active && !can_toggle_debug { "Stop Live recording before switching to Debug" }
                    else if follow { "Collect trace through the debugger at each halt" } else { "Record directly from the selected sources with REC" })
                .when(!active && can_toggle_debug, |b| b.on_click(cx.listener(move |this, _, _, cx| {
                    let result = if let Some(owner) = this.capture.read(cx).sources.as_ref().and_then(WeakEntity::upgrade).filter(|_| this.role.is_some()) {
                        owner.update(cx, |s, cx| s.set_follow(follow, cx))
                    } else {
                        this.capture.update(cx, |c, cx| c.set_debug_mode(follow, cx))
                    };
                    if let Err(error) = result {
                        this.capture.update(cx, |c, cx| { c.message = error.to_string(); cx.notify(); });
                    }
                })));
            segments.push((segment, active));
        }
        let mode = crate::system_graph::segmented("va-recording-mode", segments, 3., cx);
        let menu_owner = owner;
        let menu_capture = self.capture.clone();
        div()
            .id("viewalyzer-capture-controls")
            .debug_selector(|| "viewalyzer-capture-controls".into())
            .flex()
            .flex_shrink_0()
            .max_w_full()
            .flex_wrap()
            .items_center()
            .gap(sp(4.))
            .px(sp(8.))
            .border_l_1()
            .border_color(va_gpui_kit::theme::current_palette(cx).border)
            .child(Button::new("viewalyzer-menu").debug_selector(|| "viewalyzer-menu".into()).ghost().with_size(sp(16.)).h(sp(24.))
                .child(Icon::default().path("icons/viewalyzer.svg").with_size(sp(TRANSPORT_ICON_SIZE)))
                .px(sp(6.))
                .mr(sp(4.))
                .dropdown_caret(true)
                .tooltip("ViewAlyzer capture settings and recordings")
                .dropdown_menu(move |menu, _, cx| {
                    let state = menu_capture.read(cx);
                    let busy = state.stop_file.is_some();
                    let busy = busy || menu_owner.as_ref().is_some_and(|s| s.read(cx).group_running());
                    let can_configure = !busy && !settings.read(cx).binding_busy;
                    let config = settings.read(cx).config.as_ref().map(|path| path.display().to_string())
                        .unwrap_or_else(|| "No capture configuration chosen".into());
                    let (settings, recordings) = (settings.clone(), menu_capture.clone());
                    let config_owner = menu_owner.clone();
                    let clear_owner = menu_owner.clone();
                    let can_clear = clear_owner.as_ref().is_some_and(|owner| owner.read(cx).can_clear_views(cx));
                    let mut menu = menu;
                    if let Some(owner) = &menu_owner {
                        menu = menu.label("System reset at Live recording start");
                        for (title, policy) in [("Use capture settings", None), ("Attach without reset", Some(false)), ("Reset whole target", Some(true))] {
                            let owner = owner.clone();
                            let selected = owner.read(cx).reset_policy() == policy;
                            menu = menu.item(PopupMenuItem::new(title).checked(selected).disabled(busy || debug_mode)
                                .on_click(move |_, _, cx| owner.update(cx, |s, cx| s.select_reset(policy, cx))));
                        }
                        menu = menu.separator();
                    }
                    menu.item(PopupMenuItem::element(|_, _| {
                            div().debug_selector(|| "capture-config".into()).child("Capture settings…")
                        }).disabled(!can_configure).on_click(move |_, _, cx| {
                            // A capture can start while the menu is open.
                            if config_owner.as_ref().is_some_and(|s| s.read(cx).group_running()) { return; }
                            settings.update(cx, |capture, cx| {
                                if capture.stop_file.is_none() && !capture.binding_busy { capture.choose(cx) }
                            })
                        }))
                        .item(PopupMenuItem::element(|_, _| {
                            div().debug_selector(|| "open-va-recording".into()).child("Open recording…")
                        }).disabled(busy).on_click(move |_, window, cx| {
                            recordings.update(cx, |capture, cx| {
                                if capture.stop_file.is_none() { capture.choose_recording(window, cx) }
                            })
                        }))
                        .item(PopupMenuItem::element(move |_, _| {
                            div().debug_selector(|| "clear-va-views".into()).child(if can_clear {
                                "Clear all ViewAlyzer views"
                            } else {
                                "Stop recording to clear all views"
                            })
                        }).disabled(!can_clear).on_click(move |_, _, cx| {
                            if let Some(owner) = &clear_owner {
                                owner.update(cx, |sources, cx| sources.clear_views(cx));
                            }
                        }))
                        .separator()
                        .label(config)
                }))
            .child(
                topbar::capsule(82., recording, &p)
                    .h(sp(26.))
                    .my_0()
                    .child(
                        topbar::record_button(
                            rec_text.into(),
                            recording,
                            recording,
                            true,
                            if can_record {
                                p.accent_red
                            } else {
                                p.text_muted
                            },
                            &p,
                        )
                        .min_w_0().whitespace_nowrap()
                        .text_size(sp(if rec_text.len() > 5 { 9. } else { 10.5 }))
                        .debug_selector(|| "manual-va-capture".into())
                        .tooltip(move |window, cx| Tooltip::new(message.clone()).build(window, cx))
                        .when(!can_record, |d| d.opacity(0.5))
                        .when(can_record, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(owner) = this.capture.read(cx).sources.as_ref().and_then(WeakEntity::upgrade).filter(|_| this.role.is_some()) {
                                    if let Some(dock) = this.dock.upgrade() {
                                        owner.update(cx, |sources, cx| {
                                            if force_stop { sources.force_stop_group(cx); }
                                            else if sources.group_running() { sources.stop_group(cx); }
                                            else if let Err(error) = sources.start_group(&dock, Some(window.window_handle()), None, cx) {
                                                sources.show_error(error, Some(window.window_handle()), cx);
                                            }
                                        });
                                    }
                                    return;
                                }
                                this.capture.update(cx, |capture, cx| {
                                    if capture.stop_file.is_some() {
                                        capture.stop(cx)
                                    } else {
                                        let elf = this.dock.upgrade().and_then(|dock| dock.read(cx).recording_elf());
                                        capture.start(Some(window.window_handle()), elf, None, cx)
                                    }
                                })
                            }))
                        }),
                    ),
            )
            .child(
                view_toggle("hold-va-traces", hold_hint, glyph, held)
                    .debug_selector(|| "hold-va-traces".into())
                    .disabled(!busy)
                    .when(busy, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| {
                            this.capture.update(cx, |capture, cx| {
                                capture.session.update(cx, |chart, cx| {
                                    if chart.is_held() {
                                        chart.follow(cx)
                                    } else {
                                        chart.hold(cx)
                                    }
                                });
                                cx.notify();
                            })
                        }))
                    }),
            )
            .child(mode)
            .child(div().flex_shrink_0().w(sp(1.)).h(sp(18.)).mx(sp(4.)).bg(p.pane_border))
            .child(view_toggle("show-va-traces", "Trace", "trace", self.open[0]).on_click(
                cx.listener(|this, _, window, cx| this.toggle(PanelKind::ViewAlyzerTraces, window, cx))))
            .child(view_toggle("show-va-timeline", "Timeline", "timeline", self.open[2]).on_click(
                cx.listener(|this, _, window, cx| this.toggle(PanelKind::ViewAlyzerTimeline, window, cx))))
            .child(view_toggle("show-va-log", "Log", "log", self.open[1]).on_click(
                cx.listener(|this, _, window, cx| this.toggle(PanelKind::ViewAlyzerLog, window, cx))))
            .into_any_element()
    }
}
