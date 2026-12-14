// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{stack_inspector::StackInspector, workspace::button, DebugWorkspace};
use bkpt_debug_model::{InspectionData, InspectionQuery, PanelId, PanelStatus, Variable};
use bkpt_debug_runtime::Command;
use gpui::{prelude::*, *};
use gpui_component::input::Input;
use va_gpui_kit::theme::{sp, Palette};

impl DebugWorkspace {
    pub(crate) fn load_stack_globals(
        &mut self,
        inspector_id: PanelId,
        filter: String,
        cx: &mut Context<Self>,
    ) {
        let Some((key, inspector)) = self
            .live
            .stack_inspectors
            .iter_mut()
            .find(|(_, i)| i.panel == inspector_id)
        else {
            return;
        };
        if inspector.globals_read.is_some() {
            return;
        }
        inspector.globals_requested = true;
        if let Some(open) = self.live.open_stack_frames.get_mut(&key.0) {
            open.globals.insert(key.1, filter.clone());
        }
        for id in std::mem::take(&mut inspector.globals).into_keys() {
            inspector.tree.remove_root(id);
        }
        inspector.statics.clear();
        inspector.globals_error = None;
        let panel = self.presentations.inspector_id();
        let selection = inspector.context.selection.clone();
        let generation = self.live.intents.begin(panel, selection.clone());
        inspector.globals_read = Some(panel);
        self.command(
            Command::InspectAt {
                panel,
                selection,
                generation,
                query: InspectionQuery::Globals(filter),
            },
            cx,
        );
    }
    pub(crate) fn sync_stack_globals(&mut self, cx: &mut Context<Self>) {
        let mut done = vec![];
        for inspector in self.live.stack_inspectors.values_mut() {
            let Some(panel) = inspector.globals_read else {
                continue;
            };
            match self.live.snapshot.panels.get(&panel).map(|p| p.status()) {
                Some(PanelStatus::Ready {
                    context,
                    data: InspectionData::Globals(rows, complete),
                }) if context == &inspector.context => {
                    for row in rows {
                        // A frame's Globals list only contains that image. Never evaluate a row in a peer image.
                        if row.image_id.as_ref().is_some_and(|id| {
                            inspector
                                .context
                                .selection
                                .image_id
                                .as_ref()
                                .is_none_or(|i| i.0 != *id)
                        }) {
                            inspector.globals_error =
                                Some("Select an image to inspect its globals".into());
                            continue;
                        }
                        let result = inspector.tree.append_root(Variable { presentation: None,
                            name: row.name.clone(),
                            expression: Some(row.expression.clone()),
                            value: "Reading…".into(),
                            type_name: row.type_name.clone(),
                            argument: false,
                            child_expression: None,
                        });
                        match result {
                            Ok(id) => {
                                if row.is_static {
                                    inspector.statics.insert(id);
                                }
                                inspector.globals.insert(id, row.expression.clone());
                                inspector.queued.push_back((id, row.expression.clone()));
                            }
                            Err(e) => {
                                inspector.globals_error = Some(e);
                                break;
                            }
                        }
                    }
                    if !complete {
                        inspector.globals_error =
                            Some("First 50 names · narrow the filter to find more".into());
                    }
                    if rows.is_empty() {
                        inspector.globals_error = Some("No matching globals or statics".into());
                    }
                }
                Some(PanelStatus::Failed(e) | PanelStatus::Unavailable(e)) => {
                    inspector.globals_error = Some(e.clone())
                }
                Some(PanelStatus::Ready { .. }) => {
                    inspector.globals_error = Some("Frame changed; search again".into())
                }
                _ => continue,
            }
            inspector.globals_read = None;
            done.push(panel);
        }
        for panel in done {
            self.close_variable_read(panel, cx);
        }
    }
    pub(crate) fn globals_controls(
        &self,
        _parent: PanelId,
        inspector: &StackInspector,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().flex().items_center().gap(sp(6.)).pt(sp(6.));
        if let Some(field) = &inspector.globals_filter {
            let field = field.clone();
            let panel = inspector.panel;
            row = row
                .child(div().flex_1().min_w(sp(100.)).child(Input::new(&field)))
                .child(
                    button(
                        SharedString::from(format!("globals-search-{}", panel.0)),
                        if inspector.globals_read.is_some() {
                            "Reading…"
                        } else {
                            "Globals / Statics"
                        },
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let filter = field.read(cx).value().to_string();
                        this.load_stack_globals(panel, filter, cx);
                    })),
                )
        }
        div()
            .flex()
            .flex_col()
            .child(row)
            .when_some(inspector.globals_error.clone(), |d, e| {
                d.child(div().text_color(p.text_dim).child(e))
            })
            .into_any_element()
    }
}
