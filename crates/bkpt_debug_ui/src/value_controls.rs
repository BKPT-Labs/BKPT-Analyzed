// SPDX-License-Identifier: GPL-3.0-or-later
//! Value actions retain the source inspection; no global debugger selection changes.
use crate::{stack_inspector::StackInspector, workspace::button, DebugWorkspace, PanelKind};
use bkpt_debug_model::{
    InspectionContext, InspectionData, InspectionQuery, PanelId, PanelStatus, VariableNodeId,
};
use bkpt_debug_runtime::{Command, ValueAction, ValueRequest};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    Disableable, IconName, Sizable,
};
use va_gpui_kit::theme::{sp, Palette};

pub(crate) struct ValueEditor {
    pub inspector: PanelId,
    pub node: VariableNodeId,
    pub context: InspectionContext,
    pub expression: String,
    pub input: Entity<InputState>,
    pub read: PanelId,
    pub info: Option<bkpt_debug_model::ValueInfo>,
    pub error: Option<String>,
    pub ticket: Option<u64>,
}
impl DebugWorkspace {
    pub(crate) fn value_menu(
        &self,
        parent: PanelId,
        inspector: &StackInspector,
        node: VariableNodeId,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = inspector.panel;
        let enabled = inspector
            .tree
            .node(node)
            .is_some_and(|n| n.value.expression.is_some());
        let weak = cx.weak_entity();
        Button::new(SharedString::from(format!(
            "value-actions-{}-{}",
            id.0, node.0
        )))
        .ghost()
        .small()
        .icon(IconName::Settings)
        .text_color(p.text_dim)
        .disabled(!enabled || self.live.snapshot.busy.is_some())
        .tooltip("Inspect, format, edit or watch this value")
        .dropdown_menu(move |mut menu, _, _| {
            for (action, label) in [
                ("inspect", "Inspect / Edit…"),
                ("memory", "Show in Memory…"),
                ("natural", "Format: Natural"),
                ("hexadecimal", "Format: Hexadecimal"),
                ("decimal", "Format: Decimal"),
                ("binary", "Format: Binary"),
                ("octal", "Format: Octal"),
                ("write", "Break on write"),
                ("read", "Break on read"),
                ("read_write", "Break on read or write"),
            ] {
                let weak = weak.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.value_choice(parent, id, node, action, window, cx)
                    });
                }));
            }
            menu
        })
        .into_any_element()
    }
    pub(crate) fn value_choice(
        &mut self,
        _parent: PanelId,
        id: PanelId,
        node: VariableNodeId,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(inspector) = self.live.stack_inspectors.values().find(|i| i.panel == id) else {
            return;
        };
        let Some(value) = inspector.tree.node(node) else {
            return;
        };
        let Some(expression) = value.value.expression.clone() else {
            return;
        };
        let context = inspector.context.clone();
        if ["write", "read", "read_write"].contains(&action) {
            self.live.value_ticket += 1;
            self.live.watch_controls=Some((self.live.value_ticket,self.live.snapshot.controls.clone()));
            self.command(
                Command::ValueAction(ValueRequest {
                    ticket: self.live.value_ticket,
                    context,
                    expression,
                    action: ValueAction::Watch(action.into()),
                }),
                cx,
            );
            return;
        }
        if ["natural", "hexadecimal", "decimal", "binary", "octal"].contains(&action) {
            let obsolete: Vec<_> = inspector
                .format_reads
                .iter()
                .filter(|(_, n)| **n == node)
                .map(|(p, _)| *p)
                .collect();
            for read in &obsolete {
                self.close_variable_read(*read, cx);
            }
            if let Some((key, _)) = self
                .live
                .stack_inspectors
                .iter()
                .find(|(_, i)| i.panel == id)
            {
                if let Some(open) = self.live.open_stack_frames.get_mut(&key.0) {
                    open.formats
                        .entry(key.1)
                        .or_default()
                        .insert(expression.clone(), action.into());
                }
            }
            let panel = self.presentations.inspector_id();
            let selection = context.selection.clone();
            let generation = self.live.intents.begin(panel, selection.clone());
            let inspector = self
                .live
                .stack_inspectors
                .values_mut()
                .find(|i| i.panel == id)
                .unwrap();
            for read in obsolete {
                inspector.format_reads.remove(&read);
            }
            inspector.formats.insert(node, action.into());
            inspector.format_reads.insert(panel, node);
            self.command(
                Command::InspectAt {
                    panel,
                    selection,
                    generation,
                    query: InspectionQuery::Formatted {
                        expression,
                        format: action.into(),
                    },
                },
                cx,
            );
            return;
        }
        let text = value.value.value.clone();
        if let Some(old) = self.live.value_editor.take() {
            self.close_variable_read(old.read, cx);
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let read = self.presentations.inspector_id();
        let selection = context.selection.clone();
        let generation = self.live.intents.begin(read, selection.clone());
        self.live.value_editor = Some(ValueEditor {
            inspector: id,
            node,
            context,
            expression: expression.clone(),
            input,
            read,
            info: None,
            error: None,
            ticket: None,
        });
        self.command(
            Command::InspectAt {
                panel: read,
                selection,
                generation,
                query: InspectionQuery::ValueInfo(expression),
            },
            cx,
        );
    }
    pub(crate) fn sync_value_controls(&mut self, cx: &mut Context<Self>) {
        let mut reload_globals = vec![];
        let mut reload_formats = vec![];
        for (key, inspector) in &self.live.stack_inspectors {
            if !inspector.root_loaded {
                continue;
            }
            let Some(open) = self.live.open_stack_frames.get(&key.0) else {
                continue;
            };
            if !inspector.globals_requested {
                if let Some(filter) = open.globals.get(&key.1) {
                    reload_globals.push((inspector.panel, filter.clone()));
                }
            }
            if let Some(formats) = open.formats.get(&key.1) {
                let mut queue = inspector.tree.roots().to_vec();
                while let Some(id) = queue.pop() {
                    let Some(node) = inspector.tree.node(id) else {
                        continue;
                    };
                    queue.extend(&node.children);
                    if inspector.formats.contains_key(&id) {
                        continue;
                    }
                    if let Some((expression, format)) = node
                        .value
                        .expression
                        .as_ref()
                        .and_then(|e| formats.get(e).map(|f| (e, f)))
                    {
                        reload_formats.push((
                            inspector.panel,
                            id,
                            inspector.context.selection.clone(),
                            expression.clone(),
                            format.clone(),
                        ));
                    }
                }
            }
        }
        for (panel, filter) in reload_globals {
            self.load_stack_globals(panel, filter, cx);
        }
        for (id, node, selection, expression, format) in reload_formats {
            let panel = self.presentations.inspector_id();
            let generation = self.live.intents.begin(panel, selection.clone());
            let inspector = self
                .live
                .stack_inspectors
                .values_mut()
                .find(|i| i.panel == id)
                .unwrap();
            inspector.formats.insert(node, format.clone());
            inspector.format_reads.insert(panel, node);
            self.command(
                Command::InspectAt {
                    panel,
                    selection,
                    generation,
                    query: InspectionQuery::Formatted { expression, format },
                },
                cx,
            );
        }
        let mut done = vec![];
        for inspector in self.live.stack_inspectors.values_mut() {
            let mut finished = vec![];
            for (panel, node) in &inspector.format_reads {
                match self.live.snapshot.panels.get(panel).map(|p| p.status()) {
                    Some(PanelStatus::Ready {
                        context,
                        data: InspectionData::Variables(values),
                    }) if context == &inspector.context && values.len() == 1 => {
                        inspector.formatted.insert(*node, values[0].value.clone());
                    }
                    Some(PanelStatus::Failed(e) | PanelStatus::Unavailable(e)) => {
                        inspector.formatted.insert(*node, e.clone());
                    }
                    Some(PanelStatus::Ready { .. }) => {}
                    _ => continue,
                }
                finished.push(*panel);
            }
            for panel in finished {
                inspector.format_reads.remove(&panel);
                done.push(panel);
            }
        }
        for panel in done {
            self.close_variable_read(panel, cx);
        }
        let stale = self.live.value_editor.as_ref().is_some_and(|e| {
            !self
                .live
                .stack_inspectors
                .values()
                .any(|i| i.panel == e.inspector && i.context == e.context)
        });
        if stale {
            if let Some(e) = self.live.value_editor.take() {
                self.close_variable_read(e.read, cx);
            }
            return;
        }
        if let Some(editor) = &mut self.live.value_editor {
            match self
                .live
                .snapshot
                .panels
                .get(&editor.read)
                .map(|p| p.status())
            {
                Some(PanelStatus::Ready {
                    context,
                    data: InspectionData::ValueInfo(info),
                }) if context == &editor.context => editor.info = Some(info.clone()),
                Some(PanelStatus::Failed(e) | PanelStatus::Unavailable(e)) => {
                    editor.error = Some(e.clone())
                }
                _ => {}
            }
            if let Some(outcome) = self
                .live
                .snapshot
                .value_outcome
                .as_ref()
                .filter(|o| Some(o.ticket) == editor.ticket)
            {
                editor.error = Some(match &outcome.result {
                    Ok(v) => format!("Value set to {v}"),
                    Err(e) => e.clone(),
                });
                editor.ticket = None;
            }
        }
    }
    pub(crate) fn value_editor_row(
        &self,
        editor: &ValueEditor,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().flex().flex_col().gap(sp(4.)).pl(sp(24.)).py(sp(5.));
        let detail = editor
            .info
            .as_ref()
            .map(|i| {
                format!(
                    "{} · {}{}",
                    editor.expression,
                    i.value.as_deref().unwrap_or("Unavailable"),
                    i.address
                        .map(|a| format!(" · 0x{a:08x} · {} bytes", i.size.unwrap_or(0)))
                        .unwrap_or_default()
                )
            })
            .unwrap_or("Reading value details…".into());
        row = row.child(div().text_color(p.text_dim).child(detail));
        let editable = editor
            .info
            .as_ref()
            .is_some_and(|i| i.value.as_ref().is_some_and(|v| !v.starts_with('{')))
            && editor.context.selection.saved_context.is_none();
        let mut controls = div().flex().items_center().gap(sp(5.)).child(
            div()
                .flex_1()
                .min_w(sp(80.))
                .child(Input::new(&editor.input)),
        );
        if editable {
            controls = controls.child(
                button("value-set", "Set", p)
                    .on_click(cx.listener(|this, _, _, cx| this.submit_value(cx))),
            );
        }
        if editor.info.as_ref().is_some_and(|i| i.address.is_some()) {
            controls =
                controls.child(button("value-memory", "Show in Memory", p).on_click(
                    cx.listener(|this, _, window, cx| this.show_value_memory(window, cx)),
                ));
        }
        controls = controls.child(button("value-cancel", "Cancel", p).on_click(cx.listener(
            |this, _, _, cx| {
                if let Some(e) = this.live.value_editor.take() {
                    this.close_variable_read(e.read, cx);
                }
                cx.notify();
            },
        )));
        row.child(controls)
            .when_some(editor.error.clone(), |r, e| {
                r.child(div().text_color(p.danger).child(e))
            })
            .into_any_element()
    }
    pub(crate) fn submit_value(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.live.value_editor else {
            return;
        };
        if editor.ticket.is_some() {
            return;
        }
        self.live.value_ticket += 1;
        editor.ticket = Some(self.live.value_ticket);
        let request = ValueRequest {
            ticket: self.live.value_ticket,
            context: editor.context.clone(),
            expression: editor.expression.clone(),
            action: ValueAction::Write(editor.input.read(cx).value().to_string()),
        };
        self.command(Command::ValueAction(request), cx);
    }
    fn show_value_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.live.value_editor else {
            return;
        };
        let Some(address) = editor.info.as_ref().and_then(|i| i.address) else {
            return;
        };
        let selection = editor.context.selection.clone();
        self.reveal_panel(PanelKind::Memory, cx);
        self.inputs(window, cx);
        let Some(view) = self.presentations.views.get_mut(&PanelKind::Memory) else {
            return;
        };
        view.selected = Some(selection.core_role.clone());
        let Some((_, panel)) = view
            .slots
            .iter()
            .find(|(role, _)| role == &selection.core_role)
        else {
            return;
        };
        let panel = *panel;
        if let Some(input) = self.live.inputs.get_mut(&panel.id) {
            input.selection = selection;
            input.allow_side_effects = true;
            input.text.update(cx, |input, cx| {
                input.set_value(format!("0x{address:x}"), window, cx)
            });
        }
        self.refresh(panel, cx);
        cx.notify();
    }
}
