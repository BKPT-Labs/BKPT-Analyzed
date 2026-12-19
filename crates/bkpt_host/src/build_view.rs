// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use bkpt_build::{
    BuildProject, BuildUnit, Image, ImageBinding, ImageKey, LocalBindings, Processor, Provider,
    cmake_driver::{CmakeSettings, Operation},
    execution::OutputBuffer,
    service::{self, ProjectOutcome},
    settings::LocalResolution,
    storage::WorkspaceSettings,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
};
use project::trusted_worktrees::TrustedWorktrees;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use util::ResultExt;
use va_gpui_kit::theme::{Palette, current_palette, sp};

mod changes;
mod checklist;
mod debug;
mod flash;
mod hooks;
mod native;
mod native_controls;
#[cfg(test)]
mod native_setup;
mod output_paths;
mod quick_build;
mod readiness;
mod terminal;
pub(super) mod tools;
mod workflow;
use workflow::Stage;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    Directory(String),
    Tool(String),
    Cube(String, String),
}
struct Entry {
    field: Field,
    label: String,
    input: Entity<InputState>,
    directory: Option<bool>,
}

pub(crate) enum AfterBuild {
    Flash(bkpt_debug_runtime::flash::FlashProfile),
    Follow(
        Box<bkpt_debug_runtime::config::Setup>,
        bkpt_debug_model::config::ImageTarget,
    ),
}
pub(crate) struct PreparedDebug(
    pub bkpt_debug_runtime::launch::LaunchArtifacts,
    pub Option<AfterBuild>,
);
impl EventEmitter<PreparedDebug> for BuildView {}
pub(crate) struct BuildTerminal(pub Entity<::terminal::Terminal>);
impl EventEmitter<BuildTerminal> for BuildView {}
pub(crate) struct FlashActivity(pub Option<Arc<AtomicBool>>);
impl EventEmitter<FlashActivity> for BuildView {}
pub(crate) struct BuildOwner(pub PathBuf);
impl EventEmitter<BuildOwner> for BuildView {}

pub(crate) struct BuildView {
    validation: native::Validation,
    catalog: workflow::Catalog,
    last_build: Option<quick_build::Selection>,
    initial_setup: Option<bkpt_debug_runtime::config::Setup>,
    architectures: BTreeMap<String, String>,
    discovery: Option<Task<()>>,
    pub(super) build_terminal: Option<Entity<::terminal::Terminal>>,
    terminal_bytes: u64,
    active_build: Option<Arc<AtomicBool>>,
    programming: Option<flash::Programming>,
    debugger: WeakEntity<bkpt_debug_ui::DebugWorkspace>,
    review_after_build: Option<(u64, AfterBuild)>,
    latest_prepared: Option<bkpt_debug_runtime::launch::LaunchArtifacts>,
    project: Entity<project::Project>,
    root: Option<PathBuf>,
    loaded: Option<WorkspaceSettings>,
    draft: Option<BuildProject>,
    local: Option<LocalBindings>,
    configuration: String,
    entries: Vec<Entry>,
    busy: bool,
    message: Option<String>,
    error: Option<String>,
    needs_rebind: bool,
    rebind_approved: bool,
    conflicted: bool,
    reload_confirmed: bool,
    confirm_reset: bool,
    confirm_agent: bool,
    ide_tools: BTreeMap<String, String>,
    vendor_paths: Option<Entity<crate::new_project::VendorPaths>>,
    show_unit_tools: Option<bool>,
    tools_scroll: ScrollHandle,
    vendor_scroll: ScrollHandle,
    proposals: BTreeMap<String, Vec<PathBuf>>,
    fresh_folders: BTreeMap<(String, String), output_paths::FreshFolder>,
    generation: u64,
    cancel: Arc<AtomicBool>,
    output: Option<Arc<Mutex<OutputBuffer>>>,
    output_text: String,
    outcomes: Option<ProjectOutcome>,
    dirty: bool,
    outputs_stale: bool,
    changed_during_run: bool,
    source_changed: Arc<AtomicBool>,
    _inputs: Vec<Subscription>,
    _project: Subscription,
    _task: Option<Task<()>>,
    tool_reports: BTreeMap<String, tools::Report>,
    tool_revision: u64,
    generated_inputs: Vec<PathBuf>,
    operation_directories: Vec<PathBuf>,
    generated_check: Option<Task<()>>,
    generated_revision: u64,
    settings_changed: bool,
    deferred_debug_reload: bool,
    settings_check: Option<Task<()>>,
    settings_watch: Option<Task<()>>,
}

impl Drop for BuildView {
    fn drop(&mut self) {
        self.source_changed.store(true, Ordering::Release);
        if self.programming.is_none() {
            self.cancel.store(true, Ordering::Release);
        }
    }
}

impl BuildView {
    pub fn new(
        project: Entity<project::Project>,
        debugger: WeakEntity<bkpt_debug_ui::DebugWorkspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(debugger) = debugger.upgrade() {
            cx.observe(&debugger, |this, debugger, cx| {
                if this.deferred_debug_reload
                    && debugger.read(cx).setup_settled()
                    && debugger.read(cx).reload_blocker(cx).is_none()
                {
                    this.deferred_debug_reload = false;
                    this.settings_changed = true;
                    cx.notify();
                }
            })
            .detach();
        }
        let subscription = cx.subscribe(&project, |this, project, event, cx| {
            if let project::Event::WorktreeUpdatedEntries(worktree_id, changes) = event {
                let Some(root) = this.root.clone() else {
                    return;
                };
                let relevant = project.read(cx).visible_worktrees(cx).find(|tree| {
                    tree.read(cx).id() == *worktree_id
                        && normalized_path(tree.read(cx).abs_path().as_ref())
                            == normalized_path(&root)
                });
                let Some(tree) = relevant else {
                    return;
                };
                if this.draft.is_none() {
                    if changes.iter().any(|(path, _, _)| {
                        path.as_std_path().file_name().is_some_and(|name| {
                            name == "CMakeLists.txt"
                                || name == "CMakePresets.json"
                                || name == "CMakeUserPresets.json"
                        })
                    }) {
                        this.discover(cx);
                    }
                    return;
                }
                if changes.iter().any(|(path, _, _)| {
                    this.generated_inputs.iter().any(|generated| {
                        normalized_path(generated) == normalized_path(path.as_std_path())
                    })
                }) {
                    this.generated_revision += 1;
                    this.check_generated_outputs(cx);
                }
                let mut build_directories: Vec<_> = if this.busy || this.outcomes.is_some() {
                    this.operation_directories.clone()
                } else {
                    this.local
                        .iter()
                        .flat_map(|local| local.build_directories.values())
                        .flat_map(|units| units.values())
                        .map(PathBuf::from)
                        .collect()
                };
                let (inputs_changed, recipe_changed) = {
                    let snapshot = tree.read(cx);
                    let mut markers = BTreeMap::new();
                    for (path, _, _) in changes.iter() {
                        let directory = snapshot
                            .entry_for_path(path)
                            .is_some_and(|entry| entry.is_dir());
                        if let Some(output) =
                            changes::output_tree(path.as_std_path(), directory, |folder| {
                                *markers.entry(folder.to_owned()).or_insert_with(|| {
                                    ["CMakeCache.txt", "CMakeFiles", ".bkpt-build.json"]
                                        .iter()
                                        .any(|marker| {
                                            util::rel_path::RelPath::new(
                                                &folder.join(marker),
                                                util::paths::PathStyle::local(),
                                            )
                                            .ok()
                                            .is_some_and(|path| {
                                                snapshot.entry_for_path(&path).is_some()
                                            })
                                        })
                                })
                            })
                        {
                            let output = root.join(output);
                            if !build_directories.contains(&output) {
                                build_directories.push(output);
                            }
                        }
                    }
                    let mut inputs_changed = false;
                    let mut recipe_changed = false;
                    for (path, _, _) in changes.iter() {
                        let directory = snapshot
                            .entry_for_path(path)
                            .is_some_and(|entry| entry.is_dir());
                        match changes::classify(
                            &root,
                            path.as_std_path(),
                            directory,
                            &build_directories,
                            &this.generated_inputs,
                        ) {
                            changes::Change::Output => {}
                            changes::Change::Source => {
                                inputs_changed = true;
                                if path
                                    .as_std_path()
                                    .extension()
                                    .is_some_and(|ext| ext == "json")
                                {
                                    recipe_changed |= this
                                        .draft
                                        .iter()
                                        .flat_map(|project| &project.configurations)
                                        .filter(|config| config.id == this.configuration)
                                        .flat_map(|config| &config.units)
                                        .filter_map(|unit| unit.tool_source.as_ref())
                                        .any(|source| {
                                            bkpt_build::cubecli::is_dependency_file(
                                                path.as_std_path(),
                                                source,
                                            )
                                        });
                                }
                            }
                            changes::Change::Recipe => {
                                inputs_changed = true;
                                recipe_changed = true;
                            }
                        }
                    }
                    (inputs_changed, recipe_changed)
                };
                if inputs_changed {
                    if recipe_changed {
                        this.validation.recipe_epoch += 1;
                        this.outcomes = None;
                        this.discover(cx);
                    }
                    this.outputs_stale = true;
                    this.invalidate_firmware(cx);
                    this.source_changed.store(true, Ordering::Release);
                    if this.busy {
                        this.changed_during_run = true;
                    } else {
                        this.refresh_readiness(cx);
                    }
                    cx.notify();
                }
            }
        });
        Self {
            validation: Default::default(),
            catalog: Default::default(),
            last_build: None,
            initial_setup: None,
            architectures: Default::default(),
            discovery: None,
            build_terminal: None,
            terminal_bytes: 0,
            active_build: None,
            programming: None,
            debugger,
            latest_prepared: None,
            review_after_build: None,
            project,
            root: None,
            loaded: None,
            draft: None,
            local: None,
            configuration: String::new(),
            entries: Vec::new(),
            busy: false,
            message: None,
            error: None,
            needs_rebind: false,
            rebind_approved: false,
            conflicted: false,
            reload_confirmed: false,
            confirm_reset: false,
            confirm_agent: false,
            ide_tools: BTreeMap::new(),
            vendor_paths: None,
            show_unit_tools: None,
            tools_scroll: ScrollHandle::new(),
            vendor_scroll: ScrollHandle::new(),
            proposals: BTreeMap::new(),
            fresh_folders: BTreeMap::new(),
            generation: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            output: None,
            output_text: String::new(),
            outcomes: None,
            dirty: false,
            outputs_stale: false,
            changed_during_run: false,
            source_changed: Arc::new(AtomicBool::new(false)),
            _inputs: Vec::new(),
            _project: subscription,
            _task: None,
            tool_reports: BTreeMap::new(),
            tool_revision: 0,
            generated_inputs: Vec::new(),
            operation_directories: Vec::new(),
            generated_check: None,
            generated_revision: 0,
            settings_check: None,
            settings_watch: None,
            settings_changed: false,
            deferred_debug_reload: false,
        }
    }

    pub fn set_root(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(programming) = &mut self.programming {
            if self.root != root {
                programming.reload_after_exit = Some(root);
            } else if programming
                .reload_after_exit
                .as_ref()
                .is_some_and(|pending| *pending != root)
            {
                programming.reload_after_exit = None;
            }
            return;
        }
        if self.root == root {
            return;
        }
        self.settings_watch = None;
        if let Some(root) = root.as_ref().filter(|_| self.project.read(cx).is_local()) {
            let folder = root.join(".bkpt");
            let fs = self.project.read(cx).fs().clone();
            self.settings_watch = Some(cx.spawn(async move |this, cx| {
                use futures::StreamExt as _;
                let (mut events, _watcher) = fs.watch(&folder, Duration::from_millis(250)).await;
                while let Some(events) = events.next().await {
                    if events
                        .iter()
                        .any(|event| changes::settings_event(&folder, event))
                    {
                        if this
                            .update(cx, |this, cx| {
                                this.settings_changed = true;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }));
        }
        self.reload(root, window, cx);
    }

    fn reload(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(programming) = &mut self.programming {
            programming.reload_after_exit.get_or_insert(root);
            return;
        }
        let same_project = root.is_some() && self.root == root;
        self.review_after_build = None;
        self.latest_prepared = None;
        let previous_configuration = same_project.then(|| self.configuration.clone());
        self.discovery = None;
        self.catalog = Default::default();
        self.initial_setup = None;
        self.architectures.clear();
        self.validation = Default::default();
        self.configuration.clear();
        if self.busy {
            self.cancel.store(true, Ordering::Release);
            if let Some(terminal) = &self.build_terminal {
                terminal.update(cx, |terminal, cx| {
                    terminal.write_output(
                        b"\r\nBuild cancelled because the project view was reloaded.\r\n",
                        cx,
                    )
                });
            }
        }
        self.cancel.store(true, Ordering::Release);
        self.generation += 1;
        self.settings_check = None;
        self.settings_changed = false;
        if !same_project {
            self.last_build = quick_build::Selection::load(&root, cx);
            self.deferred_debug_reload = false;
        }
        self.root = root.clone();
        self.loaded = None;
        self.draft = None;
        self.local = None;
        self.entries.clear();
        self._inputs.clear();
        self.dirty = false;
        self.outputs_stale = false;
        self.source_changed.store(true, Ordering::Release);
        self.source_changed = Arc::new(AtomicBool::new(false));
        self.outcomes = None;
        self.generated_inputs.clear();
        self.operation_directories.clear();
        self.generated_check = None;
        self.tool_reports.clear();
        self.fresh_folders.clear();
        self.tool_revision += 1;
        self.output = None;
        self.output_text.clear();
        self.active_build = None;
        self.error = None;
        self.conflicted = false;
        self.reload_confirmed = false;
        self.confirm_agent = false;
        self.confirm_reset = false;
        self.show_unit_tools = None;
        self.tools_scroll = ScrollHandle::new();
        self.vendor_scroll = ScrollHandle::new();
        self.busy = root.is_some();
        self.message = root.as_ref().map(|_| "Reading project…".into());
        let generation = self.generation;
        let Some(root) = root else {
            cx.notify();
            return;
        };
        if !self.project.read(cx).is_local() {
            self.busy = false;
            self.error = Some("Native build execution currently requires a local project.".into());
            cx.notify();
            return;
        }
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let loaded = WorkspaceSettings::load(&root)?;
                    // CMake and Ninja are offered newest first, as the firmware tools rank them.
                    let cancelled = AtomicBool::new(false);
                    let mut proposals = ["cmake", "ninja", "compiler_c", "compiler_cxx", "cube"]
                        .into_iter()
                        .map(|id| {
                            let candidates = if matches!(id, "cmake" | "ninja") {
                                crate::firmware::ranked_candidates(id, &cancelled)
                            } else {
                                service::tool_candidates(id)
                            };
                            (id.to_owned(), candidates)
                        })
                        .collect::<BTreeMap<_, _>>();
                    proposals.insert("make".into(), bkpt_build::external::tool_candidates(false));
                    proposals.insert(
                        "cubeide".into(),
                        bkpt_build::external::tool_candidates(true),
                    );
                    let defaults = bkpt_debug_runtime::app_settings::AppSettings::load(
                        &super::preferences::path(),
                    )
                    .map(|settings| settings.build_tools);
                    let setup = bkpt_toolkit_client::configuration::workspace_snapshot(
                        loaded.root(),
                        &loaded.file,
                    );
                    // Resolve missing per-machine folders before constructing editable inputs.
                    // Never replace a field in response to a later discovery result.
                    let catalog = loaded.resolved.as_ref().ok().and_then(|resolved| {
                        let project = resolved.project.as_ref()?;
                        let local = resolved.local.valid();
                        project
                            .configurations
                            .iter()
                            .any(|config| {
                                let paths = local.and_then(|l| l.build_directories.get(&config.id));
                                config
                                    .units
                                    .iter()
                                    .any(|unit| paths.is_none_or(|p| !p.contains_key(&unit.id)))
                            })
                            .then(|| workflow::Catalog::load(&root))
                    });
                    Ok::<_, anyhow::Error>((loaded, proposals, defaults, setup, catalog))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                this.message = None;
                match result {
                    Ok((loaded, proposals, defaults, setup, catalog)) => {
                        match setup {
                            Ok(setup) => this.initial_setup = Some(setup),
                            Err(error) => this.error = Some(format!("Debug settings: {error:#}")),
                        }
                        this.ide_tools = defaults.unwrap_or_else(|error| {
                            this.error = Some(format!("Could not load IDE tool defaults. {error}"));
                            BTreeMap::new()
                        });
                        this.proposals = proposals.clone();
                        this.needs_rebind = loaded.resolved.as_ref().is_ok_and(|settings| {
                            !matches!(
                                settings.local,
                                LocalResolution::Absent | LocalResolution::Valid(_)
                            )
                        });
                        this.rebind_approved = false;
                        match &loaded.resolved {
                            Ok(resolved) => {
                                this.draft = resolved.project.clone();
                                this.local = resolved.local.valid().cloned();
                                if let Some(project) = &this.draft {
                                    this.configuration = project
                                        .configurations
                                        .iter()
                                        .find(|configuration| {
                                            this.local
                                                .as_ref()
                                                .and_then(|local| {
                                                    local.extra.get("activeConfiguration")
                                                })
                                                .and_then(serde_json::Value::as_str)
                                                == Some(&configuration.id)
                                        })
                                        .or_else(|| {
                                            project.configurations.iter().find(|configuration| {
                                                Some(&configuration.id)
                                                    == previous_configuration.as_ref()
                                            })
                                        })
                                        .or_else(|| project.configurations.first())
                                        .map(|configuration| configuration.id.clone())
                                        .unwrap_or_default();
                                    if this.local.is_none() {
                                        this.local = Some(new_local(project));
                                    }
                                    if let Some(local) = &mut this.local {
                                        if !this.ide_tools.contains_key("cmake")
                                            && let Some(paths) = proposals.get("cmake")
                                            && paths.len() == 1
                                        {
                                            local
                                                .tools
                                                .entry("cmake".into())
                                                .or_insert_with(|| paths[0].display().to_string());
                                        }
                                    }
                                }
                            }
                            Err(error) => this.error = Some(error.clone()),
                        }
                        this.loaded = Some(loaded);
                        if let Some(catalog) = catalog {
                            this.catalog = catalog;
                        } else {
                            this.discover(cx);
                        }
                        this.rebuild_entries(window, cx);
                        if this.draft.is_some() {
                            this.refresh_readiness(cx);
                            this.restore_build(cx);
                        }
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    pub(super) fn owner_available(&self, cx: &App) -> bool {
        self.owner_worktree(cx).is_some()
    }

    pub(super) fn owner_worktree(&self, cx: &App) -> Option<Entity<project::Worktree>> {
        let root = normalized_path(self.root.as_ref()?);
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .find(|tree| normalized_path(tree.read(cx).abs_path().as_ref()) == root)
    }

    fn invalidate_firmware(&mut self, cx: &mut Context<Self>) {
        self.latest_prepared = None;
        if let (Some(root), Some(debugger)) = (&self.root, self.debugger.upgrade()) {
            debugger.update(cx, |view, cx| view.invalidate_build(root, cx));
        }
    }

    fn active(&self) -> Option<&bkpt_build::Configuration> {
        self.draft
            .as_ref()?
            .configurations
            .iter()
            .find(|item| item.id == self.configuration)
    }

    fn build_blocker(&self) -> Option<&str> {
        if self.validation.checking.is_some() {
            return Some("Checking project settings…");
        }
        self.validation.invalid.as_deref().or_else(|| {
            self.validation
                .issues
                .iter()
                .find(|issue| issue.stage != Stage::Build)
                .map(|issue| issue.message.as_str())
        })
    }

    fn rebuild_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.entries.clear();
        self._inputs.clear();
        let (Some(project), Some(local)) = (&self.draft, &mut self.local) else {
            return;
        };
        tools::apply_defaults(project, local, &self.ide_tools);
        let Some(config) = project
            .configurations
            .iter()
            .find(|item| item.id == self.configuration)
        else {
            return;
        };
        let mut fields = Vec::new();
        let mut tool = |key: String, label: String| {
            let value = local.tools.get(&key).cloned().unwrap_or_default();
            fields.push((Field::Tool(key), label, value, false));
        };
        for (id, label) in [
            ("cmake", "CMake"),
            ("ninja", "Ninja"),
            ("cube", "STM32CubeCLI"),
            ("builder", "Original build tool"),
            ("compiler_c", "C compiler"),
            ("compiler_cxx", "C++ compiler"),
        ] {
            if !id.starts_with("compiler_") || local.tools.contains_key(id) {
                tool(id.into(), format!("All units · {label} default (optional)"));
            }
        }
        if config
            .units
            .iter()
            .any(|unit| matches!(unit.provider.id.as_str(), "native-cmake" | "cmake"))
        {
            for architecture in project
                .processors
                .iter()
                .map(|core| &core.architecture)
                .collect::<std::collections::BTreeSet<_>>()
            {
                for (id, label) in [
                    ("compiler_c", "C / assembly compiler"),
                    ("compiler_cxx", "C++ compiler"),
                ] {
                    tool(
                        format!("shared/{architecture}/{id}"),
                        format!("{architecture} · {label}"),
                    );
                }
            }
        }
        for unit in &config.units {
            let mut add = |id: &str| {
                tool(
                    format!("{}/{}/{id}", config.id, unit.id),
                    format!("{} · {id}", unit.label),
                )
            };
            if unit.provider.id == "external-build" {
                add("builder");
                for id in unit
                    .provider
                    .settings
                    .get("pathTools")
                    .and_then(|tools| tools.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|id| id.as_str())
                {
                    add(id);
                }
            } else {
                for role in ["cmake", "ninja", "compiler_c", "compiler_cxx"] {
                    add(role);
                }
                if unit.tool_source.is_some() {
                    add("cube");
                }
            }
            for name in unit
                .hooks
                .iter()
                .map(|hook| &hook.tool)
                .collect::<std::collections::BTreeSet<_>>()
            {
                add(&format!("hook/{name}"));
            }
        }
        let directories = self
            .catalog
            .output_directories(self.root.as_deref(), config, local);
        for unit in &config.units {
            let Some(path) = directories.get(&unit.id).cloned() else {
                continue;
            };
            fields.push((
                Field::Directory(unit.id.clone()),
                format!("{} · build folder on this machine", unit.label),
                path,
                true,
            ));
        }
        self.entries = fields
            .into_iter()
            .map(|(field, label, value, directory)| Entry {
                input: cx.new(|cx| InputState::new(window, cx).default_value(value)),
                field,
                label,
                directory: Some(directory),
            })
            .collect();
        self.tool_source_entries(window, cx);
        for entry in &self.entries {
            self._inputs.push(
                cx.subscribe(&entry.input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.tool_reports.clear();
                        this.tool_revision += 1;
                        this.mark_edited(cx);
                        let weak = cx.weak_entity();
                        cx.defer(move |cx| {
                            weak.update(cx, |this, cx| this.refresh_readiness(cx))
                                .log_err();
                        });
                    }
                }),
            );
        }
    }

    fn mark_edited(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.outputs_stale = true;
        self.reload_confirmed = false;
        self.confirm_agent = false;
        self.confirm_reset = false;
        self.message = None;
        self.error = None;
        self.invalidate_firmware(cx);
        cx.notify();
    }

    fn edited(&self, cx: &App) -> Result<(BuildProject, LocalBindings)> {
        let mut project = self
            .draft
            .clone()
            .context("Select a CMake project or open saved build settings")?;
        let mut local = self
            .local
            .clone()
            .context("Choose machine bindings first")?;
        for entry in &self.entries {
            let value = entry.input.read(cx).value().trim().to_owned();
            match &entry.field {
                Field::Tool(id) => {
                    if value.is_empty() {
                        local.tools.remove(id);
                    } else {
                        local.tools.insert(id.clone(), value);
                    }
                }
                Field::Directory(id) => {
                    local
                        .build_directories
                        .entry(self.configuration.clone())
                        .or_default()
                        .insert(id.clone(), value);
                }
                Field::Cube(unit_id, key) => {
                    let unit = project
                        .configurations
                        .iter_mut()
                        .find(|configuration| configuration.id == self.configuration)
                        .and_then(|configuration| {
                            configuration
                                .units
                                .iter_mut()
                                .find(|unit| &unit.id == unit_id)
                        })
                        .context("Build unit was removed")?;
                    tools::edit(unit, key, &value)?;
                }
            }
        }
        tools::apply_defaults(&project, &mut local, &self.ide_tools);
        Ok((project, local))
    }
    fn keep_edits(&mut self, cx: &App) -> bool {
        match self.edited(cx) {
            Ok((project, local)) => {
                self.draft = Some(project);
                self.local = Some(local);
                true
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                false
            }
        }
    }

    fn workspace_trusted(&self, cx: &mut Context<Self>) -> bool {
        let project = self.project.read(cx);
        let worktree = self.owner_worktree(cx);
        let store = project.worktree_store();
        let id = worktree.map(|tree| tree.read(cx).id());
        id.zip(TrustedWorktrees::try_get_global(cx))
            .is_some_and(|(id, trusted)| {
                trusted.update(cx, |trusted, cx| trusted.can_trust(&store, id, cx))
            })
    }

    fn trusted(&mut self, cx: &mut Context<Self>) -> bool {
        let trusted = self.workspace_trusted(cx);
        if !trusted {
            self.error = Some(
                "Trust this workspace before running configure, build or project scripts.".into(),
            );
        }
        trusted
    }

    fn save_and_run(&mut self, build: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        self.save_selected(build, Vec::new(), window, cx);
    }

    fn build_images(
        &mut self,
        selected: Option<ImageKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.build_blocker() {
            self.error = Some(reason.to_owned());
            cx.notify();
            return;
        }
        let images = selected.map(|image| vec![image]).unwrap_or_else(|| {
            self.draft
                .iter()
                .flat_map(|project| &project.configurations)
                .filter(|configuration| configuration.id == self.configuration)
                .flat_map(|configuration| {
                    configuration
                        .images
                        .iter()
                        .map(|binding| binding.image.clone())
                })
                .collect()
        });
        if images.is_empty() {
            self.error = Some(
                "No firmware target is selected. Check build tools first, then choose a firmware target if more than one is available.".into(),
            );
            self.message = None;
            cx.notify();
            return;
        }
        self.save_selected(Some(true), images, window, cx);
    }

    fn save_selected(
        &mut self,
        build: Option<bool>,
        selected: Vec<ImageKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || (build.is_some() && !self.trusted(cx)) {
            cx.notify();
            return;
        }
        if !self.owner_available(cx) {
            self.error = Some("The project folder was removed from the workspace. Add it back before saving or building.".into());
            cx.notify();
            return;
        }
        if self.conflicted {
            self.error = Some("The saved files changed or a save was incomplete. Review your draft, then reload before saving again.".into());
            cx.notify();
            return;
        }
        let result = self.edited(cx).and_then(|(project, local)| {
            project.validate()?;
            local.validate_for(&project)?;
            Ok((project, local))
        });
        let (project, mut local) = match result {
            Ok(values) => values,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        if self.active().is_some_and(|config| {
            !config.images.is_empty() && config.images.len() < project.images.len()
        }) && self
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.resolved.as_ref().ok())
            .is_some_and(|saved| {
                saved
                    .project
                    .as_ref()
                    .and_then(|p| {
                        p.configurations
                            .iter()
                            .find(|item| item.id == self.configuration)
                    })
                    .is_none_or(|item| item.images.is_empty())
            })
        {
            self.error = Some("Map each image before saving a new firmware set. For a partial set, define the active images in bkpt.json.".into());
            cx.notify();
            return;
        }
        if self.needs_rebind && !self.rebind_approved {
            self.error = Some(
                "Review the new paths and choose Replace local build binding before saving.".into(),
            );
            cx.notify();
            return;
        }
        let Some(loaded) = self.loaded.clone() else {
            self.error = Some("Reload project settings before saving.".into());
            cx.notify();
            return;
        };
        local.extra.insert(
            "activeConfiguration".into(),
            self.configuration.clone().into(),
        );
        // Publish complete firmware sets only. A targeted build must never
        // replace its siblings with stale outputs from an earlier build.
        let required: Vec<_> = project
            .configurations
            .iter()
            .filter(|item| item.id == self.configuration)
            .flat_map(|config| config.images.iter().map(|binding| binding.image.clone()))
            .collect();
        let publish = build == Some(true)
            && !required.is_empty()
            && required.iter().all(|key| selected.contains(key));
        let changed_recipe = !loaded.resolved.as_ref().is_ok_and(|current| {
            current.project.as_ref() == Some(&project) && current.local.valid() == Some(&local)
        });
        if build.is_some() || changed_recipe {
            self.invalidate_firmware(cx);
        }
        let configuration = self.configuration.clone();
        let reviewed = if self.needs_rebind {
            loaded
                .resolved
                .as_ref()
                .ok()
                .and_then(|settings| match &settings.local {
                    LocalResolution::NeedsReconciliation { raw, .. } => raw.clone(),
                    _ => None,
                })
        } else {
            None
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancelled = self.cancel.clone();
        let output = match OutputBuffer::new(1024 * 1024) {
            Ok(output) => Arc::new(Mutex::new(output)),
            Err(error) => {
                self.error = Some(error.to_string());
                self.loaded = Some(loaded);
                cx.notify();
                return;
            }
        };
        self.output = Some(output.clone());
        self.output_text.clear();
        self.active_build = build.map(|_| self.cancel.clone());
        if build.is_some() {
            self.begin_build_terminal(window, cx);
        }
        if build.is_some() || changed_recipe {
            self.source_changed.store(true, Ordering::Release);
            self.source_changed = Arc::new(AtomicBool::new(false));
        }
        if build.is_some() {
            self.validation.checked_tools = None;
            self.outcomes = None;
            self.outputs_stale = false;
        }
        self.changed_during_run = false;
        let planned_units: Vec<_> = if selected.is_empty() {
            project.plan(&configuration)
        } else {
            project.plan_images(&configuration, &selected)
        }
        .map(|plan| {
            plan.stages
                .into_iter()
                .flatten()
                .map(|unit| unit.id.clone())
                .collect()
        })
        .unwrap_or_default();
        self.generated_inputs = project
            .configurations
            .iter()
            .find(|item| item.id == configuration)
            .map(|configuration| {
                let mut configuration = configuration.clone();
                configuration
                    .units
                    .retain(|unit| planned_units.contains(&unit.id));
                bkpt_build::hooks::generated_project_files(&configuration)
            })
            .unwrap_or_default();
        self.generated_check = None;
        self.operation_directories = local
            .build_directories
            .values()
            .flat_map(|units| units.values().map(PathBuf::from))
            .collect();
        let source_changed = self.source_changed.clone();
        self.busy = true;
        self.generation += 1;
        self.error = None;
        self.message = Some(
            match build {
                Some(true) => "Building…",
                Some(false) => "Configuring…",
                None => "Saving…",
            }
            .into(),
        );
        let generation = self.generation;
        let defaults = self.ide_tools.clone();
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let spawned = std::thread::Builder::new()
                .name("bkpt-native-build".into())
                .spawn(move || {
                    let mut local = local;
                    let loaded = loaded.refresh_debug_changes().unwrap_or(loaded);
                    let previous = bkpt_toolkit_client::configuration::workspace_snapshot(loaded.root(), &loaded.file);
                    let (defaults, saved_settings) = match bkpt_debug_runtime::app_settings::AppSettings::load(&crate::preferences::path()) {
                        Ok(settings) => {
                            let displayed = local.clone();
                            tools::apply_defaults(&project, &mut local, &settings.build_tools);
                            let saved = if displayed.tools == local.tools {
                                service::save_settings(loaded, &project, &local, reviewed.as_ref())
                            } else {
                                service::SavedSettings {
                                    base: loaded,
                                    error: Some("IDE tool defaults changed. Review the updated paths in Tools and try again.".into()),
                                }
                            };
                            (settings.build_tools, saved)
                        }
                        Err(error) => (defaults, service::SavedSettings {
                            base: loaded, error: Some(error),
                        }),
                    };
                    let saved = saved_settings.error.is_none();
                    let mut prepared = None;
                    let outcome = (|| -> Result<Option<ProjectOutcome>> {
                        if let Some(error) = &saved_settings.error {
                            anyhow::bail!(error.clone());
                        }
                        if let Some(build) = build {
                            let runtime = tokio::runtime::Builder::new_multi_thread()
                                .worker_threads(2)
                                .enable_all()
                                .build()?;
                            let operation = Operation {
                                worker: std::env::current_exe()?,
                                cancelled,
                                source_changed,
                                output,
                                timeout: Duration::from_secs(900),
                            };
                            let outcome = runtime
                                .block_on(service::run_saved_project(
                                    &saved_settings.base,
                                    &configuration,
                                    &selected,
                                    build,
                                    &operation,
                                ))?;
                            if publish && outcome.failure.is_none() {
                                prepared = Some(bkpt_build::handoff::PreparedImages::from_outputs(
                                    &project, &outcome, &required, &operation.cancelled,
                                ).map_err(|error| format!("{error:#}")).and_then(|prepared| debug::artifacts(prepared, &project)));
                            }
                            return Ok(Some(outcome));
                        }
                        Ok(None)
                    })();
                    let firmware = saved.then(|| {
                        let base = &saved_settings.base;
                        let current = bkpt_toolkit_client::configuration::workspace_snapshot(base.root(), &base.file)?;
                        Ok::<_, anyhow::Error>((previous?, current))
                    });
                    let result = (outcome, saved_settings, project, local, saved, prepared, defaults, firmware);
                    if sender.send(result).is_err() {
                        log::debug!("Build view closed before completion");
                    }
                });
            if let Err(error) = spawned {
                this.update(cx, |this, cx| {
                    this.active_build = None;
                    this.busy = false;
                    this.conflicted = true;
                    this.error = Some(format!("Cannot start build service: {error}"));
                    cx.notify();
                })
                .log_err();
                return;
            }
            let Ok(result) = receiver.await else {
                this.update(cx, |this, cx| {
                    this.active_build = None;
                    this.busy = false;
                    this.conflicted = true;
                    this.error =
                        Some("Build service stopped unexpectedly; reload settings.".into());
                    cx.notify();
                })
                .log_err();
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.active_build = None;
                this.busy = false;
                this.refresh_output();
                this.stream_terminal(cx);
                let (outcome, loaded, project, local, saved, prepared, defaults, firmware) = result;
                this.ide_tools = defaults;
                this.draft = Some(project);
                this.local = Some(local);
                this.conflicted = false;
                if saved {
                    this.dirty = false;
                }
                this.loaded = Some(loaded.base);
                match outcome {
                    Ok(outcome) => {
                        this.needs_rebind = false;
                        this.rebind_approved = false;
                        this.error = outcome.as_ref().and_then(|outcome| outcome.failure.clone());
                        this.outputs_stale |= this.changed_during_run;
                        if build.is_some() && !this.changed_during_run { this.outcomes = outcome; }
                        this.message = Some(
                            if this.error.is_some() {
                                "Stopped. Completed units and output are available below."
                            } else if build == Some(false) {
                                tools::VERIFIED_MESSAGE
                            } else if build == Some(true) {
                                "Project built. Use Build firmware to prepare Debug and Flash."
                            } else {
                                "Project and machine settings saved."
                            }
                            .into(),
                        );
                        if build.is_some() {
                            if let (Some(project), Some(local), Some(outcome)) = (&mut this.draft, &this.local, &this.outcomes) {
                                if !this.changed_during_run && outcome.failure.is_none() {
                                    if readiness::assign_single_target(project, outcome) {
                                        this.dirty = true;
                                        this.message = Some("One executable found. Build firmware to save it and prepare Debug.".into());
                                    }
                                    if let Some(configuration) = project.configurations.iter().find(|item| item.id == outcome.configuration)
                                        && configuration.units.iter().all(|unit| outcome.units.contains_key(&unit.id)) {
                                        this.validation.checked_tools = Some(readiness::CheckedTools::new(configuration, local, this.validation.recipe_epoch));
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => {
                        this.message = None;
                        this.error = Some(format!("{error:#}"));
                    }
                }
                if let (Some(firmware), Some(debugger)) = (firmware, this.debugger.upgrade()) {
                    let sync = firmware.map_err(|error| error.to_string()).and_then(|(previous, current)|
                        debugger.update(cx, |view, cx| view.sync_project_firmware(&previous, &current, cx)));
                    if let Err(error) = sync { this.error.get_or_insert(error); }
                }
                if let Some(prepared) = prepared.filter(|_| this.error.is_none() && !this.changed_during_run) {
                    match prepared {
                        Ok(artifacts) => {
                            this.message = Some("Firmware ready for Debug. Explicit ELF selections stay in effect.".into());
                            this.latest_prepared = Some(artifacts.clone());
                            let profile = this.review_after_build.take().filter(|(ticket, _)| *ticket == generation).map(|(_, profile)| profile);
                            cx.emit(PreparedDebug(artifacts, profile));
                        }
                        Err(error) => this.error = Some(format!("Build handoff: {error}")),
                    }
                }
                this.rebuild_entries(window, cx);
                this.check_generated_outputs(cx);
                if build.is_some() { this.finish_build_terminal(cx); }
                this.refresh_readiness(cx);
                cx.notify();
            })
            .log_err();
        }));
        self.poll_terminal(generation, cx);
        cx.notify();
    }

    fn poll_terminal(&mut self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.generation != generation || !this.busy {
                            return false;
                        }
                        this.refresh_output();
                        this.stream_terminal(cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn refresh_output(&mut self) {
        if let Some(buffer) = &self.output
            && let Ok(buffer) = buffer.try_lock()
        {
            let mut bytes: Vec<_> = buffer
                .chunks()
                .iter()
                .rev()
                .flat_map(|chunk| chunk.bytes.iter().rev().copied())
                .take(64 * 1024)
                .collect();
            bytes.reverse();
            self.output_text = String::from_utf8_lossy(&bytes).into_owned();
            if buffer.dropped_bytes > 0 || bytes.len() == 64 * 1024 {
                self.output_text
                    .insert_str(0, "Earlier build output omitted from this bounded view.\n");
            }
        }
    }

    fn browse(
        &mut self,
        input: Entity<InputState>,
        directory: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !directory,
            directories: directory,
            multiple: false,
            prompt: Some(
                if directory {
                    "Choose build folder"
                } else {
                    "Choose executable"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.first()
            {
                this.update_in(cx, |this, window, cx| {
                    if !this.busy {
                        input.update(cx, |input, cx| {
                            input.set_value(path.display().to_string(), window, cx)
                        });
                    }
                })
                .log_err();
            }
        })
        .detach();
    }

    fn bind_image(
        &mut self,
        image: ImageKey,
        unit: String,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.keep_edits(cx) {
            return;
        }
        if !self.outcomes.as_ref().is_some_and(|outcome| {
            outcome.failure.is_none()
                && outcome.configuration == self.configuration
                && outcome
                    .units
                    .get(&unit)
                    .is_some_and(|report| report.image_targets().contains(&target.as_str()))
        }) {
            self.error = Some("Configure again to refresh the available targets.".into());
            cx.notify();
            return;
        }
        if let Some(project) = &mut self.draft
            && let Some(configuration) = project
                .configurations
                .iter_mut()
                .find(|configuration| configuration.id == self.configuration)
        {
            if configuration.images.iter().any(|binding| {
                binding.image != image && binding.unit == unit && binding.artifact == target
            }) {
                self.error = Some(
                    "This target is already assigned to another image in the configuration.".into(),
                );
                cx.notify();
                return;
            }
            if let Some(binding) = configuration
                .images
                .iter_mut()
                .find(|binding| binding.image == image)
            {
                binding.unit = unit;
                binding.artifact = target;
            } else {
                configuration.images.push(ImageBinding {
                    image,
                    unit,
                    artifact: target,
                    extra: Default::default(),
                });
            }
        }
        self.mark_edited(cx);
        self.rebuild_entries(window, cx);
        self.refresh_readiness(cx);
        cx.notify();
    }
}

impl BuildView {
    pub(super) fn check_settings_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_changed
            && self.settings_check.is_none()
            && !self.busy
            && let Some(loaded) = self.loaded.clone()
        {
            self.settings_changed = false;
            self.settings_check = Some(cx.spawn_in(window, async move |this, cx| {
                let (changed, disk, tools) = cx.background_spawn(async move {
                    let changed = loaded.verify_unchanged().is_err() && loaded.refresh_debug_changes().is_err();
                    let disk = bkpt_toolkit_client::configuration::load_workspace(loaded.root(), None).ok();
                    let tools = bkpt_debug_runtime::app_settings::AppSettings::load(&crate::preferences::path())
                        .map(|settings| settings.for_project(Some(loaded.root()))).ok();
                    (changed, disk, tools)
                }).await;
                this.update_in(cx, |this, window, cx| {
                    this.settings_check = None;
                    // A single bkpt.json owns both sections. Dropping just Debug
                    // must also retire the old commands in the open workspace.
                    if this.busy {
                        this.settings_changed = true;
                        return;
                    }
                    // A project can gain or rename debug cores before the first CMake selection.
                    if this.draft.is_none() && !changed {
                        this.initial_setup = disk.clone();
                        this.architectures.retain(|role, _| this.initial_setup.as_ref()
                            .is_some_and(|setup| setup.session.cores.iter().any(|core| core.role.0 == *role)));
                    }
                    if let Some(disk) = disk && let Some(debugger) = this.debugger.upgrade() {
                        let view = debugger.read(cx);
                        if let Some(base) = view.setup_save_base()
                            && normalized_path(&base.root) == normalized_path(&disk.root)
                            && (base.session != disk.session || base.local != disk.local
                                || tools.as_ref().is_some_and(|settings| view.project_tools_changed(settings, cx))) {
                            if view.setup_settled() && view.reload_blocker(cx).is_none() {
                                this.latest_prepared = None;
                                debugger.update(cx, |_, cx| cx.emit(bkpt_debug_ui::DebugEvent::ReloadSetup));
                            } else {
                                this.deferred_debug_reload = true;
                            }
                        }
                    }
                    if changed {
                        if this.dirty {
                            this.conflicted = true;
                            this.error = Some("Project settings changed on disk. Your unsaved setup is still open. Review it before reloading saved settings.".into());
                        } else { this.reload(this.root.clone(), window, cx); }
                    }
                    cx.notify();
                }).log_err();
            }));
        }
    }
}

fn new_local(project: &BuildProject) -> LocalBindings {
    LocalBindings {
        include_roots: Default::default(),
        schema_version: bkpt_build::LOCAL_SCHEMA_VERSION,
        project_id: project.id.clone(),
        tools: BTreeMap::new(),
        build_directories: BTreeMap::new(),
        extra: Default::default(),
    }
}

pub(super) fn same_setup_path(left: &Path, right: &Path) -> bool {
    left.is_absolute()
        && right.is_absolute()
        && (util::paths::SanitizedPath::new(left) == util::paths::SanitizedPath::new(right)
            // Windows folders ignore case: another spelling is the same folder.
            || (cfg!(windows) && normalized_path(left) == normalized_path(right)))
}

pub(super) fn normalized_path(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    let path = if let Some(unc) = path.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_owned()
    }
    .to_lowercase();
    path.trim_end_matches('/').to_owned()
}

fn path_is_within(path: &Path, parent: &Path) -> bool {
    let path = normalized_path(path);
    let parent = normalized_path(parent);
    path == parent
        || path
            .strip_prefix(&parent)
            .is_some_and(|tail| tail.starts_with('/'))
}
