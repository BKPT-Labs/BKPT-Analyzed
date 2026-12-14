// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl BuildView {
    /// Recreate the normal verified launch handoff, never run build scripts on open.
    pub(crate) fn restore_build(&mut self, cx: &mut Context<Self>) {
        let (Some(loaded), Some(debugger), Some(project), Some(local)) =
            (&self.loaded, self.debugger.upgrade(), &self.draft, &self.local) else { return; };
        if self.busy || self.dirty || self.conflicted || self.latest_prepared.is_some()
            || !debugger.read(cx).follows_build(loaded.root()) || !self.owner_available(cx)
            || !self.workspace_trusted(cx) || self.error.is_some() {
            return;
        }
        let Some(config) = project.configurations.iter().find(|config| config.id == self.configuration) else { return; };
        if config.images.is_empty() { return; }
        let Some(saved) = loaded.resolved.as_ref().ok().and_then(|resolved| resolved.local.valid()) else { return; };
        if !tools::same_build_tools(saved, local) { return; }
        let required: Vec<_> = config.images.iter().map(|binding| binding.image.clone()).collect();
        let loaded = loaded.clone();
        let configuration = self.configuration.clone();
        let project = project.clone();
        let changed = self.source_changed.clone();
        let generation = self.generation;
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move {
                let outcome = service::reopen_saved_project(&loaded, &configuration, changed.clone())?;
                let prepared = bkpt_build::handoff::PreparedImages::from_outputs(
                    &project, &outcome, &required, &changed,
                )?;
                Ok::<_, anyhow::Error>((outcome, debug::artifacts(prepared, &project).map_err(anyhow::Error::msg)?))
            }).await;
            this.update(cx, |this, cx| {
                if this.generation != generation { return; }
                this.busy = false;
                match result {
                    Ok((outcome, images)) if !this.dirty && !this.conflicted
                        && !this.source_changed.load(Ordering::Acquire)
                        && this.configuration == outcome.configuration
                        && this.owner_available(cx) && this.workspace_trusted(cx) => {
                        if debugger.update(cx, |view, cx| view.restore_build_images(images.clone(), cx)) {
                            if let (Some(config), Some(local)) = (this.draft.as_ref().and_then(|project|
                                project.configurations.iter().find(|config| config.id == this.configuration)), &this.local) {
                                this.validation.checked_tools = Some(CheckedTools::new(config, local, this.validation.recipe_epoch));
                            }
                            this.latest_prepared = Some(images);
                            this.outcomes = Some(outcome);
                            this.outputs_stale = false;
                            this.refresh_readiness(cx);
                        }
                    }
                    Err(error) => log::debug!("Previous build unavailable: {error:#}"),
                    _ => {}
                }
                cx.notify();
            }).log_err();
        }).detach();
        cx.notify();
    }
}

pub(super) struct CheckedTools {
    configuration: String,
    units: Vec<BuildUnit>,
    local: LocalBindings,
    source_epoch: u64,
}

impl CheckedTools {
    pub(super) fn new(
        configuration: &bkpt_build::Configuration,
        local: &LocalBindings,
        source_epoch: u64,
    ) -> Self {
        Self {
            configuration: configuration.id.clone(),
            units: configuration.units.clone(),
            local: local.clone(),
            source_epoch,
        }
    }

    pub(super) fn matches(
        &self,
        project: &BuildProject,
        local: &LocalBindings,
        configuration: &str,
        source_epoch: u64,
    ) -> bool {
        self.configuration == configuration
            && self.source_epoch == source_epoch
            && self.local.tools == local.tools
            && self.local.build_directories.get(configuration)
                == local.build_directories.get(configuration)
            && project
                .configurations
                .iter()
                .find(|item| item.id == configuration)
                .is_some_and(|item| item.units == self.units)
    }
}

pub(super) fn inspect_imported(
    unit: &BuildUnit,
    local: &LocalBindings,
    root: &Path,
    configuration: &str,
) -> Vec<native::Issue> {
    let mut issues = Vec::new();
    let mut add = |stage, field: &str, message: String| {
        issues.push(native::Issue {
            stage,
            unit: Some(unit.id.clone()),
            field: field.into(),
            message: format!("{}: {message}", unit.label),
        })
    };
    let source = root.join(&unit.source_root);
    if !source.is_dir() {
        add(
            Stage::Sources,
            "source",
            "Choose an existing source folder.".into(),
        );
    }
    let mut required = Vec::new();
    match unit.provider.id.as_str() {
        "cmake" => {
            if !source.join("CMakeLists.txt").is_file() {
                add(
                    Stage::Sources,
                    "source",
                    "The source folder has no CMakeLists.txt.".into(),
                );
            }
            match CmakeSettings::from_provider(&unit.provider) {
                Err(error) => add(Stage::Sources, "settings", format!("{error:#}")),
                Ok(settings) => {
                    if let Some(provider) = &unit.tool_source {
                        if let Err(error) = bkpt_build::cubecli::check_context(root, provider) {
                            add(Stage::Tools, "cube", format!("{error:#}"));
                        }
                        if service::tool(local, configuration, &unit.id, "cube").is_err() {
                            add(Stage::Tools, "cube", "Choose an installed STM32CubeCLI in Tools > Vendor tools.".into());
                        }
                    } else {
                        required.push(("cmake", "CMake"));
                        if settings
                            .generator
                            .as_deref()
                            .is_some_and(|value| value.starts_with("Ninja"))
                        {
                            required.push(("ninja", "Ninja"));
                        }
                        for (id, label) in [
                            ("compiler_c", "C / assembly compiler"),
                            ("compiler_cxx", "C++ compiler"),
                        ] {
                            if local
                                .tools
                                .contains_key(&format!("{configuration}/{}/{id}", unit.id))
                                || local.tools.contains_key(id)
                            {
                                required.push((id, label));
                            }
                        }
                    }
                }
            }
        }
        "external-build" => match bkpt_build::external::Settings::from_provider(&unit.provider) {
            Err(error) => add(Stage::Sources, "settings", format!("{error:#}")),
            Ok(settings) => {
                required.push(("builder", "build executable"));
                for id in &settings.path_tools {
                    if let Err(error) = service::tool(local, configuration, &unit.id, id) {
                        add(
                            Stage::Tools,
                            &format!("{configuration}/{}/{id}", unit.id),
                            format!("{error:#}"),
                        );
                    }
                }
            }
        },
        _ => add(
            Stage::Sources,
            "settings",
            format!("Unsupported build provider: {}", unit.provider.id),
        ),
    }
    for (id, label) in required {
        if service::tool(local, configuration, &unit.id, id).is_err() {
            add(
                Stage::Tools,
                &format!("{configuration}/{}/{id}", unit.id),
                format!("Choose an installed {label}."),
            );
        }
    }
    issues
}

pub(super) fn assign_single_target(project: &mut BuildProject, outcome: &ProjectOutcome) -> bool {
    if outcome.failure.is_some() || project.images.len() != 1 {
        return false;
    }
    let Some(configuration) = project
        .configurations
        .iter_mut()
        .find(|item| item.id == outcome.configuration)
    else {
        return false;
    };
    if !configuration.images.is_empty()
        || !configuration
            .units
            .iter()
            .all(|unit| outcome.units.contains_key(&unit.id))
    {
        return false;
    }
    let candidates: Vec<_> = configuration
        .units
        .iter()
        .flat_map(|unit| {
            outcome
                .units
                .get(&unit.id)
                .into_iter()
                .flat_map(move |report| {
                    report
                        .image_targets()
                        .into_iter()
                        .map(move |target| (unit.id.clone(), target.to_owned()))
                })
        })
        .collect();
    let [(unit, target)] = candidates.as_slice() else {
        return false;
    };
    configuration.images.push(ImageBinding {
        image: project.images[0].key.clone(),
        unit: unit.clone(),
        artifact: target.clone(),
        extra: Default::default(),
    });
    true
}
