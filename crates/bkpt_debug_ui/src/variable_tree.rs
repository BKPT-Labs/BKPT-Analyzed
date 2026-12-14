// SPDX-License-Identifier: GPL-3.0-or-later
//! Dispatch and presentation only; the headless tree owns paging, limits and stale handles.
use crate::{stack_inspector::StackInspector, workspace::button, DebugWorkspace};
use bkpt_debug_model::{Expansion, InspectionData, PanelId, PanelStatus, VariableNodeId};
use bkpt_debug_runtime::Command;
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[cfg(feature = "automation")]
#[derive(Default)]
pub(crate) struct VariableGeometry {
    pub row: Option<Bounds<Pixels>>,
    pub value: Option<Bounds<Pixels>>,
    pub text: String,
    pub expression: bool,
}

impl DebugWorkspace {
    pub(crate) fn close_variable_read(&mut self, panel: PanelId, cx: &mut Context<Self>) {
        self.live.intents.hide(panel);
        self.live.snapshot.panels.remove(&panel);
        if self.live.runtime.is_some() {
            self.command(Command::ClosePanel(panel), cx);
        }
    }

    pub(crate) fn sync_variable_trees(&mut self, cx: &mut Context<Self>) {
        let mut completed = vec![];
        for inspector in self.live.stack_inspectors.values_mut() {
            if !inspector.root_loaded {
                if let Some(PanelStatus::Ready {
                    context,
                    data: InspectionData::Variables(values),
                }) = self
                    .live
                    .snapshot
                    .panels
                    .get(&inspector.panel)
                    .map(|p| p.status())
                {
                    if context == &inspector.context {
                        inspector
                            .tree
                            .reset(values.clone())
                            .expect("Model bounds the root variables");
                        inspector.root_loaded = true;
                    }
                }
                if let Some(PanelStatus::Failed(reason) | PanelStatus::Unavailable(reason)) =
                    self.live.snapshot.panels.get(&inspector.panel).map(|p| p.status())
                {
                    inspector.locals_error = Some(reason.clone());
                    inspector.root_loaded = true;
                }
            }
            let mut finished = vec![];
            for (panel, request) in &inspector.children {
                let result = match self.live.snapshot.panels.get(panel).map(|p| p.status()) {
                    Some(PanelStatus::Ready {
                        context,
                        data: InspectionData::Children(page),
                    }) if context == &inspector.context => Ok(page.clone()),
                    Some(PanelStatus::Ready { .. }) => {
                        Err("Frame changed; refresh its variables".into())
                    }
                    Some(PanelStatus::Failed(reason) | PanelStatus::Unavailable(reason)) => {
                        Err(reason.clone())
                    }
                    _ => continue,
                };
                inspector.tree.complete(request, result);
                finished.push(*panel);
            }
            for panel in finished {
                inspector.children.remove(&panel);
                completed.push(panel);
            }
        }
        for panel in completed {
            self.close_variable_read(panel, cx);
        }
    }

    pub(crate) fn request_variable_page(
        &mut self,
        parent: PanelId,
        inspector_id: PanelId,
        node: VariableNodeId,
        more: bool,
        cx: &mut Context<Self>,
    ) {
        let pending: usize = self
            .live
            .stack_inspectors
            .values()
            .map(|i| i.children.len())
            .sum();
        let Some(inspector) = self
            .live
            .stack_inspectors
            .iter_mut()
            .find(|((id, _), i)| *id == parent && i.panel == inspector_id)
            .map(|(_, i)| i)
        else {
            return;
        };
        let request = if more {
            inspector.tree.request(node).map(Some)
        } else {
            inspector.tree.toggle(node)
        };
        let Ok(Some(request)) = request else {
            cx.notify();
            return;
        };
        if pending >= 32 {
            inspector.tree.complete(
                &request,
                Err("Wait for the other variable reads, then retry".into()),
            );
            cx.notify();
            return;
        }
        let expansion = Expansion {
            context: inspector.context.clone(),
            expression: request.expression.clone(),
            page_from: Some(request.from),
        };
        let panel = self.presentations.inspector_id();
        let selection = expansion.context.selection.clone();
        inspector.children.insert(panel, request);
        let generation = self.live.intents.begin(panel, selection.clone());
        self.command(Command::Pin(panel, selection), cx);
        self.command(
            Command::ExpandAt {
                panel,
                expansion,
                generation,
            },
            cx,
        );
    }

    pub(crate) fn variable_tree_rows(
        &self,
        parent: PanelId,
        inspector: &StackInspector,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows = div().flex().flex_col().px(sp(8.)).py(sp(4.)).gap(sp(2.));
        for error in [&inspector.locals_error, &inspector.expression_error].into_iter().flatten() {
            rows = rows.child(div().text_color(p.text_dim).child(error.clone()));
        }
        if inspector.tree.roots().is_empty() {
            rows = rows
                .text_color(p.text_dim)
                .child("No locals or expressions in this frame");
        }
        rows = self.variable_rows(rows, parent, inspector, None, inspector.tree.roots(), p, cx);
        rows=rows.child(self.globals_controls(parent,inspector,p,cx));
        rows.into_any_element()
    }

    fn variable_rows(
        &self, mut rows: Div, parent: PanelId, inspector: &StackInspector, owner: Option<VariableNodeId>,
        fields: &[VariableNodeId], p: &Palette, cx: &mut Context<Self>,
    ) -> Div {
        let mut internal = Vec::new();
        for &id in fields {
            if inspector.tree.node(id).and_then(|node| node.value.presentation.as_ref())
                .is_some_and(|hint| hint.role == "compiler_internal")
                && !inspector.expressions.contains_key(&id) && !inspector.globals.contains_key(&id) {
                internal.push(id);
            } else {
                rows = rows.child(self.variable_branch(parent, inspector, id, p, cx));
            }
        }
        if internal.is_empty() { return rows; }
        if owner.is_none() && inspector.locals_error.is_none() && fields.iter().all(|id|
            internal.contains(id) || inspector.expressions.contains_key(id) || inspector.globals.contains_key(id)) {
            rows = rows.child(div().text_color(p.text_dim).child("No source locals recovered in this frame"));
        }
        let open = inspector.visible_internals.contains(&owner);
        let key = (parent, inspector.context.selection.frame);
        let id = format!("compiler-internals-{}-{}", inspector.panel.0, owner.map_or(0, |node| node.0));
        let label = format!("{} Compiler internals ({})", if open { "▾" } else { "▸" }, internal.len());
        rows = rows.child(button(SharedString::from(id), label, p).on_click(cx.listener(move |this, _, _, cx| {
            if let Some(inspector) = this.live.stack_inspectors.get_mut(&key) {
                if !inspector.visible_internals.remove(&owner) { inspector.visible_internals.insert(owner); }
                cx.notify();
            }
        })));
        if open {
            for id in internal { rows = rows.child(self.variable_branch(parent, inspector, id, p, cx)); }
        }
        rows
    }

    fn variable_branch(
        &self,
        parent: PanelId,
        inspector: &StackInspector,
        id: VariableNodeId,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(node) = inspector.tree.node(id) else {
            return div().into_any_element();
        };
        let inspector_id = inspector.panel;
        let value = &node.value;
        let display_value = inspector.formatted.get(&id)
            .or_else(|| value.presentation.as_ref().and_then(|hint| hint.display_value.as_ref()))
            .unwrap_or(&value.value);
        let type_hint = value.presentation.as_ref().and_then(|hint|
            hint.display_type.as_deref().zip(hint.type_provenance.as_deref()));
        let display_type = type_hint.map(|(name, _)| name).or(value.type_name.as_deref());
        let is_expression = inspector.expressions.contains_key(&id);
        let mut row = div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(sp(6.))
            .min_h(sp(22.))
            .pl(sp(node.depth as f32 * 14.));
        let preview = value.presentation.as_ref().and_then(|hint| hint.preview.as_ref());
        row = if value.child_expression.is_some() || preview.is_some_and(|p| p.reported.is_some_and(|n| n > 0) || !p.fields.is_empty() || !node.children.is_empty()) {
            row.child(
                button(
                    SharedString::from(format!("variable-toggle-{}-{}", inspector_id.0, id.0)),
                    if node.expanded { "⌄" } else { "›" },
                    p,
                )
                .w(sp(18.))
                .px(sp(3.))
                .flex_shrink_0()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.request_variable_page(parent, inspector_id, id, false, cx)
                })),
            )
        } else {
            row.child(div().w(sp(18.)).flex_shrink_0())
        };
        let label = div().flex().items_center().flex_1().min_w_0().overflow_hidden().gap(sp(6.))
            .child(div().text_color(p.syn_prop).child(value.name.clone()))
            .when(is_expression, |row| row.child(
                div().flex_shrink_0().text_size(sp(9.)).text_color(p.text_dim)
                    .border_1().border_color(p.border).rounded(sp(2.)).px(sp(4.))
                    .child("Expression"),
            ))
            .when(value.argument, |r| {
                r.child(
                    div()
                        .text_size(sp(9.))
                        .text_color(p.text_faint)
                        .child("ARG"),
                )
            })
            .when_some(display_type, |r, name| {
                let display = div().text_color(p.text_faint).text_size(sp(10.)).child(name.to_owned());
                if let Some((_, origin)) = type_hint {
                    let basis = match origin {
                        "dwarf_shared_location" => "DWARF · shared storage location",
                        "dwarf_slice_shape" => "DWARF · slice layout",
                        _ => "DWARF",
                    };
                    let detail = format!("{basis}: {name}\nGDB: {}", value.type_name.as_deref().unwrap_or("unreported"));
                    r.child(display.id(SharedString::from(format!("variable-type-{}-{}", inspector_id.0, id.0))).tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)))
                } else {
                    r.child(display)
                }
            });
        let value_cell = div()
                    .id(SharedString::from(format!("variable-value-{}-{}", inspector_id.0, id.0)))
                    .max_w(sp(300.))
                    .min_w(sp(24.))
                    .flex_1()
                    .text_right()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .overflow_hidden()
                    .font_family(MONO_FONT)
                    .text_color(if node.error.is_some() && value.child_expression.is_none() { p.danger } else { p.syn_num })
                    .tooltip({ let detail = value.presentation.as_ref().map_or_else(|| display_value.clone(), |hint|
                        format!("{display_value}\nDebugger: {}\n{} · {}", value.value, hint.availability, hint.provenance));
                        move |window, cx| Tooltip::new(detail.clone()).build(window, cx) })
                    .child(display_value.clone());
        #[cfg(feature = "automation")]
        let value_cell = {
            let geometry = self.variable_geometry.clone();
            let text = display_value.clone();
            value_cell.relative().child(canvas(move |bounds, _, _| {
                let mut geometry = geometry.borrow_mut();
                let entry = geometry.entry((inspector_id.0, id.0)).or_default();
                entry.value = Some(bounds);
                entry.text = text.clone();
                entry.expression = is_expression;
            }, |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        };
        let label = label.when(inspector.globals.contains_key(&id), |r| r.child(
            div().flex_shrink_0().text_size(sp(9.)).text_color(p.text_dim)
                .border_1().border_color(p.border).rounded(sp(2.)).px(sp(4.)).child(if inspector.statics.contains(&id){"Static"}else{"Global"})));
        row = row.child(label).child(value_cell)
            .child(self.value_menu(parent, inspector, id, p, cx));
        if is_expression {
            let expression = value.name.clone();
            row = row.child(button(SharedString::from(format!("expression-remove-{}-{}", inspector_id.0, id.0)), "×", p)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let _ = this.change_stack_preference(parent, None, Some(&expression), cx);
                })));
        }
        #[cfg(feature = "automation")]
        let row = {
            let geometry = self.variable_geometry.clone();
            row.relative().child(canvas(move |bounds, _, _| {
                geometry.borrow_mut().entry((inspector_id.0, id.0)).or_default().row = Some(bounds);
            }, |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        };
        let mut branch = div().flex().flex_col().flex_shrink_0().child(row);
        if let Some(editor)=self.live.value_editor.as_ref().filter(|e|e.inspector==inspector_id && e.node==id) {
            branch=branch.child(self.value_editor_row(editor,p,cx));
        }
        if node.expanded {
            branch = self.variable_rows(branch, parent, inspector, Some(id), &node.children, p, cx);
            if let Some(total) = preview.and_then(|p| p.reported).filter(|n| node.loaded && (*n as usize) > node.children.len()) {
                branch = branch.child(div().text_color(p.text_dim).child(format!("{} of {total} fields captured", node.children.len())));
            }
            let mut footer = div()
                .pl(sp((node.depth as f32 + 1.) * 14. + 18.))
                .flex()
                .items_center()
                .gap(sp(6.))
                .text_color(p.text_dim);
            if node.pending.is_some() {
                branch = branch.child(footer.child("Reading…"));
            } else if node.error.is_some() || node.next_from.is_some() {
                if let Some(error) = &node.error {
                    footer = footer.child(error.clone());
                }
                branch = branch.child(
                    footer.child(
                        button(
                            SharedString::from(format!(
                                "variable-page-{}-{}",
                                inspector_id.0, id.0
                            )),
                            if node.error.is_some() {
                                "Retry"
                            } else {
                                "Load next 32"
                            },
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.request_variable_page(parent, inspector_id, id, true, cx)
                        })),
                    ),
                );
            }
        }
        branch.into_any_element()
    }
}
