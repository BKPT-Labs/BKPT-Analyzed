// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Stage {
    Cores,
    Sources,
    Includes,
    BuildSettings,
    Tools,
    Build,
}

use bkpt_build::Configuration;
use gpui_component::menu::{DropdownMenu, PopupMenuItem};

#[derive(Default)]
pub(super) struct Catalog {
    choices: Vec<Configuration>,
    directories: BTreeMap<String, PathBuf>,
    selected: Option<String>,
    pub(super) problems: Vec<String>,
}

impl Catalog {
    pub(super) fn load(root: &Path) -> Self {
        Self::read(root).unwrap_or_else(|error| Self {
            problems: vec![format!("{error:#}")],
            ..Default::default()
        })
    }

    pub(super) fn output_directories(
        &self,
        root: Option<&Path>,
        config: &Configuration,
        local: &LocalBindings,
    ) -> BTreeMap<String, String> {
        let root = root.unwrap_or_else(|| Path::new("."));
        let mut paths = local
            .build_directories
            .get(&config.id)
            .cloned()
            .unwrap_or_default();
        if config.units.iter().all(|unit| paths.contains_key(&unit.id)) {
            return paths;
        }
        let mut used = local
            .build_directories
            .values()
            .flat_map(|units| units.values())
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        for unit in &config.units {
            if paths.contains_key(&unit.id) {
                continue;
            }
            let candidate = match (config.units.len(), self.directories.get(&config.id)) {
                (1, Some(path)) => root.join(path),
                _ => {
                    let label = if config.units.len() > 1 {
                        format!("{}-{}", config.label, unit.label)
                    } else {
                        config.label.clone()
                    };
                    root.join("build").join(output_paths::folder_name(&label))
                }
            };
            let path = output_paths::unbound_folder(candidate, &used);
            paths.insert(unit.id.clone(), path.display().to_string());
            used.push(path);
        }
        paths
    }

    pub(super) fn agent_choices(&self, root: Option<&Path>) -> Vec<serde_json::Value> {
        self.choices
            .iter()
            .filter_map(|config| {
                let unit = config.units.first()?;
                Some(serde_json::json!({
                    "configuration": config.id, "label": config.label,
                    "unit": unit.id, "sourceRoot": unit.source_root,
                    "configurePreset": unit.provider.settings.get("configurePreset"),
                    "buildPreset": unit.provider.settings.get("buildPreset"),
                    "toolchainFile": unit.provider.settings.get("cacheVariables").and_then(|vars| vars.get("CMAKE_TOOLCHAIN_FILE")),
                    "defaultDirectory": root.unwrap_or_else(|| Path::new(".")).join(self.directories.get(&config.id)?),
                }))
            })
            .take(24)
            .collect()
    }

    fn read(root: &Path) -> Result<Self> {
        let mut catalog = Self::default();
        for recipe in bkpt_build::imports::inspect_cmake(root)? {
            let configs = match recipe.cmake_choices(root) {
                Ok(configs) => configs,
                Err(error) => {
                    catalog
                        .problems
                        .push(format!("{}: {error:#}", recipe.source_root));
                    continue;
                }
            };
            let start = catalog.choices.len();
            for mut config in configs {
                let Some(unit) = config.units.first_mut() else {
                    continue;
                };
                let settings = match CmakeSettings::from_provider(&unit.provider) {
                    Ok(settings) => settings,
                    Err(error) => {
                        catalog
                            .problems
                            .push(format!("{}: {error:#}", recipe.source_root));
                        continue;
                    }
                };
                let preset = settings.configure_preset.as_deref();
                if let Some(build) = &settings.build_preset {
                    let Some(configure) = preset else {
                        catalog
                            .problems
                            .push(format!("Cannot resolve the configure preset for {build}."));
                        continue;
                    };
                    if !recipe.configurations.iter().any(|record| {
                        record.route == "cmake-configure-preset"
                            && record.id == configure
                            && !record.hidden
                    }) {
                        continue;
                    }
                    // A name-only build alias has exactly the semantics of the default
                    // build. Do not require a newer CMake just to name it twice.
                    if recipe.configurations.iter().any(|record| {
                        record.route == "cmake-build-preset"
                            && record.id == *build
                            && record.metadata.as_object().is_some_and(|fields| {
                                fields.keys().all(|key| {
                                    matches!(
                                        key.as_str(),
                                        "name"
                                            | "configurePreset"
                                            | "displayName"
                                            | "description"
                                            | "hidden"
                                    )
                                })
                            })
                    }) {
                        continue;
                    }
                }
                let label = match (preset, &settings.build_preset) {
                    (Some(name), Some(build)) => format!("{name} / {build}"),
                    (Some(name), None) => name.to_owned(),
                    _ => settings
                        .cache_variables
                        .get("CMAKE_TOOLCHAIN_FILE")
                        .map(|path| format!("Toolchain · {path}"))
                        .unwrap_or_else(|| "CMake defaults".into()),
                };
                config.label = if recipe.source_root == "." {
                    label
                } else {
                    format!("{} · {label}", recipe.source_root)
                };
                config.extra.remove("importOrigin");
                unit.provider.settings.retain(|_, value| {
                    !value.is_null()
                        && value != ""
                        && !value.as_object().is_some_and(|map| map.is_empty())
                });
                catalog.choices.push(config);
                if catalog.choices.len() == 256 {
                    catalog.problems.push(
                        "Showing the first 256 presets. Open a narrower folder for more.".into(),
                    );
                    break;
                }
            }
            let choices = &catalog.choices[start..];
            let hint = recipe
                .metadata
                .get("executableNameHint")
                .and_then(|name| name.as_str());
            let mut base = PathBuf::new();
            if recipe.source_root != "." {
                base.push(&recipe.source_root);
            }
            base.push("build");
            for (config, folder) in choices
                .iter()
                .zip(output_paths::build_folders(choices, hint))
            {
                catalog
                    .directories
                    .insert(config.id.clone(), base.join(folder));
            }
            if catalog.choices.len() == 256 {
                return Ok(catalog);
            }
        }
        let selected = preferred_choice(&catalog.choices);
        catalog.selected = selected.map(|config| config.id.clone());
        Ok(catalog)
    }
}

pub(super) fn preferred_choice(choices: &[Configuration]) -> Option<&Configuration> {
    match choices {
        [only] => Some(only),
        [plain, cross]
            if plain
                .units
                .first()
                .is_some_and(|unit| unit.provider.settings.is_empty())
                && cross
                    .units
                    .first()
                    .is_some_and(|unit| unit.provider.settings.contains_key("cacheVariables")) =>
        {
            Some(cross)
        }
        _ => None,
    }
}

fn preferred_tool<'a>(matching: &[&'a PathBuf]) -> Option<&'a PathBuf> {
    if let [only] = matching {
        return Some(*only);
    }
    // Respect the SDK shell's search order if several toolchains are installed.
    for directory in std::env::split_paths(&std::env::var_os("PATH")?) {
        if let Some(path) = matching.iter().find(|path| {
            path.parent()
                .is_some_and(|folder| same_setup_path(folder, &directory))
        }) {
            return Some(*path);
        }
    }
    None
}

fn project_for(
    config: Configuration,
    architectures: &BTreeMap<String, String>,
    setup: &bkpt_debug_runtime::config::Setup,
) -> Result<BuildProject> {
    let unit = config.units.first().context("Missing CMake project")?;
    let mut project = BuildProject {
        id: "application".into(),
        label: unit.label.clone(),
        schema_version: bkpt_build::PROJECT_SCHEMA_VERSION,
        processors: Vec::new(),
        images: Vec::new(),
        configurations: vec![config],
        include_settings: Default::default(),
        extra: Default::default(),
    };
    for core in &setup.session.cores {
        project.processors.push(Processor {
            id: core.role.0.clone(),
            label: core.label.clone(),
            architecture: architectures
                .get(&core.role.0)
                .with_context(|| format!("Choose the architecture of {}", core.label))?
                .clone(),
            device: None,
            extra: Default::default(),
        });
        for image in &core.images {
            let text = |key: &str| {
                image
                    .extra
                    .get(key)
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            };
            project.images.push(Image {
                key: ImageKey {
                    core_role: core.role.0.clone(),
                    image_id: image.id.0.clone(),
                },
                label: text("label").unwrap_or_else(|| image.id.0.clone()),
                security_domain: text("security"),
                extra: Default::default(),
            });
        }
    }
    project.validate()?;
    Ok(project)
}

impl BuildView {
    pub(super) fn run_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy && self.owner_available(cx) && self.trusted(cx) {
            window.dispatch_action(Box::new(zed_actions::Spawn::modal()), cx);
        }
        cx.notify();
    }

    pub(super) fn discover(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if !self.project.read(cx).is_local() {
            return;
        }
        self.discovery = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let result = cx
                .background_spawn(async move { Catalog::load(&root) })
                .await;
            this.update(cx, |this, cx| {
                this.discovery = None;
                let mut catalog = result;
                if let Some(selected) = &this.catalog.selected
                    && catalog.choices.iter().any(|item| &item.id == selected)
                {
                    catalog.selected = Some(selected.clone());
                }
                this.catalog = catalog;
                cx.notify();
            })
            .log_err();
        }));
    }

    fn choose(
        &mut self,
        id: &str,
        architecture: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(
            !self.busy && !self.conflicted,
            "Wait for Setup or reload the project first"
        );
        let loaded = self.loaded.as_ref().context("Open a local project")?;
        let saved = loaded
            .resolved
            .as_ref()
            .map_err(|error| anyhow::anyhow!(error.clone()))?;
        let choice = self
            .catalog
            .choices
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .map(|mut config| {
                if let Some(unit) = config.units.first_mut()
                    && !unit.provider.settings.contains_key("configurePreset")
                    && !unit.provider.settings.contains_key("generator")
                    && (self.ide_tools.contains_key("ninja")
                        || self
                            .proposals
                            .get("ninja")
                            .is_some_and(|paths| !paths.is_empty()))
                {
                    unit.provider
                        .settings
                        .insert("generator".into(), "Ninja".into());
                }
                config
            });
        if self.draft.is_none() {
            let config = choice.context("Select a CMake preset")?;
            self.catalog.selected = Some(id.to_owned());
            let setup = self
                .initial_setup
                .as_ref()
                .context("Check the saved debug settings")?;
            if let Some(architecture) = architecture {
                let [core] = setup.session.cores.as_slice() else {
                    anyhow::bail!("Choose each core architecture individually")
                };
                self.architectures
                    .insert(core.role.0.clone(), architecture.to_owned());
            }
            if setup
                .session
                .cores
                .iter()
                .any(|core| !self.architectures.contains_key(&core.role.0))
            {
                cx.notify();
                return Ok(());
            }
            ensure!(saved.project.is_none(), "Reload the saved build project");
            let project = project_for(config, &self.architectures, setup)?;
            let mut local = new_local(&project);
            for key in ["cmake", "ninja"] {
                if !self.ide_tools.contains_key(key)
                    && let Some(path) = self.proposals.get(key).and_then(|paths| paths.first())
                {
                    local.tools.insert(key.into(), path.display().to_string());
                }
            }
            for architecture in self.architectures.values() {
                let key = format!("shared/{architecture}/compiler_c");
                if self.ide_tools.contains_key(&key) {
                    continue;
                }
                let matching: Vec<_> = self
                    .proposals
                    .get("compiler_c")
                    .into_iter()
                    .flatten()
                    .filter(|path| {
                        native_controls::compiler_family(path)
                            .is_some_and(|(family, _)| &family == architecture)
                    })
                    .collect();
                if let Some(path) = preferred_tool(&matching) {
                    local.tools.insert(key, path.display().to_string());
                }
            }
            self.local = Some(local);
            self.draft = Some(project);
        } else {
            let (mut project, local) = self.edited(cx)?;
            if !project.configurations.iter().any(|config| config.id == id) {
                project
                    .configurations
                    .push(choice.context("Preset was removed. Refresh the project.")?);
                project.validate()?;
            }
            self.draft = Some(project);
            self.local = Some(local);
        }
        self.configuration = id.to_owned();
        self.outcomes = None;
        self.source_changed.store(true, Ordering::Release);
        self.mark_edited(cx);
        self.rebuild_entries(window, cx);
        self.refresh_readiness(cx);
        Ok(())
    }

    fn select_build(
        &mut self,
        id: &str,
        architecture: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.choose(id, architecture, window, cx) {
            self.error = Some(format!("{error:#}"));
            cx.notify();
        }
    }

    pub(super) fn configuration_choice(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut choices: Vec<_> = self
            .draft
            .iter()
            .flat_map(|project| &project.configurations)
            .map(|item| (item.id.clone(), item.label.clone()))
            .collect();
        for item in &self.catalog.choices {
            if !choices.iter().any(|(id, _)| *id == item.id) {
                choices.push((item.id.clone(), item.label.clone()));
            }
        }
        let selected = self
            .active()
            .map(|item| item.id.clone())
            .or_else(|| self.catalog.selected.clone());
        let label = choices
            .iter()
            .find(|(id, _)| Some(id) == selected.as_ref())
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| "Select configuration…".into());
        if choices.len() == 1 {
            return div()
                .flex()
                .items_center()
                .gap(sp(8.))
                .child(div().text_color(p.text_dim).child("Configuration"))
                .child(label)
                .into_any_element();
        }
        let weak = cx.weak_entity();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(8.))
            .child(div().text_color(p.text_dim).child(if self.draft.is_some() {
                "Configuration"
            } else {
                "CMake configuration"
            }))
            .child(
                Button::new("build-configuration")
                    .debug_selector(|| "build-configuration".into())
                    .small()
                    .label(label)
                    .disabled(self.busy || choices.len() < 2 || self.conflicted)
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (id, label) in &choices {
                            let weak = weak.clone();
                            let id = id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label.clone())
                                    .checked(Some(&id) == selected.as_ref())
                                    .on_click(move |_, window, cx| {
                                        weak.update(cx, |this, cx| {
                                            if this.configuration != id {
                                                this.select_build(&id, None, window, cx);
                                            }
                                        })
                                        .log_err();
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .into_any_element()
    }

    fn open_file(&self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(debugger) = self.debugger.upgrade() {
            debugger.update(cx, |_, cx| {
                cx.emit(bkpt_debug_ui::DebugEvent::OpenFile(path))
            });
        }
    }

    fn launch_targets(
        &self,
        project: &BuildProject,
        config: &Configuration,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut view = div().flex().flex_col().gap(sp(6.));
        let candidates: Arc<Vec<_>> = Arc::new(
            self.outcomes
                .iter()
                .filter(|outcome| outcome.failure.is_none() && outcome.configuration == config.id)
                .flat_map(|outcome| &outcome.units)
                .flat_map(|(unit, report)| {
                    report
                        .image_targets()
                        .into_iter()
                        .map(move |target| (unit.clone(), target.to_owned()))
                })
                .collect(),
        );
        for image in &project.images {
            let key = image.key.clone();
            let binding = config.images.iter().find(|binding| binding.image == key);
            let selected = binding.map(|item| format!("{} / {}", item.unit, item.artifact));
            let label = selected.clone().unwrap_or_else(|| {
                if candidates.is_empty() {
                    "Configure to find targets".into()
                } else {
                    "Choose executable…".into()
                }
            });
            let weak = cx.weak_entity();
            let options = candidates.clone();
            let selector = format!("launch-target-{}-{}", key.core_role, key.image_id);
            let mut row = div()
                .flex()
                .flex_wrap()
                .gap(sp(8.))
                .items_center()
                .child(format!(
                    "{} / {}{}",
                    key.core_role,
                    image.label,
                    image
                        .security_domain
                        .as_ref()
                        .map(|domain| format!(" ({domain})"))
                        .unwrap_or_default()
                ))
                .child(
                    Button::new(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .small()
                        .label(label)
                        .dropdown_caret(true)
                        .disabled(self.busy || options.is_empty())
                        .dropdown_menu(move |mut menu, _, _| {
                            for (unit, target) in options.iter() {
                                let weak = weak.clone();
                                let key = key.clone();
                                let target = target.clone();
                                let unit = unit.clone();
                                let title = format!("{unit} / {target}");
                                menu = menu.item(
                                    PopupMenuItem::new(title.clone())
                                        .checked(selected.as_ref() == Some(&title))
                                        .on_click(move |_, window, cx| {
                                            weak.update(cx, |this, cx| {
                                                this.bind_image(
                                                    key.clone(),
                                                    unit.clone(),
                                                    target.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .log_err();
                                        }),
                                );
                            }
                            menu
                        }),
                );
            if !self.outputs_stale
                && let Some(binding) = binding
                && let Some(artifact) = self
                    .outcomes
                    .as_ref()
                    .and_then(|outcome| outcome.units.get(&binding.unit))
                    .and_then(|report| report.artifacts.get(&binding.artifact))
            {
                let path = artifact.path.clone();
                row = row.child(
                    Button::new(SharedString::from(format!(
                        "show-{}-{}",
                        image.key.core_role, image.key.image_id
                    )))
                    .small()
                    .ghost()
                    .label(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    )
                    .tooltip(path.display().to_string())
                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
                );
            }
            view = view.child(row);
        }
        let saved = self
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.resolved.as_ref().ok())
            .and_then(|settings| settings.project.as_ref())
            .and_then(|project| {
                project
                    .configurations
                    .iter()
                    .find(|item| item.id == config.id)
            })
            .map(|item| item.images.as_slice())
            .unwrap_or_default();
        if config.images.as_slice() != saved {
            let original = saved.to_vec();
            view = view.child(
                Button::new("revert-targets")
                    .debug_selector(|| "revert-targets".into())
                    .small()
                    .ghost()
                    .label("Undo target changes")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.busy || !this.keep_edits(cx) {
                            return;
                        }
                        if let Some(active) = this.draft.as_mut().and_then(|project| {
                            project
                                .configurations
                                .iter_mut()
                                .find(|item| item.id == this.configuration)
                        }) {
                            active.images.clone_from(&original);
                            this.mark_edited(cx);
                            this.rebuild_entries(window, cx);
                            this.refresh_readiness(cx);
                        }
                    })),
            );
        }
        if self.outputs_stale
            && self.outcomes.as_ref().is_some_and(|outcome| {
                outcome
                    .units
                    .values()
                    .any(|unit| !unit.artifacts.is_empty())
            })
        {
            view = view.child(
                div()
                    .text_color(p.warn)
                    .child("Build again to refresh firmware."),
            );
        }
        view
    }
}
impl Render for BuildView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let mut content = div()
            .flex()
            .flex_col()
            .gap(sp(12.))
            .p(sp(14.))
            .text_size(sp(12.))
            .text_color(p.text);
        if self.debugger.upgrade().is_some_and(|view| view.read(cx).showing_vendor_tools()) {
            let paths = self.vendor_paths.get_or_insert_with(|| cx.new(crate::new_project::VendorPaths::new));
            content = content.child(paths.clone());
        }
        if self
            .debugger
            .upgrade()
            .is_some_and(|debugger| debugger.read(cx).showing_build_tools())
        {
            return self.build_tools_page(content, &p, cx);
        }
        let Some(root) = &self.root else {
            return content
                .child("Open a folder to build firmware.")
                .into_any_element();
        };
        let roots: Vec<_> = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).abs_path().to_path_buf())
            .collect();
        let weak = cx.weak_entity();
        let multiple_roots = roots.len() > 1 || !self.owner_available(cx);
        let mut header = div()
            .flex()
            .flex_wrap()
            .gap(sp(6.))
            .items_center()
            .when(multiple_roots, |header| {
                header.child(
                    Button::new("build-project-folder")
                        .small()
                        .ghost()
                        .label(
                            root.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        )
                        .tooltip(root.display().to_string())
                        .disabled(
                            self.busy
                                || self.dirty
                                || (roots.len() <= 1 && self.owner_available(cx)),
                        )
                        .dropdown_menu(move |mut menu, _, _| {
                            for path in &roots {
                                let path = path.clone();
                                let weak = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(path.display().to_string()).on_click(
                                        move |_, _, cx| {
                                            weak.update(cx, |this, cx| {
                                                if !this.busy && !this.dirty {
                                                    cx.emit(BuildOwner(path.clone()));
                                                }
                                            })
                                            .log_err();
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                )
            })
            .when(
                !self.catalog.choices.is_empty()
                    || !self.catalog.problems.is_empty()
                    || self.active().is_some_and(|config| {
                        config.units.iter().any(|unit| unit.provider.id == "cmake")
                    }),
                |header| {
                    header.child(
                        Button::new("refresh-cmake-presets")
                            .debug_selector(|| "refresh-cmake-presets".into())
                            .small()
                            .outline()
                            .label(if self.discovery.is_some() {
                                "Reading presets…"
                            } else {
                                "Refresh presets"
                            })
                            .disabled(self.busy || self.discovery.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.discover(cx))),
                    )
                },
            )
            .when(
                self.dirty || self.error.is_some() || self.conflicted,
                |header| {
                    header.child(
                        Button::new("native-reload")
                            .small()
                            .ghost()
                            .label(if self.reload_confirmed {
                                "Discard edits and reload"
                            } else {
                                "Reload"
                            })
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.dirty && !this.reload_confirmed {
                                    this.reload_confirmed = true;
                                    cx.notify();
                                } else {
                                    this.reload(this.root.clone(), window, cx);
                                }
                            })),
                    )
                },
            );
        if let Some(loaded) = &self.loaded
            && loaded.file.bytes().is_some()
        {
            let path = loaded.file.path().to_owned();
            header = header.child(
                Button::new("open-build-json")
                    .small()
                    .ghost()
                    .label("bkpt.json")
                    .on_click(cx.listener(move |this, _, _, cx| this.open_file(path.clone(), cx))),
            );
        }
        let tasks = self.owner_worktree(cx).and_then(|tree| {
            let tree = tree.read(cx);
            [
                paths::local_tasks_file_relative_path(),
                paths::local_zed_tasks_file_relative_path(),
                paths::local_vscode_tasks_file_relative_path(),
            ]
            .into_iter()
            .find(|path| tree.entry_for_path(path).is_some())
            .map(|path| root.join(path.as_std_path()))
        });
        let cmake_project = self
            .active()
            .map_or(!self.catalog.choices.is_empty(), |config| {
                config.units.iter().all(|unit| unit.provider.id == "cmake")
            });
        let creating = tasks.is_none();
        let action = if creating { "Create" } else { "Edit" };
        let relative = tasks
            .as_ref()
            .and_then(|path| path.strip_prefix(root).ok())
            .unwrap_or_else(|| paths::local_tasks_file_relative_path().as_std_path());
        let edit_label = if multiple_roots {
            // OpenProjectTasks creates the file under the first visible directory.
            let folder = if creating {
                self.project
                    .read(cx)
                    .visible_worktrees(cx)
                    .find_map(|tree| {
                        let tree = tree.read(cx);
                        tree.root_entry()?
                            .is_dir()
                            .then(|| tree.abs_path().to_path_buf())
                    })
            } else {
                Some(root.clone())
            };
            let name = folder
                .as_deref()
                .and_then(Path::file_name)
                .unwrap_or_default();
            format!("{action} {}", Path::new(name).join(relative).display())
        } else {
            format!("{action} tasks.json")
        };
        let commands = div()
            .flex()
            .flex_wrap()
            .gap(sp(8.))
            .items_center()
            .child(
                Button::new("run-project-task")
                    .debug_selector(|| "run-project-task".into())
                    .small()
                    .primary()
                    .label("Run task…")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_task(window, cx);
                    })),
            )
            .child(
                Button::new("edit-project-tasks")
                    .debug_selector(|| "edit-project-tasks".into())
                    .small()
                    .outline()
                    .label(edit_label)
                    .tooltip(relative.display().to_string())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(path) = &tasks {
                            this.open_file(path.clone(), cx);
                        } else {
                            window.dispatch_action(Box::new(zed_actions::OpenProjectTasks), cx);
                        }
                    })),
            );
        content = content
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if multiple_roots { "Workspace tasks" } else { "Project tasks" }),
            )
            .child(commands)
            .when(creating, |view| view.child(div().text_color(p.text_dim)
                .child("Run a command once in the task picker or save named commands in .bkpt/tasks.json.")))
            .when(multiple_roots, |view| view.child(div().text_color(p.text_dim).child("Tasks use the active editor’s folder or the first workspace folder unless the task specifies one.")))
            .when(
                self.draft.is_some() || !self.catalog.choices.is_empty(),
                |view| {
                    view.child(
                        div()
                            .border_t_1()
                            .border_color(p.border)
                            .pt(sp(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if cmake_project { "CMake" } else { "Project build" }),
                    )
                },
            )
            .child(header)
            .children(self.setup_confirmation(cx));
        if let Some(error) = &self.error {
            content = content.child(div().text_color(p.err).child(error.clone()));
        }
        if let Some(message) = &self.message {
            content = content.child(div().text_color(p.text_dim).child(message.clone()));
        }
        for problem in self.catalog.problems.iter().take(3) {
            content = content.child(div().text_color(p.warn).child(problem.clone()));
        }
        if self.draft.is_some() || !self.catalog.choices.is_empty() {
            content = content.child(self.configuration_choice(&p, cx));
        }
        if let (Some(project), Some(config)) = (&self.draft, self.active()) {
            for unit in &config.units {
                for hook in &unit.hooks {
                    content = content.child(div().text_color(p.warn).child(format!(
                        "{:?} · {} runs {}. Review the command in bkpt.json.",
                        hook.phase, hook.label, hook.tool
                    )));
                }
                if unit.provider.id == "cmake" {
                    let folder = root.join(&unit.source_root);
                    let path = folder.join("CMakeLists.txt");
                    let mut files = div().flex().flex_wrap().items_center().gap(sp(6.)).child(
                        Button::new(SharedString::from(format!("cmake-{}", unit.id)))
                            .small()
                            .ghost()
                            .label(if unit.source_root == "." {
                                "CMakeLists.txt".into()
                            } else {
                                format!("{}/CMakeLists.txt", unit.source_root)
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open_file(path.clone(), cx)),
                            ),
                    );
                    if let Ok(settings) = CmakeSettings::from_provider(&unit.provider)
                        && let Some(preset) = settings.configure_preset
                    {
                        if config.label != preset {
                            files = files.child(
                                div()
                                    .text_color(p.text_dim)
                                    .child(format!("Preset  {preset}")),
                            );
                        }
                        if let Some(build) = settings.build_preset {
                            files = files.child(format!("Build preset  {build}"));
                        }
                    }
                    content = content.child(files);
                } else {
                    content =
                        content.child(format!("{} · {} · bkpt.json", unit.label, unit.provider.id));
                }
            }
            if self.needs_rebind {
                if let Some(LocalResolution::NeedsReconciliation { reason, raw }) = self
                    .loaded
                    .as_ref()
                    .and_then(|loaded| loaded.resolved.as_ref().ok())
                    .map(|settings| &settings.local)
                {
                    content = content.child(format!(
                        "{}\n{}",
                        reason,
                        serde_json::to_string_pretty(raw).unwrap_or_default()
                    ));
                }
                content = content.child(
                    Button::new("approve-local-rebind")
                        .small()
                        .label(if self.rebind_approved {
                            "Replacement reviewed"
                        } else {
                            "Replace local build binding after reviewing Tools"
                        })
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.rebind_approved = true;
                            cx.notify();
                        })),
                );
            }
            let blocked =
                self.busy || self.conflicted || (self.needs_rebind && !self.rebind_approved);
            let mut actions = div()
                .flex()
                .flex_wrap()
                .gap(sp(8.))
                .items_center()
                .child(
                    Button::new("native-configure")
                        .debug_selector(|| "native-configure".into())
                        .small()
                        .outline()
                        .label("Configure")
                        .disabled(blocked)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save_and_run(Some(false), window, cx)
                        })),
                )
                .child(
                    Button::new("build-mapped-images")
                        .debug_selector(|| "build-mapped-images".into())
                        .small()
                        .primary()
                        .label("Build firmware")
                        .disabled(
                            blocked || config.images.is_empty() || self.build_blocker().is_some(),
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.build_images(None, window, cx)),
                        ),
                )
                .child(
                    Button::new("build-project")
                        .debug_selector(|| "build-project".into())
                        .small()
                        .outline()
                        .label("Build project defaults")
                        .disabled(blocked || self.build_blocker().is_some())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save_and_run(Some(true), window, cx)
                        })),
                )
                .child(
                    Button::new("open-debug")
                        .debug_selector(|| "open-debug".into())
                        .small()
                        .outline()
                        .label("Debug settings")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(debugger) = this.debugger.upgrade() {
                                debugger.update(cx, |view, cx| view.open_setup(cx));
                            }
                        })),
                );
            if self.dirty {
                actions = actions.child(
                    Button::new("save-build")
                        .debug_selector(|| "save-build".into())
                        .small()
                        .label("Save")
                        .disabled(blocked)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save_and_run(None, window, cx)),
                        ),
                );
            }
            if self.active_build.is_some() {
                actions = actions.child(
                    Button::new("cancel-build")
                        .small()
                        .label("Cancel")
                        .on_click(
                            cx.listener(|this, _, _, _| this.cancel.store(true, Ordering::Release)),
                        ),
                );
            }
            content = content.child(actions);
            if !self.busy
                && self.validation.checking.is_none()
                && let Some(reason) = self.build_blocker()
            {
                content = content.child(div().text_color(p.warn).child(reason.to_owned()));
            }
            content = content.child(self.launch_targets(project, config, &p, cx));
            let mut tools = div()
                .flex()
                .flex_wrap()
                .gap(sp(6.))
                .child(self.open_tools_button(cx));
            if self.build_terminal.is_some() {
                tools = tools.child(
                    Button::new("show-build-terminal")
                        .small()
                        .ghost()
                        .label("Build output")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(terminal) = &this.build_terminal {
                                cx.emit(BuildTerminal(terminal.clone()));
                            }
                        })),
                );
            }
            content = content.child(tools);
        } else if let Some(id) = &self.catalog.selected {
            if let Some(setup) = &self.initial_setup {
                content = content.child(div().text_color(p.text_dim).child(
                    "Choose the target architecture to configure CMake. No task file is needed.",
                ));
                for core in &setup.session.cores {
                    let mut choices = div()
                        .flex()
                        .flex_wrap()
                        .gap(sp(6.))
                        .items_center()
                        .child(format!("{} architecture", core.label));
                    let profiles = native::PROFILES
                        .as_ref()
                        .ok()
                        .and_then(|data| data["profiles"].as_array());
                    let families: std::collections::BTreeSet<_> = profiles
                        .into_iter()
                        .flatten()
                        .filter_map(|entry| entry["architecture"].as_str())
                        .collect();
                    for key in families {
                        let id = id.clone();
                        let role = core.role.0.clone();
                        let selector = format!("select-{role}-{key}");
                        choices = choices.child(
                            Button::new(SharedString::from(selector.clone()))
                                .debug_selector(move || selector.clone())
                                .small()
                                .outline()
                                .label(match key {
                                    "arm" => "Arm",
                                    "riscv" => "RISC-V",
                                    "x86" => "x86",
                                    other => other,
                                })
                                .when(
                                    self.architectures
                                        .get(&role)
                                        .is_some_and(|selected| selected == key),
                                    |button| button.primary(),
                                )
                                .disabled(
                                    self.busy
                                        || self
                                            .loaded
                                            .as_ref()
                                            .is_none_or(|loaded| loaded.resolved.is_err()),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.architectures.insert(role.clone(), key.into());
                                    this.select_build(&id, None, window, cx);
                                })),
                        );
                    }
                    content = content.child(choices);
                }
            }
        } else if !self.busy && self.discovery.is_none() && self.catalog.choices.is_empty() {
            content=content.child("Run a build task, then choose its ELF in Debug. For CMake projects, open the folder containing CMakeLists.txt.");
        }
        div()
            .id("build-options")
            .debug_selector(|| "build-options".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(content)
            .into_any_element()
    }
}
#[cfg(feature = "automation")]
impl BuildView {
    pub fn automate(
        &mut self,
        request: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value> {
        use serde_json::json;
        let param = |key: &str| {
            request[key]
                .as_str()
                .with_context(|| format!("Missing {key}"))
        };
        match request["operation"].as_str().unwrap_or("status") {
            "status" => {}
            "inspect-imports" => self.discover(cx),
            "select-configuration" => self.choose(
                param("configuration")?,
                request["architecture"].as_str(),
                window,
                cx,
            )?,
            "tool-source" => self.select_tool_source(
                param("unit")?.into(),
                param("source")? == "stm32cube",
                window,
                cx,
            ),
            "inspect-tools" => self.inspect_tools(param("unit")?.into(), window, cx),
            "field" => {
                ensure!(!self.busy, "Operation is running");
                let label = param("label")?;
                let entry = self
                    .entries
                    .iter()
                    .find(|entry| entry.label == label)
                    .context("Unknown tool field")?;
                let value = param("value")?.to_owned();
                entry
                    .input
                    .update(cx, |input, cx| input.set_value(value, window, cx));
            }
            "configure" => self.save_and_run(Some(false), window, cx),
            "build" => self.save_and_run(Some(true), window, cx),
            "build-images" | "build-for-debug" => self.build_images(None, window, cx),
            "save" => self.save_and_run(None, window, cx),
            "cancel" => self.cancel.store(true, Ordering::Release),
            "bind" => self.bind_image(
                ImageKey {
                    core_role: param("core")?.into(),
                    image_id: param("image")?.into(),
                },
                param("unit")?.into(),
                param("target")?.into(),
                window,
                cx,
            ),
            _ => anyhow::bail!("Unknown build operation"),
        }
        let mut fields: Vec<_> = self
            .entries
            .iter()
            .map(|entry| json!({"label":entry.label,"value":entry.input.read(cx).value()}))
            .collect();
        for unit in self.active().into_iter().flat_map(|config| &config.units) {
            if let Ok(settings) = CmakeSettings::from_provider(&unit.provider) {
                fields.push(json!({"label":format!("{} · configure preset",unit.label),"value":settings.configure_preset}));
            }
        }
        Ok(json!({
            "stage":Stage::Build,"requirements":self.validation.requirements,"issues":self.validation.issues,
            "checking":self.validation.checking.is_some() || self.discovery.is_some(),"busy":self.busy,"loaded":self.loaded.is_some(),
            "local":self.local,"root":self.root,"error":self.error,"message":self.message,"dirty":self.dirty,
            "stale":self.outputs_stale,"conflicted":self.conflicted,"configuration":self.configuration,"draft":self.draft,
            "recipes":self.catalog.choices,"discoveryErrors":self.catalog.problems,"fields":fields,"terminalBytes":self.terminal_bytes,
            "units":self.outcomes.as_ref().map(|outcome|outcome.units.iter().map(|(id,unit)|json!({"id":id,"targets":unit.image_targets(),
                "artifacts":unit.artifacts.iter().map(|(name,artifact)|json!({"target":name,"path":artifact.path})).collect::<Vec<_>>()})).collect::<Vec<_>>()),
            "output":self.output_text
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Catalog, project_for};
    use anyhow::Result;
    use std::{collections::BTreeMap, fs};

    #[test]
    fn executable_folder_is_only_a_hint_and_variants_stay_separate() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let script = root.join("CMakeLists.txt");
        fs::write(
            &script,
            r#"add_executable(app main.c)
set_target_properties(app PROPERTIES OUTPUT_NAME "app-board" SUFFIX ".elf")"#,
        )?;
        fs::write(
            root.join("cross.cmake"),
            "set(CMAKE_SYSTEM_NAME Generic)\nset(CMAKE_C_COMPILER cross-gcc)",
        )?;
        let catalog = Catalog::read(root)?;
        let choices = catalog.agent_choices(Some(root));
        let path = |s: &str| serde_json::json!(root.join("build").join(s));
        assert_eq!(choices[1]["defaultDirectory"], path("app-board"));
        assert_eq!(choices[0]["defaultDirectory"], path("app-board-native"));
        assert!(
            catalog
                .choices
                .iter()
                .all(|config| config.images.is_empty())
        );
        assert!(!root.join("build").exists());
        fs::write(&script, "add_executable(app)\nadd_executable(peer)")?;
        let choices = Catalog::read(root)?.agent_choices(Some(root));
        assert_eq!(choices[1]["defaultDirectory"], path("cross"));
        fs::remove_file(root.join("cross.cmake"))?;
        fs::create_dir_all(root.join("build/Debug"))?;
        fs::write(root.join("build/Debug/CMakeCache.txt"), "user cache")?;
        let choices = Catalog::read(root)?.agent_choices(Some(root));
        assert_eq!(choices[0]["defaultDirectory"], path("default"));
        fs::write(
            &script,
            "project(MyApp)\nadd_executable(${PROJECT_NAME} main.c)",
        )?;
        let choices = Catalog::read(root)?.agent_choices(Some(root));
        assert_eq!(choices[0]["defaultDirectory"], path("MyApp"));
        fs::write(&script, "add_executable(${unknown})")?;
        fs::write(
            root.join("CMakePresets.json"),
            r#"{"version":3,"configurePresets":[{"name":"A/B"},{"name":"a_b"},{"name":"CON"}]}"#,
        )?;
        let choices = Catalog::read(root)?.agent_choices(Some(root));
        assert_eq!(choices[0]["defaultDirectory"], path("A_B"));
        assert_eq!(choices[1]["defaultDirectory"], path("a_b-2"));
        assert_eq!(choices[2]["defaultDirectory"], path("_CON"));
        Ok(())
    }

    #[test]
    fn plain_project_offers_cross_toolchains_without_running_modules() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        fs::write(root.join("CMakeLists.txt"), "project(test)")?;
        fs::write(
            root.join("helper.cmake"),
            "# set(CMAKE_SYSTEM_NAME Generic)",
        )?;
        let toolchain = "set(CMAKE_SYSTEM_NAME Generic)\nset(CMAKE_C_COMPILER cross-gcc)\nmessage(FATAL_ERROR stop)";
        fs::write(root.join("cross.cmake"), toolchain)?;
        let catalog = Catalog::read(root)?;
        let choices = catalog.agent_choices(Some(root));
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[1]["toolchainFile"], "cross.cmake");
        assert_eq!(
            catalog.selected.as_deref(),
            choices[1]["configuration"].as_str()
        );
        fs::write(root.join("second.cmake"), toolchain)?;
        let catalog = Catalog::read(root)?;
        assert_eq!(catalog.choices.len(), 3);
        assert!(catalog.selected.is_none());
        Ok(())
    }

    #[test]
    fn presets_leave_sources_and_toolchain_in_cmake() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        fs::create_dir(root.join("sdk"))?;
        fs::write(
            root.join("CMakeLists.txt"),
            "message(FATAL_ERROR \"must not execute\")",
        )?;
        fs::write(root.join("sdk/CMakeLists.txt"), "project(dependency)")?;
        fs::write(
            root.join("CMakePresets.json"),
            r#"{
            "version":3,
            "configurePresets":[
                {"name":"base","hidden":true,"generator":"Ninja","toolchainFile":"sdk/compiler.cmake"},
                {"name":"firmware","inherits":"base","cacheVariables":{"BOARD":"example"}}
            ],
            "buildPresets":[
                {"name":"firmware","configurePreset":"firmware"},
                {"name":"package","configurePreset":"firmware","targets":["bundle"]}
            ]
        }"#,
        )?;
        let catalog = Catalog::read(root)?;
        assert_eq!(catalog.choices.len(), 2);
        assert!(catalog.selected.is_none());
        let choices = catalog.agent_choices(Some(root));
        assert_eq!(choices[1]["buildPreset"], "package");
        assert_eq!(choices[0]["configurePreset"], "firmware");
        assert_eq!(choices[0]["configuration"], catalog.choices[0].id);
        assert_eq!(
            choices[0]["defaultDirectory"],
            serde_json::json!(root.join("build").join("firmware"))
        );
        assert_eq!(
            choices[1]["defaultDirectory"],
            serde_json::json!(root.join("build").join("firmware-package"))
        );
        let default = &catalog.choices[0];
        let encoded = serde_json::to_value(default)?;
        assert_eq!(
            encoded["units"][0]["provider"]["settings"],
            serde_json::json!({"configurePreset":"firmware"})
        );
        assert!(encoded.get("importOrigin").is_none());
        assert_eq!(
            catalog.choices[1].units[0].provider.settings["buildPreset"],
            "package"
        );
        assert!(!root.join(".bkpt").exists());
        Ok(())
    }

    #[test]
    fn multiple_projects_and_security_contexts_keep_their_own_ids() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        for dir in ["radio", "control", "radio/lib"] {
            fs::create_dir_all(root.join(dir))?;
            fs::write(root.join(dir).join("CMakeLists.txt"), "project(test)")?;
        }
        let catalog = Catalog::read(root)?;
        assert_eq!(catalog.choices.len(), 2);
        assert_ne!(catalog.choices[0].id, catalog.choices[1].id);
        let mut setup = bkpt_debug_runtime::config::Setup::draft(root.to_owned());
        setup.session = serde_json::from_value(serde_json::json!({"schemaVersion":1,"cores":[
            {"role":"sensor","label":"Radio","primaryImage":"main","images":[{"id":"main","elf":"manual.elf"}]},
            {"role":"worker","label":"Controller","primaryImage":"main","images":[{"id":"main","security":"secure","elf":"a.elf"},{"id":"peer","security":"nonsecure","elf":"b.elf"}]}
        ]}))?;
        let mut choices = BTreeMap::from([("worker".into(), "arm".into())]);
        assert!(project_for(catalog.choices[0].clone(), &choices, &setup).is_err());
        choices.insert("sensor".into(), "riscv".into());
        setup.session.cores.reverse();
        let project = project_for(catalog.choices[0].clone(), &choices, &setup)?;
        assert_eq!(project.processors[0].architecture, "arm");
        assert_eq!(project.processors[1].architecture, "riscv");
        assert_eq!(
            project.images[1].security_domain.as_deref(),
            Some("nonsecure")
        );
        assert_eq!(project.images[2].key.core_role, "sensor");
        assert!(project.configurations[0].images.is_empty());
        let mut config = project.configurations[0].clone();
        config.label = "Debug".into();
        config.units[0].label = "A/B".into();
        let mut other = config.units[0].clone();
        other.id = "peer".into();
        other.label = "A_B".into();
        config.units.push(other);
        let mut local = super::new_local(&project);
        let paths = catalog.output_directories(Some(root), &config, &local);
        assert_eq!(
            std::path::Path::new(&paths["main"]),
            root.join("build/Debug-A_B")
        );
        assert_eq!(
            std::path::Path::new(&paths["peer"]),
            root.join("build/Debug-A_B-2")
        );
        let custom = root.join("build").display().to_string();
        local.build_directories.insert(
            config.id.clone(),
            BTreeMap::from([("main".into(), custom.clone())]),
        );
        let paths = catalog.output_directories(Some(root), &config, &local);
        assert_eq!(paths["main"], custom);
        assert_eq!(
            std::path::Path::new(&paths["peer"]),
            root.join("build-Debug-A_B")
        );
        Ok(())
    }
}
