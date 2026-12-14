// SPDX-License-Identifier: GPL-3.0-or-later
//! Call-stack selection is shared by default; explicit per-view frames stay pinned.
use crate::{DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::{config::{CoreRole, ImageId}, RunState, StackFrame};
use gpui::Context;

pub(crate) struct SelectedFrame {
    session: String,
    incarnation: u64,
    stop: u64,
    source_revision: u64,
    pub frame: u32,
    image: Option<ImageId>,
}

impl DebugWorkspace {
    pub(crate) fn selected_stack_frame(&self, role: &CoreRole) -> Option<&SelectedFrame> {
        let frame = self.code_sources.selected_frames.get(role)?;
        let connection = self.live.snapshot.connection.as_ref()?;
        let core = connection.cores().get(role)?;
        (connection.synchronized() && core.state == RunState::Halted
            && frame.session == connection.session_id() && frame.incarnation == connection.incarnation()
            && frame.stop == core.stop_id && frame.source_revision == core.source_revision).then_some(frame)
    }

    pub(crate) fn select_stack_frame(&mut self, role: CoreRole, frame: StackFrame, cx: &mut Context<Self>) {
        if self.recordings.active() {
            if let Some(core) = self.live.snapshot.connection.as_ref().and_then(|connection| connection.cores().get(&role)) {
                let endpoint = core.endpoint.clone();
                if self.recordings.timeline.selected_core.as_ref() != Some(&endpoint) {
                    self.select_playback_core(Some(endpoint), cx);
                }
            }
            self.select_recorded_frame(frame.level, cx);
            return;
        }
        let Some(connection) = &self.live.snapshot.connection else { return };
        let Some(core) = connection.cores().get(&role) else { return };
        if !connection.synchronized() || core.state != RunState::Halted { return; }
        self.code_sources.selected_frames.insert(role.clone(), SelectedFrame {
            session: connection.session_id().into(), incarnation: connection.incarnation(),
            stop: core.stop_id, source_revision: core.source_revision, frame: frame.level,
            image: frame.image_id.clone().map(ImageId),
        });
        let changed = self.sync_frame_followers();
        if let Some(source) = frame.source {
            self.navigate_frame(role, source, frame.level, frame.image_id, cx);
        } else {
            if let Some(source) = self.code_sources.state.cores.get_mut(&role) { source.cursor = None; }
            if let Some(view) = self.presentations.views.get_mut(&PanelKind::Source) { view.selected = Some(role); }
            self.set_code_mode(crate::CodeMode::Disassembly, cx);
        }
        self.refresh_frame_followers(changed, cx);
        self.sync_stack_inspectors(cx);
        cx.notify();
    }

    pub(crate) fn sync_frame_followers(&mut self) -> Vec<PanelInstance> {
        if self.recordings.active() { return vec![]; }
        let lanes = self.presentations.views.values().flat_map(|v| v.slots.clone()).collect::<Vec<_>>();
        let mut changed = vec![];
        for (role, lane) in lanes {
            if !matches!(lane.kind, PanelKind::Source | PanelKind::Watch)
                || self.code_sources.pinned_frames.contains(&lane.id) { continue; }
            let (frame, mut image) = self.selected_stack_frame(&role)
                .map_or((0, None), |f| (f.frame, f.image.clone()));
            // Source and Watch follow the saved task the Call Stack shows; Registers stay live.
            let saved = self.pinned_saved_context(&role);
            let Some(input) = self.live.inputs.get_mut(&lane.id) else { continue };
            if self.code_sources.pinned_images.contains(&lane.id) { image = input.selection.image_id.clone(); }
            if input.selection.frame != frame || input.selection.image_id != image || input.selection.saved_context != saved {
                input.selection.frame = frame;
                input.selection.image_id = image;
                input.selection.saved_context = saved;
                self.live.intents.hide(lane.id);
                self.live.snapshot.panels.remove(&lane.id);
                changed.push(lane);
            }
        }
        changed
    }

    pub(crate) fn refresh_frame_followers(&mut self, lanes: Vec<PanelInstance>, cx: &mut Context<Self>) {
        let visible = self.visible_lanes();
        for lane in lanes {
            if !visible.contains(&lane) { continue; }
            let Some(input) = self.live.inputs.get(&lane.id) else { continue };
            let halted = self.live.snapshot.connection.as_ref().and_then(|c| c.cores().get(&input.selection.core_role))
                .is_some_and(|core| core.state == RunState::Halted);
            if !halted || (lane.kind == PanelKind::Watch && input.text.read(cx).value().trim().is_empty()) { continue; }
            self.refresh(lane, cx);
        }
    }

    pub(crate) fn follow_stack_frame(&mut self, lane: PanelInstance, cx: &mut Context<Self>) {
        self.code_sources.pinned_frames.remove(&lane.id);
        self.sync_frame_followers();
        self.refresh_frame_followers(vec![lane], cx);
        cx.notify();
    }
}
