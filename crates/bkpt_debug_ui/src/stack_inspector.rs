// SPDX-License-Identifier: GPL-3.0-or-later
//! Embedded inspectors have their own request identity; locals never replace the stack.
use crate::stack_preferences::StackPreference;
use crate::{DebugWorkspace, PanelKind};
use bkpt_debug_model::{
    config::ImageId, InspectionContext, InspectionData, InspectionQuery, PanelId, PanelStatus,
    RunState, StackFrame,
};
use bkpt_debug_runtime::Command;
use gpui::Context;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(crate) struct OpenStack {
    pub context: InspectionContext,
    pub frames: BTreeSet<u32>,
    pub raw_names: bool,
    pub expanded_groups: BTreeMap<u32, bool>,
    pub formats: BTreeMap<u32, BTreeMap<String,String>>,
    pub globals: BTreeMap<u32,String>,
}

pub(crate) struct StackInspector {
    pub globals_requested: bool,
    pub globals: BTreeMap<bkpt_debug_model::VariableNodeId, String>,
    pub statics: BTreeSet<bkpt_debug_model::VariableNodeId>,
    pub globals_read: Option<PanelId>,
    pub globals_filter: Option<gpui::Entity<gpui_component::input::InputState>>,
    pub globals_error: Option<String>,
    pub formats: BTreeMap<bkpt_debug_model::VariableNodeId, String>,
    pub format_reads: BTreeMap<PanelId, bkpt_debug_model::VariableNodeId>,
    pub formatted: BTreeMap<bkpt_debug_model::VariableNodeId, String>,
    pub panel: PanelId,
    pub context: InspectionContext,
    pub tree: bkpt_debug_model::VariableTree,
    pub root_loaded: bool,
    pub visible_internals: BTreeSet<Option<bkpt_debug_model::VariableNodeId>>,
    pub locals_error: Option<String>,
    pub expression_error: Option<String>,
    pub expressions: BTreeMap<bkpt_debug_model::VariableNodeId, String>,
    pub children: BTreeMap<PanelId, bkpt_debug_model::ChildRequest>,
    pub preference: StackPreference,
    pub root_reads: BTreeMap<PanelId, bkpt_debug_model::VariableNodeId>,
    pub queued: VecDeque<(bkpt_debug_model::VariableNodeId, String)>,
    pub input: Option<crate::live::PaneInput>,
}
impl StackInspector {
    pub fn includes(&self, panel: PanelId) -> bool {
        self.globals_read == Some(panel) || self.format_reads.contains_key(&panel) || self.panel == panel
            || self.children.contains_key(&panel)
            || self.root_reads.contains_key(&panel)
    }
}

impl DebugWorkspace {
    pub(crate) fn active_stack_level(
        &self,
        context: &InspectionContext,
        frames: &[StackFrame],
    ) -> Option<u32> {
        if self.recordings.active() && self.recordings.timeline.selected_core.as_deref() == Some(&context.endpoint) {
            return self.recordings.selected_frame.filter(|level| frames.iter().any(|frame| frame.level == *level))
                .or_else(|| frames.first().map(|frame| frame.level));
        }
        let selected = self
            .selected_stack_frame(&context.selection.core_role)
            .map_or(0, |f| f.frame);
        frames
            .iter()
            .find(|f| f.level == selected)
            .or_else(|| frames.first())
            .map(|f| f.level)
    }

    pub(crate) fn sync_stack_inspectors(&mut self, cx: &mut Context<Self>) {
        let stacks = self
            .visible_lanes()
            .into_iter()
            .filter_map(|lane| {
                if lane.kind != PanelKind::CallStack {
                    return None;
                }
                let PanelStatus::Ready {
                    context,
                    data: InspectionData::Stack(frames),
                } = self.live.snapshot.panels.get(&lane.id)?.status()
                else {
                    return None;
                };
                let connection = self.live.snapshot.connection.as_ref()?;
                let core = connection.cores().get(&context.selection.core_role)?;
                if !connection.synchronized()
                    || core.state != RunState::Halted
                    || context.session_id != connection.session_id()
                    || context.incarnation != connection.incarnation()
                    || context.stop_id != core.stop_id
                    || context.state_revision != core.state_revision
                    || context.source_revision != core.source_revision
                    || context.artifacts != core.artifacts
                    || self
                        .live
                        .snapshot
                        .controls
                        .cores
                        .get(&context.selection.core_role)
                        .is_some_and(|c| c.pending.is_some() || c.needs_refresh)
                {
                    return None;
                }
                Some((lane.id, context.clone(), frames.clone()))
            })
            .collect::<Vec<_>>();
        // Keep card expansion intent through a pending refresh at the same stop.
        // Values still require a new matching inspection before they are displayed.
        let visible=self.visible_lanes();
        self.live.open_stack_frames.retain(|parent, open| visible.iter().any(|p|p.id==*parent)
            && self.live.snapshot.connection.as_ref().is_some_and(|c|c.synchronized()
                && c.session_id()==open.context.session_id && c.incarnation()==open.context.incarnation
                && c.cores().get(&open.context.selection.core_role).is_some_and(|core|
                    core.state==RunState::Halted && core.stop_id==open.context.stop_id
                    && core.source_revision==open.context.source_revision && core.artifacts==open.context.artifacts)));
        let mut desired = vec![];
        for (parent, context, frames) in stacks {
            let initial = self.active_stack_level(&context, &frames);
            let open = self.live.open_stack_frames.entry(parent).or_insert_with(|| OpenStack {
                context: context.clone(), frames: initial.into_iter().collect(),
                formats:Default::default(),globals:Default::default(),
                raw_names: false, expanded_groups: BTreeMap::new(),
            });
            if open.context.endpoint != context.endpoint || open.context.selection.saved_context != context.selection.saved_context
                || open.context.selection.image_id != context.selection.image_id {
                open.expanded_groups.clear();
            }
            open.context = context.clone();
            open.frames.retain(|level| frames.iter().any(|f| f.level == *level));
            for frame in frames.iter().filter(|f| open.frames.contains(&f.level)) {
                let mut context = context.clone();
                context.selection.frame = frame.level;
                context.selection.image_id = frame.image_id.clone().map(ImageId);
                desired.push(((parent, frame.level), context));
            }
        }
        let obsolete = self
            .live
            .stack_inspectors
            .iter()
            .filter(|(parent, inspector)| {
                !desired.iter().any(|(id, context)| {
                    id == *parent
                        && context == &inspector.context
                })
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for parent in obsolete {
            self.close_stack_frame(parent, cx);
        }
        for (parent, context) in desired {
            let preference = self.stack_preference(parent.0);
            if let Some(inspector) = self.live.stack_inspectors.get_mut(&parent) {
                inspector.preference = preference;
                continue;
            }
            let panel = self.presentations.inspector_id();
            let selection = context.selection.clone();
            let generation = self.live.intents.begin(panel, selection.clone());
            self.live.stack_inspectors.insert(
                parent,
                StackInspector {
                    globals_requested:false,
                    globals:Default::default(), statics:Default::default(), globals_read:None, globals_filter:None, globals_error:None,
                    formats:Default::default(), format_reads:Default::default(), formatted:Default::default(),
                    panel,
                    context,
                    tree: Default::default(),
                    root_loaded: false,
                    visible_internals: BTreeSet::new(),
                    locals_error: None,
                    expression_error: None,
                    expressions: BTreeMap::new(),
                    children: BTreeMap::new(),
                    preference,
                    root_reads: BTreeMap::new(),
                    queued: VecDeque::new(),
                    input: None,
                },
            );
            self.command(
                    Command::InspectAt {
                        panel,
                        selection,
                        query: InspectionQuery::Locals,
                        generation,
                    },
                    cx,
            );
        }
        self.sync_variable_trees(cx);
        self.sync_stack_globals(cx);
        self.sync_stack_expressions(cx);
        self.sync_value_controls(cx);
    }

    pub(crate) fn close_stack_inspector(&mut self, parent: PanelId, cx: &mut Context<Self>) {
        let keys = self.live.stack_inspectors.keys().filter(|(id, _)| *id == parent).copied().collect::<Vec<_>>();
        for key in keys { self.close_stack_frame(key, cx); }
    }

    pub(crate) fn close_stack_frame(&mut self, key: (PanelId, u32), cx: &mut Context<Self>) {
        let Some(inspector) = self.live.stack_inspectors.remove(&key) else {
            return;
        };
        for panel in std::iter::once(inspector.panel)
            .chain(inspector.children.into_keys())
            .chain(inspector.root_reads.into_keys())
            .chain(inspector.globals_read)
            .chain(inspector.format_reads.into_keys())
        {
            self.close_variable_read(panel, cx);
        }
    }

    pub(crate) fn toggle_stack_card(&mut self, parent: PanelId, role: bkpt_debug_model::config::CoreRole, frame: StackFrame, cx: &mut Context<Self>) {
        let Some(open) = self.live.open_stack_frames.get_mut(&parent) else { return; };
        if open.frames.remove(&frame.level) {
            self.sync_stack_inspectors(cx);
            cx.notify();
        } else {
            open.frames.insert(frame.level);
            self.select_stack_frame(role, frame, cx);
        }
    }

}
