// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
};

pub(super) const VERIFIED_MESSAGE: &str = "Build tools verified. CMake configured the project without building firmware.";

pub(super) struct Report {
    summary: String,
    details: String,
}

// The build worker and receipts use concrete, machine-local bindings. Remember
// which paths followed the IDE so a manual edit on disk always wins on reload.
const INHERITED: &str = "bkptInheritedTools";

fn inherited(local: &LocalBindings, key: &str) -> bool {
    local.tools.get(key).is_some_and(|path| {
        local.extra.get(INHERITED).and_then(|map| map.get(key)).and_then(|value| value.as_str()) == Some(path)
    })
}

fn unit_default(project: &BuildProject, configuration: &bkpt_build::Configuration, unit: &BuildUnit, role: &str) -> Option<String> {
    match role {
        "compiler_c" | "compiler_cxx" if unit.provider.settings.get("configurePreset").is_some_and(|value|value.is_string()) => None,
        "compiler_c" | "compiler_cxx" => {
            let mut architectures = configuration.images.iter().filter(|image| image.unit == unit.id)
                .filter_map(|image| project.processors.iter().find(|core| core.id == image.image.core_role))
                .map(|core| &core.architecture);
            let architecture = architectures.next()?;
            architectures.all(|other| other == architecture).then(|| format!("shared/{architecture}/{role}"))
        }
        "builder" => Some(format!("builder/{}", unit.provider.settings.get("kind")?.as_str()?)),
        "cube" if unit.provider.id == "external-build" => Some("external/cube".into()),
        "cube" | "cmake" | "ninja" => Some(role.into()),
        _ if role.starts_with("hook/") => Some(role.into()),
        _ => Some(format!("external/{role}")),
    }
}

pub(crate) fn apply_defaults(project: &BuildProject, local: &mut LocalBindings, defaults: &BTreeMap<String, String>) {
    if let Some(serde_json::Value::Object(previous)) = local.extra.remove(INHERITED) {
        for (key, old) in previous {
            if local.tools.get(&key).is_some_and(|value| Some(value.as_str()) == old.as_str()) {
                local.tools.remove(&key);
            }
        }
    }
    if defaults.is_empty() { return; }
    let project_keys = local.tools.keys().cloned().collect::<std::collections::BTreeSet<_>>();
    let mut applied = serde_json::Map::new();
    let mut apply = |key: String, source: &str| {
        if let Some(value) = defaults.get(source)
            && !local.tools.contains_key(&key)
        {
            local.tools.insert(key.clone(), value.clone());
            applied.insert(key, value.clone().into());
        }
    };
    for role in ["cmake", "ninja", "cube"] {
        apply(role.into(), role);
    }
    for core in &project.processors {
        for role in ["compiler_c", "compiler_cxx"] {
            let key = format!("shared/{}/{role}", core.architecture);
            apply(key.clone(), &key);
        }
    }
    for configuration in &project.configurations {
        for unit in &configuration.units {
            let prefix = format!("{}/{}/", configuration.id, unit.id);
            if unit.provider.id == "cmake" {
                for role in ["compiler_c", "compiler_cxx"] {
                    // Shared project compilers belong to native builds. Leave an imported
                    // recipe in charge when it already has a conflicting project selection.
                    if let Some(source) = unit_default(project, configuration, unit, role)
                        && !project_keys.contains(&source) && !project_keys.contains(role)
                    {
                        apply(format!("{prefix}{role}"), &source);
                    }
                }
            }
            if unit.provider.id == "external-build" {
                for role in std::iter::once("builder").chain(unit.provider.settings.get("pathTools")
                    .and_then(|value| value.as_array()).into_iter().flatten().filter_map(|value| value.as_str())) {
                    if let Some(source) = unit_default(project, configuration, unit, role) {
                        if !project_keys.contains(role) { apply(format!("{prefix}{role}"), &source); }
                    }
                }
            }
            for hook in &unit.hooks {
                let key = format!("hook/{}", hook.tool);
                if !project_keys.contains(&key) { apply(format!("{prefix}{key}"), &key); }
            }
        }
    }
    if !applied.is_empty() { local.extra.insert(INHERITED.into(), applied.into()); }
}

pub(super) fn same_build_tools(saved: &LocalBindings, current: &LocalBindings) -> bool {
    // Inherited bindings have already been refreshed in the editor. Compare
    // against the project on disk, ignoring dormant vendor CLI locations.
    let active = |key: &str| key != "cube" && !key.ends_with("/cube");
    saved.tools.iter().filter(|(key, _)| active(key))
        .eq(current.tools.iter().filter(|(key, _)| active(key)))
}

fn vendor_override(configuration: &bkpt_build::Configuration, key: &str) -> bool {
    let Some((unit, role)) = key.strip_prefix(&configuration.id)
        .and_then(|key| key.strip_prefix('/')).and_then(|key| key.split_once('/')) else { return false; };
    role == "cube" && configuration.units.iter().any(|item| item.id == unit
        && item.tool_source.as_ref().is_some_and(|source| source.id == "stm32cube"))
}

impl BuildView {
    pub(super) fn select_tool_source(
        &mut self,
        unit_id: String,
        cube: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.keep_edits(cx) {
            return;
        }
        let Some(project) = &mut self.draft else {
            return;
        };
        let Some(unit) = project
            .configurations
            .iter_mut()
            .find(|configuration| configuration.id == self.configuration)
            .and_then(|configuration| {
                configuration
                    .units
                    .iter_mut()
                    .find(|unit| unit.id == unit_id)
            })
        else {
            return;
        };
        if !["cmake", "native-cmake"].contains(&unit.provider.id.as_str()) {
            self.error = Some("This builder uses its explicit machine tool bindings.".into());
            cx.notify();
            return;
        }
        if cube && unit.tool_source.is_none() {
            unit.tool_source = Some(Provider { id:"stm32cube".into(),schema_version:1,
                settings:serde_json::json!({"contextRoot":".","commands":{"cmake":{"name":"cmake"},"ninja":{"name":"ninja"}},"compilers":{}}).as_object().unwrap().clone(), extra:Default::default() });
            project.schema_version = project.schema_version.max(3);
        } else if !cube {
            unit.tool_source = None;
        }
        self.tool_reports.clear();
        self.tool_revision += 1;
        self.dirty = true;
        self.outputs_stale = true;
        self.error = None;
        self.message = None;
        self.validation.issues.retain(|issue| issue.field != "cube" || issue.unit.as_ref() != Some(&unit_id));
        self.rebuild_entries(window, cx);
        self.refresh_readiness(cx);
        cx.notify();
    }

    pub(super) fn tool_source_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(configuration) = self.draft.as_ref().and_then(|project| {
            project
                .configurations
                .iter()
                .find(|configuration| configuration.id == self.configuration)
        }) else {
            return;
        };
        for unit in &configuration.units {
            let Some(source) = &unit.tool_source else {
                continue;
            };
            if source.id != "stm32cube" {
                continue;
            }
            let settings = serde_json::Value::Object(source.settings.clone());
            for (key, label, pointer, default) in [
                (
                    "context",
                    "Cube project context (relative folder)",
                    "/contextRoot",
                    ".",
                ),
                (
                    "cmake",
                    "CMake bundle version (blank uses project lock)",
                    "/commands/cmake/version",
                    "",
                ),
                (
                    "ninja",
                    "Ninja bundle version (blank uses project lock)",
                    "/commands/ninja/version",
                    "",
                ),
                ("C", "C compiler basename (optional)", "/compilers/C", ""),
                (
                    "CXX",
                    "C++ compiler basename (optional)",
                    "/compilers/CXX",
                    "",
                ),
                (
                    "ASM",
                    "Assembly compiler basename (optional)",
                    "/compilers/ASM",
                    "",
                ),
            ] {
                self.entries.push(Entry {
                    field: Field::Cube(unit.id.clone(), key.into()),
                    label: format!("{} · {label}", unit.label),
                    input: cx.new(|cx| {
                        InputState::new(window, cx).default_value(
                            settings
                                .pointer(pointer)
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or(default),
                        )
                    }),
                    directory: None,
                });
            }
        }
    }

    pub(super) fn inspect_tools(
        &mut self,
        unit_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.keep_edits(cx) || !self.trusted(cx) {
            cx.notify();
            return;
        }
        let admission = (|| -> Result<_> {
            let root = self.root.clone().context("Open a local project first")?;
            let project = self.draft.as_ref().context("Create a project first")?;
            let unit = project
                .configurations
                .iter()
                .find(|configuration| configuration.id == self.configuration)
                .and_then(|configuration| {
                    configuration.units.iter().find(|unit| unit.id == unit_id)
                })
                .context("Build unit was removed")?;
            let provider = unit
                .tool_source
                .as_ref()
                .context("Select STM32CubeCLI for this unit first")?;
            let settings = bkpt_build::cubecli::Settings::from_provider(provider)?;
            let local = self.local.clone().context("Choose tools on this machine")?;
            Ok((root, local, settings))
        })();
        let (root, local, settings) = match admission {
            Ok(value) => value,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancelled = self.cancel.clone();
        self.busy = true;
        self.error = None;
        self.message = Some("Inspecting installed Cube tools…".into());
        let generation = self.generation;
        let revision = self.tool_revision;
        let configuration = self.configuration.clone();
        self._task=Some(cx.spawn_in(window,async move |this,cx| {
            let selected=unit_id.clone();
            let result=cx.background_spawn(async move {
                service::validate_native_build_root(&root)?;
                service::validate_native_build_root(&root.canonicalize()?)?;
                let wrapper=service::tool(&local,&configuration,&selected,"cube")?;
                let runtime=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
                let operation=Operation {worker:std::env::current_exe()?,cancelled,source_changed:Arc::new(AtomicBool::new(false)),
                    output:Arc::new(Mutex::new(OutputBuffer::new(1024*1024)?)),timeout:Duration::from_secs(30)};
                runtime.block_on(bkpt_build::cubecli::inspect(&root,&wrapper,&settings,&operation))
            }).await;
            this.update(cx,|this,cx| {
                if generation!=this.generation {return;}
                this.busy=false;this.message=None;
                if revision!=this.tool_revision {this.message=Some("Tool settings changed; inspect again to refresh the report.".into());cx.notify();return;}
                match result {
                    Ok(tools)=> {
                        let mut report=format!("Last inspection · CubeCLI {}\nContext: {}\n",tools.wrapper_version,display_path(&tools.context));
                        let mut summary=format!("Last inspection · CubeCLI {}",tools.wrapper_version);
                        for (role,resolution) in &tools.commands {
                            summary.push_str(&format!("\n{} {}",resolution.bundle.name,resolution.bundle.version));
                            report.push_str(&format!("{role}: {}@{}\n{}\n",resolution.bundle.name,resolution.bundle.version,display_path(Path::new(&resolution.command[0]))));
                            if let Ok(argv)=tools.inspection_command(role) {
                                report.push_str(&format!("Inspect from a terminal: {}{}\n",if cfg!(windows){"& "}else{""},argv.iter().map(|argument|shell_quote(argument)).collect::<Vec<_>>().join(" ")));
                            }
                            report.push_str(&format!("Exported environment: {}\n",resolution.exported.keys().cloned().collect::<Vec<_>>().join(", ")));
                        }
                        for (language,path) in &tools.compilers {report.push_str(&format!("{language}: {}\n",display_path(path)));summary.push_str(&format!("\n{language}: {}",path.file_name().unwrap_or_default().to_string_lossy()));}
                        report.push_str("Tools are resolved again for each build. Inspection does not install or update bundles.");
                        summary.push_str("\nTools are checked again for each build.");
                        this.tool_reports.insert(unit_id,Report{summary,details:report});
                    }
                    Err(error)=>this.error=Some(format!("{error:#}")),
                }
                cx.notify();
            }).log_err();
        }));
        cx.notify();
    }

    pub(super) fn open_build_tools(&self, cx: &mut Context<Self>) {
        if let Some(debugger) = self.debugger.upgrade() {
            debugger.update(cx, |view, cx| view.open_build_tools(cx));
        }
        cx.notify();
    }

    pub(super) fn open_vendor_tools(&self, cx: &mut Context<Self>) {
        if let Some(debugger) = self.debugger.upgrade() {
            debugger.update(cx, |view, cx| view.open_vendor_tools(cx));
        }
        cx.notify();
    }

    pub(super) fn open_tools_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("manage-build-tools").small().outline().label("Manage build tools…")
            .debug_selector(|| "manage-build-tools".into())
            .on_click(cx.listener(|this, _, _, cx| this.open_build_tools(cx)))
    }

    fn verification_card(&self, cx: &mut Context<Self>) -> Div {
        let checked =
            self.validation.checking.is_none() && self.validation.requirements.iter()
                .any(|item| item.field == "verify" && item.complete);
        let status = if checked {
            "The last successful configuration used these tool settings."
        } else {
            "Build runs CMake automatically. To check the toolchain separately, save and configure without compiling firmware."
        };
        native_controls::section("Check build tools (optional)", status, cx).child(
                Button::new("check-build-tools").debug_selector(|| "check-build-tools".into())
                    .small()
                    .primary()
                    .label(if checked {
                        "Check again"
                    } else {
                        "Check build tools"
                    })
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_and_run(Some(false), window, cx)
                    })),
            )
    }

    pub(super) fn build_tools_page(&self, mut view: Div, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let vendor = self.debugger.upgrade().is_some_and(|view| view.read(cx).showing_vendor_tools());
        let id = if vendor { "vendor-tools-page" } else { "build-tools-page" };
        let page = div().id(id).debug_selector(move || id.into())
            .flex_1().min_h_0().overflow_y_scroll()
            .track_scroll(if vendor { &self.vendor_scroll } else { &self.tools_scroll });
        if let Some(error) = &self.error
            && !self.validation.issues.iter().any(|issue| issue.stage == Stage::Tools && issue.message == *error
                && vendor && issue.field == "cube")
        {
            view = view.child(div().text_color(palette.err).child(error.clone()));
        }
        if let Some(message) = &self.message
            && (vendor || message != VERIFIED_MESSAGE)
        {
            view = view.child(div().text_color(palette.text_dim).child(message.clone()));
        }
        let Some(configuration) = self.draft.as_ref().and_then(|project| project.configurations.iter().find(|item| item.id == self.configuration)) else {
            if vendor { return page.child(view).into_any_element(); }
            return page.child(view.child("Build tool overrides apply to managed configurations.")
                .child(self.back_to_build(cx))).into_any_element();
        };
        view = view.child(div().flex().flex_wrap().items_center().gap(sp(8.))
            .child(self.back_to_build(cx))
            .child(Button::new("save-project-tools").small().primary().label("Save project settings")
                .debug_selector(|| "save-project-tools".into())
                .disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.save_and_run(None, window, cx))))
            .when(self.dirty, |row| row.child("Unsaved project changes")))
            .child(self.configuration_choice(palette, cx));
        if vendor {
            return page.child(self.vendor_tools(view, configuration, palette, cx)).into_any_element();
        }
        let managed: Vec<_> = configuration.units.iter().filter(|unit| unit.tool_source.is_some())
            .map(|unit| unit.label.as_str()).collect();
        if managed.is_empty() {
            view = view.child("Local executables · Project paths override IDE defaults. Leave an application override blank to inherit.");
        } else {
            view = view.child(div().flex().flex_wrap().items_center().gap(sp(8.))
                .child(format!("STM32CubeCLI supplies the build tools for {}. Local paths are inactive for these applications.", managed.join(", ")))
                .child(Button::new("manage-vendor-tools").small().label("Change in Vendor CLIs…")
                    .debug_selector(|| "manage-vendor-tools".into())
                    .on_click(cx.listener(|this, _, _, cx| this.open_vendor_tools(cx)))));
        }
        if configuration.units.iter().any(|unit| unit.provider.id == "cmake") {
            view = view.child(self.verification_card(cx));
        }
        for (index, entry) in self.entries.iter().enumerate() {
            if matches!(entry.field, Field::Directory(_)) {
                view = view.child(self.tool_setting_card(index, cx));
            }
        }
        let prefix = format!("{}/", configuration.id);
        let mut entries: Vec<_> = self.entries.iter().enumerate().filter(|(_, entry)| {
            matches!(&entry.field, Field::Tool(key) if !key.starts_with(&prefix)
                && key != "cube"
                && (key != "builder" || !entry.input.read(cx).value().is_empty()))
        }).collect();
        entries.sort_by_key(|(_,entry)| !matches!(&entry.field, Field::Tool(key) if key.starts_with("shared/")));
        for (index, _) in entries { view = view.child(self.scoped_tool(index, cx)); }
        let overrides: Vec<_> = self.entries.iter().enumerate().filter(|(_, entry)| {
            matches!(&entry.field, Field::Tool(key) if key.starts_with(&prefix) && !vendor_override(configuration, key))
        }).collect();
        if overrides.is_empty() { return page.child(view).into_any_element(); }
        let count = overrides.iter().filter(|(_, entry)| !entry.input.read(cx).value().is_empty()).count();
        let expanded = self.show_unit_tools.unwrap_or_else(|| count > 0 || configuration.units.iter().any(|unit|
            unit.provider.id == "external-build" || !unit.hooks.is_empty()));
        view = view.child(Button::new("application-overrides").small().outline()
            .debug_selector(|| "application-overrides".into())
            .label(format!("{} Application overrides ({count})", if expanded { "▾" } else { "▸" }))
            .on_click(cx.listener(move |this, _, _, cx| { this.show_unit_tools = Some(!expanded); cx.notify(); })));
        if expanded {
            for unit in &configuration.units {
                let prefix = format!("{}/{}/", configuration.id, unit.id);
                let cards = overrides.iter().filter(|(_, entry)| matches!(&entry.field, Field::Tool(key) if key.starts_with(&prefix)))
                    .map(|(index, _)| self.scoped_tool(*index, cx)).collect::<Vec<_>>();
                if !cards.is_empty() {
                    view = view.child(native_controls::section(&format!("Tools for {}", unit.label),
                        "These paths apply only to this application.", cx).children(cards));
                }
            }
        }
        page.child(view).into_any_element()
    }

    fn vendor_tools(&self, mut view: Div, configuration: &bkpt_build::Configuration, palette: &Palette, cx: &mut Context<Self>) -> Div {
        view = view.child("Local executables are the default. Saving a vendor CLI path never enables it. Choose an application below and save the project to change its build source.");
        let mut eligible = false;
        for unit in &configuration.units {
            if !matches!(unit.provider.id.as_str(), "cmake" | "native-cmake") { continue; }
            eligible = true;
            let enabled = unit.tool_source.as_ref().is_some_and(|source| source.id == "stm32cube");
            let status = if enabled { "STM32CubeCLI enabled" } else { "Local executables" };
            let action = if enabled { "Use local executables" } else { "Enable STM32CubeCLI" };
            let selector = format!("tool-source-{}-{}", unit.id, !enabled);
            let id = unit.id.clone();
            let mut group = native_controls::section(&unit.label, status, cx)
                .child(Button::new(SharedString::from(selector.clone())).small().outline().label(action)
                    .debug_selector(move || selector.clone()).disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| this.select_tool_source(id.clone(), !enabled, window, cx))));
            if enabled {
                let id = unit.id.clone();
                for issue in self.validation.issues.iter().filter(|issue| issue.unit.as_ref() == Some(&unit.id)
                    && issue.stage == Stage::Tools && issue.field == "cube") {
                    group = group.child(div().text_color(palette.warn).child(issue.message.clone()));
                }
                group = group.child(div().text_color(palette.text_dim)
                    .child("Cube supplies this application's tools. Local paths are kept for switching back."))
                    .child(Button::new(SharedString::from(format!("inspect-cube-{}", unit.id))).small().label("Inspect installed tools").disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| this.inspect_tools(id.clone(), window, cx))));
                if let Some(report) = self.tool_reports.get(&unit.id) {
                    let text = report.details.clone();
                    group = group.child(report.summary.clone()).child(
                        Button::new(SharedString::from(format!("copy-tools-{}", unit.id))).small()
                            .label("Copy tool report").on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                            }));
                }
            }
            view = view.child(group);
        }
        if !eligible {
            view = view.child("This configuration uses an external builder. STM32CubeCLI integration is available for CMake builds.");
        }
        if let Some(index) = self.entries.iter().position(|entry| matches!(&entry.field, Field::Tool(key) if key == "cube")) {
            view = view.child(self.scoped_tool(index, cx));
        }
        for unit in configuration.units.iter().filter(|unit| unit.tool_source.is_some()) {
            let mut group = native_controls::section(&format!("{} · Cube settings", unit.label),
                "Use the project's Cube lock or enter exact CMake and Ninja bundle versions.", cx);
            let override_key = format!("{}/{}/cube", configuration.id, unit.id);
            for (index, entry) in self.entries.iter().enumerate() {
                match &entry.field {
                    Field::Tool(key) if *key == override_key => group = group.child(self.scoped_tool(index, cx)),
                    Field::Cube(id, _) if id == &unit.id => group = group.child(self.tool_setting_card(index, cx)),
                    _ => {}
                }
            }
            view = view.child(group);
        }
        view
    }

    fn back_to_build(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("back-to-build").small().label("Back to Build")
            .debug_selector(|| "back-to-build".into())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(debugger) = this.debugger.upgrade() {
                    debugger.update(cx, |view, cx| view.show_build_workflow(cx));
                }
                cx.notify();
            }))
    }

    fn scoped_tool(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let entry = &self.entries[index];
        let Field::Tool(key) = &entry.field else { return div() };
        let unit = key.strip_prefix(&format!("{}/", self.configuration)).and_then(|tail| tail.split_once('/'));
        let source = if let Some((unit, role)) = unit {
            self.draft.as_ref().and_then(|project| {
                let configuration = project.configurations.iter().find(|item| item.id == self.configuration)?;
                let unit = configuration.units.iter().find(|item| item.id == unit)?;
                unit_default(project, configuration, unit, role)
            })
        } else if matches!(key.as_str(), "compiler_c" | "compiler_cxx" | "builder") { None } else { Some(key.clone()) };
        let selected = entry.input.read(cx).value().trim().to_owned();
        let follows = self.local.as_ref().is_some_and(|local| inherited(local, key) && local.tools.get(key) == Some(&selected));
        let mut card = self.tool_setting_card(index, cx);
        let Some(source) = source else { return card; };
        let status = if follows { "IDE default" } else if selected.is_empty() {
            if unit.is_some() { "No override" } else { "No default selected" }
        }
            else if unit.is_some() { "Application override" } else { "This project" };
        let mut row = div().flex().flex_wrap().items_center().gap(sp(6.)).child(status);
        let input = entry.input.clone();
        let id = key.clone();
        let selector = format!("save-ide-{key}");
        row = row.child(Button::new(SharedString::from(selector.clone())).small().outline()
            .debug_selector(move || selector.clone())
            .label(if follows { "Clear IDE default" } else { "Save as IDE default" })
            .disabled(self.busy || selected.is_empty())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.save_ide_tool(id.clone(), source.clone(), if follows { String::new() } else { selected.clone() }, window, cx)
            })));
        if follows {
            let key = key.clone();
            row = row.child(Button::new(SharedString::from(format!("pin-tool-{index}"))).small()
                .label("Keep for this project").disabled(self.busy)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(map) = this.local.as_mut().and_then(|local| local.extra.get_mut(INHERITED)).and_then(|map| map.as_object_mut()) {
                        map.remove(&key);
                        this.dirty = true;
                        cx.notify();
                    }
                })));
        } else if unit.is_none() && self.ide_tools.contains_key(key) {
            row = row.child(Button::new(SharedString::from(format!("inherit-ide-{index}"))).small()
                .label("Use IDE default").disabled(self.busy).on_click(cx.listener(move |this, _, window, cx| {
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    if this.keep_edits(cx) { this.rebuild_entries(window, cx); }
                    cx.notify();
                })));
        }
        card = card.child(row);
        card
    }

    fn save_ide_tool(&mut self, key: String, source: String, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.trusted(cx) || !self.keep_edits(cx) { return; }
        let generation = self.generation;
        self.busy = true;
        self.error = None;
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move {
                let path = crate::preferences::path();
                bkpt_debug_runtime::app_settings::AppSettings::save_build_tool(&path, &source, &value)?;
                Ok::<_, String>((source, value))
            }).await;
            this.update_in(cx, |this, window, cx| {
                if generation != this.generation { return; }
                this.busy = false;
                match result {
                    Ok((source, value)) => {
                        if value.is_empty() { this.ide_tools.remove(&source); }
                        else { this.ide_tools.insert(source.clone(), value); }
                        if let Some(local) = &mut this.local {
                            // Promoting one application's override cannot replace an explicit
                            // shared project choice that other applications depend on.
                            if source == key || !local.tools.contains_key(&source) || inherited(local, &source) {
                                local.tools.remove(&key);
                            }
                        }
                        this.dirty = true;
                        this.outputs_stale = true;
                        this.message = Some("IDE default updated. Save project settings to keep this project following it.".into());
                        this.rebuild_entries(window, cx);
                        this.refresh_readiness(cx);
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            }).log_err();
        }));
        cx.notify();
    }

    fn tool_setting_card(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let entry = &self.entries[index];
        let p = current_palette(cx);
        let selected = entry.input.read(cx).value().to_string();
        let mut title = entry
            .label
            .split_once(" · ")
            .map(|(_, label)| label)
            .unwrap_or(&entry.label)
            .to_owned();
        let mut description = String::new();
        let mut inherited_key = None;
        if let Field::Tool(key) = &entry.field {
            let role = key.rsplit('/').next().unwrap_or(key);
            let vendor_path = key == "cube" || role == "cube" && self.draft.as_ref().is_some_and(|project|
                project.configurations.iter().any(|config| vendor_override(config, key)));
            title = match role {
                "cmake" => "CMake",
                "ninja" => "Ninja",
                "cube" if vendor_path => "STM32CubeCLI",
                "builder" => "Original build tool",
                "compiler_c" => "C / assembly compiler",
                "compiler_cxx" => "C++ compiler",
                _ => &entry.label,
            }
            .into();
            if key.starts_with(&format!("{}/", self.configuration)) {
                if role.starts_with("compiler_") {
                    let unit_id = key.split('/').nth(1);
                    inherited_key = self.draft.as_ref().and_then(|project| {
                        let unit = project
                            .configurations
                            .iter()
                            .find(|configuration| configuration.id == self.configuration)?
                            .units
                            .iter()
                            .find(|unit| {
                                Some(unit.id.as_str()) == unit_id
                                    && unit.provider.id == "native-cmake"
                            })?;
                        let core = project.processors.iter().find(|core| {
                            unit.extra
                                .get("bkptImage")
                                .is_some_and(|image| image["coreRole"] == core.id)
                        })?;
                        Some(format!("shared/{}/{role}", core.architecture))
                    });
                    description = "Optional override. The project’s toolchain file has final authority over the compiler.".into();
                } else {
                    if (role != "cube" || vendor_path) && self
                        .entries
                        .iter()
                        .any(|entry| matches!(&entry.field, Field::Tool(key) if key == role))
                    {
                        inherited_key = Some(role.to_owned());
                        description = "Leave the override path empty to use Shared tools.".into();
                    } else {
                        description = "Choose the executable for this build unit.".into();
                    }
                }
            } else {
                description = "Shared default. Build units can override this executable in their own cards below.".into();
                if role.starts_with("compiler_") {
                    title = entry.label.clone();
                    description = if key.starts_with("shared/") {
                        "CMake presets can find tools in this directory. A compiler override applies only to the selected application."
                    } else {
                        "Legacy compiler paths are not shared automatically. Move this path to the intended units and clear it here."
                    }.into();
                }
            }
        } else if matches!(entry.field, Field::Directory(_)) {
            title = "Build output folder".into();
            description = "Build results and cached build settings go here. Each configuration has its own folder on this computer.".into();
        }
        let inherited = inherited_key
            .as_ref()
            .and_then(|key| {
                self.entries
                    .iter()
                    .find(|entry| matches!(&entry.field, Field::Tool(id) if id == key))
            })
            .map(|entry| entry.input.read(cx).value().to_string())
            .filter(|value| !value.is_empty());
        let mut card = native_controls::section(&title, &description, cx);
        if let Field::Tool(key) = &entry.field {
            for issue in self
                .validation
                .issues
                .iter()
                .filter(|issue| issue.stage == Stage::Tools && issue.field == *key && key != "cube")
            {
                card = card
                    .border_color(p.err)
                    .child(div().text_color(p.err).child(issue.message.clone()));
            }
        }
        if inherited_key.is_some() {
            card = card.child(div().text_color(if selected.is_empty() { p.accent } else { p.text_dim }).child(if selected.is_empty() {
                inherited.as_ref().map(|path| format!("Using shared default: {path}")).unwrap_or_else(|| "No shared default selected. Choose one above or set an override here.".into())
            } else { "Using an override for this build unit.".into() }));
            card = card.child(
                div()
                    .text_color(p.text_dim)
                    .child("Override path (optional)"),
            );
        }
        card = card.child(Input::new(&entry.input).disabled(self.busy));
        let mut actions = div().flex().flex_wrap().gap(sp(6.));
        if let Some(directory) = entry.directory {
            let input = entry.input.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!("browse-build-{index}")))
                    .small()
                    .label("Browse…")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.browse(input.clone(), directory, window, cx)
                    })),
            );
        }
        if inherited_key.is_some() {
            let input = entry.input.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!("inherit-tool-{index}")))
                    .small()
                    .label("Use shared default")
                    .when(selected.is_empty(), |button| button.primary())
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.busy {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                    })),
            );
        }
        if matches!(entry.field, Field::Directory(_)) {
            let input = entry.input.clone();
            actions = actions.child(
                Button::new(SharedString::from(format!("reveal-build-{index}")))
                    .small()
                    .label("Show output folder")
                    .on_click(move |_, _, cx| {
                        cx.reveal_path(&PathBuf::from(input.read(cx).value().as_str()))
                    }),
            );
        }
        card = card.child(actions);
        if let Field::Directory(unit) = &entry.field {
            card = card.child(self.folder_actions(unit, &selected, cx));
        }
        if let Field::Tool(key) = &entry.field
            && let Some(role) = key.rsplit('/').next()
            && let Some(candidates) = self.proposals.get(if role == "builder" {
                if self.draft.as_ref().and_then(|project| project.configurations.iter().find(|config| config.id == self.configuration))
                    .and_then(|config| config.units.iter().find(|unit| Some(unit.id.as_str()) == key.split('/').nth(1)))
                    .is_some_and(|unit| unit.provider.settings.get("kind").is_some_and(|kind| kind == "stm32cubeide")) { "cubeide" } else { "make" }
            } else { role })
        {
            if !candidates.is_empty() {
                let choices: Vec<_> = candidates.iter().take(128).map(|path| path.display().to_string()).collect();
                let input = entry.input.clone();
                card = card.child(Button::new(SharedString::from(format!("detected-tool-{index}")))
                    .small().outline().label("Detected installations").dropdown_caret(true)
                    .disabled(self.busy)
                    .dropdown_menu(move |mut menu, _, _| {
                        for value in &choices {
                            let input = input.clone();
                            let value = value.clone();
                            menu = menu.item(PopupMenuItem::new(value.clone()).checked(selected == value)
                                .on_click(move |_, window, cx| {
                                    input.update(cx, |input, cx| input.set_value(value.clone(), window, cx));
                                }));
                        }
                        menu
                    }));
            }
        }
        card
    }
}

fn shell_quote(value: &str) -> String {
    if cfg!(windows) {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub(super) fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix("\\\\?\\").unwrap_or(&text).to_owned()
}

pub(super) fn edit(unit: &mut BuildUnit, key: &str, value: &str) -> Result<()> {
    let provider = unit
        .tool_source
        .as_mut()
        .context("Tool source was removed")?;
    if key == "context" {
        provider
            .settings
            .insert("contextRoot".into(), serde_json::json!(value));
        return Ok(());
    }
    let (object, field) = if matches!(key, "cmake" | "ninja") {
        ("commands", "version")
    } else {
        ("compilers", key)
    };
    let entries = provider
        .settings
        .entry(object)
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("Tool source fields must be an object")?;
    let entries = if object == "commands" {
        entries
            .entry(key)
            .or_insert_with(|| serde_json::json!({"name":key}))
            .as_object_mut()
            .context("Cube command must be an object")?
    } else {
        entries
    };
    if value.is_empty() {
        entries.remove(field);
    } else {
        entries.insert(field.into(), serde_json::json!(value));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{apply_defaults, new_local, service, INHERITED};
    use anyhow::Result;
    use bkpt_build::ImageBinding;
    use std::collections::BTreeMap;

    #[test]
    fn a_cube_path_is_inert_until_the_application_opts_in() -> Result<()> {
        let mut project = service::new_cmake_project("Firmware", "arm")?;
        let mut local = new_local(&project);
        let root = tempfile::tempdir()?;
        local.tools.insert("cube".into(), std::env::current_exe()?.display().to_string());
        let configuration = &mut project.configurations[0];
        let unit = &mut configuration.units[0];
        let inspect = |unit: &super::BuildUnit| super::super::readiness::inspect_imported(unit, &local, root.path(), &configuration.id);
        assert!(inspect(unit).iter().all(|issue| issue.field != "cube"));
        let key = format!("{}/{}/cube", configuration.id, unit.id);
        let hook = format!("{}/{}/hook/cube", configuration.id, unit.id);
        unit.tool_source = Some(serde_json::from_value(serde_json::json!({
            "id": "stm32cube", "schemaVersion": 1,
            "settings": {"contextRoot": ".", "commands": {"cmake": {"name": "cmake"}, "ninja": {"name": "ninja"}}}
        }))?);
        assert!(inspect(unit).iter().any(|issue| issue.field == "cube" && issue.message.contains("bundle versions")));
        super::edit(unit, "cmake", "4.0.1")?;
        assert!(inspect(unit).iter().any(|issue| issue.field == "cube"));
        super::edit(unit, "ninja", "1.12.1")?;
        assert!(inspect(unit).iter().all(|issue| issue.field != "cube"));
        let source = unit.tool_source.as_ref().unwrap();
        assert!(bkpt_build::cubecli::is_dependency_file(std::path::Path::new(".settings/bundles-lock.store.json"), source));
        assert!(!bkpt_build::cubecli::is_dependency_file(std::path::Path::new("other/.settings/bundles-lock.store.json"), source));
        assert!(super::vendor_override(configuration, &key));
        assert!(!super::vendor_override(configuration, &hook));
        configuration.units[0].tool_source = None;
        assert!(inspect(&configuration.units[0]).iter().all(|issue| issue.field != "cube"));
        assert!(!super::vendor_override(configuration, &key));
        Ok(())
    }

    #[test]
    fn defaults_follow_the_architecture_and_preserve_project_and_unit_overrides() -> Result<()> {
        let mut project = service::new_cmake_project("Firmware", "arm")?;
        let mut local = new_local(&project);
        let config = &mut project.configurations[0];
        config.images.push(ImageBinding {
            image: project.images[0].key.clone(), unit: "main".into(), artifact: "app".into(), extra: Default::default(),
        });
        let mut second = config.units[0].clone();
        second.id = "peer".into();
        second.provider.id = "native-cmake".into();
        second.extra.insert("bkptImage".into(), serde_json::json!({"coreRole":"cpu", "imageId":"peer"}));
        config.units.push(second);
        let compiler = "shared/arm/compiler_c";
        let mut defaults = BTreeMap::from([
            (compiler.into(), "first".into()),
            ("shared/riscv/compiler_c".into(), "other".into()),
            ("cmake".into(), "system".into()),
        ]);
        local.tools.insert("cmake".into(), "project".into());
        local.tools.insert("default/peer/compiler_c".into(), "peer-only".into());
        apply_defaults(&project, &mut local, &defaults);
        assert_eq!(local.tools["default/main/compiler_c"], "first");
        assert!(!local.tools.contains_key("shared/riscv/compiler_c"));
        let mut reopened = serde_json::from_value(serde_json::to_value(&local)?)?;
        defaults.insert(compiler.into(), "second".into());
        apply_defaults(&project, &mut reopened, &defaults);
        assert!(!super::same_build_tools(&local, &reopened));
        let mut dormant = local.clone();
        dormant.tools.insert("cube".into(), "different".into());
        assert!(super::same_build_tools(&local, &dormant));
        let effective = service::effective_tools(&project, &reopened);
        assert_eq!(effective.tools["default/peer/compiler_c"], "peer-only");
        assert_eq!(effective.tools["default/main/compiler_c"], "second");
        assert_eq!(effective.tools["cmake"], "project");
        reopened.tools.insert(compiler.into(), "edited".into());
        apply_defaults(&project, &mut reopened, &defaults);
        assert_eq!(reopened.tools[compiler], "edited");
        assert!(!reopened.tools.contains_key("default/main/compiler_c"));
        assert_eq!(service::effective_tools(&project, &reopened).tools["default/peer/compiler_c"], "peer-only");
        apply_defaults(&project, &mut reopened, &BTreeMap::new());
        assert_eq!(reopened.tools[compiler], "edited");
        assert!(!reopened.tools.contains_key("default/main/compiler_c"));
        assert!(!reopened.extra.contains_key(INHERITED));
        Ok(())
    }
}
