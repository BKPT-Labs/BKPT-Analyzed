// SPDX-License-Identifier: GPL-3.0-or-later
use super::{CaptureControls, CaptureToolbar, ShowLog, ShowTimeline, ShowTraces, recording::AppState};
use bkpt_debug_ui::{CorePresentation as Layout, DebugWorkspace, PanelKind, ViewAlyzerTools};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Icon, Selectable, Sizable,
    button::{Button, ButtonVariants},
};
use std::{collections::{BTreeMap, BTreeSet}, path::PathBuf, sync::{Arc, atomic::AtomicBool}};
use anyhow::{Context as _, Result as CaptureResult, ensure};
use va_gpui_kit::theme::sp;

fn selector_row() -> Div {
    div()
        .flex()
        .items_center()
        .gap(sp(2.))
        .px(sp(6.))
        .py(sp(2.))
}

fn source_button(selector: String, label: impl Into<SharedString>, selected: bool) -> Button {
    Button::new(SharedString::from(selector.clone()))
        .ghost()
        .xsmall()
        .selected(selected)
        .rounded(sp(2.))
        .h(sp(22.))
        .px(sp(6.))
        .child(
            div()
                .text_size(sp(11.))
                .line_height(relative(1.))
                .child(label.into()),
        )
        .debug_selector(move || selector.clone().into())
}

/// Studio shows a part of what the ViewAlyzer app shows of a recording.
fn app_button(selector: String, state: AppState) -> Button {
    Button::new(SharedString::from(selector.clone()))
        .ghost()
        .xsmall()
        .disabled(state != AppState::Ready)
        .rounded(sp(2.))
        .h(sp(22.))
        .px(sp(6.))
        .ml_auto()
        .tooltip(match state {
            AppState::Ready => "Open this recording in the ViewAlyzer app, which has all the views",
            AppState::Starting => "ViewAlyzer is starting",
            AppState::Unsaved => "ViewAlyzer can open this recording once it has stopped and been saved",
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(sp(4.))
                .text_size(sp(11.))
                .line_height(relative(1.))
                .child("Open in ViewAlyzer")
                .child(Icon::default().path("icons/arrow_up_right.svg").with_size(sp(11.))),
        )
        .debug_selector(move || selector.clone())
}

pub(in crate::viewalyzer_capture) struct Source {
    capture: Entity<CaptureControls>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct CaptureSources {
    regular: Source,
    available: Vec<(String, String)>,
    cores: BTreeMap<String, Source>,
    selected: Option<String>,
    recording_roles: BTreeSet<String>,
    follow_debug: bool,
    group_cancel: Option<Arc<AtomicBool>>,
    reset_board: Option<bool>,
    root: Option<PathBuf>,
}
impl Drop for CaptureSources {
    fn drop(&mut self) {
        if let Some(cancel) = self.group_cancel.take() {
            // Each member requests a graceful stop when its controls close.
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(30));
                cancel.store(true, std::sync::atomic::Ordering::Release);
            });
        }
    }
}
impl EventEmitter<ShowTimeline> for CaptureSources {}
impl EventEmitter<ShowLog> for CaptureSources {}
impl EventEmitter<ShowTraces> for CaptureSources {}

impl CaptureSources {
    fn source(root: Option<PathBuf>, core: bool, cx: &mut Context<Self>) -> Source {
        let owner = cx.weak_entity();
        let capture = cx.new(CaptureControls::new);
        capture.update(cx, |c, cx| {
            c.sources = Some(owner);
            c.core_capture = core;
            c.set_root(root, cx);
        });
        let subscriptions = vec![
            cx.observe(&capture, |_, _, cx| cx.notify()),
            cx.subscribe(&capture, |_, _, e: &ShowTimeline, cx| {
                cx.emit(ShowTimeline(e.0))
            }),
            cx.subscribe(&capture, |_, _, e: &ShowLog, cx| cx.emit(ShowLog(e.0))),
            cx.subscribe(&capture, |_, _, e: &ShowTraces, cx| {
                cx.emit(ShowTraces(e.0))
            }),
        ];
        Source {
            capture,
            _subscriptions: subscriptions,
        }
    }
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            regular: Self::source(None, false, cx),
            available: Vec::new(),
            cores: BTreeMap::new(),
            selected: None,
            recording_roles: BTreeSet::new(),
            follow_debug: false,
            group_cancel: None,
            reset_board: None,
            root: None,
        }
    }
    pub(crate) fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.root == root {
            return;
        }
        for source in self.cores.values() {
            source.capture.update(cx, |c, cx| c.set_root(None, cx));
        }
        self.recording_roles.clear();
        self.follow_debug = false;
        self.reset_board = None;
        self.available.clear();
        self.cores.clear();
        self.selected = None;
        self.regular
            .capture
            .update(cx, |c, cx| c.set_root(root.clone(), cx));
        self.root = root;
        cx.notify();
    }
    pub(super) fn core_armed(&self, cx: &App) -> bool {
        self.cores.values().any(|s| {
            let c = s.capture.read(cx);
            c.debug_mode || c.debug_stop.is_some()
        })
    }
    pub(super) fn can_clear_views(&self, cx: &App) -> bool {
        !self.group_running() && self.captures().all(|capture| {
            let capture = capture.read(cx);
            capture.stop_file.is_none() && !capture.finalizing
        })
    }

    fn captures(&self) -> impl Iterator<Item = &Entity<CaptureControls>> {
        std::iter::once(&self.regular.capture).chain(self.cores.values().map(|source| &source.capture))
    }

    pub(super) fn archive_finalizations(&self, cx: &App) -> Vec<super::stop_history::ArchiveFinalization> {
        self.captures().filter_map(|capture| capture.read(cx).archive_finalization.clone()).collect()
    }

    pub(super) fn clear_views(&self, cx: &mut Context<Self>) {
        if self.can_clear_views(cx) {
            for capture in self.captures() {
                capture.update(cx, |capture, cx| capture.clear_views(cx));
            }
        }
    }

    pub(super) fn regular_busy(&self, cx: &App) -> bool {
        self.group_running() || self.regular.capture.read(cx).stop_file.is_some()
    }
    pub(crate) fn multi(&self) -> bool {
        !self.available.is_empty()
    }
    pub(crate) fn target(&self, role: Option<&str>) -> Result<Entity<CaptureControls>, String> {
        match role {
            Some(role) => self
                .cores
                .get(role)
                .map(|s| s.capture.clone())
                .ok_or_else(|| format!("No ViewAlyzer source for {role}")),
            None => Ok(self.selected()),
        }
    }
    pub(crate) fn selected(&self) -> Entity<CaptureControls> {
        self.selected
            .as_ref()
            .and_then(|role| self.cores.get(role))
            .unwrap_or(&self.regular)
            .capture
            .clone()
    }
    pub(crate) fn settings(&self) -> Entity<CaptureControls> { self.regular.capture.clone() }
    pub(crate) fn selection_state(&self, cx: &App) -> serde_json::Value {
        let cores = self.cores.iter().map(|(role, source)| {
            let c = source.capture.read(cx);
            (role.clone(), serde_json::json!({"running":c.stop_file.is_some(),"finalizing":c.finalizing,
                "debug_follow":c.debug_mode,"last_halt":c.last_halt,"last":c.last,"message":c.message,"failed":c.failed}))
        }).collect::<serde_json::Map<_, _>>();
        serde_json::json!({"roles":self.recording_roles,"mode":if self.follow_debug {"debug-follow"} else {"live"},
            "running":self.group_running(),"reset_board":self.reset_board,"cores":cores})
    }
    pub(crate) fn group_running(&self) -> bool { self.group_cancel.is_some() }
    pub(super) fn debug_follow(&self) -> bool { self.follow_debug }
    pub(crate) fn has_selection(&self) -> bool { !self.recording_roles.is_empty() }
    pub(crate) fn reset_policy(&self) -> Option<bool> { self.reset_board }
    pub(super) fn select_reset(&mut self, policy: Option<bool>, cx: &mut Context<Self>) {
        if !self.group_running() { self.reset_board = policy; cx.notify(); }
    }

    fn sync_follow(&self, cx: &mut Context<Self>) {
        if self.group_running() { return; }
        for (role, source) in &self.cores {
            let enabled = self.follow_debug && self.recording_roles.contains(role);
            source.capture.update(cx, |capture, cx| capture.apply_debug_mode(enabled, cx));
        }
    }

    pub(super) fn can_switch_mode(&self, cx: &App) -> bool {
        !self.regular_busy(cx) || self.group_finalizing(cx)
    }

    pub(crate) fn set_follow(&mut self, enabled: bool, cx: &mut Context<Self>) -> CaptureResult<()> {
        ensure!(self.can_switch_mode(cx), "Stop Live recording before switching to Debug Follow");
        self.follow_debug = enabled;
        self.sync_follow(cx);
        cx.notify();
        Ok(())
    }

    pub(crate) fn configure_recording(&mut self, roles: Option<&[String]>, reset: Option<bool>, cx: &mut Context<Self>) -> CaptureResult<()> {
        ensure!(!self.regular_busy(cx), "Wait for Live recording to finish before changing sources or reset");
        if let Some(roles) = roles {
            let selected: BTreeSet<_> = roles.iter().cloned().collect();
            ensure!(!selected.is_empty() && selected.len() == roles.len(), "Select distinct recording roles");
            for role in &selected {
                ensure!(self.available.iter().any(|(id, _)| id == role), "Unknown recording role {role}");
            }
            self.recording_roles = selected;
            self.sync_follow(cx);
        }
        if let Some(reset) = reset { self.select_reset(Some(reset), cx); }
        cx.notify();
        Ok(())
    }

    pub(crate) fn recording_members(&self) -> Vec<(String, Entity<CaptureControls>)> {
        self.recording_roles.iter().filter_map(|role| self.cores.get(role).map(|source| (role.clone(), source.capture.clone()))).collect()
    }

    fn toggle_role(&mut self, role: &str, cx: &mut Context<Self>) {
        if self.group_running() { return; }
        if !self.recording_roles.remove(role) {
            self.recording_roles.insert(role.to_owned());
        }
        self.sync_follow(cx);
        cx.notify();
    }

    pub(crate) fn start_group(&mut self, workspace: &Entity<DebugWorkspace>, window: Option<AnyWindowHandle>,
                              duration: Option<std::time::Duration>, cx: &mut Context<Self>) -> CaptureResult<()> {
        ensure!(ViewAlyzerTools::enabled(cx) && ViewAlyzerTools::configured_for(self.root.as_deref(), cx), "Choose the ViewAlyzer tool in Setup");
        ensure!(!self.regular_busy(cx) && !self.follow_debug && !self.core_armed(cx), "Stop the current recording or Debug Follow session first");
        ensure!(workspace.read(cx).snapshot().connection.is_none(), "End the debug session before starting Live recording");
        ensure!(self.has_selection(), "Select one or more cores to record");
        let config = self.regular.capture.read(cx).config.clone().context("Choose capture settings first")?;
        let root = self.root.clone().context("Open the project containing the firmware")?;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut plans = Vec::new();
        for role in &self.recording_roles {
            let capture = self.cores.get(role).context("The recording source is unavailable")?.capture.clone();
            ensure!(capture.read(cx).stop_file.is_none(), "Wait for {role} to finish recording");
            let (endpoint, elf) = workspace.read(cx).recording_binding(role).map_err(anyhow::Error::msg)?;
            let target = super::group::Target::from_binding(&endpoint, elf)?;
            plans.push((capture, super::group::Plan {target, scratch: tempfile::tempdir()?, cancel: cancel.clone()}));
        }
        let mut members = Vec::new();
        for (capture, plan) in plans {
            let member = capture.update(cx, |c, cx| c.begin_session(None, None, None, Some(plan), duration, cx));
            members.push(member.context("Recording source closed before acquisition")?);
        }
        if self.selected.as_ref().is_none_or(|shown| !self.recording_roles.contains(shown)) {
            self.selected = self.recording_roles.first().cloned();
        }
        self.group_cancel = Some(cancel.clone());
        if let Some(window) = window { cx.emit(ShowTraces(window)); }
        let reset = self.reset_board;
        let owner_root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { super::group::record(root, config, reset, cancel, members) }).await;
            let _ = this.update(cx, |this, cx| {
                this.group_cancel = None;
                if this.root == owner_root {
                    if let Err(error) = result { this.show_error(error, window, cx); }
                }
                this.sync_follow(cx);
                cx.notify();
            });
        }).detach();
        cx.notify();
        Ok(())
    }

    pub(super) fn show_error(&self, error: anyhow::Error, window: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        self.selected().update(cx, |capture, cx| {
            capture.failed = true;
            capture.message = format!("{error:#}");
            capture.log.update(cx, |log, cx| {
                log.append(false, super::LogLine::system(super::LogLevel::Error, &capture.message));
                cx.notify();
            });
            cx.notify();
        });
        if let Some(window) = window { cx.emit(ShowLog(window)); }
    }

    pub(super) fn group_finalizing(&self, cx: &App) -> bool {
        self.group_running() && self.cores.values().all(|s| {
            let c = s.capture.read(cx);
            c.stop_file.is_none() || c.finalizing
        })
    }

    pub(super) fn force_stop_group(&self, cx: &mut Context<Self>) {
        if self.group_finalizing(cx) {
            if let Some(cancel) = &self.group_cancel {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    pub(crate) fn stop_group(&self, cx: &mut Context<Self>) {
        for source in self.cores.values() {
            let state = source.capture.read(cx);
            if state.stop_file.is_some() && !state.finalizing {
                source.capture.update(cx, |capture, cx| capture.stop(cx));
            }
        }
    }

    fn select(&mut self, role: Option<String>, cx: &mut Context<Self>) {
        if self.selected != role {
            self.selected = role;
            cx.notify();
        }
    }
}

pub(crate) struct SourceView {
    sources: Entity<CaptureSources>,
    kind: &'static str,
    panel: PanelKind,
    dock: WeakEntity<DebugWorkspace>,
    create: Box<dyn Fn(Entity<CaptureControls>, &mut App) -> AnyView>,
    shown: [Option<(EntityId, AnyView)>; 2],
    pinned: [Option<String>; 2],
    layout: Layout,
    _subscriptions: Vec<Subscription>,
}
impl SourceView {
    pub(crate) fn new(
        kind: &'static str,
        panel: PanelKind,
        dock: WeakEntity<DebugWorkspace>,
        sources: Entity<CaptureSources>,
        create: impl Fn(Entity<CaptureControls>, &mut App) -> AnyView + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![cx.observe(&sources, |_, _, cx| cx.notify())];
        if let Some(workspace) = dock.upgrade() {
            subscriptions.push(cx.observe(&workspace, |this, workspace, cx| {
                let (mode, pins) = workspace.read(cx).hosted_layout(this.panel);
                if this.layout != mode
                    || (!pins.is_empty() && !this.pinned.iter().flatten().eq(pins.iter()))
                {
                    cx.notify();
                }
            }));
        }
        Self {
            sources,
            kind,
            panel,
            dock,
            create: Box::new(create),
            shown: [None, None],
            pinned: [None, None],
            layout: Layout::Selected,
            _subscriptions: subscriptions,
        }
    }

    fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        if self.layout == Layout::Selected && layout != Layout::Selected {
            let sources = self.sources.read(cx);
            let first = sources
                .selected
                .clone()
                .or_else(|| sources.available.first().map(|(r, _)| r.clone()));
            let second = sources
                .available
                .iter()
                .find(|(r, _)| Some(r) != first.as_ref())
                .map(|(r, _)| r.clone());
            self.pinned = [first, second];
        }
        self.layout = layout;
        if layout == Layout::Selected {
            self.shown[1] = None;
            self.pinned = [None, None];
        }
        self.save_layout(cx);
        cx.notify();
    }

    fn save_layout(&self, cx: &mut Context<Self>) {
        if let Some(dock) = self.dock.upgrade() {
            dock.update(cx, |workspace, cx| {
                workspace.set_hosted_layout(
                    self.panel,
                    self.layout,
                    self.pinned.iter().flatten().cloned().collect(),
                    cx,
                )
            });
        }
    }

    fn pane(&mut self, index: usize, split: bool, cx: &mut Context<Self>) -> AnyElement {
        let sources = self.sources.read(cx);
        let role = split.then(|| self.pinned[index].as_ref()).flatten();
        let capture = role
            .and_then(|key| sources.cores.get(key))
            .map(|s| s.capture.clone())
            .unwrap_or_else(|| sources.selected());
        let mut header = selector_row();
        if sources.multi() {
            for (key, label) in &sources.available {
                let key = key.clone();
                let selector = format!("va-{}-pane-{}-{}", self.kind, index, key);
                header = header.child(
                    source_button(selector, label.clone(), if split { role == Some(&key) } else { sources.selected.as_ref() == Some(&key) })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !split {
                                this.sources.update(cx, |s, cx| s.select(Some(key.clone()), cx));
                                return;
                            }
                            this.pinned[index] = Some(key.clone());
                            this.save_layout(cx);
                            cx.notify();
                        })),
                );
            }
        }
        let app = matches!(self.panel, PanelKind::ViewAlyzerTraces | PanelKind::ViewAlyzerTimeline)
            .then(|| capture.read(cx).app_state(cx))
            .flatten();
        let show_header = sources.multi() || app.is_some();
        if let Some(state) = app {
            let (sources, capture) = (self.sources.clone(), capture.clone());
            // A narrow pane puts the button on a line of its own.
            header = header.flex_wrap().child(app_button(format!("va-{}-app-{index}", self.kind), state).on_click(
                move |_, window, cx| {
                    let log = sources.read(cx).selected().read(cx).log.clone();
                    capture.update(cx, |c, cx| c.open_in_app(log, window.window_handle(), cx));
                },
            ));
        }
        let id = capture.entity_id();
        if self.shown[index].as_ref().map(|(key, _)| *key) != Some(id) {
            self.shown[index] = Some((id, (self.create)(capture, cx)));
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .min_w_0()
            .when(show_header, |pane| pane.child(header))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .children(self.shown[index].as_ref().map(|(_, view)| view.clone())),
            )
            .into_any_element()
    }
}
impl Render for SourceView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_component::resizable::{h_resizable, resizable_panel, v_resizable};
        if self.sources.read(cx).available.len() < 2 {
            self.shown[1] = None;
            return self.pane(0, false, cx);
        }
        if let Some(dock) = self.dock.upgrade() {
            let (mode, saved) = dock.read(cx).hosted_layout(self.panel);
            self.layout = mode;
            let available = &self.sources.read(cx).available;
            self.pinned = std::array::from_fn(|index| saved.get(index)
                .filter(|key| available.iter().any(|(role, _)| role == *key))
                .cloned());
            for index in 0..2 {
                if self.pinned[index].is_none() {
                    self.pinned[index] = available.iter()
                        .find(|(role, _)| self.pinned[1 - index].as_ref() != Some(role))
                        .map(|(role, _)| role.clone());
                }
            }
        }
        let controls = self.layout.menu(
            format!("va-{}-split", self.kind).into(),
            cx.weak_entity(),
            |this, mode, cx| this.set_layout(mode, cx),
            &va_gpui_kit::theme::current_palette(cx),
        );
        let body = if self.layout == Layout::Selected {
            self.shown[1] = None;
            self.pane(0, false, cx)
        } else {
            let id = SharedString::from(format!(
                "va-{}-{:?}",
                self.kind,
                self.layout == Layout::Stacked
            ));
            let group = if self.layout == Layout::Stacked {
                v_resizable(id)
            } else {
                h_resizable(id)
            };
            group
                .child(resizable_panel().child(self.pane(0, true, cx)))
                .child(resizable_panel().child(self.pane(1, true, cx)))
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(selector_row().child(controls))
            .child(div().flex_1().min_h_0().min_w_0().child(body))
            .into_any_element()
    }
}

pub(crate) struct SourceToolbar {
    sources: Entity<CaptureSources>,
    regular: Entity<CaptureToolbar>,
    cores: BTreeMap<String, (String, Entity<CaptureToolbar>)>,
    _subscriptions: Vec<Subscription>,
}
impl SourceToolbar {
    pub(crate) fn new(
        sources: Entity<CaptureSources>,
        dock: &Entity<DebugWorkspace>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let capture = sources.read(cx).regular.capture.clone();
        let regular = cx.new(|cx| CaptureToolbar::new(capture, None, &sources, None, dock, window, cx));
        let workspace = dock.downgrade();
        let subscriptions = vec![
            cx.observe(dock, move |this, dock, cx| this.sync(&dock, window, cx)),
            cx.observe(&sources, move |this, sources, cx| {
                if sources.read(cx).cores.len() > this.cores.len()
                    && let Some(dock) = workspace.upgrade()
                    && !dock.read(cx).snapshot().recorded_mode
                {
                    this.sync(&dock, window, cx);
                }
                cx.notify();
            }),
        ];
        let mut toolbar = Self {
            sources,
            regular,
            cores: BTreeMap::new(),
            _subscriptions: subscriptions,
        };
        toolbar.sync(dock, window, cx);
        toolbar
    }
    fn sync(
        &mut self,
        dock: &Entity<DebugWorkspace>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let workspace = dock.read(cx);
        if workspace.snapshot().recorded_mode {
            if !self.cores.is_empty() || self.sources.read(cx).multi() {
                self.cores.clear();
                self.sources.update(cx, |sources, cx| {
                    sources.available.clear();
                    sources.select(None, cx);
                    cx.notify();
                });
                cx.notify();
            }
            return;
        }
        let mut targets = workspace.recorder_cores();
        if targets.len() < 2 {
            targets.clear();
        }
        if self.cores.len() == targets.len()
            && !self.sources.read(cx).cores.iter().any(|(role, source)| {
                let capture = source.capture.read(cx);
                !targets.iter().any(|(r, _)| r == role)
                    && (capture.stop_file.is_none() || (!capture.finalizing && !capture.failed))
            })
            && targets.iter().all(|(role, label)| {
                self.cores.get(role).is_some_and(|(old, toolbar)| {
                    old == label
                        && self
                            .sources
                            .read(cx)
                            .cores
                            .get(role)
                            .is_some_and(|s| s.capture.entity_id() == toolbar.read(cx).capture_id())
                })
            })
        {
            return;
        }
        self.cores
            .retain(|role, _| targets.iter().any(|(r, _)| r == role));
        let owner = self.sources.clone();
        let settings = owner.read(cx).settings();
        owner.update(cx, |sources, cx| {
            if sources
                .selected
                .as_ref()
                .is_some_and(|role| !targets.iter().any(|(r, _)| r == role))
            {
                sources.select(None, cx);
            }
            if sources.available.is_empty() && !targets.is_empty() && !sources.regular_busy(cx) {
                sources.select(targets.first().map(|(role, _)| role.clone()), cx);
            }
            sources.cores.retain(|role, source| {
                let keep = targets.iter().any(|(r, _)| r == role);
                if keep { return true; }
                if source.capture.read(cx).stop_file.is_some() {
                    if !source.capture.read(cx).finalizing && !source.capture.read(cx).failed {
                        source.capture.update(cx, |c, cx| c.stop(cx));
                    }
                    return true;
                }
                source.capture.update(cx, |c, cx| c.set_root(None, cx));
                false
            });
            sources.recording_roles.retain(|key| targets.iter().any(|(role, _)| role == key));
            for (role, _) in &targets {
                if !sources.cores.contains_key(role) { sources.recording_roles.insert(role.clone()); }
            }
            sources.available = targets.clone();
            cx.notify();
            for (role, label) in targets {
                let source = sources
                    .cores
                    .entry(role.clone())
                    .or_insert_with(|| CaptureSources::source(sources.root.clone(), true, cx));
                let capture = source.capture.clone();
                if !self.cores.get(&role).is_some_and(|(l, bar)| {
                    l == &label && bar.read(cx).capture_id() == capture.entity_id()
                }) {
                    self.cores.remove(&role);
                }
                self.cores.entry(role.clone()).or_insert_with(|| {
                    (
                        label,
                        cx.new(|cx| CaptureToolbar::new(capture, Some(role), &owner, Some(settings.clone()), dock, window, cx)),
                    )
                });
            }
            sources.sync_follow(cx);
            if sources.selected.is_none() {
                sources.selected = sources.available.first().map(|(role, _)| role.clone());
            }
        });
        cx.notify();
    }
}
impl Render for SourceToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selection = self.sources.read(cx).selected.clone();
        let active = selection
            .as_ref()
            .and_then(|r| self.cores.get(r))
            .map(|(_, toolbar)| toolbar)
            .unwrap_or(&self.regular);
        let mut row = div().flex().items_center();
        if !self.cores.is_empty() && ViewAlyzerTools::enabled(cx) {
            let mut choices = selector_row();
            for (role, (label, _)) in &self.cores {
                let sources = self.sources.clone();
                let role = role.clone();
                let state = sources.read(cx);
                choices = choices.child(
                    source_button(format!("va-source-{role}"), label.clone(), state.recording_roles.contains(&role))
                        .disabled(state.group_running())
                        .tooltip(format!("Include {label} in recording"))
                        .on_click(move |_, _, cx| sources.update(cx, |s, cx| s.toggle_role(&role, cx))),
                );
            }
            row = row.child(choices);
        }
        row.child(active.clone())
    }
}

#[cfg(test)]
mod clear_tests {
    use super::CaptureSources;
    use gpui::{AppContext, TestAppContext};
    use crate::viewalyzer_capture::{LogLevel, LogLine};

    #[gpui::test]
    fn debug_follow_can_be_selected_and_cancelled_while_live_finishes(cx: &mut TestAppContext) {
        let sources = cx.new(CaptureSources::new);
        sources.update(cx, |sources, cx| {
            let source = CaptureSources::source(None, true, cx);
            let capture = source.capture.clone();
            sources.cores.insert("worker".into(), source);
            sources.recording_roles.insert("worker".into());
            sources.group_cancel = Some(Default::default());
            capture.update(cx, |c, _| c.stop_file = Some("recording".into()));
            assert!(sources.set_follow(true, cx).is_err());
            capture.update(cx, |c, _| c.finalizing = true);
            for enabled in [true, false, true] {
                sources.set_follow(enabled, cx).unwrap();
                assert_eq!(sources.debug_follow(), enabled);
                assert!(!capture.read(cx).debug_mode());
            }
            sources.group_cancel = None;
            sources.sync_follow(cx);
            assert!(capture.read(cx).debug_mode());
            capture.update(cx, |c, _| c.stop_file = None);
        });
    }

    #[gpui::test]
    fn each_core_has_its_own_button_for_the_app_and_a_single_core_needs_no_tabs(cx: &mut TestAppContext) {
        use super::{AppState, Layout, PanelKind, SourceView};
        use crate::viewalyzer_capture::recording::tests::show;

        cx.update(gpui_component::init);
        for (kind, panel, [first_app, second_app, first_tab, second_tab]) in [
            ("traces", PanelKind::ViewAlyzerTraces,
                ["va-traces-app-0", "va-traces-app-1", "va-traces-pane-0-m4", "va-traces-pane-1-m7"]),
            ("timeline", PanelKind::ViewAlyzerTimeline,
                ["va-timeline-app-0", "va-timeline-app-1", "va-timeline-pane-0-m4", "va-timeline-pane-1-m7"]),
        ] {
            let workspace = cx.new(|_| super::DebugWorkspace::new());
            let sources = cx.new(CaptureSources::new);
            let dock = workspace.downgrade();
            let owner = sources.clone();
            let (view, cx) = cx.add_window_view(move |_, cx| {
                SourceView::new(kind, panel, dock, owner, |_, cx| cx.new(|_| gpui::Empty).into(), cx)
            });
            let drawn = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
                cx.run_until_parked();
                cx.debug_bounds(selector)
            };
            assert_eq!(drawn(first_app, cx), None);
            sources.read_with(cx, |s, _| s.regular.capture.clone())
                .update(cx, |c, cx| { show(c, "single.vadb", cx); cx.notify(); });
            assert!(drawn(first_app, cx).is_some());

            sources.update(cx, |sources, cx| {
                for role in ["m4", "m7"] {
                    let source = CaptureSources::source(None, true, cx);
                    sources.cores.insert(role.into(), source);
                    sources.available.push((role.into(), role.to_uppercase()));
                }
                sources.selected = Some("m4".into());
                let m7 = sources.cores["m7"].capture.clone();
                m7.update(cx, |c, cx| { show(c, "m7.vadb", cx); cx.notify(); });
                cx.notify();
            });
            // The M4 has no recording yet. The one of the M7 is not offered for it.
            assert!(drawn(first_tab, cx).is_some());
            assert_eq!(drawn(first_app, cx), None);
            view.update(cx, |view, cx| view.set_layout(Layout::SideBySide, cx));
            let app = drawn(second_app, cx).expect("the button over the M7's recording");
            assert_eq!(drawn(first_app, cx), None);
            let tab = drawn(second_tab, cx).unwrap();
            assert!(app.left() >= tab.right(), "{app:?} {tab:?}");
            sources.read_with(cx, |s, cx| {
                assert_eq!(s.cores["m4"].capture.read(cx).app_state(cx), None);
                assert_eq!(s.cores["m7"].capture.read(cx).app_state(cx), Some(AppState::Ready));
            });
        }
    }

    #[gpui::test]
    fn leaving_multicore_replay_releases_standalone_recording_after_the_last_source_finishes(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| gpui::Empty).into();
        let workspace = cx.new(|_| super::DebugWorkspace::new());
        let sources = cx.new(CaptureSources::new);
        let toolbar = cx.new(|cx| super::SourceToolbar::new(sources.clone(), &workspace, window, cx));
        let retiring = sources.update(cx, |s, cx| {
            for role in ["first", "second"] {
                let source = CaptureSources::source(None, true, cx);
                source.capture.update(cx, |c, _| c.debug_mode = true);
                s.cores.insert(role.into(), source);
            }
            let capture = s.cores["first"].capture.clone();
            capture.update(cx, |c, _| {
                c.finalizing = true;
                c.stop_file = Some("finishing".into());
                c.debug_stop = Some(Default::default());
            });
            capture
        });
        toolbar.update(cx, |bar, cx| bar.sync(&workspace, window, cx));
        sources.read_with(cx, |s, cx| {
            assert_eq!(s.cores.len(), 1);
            assert!(!s.regular.capture.read(cx).regular_allowed(cx));
        });
        retiring.update(cx, |c, cx| {
            c.stop_file = None;
            c.debug_stop = None;
            c.finalizing = false;
            cx.notify();
        });
        cx.run_until_parked();
        sources.read_with(cx, |s, cx| {
            assert!(s.cores.is_empty());
            assert!(s.regular.capture.read(cx).regular_allowed(cx));
        });
    }

    #[gpui::test]
    fn clear_includes_hidden_sources_and_preserves_the_completed_recording(cx: &mut TestAppContext) {
        let sources = cx.new(CaptureSources::new);
        sources.update(cx, |sources, cx| {
            let hidden = CaptureSources::source(None, true, cx);
            sources.cores.insert("worker".into(), hidden);
            for capture in sources.captures() {
                capture.update(cx, |capture, cx| {
                    capture.last = Some("saved.vadb".into());
                    capture.log.update(cx, |log, _| {
                        for user in [false, true] {
                            log.append(user, LogLine::system(LogLevel::Info, "sample"));
                        }
                    });
                });
            }
            let hidden = sources.cores["worker"].capture.clone();
            hidden.update(cx, |capture, _| capture.finalizing = true);
            assert!(!sources.can_clear_views(cx));
            sources.clear_views(cx);
            assert_eq!(sources.regular.capture.read(cx).log.read(cx).user.len(), 1);
            hidden.update(cx, |capture, _| capture.finalizing = false);
            sources.clear_views(cx);
            for capture in sources.captures() {
                let capture = capture.read(cx);
                assert_eq!(capture.last_recording(), Some(std::path::Path::new("saved.vadb")));
                let log = capture.log.read(cx);
                assert!(log.system.is_empty() && log.user.is_empty());
            }
        });
    }
}
