// SPDX-License-Identifier: GPL-3.0-or-later
//! Application preferences shared by both native hosts, outside project bindings.
use crate::{
    DebugWorkspace,
    workspace::{ToolSection, button, checkbox},
};
use bkpt_debug_runtime::{app_settings::AppSettings, config::ToolkitLocation};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, WindowExt,
    input::{Input, InputState},
};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}};
use util::ResultExt;
use va_gpui_kit::theme::{current_palette, sp};

/// Visibility of the optional ViewAlyzer tools across Studio windows.
#[derive(Default)]
pub struct ViewAlyzerTools {
    enabled: bool,
    ide_override: Option<PathBuf>,
    installed: Option<PathBuf>,
    projects: BTreeMap<PathBuf, PathBuf>,
    checked: BTreeMap<PathBuf, bool>,
    saving: bool,
}
impl Global for ViewAlyzerTools {}
impl ViewAlyzerTools {
    pub fn configured(cx: &App) -> bool { Self::configured_for(None, cx) }

    pub fn configured_for(root: Option<&Path>, cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|tools| {
            tools.location(root.map(AppSettings::project_key).as_deref()).is_some_and(|(_, available)| available)
        })
    }

    fn selected(&self, root: Option<&Path>) -> Option<&PathBuf> {
        root.and_then(|root| self.projects.get(root)).or(self.ide_override.as_ref())
    }

    fn location(&self, root: Option<&Path>) -> Option<(&Path, bool)> {
        if let Some(path) = self.selected(root) {
            return self.checked.get(path).map(|available| (path.as_path(), *available));
        }
        self.installed.as_deref().map(|path| (path, true))
    }

    fn update_paths(&mut self, settings: &AppSettings, root: Option<&Path>) {
        self.ide_override = settings.viewalyzer_path.clone();
        if let Some(root) = root {
            self.projects.remove(root);
            if let Some(path) = settings.project_tools.get(root).and_then(|tools| tools.paths.get("viewalyzerPath")) {
                self.projects.insert(root.to_owned(), path.clone());
            }
        }
        self.checked.retain(|path, _| self.ide_override.as_ref() == Some(path) || self.projects.values().any(|p| p == path));
    }

    // Check and save already ran the version probe. Publish its result for
    // the scope that was saved, even if this window uses a different override.
    fn accept_saved_path(&mut self, settings: &AppSettings, root: Option<&Path>, project: bool) {
        self.update_paths(settings, root);
        let saved = if project {
            root.and_then(|root| self.projects.get(root))
        } else {
            self.ide_override.as_ref()
        };
        if let Some(path) = saved {
            self.checked.insert(path.clone(), true);
        }
    }

    pub fn enabled(cx: &App) -> bool { cx.try_global::<Self>().is_some_and(|v| v.enabled) }
}

#[derive(Default)]
struct ViewMenuPreferences {
    collapsed: std::collections::BTreeSet<String>,
    pending_save: Option<Task<()>>,
}
impl Global for ViewMenuPreferences {}

pub(crate) struct SettingsView {
    path: PathBuf,
    pub saved: AppSettings,
    root: Option<PathBuf>,
    project_fields: BTreeSet<String>,
    ide_paths: std::collections::BTreeMap<&'static str, Option<PathBuf>>,
    record_sessions: bool,
    record_full_stack_frames: bool,
    record_rtos_tasks: bool,
    record_instruction_trace: bool,
    show_overrides: bool,
    recording_folder: String,
    viewalyzer_version: Option<String>,
    input: Option<Entity<InputState>>,
    workspace: Option<WeakEntity<DebugWorkspace>>,
    tool_inputs: Vec<(&'static str, &'static str, bool, Entity<InputState>)>,
    saving: bool,
    error: Option<String>,
    pub pending: bool,
    /// Keep the last result visible while the next check is in flight.
    toolkit: Option<Result<ToolkitLocation, String>>,
    viewalyzer_check: Option<Task<()>>,
    awaiting_toolkit: bool,
    rechecking: bool,
    confirmation: Option<Task<()>>,
}
pub(crate) struct SettingsSaved;
impl EventEmitter<SettingsSaved> for SettingsView {}
/// Look for the Toolkit and tools again, without saving anything.
pub(crate) struct CheckTools;
impl EventEmitter<CheckTools> for SettingsView {}

impl SettingsView {
    #[cfg(test)]
    fn new(path: PathBuf) -> Self {
        let loaded = AppSettings::load(&path);
        Self::from_settings(path, loaded)
    }

    fn from_settings(path: PathBuf, loaded: Result<AppSettings, String>) -> Self {
        let (saved, error) = match loaded {
            Ok(saved) => (saved, None),
            Err(error) => (AppSettings::default(), Some(error)),
        };
        Self {
            path,
            root: None,
            project_fields: BTreeSet::new(),
            ide_paths: Self::defaults(&saved),
            record_sessions: saved.record_sessions,
            record_full_stack_frames: saved.record_full_stack_frames,
            record_rtos_tasks: saved.record_rtos_tasks,
            record_instruction_trace: saved.record_instruction_trace,
            show_overrides: saved.toolkit_path.is_some() || saved.tools.native_directory.is_some(),
            recording_folder: String::new(),
            viewalyzer_version: None,
            saved,
            input: None,
            workspace: None,
            tool_inputs: Vec::new(),
            saving: false,
            error,
            pending: false,
            toolkit: None,
            viewalyzer_check: None,
            awaiting_toolkit: false,
            rechecking: false,
            confirmation: None,
        }
    }

    // A slow optional installation must never hold up Start, Attach or Flash.
    // Replacing the task cancels a previous lookup for this view.
    fn check_viewalyzer(&mut self, cx: &mut Context<Self>) {
        let selected = cx.global::<ViewAlyzerTools>().selected(self.root.as_deref()).cloned();
        self.viewalyzer_check = Some(cx.spawn(async move |this, cx| {
            let (installed, checked) = cx.background_spawn(async move {
                let installed = bkpt_debug_runtime::viewalyzer::installed_cli();
                let checked = selected.map(|path| {
                    let available = bkpt_debug_runtime::viewalyzer::available(&path);
                    (path, available)
                });
                (installed, checked)
            }).await;
            this.update(cx, |this, cx| {
                let tools = cx.global_mut::<ViewAlyzerTools>();
                tools.installed = installed;
                if let Some((path, available)) = checked {
                    if tools.selected(this.root.as_deref()) == Some(&path) {
                        tools.checked.insert(path, available);
                    }
                }
                this.viewalyzer_check = None;
                this.finish_check(cx);
            }).log_err();
        }));
    }

    pub(crate) fn set_toolkit(&mut self, toolkit: Result<ToolkitLocation, String>, cx: &mut Context<Self>) {
        self.toolkit = Some(toolkit);
        self.awaiting_toolkit = false;
        self.finish_check(cx);
    }

    fn finish_check(&mut self, cx: &mut Context<Self>) {
        if self.rechecking && !self.awaiting_toolkit && self.viewalyzer_check.is_none() {
            self.rechecking = false;
            self.confirmation = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(3)).await;
                this.update(cx, |this, cx| {
                    this.confirmation = None;
                    cx.notify();
                }).log_err();
            }));
        }
        cx.notify();
    }
    fn defaults(saved: &AppSettings) -> std::collections::BTreeMap<&'static str, Option<PathBuf>> {
        [
            ("flashProgram", saved.flash_program.clone()),
            ("toolkitPath", saved.toolkit_path.clone()), ("viewalyzerPath", saved.viewalyzer_path.clone()),
            ("armGdb", saved.tools.arm_gdb.clone()), ("riscvGdb", saved.tools.riscv_gdb.clone()),
            ("jlinkDirectory", saved.tools.jlink_directory.clone()), ("nativeDirectory", saved.tools.native_directory.clone()),
        ].into()
    }

    fn project_field(&self, key: &str) -> bool {
        self.root.as_ref().and_then(|root| self.saved.project_tools.get(root))
            .is_some_and(|tools| tools.paths.contains_key(key))
    }

    // Returning to the displayed IDE default removes only this project's binding.
    // Another window may have changed the default since these inputs were opened.
    fn path_change(&self, key: &'static str, text: &str) -> (&'static str, bool, Option<PathBuf>) {
        let project = self.project_fields.contains(key);
        let value = (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()));
        if !project && self.project_field(key) && self.ide_paths.get(key) == Some(&value) {
            (key, true, None)
        } else {
            (key, project, value)
        }
    }

    fn scope(&self, key: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.project_fields.contains(key);
        div().flex().flex_wrap().items_center().gap(sp(4.))
            .children([false, true].map(|local| {
                let id = format!("scope-{key}-{}", if local { "project" } else { "ide" });
                button(SharedString::from(id), if local { "This project" } else { "IDE default" }, &current_palette(cx))
                    .when(project == local, |button| button.bg(current_palette(cx).accent_soft))
                    .when(local && self.root.is_none(), |button| button.opacity(0.4))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.saving || local && this.root.is_none() || local == this.project_fields.contains(key) { return; }
                        if local {
                            this.project_fields.insert(key.into());
                        } else {
                            this.project_fields.remove(key);
                            if this.project_field(key) {
                                let input = this.tool_inputs.iter().find(|(name, ..)| *name == key)
                                    .map(|(_, _, _, input)| input).or(this.input.as_ref());
                                if let Some(input) = input {
                                    let path = this.ide_paths.get(key).and_then(Option::as_ref).map(|path| path.display().to_string()).unwrap_or_default();
                                    input.update(cx, |input, cx| input.set_value(path, window, cx));
                                }
                            }
                        }
                        cx.notify();
                    }))
            }))
    }

    fn input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if self.tool_inputs.is_empty() {
            for (key, label, directory, value) in [
                ("viewalyzerPath", "ViewAlyzer executable", false, &self.saved.viewalyzer_path),
                (
                    "nativeDirectory",
                    "Toolkit tools folder",
                    true,
                    &self.saved.tools.native_directory,
                ),
                (
                    "armGdb",
                    "Arm GDB executable",
                    false,
                    &self.saved.tools.arm_gdb,
                ),
                (
                    "riscvGdb",
                    "RISC-V GDB executable",
                    false,
                    &self.saved.tools.riscv_gdb,
                ),
                (
                    "jlinkDirectory",
                    "SEGGER J-Link installation",
                    true,
                    &self.saved.tools.jlink_directory,
                ),
                ("flashProgram", "Programmer for new flash commands", false, &self.saved.flash_program),
            ] {
                let value = value
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(value)
                        .placeholder(match key {
                            "viewalyzerPath" => "Full path to ViewAlyzer",
                            "flashProgram" => "Optional executable or script interpreter",
                            _ => "Automatic discovery",
                        })
                });
                self.tool_inputs.push((key, label, directory, input));
            }
        }
        self.input
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(
                            self.saved
                                .toolkit_path
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default(),
                        )
                        .placeholder("Full path to bkpt or bkpt.exe")
                })
            })
            .clone()
    }
    fn set_record_sessions(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.record_sessions = enabled;
        self.record_full_stack_frames = self.saved.record_full_stack_frames;
        self.record_rtos_tasks = self.saved.record_rtos_tasks;
        self.record_instruction_trace = self.saved.record_instruction_trace;
        self.save(true, window, cx);
    }

    fn save(&mut self, recording_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.save_settings(recording_only, None, window, cx);
    }

    fn save_settings(&mut self, recording_only: bool, section: Option<ToolSection>, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let toolkit = self.input(window, cx);
        let mut changes = Vec::new();
        for (key, previous) in Self::defaults(&self.saved) {
            if key == "viewalyzerPath" { continue; }
            let owner = if matches!(key, "nativeDirectory" | "toolkitPath") { ToolSection::Bkpt } else { ToolSection::Debug };
            if section.is_some_and(|selected| selected != owner) { continue; }
            let input = self.tool_inputs.iter().find(|(name, ..)| *name == key)
                .map(|(_, _, _, input)| input).unwrap_or(&toolkit);
            let text = input.read(cx).value();
            let value = (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()));
            if value != previous || self.project_fields.contains(key) != self.project_field(key) {
                changes.push(self.path_change(key, &text));
            }
        }
        let versions = self.saved.project_tool_versions.clone();
        let changed_keys: Vec<_> = changes.iter().map(|(key, ..)| *key).collect();
        let has_override = changes.iter().any(|(key, ..)| matches!(*key, "nativeDirectory" | "toolkitPath"));
        let root = self.root.clone();
        let path = self.path.clone();
        let record_sessions = self.record_sessions;
        let record_full_stack_frames = self.record_full_stack_frames;
        let record_rtos_tasks = self.record_rtos_tasks;
        let record_instruction_trace = self.record_instruction_trace;
        self.saving = true;
        self.error = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if recording_only {
                        AppSettings::save_recording_options(
                            &path,
                            record_sessions,
                            record_full_stack_frames,
                            record_rtos_tasks,
                            record_instruction_trace,
                        )
                    } else {
                        AppSettings::save_reviewed_paths(&path, root.as_deref(), changes, Some(&versions))
                    }.map(|saved| saved.load_project_tools(root.as_deref()))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(saved) => {
                        let written = if recording_only { &[][..] } else { changed_keys.as_slice() };
                        this.refresh_paths(saved, written, window, cx);
                        cx.emit(SettingsSaved);
                    }
                    Err(error) => {
                        if !recording_only && has_override {
                            this.show_overrides = true;
                        }
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    // Other Studio windows can update IDE defaults. Refresh clean fields while
    // preserving unsaved paths and scope selections on the other Tools pages.
    fn refresh_paths(&mut self, saved: AppSettings, written: &[&str], window: &mut Window, cx: &mut Context<Self>) {
        let previous = Self::defaults(&self.saved);
        self.ide_paths = Self::defaults(&saved);
        let mut current = saved.apply_project_tools(self.root.as_deref());
        if self.error.is_none() { self.error = current.tool_notice.clone(); }
        let toolkit = self.input(window, cx);
        for (key, value) in Self::defaults(&current) {
            let input = self.tool_inputs.iter().find(|(name, ..)| *name == key)
                .map(|(_, _, _, input)| input).unwrap_or(&toolkit);
            let text = input.read(cx).value();
            let draft = (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()));
            if !written.contains(&key) && (previous.get(key) != Some(&draft)
                || self.project_fields.contains(key) != self.project_field(key)) {
                current.project_tool_versions.remove(key);
                if let Some(version) = self.saved.project_tool_versions.get(key) {
                    current.project_tool_versions.insert(key.into(), version.clone());
                }
                continue;
            }
            if self.root.as_ref().and_then(|root| current.project_tools.get(root))
                .is_some_and(|overrides| overrides.paths.contains_key(key)) {
                self.project_fields.insert(key.into());
            } else {
                self.project_fields.remove(key);
            }
            let path = value.map(|path| path.display().to_string()).unwrap_or_default();
            if text.as_str() != path {
                input.update(cx, |input, cx| input.set_value(path, window, cx));
            }
        }
        self.saved = current;
    }

    /// A save in flight, or tool paths or recording options typed but not saved.
    /// Reloading the project replaces this view, which would lose them.
    pub(crate) fn has_unsaved_edits(&self, cx: &App) -> bool {
        let text = |path: &Option<PathBuf>| path.as_ref().map(|path| path.display().to_string()).unwrap_or_default();
        let tool = |key: &str| match key {
            "flashProgram" => text(&self.saved.flash_program),
            "viewalyzerPath" => text(&self.saved.viewalyzer_path),
            "nativeDirectory" => text(&self.saved.tools.native_directory),
            "armGdb" => text(&self.saved.tools.arm_gdb),
            "riscvGdb" => text(&self.saved.tools.riscv_gdb),
            _ => text(&self.saved.tools.jlink_directory),
        };
        self.saving
            || ["flashProgram", "toolkitPath", "armGdb", "riscvGdb", "jlinkDirectory", "nativeDirectory", "viewalyzerPath"].iter()
                .any(|key| self.project_fields.contains(*key) != self.project_field(key))
            || self.record_sessions != self.saved.record_sessions
            || self.record_full_stack_frames != self.saved.record_full_stack_frames
            || self.record_rtos_tasks != self.saved.record_rtos_tasks
            || self.record_instruction_trace != self.saved.record_instruction_trace
            || self.input.as_ref().is_some_and(|input| input.read(cx).value().trim() != text(&self.saved.toolkit_path))
            || self.tool_inputs.iter().any(|(key, _, _, input)| input.read(cx).value().trim() != tool(key))
    }
    fn configure_viewalyzer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving { return; }
        let Some((_, _, _, input)) = self.tool_inputs.iter().find(|(key, ..)| *key == "viewalyzerPath") else { return };
        let value = input.read(cx).value().to_string();
        let path = self.path.clone();
        self.saving = true;
        self.error = None;
        self.viewalyzer_version = None;
        let root = self.root.clone();
        let versions = self.saved.project_tool_versions.clone();
        let (_, project, selected) = self.path_change("viewalyzerPath", &value);
        let value = if selected.is_some() { value } else { String::new() };
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move {
                AppSettings::configure_scoped_viewalyzer(&path, root.as_deref(), project, &value, Some(&versions)).await
                    .map(|(saved, version)| (saved.load_project_tools(root.as_deref()), version))
            }).await;
            this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok((settings, version)) => {
                        cx.default_global::<ViewAlyzerTools>().accept_saved_path(&settings, this.root.as_deref(), project);
                        this.refresh_paths(settings, &["viewalyzerPath"], window, cx);
                        this.viewalyzer_version = version;
                        this.check_viewalyzer(cx);
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            }).log_err();
        }).detach();
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input(window, cx);
        self.browse_input(input, false, window, cx);
    }
    fn browse_input(
        &mut self,
        input: Entity<InputState>,
        directory: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !directory,
            directories: directory,
            multiple: false,
            prompt: Some(
                if directory {
                    "Choose installation folder"
                } else {
                    "Choose executable"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.first() {
                    let _ = this.update_in(cx, |_, window, cx| {
                        input.update(cx, |input, cx| {
                            input.set_value(path.display().to_string(), window, cx)
                        })
                    });
                }
            }
        })
        .detach();
    }
    #[cfg(feature = "automation")]
    pub fn automate(
        &mut self,
        operation: &str,
        field: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> serde_json::Value {
        if matches!(operation, "save" | "input") && !self.saving {
            if matches!(
                field,
                "recordSessions" | "recordFullStackFrames" | "recordRtosTasks" | "recordInstructionTrace"
            ) {
                match field {
                    "recordSessions" => self.record_sessions = value == "true",
                    "recordFullStackFrames" => self.record_full_stack_frames = value == "true",
                    "recordRtosTasks" => self.record_rtos_tasks = value == "true",
                    _ => self.record_instruction_trace = value == "true",
                }
                if operation == "save" {
                    self.save(true, window, cx);
                }
                cx.notify();
                return serde_json::json!({"recordSessions":self.record_sessions,"saving":self.saving,"error":self.error});
            }
            let toolkit = self.input(window, cx);
            let input = self
                .tool_inputs
                .iter()
                .find(|(key, ..)| *key == field)
                .map(|(_, _, _, input)| input.clone())
                .unwrap_or(toolkit);
            input.update(cx, |input, cx| {
                input.set_value(value.to_owned(), window, cx)
            });
            if operation == "save" {
                if field == "viewalyzerPath" { self.configure_viewalyzer(window, cx); } else { self.save(false, window, cx); }
            }
        }
        serde_json::json!({"file": self.path, "toolkitPath": self.saved.toolkit_path, "viewalyzerPath": self.saved.viewalyzer_path, "viewalyzerVersion": self.viewalyzer_version, "tools": self.saved.tools,"recordSessions":self.saved.record_sessions,"recordFullStackFrames":self.saved.record_full_stack_frames,"recordRtosTasks":self.saved.record_rtos_tasks,"recordInstructionTrace":self.saved.record_instruction_trace,
            "inputValue": self.input.as_ref().map(|input| input.read(cx).value()),
            "saving": self.saving, "error": self.error, "pending": self.pending})
    }
}
impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.input(window, cx);
        let p = current_palette(cx);
        let bkpt = self.workspace.as_ref().and_then(|workspace| workspace.upgrade())
            .is_some_and(|workspace| workspace.read(cx).tool_section == ToolSection::Bkpt);
        let tool_fields = self
            .tool_inputs
            .iter()
            .filter(|(key, ..)| !matches!(*key, "nativeDirectory" | "viewalyzerPath"))
            .map(|(key, label, directory, input)| {
                let input = input.clone();
                let directory = *directory;
                div().flex().flex_col().gap(sp(4.)).child(div().flex().items_center().flex_wrap().gap(sp(8.))
                    .child(*label).child(self.scope(key, cx))).child(
                    div()
                        .flex()
                        .gap(sp(8.))
                        .child(div().flex_1().min_w_0().child(Input::new(&input).disabled(self.saving)))
                        .child(button(*key, "Browse…", &p).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.browse_input(input.clone(), directory, window, cx)
                            },
                        ))),
                )
            })
            .collect::<Vec<_>>();
        let viewalyzer = self.tool_inputs.iter().find(|(key, ..)| *key == "viewalyzerPath")
            .map(|(_, _, _, input)| input.clone());
        let native = self.tool_inputs.iter().find(|(key, ..)| *key == "nativeDirectory")
            .map(|(_, _, _, input)| input.clone());
        div().id("external-tools-settings").flex().flex_col().gap(sp(12.)).text_size(sp(12.)).text_color(p.text)
            .when(!bkpt, |body| body
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Debug & analysis"))
            .child(div().text_color(p.text_dim).child("Choose a scope for each path. This project overrides the IDE default. Clear a project path and save to inherit again. Studio discovers installed debug tools automatically when no path is set."))
            .children(tool_fields))
            .when(bkpt, |body| body
            .child(div().font_weight(FontWeight::SEMIBOLD).child("BKPT Tools"))
            .child(div().text_color(p.text_dim).child("Studio checks for Toolkit, probe helpers, debug servers and ViewAlyzer automatically."))
            .child({
                let status = div().id("toolkit-found").debug_selector(|| "toolkit-found".into()).min_w_0();
                match &self.toolkit {
                    Some(Ok(location)) => {
                        let full = location.path.display().to_string();
                        let label = if location.bundled {
                            "Toolkit found — Bundled with Analyzed".to_string()
                        } else {
                            format!("Toolkit found: {full}")
                        };
                        status.truncate().text_color(p.ok).child(label)
                            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(full.clone()).build(window, cx))
                    }
                    Some(Err(error)) => status.text_color(p.warn).child(error.clone()),
                    None => status.text_color(p.text_dim).child("Checking Toolkit…"),
                }
            })
            .child({
                let status = div().id("viewalyzer-status").debug_selector(|| "viewalyzer-status".into()).min_w_0();
                let location = cx.try_global::<ViewAlyzerTools>().and_then(|tools| tools.location(self.root.as_deref()));
                match location {
                    Some((path, available)) => {
                        let full = path.display().to_string();
                        let label = if available { "ViewAlyzer found" } else { "ViewAlyzer unavailable at selected path" };
                        status.text_color(if available { p.ok } else { p.warn })
                            .child(format!("{label}: {full}"))
                            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(full.clone()).build(window, cx))
                    }
                    None if self.viewalyzer_check.is_some() => status.text_color(p.text_dim).child("Checking ViewAlyzer…"),
                    None => status.text_color(p.text_dim).child("ViewAlyzer not found. Install it or choose an executable in Debug & analysis."),
                }
            })
            .child(div().flex().flex_wrap().items_center().gap(sp(8.))
                .child(button("toolkit-check", if self.rechecking { "Checking…" } else { "Check again" }, &p).on_click(cx.listener(|this, _, _, cx| {
                    if !this.saving && !this.rechecking {
                        this.confirmation = None;
                        this.rechecking = true;
                        this.awaiting_toolkit = true;
                        this.check_viewalyzer(cx);
                        cx.emit(CheckTools);
                        cx.notify();
                    }
                })))
                .when(self.confirmation.is_some(), |row| row.child(div().id("tools-checked")
                    .debug_selector(|| "tools-checked".into()).text_color(p.text_dim).child("Check complete"))))
            .child(button("toolkit-overrides", if self.show_overrides { "▾ Override Toolkit paths" } else { "▸ Override Toolkit paths" }, &p)
                .on_click(cx.listener(|this, _, _, cx| { this.show_overrides = !this.show_overrides; cx.notify(); })))
            .when(self.show_overrides, |body| body.child(
                div().id("toolkit-overrides-fields").debug_selector(|| "toolkit-overrides-fields".into()).flex().flex_col().gap(sp(8.))
                    .child(div().text_color(p.text_dim).child("Optional: run a different Toolkit build than the one bundled with Studio, such as one built from source. Project and environment overrides still apply."))
                    .child("Toolkit executable").child(self.scope("toolkitPath", cx))
                    .child(div().text_color(p.text_dim).child("The bkpt program to use instead of the bundled one."))
                    .child(div().flex().gap(sp(8.))
                        .child(div().id("toolkit-path-field").debug_selector(|| "toolkit-path-field".into()).flex_1().min_w_0().child(Input::new(&input).disabled(self.saving)))
                        .child(button("toolkit-browse", "Browse…", &p).on_click(cx.listener(|this, _, window, cx| this.browse(window, cx)))))
                    .when_some(native, |body, native| body.child("Toolkit tools folder").child(self.scope("nativeDirectory", cx))
                        .child(div().text_color(p.text_dim).child("Optional: the folder holding bkpt-gdbserver and bkpt-probe. Leave it blank to find them beside the Toolkit executable."))
                        .child(
                        div().flex().gap(sp(8.))
                            .child(div().flex_1().min_w_0().child(Input::new(&native).disabled(self.saving)))
                            .child(button("nativeDirectory", "Browse…", &p).on_click(cx.listener(move |this, _, window, cx| this.browse_input(native.clone(), true, window, cx))))))
                    .child(button("toolkit-clear", "Reset BKPT overrides", &p).on_click(cx.listener(|this, _, window, cx| {
                        if !this.saving {
                            this.input(window, cx).update(cx, |input, cx| input.set_value("", window, cx));
                            if let Some((_, _, _, input)) = this.tool_inputs.iter().find(|(key, ..)| *key == "nativeDirectory") {
                                input.update(cx, |input, cx| input.set_value("", window, cx));
                            }
                            cx.notify();
                        }
                    })))
            ))
            )
            .child(div().flex().flex_wrap().gap(sp(8.))
                .child(button(if bkpt { "toolkit-save" } else { "debug-tools-save" }, if self.saving { "Saving…" } else { "Save paths" }, &p)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let section = if bkpt { ToolSection::Bkpt } else { ToolSection::Debug };
                        this.save_settings(false, Some(section), window, cx)
                    })))
                .when(!bkpt, |row| row
                .child(button("external-tools-clear", "Reset debug paths", &p).on_click(cx.listener(|this, _, window, cx| {
                    if !this.saving {
                        for (key, _, _, input) in &this.tool_inputs {
                            if !matches!(*key, "nativeDirectory" | "viewalyzerPath") { input.update(cx, |input, cx| input.set_value("", window, cx)); }
                        }
                        cx.notify();
                    }
                }))))
            )
            .when(self.pending, |body| body.child(div().text_color(p.text_dim).child("Saved. Changes apply after the current session or recording finishes.")))
            .when(bkpt, |body| body.child(div().text_color(p.text_dim).child(
                if self.saved.toolkit_path.is_some() || self.saved.tools.native_directory.is_some() {
                    "A saved override is active. Open Override Toolkit paths to review or reset it."
                } else { "Studio checks project and environment overrides, the app bundle and PATH." })))
            .when_some(viewalyzer.filter(|_| !bkpt), |body, input| body
                .child(div().font_weight(FontWeight::SEMIBOLD).child("ViewAlyzer"))
                .child(div().text_color(p.text_dim).child(
                    if let Some(cli) = cx.try_global::<ViewAlyzerTools>()
                        .and_then(|tools| tools.installed.as_ref())
                        .filter(|_| self.saved.viewalyzer_path.is_none())
                    {
                        format!("Detected {}. Choose a different executable below to override it.", cli.display())
                    } else {
                        "Choose the ViewAlyzer app or CLI. Clear the path to use the default.".to_string()
                    }
                ))
                .child(self.scope("viewalyzerPath", cx))
                .child(div().flex().gap(sp(8.))
                    .child(div().id("viewalyzer-path-field").debug_selector(|| "viewalyzer-path-field".into()).flex_1().min_w_0().child(Input::new(&input).disabled(self.saving)))
                    .child(button("viewalyzer-browse", "Browse…", &p).on_click(cx.listener(move |this, _, window, cx| this.browse_input(input.clone(), false, window, cx))))
                    .child(button("viewalyzer-save", "Check and save", &p).on_click(cx.listener(|this, _, window, cx| this.configure_viewalyzer(window, cx)))))
                .when_some(self.viewalyzer_version.clone(), |body, version| body.child(div().text_color(p.ok).child(format!("ViewAlyzer {version}")))))
            .when_some(self.error.clone(), |d, error| d.child(div().text_color(p.err).child(error)))
            .into_any_element()
    }
}

impl DebugWorkspace {
    pub fn project_tools_changed(&self, settings: &AppSettings, cx: &App) -> bool {
        self.app_settings.as_ref().is_some_and(|view| {
            let saved = &view.read(cx).saved;
            saved.project_tool_versions != settings.project_tool_versions
                || saved.tool_notice != settings.tool_notice
        })
    }

    pub fn configure_app_settings(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let loaded = AppSettings::load(&path);
        self.configure_project_settings(path, None, loaded, cx);
    }

    pub fn configure_project_settings(&mut self, path: PathBuf, root: Option<PathBuf>, loaded: Result<AppSettings, String>, cx: &mut Context<Self>) {
        let root = root.as_deref().map(AppSettings::project_key);
        let mut view = SettingsView::from_settings(path.clone(), loaded);
        view.workspace = Some(cx.weak_entity());
        if !cx.has_global::<ViewAlyzerTools>() {
            cx.set_global(ViewAlyzerTools {
                enabled: view.saved.viewalyzer_enabled,
                ..Default::default()
            });
        }
        view.root = root.clone();
        cx.global_mut::<ViewAlyzerTools>().update_paths(&view.saved, root.as_deref());
        view.saved = view.saved.apply_project_tools(root.as_deref());
        if let Some(message) = &view.saved.tool_notice { view.error = Some(message.clone()); }
        if let Some(overrides) = root.as_ref().and_then(|root| view.saved.project_tools.get(root)) {
            view.project_fields.extend(overrides.paths.keys().cloned());
        }
        view.show_overrides |= view.saved.toolkit_path.is_some() || view.saved.tools.native_directory.is_some();
        let settings = cx.new(|cx| {
            view.check_viewalyzer(cx);
            view
        });
        if !cx.has_global::<ViewMenuPreferences>() {
            cx.set_global(ViewMenuPreferences {
                collapsed: settings.read(cx).saved.collapsed_view_sections.clone(),
                pending_save: None,
            });
            App::on_app_quit(cx, |cx| {
                let pending = cx.global_mut::<ViewMenuPreferences>().pending_save.take();
                async move {
                    if let Some(pending) = pending { pending.await; }
                }
            }).detach();
        }
        if self.app_settings.is_none() {
            cx.observe_global::<ViewAlyzerTools>(|_, cx| cx.notify()).detach();
        }
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        let simulators = settings.read(cx).saved.simulators.clone();
        let local_ids = root.as_ref().and_then(|root| settings.read(cx).saved.project_tools.get(root))
            .map(|overrides| overrides.simulators.iter().map(|item| item.id.clone()).collect()).unwrap_or_default();
        self.configure_simulators(path, simulators, root, local_ids, settings.read(cx).saved.project_tool_versions.clone(), cx);
        cx.subscribe(&settings, |this, _, _: &SettingsSaved, cx| {
            this.apply_app_settings(cx);
            if this.live.setup.is_none() {
                this.refresh_readiness(cx);
                cx.emit(crate::DebugEvent::ReloadSetup);
            }
            cx.notify();
        })
        .detach();
        cx.subscribe(&settings, |this, _, _: &CheckTools, cx| {
            this.refresh_readiness(cx);
            cx.notify();
        })
        .detach();
        self.app_settings = Some(settings);
        self.refresh_readiness(cx);
    }
    pub(crate) fn section_collapsed(section: &str, cx: &App) -> bool {
        cx.try_global::<ViewMenuPreferences>().is_some_and(|prefs| prefs.collapsed.contains(section))
    }

    pub(crate) fn toggle_view_section(&mut self, section: &'static str, cx: &mut Context<Self>) {
        let prefs = cx.default_global::<ViewMenuPreferences>();
        let collapsed = !prefs.collapsed.remove(section);
        if collapsed {
            prefs.collapsed.insert(section.to_owned());
        }
        let Some(settings) = &self.app_settings else { return };
        let path = settings.read(cx).path.clone();
        // A second click may arrive before the first write has finished.
        let previous = cx.global_mut::<ViewMenuPreferences>().pending_save.take();
        let save = cx.spawn(async move |this, cx| {
            if let Some(previous) = previous { previous.await; }
            let result = cx.background_spawn(async move {
                AppSettings::set_view_section_collapsed(&path, section, collapsed)
            }).await;
            if let Err(error) = result {
                let _ = this.update(cx, |workspace, cx| workspace.show_debug_error(error, cx));
            }
        });
        cx.global_mut::<ViewMenuPreferences>().pending_save = Some(save);
    }

    pub(crate) fn toggle_viewalyzer(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self.app_settings.as_ref() else { return };
        if cx.global::<ViewAlyzerTools>().saving { return; }
        let path = settings.read(cx).path.clone();
        let enabled = !ViewAlyzerTools::enabled(cx);
        let tools = cx.global_mut::<ViewAlyzerTools>();
        tools.saving = true;
        tools.enabled = enabled;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { AppSettings::set_viewalyzer_enabled(&path, enabled) }).await;
            cx.update_global::<ViewAlyzerTools, _>(|tools, _| {
                tools.saving = false;
                if result.is_err() { tools.enabled = !enabled; }
            });
            if let Err(error) = result {
                if let Err(closed) = this.update(cx, |view,cx| view.show_debug_error(error, cx)) {
                    log::warn!("Could not display ViewAlyzer preference error: {closed}");
                }
            }
        }).detach();
    }

    pub fn open_app_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.open_tool_section(ToolSection::Debug, cx);
    }
    /// Never replace the running Toolkit underneath a debug session or capture.
    pub(crate) fn apply_app_settings(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(settings) = self.app_settings.clone() else {
            return false;
        };
        let path = settings.read(cx).saved.toolkit_path.clone();
        let tools = settings.read(cx).saved.tools.clone();
        let simulators = settings.read(cx).saved.simulators.clone();
        let record_sessions = settings.read(cx).saved.record_sessions;
        let record_full_stack_frames = settings.read(cx).saved.record_full_stack_frames;
        let record_rtos_tasks = settings.read(cx).saved.record_rtos_tasks;
        let record_instruction_trace = settings.read(cx).saved.record_instruction_trace;
        let tools_changed = self.live.setup.as_ref().is_some_and(|s| {
            s.app_toolkit != path
                || s.app_tools != tools
                || s.app_simulators != simulators
        });
        let recording_changed = self.live.setup.as_ref().is_some_and(|s| {
            s.record_sessions != record_sessions
                || s.record_full_stack_frames != record_full_stack_frames
                || s.record_rtos_tasks != record_rtos_tasks
                || s.record_instruction_trace != record_instruction_trace
        });
        let changed = tools_changed || recording_changed;
        // A setup edit or save in flight must complete before a new setup is installed
        // underneath it; set_setup would clear both flags.
        let pending = changed
            && (self.live.snapshot.connection.is_some()
                || self.live.snapshot.busy.is_some()
                || self.live.saving
                || self.live.editing
                || self.live.flash_editor.is_some()
                || self.live.snapshot.history.protects_recordings());
        settings.update(cx, |s, cx| {
            if s.pending != pending {
                s.pending = pending;
                cx.notify();
            }
        });
        if changed && !pending {
            if tools_changed {
                self.set_setup(self.live.setup.clone(), cx);
                return true;
            }
            // Recording preferences are read by the next Open. Replacing the runtime
            // here would discard the last session's retained trace and sampling data.
            if let Some(setup) = self.live.setup.as_mut() {
                setup.record_sessions = record_sessions;
                setup.record_full_stack_frames = record_full_stack_frames;
                setup.record_rtos_tasks = record_rtos_tasks;
                setup.record_instruction_trace = record_instruction_trace;
            }
            cx.notify();
        }
        false
    }

    pub(crate) fn session_recording(&self, cx: &App) -> SessionRecording {
        let settings = self.app_settings.as_ref().map(|settings| settings.read(cx));
        let connected = self.live.snapshot.connection.is_some();
        SessionRecording {
            on: if connected {
                self.live.snapshot.recording_directory.is_some()
            } else {
                settings.is_some_and(|settings| settings.saved.record_sessions)
            },
            locked: connected || self.live.snapshot.busy.is_some() || self.live.session_saving
                || settings.is_none_or(|settings| settings.saving),
            configurable: settings.is_some(),
            error: settings.and_then(|settings| settings.error.clone()),
        }
    }

    pub(crate) fn toggle_session_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recording = self.session_recording(cx);
        if recording.locked { return; }
        if let Some(settings) = self.app_settings.clone() {
            settings.update(cx, |settings, cx| settings.set_record_sessions(!recording.on, window, cx));
        }
    }
}

/// Whether the next (or, once connected, the current) debug session is recorded.
pub(crate) struct SessionRecording {
    pub on: bool,
    /// A session is open or a save is in flight; the choice applies to the next connection.
    pub locked: bool,
    pub configurable: bool,
    pub error: Option<String>,
}

impl SettingsView {
    fn recording_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = current_palette(cx);
        div().flex().flex_col().gap(sp(12.)).text_size(sp(12.)).text_color(p.text)
            .child(checkbox("record-debug-sessions", "Record debug sessions", self.record_sessions, &p)
                .debug_selector(|| "record-debug-sessions".into()).disabled(self.saving)
                .on_click(cx.listener(|this, _, _, cx| { if !this.saving { this.record_sessions = !this.record_sessions; cx.notify(); } })))
            .child(div().text_color(p.text_dim).child("Each connection creates a new session folder. End the debug session, then open the Evidence view to replay it. Recording stays off until you enable it."))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Always saved while recording"))
            .child("Commands, results, stops, manual inspection, markers and active traces — including sampled RTOS activity, watch/register traces and ITM/SWO messages. Instruction history is optional below.")
            .child(checkbox("record-instruction-trace", "Instruction history (ETM / N-Trace)", self.record_instruction_trace, &p)
                .debug_selector(|| "record-instruction-trace".into()).disabled(self.saving || !self.record_sessions)
                .on_click(cx.listener(|this, _, _, cx| { if !this.saving && this.record_sessions { this.record_instruction_trace = !this.record_instruction_trace; cx.notify(); } })))
            .child(div().text_color(p.text_dim).child("Retain raw captures, the matching ELF and decoded history in the session. Enable instruction capture separately in Hardware Trace; its pause and breakpoint settings control when the target buffer is drained."))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Extra inspection at every pause"))
            .child(checkbox("record-full-stack-frames", "Full core stack frames", self.record_full_stack_frames, &p)
                .debug_selector(|| "record-full-stack-frames".into()).disabled(self.saving || !self.record_sessions)
                .on_click(cx.listener(|this, _, _, cx| { if !this.saving && this.record_sessions { this.record_full_stack_frames = !this.record_full_stack_frames; cx.notify(); } })))
            .child(div().text_color(p.text_dim).child("Capture locals, arguments and unwound registers for each returned frame (up to the debugger's 128-frame inspection limit)."))
            .child(checkbox("record-rtos-tasks", "RTOS task inspection", self.record_rtos_tasks, &p)
                .debug_selector(|| "record-rtos-tasks".into()).disabled(self.saving || !self.record_sessions)
                .on_click(cx.listener(|this, _, _, cx| { if !this.saving && this.record_sessions { this.record_rtos_tasks = !this.record_rtos_tasks; cx.notify(); } })))
            .child(div().text_color(p.text_dim).child("Read the task inventory, stack usage, saved task stacks, locals and registers. Uses the kernel inspection limits: 256 tasks, 128 frames. Adds debugger traffic and may take time; capture stops on resume. Unsupported or unavailable data stays unavailable."))
            .child(div().text_color(p.text_dim).child("To acquire RTOS activity, enable Activity in Call Stack's RTOS controls and pause once to discover the kernel. These are probe samples, not every scheduler switch. Other trace acquisition stays in its own view. Recording choices apply to the next connection."))
            .child(div().text_color(p.text_dim).child(format!("Save location: {}", self.recording_folder)))
            .child(div().text_color(p.text_dim).child("Preferences are saved for this app on this computer, across projects. Recordings have no default size ceiling; files remain until you delete them."))
            .child(crate::recordings::control("recording-options-save", if self.saving { "Saving…" } else { "Save recording options" }, &p)
                .debug_selector(|| "recording-options-save".into())
                .on_click(cx.listener(|this, _, window, cx| this.save(true, window, cx))))
            .child(crate::recordings::control("recording-options-done", "Done", &p)
                .debug_selector(|| "recording-options-done".into())
                .on_click(|_, window, cx| window.close_dialog(cx)))
            .when(self.pending, |d| d.child("Saved for the next connection. The current session keeps its recording options."))
            .when_some(self.error.clone(), |d, error| d.child(div().text_color(p.err).child(error)))
            .into_any_element()
    }
}
impl DebugWorkspace {
    pub(crate) fn open_recording_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.app_settings.clone() else {
            return;
        };
        let folder = self
            .live
            .setup
            .as_ref()
            .map(|setup| setup.root.join(".bkpt/sessions").display().to_string())
            .unwrap_or_else(|| "Open a project to choose its session folder".into());
        settings.update(cx, |settings, cx| {
            settings.recording_folder = folder;
            settings.record_sessions = settings.saved.record_sessions;
            settings.record_full_stack_frames = settings.saved.record_full_stack_frames;
            settings.record_rtos_tasks = settings.saved.record_rtos_tasks;
            settings.record_instruction_trace = settings.saved.record_instruction_trace;
            cx.notify();
        });
        let recording = cx.new(|cx| {
            cx.observe(&settings, |_, _, cx| cx.notify()).detach();
            RecordingSettingsView(settings)
        });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("Session recording")
                .w(sp(660.))
                .child(recording.clone())
        });
    }
}

struct RecordingSettingsView(Entity<SettingsView>);
impl Render for RecordingSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0.update(cx, |settings, cx| settings.recording_settings(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, DebugWorkspace, SettingsView, current_palette};
    use gpui::{AppContext, Context, Entity, IntoElement, Render, TestAppContext, Window};

    #[test]
    fn reverting_a_project_path_preserves_a_newer_default_from_another_window() {
        let path = std::env::temp_dir().join(format!("bkpt-revert-path-{}.json", std::process::id()));
        let project_dir = tempfile::tempdir().unwrap();
        let root = AppSettings::project_key(project_dir.path());
        let exe = std::env::current_exe().unwrap();
        AppSettings::save_scoped_paths(&path, Some(&root), vec![("armGdb", true, Some(exe.clone()))]).unwrap();
        let mut view = SettingsView::new(path.clone());
        view.root = Some(root.clone());
        view.saved = view.saved.for_project(Some(&root));
        AppSettings::save_scoped_paths(&path, None, vec![("armGdb", false, Some(exe.clone()))]).unwrap();
        let change = view.path_change("armGdb", "");
        let saved = AppSettings::save_scoped_paths(&path, Some(&root), vec![change]).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(saved.tools.arm_gdb, Some(exe));
        assert!(!saved.project_tools.get(&root).is_some_and(|tools| tools.paths.contains_key("armGdb")));
    }

    struct WorkflowView(Entity<DebugWorkspace>);
    impl Render for WorkflowView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |workspace, cx| workspace.target_workflow(&current_palette(cx), cx))
        }
    }

    #[gpui::test]
    fn check_again_reports_discovery_without_a_project_or_tab_switch(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let temp = tempfile::tempdir().unwrap();
        let settings = temp.path().join("settings.json");
        let path = temp.path().join(format!("test-tool{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&path, b"fixture").unwrap();
        let loaded = AppSettings {
            toolkit_path: Some(path.clone()),
            viewalyzer_path: Some(path.clone()),
            ..Default::default()
        };
        let workspace = cx.new(|cx| {
            let mut workspace = DebugWorkspace::new();
            workspace.configure_project_settings(settings, None, Ok(loaded), cx);
            workspace
        });
        let workflow = cx.new(|cx| {
            cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
            WorkflowView(workspace.clone())
        });
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(workflow, window, cx));
        workspace.update(cx, |workspace, cx| workspace.open_tool_section(super::ToolSection::Bkpt, cx));
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        visual.update(|_, cx| {
            let view = workspace.read(cx).app_settings.as_ref().unwrap().read(cx);
            let toolkit = view.toolkit.as_ref().unwrap().as_ref().unwrap();
            assert_eq!(toolkit.path, path.canonicalize().unwrap());
            assert!(!toolkit.bundled);
            let (checked, _) = cx.global::<super::ViewAlyzerTools>().location(None).unwrap();
            assert_eq!(checked, path);
            assert!(view.confirmation.is_none());
        });
        for present in [true, false, true] {
            if present {
                std::fs::write(&path, b"fixture").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                }
            } else {
                std::fs::remove_file(&path).unwrap();
            }
            let control = visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.debug_element_bounds("toolkit-check").unwrap()
            });
            visual.simulate_click(control.center(), Default::default());
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                let view = workspace.read(cx).app_settings.as_ref().unwrap().read(cx);
                assert_eq!(view.toolkit.as_ref().map(Result::is_ok), Some(present));
                assert_eq!(super::ViewAlyzerTools::configured(cx), present);
                assert_eq!(cx.global::<super::ViewAlyzerTools>().location(None), Some((path.as_path(), present)));
                assert!(window.debug_element_bounds("toolkit-found").is_some());
                assert!(window.debug_element_bounds("viewalyzer-status").is_some());
                assert!(window.debug_element_bounds("tools-checked").is_some());
            });
        }
        visual.executor().advance_clock(std::time::Duration::from_secs(4));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(window.debug_element_bounds("tools-checked").is_none());
            assert!(window.debug_element_bounds("toolkit-found").is_some());
        });
    }

    #[gpui::test]
    fn project_override_stays_authoritative_when_missing_and_other_windows_change_defaults(cx: &mut TestAppContext) {
        use super::ViewAlyzerTools;
        let temp = tempfile::tempdir().unwrap();
        let root = AppSettings::project_key(temp.path());
        let selected = root.join("selected");
        let installed = root.join("installed");
        let default = root.join("default");
        let mut settings = AppSettings::default();
        settings.project_tools.entry(root.clone()).or_default().paths.insert("viewalyzerPath".into(), selected.clone());
        cx.update(|cx| {
            let mut tools = ViewAlyzerTools { installed: Some(installed.clone()), ..Default::default() };
            tools.update_paths(&settings, Some(&root));
            assert_eq!(tools.location(Some(&root)), None);
            tools.checked.insert(selected.clone(), false);
            cx.set_global(tools);
            assert!(!ViewAlyzerTools::configured_for(Some(&root), cx));
            assert!(ViewAlyzerTools::configured(cx));
            let tools = cx.global_mut::<ViewAlyzerTools>();
            assert_eq!(tools.location(None), Some((installed.as_path(), true)));
            settings.viewalyzer_path = Some(default.clone());
            tools.accept_saved_path(&settings, Some(&root), false);
            let second = AppSettings::project_key(&temp.path().join("another project"));
            assert_eq!(tools.location(Some(&second)), Some((default.as_path(), true)));
            assert_eq!(tools.location(Some(&root)), Some((selected.as_path(), false)));
            tools.accept_saved_path(&settings, Some(&root), true);
            assert!(ViewAlyzerTools::configured_for(Some(&root), cx));
            assert!(ViewAlyzerTools::configured_for(Some(&second), cx));
        });
    }

    #[gpui::test]
    fn setup_can_settle_while_optional_viewalyzer_lookup_is_pending(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let setup = bkpt_debug_runtime::config::Setup::draft(temp.path().to_owned());
        let workspace = cx.new(|cx| {
            let mut workspace = DebugWorkspace::new();
            // Preload the setup without starting the separate debug-session thread.
            workspace.live.setup = Some(setup);
            workspace.configure_project_settings(temp.path().join("settings.json"), Some(temp.path().into()), Ok(AppSettings::default()), cx);
            workspace.app_settings.as_ref().unwrap().update(cx, |view, cx| {
                view.viewalyzer_check = Some(cx.spawn(async |_, _| std::future::pending().await));
            });
            workspace
        });
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            let settings = workspace.app_settings.as_ref().unwrap().read(cx);
            assert!(settings.viewalyzer_check.is_some());
            assert!(settings.toolkit.is_some());
            assert!(workspace.live.file_readiness.tools.is_some());
            assert!(!workspace.live.file_readiness.pending);
        });
    }

    #[gpui::test]
    fn external_tools_tab_works_without_a_project_and_hides_bkpt_overrides(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let path = std::env::temp_dir().join(format!("bkpt-external-tab-{}.json", std::process::id()));
        let workspace = cx.new(|cx| {
            let mut workspace = DebugWorkspace::new();
            workspace.configure_app_settings(path, cx);
            workspace
        });
        let workflow = cx.new(|cx| {
            cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
            WorkflowView(workspace.clone())
        });
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(workflow, window, cx));
        cx.update_window(window.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.open_app_settings(window, cx));
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(window.debug_element_bounds("external-tools-page").is_some());
            assert!(window.debug_element_bounds("toolkit-path-field").is_none());
            assert!(window.debug_element_bounds("viewalyzer-path-field").is_some());
            workspace.update(cx, |workspace, cx| workspace.open_tool_section(crate::workspace::ToolSection::Bkpt, cx));
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(window.debug_element_bounds("viewalyzer-path-field").is_none());
            assert!(window.debug_element_bounds("toolkit-path-field").is_none());
            let settings = workspace.read(cx).app_settings.clone().unwrap();
            settings.update(cx, |settings, cx| { settings.show_overrides = true; cx.notify(); });
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(window.debug_element_bounds("toolkit-path-field").is_some());
            workspace.update(cx, |workspace, cx| workspace.open_setup(cx));
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(window.debug_element_bounds("external-tools-page").is_none());
            assert!(workspace.read(cx).live.runtime.is_none());
        }).unwrap();
    }

    #[gpui::test]
    fn tool_pages_save_independently_and_pick_up_other_windows_clean_paths(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let path = std::env::temp_dir().join(format!("bkpt-tool-pages-{}.json", std::process::id()));
        let exe = std::env::current_exe().unwrap();
        let settings = cx.new(|_| SettingsView::new(path.clone()));
        let window = cx.add_window({
            let settings = settings.clone();
            move |window, cx| gpui_component::Root::new(settings, window, cx)
        });
        AppSettings::save_scoped_paths(&path, None, vec![("armGdb", false, Some(exe.clone()))]).unwrap();
        cx.update_window(window.into(), |_, window, cx| settings.update(cx, |settings, cx| {
            settings.input(window, cx).update(cx, |input, cx| input.set_value(exe.display().to_string(), window, cx));
            let (_, _, _, gdb) = settings.tool_inputs.iter().find(|(key, ..)| *key == "riscvGdb").unwrap();
            gdb.update(cx, |input, cx| input.set_value(exe.display().to_string(), window, cx));
            settings.save_settings(false, Some(super::ToolSection::Bkpt), window, cx);
        })).unwrap();
        cx.run_until_parked();
        let saved = AppSettings::load(&path).unwrap();
        assert_eq!(saved.toolkit_path, Some(exe.clone()));
        assert!(saved.tools.riscv_gdb.is_none());
        cx.update_window(window.into(), |_, window, cx| settings.update(cx, |settings, cx| {
            settings.input(window, cx).update(cx, |input, cx| input.set_value("", window, cx));
            settings.save_settings(false, Some(super::ToolSection::Debug), window, cx);
        })).unwrap();
        cx.run_until_parked();
        let saved = AppSettings::load(&path).unwrap();
        assert_eq!(saved.tools.arm_gdb, Some(exe.clone()));
        assert_eq!(saved.tools.riscv_gdb, Some(exe.clone()));
        assert_eq!(saved.toolkit_path, Some(exe));
        assert!(settings.read_with(cx, |settings, cx| settings.has_unsaved_edits(cx)));
        std::fs::remove_file(path).unwrap();
    }

    #[gpui::test]
    fn recording_save_preserves_paths_and_external_save_preserves_recording(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let root = std::env::temp_dir().join(format!("bkpt-external-save-{}", std::process::id()));
        let path = root.join("settings.json");
        let executable = std::env::current_exe().unwrap();
        AppSettings::save_paths(&path, executable.to_str().unwrap(), Default::default()).unwrap();
        let settings = cx.new(|_| SettingsView::new(path.clone()));
        assert!(settings.read_with(cx, |settings, _| settings.show_overrides), "An existing override must be discoverable");
        let window = cx.add_window({
            let settings = settings.clone();
            move |window, cx| gpui_component::Root::new(settings, window, cx)
        });
        cx.update_window(window.into(), |_, window, cx| settings.update(cx, |settings, cx| {
            settings.input(window, cx).update(cx, |input, cx| input.set_value("", window, cx));
            let (_, _, _, gdb) = settings.tool_inputs.iter().find(|(key, ..)| *key == "armGdb").unwrap();
            gdb.update(cx, |input, cx| input.set_value(executable.display().to_string(), window, cx));
            settings.record_sessions = true;
            settings.save(true, window, cx);
        })).unwrap();
        cx.run_until_parked();
        let saved = AppSettings::load(&path).unwrap();
        assert!(saved.record_sessions);
        assert_eq!(saved.toolkit_path, Some(executable.clone()), "Recording must not save a pending path reset");
        assert!(saved.tools.arm_gdb.is_none(), "Recording must not save an external tool draft");
        cx.update_window(window.into(), |_, window, cx| settings.update(cx, |settings, cx| settings.save(false, window, cx))).unwrap();
        cx.run_until_parked();
        let saved = AppSettings::load(&path).unwrap();
        assert!(saved.record_sessions);
        assert!(saved.toolkit_path.is_none());
        assert_eq!(saved.tools.arm_gdb, Some(executable));
        assert!(settings.read_with(cx, |settings, _| settings.error.is_none() && !settings.saving));
        cx.update_window(window.into(), |_, window, cx| settings.update(cx, |settings, cx| {
            settings.input(window, cx).update(cx, |input, cx| input.set_value(root.join("removed-toolkit").display().to_string(), window, cx));
            settings.show_overrides = false;
            settings.save(false, window, cx);
        })).unwrap();
        cx.run_until_parked();
        assert!(settings.read_with(cx, |settings, _| settings.show_overrides && settings.error.is_some()));
        assert!(AppSettings::load(&path).unwrap().toolkit_path.is_none(), "A failed override must not replace the saved settings");
        std::fs::remove_dir_all(root).unwrap();
    }
}
