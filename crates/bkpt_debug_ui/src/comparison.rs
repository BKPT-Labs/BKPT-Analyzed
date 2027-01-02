// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-core presentation and controls inside a single docked inspection view.
use crate::{workspace::button, CorePresentation, DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::config::CoreRole;
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    Sizable,
};
use va_gpui_kit::theme::{sp, Palette};

struct LaneResize {
    owner: EntityId,
    kind: PanelKind,
    index: usize,
}

impl CorePresentation {
    pub fn menu<T: 'static>(
        self,
        id: SharedString,
        owner: WeakEntity<T>,
        on_select: impl Fn(&mut T, Self, &mut Context<T>) + Copy + 'static,
        p: &Palette,
    ) -> AnyElement {
        let icon = match self {
            Self::Selected => "▣",
            Self::SideBySide => "◫",
            Self::Stacked => "⊟",
        };
        Button::new(id.clone())
            .ghost()
            .xsmall()
            .child(div().text_size(sp(12.)).child(icon))
            .h(sp(22.))
            .px(sp(4.))
            .tooltip(format!("Core layout: {}", self.label()))
            .dropdown_caret(true)
            .text_color(p.text_dim)
            .debug_selector({ let id = id.clone(); move || id.into() })
            .dropdown_menu(move |mut menu, _, _| {
                for (option, suffix) in [(Self::Selected, "single"), (Self::SideBySide, "horizontal"), (Self::Stacked, "vertical")] {
                    let row = SharedString::from(format!("{id}-{suffix}"));
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            let row = row.clone();
                            div().debug_selector(move || row.into()).child(option.label())
                        })
                        .checked(self == option)
                        .on_click(move |_, _, cx| {
                            if let Some(owner) = owner.upgrade() {
                                owner.update(cx, |this, cx| on_select(this, option, cx));
                            }
                        }),
                    );
                }
                menu
            }).into_any_element()
    }
}

impl DebugWorkspace {
    pub fn hosted_layout(&self, kind: PanelKind) -> (CorePresentation, &[String]) {
        self.presentations.pending.get(&kind).map(|v| (v.mode, v.pane_roles.as_slice())).unwrap_or_default()
    }

    pub fn set_hosted_layout(&mut self, kind: PanelKind, mode: CorePresentation, roles: Vec<String>, cx: &mut Context<Self>) {
        let saved = self.presentations.pending.entry(kind).or_default();
        if saved.mode == mode && saved.pane_roles == roles { return; }
        saved.mode = mode;
        saved.pane_roles = roles;
        self.save_layout();
        cx.notify();
    }

    pub fn set_presentation(
        &mut self,
        kind: PanelKind,
        mode: CorePresentation,
        cx: &mut Context<Self>,
    ) {
        if kind.viewalyzer() {
            let roles = self.hosted_layout(kind).1.to_vec();
            self.set_hosted_layout(kind, mode, roles, cx);
            return;
        }
        let Some(view) = self.presentations.views.get_mut(&kind) else {
            return;
        };
        view.mode = mode;
        if kind == PanelKind::Source {
            self.code_sources.host_navigation = None;
            self.code_sources.manual_file_at = None;
        }
        self.sync_visible(cx);
        cx.notify();
    }
    pub(crate) fn select_view_core(
        &mut self,
        kind: PanelKind,
        role: CoreRole,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.presentations.views.get_mut(&kind) else {
            return;
        };
        if !view.slots.iter().any(|(r, _)| r == &role) {
            return;
        }
        if self.recordings.active() {
            self.recordings.independent_core_views.insert(kind);
        }
        if kind == PanelKind::Source { self.code_sources.manual_file_at = None; }
        view.selected = Some(role);
        self.sync_visible(cx);
        cx.notify();
    }
    pub(crate) fn core_label(&self, role: &CoreRole) -> String {
        self.live
            .setup
            .as_ref()
            .and_then(|s| s.session.core(role))
            .map(|c| c.label.clone())
            .unwrap_or_else(|| role.0.clone())
    }

    pub(crate) fn follow_recorded_core_in_views(&mut self) {
        if !self.recordings.active() { return; }
        let Some(role) = self.recordings.timeline.selected_core.as_deref().and_then(|endpoint|
            bkpt_debug_runtime::replay::role_for(self.live.setup.as_ref()?, endpoint).ok()) else { return };
        for (kind, view) in &mut self.presentations.views {
            if view.mode == CorePresentation::Selected && !self.recordings.independent_core_views.contains(kind)
                && view.slots.iter().any(|(slot,_)| *slot == role) && view.selected.as_ref() != Some(&role) {
                view.selected = Some(role.clone());
            }
        }
    }
    pub(crate) fn core_menu(
        &self,
        kind: PanelKind,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = self.presentations.views.get(&kind) else {
            return div().into_any_element();
        };
        let selected = view.selected.clone();
        let label = selected
            .as_ref()
            .map(|r| self.core_label(r))
            .unwrap_or_else(|| "Core".into());
        let entries = view
            .slots
            .iter()
            .map(|(role, _)| {
                let state = self
                    .live
                    .snapshot
                    .connection
                    .as_ref()
                    .and_then(|c| c.cores().get(role));
                let label = format!(
                    "{} · {}",
                    self.core_label(role),
                    state.map_or("disconnected".into(), |s| format!("{:?}", s.state))
                );
                (role.clone(), label)
            })
            .collect::<Vec<_>>();
        let weak = cx.weak_entity();
        Button::new(("core-menu", kind as usize))
            .ghost()
            .xsmall()
            .label(label)
            .dropdown_caret(true)
            .tooltip("Core shown in this view")
            .text_color(p.text_dim)
            .max_w(sp(105.))
            .overflow_hidden()
            .dropdown_menu(move |mut menu, _, _| {
                for (role, label) in &entries {
                    let role = role.clone();
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(selected.as_ref() == Some(&role))
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.select_view_core(kind, role.clone(), cx)
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
    pub(crate) fn core_layout_menu(&self, panel: PanelInstance, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let kind = panel.kind;
        let view = self.presentations.views.get(&kind).filter(|view| view.slots.len() > 1)?;
        Some(view.mode.menu(
            format!("core-presentation-{}", panel.id.0).into(),
            cx.weak_entity(),
            move |this, mode, cx| this.set_presentation(kind, mode, cx),
            p,
        ))
    }
    pub(crate) fn inspection_header(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = self.presentations.views.get(&panel.kind) else {
            return div().into_any_element();
        };
        let mode = view.mode;
        let kind = panel.kind;
        let mut controls = div().flex().items_center().flex_shrink_0().gap(sp(1.));
        if mode == CorePresentation::Selected {
            controls = controls.child(self.core_menu(kind, p, cx));
            if let Some(lane) = view.visible().first() {
                controls = controls.child(self.lane_controls(*lane, p, cx));
            }
        }
        controls
            .children(self.core_layout_menu(panel, p, cx))
            .child(
                Button::new(("inspection-refresh", panel.id.0))
                    .ghost()
                    .xsmall()
                    .label("↻")
                    .tooltip("Read visible halted cores")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let lanes = this
                            .presentations
                            .views
                            .get(&kind)
                            .map(|v| v.visible())
                            .unwrap_or_default();
                        for lane in lanes {
                            this.refresh(lane, cx);
                        }
                    })),
            )
            .into_any_element()
    }
    pub(crate) fn lane_controls(
        &self,
        lane: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(input) = self.live.inputs.get(&lane.id) else {
            return div().into_any_element();
        };
        let mut controls = div().flex().items_center().flex_shrink_0();
        if matches!(
            lane.kind,
            PanelKind::Source | PanelKind::Watch
        ) {
            let frame = input.selection.frame;
            let pinned = self.code_sources.pinned_frames.contains(&lane.id);
            let weak = cx.weak_entity();
            controls = controls.child(
                Button::new(("frame-menu", lane.id.0))
                    .ghost()
                    .xsmall()
                    .label(if pinned { format!("#{frame} · pinned") } else { format!("#{frame}") })
                    .dropdown_caret(true)
                    .tooltip("Follow Call Stack, or pin this view to a frame")
                    .text_color(p.text_dim)
                    .dropdown_menu(move |mut menu, _, _| {
                        let follow = weak.clone();
                        menu = menu.item(PopupMenuItem::new("Follow Call Stack").checked(!pinned)
                            .on_click(move |_, _, cx| {
                                let _ = follow.update(cx, |this, cx| this.follow_stack_frame(lane, cx));
                            }));
                        for candidate in 0..32 {
                            let weak = weak.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("Pin frame {candidate}"))
                                    .checked(pinned && candidate == frame)
                                    .on_click(move |_, _, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.select_frame(
                                                lane,
                                                candidate as i32 - frame as i32,
                                                cx,
                                            )
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            );
        }
        if matches!(lane.kind, PanelKind::Watch | PanelKind::Breakpoints | PanelKind::Symbols | PanelKind::Memory) {
            let selected = input.selection.image_id.clone();
            let images = self
                .live
                .setup
                .as_ref()
                .and_then(|s| s.session.core(&input.selection.core_role))
                .map(|c| c.images.iter().map(|i| i.id.clone()).collect::<Vec<_>>())
                .unwrap_or_default();
            let weak = cx.weak_entity();
            controls = controls.child(
                Button::new(("image-menu", lane.id.0))
                    .ghost()
                    .xsmall()
                    .label(
                        selected
                            .as_ref()
                            .map_or(if lane.kind==PanelKind::Symbols {"All images".into()}else{"ELF: auto".into()}, |id| id.0.clone()),
                    )
                    .dropdown_caret(true)
                    .tooltip("ELF image for this inspection")
                    .text_color(p.text_dim)
                    .max_w(sp(90.))
                    .overflow_hidden()
                    .dropdown_menu(move |mut menu, _, _| {
                        for image in std::iter::once(None).chain(images.iter().cloned().map(Some)) {
                            let weak = weak.clone();
                            menu = menu.item(
                                PopupMenuItem::new(
                                    image.as_ref().map_or("Automatic".into(), |id| id.0.clone()),
                                )
                                .checked(image == selected)
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        if let Some(input) = this.live.inputs.get_mut(&lane.id) {
                                            input.selection.image_id = image.clone();
                                        }
                                        if image.is_some() { this.code_sources.pinned_images.insert(lane.id); }
                                        else { this.code_sources.pinned_images.remove(&lane.id); }
                                        this.refresh(lane, cx);
                                    });
                                }),
                            );
                        }
                        menu
                    }),
            );
        }
        if lane.kind == PanelKind::Watch {
            controls = controls.child(self.watch_settings_menu(lane.id, p, cx));
        }
        controls.into_any_element()
    }
    pub(crate) fn comparison(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = self.presentations.views.get(&panel.kind) else {
            return self.inspection(panel, p, cx);
        };
        let lanes = view.visible();
        if view.mode == CorePresentation::Selected {
            return lanes
                .first()
                .map(|lane| self.inspection(*lane, p, cx))
                .unwrap_or_else(|| self.inspection(panel, p, cx));
        }
        let kind = panel.kind;
        let mut contents = Vec::new();
        for (index, lane) in lanes.iter().copied().enumerate() {
            let role = &view.slots[index].0;
            let state = self
                .live
                .snapshot
                .connection
                .as_ref()
                .and_then(|c| c.cores().get(role));
            let title = format!(
                "{} · {}",
                self.core_label(role),
                state.map_or("disconnected".into(), |s| format!("{:?}", s.state))
            );
            let header = div()
                .id(("inspection-lane-header", lane.id.0))
                .debug_selector(move || format!("inspection-lane-header-{}", lane.id.0))
                .h(sp(24.))
                .flex_shrink_0()
                .px(sp(4.))
                .flex()
                .items_center()
                .overflow_x_scroll()
                .bg(p.surface)
                .border_b_1()
                .border_color(p.border)
                .text_size(sp(10.5))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(title),
                )
                .child(self.lane_controls(lane, p, cx))
                .child(
                    button(("lane-read", lane.id.0), "↻", p)
                        .flex_shrink_0()
                        .px(sp(4.))
                        .on_click(cx.listener(move |this, _, _, cx| this.refresh(lane, cx))),
                );
            contents.push(if kind == PanelKind::Source {
                [self.code_lane_header(lane, role, p, cx), self.code_lane(lane, p, cx)]
            } else {
                [header.into_any_element(), self.inspection(lane, p, cx)]
            });
        }
        self.core_split(panel, contents, p, cx)
    }
    /// The header and the body of each core, next to or above each other, with handles to resize them.
    pub(crate) fn core_split(&self, panel: PanelInstance, contents: Vec<[AnyElement; 2]>, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let kind = panel.kind;
        let Some(view) = self.presentations.views.get(&kind) else {
            return div().into_any_element();
        };
        let horizontal = view.mode == CorePresentation::SideBySide;
        let owner = cx.entity_id();
        let mut body = div()
            .id(("core-split", panel.id.0))
            .size_full()
            .flex()
            .min_w_0()
            .min_h_0()
            .when(!horizontal, |d| d.flex_col())
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<LaneResize>, _, cx| {
                    let drag = e.drag(cx);
                    if drag.owner != owner || drag.kind != kind {
                        return;
                    }
                    let position = if horizontal {
                        f32::from(e.event.position.x - e.bounds.origin.x)
                            / f32::from(e.bounds.size.width).max(1.0)
                    } else {
                        f32::from(e.event.position.y - e.bounds.origin.y)
                            / f32::from(e.bounds.size.height).max(1.0)
                    };
                    if let Some(view) = this.presentations.views.get_mut(&kind) {
                        view.resize(drag.index, position);
                    }
                    cx.notify();
                }),
            );
        let count = contents.len();
        for (index, (content, ((_, lane), weight))) in contents.into_iter().zip(view.slots.iter().zip(&view.weights)).enumerate() {
            let last = index + 1 == count;
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .when(last, |d| d.flex_1())
                    .when(!last && horizontal, |d| d.w(relative(*weight)).h_full())
                    .when(!last && !horizontal, |d| d.h(relative(*weight)).w_full())
                    .children(content),
            );
            if !last {
                body = body.child(va_gpui_kit::divider::divider(
                    ("lane-divider", lane.id.0),
                    horizontal,
                    LaneResize { owner, kind, index },
                    p,
                ));
            }
        }
        body.into_any_element()
    }
}
