// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded expression reads reuse the same frame context and inline variable tree.
use crate::DebugWorkspace;
use bkpt_debug_model::{InspectionData, InspectionQuery, PanelStatus};
use bkpt_debug_runtime::Command;
use gpui::Context;

impl DebugWorkspace {
    pub(crate) fn sync_stack_expressions(&mut self, cx: &mut Context<Self>) {
        let mut completed = vec![];
        for inspector in self.live.stack_inspectors.values_mut() {
            if !inspector.root_loaded { continue; }
            let removed = inspector.expressions.iter()
                .filter(|(_, expression)| !inspector.preference.expressions.contains(expression))
                .map(|(id, _)| *id).collect::<Vec<_>>();
            for id in removed {
                inspector.expressions.remove(&id);
                inspector.tree.remove_root(id);
            }
            inspector.queued.retain(|(id, _)| inspector.expressions.contains_key(id) || inspector.globals.contains_key(id));
            inspector.root_reads.retain(|panel, node| {
                if inspector.tree.node(*node).is_some() { true }
                else { completed.push(*panel); false }
            });
            inspector.children.retain(|panel, request| {
                if inspector.tree.node(request.node).is_some() { true }
                else { completed.push(*panel); false }
            });
            inspector.expression_error = None;
            for expression in &inspector.preference.expressions {
                if inspector.expressions.values().any(|e| e == expression) { continue; }
                match inspector.tree.append_root(bkpt_debug_model::Variable { presentation: None, expression: None,
                    name: expression.clone(), value: "Reading…".into(), type_name: None,
                    argument: false, child_expression: None,
                }) {
                    Ok(node) => {
                        inspector.expressions.insert(node, expression.clone());
                        inspector.queued.push_back((node, expression.clone()));
                    }
                    Err(error) => { inspector.expression_error = Some(error); break; }
                }
            }
            let mut finished = vec![];
            for (panel, node) in &inspector.root_reads {
                let result = match self.live.snapshot.panels.get(panel).map(|p| p.status()) {
                    Some(PanelStatus::Ready {
                        context,
                        data: InspectionData::Variables(values),
                    }) if context == &inspector.context && values.len() == 1 => {
                        Ok(values[0].clone())
                    }
                    Some(PanelStatus::Ready { .. }) => {
                        Err("Frame changed; refresh its expressions".into())
                    }
                    Some(PanelStatus::Failed(reason) | PanelStatus::Unavailable(reason)) => {
                        Err(reason.clone())
                    }
                    _ => continue,
                };
                inspector.tree.resolve_root(*node, result);
                finished.push(*panel);
            }
            for panel in finished {
                inspector.root_reads.remove(&panel);
                completed.push(panel);
            }
        }
        for panel in completed {
            self.close_variable_read(panel, cx);
        }

        // Bound all visible cores together. Remaining rows are queued, not dropped.
        let pending: usize = self
            .live
            .stack_inspectors
            .values()
            .map(|i| i.root_reads.len())
            .sum();
        let mut commands = vec![];
        for inspector in self.live.stack_inspectors.values_mut() {
            while pending + commands.len() < 8 {
                let Some((node, expression)) = inspector.queued.pop_front() else {
                    break;
                };
                let panel = self.presentations.inspector_id();
                let selection = inspector.context.selection.clone();
                let generation = self.live.intents.begin(panel, selection.clone());
                inspector.root_reads.insert(panel, node);
                commands.push(Command::InspectAt {
                    panel,
                    selection,
                    query: InspectionQuery::Expression(expression),
                    generation,
                });
            }
        }
        for command in commands {
            self.command(command, cx);
        }
    }
}
