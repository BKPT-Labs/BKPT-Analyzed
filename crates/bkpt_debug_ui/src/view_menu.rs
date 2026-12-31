// SPDX-License-Identifier: GPL-3.0-or-later
//! A floating view picker: no extra toolbar row or layout shift when it opens.
use crate::{layout_state::LayoutMode, DebugWorkspace, PanelKind};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
    popover::Popover,
    slider::{Slider, SliderEvent, SliderState},
};
use va_gpui_kit::theme::{ Palette, ThemeKind, R_LG, sp};

pub(crate) struct ViewLocator {
    bright: bool,
    radius: f32,
    _pulse: Option<Task<()>>,
}

impl ViewLocator {
    fn new(radius: f32, cx: &mut Context<Self>) -> Self {
        let pulse = (!cx.reduce_motion()).then(|| cx.spawn(async move |this, cx| {
            for bright in [false, true, false, true] {
                cx.background_executor().timer(std::time::Duration::from_millis(350)).await;
                if this.update(cx, |this, cx| { this.bright = bright; cx.notify(); }).is_err() { break; }
            }
        }));
        Self { bright: true, radius, _pulse: pulse }
    }
}

impl Render for ViewLocator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().rounded(sp(self.radius))
            .bg(va_gpui_kit::theme::alpha(rgb(0x3b82f6), 0.22))
            .opacity(if self.bright || cx.reduce_motion() { 1. } else { 0.45 })
    }
}

pub(crate) struct ViewStyling {
    radius: Entity<SliderState>,
    spacing: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl ViewStyling {
    fn new(owner: WeakEntity<DebugWorkspace>, style: crate::layout_state::ViewStyle, cx: &mut Context<Self>) -> Self {
        let radius = cx.new(|_| SliderState::new().min(0.).max(12.).step(1.).default_value(style.radius));
        let spacing = cx.new(|_| SliderState::new().min(0.).max(12.).step(1.).default_value(style.spacing));
        let subscriptions = [(radius.clone(), true), (spacing.clone(), false)].into_iter().map(|(slider, is_radius)| {
            let owner = owner.clone();
            cx.subscribe(&slider, move |_, _, event: &SliderEvent, cx| {
                let SliderEvent::Change(value) = event;
                if let Err(error) = owner.update(cx, |workspace, cx| {
                    let value = value.start().round().clamp(0., 12.);
                    let current = if is_radius { &mut workspace.view_style.radius } else { &mut workspace.view_style.spacing };
                    if *current == value { return; }
                    *current = value;
                    workspace.save_layout();
                    cx.notify();
                }) { log::debug!("View styling owner closed: {error}"); }
                cx.notify();
            })
        }).collect();
        Self { radius, spacing, _subscriptions: subscriptions }
    }
}

impl Render for ViewStyling {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = va_gpui_kit::theme::current_palette(cx);
        let mut controls = div().flex().flex_col().gap(sp(16.)).p(sp(10.));
        for (label, selector, slider) in [
            ("Radius", "view-radius-slider", &self.radius),
            ("Spacing", "view-spacing-slider", &self.spacing),
        ] {
            controls = controls.child(div().flex().flex_col().gap(sp(8.))
                .child(div().flex().justify_between().child(label)
                    .child(format!("{} px", slider.read(cx).value())))
                .child(div().id(selector).debug_selector(move || selector.into()).w_full().py(sp(4.))
                    .child(Slider::new(slider)))
                .child(div().flex().justify_between().text_color(p.text_dim).text_size(sp(10.))
                    .child("0").child("12")));
        }
        controls.child(div().text_size(sp(11.)).text_color(p.text_dim)
            .child("Changes apply live and are saved with this layout."))
    }
}

impl DebugWorkspace {
    pub(crate) fn target_architecture(&self) -> &str {
        if self.recordings.active() {
            if let Some(source) = self.live.snapshot.history.selected.as_ref()
                .and_then(|recording| recording.summary.meta.as_ref())
                .and_then(|meta| meta.capture_source.as_deref())
            {
                return if source.starts_with("riscv-ntrace") { "riscv" } else { "cortex-m" };
            }
        }
        self.live.snapshot.architecture.as_deref()
            .or_else(|| self.live.setup.as_ref().map(|setup| setup.local.hardware.architecture.as_str()))
            .unwrap_or("")
    }

    pub(crate) fn target_feature_visible(&self, feature: &str) -> bool {
        // Every core has a recorder and a capture of its own, and these views show all of them.
        // Source navigation must not change admission.
        if let Some(setup) = self.live.setup.as_ref().filter(|_| matches!(feature, "etm" | "hardware_trace" | "swo_itm" | "pc_sampling")) {
            return setup.session.cores.iter().any(|core| self.core_feature_visible(Some(&core.role), feature));
        }
        let role = self.presentations.views.get(&PanelKind::Source)
            .and_then(|view| view.selected.as_ref()).or(self.live.single_core.as_ref());
        self.core_feature_visible(role, feature)
    }

    pub(crate) fn core_feature_visible(&self, role: Option<&bkpt_debug_model::config::CoreRole>, feature: &str) -> bool {
        let endpoint = role.and_then(|role| self.live.snapshot.connection.as_ref()?.cores().get(role))
            .map(|core| core.endpoint.as_str());
        let report = self.live.snapshot.target_capabilities.as_ref();
        let support = report.and_then(|report| report.cores.iter()
            .find(|core| Some(core.core_id.as_str()) == endpoint)
            .and_then(|core| core.features.get(feature)));
        feature_visible(self.target_architecture(), feature, support.map(|support| &support.state))
    }

    pub(crate) fn panel_available(&self, kind: PanelKind) -> bool {
        match kind {
            PanelKind::ItmConsole => self.target_feature_visible("swo_itm"),
            PanelKind::PcSampling => self.target_feature_visible("pc_sampling"),
            PanelKind::HardwareTrace => self.target_feature_visible("hardware_trace") || self.target_feature_visible("etm"),
            // Offline recordings can still be opened without live capture support.
            _ => true,
        }
    }

    pub(crate) fn panel_title(&self, kind: PanelKind) -> &'static str {
        match kind {
            PanelKind::EtmHistory if self.target_architecture() == "riscv" => "N-Trace History",
            PanelKind::HardwareTrace if self.target_architecture() == "riscv" => "N-Trace Setup",
            _ => kind.title(),
        }
    }

    pub(crate) fn reconcile_target_panels(&mut self, force: bool) -> bool {
        use va_gpui_kit::saved_layout::SavedLayout;
        // A disconnect clears capabilities; it must not undo layout edits made
        // during the session. Setup/replay changes can still select a profile.
        if !force && !self.recordings.active()
            && (self.live.snapshot.connection.is_none() || self.live.snapshot.target_capabilities.is_none()) {
            return false;
        }
        let hidden = [PanelKind::ItmConsole, PanelKind::PcSampling, PanelKind::HardwareTrace]
            .into_iter().filter(|kind| !self.panel_available(*kind)).collect::<Vec<_>>();
        let architecture = match self.target_architecture() { "" => "cortex-m", value => value };
        let key = format!("{architecture}:{hidden:?}");
        if self.target_layout_key.as_ref() == Some(&key) { return false; }
        let current = SavedLayout::capture(&self.layout, |panel| panel.kind);
        if let Some(previous) = self.target_layout_key.take() {
            self.target_layouts.insert(previous, current);
        } else {
            // Preserve the unrestricted starting layout before first hiding Arm
            // panels for a RISC-V project.
            self.target_layouts.entry("cortex-m:[]".into()).or_insert(current);
        }
        if let Some(saved) = self.target_layouts.get(&key) {
            if let Ok(layout) = saved.restore(|kind| Some(kind.primary())) { self.layout = layout; }
        }
        for panel in self.layout.open_panels() {
            if hidden.contains(&panel.kind) { self.layout.close(panel); }
        }
        self.target_layout_key = Some(key);
        true
    }

    pub(crate) fn locate_panel(&mut self, kind: Option<PanelKind>, cx: &mut Context<Self>) {
        let kind = kind.filter(|kind| self.panels().iter().any(|panel| panel.kind == *kind));
        if self.locating_panel != kind {
            self.locating_panel = kind;
            self.panel_locator = kind.map(|_| cx.new(|cx| ViewLocator::new(self.view_style.radius, cx)));
            cx.notify();
        }
    }

    /// The switch between the two layouts, then the menu of the views, each behind a line.
    pub(crate) fn layout_controls(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let segments = LayoutMode::ALL.into_iter().map(|mode| {
            let (id, tooltip) = match mode {
                LayoutMode::Debug => ("workspace-debug", "Show your layout for debugging"),
                LayoutMode::Dev => ("workspace-dev", "Show your layout for reading and writing code"),
            };
            let button = Button::new(id).ghost().xsmall().h(sp(22.)).px(sp(6.))
                .debug_selector(move || id.into())
                .child(div().text_size(sp(11.)).child(mode.title()))
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, _, cx| this.set_layout_mode(mode, cx)));
            (button, self.layout_mode == mode)
        }).collect();
        let part = || div().flex().items_center().px(sp(8.)).border_l_1().border_color(p.border);
        div().flex().flex_shrink_0().items_stretch()
            .child(part().child(crate::segmented("workspace-modes", segments, 3., cx)))
            .child(part().child(self.view_menu(p, cx)))
            .into_any_element()
    }

    fn view_menu(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        let p = *p;
        Popover::new("debug-layout-menu")
            .anchor(gpui::Anchor::TopRight)
            .rounded(sp(R_LG))
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                if !open {
                    this.locate_panel(None, cx);
                    this.styling_controls = None;
                }
            }))
            .trigger(
                Button::new("debug-layout-trigger")
                    .debug_selector(|| "debug-layout-trigger".into())
                    .ghost()
                    .small()
                    // The brand mark keeps its colours, so it is an image and not a tinted icon.
                    .child(img(if p.kind == ThemeKind::Light {
                        "icons/analyzed_on_light.svg"
                    } else {
                        "icons/analyzed_on_dark.svg"
                    }).size(sp(18.)).flex_shrink_0())
                    .child(div().flex_none().line_height(relative(1.)).child("Views"))
                    .dropdown_caret(true)
                    .tooltip("Show and arrange views"),
            )
            .content(move |_, window, cx| {
                if let Some(controls) = owner.upgrade().and_then(|workspace| workspace.read(cx).styling_controls.clone()) {
                    let workspace = owner.clone();
                    let popup = cx.entity();
                    return div().w(sp(248.)).text_size(sp(12.))
                        .child(Button::new("view-styling-back").ghost().small().label("← Views")
                            .debug_selector(|| "view-styling-back".into())
                            .on_click(move |_, _, cx| {
                                if let Err(error) = workspace.update(cx, |this, _| this.styling_controls = None) {
                                    log::debug!("View picker owner closed: {error}");
                                }
                                popup.update(cx, |_, cx| cx.notify());
                            }))
                        .child(div().px(sp(10.)).pt(sp(8.)).font_weight(FontWeight::SEMIBOLD).child("Styling"))
                        .child(controls).into_any_element();
                }
                let open = owner
                    .upgrade()
                    .map(|w| w.read(cx).panels())
                    .unwrap_or_default();
                let mut content = div()
                    .id("view-menu-scroll")
                    .w(sp(248.))
                    .max_h(window.viewport_size().height - sp(32.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(sp(3.))
                    .text_size(sp(12.))
                    .child(
                        div()
                            .px(sp(8.))
                            .py(sp(6.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Views"),
                    );
                let popup = cx.entity();
                let child_inset = sp(40.);
                let check_width = sp(14.);
                let check_gap = sp(8.);
                let child_label_inset = child_inset + check_width + check_gap;
                let mut first_section = true;
                let mut section = |id: &'static str, label: &'static str, cx: &App| {
                    let workspace = owner.clone();
                    let popup = popup.clone();
                    let collapsed = DebugWorkspace::section_collapsed(id, cx);
                    let selector = format!("views-section-{id}");
                    let header = Button::new(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone().into())
                        .ghost().small().w_full().justify_start().px(sp(8.))
                        .icon(if collapsed { gpui_component::IconName::ChevronRight } else { gpui_component::IconName::ChevronDown })
                        .label(label)
                        .on_click(move |_, _, cx| {
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.locate_panel(None, cx);
                                workspace.toggle_view_section(id, cx);
                            });
                            popup.update(cx, |_, cx| cx.notify());
                        });
                    let row = div().flex_none().when(!first_section, |row| {
                        row.border_t_1().border_color(p.border).pt(sp(3.))
                    }).child(header);
                    first_section = false;
                    (row, collapsed)
                };
                for (id, name, kinds) in [
                    ("viewalyzer", "ViewAlyzer", vec![PanelKind::ViewAlyzerTraces,PanelKind::ViewAlyzerTimeline,PanelKind::ViewAlyzerLog]),
                    ("workspace", "Workspace", vec![PanelKind::Source, PanelKind::Targets]),
                    (
                        "recording", "Recording & replay",
                        vec![PanelKind::Evidence, PanelKind::DebugTimeline],),
                    (
                        "inspection", "Inspection",
                        vec![
                            PanelKind::CallStack,
                            PanelKind::Watch,
                            PanelKind::Registers,
                            PanelKind::Memory,
                            PanelKind::Breakpoints,
                            PanelKind::FaultAnalyzer,
                            PanelKind::Symbols,
                            PanelKind::Peripherals,
                        ],
                    ),
                    (
                        "trace", "Trace & capture",
                        vec![
                            PanelKind::EtmHistory,
                            PanelKind::EtmFunctions,
                            PanelKind::EtmCallGraph,
                            PanelKind::ItmConsole,
                            PanelKind::PcSampling,
                            PanelKind::HardwareTrace,
                            PanelKind::Traces,
                            PanelKind::Events,
                        ],
                    ),
                    (
                        "experimental", "Experimental",
                        vec![PanelKind::CodeImpact, PanelKind::CapabilityGraph, PanelKind::Instruments],
                    ),
                ] {
                    let viewalyzer = name == "ViewAlyzer";
                    if viewalyzer && !owner.upgrade().is_some_and(|w| w.read(cx).transport_tools.is_some()) { continue; }
                    let (header, collapsed) = section(id, name, cx);
                    content = content.child(header);
                    if collapsed { continue; }
                    if viewalyzer {
                        let enabled = crate::ViewAlyzerTools::enabled(cx);
                        let workspace = owner.clone();
                        let popup = cx.entity();
                        content = content.child(div().id("enable-viewalyzer").debug_selector(|| "enable-viewalyzer".into())
                            .pl(child_inset).pr(sp(8.)).py(sp(4.)).rounded(sp(4.)).flex().items_center().gap(check_gap).cursor_pointer()
                            .hover(move |s| s.bg(p.surface_hover))
                            .child(div().w(check_width).text_color(p.text_dim).child(if enabled { "✓" } else { "" }))
                            .child("Enable ViewAlyzer")
                            .on_click(move |_, _, cx| {
                                if let Err(error) = workspace.update(cx, |view,cx| view.toggle_viewalyzer(cx)) { log::debug!("View picker owner closed: {error}"); }
                                popup.update(cx, |_,cx| cx.notify());
                            }));
                        if !enabled { continue; }
                    }
                    for kind in kinds {
                        if !owner.upgrade().is_some_and(|workspace| workspace.read(cx).view_refusal(kind, cx).is_none()) {
                            continue;
                        }
                        let checked = open.iter().any(|panel| panel.kind == kind);
                        let workspace = owner.clone();
                        let hover_workspace = owner.clone();
                        let popup = cx.entity();
                        content = content.child(
                            div()
                                .id(("view-choice", kind as usize))
                                .debug_selector(move || format!("view-choice-{kind:?}"))
                                .pl(child_inset).pr(sp(8.))
                                .py(sp(4.))
                                .rounded(sp(4.))
                                .flex()
                                .items_center()
                                .gap(check_gap)
                                .cursor_pointer()
                                .hover(move |s| s.bg(p.surface_hover))
                                .child(div().w(check_width).text_color(p.text_dim).child(if checked {
                                    "✓"
                                } else {
                                    ""
                                }))
                                .child(owner.upgrade().map_or(kind.title(), |workspace| workspace.read(cx).panel_title(kind)))
                                .on_hover(move |hovered, _, cx| {
                                    if let Err(error) = hover_workspace.update(cx, |this, cx| {
                                        if *hovered {
                                            this.locate_panel(Some(kind), cx);
                                        } else if this.locating_panel == Some(kind) {
                                            this.locate_panel(None, cx);
                                        }
                                    }) { log::debug!("View picker owner closed: {error}"); }
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = workspace.update(cx, |this, cx| {
                                        this.locate_panel(None, cx);
                                        if checked {
                                            this.close_panel(kind.primary(), cx);
                                        } else {
                                            this.reveal_panel(kind, cx);
                                        }
                                    });
                                    popup.update(cx, |_, cx| cx.notify());
                                }),
                        );
                    }
                }
                let workspace = owner.clone();
                let popup = cx.entity();
                let save_workspace = owner.clone();
                let save_popup = popup.clone();
                let reset_workspace = owner.clone();
                let reset_popup = popup.clone();
                let style_workspace = owner.clone();
                let style_popup = popup.clone();
                let (follow, highlights) = owner.upgrade().map_or((false, false), |workspace| {
                    let workspace = workspace.read(cx);
                    (workspace.live.follow_agent, workspace.live.agent_feedback.enabled)
                });
                // The agent choices sit with the styling settings, as checked items.
                let agent_choice = |id: &'static str,
                                    label: &'static str,
                                    tooltip: &'static str,
                                    checked: bool,
                                    toggle: fn(&mut DebugWorkspace, &mut Context<DebugWorkspace>)| {
                    let workspace = owner.clone();
                    let popup = popup.clone();
                    div()
                        .id(id)
                        .debug_selector(move || id.to_owned())
                        .pl(child_inset).pr(sp(8.))
                        .py(sp(4.))
                        .rounded(sp(4.))
                        .flex()
                        .items_center()
                        .gap(check_gap)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.surface_hover))
                        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx))
                        .child(div().w(check_width).text_color(p.text_dim).child(if checked { "✓" } else { "" }))
                        .child(label)
                        .on_click(move |_, _, cx| {
                            if let Err(error) = workspace.update(cx, |this, cx| toggle(this, cx)) {
                                log::debug!("View picker owner closed: {error}");
                            }
                            popup.update(cx, |_, cx| cx.notify());
                        })
                };
                let (agent_header, collapsed) = section("agent", "Agent", cx);
                let content = content.child(agent_header).when(!collapsed, |content| content
                    .child(agent_choice(
                        "follow-debug-agent",
                        "Follow agent",
                        "Follow the agent's core, source and frame. Saved for this project; can be enabled before attaching",
                        follow,
                        DebugWorkspace::toggle_follow_agent,
                    ))
                    .child(agent_choice(
                        "debug-agent-highlights",
                        "AI highlights",
                        "Briefly highlight views updated by agent actions; respects reduced motion",
                        highlights,
                        DebugWorkspace::toggle_agent_highlights,
                    )));
                let (layout_header, collapsed) = section("layout", "Layout", cx);
                let mode = owner.upgrade().map_or_else(LayoutMode::default, |workspace| workspace.read(cx).layout_mode).title();
                content.child(layout_header).when(!collapsed, |content| content.child(
                    div()
                        .child(Button::new("view-styling").ghost().small().w_full().justify_start().pl(child_label_inset).label("Styling…")
                            .debug_selector(|| "view-styling".into())
                            .on_click(move |_, _, cx| {
                                if let Err(error) = style_workspace.update(cx, |this, cx| {
                                    this.locate_panel(None, cx);
                                    let owner = cx.weak_entity();
                                    let style = this.view_style;
                                    this.styling_controls = Some(cx.new(|cx| ViewStyling::new(owner, style, cx)));
                                }) { log::debug!("View picker owner closed: {error}"); }
                                style_popup.update(cx, |_, cx| cx.notify());
                            }))
                        .child(
                            Button::new("reset-debug-layout")
                                .ghost()
                                .small()
                                .w_full()
                                .justify_start().pl(child_label_inset)
                                .label(format!("Restore {mode} default"))
                                .tooltip(format!("Apply your saved default of the {mode} layout"))
                                .on_click(move |_, _, cx| {
                                    let _ = workspace.update(cx, |this, cx| {
                                        this.locate_panel(None, cx);
                                        this.reset_layout(cx);
                                    });
                                    popup.update(cx, |_, cx| cx.notify());
                                }),
                        )
                        .child(Button::new("save-default-debug-layout").ghost().small().w_full().justify_start().pl(child_label_inset)
                            .debug_selector(|| "save-default-debug-layout".into())
                            .label(format!("Save as {mode} default"))
                            .tooltip(format!("Use this arrangement as the {mode} layout of new workspaces"))
                            .on_click(move |_, _, cx| {
                                if let Err(error) = save_workspace.update(cx, |this, cx| this.save_default_layout(cx)) {
                                    log::debug!("View picker owner closed: {error}");
                                }
                                save_popup.update(cx, |_, cx| cx.notify());
                            }))
                        .child(Button::new("reset-default-debug-layout").ghost().small().w_full().justify_start().pl(child_label_inset)
                            .debug_selector(|| "reset-default-debug-layout".into())
                            .label(format!("Reset {mode} default"))
                            .tooltip(format!("Clear your saved default of the {mode} layout and restore the original shipped arrangement"))
                            .on_click(move |_, _, cx| {
                                if let Err(error) = reset_workspace.update(cx, |this, cx| this.reset_default_layout(cx)) {
                                    log::debug!("View picker owner closed: {error}");
                                }
                                reset_popup.update(cx, |_, cx| cx.notify());
                            })),
                )).into_any_element()
            })
            .into_any_element()
    }
}

fn feature_visible(architecture: &str, feature: &str, support: Option<&bkpt_debug_runtime::TargetSupport>) -> bool {
    use bkpt_debug_runtime::TargetSupport;
    match support {
        Some(TargetSupport::Unsupported) => false,
        Some(TargetSupport::Supported) => true,
        _ => !(architecture == "riscv" && matches!(feature, "swo_itm" | "pc_sampling" | "hardware_trace" | "system_registers")),
    }
}

#[cfg(test)]
mod tests {
    use super::{LayoutMode, feature_visible, sp};
    use crate::{DebugWorkspace, PanelKind};
    use gpui::{AppContext, TestAppContext};
    use bkpt_debug_runtime::TargetSupport;

    struct LayoutToolbar(gpui::Entity<DebugWorkspace>);

    impl gpui::Render for LayoutToolbar {
        fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::{prelude::*, div, px};
            let dock = self.0.read(cx).frame_dock_panel(div().size_full().into_any_element(), cx);
            div().flex().w(px(1400.)).h(px(800.))
                .child(div().flex_1().min_w_0().h_full().child(self.0.clone()))
                .child(div().w(px(200.)).h_full().child(dock))
        }
    }

    #[gpui::test]
    fn instruments_follows_the_experimental_section(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| LayoutToolbar(workspace)
        });
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let bounds = |visual: &mut gpui::VisualTestContext, selector| {
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.debug_element_bounds(selector)
            })
        };
        let views = bounds(&mut visual, "debug-layout-trigger").unwrap();
        visual.simulate_click(views.center(), Default::default());
        assert!(bounds(&mut visual, "views-section-experimental").is_some());
        assert!(bounds(&mut visual, "view-choice-Instruments").is_none());
        workspace.update(cx, |workspace, cx| {
            workspace.set_host_view_factory(PanelKind::Instruments, |_, _| unreachable!(), cx);
        });
        let trace = bounds(&mut visual, "views-section-trace").unwrap();
        visual.simulate_click(trace.center(), Default::default());
        let experimental = bounds(&mut visual, "views-section-experimental").unwrap();
        let instruments = bounds(&mut visual, "view-choice-Instruments").unwrap();
        assert!(instruments.origin.y > experimental.origin.y);
        visual.simulate_click(experimental.center(), Default::default());
        assert!(bounds(&mut visual, "views-section-experimental").is_some());
        assert!(bounds(&mut visual, "view-choice-Instruments").is_none());
        let trace = bounds(&mut visual, "views-section-trace").unwrap();
        visual.simulate_click(trace.center(), Default::default());
        visual.update(|_, cx| {
            assert!(!DebugWorkspace::section_collapsed("trace", cx));
            assert!(DebugWorkspace::section_collapsed("experimental", cx));
        });
        assert!(bounds(&mut visual, "view-choice-Instruments").is_none());
    }

    #[gpui::test]
    fn views_menu_styles_panels_in_the_single_workbench(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        let original = workspace.read_with(cx, |workspace, _| workspace.panels());
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| LayoutToolbar(workspace)
        });
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let bounds = |visual: &mut gpui::VisualTestContext, selector| {
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.debug_element_bounds(selector).expect("layout control is visible")
            })
        };
        let dock_inset = |visual: &mut gpui::VisualTestContext| {
            let frame = bounds(visual, "bkpt-dock-frame");
            let content = bounds(visual, "bkpt-dock-content");
            content.origin - frame.origin
        };
        let initial_spacing = workspace.read_with(cx, |workspace, _| sp(workspace.view_style.spacing));
        assert_eq!(dock_inset(&mut visual), gpui::point(initial_spacing, initial_spacing));
        let views = bounds(&mut visual, "debug-layout-trigger");
        visual.simulate_click(views.center(), Default::default());
        let save = bounds(&mut visual, "save-default-debug-layout");
        let reset = bounds(&mut visual, "reset-default-debug-layout");
        assert!(save.origin.y < reset.origin.y, "Reset default is immediately below Save as default");
        let styling = bounds(&mut visual, "view-styling");
        visual.simulate_click(styling.center(), Default::default());
        let radius = bounds(&mut visual, "view-radius-slider");
        visual.simulate_click(gpui::point(radius.right() - gpui::px(1.), radius.center().y), Default::default());
        let spacing = bounds(&mut visual, "view-spacing-slider");
        visual.simulate_click(gpui::point(spacing.left() + gpui::px(1.), spacing.center().y), Default::default());
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.view_style, crate::layout_state::ViewStyle { radius: 12., spacing: 0. });
            assert_eq!(workspace.panels(), original, "Styling preserves the open views");
            let mut reopened = DebugWorkspace::new();
            reopened.restore_layout(workspace.saved_layout()).unwrap();
            assert_eq!(reopened.view_style, workspace.view_style);
        });
        assert_eq!(dock_inset(&mut visual), gpui::point(gpui::px(0.), gpui::px(0.)));
        let back = bounds(&mut visual, "view-styling-back");
        visual.simulate_click(back.center(), Default::default());
        let styling = bounds(&mut visual, "view-styling");
        visual.simulate_click(styling.center(), Default::default());
        workspace.read_with(cx, |workspace, cx| {
            let controls = workspace.styling_controls.as_ref().unwrap().read(cx);
            assert_eq!(controls.radius.read(cx).value().start(), 12.);
            assert_eq!(controls.spacing.read(cx).value().start(), 0.);
        });
    }

    #[gpui::test]
    fn each_layout_button_brings_back_its_own_views_and_default(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let directory = tempfile::tempdir().unwrap();
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            workspace.persist_layout_at(directory.path().join("one.json"));
            workspace.presentations.ensure(PanelKind::Registers, &["left".into(), "right".into()]);
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |_, _| LayoutToolbar(workspace)
        });
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        let click = |visual: &mut gpui::VisualTestContext, selector: &'static str| {
            let bounds = visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.debug_element_bounds(selector).unwrap_or_else(|| panic!("{selector} is not visible"))
            });
            visual.simulate_click(bounds.center(), Default::default());
            visual.run_until_parked();
        };
        let views = |visual: &mut gpui::VisualTestContext| workspace.read_with(visual, |workspace, _| {
            workspace.panels().into_iter().map(|panel| panel.kind).collect::<std::collections::BTreeSet<_>>()
        });
        let change = |visual: &mut gpui::VisualTestContext, close, open: PanelKind| workspace.update(visual, |workspace, cx| {
            workspace.close_panel(PanelKind::primary(close), cx);
            workspace.reveal_panel(open, cx);
        });
        let visual = &mut visual;
        change(visual, PanelKind::Events, PanelKind::Memory);
        let debug = views(visual);
        let registers = workspace.read_with(visual, |workspace, _| workspace.presentations.views[&PanelKind::Registers].slots.clone());

        click(visual, "workspace-dev");
        assert_eq!(views(visual), [PanelKind::Source, PanelKind::Peripherals].into(), "a new Dev layout is code and the SVD registers");
        change(visual, PanelKind::Peripherals, PanelKind::Symbols);
        let dev = views(visual);
        assert_eq!(dev, [PanelKind::Source, PanelKind::Symbols].into());
        click(visual, "debug-layout-trigger");
        click(visual, "save-default-debug-layout");
        visual.simulate_keystrokes("escape");

        click(visual, "workspace-debug");
        assert_eq!(views(visual), debug, "Debug is as it was left");
        workspace.read_with(visual, |workspace, _| {
            assert_eq!(workspace.presentations.views[&PanelKind::Registers].slots, registers, "its views keep their state per core");
            assert!(workspace.default_layout.is_none(), "saving in Dev leaves the Debug default alone");
            assert!(workspace.default_dev_layout.is_some());
        });
        click(visual, "workspace-dev");
        assert_eq!(views(visual), dev);

        // The project opens in the layout that was on; a new one gets both defaults.
        workspace.update(visual, |workspace, _| {
            drop((workspace.layout_file.take(), workspace.default_layout_file.take(), workspace.default_dev_layout_file.take()));
        });
        let kinds = |workspace: &DebugWorkspace| workspace.panels().into_iter().map(|panel| panel.kind).collect::<std::collections::BTreeSet<_>>();
        for (project, first) in [("one.json", &dev), ("two.json", &kinds(&DebugWorkspace::new()))] {
            let reopened = visual.new(|_| DebugWorkspace::new());
            reopened.update(visual, |reopened, cx| {
                reopened.persist_layout_at(directory.path().join(project));
                assert_eq!((&reopened.layout_error, &reopened.default_layout_error), (&None, &None));
                assert_eq!(&kinds(reopened), first, "{project}");
                reopened.set_layout_mode(LayoutMode::Debug, cx);
                if project == "one.json" { assert_eq!(kinds(reopened), debug); }
                reopened.set_layout_mode(LayoutMode::Dev, cx);
                assert_eq!(kinds(reopened), dev, "{project}");
                drop((reopened.layout_file.take(), reopened.default_layout_file.take(), reopened.default_dev_layout_file.take()));
            });
        }
    }

    #[gpui::test]
    fn locator_finishes_after_two_blinks(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| workspace.locate_panel(Some(PanelKind::Events), cx));
        cx.run_until_parked();
        let locator = workspace.read_with(cx, |workspace, _| workspace.panel_locator.clone().unwrap());
        let updates = std::rc::Rc::new(std::cell::Cell::new(0));
        let _subscription = cx.update({
            let updates = updates.clone();
            |cx| cx.observe(&locator, move |_, _| updates.set(updates.get() + 1))
        });
        for bright in [false, true, false, true] {
            cx.executor().advance_clock(std::time::Duration::from_millis(350));
            cx.run_until_parked();
            assert_eq!(locator.read_with(cx, |locator, _| locator.bright), bright);
        }
        cx.executor().advance_clock(std::time::Duration::from_secs(10));
        cx.run_until_parked();
        assert_eq!(updates.get(), 4, "two blinks must finish without a continuing render loop");
    }

    #[gpui::test]
    fn locating_a_view_preserves_the_layout_and_never_opens_a_closed_view(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let before = serde_json::to_value(workspace.saved_layout()).unwrap();
            workspace.locate_panel(Some(PanelKind::Events), cx);
            assert_eq!(workspace.locating_panel, Some(PanelKind::Events));
            assert_eq!(serde_json::to_value(workspace.saved_layout()).unwrap(), before);
            workspace.locate_panel(None, cx);
            assert!(workspace.locating_panel.is_none());
            workspace.close_panel(PanelKind::Events.primary(), cx);
            let closed = serde_json::to_value(workspace.saved_layout()).unwrap();
            workspace.locate_panel(Some(PanelKind::Events), cx);
            assert!(workspace.locating_panel.is_none());
            assert_eq!(serde_json::to_value(workspace.saved_layout()).unwrap(), closed);
        });
    }

    #[gpui::test]
    fn the_bench_is_shown_by_the_final_open_views_of_the_layout_on_screen(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            for kind in [PanelKind::Instruments, PanelKind::Traces] {
                workspace.close_panel(kind.primary(), cx);
            }
            assert!(!workspace.bench_views_shown());
            let neither = workspace.saved_layout();
            // Behind another tab, Instruments still counts, and the tab in front stays.
            let front = workspace.layout.open_panels().into_iter().find(|panel| workspace.layout.is_active(*panel));
            workspace.show_panel_in_background(PanelKind::Instruments, cx);
            assert!(workspace.bench_views_shown());
            assert!(!workspace.layout.is_active(PanelKind::Instruments.primary()));
            assert!(front.is_none_or(|panel| workspace.layout.is_active(panel)));
            // Traces in a split of its own also counts once Instruments closes.
            workspace.layout.open(PanelKind::Traces.primary(), true);
            workspace.close_panel(PanelKind::Instruments.primary(), cx);
            assert!(workspace.bench_views_shown());
            workspace.show_panel_in_background(PanelKind::Instruments, cx);
            assert!(workspace.panel_is_open(PanelKind::Instruments));
            assert!(workspace.bench_views_shown());
            // A saved layout without either replaces the last open one.
            workspace.restore_layout(neither).unwrap();
            assert!(!workspace.bench_views_shown());
        });
    }

    #[gpui::test]
    fn connected_architecture_overrides_setup_and_prunes_saved_arm_panels(cx: &mut TestAppContext) {
        check_target_panels(cx);
    }

    fn check_target_panels(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            setup.local.hardware.architecture = "cortex-m".into();
            workspace.live.setup = Some(setup);
            workspace.live.snapshot.architecture = Some("riscv".into());
            workspace.layout.open(PanelKind::ItmConsole.primary(), true);
            workspace.layout.open(PanelKind::PcSampling.primary(), true);
            workspace.reconcile_target_panels(true);
            assert!(!workspace.layout.is_open(PanelKind::ItmConsole.primary()));
            assert!(!workspace.layout.is_open(PanelKind::PcSampling.primary()));
            workspace.reveal_panel(PanelKind::ItmConsole, cx);
            assert!(!workspace.layout.is_open(PanelKind::ItmConsole.primary()));
            for kind in [PanelKind::Registers, PanelKind::CallStack, PanelKind::Memory, PanelKind::Watch, PanelKind::Breakpoints, PanelKind::EtmHistory] {
                assert!(workspace.panel_available(kind));
            }
            assert_eq!(workspace.panel_title(PanelKind::HardwareTrace), "N-Trace Setup");
            workspace.live.snapshot.architecture = Some("cortex-m".into());
            workspace.reconcile_target_panels(true);
            assert!(workspace.layout.is_open(PanelKind::ItmConsole.primary()));
            assert!(workspace.layout.is_open(PanelKind::PcSampling.primary()));
            workspace.live.snapshot.architecture = Some("riscv".into());
            workspace.reconcile_target_panels(true);
            let mut restored = DebugWorkspace::new();
            restored.restore_layout(serde_json::from_value(serde_json::to_value(workspace.saved_layout()).unwrap()).unwrap()).unwrap();
            restored.live.snapshot.architecture = Some("cortex-m".into());
            restored.reconcile_target_panels(true);
            assert!(restored.layout.is_open(PanelKind::ItmConsole.primary()));
            assert!(restored.layout.is_open(PanelKind::PcSampling.primary()));
        });
    }

    #[test]
    fn architecture_filters_unknown_arm_features_but_explicit_capabilities_win() {
        for feature in ["swo_itm", "pc_sampling", "hardware_trace"] {
            assert!(!feature_visible("riscv", feature, None));
            assert!(!feature_visible("riscv", feature, Some(&TargetSupport::Unknown)));
            assert!(feature_visible("cortex-m", feature, None));
            assert!(feature_visible("riscv", feature, Some(&TargetSupport::Supported)));
            assert!(!feature_visible("cortex-m", feature, Some(&TargetSupport::Unsupported)));
        }
        assert!(feature_visible("riscv", "etm", Some(&TargetSupport::Unknown)));
        assert!(!feature_visible("riscv", "etm", Some(&TargetSupport::Unsupported)));
    }
}
