// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use gpui_component::menu::{DropdownMenu, PopupMenuItem};

use db::kvp::KeyValueStore;
use gpui_component::IconName;
use project::TaskSourceKind;
use task::TaskTemplate;
use workspace::Workspace;

/// Remember the selection, never a command or a resolved task context.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Selection {
    Task { directory: String, label: String },
    Firmware,
    Project,
}

impl Selection {
    fn key(root: &Option<PathBuf>) -> String {
        format!("bkpt.last_build.{}", crate::project_state_key(root))
    }

    pub(super) fn load(root: &Option<PathBuf>, cx: &App) -> Option<Self> {
        root.as_ref()?;
        let stored = KeyValueStore::global(cx)
            .read_kvp(&Self::key(root))
            .log_err()??;
        serde_json::from_str(&stored).ok()
    }

    fn title(&self) -> &str {
        match self {
            Self::Task { label, .. } => label,
            Self::Firmware => "Build firmware",
            Self::Project => "Build project defaults",
        }
    }
}

struct ProjectTask {
    selection: Selection,
    source: TaskSourceKind,
    template: TaskTemplate,
}

fn unique_task<'a>(tasks: &'a [ProjectTask], selection: &Selection) -> Option<&'a ProjectTask> {
    let mut matches = tasks.iter().filter(|task| &task.selection == selection);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

#[derive(IntoElement, Clone)]
struct BuildToolbar {
    build: WeakEntity<BuildView>,
    workspace: WeakEntity<Workspace>,
}

impl RenderOnce for BuildToolbar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let selected = self
            .build
            .upgrade()
            .and_then(|view| view.read(cx).last_build.clone());
        let run =
            bkpt_debug_ui::transport_icon_button("transport-build-run", "icons/tool_hammer.svg")
                .debug_selector(|| "transport-build-run".into());
        let primary = if let Some(choice) = selected {
            let owner = self.clone();
            let tooltip = match &choice {
                Selection::Task { label, .. } => format!("Run task · {label}"),
                _ => choice.title().to_owned(),
            };
            run.tooltip(tooltip)
                .on_click(move |_, window, cx| {
                    owner
                        .build
                        .update(cx, |view, cx| {
                            if let Some(selection) = view.last_build.clone() {
                                view.run_selection(selection, &owner.workspace, window, cx);
                            }
                        })
                        .log_err();
                })
                .into_any_element()
        } else {
            self.clone().options(run.tooltip("Choose a build"))
        };
        let options = Button::new("transport-build")
            .ghost()
            .xsmall()
            .debug_selector(|| "transport-build".into())
            .icon(IconName::ChevronDown)
            .tooltip("Build options and project tasks");
        div()
            .flex()
            .items_center()
            .child(primary)
            .child(div().w(sp(1.)).h(sp(16.)).bg(current_palette(cx).border))
            .child(self.options(options))
    }
}

impl BuildToolbar {
    fn options(self, button: Button) -> AnyElement {
        button
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(view) = self.build.upgrade() else {
                    return menu;
                };
                let state = view.read(cx);
                let editable = !state.busy && state.loaded.is_some();
                let generation = state.generation;
                menu = menu.scrollable(true);
                let tasks = state.project_tasks(cx);
                let mut labels = BTreeMap::new();
                let mut occurrences = BTreeMap::new();
                for task in &tasks {
                    *labels.entry(&task.template.label).or_insert(0usize) += 1;
                    *occurrences
                        .entry((&task.source, &task.template.label))
                        .or_insert(0usize) += 1;
                }
                for (index, task) in tasks.iter().enumerate() {
                    let selection = task.selection.clone();
                    let duplicate = labels
                        .get(&task.template.label)
                        .is_some_and(|count| *count > 1);
                    let mut label = task.template.label.clone();
                    if (duplicate
                        || matches!(
                            label.as_str(),
                            "Build firmware"
                                | "Build project defaults"
                                | "Run task…"
                                | "Build settings…"
                                | "Set up with agent…"
                        ))
                        && let Selection::Task { directory, .. } = &selection
                    {
                        label.push_str(&format!(" ({directory})"));
                    }
                    let unique = occurrences.get(&(&task.source, &task.template.label)) == Some(&1);
                    if !unique {
                        label.push_str(" (duplicate label)");
                    }
                    let owner = self.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .debug_selector(move || format!("quick-build-task-{index}"))
                                .child(label.clone())
                        })
                        .checked(state.last_build.as_ref() == Some(&selection) && unique)
                        .disabled(!editable || !unique)
                        .on_click(move |_, window, cx| {
                            owner
                                .build
                                .update(cx, |view, cx| {
                                    if generation == view.generation {
                                        view.run_selection(
                                            selection.clone(),
                                            &owner.workspace,
                                            window,
                                            cx,
                                        );
                                    }
                                })
                                .log_err();
                        }),
                    );
                }
                let managed = state.active().is_some();
                if managed && !tasks.is_empty() {
                    menu = menu.separator();
                }
                let ready = editable && managed && state.build_blocker().is_none();
                let mapped = state
                    .active()
                    .is_some_and(|config| !config.images.is_empty());
                for (id, label, enabled, choice) in [
                    (
                        "build",
                        "Build firmware",
                        ready && mapped,
                        Some(Selection::Firmware),
                    ),
                    (
                        "project",
                        "Build project defaults",
                        ready,
                        Some(Selection::Project),
                    ),
                    ("task", "Run task…", editable, None),
                    (
                        "configure",
                        "Check build tools / Configure",
                        editable && managed,
                        None,
                    ),
                    (
                        "cancel",
                        "Cancel running command",
                        state.active_build.is_some(),
                        None,
                    ),
                    (
                        "output",
                        "Show build output",
                        state.build_terminal.is_some(),
                        None,
                    ),
                    ("settings", "Build settings…", editable, None),
                    (
                        "setup",
                        "Set up with agent…",
                        editable && state.project.read(cx).is_local(),
                        None,
                    ),
                ] {
                    if (!managed && matches!(id, "build" | "project" | "configure"))
                        || (!enabled && matches!(id, "cancel" | "output"))
                    {
                        continue;
                    }
                    if id == "settings" || (id == "task" && (!tasks.is_empty() || managed)) {
                        menu = menu.separator();
                    }
                    let owner = self.clone();
                    let cancel = state.active_build.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .debug_selector(move || format!("quick-build-{id}"))
                                .child(label)
                        })
                        .checked(choice.is_some() && choice == state.last_build)
                        .disabled(!enabled)
                        .on_click(move |_, window, cx| {
                            owner
                                .build
                                .update(cx, |view, cx| {
                                    if view.generation != generation {
                                        return;
                                    }
                                    if let Some(choice) = choice.clone() {
                                        view.run_selection(choice, &owner.workspace, window, cx);
                                        return;
                                    }
                                    match id {
                                        "task" => view.run_task(window, cx),
                                        "configure" => view.save_and_run(Some(false), window, cx),
                                        "cancel" => {
                                            if let Some(cancel) = &cancel {
                                                cancel.store(true, Ordering::Release);
                                            }
                                        }
                                        "output" => {
                                            if let Some(terminal) = &view.build_terminal {
                                                cx.emit(BuildTerminal(terminal.clone()));
                                            }
                                        }
                                        "settings" => {
                                            view.debugger
                                                .update(cx, |debugger, cx| {
                                                    debugger.show_build_workflow(cx)
                                                })
                                                .log_err();
                                            view.discover(cx)
                                        }
                                        _ => view.open_setup_agent(window, cx),
                                    }
                                })
                                .log_err();
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}

impl BuildView {
    pub(crate) fn toolbar(build: WeakEntity<Self>, workspace: WeakEntity<Workspace>) -> AnyElement {
        BuildToolbar { build, workspace }.into_any_element()
    }

    fn remember_build(&mut self, selection: Option<Selection>, cx: &mut Context<Self>) {
        if self.last_build == selection {
            return;
        }
        let key = Selection::key(&self.root);
        let store = KeyValueStore::global(cx);
        if let Ok(value) = serde_json::to_string(&selection) {
            cx.background_spawn(async move { store.write_kvp(key, value).await })
                .detach_and_log_err(cx);
        }
        self.last_build = selection;
        if let Some(debugger) = self.debugger.upgrade() {
            App::notify(cx, debugger.entity_id());
        }
        cx.notify();
    }

    fn project_tasks(&self, cx: &App) -> Vec<ProjectTask> {
        let Some(owner) = self.owner_worktree(cx) else {
            return Vec::new();
        };
        let store = self.project.read(cx).task_store().read(cx);
        let Some(inventory) = store.task_inventory() else {
            return Vec::new();
        };
        inventory
            .read(cx)
            .current_worktree_tasks(owner.read(cx).id())
            .filter_map(|(source, template)| {
                let TaskSourceKind::Worktree {
                    directory_in_worktree,
                    ..
                } = &source
                else {
                    return None;
                };
                if template.label.trim().is_empty()
                    || template.command.trim().is_empty()
                    || !template.hooks.is_empty()
                {
                    return None;
                }
                let selection = Selection::Task {
                    directory: directory_in_worktree.as_unix_str().to_string(),
                    label: template.label.clone(),
                };
                Some(ProjectTask {
                    selection,
                    source,
                    template,
                })
            })
            .collect()
    }

    fn run_selection(
        &mut self,
        selection: Selection,
        workspace: &WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.loaded.is_none() || !self.owner_available(cx) {
            return;
        }
        if !self.trusted(cx) {
            self.debugger
                .update(cx, |view, cx| view.show_build_workflow(cx))
                .log_err();
            cx.notify();
            return;
        }
        match selection {
            Selection::Firmware | Selection::Project => {
                if self.active().is_none()
                    || self.build_blocker().is_some()
                    || (selection == Selection::Firmware
                        && self.active().is_none_or(|config| config.images.is_empty()))
                {
                    self.debugger
                        .update(cx, |view, cx| view.show_build_workflow(cx))
                        .log_err();
                    return;
                }
                if selection == Selection::Firmware {
                    self.build_images(None, window, cx)
                } else {
                    self.save_and_run(Some(true), window, cx)
                }
                if self.busy {
                    self.remember_build(Some(selection), cx);
                }
            }
            Selection::Task { .. } => {
                let Some(workspace) = workspace.upgrade() else {
                    return;
                };
                let contexts =
                    workspace.update(cx, |ws, cx| tasks_ui::task_contexts(ws, window, cx));
                let generation = self.generation;
                cx.spawn_in(window, async move |this, cx| {
                    let contexts = contexts.await;
                    this.update_in(cx, |view, window, cx| {
                        if view.generation != generation
                            || view.busy
                            || !view.owner_available(cx)
                            || !view.trusted(cx)
                        {
                            return;
                        }
                        let tasks = view.project_tasks(cx);
                        let Some(task) = unique_task(&tasks, &selection) else {
                            if view.last_build.as_ref() == Some(&selection) {
                                view.remember_build(None, cx);
                            }
                            view.error = Some(format!("Task ‘{}’ is unavailable. Check tasks.json or choose another build from the arrow menu.", selection.title()));
                            view.debugger.update(cx, |debugger,cx|debugger.show_build_workflow(cx)).log_err();
                            cx.notify();
                            return;
                        };
                        let Some(context) = contexts.context_for_task(&task.source, &task.template) else {
                            view.run_task(window, cx);
                            return;
                        };
                        if !workspace.read(cx).can_schedule_tasks(cx) { return; }
                        workspace.update(cx, |ws,cx| ws.schedule_task(task.source.clone(), &task.template, context, false, window, cx));
                        view.remember_build(Some(selection), cx);
                    })
                    .log_err();
                })
                .detach();
            }
        }
    }

    /// The newest Build for debug output, which a follow_build hands over.
    pub(crate) fn latest_prepared(&self) -> Option<&bkpt_debug_runtime::launch::LaunchArtifacts> {
        self.latest_prepared.as_ref()
    }

    /// Stops the build or flash command that is running now, if any.
    pub(crate) fn running_cancel(&self) -> Option<Arc<AtomicBool>> {
        self.busy.then(|| self.cancel.clone())
    }

    pub(crate) fn ensure_agent_owner(&mut self, root: &Path, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            self.project.read(cx).is_local()
                && self.trusted(cx)
                && self.owner_available(cx)
                && self
                    .root
                    .as_deref()
                    .is_some_and(|owner| same_setup_path(owner, root)),
            "Open the selected, trusted local project folder in Setup"
        );
        Ok(())
    }

    /// Hands the still-current Build for debug output to the debugger again, on
    /// the same terms Follow build reuses it. False when there is none.
    pub(crate) fn reoffer_prepared(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(ready) = self.latest_prepared.clone().filter(|offer| {
            !self.busy
                && !self.outputs_stale
                && !self.dirty
                && offer.source().configuration_id() == Some(self.configuration.as_str())
        }) else {
            return false;
        };
        cx.emit(PreparedDebug(ready, None));
        true
    }

    /// The Firmware section's Follow build for the agent: the same build for
    /// debug and follow as the button, finished once Studio is idle again.
    pub(crate) fn agent_follow_build(
        &mut self,
        setup: bkpt_debug_runtime::config::Setup,
        target: bkpt_debug_model::config::ImageTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<()>>> {
        let root = setup.root.clone();
        self.ensure_agent_owner(&root, cx)?;
        ensure!(
            !self.conflicted && !self.dirty,
            "Review and save or discard the current Setup draft before following the build"
        );
        self.prepare_images(
            &root,
            AfterBuild::Follow(Box::new(setup), target),
            window,
            cx,
        )?;
        let generation = self.generation;
        Ok(cx.spawn(async move |this, cx| {
            loop {
                let finished = this.read_with(cx, |view, _| -> Result<bool> {
                    ensure!(
                        view.generation == generation,
                        "The selected Studio operation changed"
                    );
                    if view.busy || view.validation.checking.is_some() {
                        return Ok(false);
                    }
                    ensure!(
                        view.error.is_none(),
                        "{}",
                        view.error.as_deref().unwrap_or_default()
                    );
                    Ok(true)
                })??;
                if finished {
                    return Ok(());
                }
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
        }))
    }

    pub(crate) fn agent_operation(
        &mut self,
        root: &Path,
        configuration: &str,
        directories: &BTreeMap<String, String>,
        build: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(Task<Result<String>>, Option<Arc<AtomicBool>>)> {
        self.ensure_agent_owner(root, cx)?;
        if build.is_none() {
            let cancel = Arc::new(AtomicBool::new(false));
            return Ok((
                self.verified_agent_report(cancel.clone(), cx)?,
                Some(cancel),
            ));
        }
        ensure!(
            self.configuration == configuration,
            "Studio has selected configuration '{}', expected '{configuration}'. Wait for saved settings to load or select the requested configuration.",
            self.configuration
        );
        let bindings = self
            .local
            .as_ref()
            .and_then(|local| local.build_directories.get(configuration))
            .context("Studio has not loaded output directory bindings for this configuration")?;
        ensure!(
            !self.busy && self.loaded.is_some() && self.draft.is_some(),
            "Wait for Studio to finish loading or building"
        );
        ensure!(
            !self.conflicted
                && (!self.dirty
                    || (build == Some(true) && self.only_discovered_target_changed(cx))),
            "Review and save or discard the current Setup draft before running the agent build"
        );
        let units = &self
            .draft
            .as_ref()
            .and_then(|p| p.configurations.iter().find(|c| c.id == configuration))
            .context("Configuration no longer exists")?
            .units;
        ensure!(
            !units.is_empty()
                && units.iter().all(|unit| directories.contains_key(&unit.id))
                && bindings.len() == directories.len()
                && bindings.iter().all(|(unit, path)| directories
                    .get(unit)
                    .is_some_and(|expected| same_setup_path(Path::new(path), Path::new(expected)))),
            "Requested output directories differ from the saved Setup bindings; review them before running"
        );
        if build == Some(true) {
            self.build_images(None, window, cx);
        } else {
            self.save_and_run(Some(false), window, cx);
        }
        ensure!(
            self.busy,
            "{}",
            self.error
                .as_deref()
                .unwrap_or("Studio could not start the requested operation")
        );
        let generation = self.generation;
        let cancel = self.cancel.clone();
        let verify_cancel = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if let Some(result) =
                    this.read_with(cx, |view, cx| -> Result<Option<Task<Result<String>>>> {
                        ensure!(
                            view.generation == generation,
                            "The selected Studio operation changed"
                        );
                        if view.busy || view.validation.checking.is_some() {
                            return Ok(None);
                        }
                        ensure!(
                            view.error.is_none() && !view.outputs_stale && !view.conflicted,
                            "{}",
                            view.error
                                .as_deref()
                                .unwrap_or("Settings or sources changed during the operation")
                        );
                        ensure!(
                            view.outcomes.is_some(),
                            "Studio did not produce a build result"
                        );
                        view.verified_agent_report(verify_cancel.clone(), cx)
                            .map(Some)
                    })??
                {
                    return result.await;
                }
            }
        });
        Ok((task, Some(cancel)))
    }

    fn only_discovered_target_changed(&self, cx: &App) -> bool {
        let Some(saved) = self
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.resolved.as_ref().ok())
        else {
            return false;
        };
        let (Some(mut expected), Some(outcome)) = (saved.project.clone(), self.outcomes.as_ref())
        else {
            return false;
        };
        readiness::assign_single_target(&mut expected, outcome)
            && self.edited(cx).is_ok_and(|(project, local)| {
                project == expected && saved.local.valid() == Some(&local)
            })
    }

    fn verified_agent_report(
        &self,
        cancel: Arc<AtomicBool>,
        cx: &App,
    ) -> Result<Task<Result<String>>> {
        let current = self.outcomes.as_ref().filter(|outcome| {
            !self.outputs_stale
                && outcome.failure.is_none()
                && outcome.configuration == self.configuration
        });
        let artifacts: BTreeMap<_, _> = current
            .into_iter()
            .flat_map(|outcome| outcome.units.iter())
            .map(|(unit, result)| (unit, &result.artifacts))
            .collect();
        let report = serde_json::to_string(&serde_json::json!({
            "settingsFile": ".bkpt/bkpt.json",
            "hasBuildProject": self.draft.is_some(),
            "next": self.draft.is_none().then_some("Check tasks, CMake presets and documented SDK commands. Use an existing command or a managed CMake build. Ignore placeholder ELF paths."),
            "cmakeChoices": self.catalog.agent_choices(self.root.as_deref()),
            "cmakeProblems": self.catalog.problems.iter().take(3).collect::<Vec<_>>(),
            "targets": current
                .map(|outcome| outcome.units.iter().map(|(id, result)| (id, result.image_targets())).collect::<BTreeMap<_, _>>()),
            "ideToolDefaults": self.ide_tools,
            "projectTools": self.local.as_ref().map(|local| &local.tools),
            "configuration": self.configuration, "busy": self.busy, "checking": self.validation.checking.is_some() || self.discovery.is_some(),
            "dirty": self.dirty, "stale": self.outputs_stale, "error": self.error,
            "outputDirectories": self.local.as_ref().and_then(|local| local.build_directories.get(&self.configuration)),
            "requirements": self.validation.requirements, "artifacts": artifacts,
            "preparedForDebug": self.latest_prepared.as_ref().filter(|_| !self.outputs_stale).map(|prepared| prepared.source().images().iter()
                .map(|image| serde_json::json!({"coreRole": image.target.core_role.0, "imageId": image.target.image_id.0, "path": image.source_path}))
                .collect::<Vec<_>>()),
        }))?;
        let receipts: Vec<_> = artifacts
            .values()
            .flat_map(|unit| unit.values().cloned())
            .collect();
        Ok(cx.background_spawn(async move {
            if !receipts.is_empty() {
                bkpt_build::receipt::verify_hashes(
                    &receipts.iter().collect::<Vec<_>>(),
                    &cancel,
                    bkpt_build::handoff::SET_LIMIT,
                )?;
            }
            Ok(report)
        }))
    }

    fn setup_available(&mut self, cx: &mut Context<Self>) -> bool {
        let reason = if self.busy || self.programming.is_some() {
            Some("Wait for the current operation to finish.".to_owned())
        } else if !self.project.read(cx).is_local() || !self.owner_available(cx) {
            Some("Open a local project folder first.".to_owned())
        } else {
            self.debugger.upgrade().and_then(|debugger| {
                let view = debugger.read(cx);
                view.reload_blocker(cx)
                    .map(|reason| format!("Finish this first: {reason}."))
                    .or_else(|| {
                        (!view.setup_settled()).then(|| "Wait for Setup checks to finish.".into())
                    })
            })
        };
        if let Some(reason) = reason {
            self.error = Some(reason);
            cx.notify();
            return false;
        }
        self.trusted(cx)
    }

    pub(crate) fn request_reset(&mut self, cx: &mut Context<Self>) {
        self.confirm_agent = false;
        if !self.setup_available(cx) {
            return;
        }
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        let generation = self.generation;
        self.busy = true;
        self.confirm_reset = false;
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { loaded.refresh_debug_changes() })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(snapshot) => {
                        this.loaded = Some(snapshot);
                        this.confirm_reset = true;
                    }
                    Err(error) => this.error = Some(format!("Reload before resetting. {error:#}")),
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    pub(super) fn setup_confirmation(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.confirm_reset && !self.confirm_agent {
            return None;
        }
        let reset = self.confirm_reset;
        let folder = self.root.as_deref()?.display();
        let message = if reset {
            format!(
                "Start over in {folder}? This clears saved build and debug settings, project tool overrides and unsaved build edits. This cannot be undone. Sources, build outputs and IDE defaults stay in place."
            )
        } else {
            format!(
                "The agent works from saved files in {folder}. Discard unsaved build edits and continue? Cancel to keep editing or save first."
            )
        };
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(sp(6.))
                .p(sp(10.))
                .bg(current_palette(cx).surface)
                .child(message)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(sp(8.))
                        .child(
                            Button::new("cancel-setup-change")
                                .small()
                                .label("Cancel")
                                .debug_selector(|| "cancel-setup-change".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_reset = false;
                                    this.confirm_agent = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-setup-change")
                                .small()
                                .outline()
                                .debug_selector(|| "confirm-setup-change".into())
                                .label(if reset {
                                    "Reset project setup"
                                } else {
                                    "Discard draft and open agent"
                                })
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if !this.setup_available(cx) {
                                        return;
                                    }
                                    if reset && this.confirm_reset {
                                        this.reset_setup(window, cx);
                                    } else if !reset && this.confirm_agent {
                                        this.confirm_agent = false;
                                        this.reload(this.root.clone(), window, cx);
                                        this.dispatch_setup_agent(window, cx);
                                    }
                                })),
                        ),
                ),
        )
    }

    fn reset_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(loaded), Some(root)) = (self.loaded.clone(), self.root.clone()) else {
            return;
        };
        let generation = self.generation;
        self.busy = true;
        self.confirm_reset = false;
        self.error = None;
        self.message = Some("Resetting project setup…".into());
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move {
                let path = crate::preferences::path();
                loaded.reset_setup()?;
                let cleanup = bkpt_debug_runtime::app_settings::AppSettings::forget_project_trust(&path, &root);
                Ok::<_, anyhow::Error>(cleanup)
            }).await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation { return; }
                this.busy = false;
                this.message = None;
                match result {
                    Ok(cleanup) => {
                        this.latest_prepared = None;
                        this.reload(this.root.clone(), window, cx);
                        if let Err(error) = cleanup {
                            this.error = Some(format!("Project setup was reset, but tool approvals could not be cleared. {error}"));
                        }
                        if let Some(debugger) = this.debugger.upgrade() {
                            debugger.update(cx, |_, cx| cx.emit(bkpt_debug_ui::DebugEvent::ReloadSetup));
                        }
                    }
                    Err(error) => this.error = Some(format!("Could not finish resetting setup. {error:#}")),
                }
                cx.notify();
            }).log_err();
        }));
        cx.notify();
    }

    pub(crate) fn open_setup_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.setup_available(cx) {
            return;
        }
        self.confirm_reset = false;
        if self.dirty {
            self.confirm_agent = true;
            if let Some(debugger) = self.debugger.upgrade() {
                debugger.update(cx, |debugger, cx| debugger.show_build_workflow(cx));
            }
        } else {
            self.dispatch_setup_agent(window, cx);
        }
        cx.notify();
    }

    fn dispatch_setup_agent(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(owner) = self.owner_worktree(cx) {
            let project_folder = owner.read(cx).abs_path().to_path_buf();
            window.dispatch_action(
                Box::new(zed_actions::agent::SetupBkptProject { project_folder }),
                cx,
            );
        }
        cx.notify();
    }
}

#[cfg(test)]
mod selection_tests {
    use super::{ProjectTask, Selection, TaskSourceKind, TaskTemplate, unique_task};

    fn task(directory: &str, command: &str) -> ProjectTask {
        ProjectTask {
            selection: Selection::Task { directory: directory.into(), label: "Build".into() },
            source: TaskSourceKind::Worktree {
                id: project::WorktreeId::from_usize(1),
                directory_in_worktree: util::rel_path::RelPath::from_unix_str(directory).unwrap().into(),
                id_base: "test".into(),
            },
            template: TaskTemplate {
                label: "Build".into(),
                command: command.into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn repeat_only_runs_one_current_task_from_the_selected_file() {
        let saved = task(".bkpt", "previous").selection;
        let encoded = serde_json::to_string(&saved).unwrap();
        assert!(!encoded.contains("previous"));
        let remembered = serde_json::from_str(&encoded).unwrap();
        let mut tasks = vec![task(".zed", "unrelated")];
        assert!(unique_task(&tasks, &remembered).is_none());
        tasks.push(task(".bkpt", "updated"));
        assert_eq!(unique_task(&tasks, &remembered).unwrap().template.command, "updated");
        tasks.push(task(".bkpt", "duplicate"));
        assert!(unique_task(&tasks, &remembered).is_none());
    }
}
