// SPDX-License-Identifier: GPL-3.0-or-later
//! One docked Code view with core-scoped editor viewports and shared documents.
use crate::{CorePresentation, DebugPanel, DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::{config::CoreRole, RunState};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
    Sizable,
};
use va_gpui_kit::theme::{sp, Palette};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeMode {
    #[default]
    Source,
    Mixed,
    Disassembly,
}
impl CodeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Mixed => "Mixed",
            Self::Disassembly => "Disassembly",
        }
    }
}
struct CodeResize(EntityId);

fn layout_label(mode: CorePresentation) -> &'static str {
    match mode {
        CorePresentation::Selected => "Selected core",
        CorePresentation::SideBySide => "Vertical split",
        CorePresentation::Stacked => "Horizontal split",
    }
}
impl DebugWorkspace {
    pub fn disassembly_visible(&self) -> bool { self.code_mode != CodeMode::Source }
    pub fn set_code_mode(&mut self, mode: CodeMode, cx: &mut Context<Self>) {
        self.code_mode = mode;
        if mode == CodeMode::Source { self.code_sources.disassembly.borrow_mut().clear(); }
        self.sync_visible(cx);
        cx.notify();
    }
    pub(crate) fn code_header(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let current = self.code_mode;
        let weak = cx.weak_entity();
        let mut header = div().flex().items_center().gap(sp(4.)).child(
            Button::new("code-mode")
                .ghost()
                .xsmall()
                .label(current.label())
                .dropdown_caret(true)
                .tooltip("Source, source beside disassembly, or disassembly only")
                .dropdown_menu(move |mut menu, _, _| {
                    for mode in [CodeMode::Source, CodeMode::Mixed, CodeMode::Disassembly] {
                        let weak = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(mode.label())
                                .checked(current == mode)
                                .on_click(move |_, _, cx| {
                                    let _ =
                                        weak.update(cx, |this, cx| this.set_code_mode(mode, cx));
                                }),
                        );
                    }
                    menu
                }),
        );
        #[cfg(feature = "automation")]
        if self.code_sources.preview.is_some() {
            header = header.child("Source preview");
        }
        if let Some(view) = self.presentations.views.get(&PanelKind::Source) {
            let mode = view.mode;
            let weak = cx.weak_entity();
            if view.slots.len() > 1 {
                header = header.child(
                    Button::new("code-core-layout")
                        .ghost()
                        .xsmall()
                        .label(layout_label(mode))
                        .dropdown_caret(true)
                        .tooltip("Keep each core's source and scroll position independent")
                        .dropdown_menu(move |mut menu, _, _| {
                            for option in CorePresentation::ALL {
                                let weak = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(layout_label(option))
                                        .checked(mode == option)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.set_presentation(PanelKind::Source, option, cx)
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                );
            }
            if mode == CorePresentation::Selected {
                header = header.child(self.core_menu(PanelKind::Source, p, cx));
                if let Some(role) = &view.selected {
                    header =
                        header.child(div().text_color(p.text_dim).child(self.code_status(role)));
                    header = header.child(self.source_tools(role, p, cx));
                }
            }
        }
        if self.source.is_none() {
            header = header.child(Button::new("open-debug-source").ghost().xsmall().label("Open source…")
                .on_click(cx.listener(|this, _, _, cx| this.choose_source(cx))));
        }
        header.into_any_element()
    }
    fn choose_source(&mut self, cx: &mut Context<Self>) {
        let Some(role) = self.presentations.views.get(&PanelKind::Source).and_then(|v| v.selected.clone()) else { return };
        let generation = self.live.generation;
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Open source file".into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        if generation == this.live.generation {
                            this.browse_source(&role, path.to_string_lossy().into_owned(), cx);
                        }
                    });
                }
            }
        }).detach();
    }
    pub(crate) fn browse_source(&mut self, role: &CoreRole, path: String, cx: &mut Context<Self>) {
        self.code_sources.state.browse(role, bkpt_debug_model::SourceLocation { path, line: 1 });
        self.reveal_source(cx);
    }
    fn code_status(&self, role: &CoreRole) -> &'static str {
        if self
            .code_sources
            .state
            .cores
            .get(role)
            .is_some_and(|c| c.pending)
        {
            return if self
                .code_sources
                .state
                .cores
                .get(role)
                .is_some_and(|c| c.cursor.is_some())
            {
                "updating · last halt shown"
            } else {
                "updating"
            };
        }
        match self
            .code_sources
            .state
            .cores
            .get(role)
            .and_then(|c| c.state)
        {
            Some(RunState::Halted) => "halted",
            Some(RunState::Running)
                if self
                    .code_sources
                    .state
                    .cores
                    .get(role)
                    .is_some_and(|c| c.cursor.is_some()) =>
            {
                "running · last halt shown"
            }
            Some(RunState::Running) => "running",
            Some(RunState::Unknown) => "state unavailable",
            None => "disconnected",
        }
    }
    pub(crate) fn code_lane_header(
        &self,
        lane: PanelInstance,
        role: &CoreRole,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let core = self.code_sources.state.cores.get(role);
        let cursor = core.and_then(|c| c.cursor.as_ref());
        let role_click = role.clone();
        let location = cursor
            .map(|c| bkpt_debug_model::source_label(&c.source))
            .unwrap_or_default();
        let tooltip = cursor
            .map(|c| format!("{}:{}", c.source.path, c.source.line))
            .unwrap_or_else(|| role.0.clone());
        div()
            .h(sp(26.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(sp(6.))
            .px(sp(6.))
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .text_size(sp(10.5))
            .child(
                Button::new(("source-core", lane.id.0))
                    .ghost()
                    .xsmall()
                    .label(self.core_label(role))
                    .border_1()
                    .border_color(p.border)
                    .rounded(sp(2.))
                    .tooltip(format!("Core: {}", role.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_view_core(PanelKind::Source, role_click.clone(), cx)
                    })),
            )
            .child(
                div()
                    .id(("source-location", lane.id.0))
                    .flex_1()
                    .min_w_0()
                    .text_ellipsis()
                    .overflow_hidden()
                    .child(location)
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)),
            )
            .when_some(cursor.filter(|c| c.frame > 0), |d, c| {
                d.child(format!("frame #{}", c.frame))
            })
            .child(div().text_color(p.text_dim).child(self.code_status(role)))
            .child(self.source_tools(role, p, cx))
            .into_any_element()
    }
    pub(crate) fn split_source_visible(&self) -> bool {
        (!self.recordings.active() || self.history_code_active())
            && self.presentations.views.get(&PanelKind::Source)
                .is_some_and(|view| view.slots.len() > 1 && view.mode != CorePresentation::Selected)
    }
    pub(crate) fn code_body(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(feature = "automation")]
        self.live.trace_ui.history.navigation.painted_code.borrow_mut().clear();
        let view = self.presentations.views.get(&PanelKind::Source);
        if self.split_source_visible() {
            return self.comparison(PanelKind::Source.primary(), p, cx);
        }
        let lane = view.and_then(|v| v.visible().first().copied());
        let source = self
            .source
            .as_ref()
            .map(|s| s.clone().into_any_element())
            .or_else(|| lane.map(|lane| self.core_editor(lane, p)))
            .unwrap_or_else(|| {
                DebugPanel::new(PanelKind::Source)
                    .render(p)
                    .into_any_element()
            });
        self.code_content(lane, source, p, cx)
    }
    pub(crate) fn code_lane(
        &self,
        lane: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let role = self
            .live
            .inputs
            .get(&lane.id)
            .map(|i| i.selection.core_role.clone());
        div()
            .id(("core-source-body", lane.id.0))
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .on_drop(cx.listener(move |this, drag: &crate::FileDrag, _, cx| {
                if let Some(role) = &role {
                    this.code_sources.state.browse(
                        role,
                        bkpt_debug_model::SourceLocation {
                            path: drag.path.to_string_lossy().into_owned(),
                            line: 1,
                        },
                    );
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(self.code_content(Some(lane), self.core_editor(lane, p), p, cx))
            .into_any_element()
    }
    fn core_editor(&self, lane: PanelInstance, p: &Palette) -> AnyElement {
        let role = self
            .live
            .inputs
            .get(&lane.id)
            .map(|i| &i.selection.core_role);
        let cursor = role
            .and_then(|r| self.code_sources.state.cores.get(r))
            .and_then(|c| c.cursor.as_ref());
        if cursor.is_some() {
            if let Some(input) = role.and_then(|r| self.code_sources.inputs.get(r)) {
                if role.and_then(|r| self.code_sources.applied.get(r)) == cursor {
                    return crate::native_source::editor(input).into_any_element();
                }
            }
        }
        let message = role.and_then(|r| self.code_sources.errors.get(r)).cloned().unwrap_or_else(|| {
            if cursor.is_some() { "Loading source…".into() }
            else { "Source appears when this core halts. If source is unavailable, choose Disassembly.".into() }
        });
        div()
            .p(sp(12.))
            .text_color(p.text_dim)
            .child(message)
            .into_any_element()
    }
    fn code_content(
        &self,
        lane: Option<PanelInstance>,
        source: AnyElement,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let role = lane.and_then(|l| self.live.inputs.get(&l.id).map(|i| &i.selection.core_role))
            .or_else(|| self.presentations.views.get(&PanelKind::Source).and_then(|v| v.selected.as_ref()));
        let history = self.history_code_for(role);
        let strip = role.and_then(|r| self.security_strip(r, p));
        let image_strip = role.and_then(|r| self.source_security_strip(r, p));
        let trace_strip = history.then(|| self.history_code_header(p, cx)).flatten();
        let source = if history { self.history_code_body(p, cx).unwrap_or(source) } else { source };
        let content = self.code_editor_content(lane, source, history, p, cx);
        let body = div().flex().flex_col().flex_1().min_w_0().min_h_0()
            .when_some(strip, |d, s| d.child(s))
            .when_some(image_strip, |d, s| d.child(s))
            .when_some(trace_strip, |d, s| d.child(s))
            .child(content);
        #[cfg(feature = "automation")]
        let body = {
            let painted = self.live.trace_ui.history.navigation.painted_code.clone();
            let role = role.cloned();
            let mode = self.code_mode;
            body.relative().child(canvas(move |bounds, _, _| {
                painted.borrow_mut().insert(lane.map_or(0, |l|l.id.0), serde_json::json!({
                    "role":role,"history":history,"mode":mode.label(),
                    "x":f32::from(bounds.origin.x),"y":f32::from(bounds.origin.y),
                    "width":f32::from(bounds.size.width),"height":f32::from(bounds.size.height),
                }));
            }, |_, _, _, _| {}).absolute().size_full())
        };
        body.into_any_element()
    }
    /// Attribute the displayed source through its compiled image, independently
    /// of the execution world observed at the core's most recent halt.
    pub(crate) fn source_security_label(&self, role: &CoreRole) -> Option<(String, String)> {
        if self.code_mode == CodeMode::Disassembly || self.history_code_for(Some(role)) {
            return None;
        }
        self.code_sources.state.cores.get(role)?.cursor.as_ref()?;
        let core = self.live.setup.as_ref()?.session.core(role)?;
        let classified = core.images.iter().any(|image| self.image_security_tag(role, &image.id.0).is_some());
        if !classified && !self.live.snapshot.security.contains_key(role) {
            return None;
        }
        let text = match self.source_image(role) {
            Some(image) => match self.image_security_tag(role, &image) {
                Some("S") => format!("S · Secure image · {image}"),
                Some("NS") => format!("NS · Non-secure image · {image}"),
                _ => format!("Image security unspecified · {image}"),
            },
            None => "Image security unknown · choose a compiled image".into(),
        };
        Some((text, "Security configured for the image that owns this source file. Shared files use the selected image or stack frame. This does not describe the core's current execution world or prove the memory region's hardware security attribution.".into()))
    }
    fn source_security_strip(&self, role: &CoreRole, p: &Palette) -> Option<AnyElement> {
        let (text, tooltip) = self.source_security_label(role)?;
        Some(div().id(SharedString::from(format!("source-security-{}", role.0)))
            .h(sp(22.)).flex_shrink_0().px(sp(8.)).flex().items_center()
            .bg(p.surface).border_b_1().border_color(p.border)
            .text_size(sp(10.5)).text_color(p.text_dim)
            .overflow_hidden().child(div().min_w_0().text_ellipsis().child(text))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .into_any_element())
    }
    pub(crate) fn security_strip_state(&self, role: &CoreRole) -> Option<(String, bool, String)> {
        let observation = self.live.snapshot.security.get(role)?;
        if !observation.context.same_session(self.live.snapshot.connection.as_ref()) { return None; }
        let stale = !observation.context.current(self.live.snapshot.connection.as_ref())
            || self.live.snapshot.needs_refresh
            || self.live.snapshot.controls.cores.get(role).is_some_and(|c| c.pending.is_some() || c.needs_refresh);
        let world = match observation.world {
            bkpt_debug_runtime::ExecutionWorld::Secure => "Secure world",
            bkpt_debug_runtime::ExecutionWorld::NonSecure => "Non-secure world",
        };
        let text = format!("{world} · {}{}", if stale { "at the last halt" } else { "core halted" },
            if observation.secure_debug == Some(false) { " · secure debug off" } else { "" });
        let policy = match observation.secure_debug {
            Some(true) => "Secure debug is enabled; halts in either world can be observed.",
            Some(false) => "Secure debug is disabled; Secure execution cannot halt for this debugger.",
            None => "Secure-debug policy is unavailable.",
        };
        let tooltip = format!("Execution state read from this core at halt (DSCSR {}). {policy} This describes the core, not the security attribution of a browsed file or an older stack frame.", observation.dscsr.as_deref().unwrap_or("unavailable"));
        Some((text, stale, tooltip))
    }
    fn security_strip(&self, role: &CoreRole, p: &Palette) -> Option<AnyElement> {
        let (text, stale, tooltip) = self.security_strip_state(role)?;
        Some(div().id(SharedString::from(format!("security-world-{}", role.0)))
            .h(sp(22.)).flex_shrink_0().px(sp(8.)).flex().items_center()
            .bg(p.surface).border_b_1().border_color(p.border)
            .text_size(sp(10.5)).text_color(if stale { p.text_dim } else { p.accent })
            .overflow_hidden().child(div().min_w_0().text_ellipsis().child(text))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .into_any_element())
    }
    fn code_editor_content(
        &self,
        lane: Option<PanelInstance>,
        source: AnyElement,
        history: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.code_mode == CodeMode::Source {
            return source;
        }
        let assembly = if history { self.history_code_disassembly(p, cx) } else { lane
            .map(|lane| self.disassembly_view(lane, cx).into_any_element())
            .unwrap_or_else(|| {
                div()
                    .p(sp(12.))
                    .child("Select a core and open a compiled source file.")
                    .into_any_element()
            }) };
        if self.code_mode == CodeMode::Disassembly {
            return assembly;
        }
        let owner = cx.entity_id();
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<CodeResize>, _, cx| {
                    if e.drag(cx).0 == owner {
                        this.code_ratio = (f32::from(e.event.position.x - e.bounds.origin.x)
                            / f32::from(e.bounds.size.width).max(1.))
                        .clamp(0.2, 0.8);
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .w(relative(self.code_ratio))
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .child(source),
            )
            .child(va_gpui_kit::divider::divider(
                ("code-mixed-divider", lane.map_or(0, |l| l.id.0)),
                true,
                CodeResize(owner),
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(assembly),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod security_tests {
    use super::{CodeMode, CoreRole, DebugWorkspace};
    use bkpt_debug_model::{config::ImageConfig, SourceCursor, SourceLocation};
    use bkpt_debug_runtime::{config::Setup, source_index::{ImageSources, SourceIndex, source_path}};

    fn workspace() -> (DebugWorkspace, CoreRole) {
        let mut view = DebugWorkspace::new();
        let mut setup = Setup::draft(std::env::temp_dir().join("bkpt-source-security"));
        let role = setup.session.cores[0].role.clone();
        setup.session.cores[0].images = [("s", "secure"), ("ns", "non_secure")].into_iter().map(|(id, world)| ImageConfig {
            id: id.into(), elf: format!("{id}.elf"), extra: serde_json::from_value(serde_json::json!({"security":world})).unwrap(),
        }).collect();
        setup.session.cores[0].primary_image = "s".into();
        let mut index = SourceIndex::default();
        for image in ["s", "ns"] {
            index.images.insert((role.clone(), image.into()), Ok(ImageSources {
                code: Default::default(), ambiguous_zero: Default::default(), identity: image.into(), functions: Default::default(), built: None,
                files: [format!("{image}.c"), "shared.c".into()].into_iter()
                    .map(|file| source_path(&setup.root.join(file).to_string_lossy())).collect(),
            }));
        }
        view.live.setup = Some(setup);
        view.code_sources.index = Some(index);
        (view, role)
    }

    fn browse(view: &mut DebugWorkspace, role: &CoreRole, path: &str) {
        view.code_sources.state.cores.entry(role.clone()).or_default().cursor = Some(SourceCursor {
            source: SourceLocation { path: path.into(), line: 1 }, frame: 0, navigation: 1,
        });
    }

    #[test]
    fn security_follows_compiled_file_and_explicit_shared_image() {
        let (mut view, role) = workspace();
        browse(&mut view, &role, "s.c");
        assert_eq!(view.source_security_label(&role).unwrap().0, "S · Secure image · s");
        browse(&mut view, &role, "ns.c");
        assert_eq!(view.source_security_label(&role).unwrap().0, "NS · Non-secure image · ns");
        browse(&mut view, &role, "shared.c");
        assert!(view.source_security_label(&role).unwrap().0.contains("unknown"));
        view.code_sources.images.insert((role.clone(), view.source_path("shared.c")), "s".into());
        assert_eq!(view.source_security_label(&role).unwrap().0, "S · Secure image · s");
        view.code_sources.images.insert((role.clone(), view.source_path("shared.c")), "ns".into());
        assert_eq!(view.source_security_label(&role).unwrap().0, "NS · Non-secure image · ns");
        // A stale choice cannot classify a file absent from the compiled image.
        browse(&mut view, &role, "unrelated.c");
        view.code_sources.images.insert((role.clone(), view.source_path("unrelated.c")), "s".into());
        assert!(view.source_security_label(&role).unwrap().0.contains("unknown"));
        assert!(view.source_security_label(&"other-core".into()).is_none());
        view.code_mode = CodeMode::Disassembly;
        assert!(view.source_security_label(&role).is_none());
    }
}
