// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared dock preferences; application hosts select their own local storage path.
use crate::{layout::{default_layout, dev_layout}, CorePresentation, DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::config::CoreRole;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use va_gpui_kit::{
    saved_layout::SavedLayout,
    state_file::{self, StateFile},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ViewPreference {
    pub mode: CorePresentation,
    pub selected: Option<CoreRole>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_roles: Vec<String>,
    pub weights: BTreeMap<CoreRole, f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ViewStyle {
    pub radius: f32,
    pub spacing: f32,
}

impl Default for ViewStyle {
    fn default() -> Self {
        Self { radius: va_gpui_kit::theme::PANE_RADIUS, spacing: va_gpui_kit::theme::PANE_GAP }
    }
}

impl ViewStyle {
    fn validate(self) -> Result<(), String> {
        if [self.radius, self.spacing].iter().any(|value| !value.is_finite() || !(0.0..=12.0).contains(value)) {
            return Err("View radius and spacing must be between 0 and 12 px".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct LayoutPreset {
    pub dock: SavedLayout<PanelKind>,
    pub code_mode: crate::CodeMode,
    pub code_ratio: f32,
    // Older Studio builds require this field when reading a shared default preset.
    #[serde(rename = "development_mode", skip_deserializing)]
    legacy_dev_mode: bool,
    #[serde(default)]
    pub style: ViewStyle,
}

impl LayoutPreset {
    fn validate(&self) -> Result<(), String> {
        self.dock.items()?;
        self.style.validate()?;
        if !self.code_ratio.is_finite() || !(0.2..=0.8).contains(&self.code_ratio) {
            return Err("Invalid source/disassembly split".into());
        }
        Ok(())
    }
}

/// The two arrangements that the toolbar switches between.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LayoutMode {
    #[default]
    Debug,
    Dev,
}

impl LayoutMode {
    pub const ALL: [Self; 2] = [Self::Debug, Self::Dev];

    pub fn title(self) -> &'static str {
        match self {
            Self::Debug => "Debug",
            Self::Dev => "Dev",
        }
    }

    pub fn shipped(self) -> va_gpui_kit::layout::Layout<PanelInstance> {
        match self {
            Self::Debug => default_layout(),
            Self::Dev => dev_layout(),
        }
    }

    fn default_file(self) -> &'static str {
        match self {
            Self::Debug => "layout-default.json",
            Self::Dev => "layout-default-dev.json",
        }
    }
}

/// What a mode looked like when the user left it. Radius and spacing belong to both modes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ModeLayout {
    dock: SavedLayout<PanelKind>,
    code_mode: crate::CodeMode,
    code_ratio: f32,
    #[serde(default)]
    target_dock_key: Option<String>,
    #[serde(default)]
    target_docks: BTreeMap<String, SavedLayout<PanelKind>>,
}

impl ModeLayout {
    fn validate(&self) -> Result<(), String> {
        if self.target_docks.len() > 64 { return Err("Too many saved target layouts".into()); }
        for dock in self.target_docks.values().chain([&self.dock]) { dock.restore(|kind| Some(kind.primary()))?; }
        if !self.code_ratio.is_finite() || !(0.2..=0.8).contains(&self.code_ratio) {
            return Err("Invalid source/disassembly split".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    /// The mode that `dock` and the code fields below belong to.
    #[serde(default)]
    layout_mode: LayoutMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    other_mode: Option<ModeLayout>,
    #[serde(default)]
    flash: crate::flash::FlashPreferences,
    #[serde(default)]
    follow_agent: bool,
    #[serde(default = "default_agent_highlights")]
    agent_highlights: bool,
    #[serde(default)]
    style: ViewStyle,
    #[serde(default)]
    targets_layout_version: u8,
    #[serde(default)]
    code_mode: crate::CodeMode,
    #[serde(default = "default_code_ratio")]
    code_ratio: f32,
    dock: SavedLayout<PanelKind>,
    #[serde(default)]
    target_dock_key: Option<String>,
    #[serde(default)]
    target_docks: BTreeMap<String, SavedLayout<PanelKind>>,
    #[serde(default)]
    views: BTreeMap<PanelKind, ViewPreference>,
    #[serde(default)]
    expressions: crate::stack_preferences::StackPreferences,
    #[serde(default)]
    symbol_watches: crate::symbol_watches::SymbolPreferences,
    #[serde(default)]
    inline_watches: crate::inline_watch::InlineWatches,
    #[serde(default)]
    trace_settings: crate::hardware_trace::TracePreferences,
    #[serde(default)]
    fault_preferences: bkpt_debug_runtime::FaultPreferences,
    #[serde(default = "default_follow_source")]
    follow_source: bool,
    #[serde(default)]
    capture_settings: crate::trace_capture::CapturePreferences,
    #[serde(default)]
    history_settings: BTreeMap<String, bkpt_debug_runtime::HistorySettings>,
    #[serde(default)]
    core_history_settings: BTreeMap<String, BTreeMap<CoreRole, bkpt_debug_runtime::HistorySettings>>,
    #[serde(default)]
    history_view: crate::history_viewport::HistoryViewPreferences,
    #[serde(default)]
    trace_charts: BTreeMap<String, crate::trace_charts::SavedCharts>,
}
fn default_follow_source() -> bool { true }
fn default_code_ratio() -> f32 {
    0.6
}
fn default_agent_highlights() -> bool { true }
impl DebugWorkspace {
    fn layout_preset(&self) -> LayoutPreset {
        LayoutPreset {
            dock: SavedLayout::capture(&self.layout, |panel| panel.kind),
            code_mode: self.code_mode,
            code_ratio: self.code_ratio,
            style: self.view_style,
            legacy_dev_mode: false,
        }
    }

    fn mode_layout(&self) -> ModeLayout {
        let preset = self.layout_preset();
        ModeLayout {
            dock: preset.dock,
            code_mode: preset.code_mode,
            code_ratio: preset.code_ratio,
            target_dock_key: self.target_layout_key.clone(),
            target_docks: self.target_layouts.clone(),
        }
    }

    pub(crate) fn default_preset(&self) -> Option<&LayoutPreset> {
        match self.layout_mode {
            LayoutMode::Debug => self.default_layout.as_ref(),
            LayoutMode::Dev => self.default_dev_layout.as_ref(),
        }
    }

    /// Leave this mode as it is and show the other one as it was left. The first time, that is
    /// its saved default. Views that only one mode shows keep their state for the way back.
    pub(crate) fn set_layout_mode(&mut self, mode: LayoutMode, cx: &mut gpui::Context<Self>) {
        if self.layout_mode == mode { return; }
        let left = self.mode_layout();
        self.layout_mode = mode;
        let next = self.other_mode.replace(left).or_else(|| self.default_preset().map(|preset| ModeLayout {
            dock: preset.dock.clone(),
            code_mode: preset.code_mode,
            code_ratio: preset.code_ratio,
            target_dock_key: None,
            target_docks: BTreeMap::new(),
        }));
        let shown = next.and_then(|next| match next.dock.restore(|kind| Some(kind.primary())) {
            Ok(layout) => Some((layout, next)),
            Err(error) => {
                self.default_layout_error = Some(error);
                None
            }
        });
        if let Some((layout, next)) = shown {
            self.layout = layout;
            self.code_mode = next.code_mode;
            self.code_ratio = next.code_ratio;
            self.target_layout_key = next.target_dock_key;
            self.target_layouts = next.target_docks;
        } else {
            self.layout = mode.shipped();
            self.code_mode = crate::CodeMode::Source;
            self.code_ratio = default_code_ratio();
            self.target_layout_key = None;
            self.target_layouts.clear();
        }
        self.fit_layout_to_target();
        self.locate_panel(None, cx);
        self.sync_visible(cx);
        self.save_layout();
        cx.notify();
    }

    pub(crate) fn fit_layout_to_target(&mut self) {
        self.reconcile_target_panels(true);
        for panel in self.layout.open_panels() {
            if !self.panel_available(panel.kind) { self.layout.close(panel); }
        }
    }

    pub fn saved_layout(&self) -> WorkspaceLayout {
        let preset = self.layout_preset();
        let mut views = self.presentations.pending.clone();
        for (kind, view) in &self.presentations.views {
            if !view.slots.is_empty() {
                views.insert(
                    *kind,
                    ViewPreference {
                        mode: view.mode,
                        selected: view.selected.clone(),
                        pane_roles: Vec::new(),
                        weights: view
                            .slots
                            .iter()
                            .zip(&view.weights)
                            .map(|((r, _), w)| (r.clone(), *w))
                            .collect(),
                    },
                );
            }
        }
        WorkspaceLayout {
            layout_mode: self.layout_mode,
            other_mode: self.other_mode.clone(),
            flash: self.live.flash_preferences.clone(),
            follow_agent: self.live.follow_agent,
            agent_highlights: self.live.agent_feedback.enabled,
            style: self.view_style,
            targets_layout_version: 1,
            code_mode: preset.code_mode,
            code_ratio: self.code_ratio,
            dock: preset.dock,
            target_dock_key: self.target_layout_key.clone(),
            target_docks: self.target_layouts.clone(),
            views,
            expressions: self.stack_preferences.clone(),
            symbol_watches: self.symbol_preferences.clone(),
            inline_watches: self.inline_watches.clone(),
            trace_settings: self.trace_preferences.clone(),
            fault_preferences: self.fault_preferences.as_ref().clone(),
            follow_source: self.follow_source,
            capture_settings: self.capture_preferences.clone(),
            history_settings: self.history_preferences.workspaces.clone(),
            core_history_settings: self.history_preferences.cores.clone(),
            history_view: self.history_view_preferences,
            trace_charts: self.recordings.live_trace_ui.as_ref().unwrap_or(&self.live.trace_ui).charts.borrow().preferences(),
        }
    }
    /// Load only before mounting a session: no inspection IDs cross app lifetimes.
    pub fn restore_layout(&mut self, saved: WorkspaceLayout) -> Result<(), String> {
        if self.live.runtime.is_some() {
            return Err("Restore layout before opening a debug session".into());
        }
        let layout = saved.dock.restore(|kind| Some(kind.primary()))?;
        saved.style.validate()?;
        if saved.target_docks.len() > 64 { return Err("Too many saved target layouts".into()); }
        for dock in saved.target_docks.values() { dock.restore(|kind| Some(kind.primary()))?; }
        for (kind, view) in &saved.views {
            if !(kind.has_core_lanes() || kind.viewalyzer())
                || view.pane_roles.len() > 2
                || (!kind.viewalyzer() && !view.pane_roles.is_empty())
                || view.weights.len() > 256
                || view.weights.values().any(|w| !w.is_finite() || *w <= 0.)
            {
                return Err("Invalid core comparison layout".into());
            }
        }
        if !saved.code_ratio.is_finite() || !(0.2..=0.8).contains(&saved.code_ratio) {
            return Err("Invalid source/disassembly split".into());
        }
        if let Some(other) = &saved.other_mode { other.validate()?; }
        saved.expressions.validate()?;
        saved.symbol_watches.validate()?;
        saved.inline_watches.validate()?;
        saved.trace_settings.validate()?;
        saved.capture_settings.validate()?;
        let history = crate::history_setup::HistoryPreferences { workspaces: saved.history_settings, cores: saved.core_history_settings };
        history.validate()?;
        self.history_preferences = history;
        self.history_view_preferences = saved.history_view;
        if saved.trace_charts.len()>128 {return Err("Too many saved chart workspaces".into());}
        for charts in saved.trace_charts.values() {charts.validate()?;}
        self.live.trace_ui.charts.borrow_mut().saved=saved.trace_charts;
        self.symbol_preferences=saved.symbol_watches;
        self.inline_watches = saved.inline_watches;
        self.trace_preferences=saved.trace_settings;
        self.fault_preferences = saved.fault_preferences.into();
        self.follow_source = saved.follow_source;
        self.capture_preferences=saved.capture_settings;
        self.code_mode = saved.code_mode;
        self.stack_preferences = saved.expressions;
        self.live.agent_feedback.enabled = saved.agent_highlights;
        self.live.follow_agent = saved.follow_agent;
        self.live.flash_preferences = saved.flash;
        self.code_ratio = saved.code_ratio;
        self.view_style = saved.style;
        self.layout = layout;
        self.layout_mode = saved.layout_mode;
        self.other_mode = saved.other_mode;
        self.target_layout_key = saved.target_dock_key;
        self.target_layouts = saved.target_docks;
        if saved.targets_layout_version == 0 && self.layout.is_open(PanelKind::Targets.primary()) {
            // Early Zed builds squeezed Targets into the Registers tile.
            self.layout.close(PanelKind::Targets.primary());
            crate::layout::open_targets(&mut self.layout);
        }
        self.presentations.pending = saved.views;
        self.reconcile_target_panels(true);
        Ok(())
    }
    pub fn persist_layout_at(&mut self, path: PathBuf) {
        self.fault_preferences = Default::default();
        self.follow_source = default_follow_source();
        self.live.flash_preferences = Default::default();
        self.default_layout_error = None;
        for mode in LayoutMode::ALL {
            let default_path = path.with_file_name(mode.default_file());
            let preset = state_file::read::<Option<LayoutPreset>>(&default_path).and_then(|saved| {
                let saved = saved.flatten();
                if let Some(preset) = &saved { preset.validate()?; }
                Ok(saved)
            }).unwrap_or_else(|error| {
                self.default_layout_error = Some(format!(
                    "Could not restore default layout from {}: {error}. Saved file preserved.",
                    default_path.display()));
                None
            });
            let (default, file) = self.default_of(mode);
            *default = preset;
            *file = Some(StateFile::new(default_path));
        }
        let result = state_file::read::<WorkspaceLayout>(&path).and_then(|saved| {
            if let Some(saved) = saved {
                self.restore_layout(saved)?;
            } else if let Some(preset) = self.default_layout.clone() {
                let mut saved = self.saved_layout();
                saved.dock = preset.dock;
                saved.code_mode = preset.code_mode;
                saved.code_ratio = preset.code_ratio;
                saved.style = preset.style;
                saved.target_dock_key = None;
                saved.target_docks.clear();
                self.restore_layout(saved)?;
            }
            Ok(())
        });
        match result {
            Ok(()) => self.layout_file = Some(StateFile::new(path)),
            Err(e) => {
                self.layout_error = Some(format!(
                    "Could not restore {}: {e}. Saved file preserved.",
                    path.display()
                ))
            }
        }
    }
    pub(crate) fn save_layout(&mut self) {
        if self.layout_file.is_some() {
            let saved = self.saved_layout();
            if let Some(file) = &mut self.layout_file {
                file.save(&saved);
                self.layout_error = file.error();
            }
        }
        if let Some(error) = self.default_write_error() {
            self.default_layout_error = Some(error);
        }
    }

    fn default_of(&mut self, mode: LayoutMode) -> (&mut Option<LayoutPreset>, &mut Option<StateFile>) {
        match mode {
            LayoutMode::Debug => (&mut self.default_layout, &mut self.default_layout_file),
            LayoutMode::Dev => (&mut self.default_dev_layout, &mut self.default_dev_layout_file),
        }
    }

    fn default_write_error(&self) -> Option<String> {
        [&self.default_layout_file, &self.default_dev_layout_file].into_iter().flatten().find_map(StateFile::error)
    }

    /// Save the arrangement on screen as the default of the mode that is on.
    pub(crate) fn save_default_layout(&mut self, cx: &mut gpui::Context<Self>) {
        self.write_default_layout(Some(self.layout_preset()), cx);
    }

    pub(crate) fn reset_default_layout(&mut self, cx: &mut gpui::Context<Self>) {
        self.write_default_layout(None, cx);
        self.reset_layout(cx);
    }

    fn write_default_layout(&mut self, preset: Option<LayoutPreset>, cx: &mut gpui::Context<Self>) {
        self.default_layout_error = None;
        let (default, file) = self.default_of(self.layout_mode);
        *default = preset;
        if let Some(file) = file {
            file.save(default);
            // Surface background write errors even if the user makes no further edits.
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                if let Err(error) = this.update(cx, |this, cx| {
                    this.default_layout_error = this.default_write_error();
                    cx.notify();
                }) { log::debug!("Layout owner closed: {error}"); }
            }).detach();
        } else {
            self.default_layout_error = Some("Open a project before saving a default layout.".into());
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, TestAppContext};

    #[gpui::test]
    fn legacy_dev_layout_restores_tiles_inspectors_and_code_mode(cx: &mut TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let source = PanelKind::Source.primary();
            let tile = workspace.layout.tile_ids().into_iter().find(|id| {
                workspace.layout.tile_items(*id).is_some_and(|items| items.contains(&source))
            }).unwrap();
            workspace.layout.move_to_tile(PanelKind::Registers.primary(), tile);
            workspace.layout.open(PanelKind::Registers.primary(), true);
            // Exact binary fractions keep this round-trip assertion independent
            // of the tiling engine's floating-point weight normalization.
            if let Some(va_gpui_kit::layout::LayoutNode::Split { children, .. }) = &mut workspace.layout.root {
                if let va_gpui_kit::layout::LayoutNode::Split { weights, .. } = &mut children[0] {
                    *weights = vec![0.25, 0.25, 0.5];
                }
            }
            workspace.code_mode = crate::CodeMode::Mixed;
            workspace.presentations.ensure(PanelKind::Registers, &["app".into(), "radio".into()]);
            let inspector_ids = workspace.presentations.views[&PanelKind::Registers].slots.clone();
            let before = serde_json::to_value(workspace.layout_preset()).unwrap();
            assert!(!workspace.visible_lanes().is_empty());

            let mut saved = serde_json::to_value(workspace.saved_layout()).unwrap();
            saved["development_mode"] = true.into();
            let mut restored = DebugWorkspace::new();
            restored.restore_layout(serde_json::from_value(saved).unwrap()).unwrap();
            assert_eq!(restored.panels(), workspace.panels());
            assert_eq!(restored.code_mode, crate::CodeMode::Mixed);
            assert!(restored.layout.is_active(PanelKind::Registers.primary()));
            assert_eq!(serde_json::to_value(restored.layout_preset()).unwrap(), before);

            workspace.reveal_source(cx);
            assert!(workspace.layout.is_active(source));
            workspace.reveal_panel(PanelKind::Registers, cx);
            assert!(workspace.layout.is_active(PanelKind::Registers.primary()));
            assert_eq!(serde_json::to_value(workspace.layout_preset()).unwrap(), before);
            assert_eq!(workspace.presentations.views[&PanelKind::Registers].slots, inspector_ids);
        });
    }

    #[gpui::test]
    fn saved_default_applies_to_new_workspaces_and_reset_restores_shipped_layout(cx: &mut TestAppContext) {
        let directory = std::env::temp_dir().join(format!("bkpt-default-layout-{}-{:?}",
            std::process::id(), std::thread::current().id()));
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            workspace.persist_layout_at(directory.join("project-one.json"));
            workspace.layout.close(PanelKind::Events.primary());
            workspace.layout.open(PanelKind::Memory.primary(), true);
            workspace.view_style = ViewStyle { radius: 0., spacing: 12. };
            let expected = serde_json::to_value(workspace.layout_preset()).unwrap();
            assert_eq!(expected["development_mode"], false);
            workspace.save_default_layout(cx);
            drop(workspace.default_layout_file.take());

            let mut another = DebugWorkspace::new();
            another.persist_layout_at(directory.join("project-two.json"));
            assert_eq!(serde_json::to_value(another.layout_preset()).unwrap(), expected);
            assert!(another.layout_error.is_none());
            assert!(another.default_layout_error.is_none());
            drop(another);

            workspace.layout.close(PanelKind::Memory.primary());
            workspace.reset_layout(cx);
            assert_eq!(serde_json::to_value(workspace.layout_preset()).unwrap(), expected);

            workspace.default_layout_file = Some(StateFile::new(directory.join("layout-default.json")));
            workspace.reset_default_layout(cx);
            assert!(workspace.default_layout.is_none());
            let shipped = DebugWorkspace::new();
            assert_eq!(serde_json::to_value(workspace.layout_preset()).unwrap(),
                serde_json::to_value(shipped.layout_preset()).unwrap());
            drop(workspace.default_layout_file.take());
            drop(workspace.layout_file.take());
            assert!(state_file::read::<Option<LayoutPreset>>(&directory.join("layout-default.json"))
                .unwrap().unwrap().is_none());

            let mut next = DebugWorkspace::new();
            next.persist_layout_at(directory.join("project-three.json"));
            assert_eq!(serde_json::to_value(next.layout_preset()).unwrap(),
                serde_json::to_value(shipped.layout_preset()).unwrap());
        });
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_layouts_preserve_target_layouts_with_or_without_a_mode_flag() {
        let mut workspace = DebugWorkspace::new();
        workspace.reconcile_target_panels(true);
        let target_layouts = serde_json::to_value(&workspace.target_layouts).unwrap();
        let mut saved = serde_json::to_value(workspace.saved_layout()).unwrap();
        saved.as_object_mut().unwrap().remove("style");
        for flag in [None, Some(false), Some(true)] {
            let mut legacy = saved.clone();
            if let Some(flag) = flag { legacy["development_mode"] = flag.into(); }
            let mut restored = DebugWorkspace::new();
            restored.restore_layout(serde_json::from_value(legacy).unwrap()).unwrap();
            assert_eq!(serde_json::to_value(&restored.target_layouts).unwrap(), target_layouts);
            assert_eq!(serde_json::to_value(restored.layout_preset()).unwrap(),
                serde_json::to_value(workspace.layout_preset()).unwrap());
            assert!(serde_json::to_value(restored.saved_layout()).unwrap().get("development_mode").is_none());
        }
    }

    #[test]
    fn invalid_default_is_preserved_without_blocking_the_project_layout() {
        let directory = std::env::temp_dir().join(format!("bkpt-invalid-default-{}-{:?}",
            std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&directory).unwrap();
        let default_path = directory.join("layout-default.json");
        std::fs::write(&default_path, "invalid saved preference").unwrap();
        let mut workspace = DebugWorkspace::new();
        workspace.persist_layout_at(directory.join("project.json"));
        assert!(workspace.default_layout_error.is_some());
        assert!(workspace.layout_file.is_some());
        assert!(workspace.default_layout.is_none());
        drop(workspace);
        assert_eq!(std::fs::read_to_string(default_path).unwrap(), "invalid saved preference");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn observation_and_viewalyzer_trace_panels_restore_independently() {
        let mut workspace = DebugWorkspace::new();
        let observations = PanelKind::Traces.primary();
        let recording = PanelKind::ViewAlyzerTraces.primary();
        let old_kind: PanelKind = serde_json::from_str("\"traces\"").unwrap();
        assert_eq!(old_kind.primary(), observations);
        assert_eq!(observations.id.0, 14);
        crate::layout::reveal_panel(&mut workspace.layout, old_kind);
        crate::layout::reveal_panel(&mut workspace.layout, recording.kind);
        workspace.presentations.pending.insert(recording.kind, ViewPreference {
            mode: CorePresentation::Stacked, pane_roles: vec!["control".into(), "worker".into()],
            ..Default::default()
        });
        let saved = serde_json::to_vec(&workspace.saved_layout()).unwrap();
        let mut restored = DebugWorkspace::new();
        restored.restore_layout(serde_json::from_slice(&saved).unwrap()).unwrap();
        assert!(restored.layout.is_open(observations));
        assert!(restored.layout.is_open(recording));
        let (mode, roles) = restored.hosted_layout(recording.kind);
        assert_eq!(mode, CorePresentation::Stacked);
        assert_eq!(roles, ["control", "worker"]);
        restored.layout.close(recording);
        assert!(restored.layout.is_open(observations));
    }

    #[test]
    fn code_impact_roundtrips_as_a_dock_panel_without_changing_existing_ids() {
        let mut workspace = DebugWorkspace::new();
        let source = PanelKind::Source.primary();
        let impact = PanelKind::CodeImpact.primary();
        assert_eq!(source.id.0, 5);
        assert_eq!(PanelKind::Peripherals.primary().id.0, 15);
        let tile = workspace.layout.tile_ids().into_iter().find(|id| {
            workspace.layout.tile_items(*id).is_some_and(|items| items.contains(&source))
        }).unwrap();
        workspace.layout.add_to_tile(impact, tile);
        workspace.layout.open(impact, true);
        let bytes = serde_json::to_vec(&workspace.saved_layout()).unwrap();
        let mut restored = DebugWorkspace::new();
        restored.restore_layout(serde_json::from_slice(&bytes).unwrap()).unwrap();
        assert_eq!(restored.layout.open_panels(), workspace.layout.open_panels());
        let code_tile = restored.layout.tile_ids().into_iter().find(|id| {
            restored.layout.tile_items(*id).is_some_and(|items| items.contains(&source))
        }).unwrap();
        assert!(restored.layout.tile_items(code_tile).unwrap().contains(&impact));
        restored.layout.close(impact);
        assert!(restored.layout.is_open(source));
    }
    #[test]
    fn workspace_restores_follow_and_confirmed_fault_choices_with_first_launch_defaults() {
        let mut workspace = DebugWorkspace::new();
        assert!(workspace.follow_source);
        let mut legacy = serde_json::to_value(workspace.saved_layout()).unwrap();
        legacy.as_object_mut().unwrap().remove("fault_preferences");
        legacy.as_object_mut().unwrap().remove("follow_source");
        workspace.follow_source = false;
        let choices = serde_json::json!([{
            "project":"project-a","architecture":"arm","board":"board","simulator":"",
            "endpoint":"ap3","classes":["bus"]
        }]);
        workspace.fault_preferences = std::sync::Arc::new(serde_json::from_value(choices.clone()).unwrap());
        let bytes = serde_json::to_vec(&workspace.saved_layout()).unwrap();
        let mut restored = DebugWorkspace::new();
        restored.restore_layout(serde_json::from_slice(&bytes).unwrap()).unwrap();
        assert!(!restored.follow_source);
        assert_eq!(serde_json::to_value(restored.fault_preferences.as_ref()).unwrap(), choices);
        restored.restore_layout(serde_json::from_value(legacy).unwrap()).unwrap();
        assert!(restored.follow_source);
        assert_eq!(restored.fault_preferences.as_ref(), &bkpt_debug_runtime::FaultPreferences::default());
    }

    #[test]
    fn capture_preferences_restore_per_workspace_and_role_without_arming() {
        let mut workspace = DebugWorkspace::new();
        let mut probe = crate::trace_capture::default_capture();
        probe.mode = bkpt_debug_runtime::CaptureMode::Probe;
        probe.probe_interval_ms = 250;
        let mut on_chip = crate::trace_capture::default_capture();
        on_chip.mode = bkpt_debug_runtime::CaptureMode::OnChip;
        on_chip.itm_ports = 0x80000001;
        on_chip.exceptions = true;
        workspace.capture_preferences.0.insert("project-a".into(), [("control".into(), probe.clone()), ("radio".into(), on_chip.clone())].into());
        workspace.capture_preferences.0.insert("project-b".into(), [("control".into(), on_chip.clone())].into());
        let bytes = serde_json::to_vec(&workspace.saved_layout()).unwrap();
        let mut restored = DebugWorkspace::new();
        restored.restore_layout(serde_json::from_slice(&bytes).unwrap()).unwrap();
        assert_eq!(restored.capture_preferences.0["project-a"][&"control".into()], probe);
        assert_eq!(restored.capture_preferences.0["project-a"][&"radio".into()], on_chip);
        assert_eq!(restored.capture_preferences.0["project-b"][&"control".into()], on_chip);
        assert!(restored.live.snapshot.trace_channels.is_empty());
        assert!(restored.live.snapshot.live_watches.is_empty());
        let mut old = serde_json::to_value(workspace.saved_layout()).unwrap();
        old.as_object_mut().unwrap().remove("capture_settings");
        let mut restored_old = DebugWorkspace::new();
        restored_old.restore_layout(serde_json::from_value(old).unwrap()).unwrap();
        assert!(restored_old.capture_preferences.0.is_empty());
    }
    #[test]
    fn restore_comparison_after_discovery_reorders_roles() {
        let mut workspace = DebugWorkspace::new();
        workspace
            .presentations
            .ensure(PanelKind::Registers, &["app".into(), "radio".into()]);
        let v = workspace
            .presentations
            .views
            .get_mut(&PanelKind::Registers)
            .unwrap();
        v.mode = CorePresentation::Stacked;
        v.selected = Some("radio".into());
        v.weights = vec![0.7, 0.3];
        workspace
            .presentations
            .ensure(PanelKind::Source, &["app".into(), "radio".into()]);
        let source = workspace
            .presentations
            .views
            .get_mut(&PanelKind::Source)
            .unwrap();
        source.mode = CorePresentation::SideBySide;
        source.selected = Some("app".into());
        source.weights = vec![0.6, 0.4];
        workspace.history_view_preferences.follow_source = true;
        workspace.history_view_preferences.gray_grouped = true;
        workspace.code_mode = crate::CodeMode::Mixed;
        workspace.code_ratio = 0.72;
        let bytes = serde_json::to_vec(&workspace.saved_layout()).unwrap();
        let mut restored = DebugWorkspace::new();
        restored
            .restore_layout(serde_json::from_slice(&bytes).unwrap())
            .unwrap();
        assert!(restored.history_view_preferences.follow_source);
        assert!(restored.history_view_preferences.gray_grouped);
        assert_eq!(restored.code_mode, crate::CodeMode::Mixed);
        assert_eq!(restored.code_ratio, 0.72);
        restored.presentations.ensure(PanelKind::Registers, &[]);
        restored
            .presentations
            .ensure(PanelKind::Registers, &["radio".into(), "app".into()]);
        let v = &restored.presentations.views[&PanelKind::Registers];
        assert_eq!(v.mode, CorePresentation::Stacked);
        assert_eq!(v.selected, Some("radio".into()));
        assert_eq!(v.weights, vec![0.3, 0.7]);
        restored
            .presentations
            .ensure(PanelKind::Source, &["radio".into(), "app".into()]);
        let source = &restored.presentations.views[&PanelKind::Source];
        assert_eq!(source.mode, CorePresentation::SideBySide);
        assert_eq!(source.weights, vec![0.4, 0.6]);
        assert_eq!(source.selected, Some("app".into()));
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("1025"));
        assert!(!text.contains("stop_id"));
    }

    #[test]
    fn invalid_styling_does_not_replace_a_workspace() {
        let mut workspace = DebugWorkspace::new();
        let before = serde_json::to_value(workspace.saved_layout()).unwrap();
        for style in [ViewStyle { radius: -1., spacing: 3. }, ViewStyle { radius: 6., spacing: 13. }] {
            let mut saved = workspace.saved_layout();
            saved.style = style;
            assert!(workspace.restore_layout(saved).is_err());
            assert_eq!(serde_json::to_value(workspace.saved_layout()).unwrap(), before);
            let mut preset = workspace.layout_preset();
            preset.style = style;
            assert!(preset.validate().is_err());
        }
    }
}
