// SPDX-License-Identifier: GPL-3.0-or-later
use crate::docking::FileDrag;
use crate::{layout_state::LayoutMode, presentation::Presentations, PanelInstance, PanelKind};
use gpui::{prelude::*, *};
use gpui_component::{button::{Button, ButtonCustomVariant, ButtonVariants}, checkbox::Checkbox, Sizable};
use va_gpui_kit::{
    layout::{Layout, LayoutNode, NodePath},
    theme::{current_palette, sp, Palette, R_SM, UI_FONT},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolSection { Build, Debug, Simulators, Flash, Bkpt, Vendor }

pub enum DebugEvent {
    TogglePerformance,
    Flash { plan: bkpt_debug_runtime::flash::FlashPlan, skip_confirmation: Option<bool> },
    BuildForFlash(std::path::PathBuf, bkpt_debug_runtime::flash::FlashProfile),
    BuildForImage(Box<bkpt_debug_runtime::config::Setup>, bkpt_debug_model::config::ImageTarget),
    ReloadSetup,
    SetupWithAgent,
    ResetProjectSetup,
    OpenFile(std::path::PathBuf),
    PanelClosed(bkpt_debug_model::PanelId),
    OpenLocation(crate::SourceRequest),
    SaveSetup(Box<bkpt_debug_runtime::config::Setup>),
    /// A chat badge was clicked: show that chat, by the host's key.
    OpenAgentChat(SharedString),
    /// The close mark of a chat badge: archive that chat.
    ArchiveAgentChat(SharedString),
    /// The "+N" badge: show the list of chats.
    ShowAgentChats,
}

/// A panel whose contents the host application supplies.
struct HostView {
    create: Box<dyn Fn(&mut Window, &mut App) -> AnyView>,
    view: Option<AnyView>,
}

/// Both hosts mount this workspace. The source slot embeds an existing editor;
/// entering Debug does not create another document store or replace its tiles.
pub struct DebugWorkspace {
    pub(crate) app_settings: Option<Entity<crate::app_settings::SettingsView>>,
    pub(crate) simulators_view: Option<Entity<crate::simulators::SimulatorsView>>,
    /// A registration saved from Simulators, checked once the runtime is free.
    pub(crate) pending_simulator_check: Option<bkpt_debug_runtime::app_settings::SimulatorInstance>,
    pub(crate) panel_bodies: std::cell::RefCell<std::collections::BTreeMap<PanelInstance, Entity<crate::panel_body::PanelBody>>>,
    panel_theme: Option<(Palette, f32)>,
    inputs_dirty: bool,
    input_observer: Option<Subscription>,
    pub(crate) live: crate::live::Live,
    pub(crate) recordings: crate::recordings::Recordings,
    pub(crate) peripheral_ui: crate::peripherals::PeripheralUi,
    pub(crate) fault_card_toggles: std::collections::BTreeSet<(bkpt_debug_model::config::CoreRole, &'static str)>,
    pub(crate) fault_registers: std::collections::BTreeMap<bkpt_debug_model::config::CoreRole, crate::fault_analyzer::RegisterSelection>,
    pub(crate) configuration: crate::ConfigurationState,
    pub(crate) layout: Layout<PanelInstance>,
    pub(crate) view_style: crate::layout_state::ViewStyle,
    pub(crate) styling_controls: Option<Entity<crate::view_menu::ViewStyling>>,
    pub(crate) default_layout: Option<crate::layout_state::LayoutPreset>,
    pub(crate) default_layout_file: Option<va_gpui_kit::state_file::StateFile>,
    pub(crate) default_dev_layout: Option<crate::layout_state::LayoutPreset>,
    pub(crate) default_dev_layout_file: Option<va_gpui_kit::state_file::StateFile>,
    pub(crate) default_layout_error: Option<String>,
    pub(crate) layout_mode: LayoutMode,
    pub(crate) other_mode: Option<crate::layout_state::ModeLayout>,
    pub(crate) target_layout_key: Option<String>,
    pub(crate) target_layouts: std::collections::BTreeMap<String, va_gpui_kit::saved_layout::SavedLayout<PanelKind>>,
    pub(crate) panel_dragging: bool,
    pub(crate) locating_panel: Option<PanelKind>,
    pub(crate) panel_locator: Option<Entity<crate::view_menu::ViewLocator>>,
    pub(crate) source: Option<AnyView>,
    code_impact: Option<AnyView>,
    code_impact_factory: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView>>,
    host_views: std::collections::BTreeMap<PanelKind, HostView>,
    pub(crate) build_view: Option<AnyView>,
    pub(crate) transport_tools: Option<AnyView>,
    pub(crate) update_badge: Option<(SharedString, &'static str)>,
    pub(crate) build_toolbar: Option<Box<dyn Fn() -> AnyElement>>,
    show_build: bool,
    pub(crate) show_external_tools: bool,
    pub(crate) tool_section: ToolSection,
    pub(crate) code_sources: crate::code_sources::CodeSources,
    pub(crate) code_mode: crate::CodeMode,
    pub(crate) code_ratio: f32,
    pub(crate) follow_source: bool,
    pub(crate) fault_preferences: std::sync::Arc<bkpt_debug_runtime::FaultPreferences>,
    pub(crate) tab_strips: va_gpui_kit::tiling::TabStrips<PanelInstance>,
    #[cfg(feature = "automation")]
    pub(crate) tab_geometry: std::rc::Rc<std::cell::RefCell<std::collections::BTreeMap<PanelKind, Bounds<Pixels>>>>,
    #[cfg(feature = "automation")]
    pub(crate) variable_geometry: std::rc::Rc<std::cell::RefCell<std::collections::BTreeMap<(u64, u64), crate::variable_tree::VariableGeometry>>>,
    pub(crate) layout_file: Option<va_gpui_kit::state_file::StateFile>,
    pub(crate) layout_error: Option<String>,
    pub(crate) presentations: Presentations,
    pub(crate) stack_preferences: crate::stack_preferences::StackPreferences,
    pub(crate) trace_preferences: crate::hardware_trace::TracePreferences,
    pub(crate) capture_preferences: crate::trace_capture::CapturePreferences,
    pub(crate) history_view_preferences: crate::history_viewport::HistoryViewPreferences,
    pub(crate) history_preferences: crate::history_setup::HistoryPreferences,
    pub(crate) symbol_preferences: crate::symbol_watches::SymbolPreferences,
    pub(crate) inline_watches: crate::inline_watch::InlineWatches,
    pub(crate) stack_input_errors: std::collections::BTreeMap<bkpt_debug_model::PanelId, String>,
    panel_error: Option<String>,
    pub(crate) message_banner: crate::message_banner::MessageBanner,
    /// Runtime frame timing; off until the Traces toolbar or automation enables it.
    pub(crate) perf: crate::perf::Profiler,
}
impl EventEmitter<DebugEvent> for DebugWorkspace {}
impl Default for DebugWorkspace {
    fn default() -> Self {
        Self {
            app_settings: None,
            simulators_view: None,
            panel_bodies: Default::default(),
            panel_theme: None,
            inputs_dirty: true,
            input_observer: None,
            // New state follows the agent. A saved layout keeps its own choice,
            // and one written before the switch existed restores it off.
            live: crate::live::Live { follow_agent: true, ..Default::default() },
            recordings: Default::default(),
            peripheral_ui: Default::default(),
            fault_card_toggles: Default::default(),
            fault_registers: Default::default(),
            configuration: Default::default(),
            layout: LayoutMode::default().shipped(),
            view_style: Default::default(),
            styling_controls: None,
            default_layout: None,
            default_layout_file: None,
            default_dev_layout: None,
            default_dev_layout_file: None,
            default_layout_error: None,
            layout_mode: Default::default(),
            other_mode: None,
            target_layout_key: None,
            target_layouts: Default::default(),
            panel_dragging: false,
            locating_panel: None,
            panel_locator: None,
            source: None,
            code_impact: None,
            code_impact_factory: None,
            host_views: std::collections::BTreeMap::new(),
            build_view: None,
            build_toolbar: None,
            transport_tools: None,
            update_badge: None,
            show_build: false,
            show_external_tools: false,
            tool_section: ToolSection::Debug,
            pending_simulator_check: None,
            code_sources: Default::default(),
            code_mode: crate::CodeMode::Source,
            code_ratio: 0.6,
            follow_source: true,
            fault_preferences: Default::default(),
            tab_strips: Default::default(),
            #[cfg(feature = "automation")]
            tab_geometry: Default::default(),
            #[cfg(feature = "automation")]
            variable_geometry: Default::default(),
            layout_file: None,
            layout_error: None,
            presentations: Presentations::default(),
            stack_preferences: Default::default(),
            symbol_preferences: Default::default(),
            inline_watches: Default::default(),
            trace_preferences: Default::default(),
            capture_preferences: Default::default(),
            history_preferences: Default::default(),
            history_view_preferences: Default::default(),
            stack_input_errors: Default::default(),
            panel_error: None,
            message_banner: Default::default(),
            perf: Default::default(),
        }
    }
}
impl DebugWorkspace {
    pub fn new() -> Self {
        Self::default()
    }
    /// Shared timing handle, so a host can wrap its window root in `perf::Measured::root`.
    pub fn profiler(&self) -> crate::perf::Profiler {
        self.perf.clone()
    }

    pub fn performance_workload(&self) -> serde_json::Value {
        let snapshot = &self.live.snapshot;
        serde_json::json!({
            "phase": format!("{:?}", snapshot.phase),
            "busy": snapshot.busy,
            "panels": self.layout.open_panels().len(),
            "visibleLanes": self.visible_lanes().len(),
            "catalogs": snapshot.symbols.len(),
            "symbols": snapshot.symbols.values().map(|catalog| catalog.symbols.len()).sum::<usize>(),
            "catalogsLoading": snapshot.symbols.values().filter(|catalog| catalog.loading).count(),
            "watches": snapshot.live_watches.values().map(|watches| watches.rows.len()).sum::<usize>(),
            "retainedSamples": snapshot.live_watches.values().flat_map(|watches| &watches.rows).map(|row| row.series.len()).sum::<usize>(),
            "cores": self.live.setup.as_ref().map_or(0, |setup| setup.session.cores.len()),
            "images": self.live.setup.as_ref().map_or(0, |setup| setup.session.cores.iter().map(|core| core.images.len()).sum::<usize>()),
        })
    }
    pub fn panels(&self) -> Vec<PanelInstance> {
        self.layout.open_panels()
    }
    pub fn close_panel(&mut self, panel: PanelInstance, cx: &mut Context<Self>) {
        self.layout.close(panel);
        if panel.kind == PanelKind::CodeImpact {
            self.code_impact = None;
        }
        if let Some(host) = self.host_views.get_mut(&panel.kind) {
            host.view = None;
        }
        for lane in self.presentations.close(panel.kind) {
            self.close_lane(lane, true, cx);
        }
        cx.emit(DebugEvent::PanelClosed(panel.id));
        cx.notify();
    }
    pub(crate) fn close_lane(
        &mut self,
        lane: PanelInstance,
        discard: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.live.registers.get(&lane.id) {
            let secondary = pane.secondary;
            self.live.intents.hide(secondary);
            self.live.snapshot.panels.remove(&secondary);
            if self.live.runtime.is_some() {
                self.command(bkpt_debug_runtime::Command::ClosePanel(secondary), cx);
            }
            if discard {
                self.live.registers.remove(&lane.id);
            }
        }
        if lane.kind == PanelKind::Peripherals && discard {
            self.peripheral_ui.open.retain(|(id, _)| *id != lane.id);
            self.peripheral_ui.scroll.remove(&lane.id);
            self.live.snapshot.peripherals.remove(&lane.id);
        }
        if matches!(lane.kind, PanelKind::Memory | PanelKind::Symbols) {
            self.close_memory_lane(lane.id, discard, cx);
            self.live.symbol_searches.remove(&lane.id);
            self.live.symbol_requested.remove(&lane.id);
        }
        self.close_stack_inspector(lane.id, cx);
        self.stack_input_errors.remove(&lane.id);
        self.live.intents.hide(lane.id);
        if discard {
            self.code_sources.disassembly.borrow_mut().remove(&lane.id);
            self.live.symbol_scroll.remove(&lane.id);
            self.live.inputs.remove(&lane.id);
        }
        self.live.snapshot.panels.remove(&lane.id);
        // The runtime drops the SVD catalog on ClosePanel. Hidden tabs still own it.
        if self.live.runtime.is_some() && (discard || lane.kind != PanelKind::Peripherals) {
            self.command(bkpt_debug_runtime::Command::ClosePanel(lane.id), cx);
        }
    }
    /// The Views menu's reset: the saved default of this mode, else the built-in one.
    pub fn reset_layout(&mut self, cx: &mut Context<Self>) {
        let preset = self.default_preset().cloned();
        let layout = match preset.as_ref().map(|preset| preset.dock.restore(|kind| Some(kind.primary()))).transpose() {
            Ok(layout) => layout.unwrap_or_else(|| self.layout_mode.shipped()),
            Err(error) => {
                self.default_layout_error = Some(error);
                cx.notify();
                return;
            }
        };
        let old = self.layout.open_panels();
        self.layout = layout;
        self.target_layout_key = None;
        self.target_layouts.clear();
        self.fit_layout_to_target();
        self.code_impact = None;
        for host in self.host_views.values_mut() {
            host.view = None;
        }
        for panel in old {
            if !self.layout.is_open(panel) {
                for lane in self.presentations.close(panel.kind) {
                    self.close_lane(lane, true, cx);
                }
                cx.emit(DebugEvent::PanelClosed(panel.id));
            }
        }
        // Inspection identities are never recycled after a layout reset.
        self.panel_error = None;
        if let Some(preset) = preset {
            self.view_style = preset.style;
            self.code_mode = preset.code_mode;
            self.code_ratio = preset.code_ratio;
        } else {
            self.view_style = Default::default();
            self.code_mode = crate::CodeMode::Source;
            self.code_ratio = 0.6;
        }
        self.locate_panel(None, cx);
        self.sync_visible(cx);
        self.save_layout();
        cx.notify();
    }

    pub fn frame_dock_panel(&self, panel: AnyElement, cx: &App) -> AnyElement {
        let palette = current_palette(cx);
        let radius = sp(self.view_style.radius);
        let panel = div()
            .debug_selector(|| "bkpt-dock-content".into())
            .size_full()
            .flex()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .rounded(radius)
            .border_1()
            .border_color(palette.border)
            .child(panel);
        div()
            .debug_selector(|| "bkpt-dock-frame".into())
            .size_full()
            .flex()
            .min_w_0()
            .min_h_0()
            .p(sp(self.view_style.spacing))
            .bg(palette.surface)
            .child(va_gpui_kit::frame::rounded_content(panel, radius, palette.surface))
            .into_any_element()
    }

    pub fn set_configuration(
        &mut self,
        configuration: crate::ConfigurationState,
        cx: &mut Context<Self>,
    ) {
        self.configuration = match configuration {
            crate::ConfigurationState::Configured(config) => match config.validate() {
                Ok(()) => crate::ConfigurationState::Configured(config),
                Err(reason) => crate::ConfigurationState::Invalid(reason),
            },
            other => other,
        };
        cx.notify();
    }
    pub fn reveal_project_file(&mut self, cx: &mut Context<Self>) {
        if self.history_code_active() {
            self.return_to_live_code(cx);
        }
        if self.code_mode == crate::CodeMode::Disassembly {
            self.set_code_mode(crate::CodeMode::Mixed, cx);
        }
        let split_role = self.presentations.views.get(&PanelKind::Source)
            .filter(|_| self.split_source_visible())
            .and_then(|view| view.selected.as_ref());
        if let Some((role, (path, line))) = split_role.zip(self.active_source_location(cx)) {
            let owner = self.file_role(role, &path).clone();
            self.code_sources.state.browse(&owner, bkpt_debug_model::SourceLocation { path: path.to_string_lossy().into_owned(), line });
            self.select_view_core(PanelKind::Source, owner, cx);
        } else {
            self.keep_opened_file_at_current_stop();
        }
        if !self.layout.is_active(PanelKind::Source.primary()) {
            self.reveal_source(cx);
        }
    }
    pub fn reveal_source(&mut self, cx: &mut Context<Self>) {
        self.reveal_panel(PanelKind::Source, cx);
    }
    pub fn reveal_panel(&mut self, kind: PanelKind, cx: &mut Context<Self>) {
        if !self.panel_available(kind) { return; }
        crate::layout::reveal_panel(&mut self.layout, kind);
        if matches!(kind, PanelKind::Evidence | PanelKind::DebugTimeline)
            && !self.recordings.active() && self.live.snapshot.connection.is_some() {
            self.refresh_live_evidence(cx);
        }
        cx.notify();
    }
    pub fn panel_is_open(&self, kind: PanelKind) -> bool {
        self.layout.is_open(kind.primary())
    }

    pub fn panel_is_active(&self, kind: PanelKind) -> bool {
        self.layout.is_active(kind.primary())
    }

    /// An open Instruments or Traces tab keeps the bench visible to this workspace.
    pub fn bench_views_shown(&self) -> bool {
        self.panel_is_open(PanelKind::Instruments) || self.panel_is_open(PanelKind::Traces)
    }

    /// Opens a panel where `reveal_panel` would, leaving the tab that was
    /// showing in that tile in front.
    pub fn show_panel_in_background(&mut self, kind: PanelKind, cx: &mut Context<Self>) {
        if self.panel_is_open(kind) || !self.panel_available(kind) {
            return;
        }
        let shown: Vec<PanelInstance> = self
            .layout
            .open_panels()
            .into_iter()
            .filter(|panel| self.layout.is_active(*panel))
            .collect();
        crate::layout::reveal_panel(&mut self.layout, kind);
        let front = self
            .layout
            .find_tile_of(kind.primary())
            .and_then(|tile| self.layout.tile_items(tile))
            .and_then(|items| items.into_iter().find(|panel| shown.contains(panel)));
        if let Some(front) = front {
            self.layout.open(front, true);
        }
        cx.notify();
    }

    pub fn open_project_setup(&mut self, cx: &mut Context<Self>) {
        self.open_setup(cx);
    }

    pub fn open_setup(&mut self, cx: &mut Context<Self>) {
        self.show_build = false;
        self.show_external_tools = false;
        self.layout.close(PanelKind::Targets.primary());
        self.reveal_panel(PanelKind::Targets, cx);
    }
    pub fn set_source(&mut self, view: AnyView, cx: &mut Context<Self>) {
        self.source = Some(view);
        cx.notify();
    }
    pub fn set_transport_tools(&mut self, view: AnyView, cx: &mut Context<Self>) {
        self.transport_tools = Some(view);
        cx.notify();
    }
    pub fn set_build_view(&mut self, view: AnyView, toolbar: impl Fn() -> AnyElement + 'static, cx: &mut Context<Self>) {
        self.build_view = Some(view);
        self.build_toolbar = Some(Box::new(toolbar));
        cx.notify();
    }
    pub fn show_build_workflow(&mut self, cx: &mut Context<Self>) {
        self.show_build = true;
        self.show_external_tools = false;
        self.reveal_panel(PanelKind::Targets, cx);
        cx.notify();
    }
    pub fn showing_build_tools(&self) -> bool {
        self.show_external_tools && matches!(self.tool_section, ToolSection::Build | ToolSection::Vendor)
    }

    pub fn showing_vendor_tools(&self) -> bool {
        self.show_external_tools && self.tool_section == ToolSection::Vendor
    }

    pub fn open_vendor_tools(&mut self, cx: &mut Context<Self>) {
        self.open_tool_section(ToolSection::Vendor, cx);
    }

    pub fn open_build_tools(&mut self, cx: &mut Context<Self>) {
        self.open_tool_section(ToolSection::Build, cx);
    }

    pub(crate) fn open_tool_section(&mut self, section: ToolSection, cx: &mut Context<Self>) {
        if section == ToolSection::Build { self.show_build = true; }
        self.tool_section = section;
        self.show_external_tools = true;
        self.reveal_panel(PanelKind::Targets, cx);
        cx.notify();
    }

    pub(crate) fn target_workflow(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut tabs = div().flex().flex_wrap().items_center().flex_shrink_0().gap(sp(6.)).p(sp(6.))
            .border_b_1().border_color(p.border)
            .child(button("target-debug", "Debug", p)
                .when(!self.show_build && !self.show_external_tools, |tab| tab.bg(p.accent_soft))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_build = false;
                    this.show_external_tools = false;
                    cx.notify();
                })))
            .child(button("external-tools-tab", "Tools", p)
                .when(self.show_external_tools, |tab| tab.bg(p.accent_soft))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.show_external_tools {
                        this.tool_section = ToolSection::Debug;
                        this.show_external_tools = true;
                        cx.notify();
                    }
                })));
        if self.build_view.is_some() {
            tabs = tabs.child(div().flex_1());
            if self.show_external_tools || self.show_build {
                tabs = tabs.child(button("target-build", "Project tasks & settings", p)
                    .when(self.show_build && !self.show_external_tools, |tab| tab.bg(p.accent_soft))
                    .on_click(cx.listener(|this, _, _, cx| this.show_build_workflow(cx))));
            }
            if self.show_build && !self.show_external_tools {
                tabs = tabs.child(button("reset-project-setup", "Start over…", p)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DebugEvent::ResetProjectSetup))));
            }
            if !self.show_external_tools {
                tabs = tabs.child(Button::new("bkpt-setup-wizard")
                    .small()
                    .primary()
                    .label("Set up with agent…")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_build_workflow(cx);
                        cx.emit(DebugEvent::SetupWithAgent);
                    })));
            }
        }
        let mut page = div().size_full().flex().flex_col().min_h_0().child(tabs);
        if self.show_external_tools {
            let mut sections = div().flex().flex_wrap().flex_shrink_0().gap(sp(4.)).p(sp(6.));
            for (section, id, label) in [
                (ToolSection::Debug, "tools-debug", "Debug & analysis"),
                (ToolSection::Simulators, "tools-simulators", "Simulators"),
                (ToolSection::Flash, "tools-flash", "Flash commands"),
                (ToolSection::Bkpt, "tools-bkpt", "BKPT Tools"),
                (ToolSection::Vendor, "tools-vendor", "Vendor CLIs"),
                (ToolSection::Build, "tools-build", "Build tools"),
            ] {
                if section == ToolSection::Build && !self.show_build { continue; }
                if matches!(section, ToolSection::Build | ToolSection::Vendor) && self.build_view.is_none() { continue; }
                sections = sections.child(button(id, label, p)
                    .when(self.tool_section == section, |item| item.bg(p.accent_soft))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tool_section = section;
                        if section == ToolSection::Simulators { this.ensure_simulator_providers(cx); }
                        cx.notify();
                    })));
            }
            page = page.child(sections);
        }
        let body = if self.show_external_tools && !self.showing_build_tools() {
            div().id(if self.tool_section == ToolSection::Bkpt { "bkpt-tools-page" } else { "external-tools-page" }).debug_selector(|| "external-tools-page".into())
                .flex_1().min_h_0().overflow_y_scroll().p(sp(12.))
                .when(matches!(self.tool_section, ToolSection::Debug | ToolSection::Bkpt), |body| body.children(self.app_settings.clone()))
                .when(self.tool_section == ToolSection::Simulators, |body| body.children(self.simulators_view.clone()))
                .when(self.tool_section == ToolSection::Flash, |body| {
                    if let Some(setup) = &self.live.setup {
                        body.child(self.flash_settings(setup, cx))
                    } else {
                        body.child("Set up a debug target before adding flash commands.")
                    }
                })
                .when(matches!(self.tool_section, ToolSection::Debug | ToolSection::Bkpt) && self.app_settings.is_none(), |body| body.child("Application settings are unavailable."))
                .into_any_element()
        } else if let Some(build) = self.build_view.as_ref().filter(|_| self.show_build || self.showing_build_tools()) {
            build.clone().into_any_element()
        } else {
            self.targets(p, cx)
        };
        page.child(body).into_any_element()
    }
    pub fn set_code_impact_factory(
        &mut self,
        create: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
        cx: &mut Context<Self>,
    ) {
        self.code_impact_factory = Some(Box::new(create));
        cx.notify();
    }
    /// Registers a view the host application owns for `kind`. The view is created
    /// the first time its panel is shown and dropped when the panel closes.
    pub fn set_host_view_factory(
        &mut self,
        kind: PanelKind,
        create: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
        cx: &mut Context<Self>,
    ) {
        self.host_views.insert(kind, HostView { create: Box::new(create), view: None });
        cx.notify();
    }
    pub fn has_host_view(&self, kind: PanelKind) -> bool {
        self.host_views.contains_key(&kind)
    }
    pub(crate) fn host_view(&mut self, kind: PanelKind, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyView> {
        let host = self.host_views.get_mut(&kind)?;
        if host.view.is_none() {
            host.view = Some((host.create)(window, cx));
        }
        host.view.clone()
    }
    pub(crate) fn has_code_impact(&self) -> bool {
        self.code_impact_factory.is_some()
    }
    pub fn code_impact(&self) -> Option<AnyView> {
        self.code_impact.clone()
    }
    pub fn code_impact_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyView> {
        if self.code_impact.is_none() {
            // Lazy creation keeps an unopened view from polling editor buffers.
            self.code_impact = self.code_impact_factory.as_ref().map(|create| create(window, cx));
        }
        self.code_impact.clone()
    }
    fn node(
        &self,
        node: &LayoutNode<PanelInstance>,
        path: NodePath,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            LayoutNode::Tile { id, panels, active } => self.tile(*id, panels, *active, p, cx),
            LayoutNode::Split {
                axis,
                weights,
                children,
            } => {
                va_gpui_kit::tiling::split(
                    "debug",
                    &path,
                    *axis,
                    weights,
                    children.len(),
                    Some(sp(self.view_style.spacing)),
                    false,
                    p,
                    cx,
                    |index, cx| match children.get(index) {
                        Some(child) => {
                            let mut child_path = path.clone();
                            child_path.push(index);
                            self.node(child, child_path, p, cx)
                        }
                        None => div().into_any_element(),
                    },
                    |this: &mut Self, path, index, value, cx| {
                        this.layout.set_ratio(path, index, value);
                        cx.notify();
                    },
                )
            }
        }
    }
}

pub(crate) fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    p: &Palette,
) -> Checkbox {
    let id = id.into();
    let selector = id.to_string();
    let label_selector = format!("{selector}-label");
    let label = label.into();
    let hover = p.surface_hover;
    // The native checkbox reserves the same square for both states. Keep the
    // label separate so font fallback for checkmark glyphs cannot move it.
    Checkbox::new(id)
        .debug_selector(|| selector)
        .small()
        .checked(checked)
        .px(sp(8.))
        .py(sp(3.))
        .rounded(sp(R_SM))
        .border_1()
        .border_color(p.border)
        .bg(p.surface_3)
        .text_size(sp(11.5))
        .items_center()
        .gap(sp(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .when(!label.is_empty(), |checkbox| {
            checkbox.child(
                div()
                    .id(SharedString::from(label_selector.clone()))
                    .debug_selector(|| label_selector)
                    .whitespace_nowrap()
                    .child(label),
            )
        })
}

/// One bordered group of toggles; the active segment is tinted. Each
/// button keeps its own id, selector and click handler.
pub fn segmented(id: &'static str, segments: Vec<(Button, bool)>, radius: f32, cx: &App) -> Stateful<Div> {
    let p = current_palette(cx);
    let clear = Rgba { a: 0., ..p.surface };
    let mut group = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_none()
        .items_center()
        .border_1()
        .border_color(p.border_faint)
        .rounded(sp(radius / 3.))
        .overflow_hidden();
    for (index, (button, active)) in segments.into_iter().enumerate() {
        let look = ButtonCustomVariant::new(cx)
            .color(if active { p.surface_hover } else { clear }.into())
            .foreground(if active { p.text } else { p.text_dim }.into())
            .border(clear.into())
            .hover(p.surface_hover.into())
            .active(p.surface_hover.into());
        let button = button.custom(look).rounded(px(0.));
        group = group.when(index > 0, |group| group.child(div().w(px(1.)).h(sp(18.)).bg(p.border_faint))).child(button);
    }
    group
}

pub(crate) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    p: &Palette,
) -> Stateful<Div> {
    let hover = p.surface_hover;
    let id = id.into();
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(|| selector)
        .px(sp(8.))
        .py(sp(3.))
        .rounded(sp(R_SM))
        .text_size(sp(11.5))
        .flex()
        .items_center()
        .gap(sp(4.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(label.into())
}
impl Render for DebugWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.input_observer.is_none() {
            self.input_observer = Some(cx.observe(&cx.entity(), |this, _, cx| {
                this.inputs_dirty = true;
                if this.reconcile_target_panels(false) { cx.notify(); }
            }));
        }
        self.history_code_input(window, cx);
        self.prune_panel_bodies();
        let key = (current_palette(cx), va_gpui_kit::theme::ui_scale());
        if self.panel_theme.as_ref() != Some(&key) {
            self.panel_theme = Some(key);
            self.live.trace_ui.controls.borrow_mut().clear();
            self.notify_panel_bodies(&PanelKind::ALL, cx);
        }
        #[cfg(feature = "automation")]
        self.tab_geometry.borrow_mut().clear();
        let _frame = self.perf.frame_begin();
        if std::mem::take(&mut self.inputs_dirty) {
            {
                let _t = self.perf.scope(crate::perf::Scope::WorkspaceInputs);
                self.inputs(window, cx);
            }
            let _save = self.perf.scope(crate::perf::Scope::SaveLayout);
            self.save_layout();
        }
        if self.panel_dragging && !cx.has_active_drag() {
            self.panel_dragging = false;
        }
        let p = current_palette(cx);
        let controls = div().w_full().flex().flex_col()
            .rounded(sp(self.view_style.radius)).border_1().border_color(p.border)
            .overflow_hidden().child(self.transport(&p, cx));
        let controls = va_gpui_kit::frame::rounded_content(controls, sp(self.view_style.radius), p.surface)
            .flex_none().h_auto();
        let mut root = div()
            .id("debug-workspace")
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.surface)
            .text_color(p.text)
            .font_family(UI_FONT)
            .on_drop(cx.listener(|this, drag: &FileDrag, _, cx| {
                this.layout.open(PanelKind::Source.primary(), true);
                cx.emit(DebugEvent::OpenFile(drag.path.clone()));
                cx.notify();
            }))
            .child(div().flex_shrink_0().px(sp(self.view_style.spacing)).pt(sp(self.view_style.spacing))
                .child(controls));
        if let Some(banner) = self.render_message_banner(&p, cx) {
            root = root.child(banner);
        }
        if let Some(reason) = &self.panel_error {
            root = root.child(div().px(sp(12.)).text_size(sp(11.)).child(reason.clone()));
        }
        if let Some(reason) = &self.layout_error {
            root = root.child(
                div()
                    .px(sp(8.))
                    .text_size(sp(11.))
                    .text_color(p.warn)
                    .child(reason.clone()),
            );
        }
        if let Some(reason) = &self.default_layout_error {
            root = root.child(div().px(sp(8.)).text_size(sp(11.)).text_color(p.warn).child(reason.clone()));
        }
        let body = match &self.layout.root {
            Some(node) => self.node(node, Vec::new(), &p, cx),
            None => div()
                .flex_1()
                .text_size(sp(13.))
                .text_color(p.text_dim)
                .child("Open the layout menu to add a view or restore the default layout.")
                .into_any_element(),
        };
        let root = root.child(div().flex_1().min_w_0().min_h_0().flex().p(sp(self.view_style.spacing)).child(body));
        if self.perf.enabled() {
            crate::perf::Measured::new(self.perf.clone(), root.into_any_element()).into_any_element()
        } else {
            root.into_any_element()
        }
    }
}
