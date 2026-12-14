// SPDX-License-Identifier: GPL-3.0-or-later
//! Registering MCU simulators on this computer and choosing what a simulated
//! target runs. A registration is an application preference, like a tool path;
//! the MCU model belongs to the project.
use crate::{DebugEvent, DebugWorkspace, workspace::{button, checkbox}};
use bkpt_debug_runtime::{
    Command,
    app_settings::{AppSettings, SimulatorInstance},
    config::Setup,
    simulator::{Inspection, Provider, ProviderList},
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::Button,
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    select::{SearchableVec, Select, SelectEvent, SelectState},
    tooltip::Tooltip,
};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use util::ResultExt;
use va_gpui_kit::theme::{Palette, current_palette, sp};

#[cfg(test)]
mod tests;

type Inspections = BTreeMap<String, Result<Arc<Inspection>, String>>;

#[derive(IntoElement)]
struct McuPicker {
    workspace: WeakEntity<DebugWorkspace>,
    instance: String,
    inspection: Arc<Inspection>,
    current: Option<String>,
    idle: bool,
}

impl RenderOnce for McuPicker {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = SharedString::from(format!("simulator-mcu-{}-{:p}-{:?}", self.instance, Arc::as_ptr(&self.inspection), self.current));
        let placeholder = self.current.clone().unwrap_or_else(|| "Choose the MCU model".into());
        let cached = window.use_keyed_state(key, cx, |window, cx| {
            let models: Vec<_> = self.inspection.models.iter().map(|m| m.model.clone()).collect();
            let index = models.iter().position(|m| Some(m) == self.current.as_ref()).map(gpui_component::IndexPath::new);
            let picker = cx.new(|cx| SelectState::new(SearchableVec::new(models), index, window, cx).searchable(true));
            let owner = self.workspace;
            let instance = self.instance;
            let events = cx.subscribe(&picker, move |_, _, event, cx| {
                if let SelectEvent::Confirm(Some(model)) = event {
                    let _ = owner.update(cx, |ws, cx| {
                        let matches_target = ws.live.setup.as_ref().is_some_and(|setup| setup.uses_simulator() && setup.local.hardware.simulator == instance);
                        if matches_target {
                            if let Err(reason) = ws.set_simulator_mcu(model, cx) { ws.live.snapshot.record_error(reason); cx.notify(); }
                        }
                    });
                }
            });
            (picker, events, self.inspection)
        });
        div().id("simulator-mcu").debug_selector(|| "simulator-mcu".into())
            .child(Select::new(&cached.read(cx).0).small().disabled(!self.idle)
                .placeholder(placeholder).search_placeholder("Filter MCU models…"))
    }
}

pub(crate) enum SimulatorsEvent {
    /// The registrations were written; the workspace refreshes its setup and
    /// then checks the registration just added or edited, if any.
    Saved(AppSettings, Option<SimulatorInstance>),
    LoadProviders,
    Inspect(SimulatorInstance),
    Select(String),
    OpenExternalTools,
}

pub(crate) struct SimulatorsView {
    path: PathBuf,
    pub saved: Vec<SimulatorInstance>,
    root: Option<PathBuf>,
    versions: BTreeMap<String, String>,
    local_ids: std::collections::BTreeSet<String>,
    project_only: bool,
    providers: Option<Arc<ProviderList>>,
    inspections: Inspections,
    busy: Option<String>,
    provider: Option<String>,
    label: Option<Entity<InputState>>,
    executable: Option<Entity<InputState>>,
    /// One field per environment variable the chosen provider documents.
    environment: Vec<(String, String, bool, Entity<InputState>)>,
    /// The registration the form edits in place; `None` while adding one.
    editing: Option<String>,
    /// Once a simulator is registered the add form stays folded until asked
    /// for, so its empty fields do not read as the saved registration's.
    adding: bool,
    /// Where the Toolkit was found, or why not; providers come from it.
    toolkit: Option<Result<PathBuf, String>>,
    saving: bool,
    error: Option<String>,
}
impl EventEmitter<SimulatorsEvent> for SimulatorsView {}

impl SimulatorsView {
    fn new(path: PathBuf, saved: Vec<SimulatorInstance>) -> Self {
        Self {
            path,
            saved,
            root: None,
            versions: Default::default(),
            local_ids: Default::default(),
            project_only: false,
            providers: None,
            inspections: BTreeMap::new(),
            busy: None,
            provider: None,
            label: None,
            executable: None,
            environment: Vec::new(),
            editing: None,
            adding: false,
            toolkit: None,
            saving: false,
            error: None,
        }
    }

    pub(crate) fn has_unsaved_edits(&self) -> bool {
        self.saving || self.editing.is_some() || self.provider.is_some()
    }

    pub(crate) fn set_toolkit(&mut self, toolkit: Option<Result<PathBuf, String>>, cx: &mut Context<Self>) {
        if self.toolkit != toolkit {
            self.toolkit = toolkit;
            cx.notify();
        }
    }

    /// Mirror the parts of the debug snapshot this view shows; a no-op when
    /// nothing it shows changed, since snapshots arrive on every target event.
    pub(crate) fn sync(
        &mut self,
        providers: &Option<Arc<ProviderList>>,
        inspections: &Inspections,
        busy: &Option<String>,
        cx: &mut Context<Self>,
    ) {
        let same_providers = match (&self.providers, providers) {
            (Some(mine), Some(theirs)) => Arc::ptr_eq(mine, theirs),
            (None, None) => true,
            _ => false,
        };
        let same_inspections = self.inspections.len() == inspections.len()
            && self.inspections.iter().all(|(id, mine)| match (mine, inspections.get(id)) {
                (Ok(mine), Some(Ok(theirs))) => Arc::ptr_eq(mine, theirs),
                (Err(mine), Some(Err(theirs))) => mine == theirs,
                _ => false,
            });
        if same_providers && same_inspections && &self.busy == busy {
            return;
        }
        self.providers = providers.clone();
        self.inspections = inspections.clone();
        self.busy = busy.clone();
        cx.notify();
    }

    fn provider(&self) -> Option<&Provider> {
        let id = self.provider.as_deref()?;
        self.providers
            .as_ref()?
            .providers
            .iter()
            .find(|provider| provider.id == id)
    }

    fn provider_name(&self, id: &str) -> String {
        self.providers
            .as_ref()
            .and_then(|list| list.providers.iter().find(|provider| provider.id == id))
            .map(|provider| provider.name.clone())
            .unwrap_or_else(|| id.to_owned())
    }

    fn executable_name(&self) -> Option<String> {
        self.provider().map(|provider| provider.executable_name.clone())
    }

    fn inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Entity<InputState>) {
        let placeholder = match self.executable_name() {
            Some(name) => format!("Full path to {name}"),
            None => "Full path to the simulator executable".to_owned(),
        };
        let label = self
            .label
            .get_or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder("Name shown in the target menu"))
            })
            .clone();
        let executable = self
            .executable
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder)))
            .clone();
        (label, executable)
    }

    fn set_provider(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.provider.as_deref() == Some(id.as_str()) {
            return;
        }
        self.provider = Some(id);
        let Some(provider) = self.provider().cloned() else {
            self.environment.clear();
            cx.notify();
            return;
        };
        // The IDE's own environment is a reasonable first guess for a variable the
        // user already exports in a shell; a GUI launch usually lacks it.
        self.environment = provider
            .environment
            .iter()
            .map(|hint| {
                let current = std::env::var(&hint.name).unwrap_or_default();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(current)
                        .placeholder(if hint.required { "Required" } else { "Optional" })
                });
                (hint.name.clone(), hint.purpose.clone(), hint.required, input)
            })
            .collect();
        let (label, _) = self.inputs(window, cx);
        if label.read(cx).value().trim().is_empty() {
            label.update(cx, |input, cx| input.set_value(provider.name.clone(), window, cx));
        }
        self.error = None;
        cx.notify();
    }

    /// Load a registration into the form so its saved name, path and
    /// environment can be changed in place; its id, which projects refer to,
    /// stays.
    fn edit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(instance) = self.saved.iter().find(|simulator| simulator.id == id).cloned() else {
            return;
        };
        self.clear_form(cx);
        self.project_only = self.local_ids.contains(id);
        self.provider = Some(instance.provider.clone());
        let mut fields: Vec<(String, String, bool)> = self
            .provider()
            .map(|provider| {
                provider
                    .environment
                    .iter()
                    .map(|hint| (hint.name.clone(), hint.purpose.clone(), hint.required))
                    .collect()
            })
            .unwrap_or_default();
        // A saved variable stays editable when the provider no longer documents
        // it, or before Toolkit has listed providers.
        for name in instance.env.keys() {
            if !fields.iter().any(|(known, ..)| known == name) {
                fields.push((name.clone(), String::new(), false));
            }
        }
        self.environment = fields
            .into_iter()
            .map(|(name, purpose, required)| {
                let value = instance.env.get(&name).cloned().unwrap_or_default();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(value)
                        .placeholder(if required { "Required" } else { "Optional" })
                });
                (name, purpose, required, input)
            })
            .collect();
        let (label, executable) = self.inputs(window, cx);
        label.update(cx, |input, cx| input.set_value(instance.label.clone(), window, cx));
        executable.update(cx, |input, cx| {
            input.set_value(instance.executable.display().to_string(), window, cx)
        });
        self.editing = Some(instance.id);
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let (_, input) = self.inputs(window, cx);
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose the simulator executable".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                if let Some(path) = paths.first() {
                    this.update_in(cx, |_, window, cx| {
                        input.update(cx, |input, cx| {
                            input.set_value(path.display().to_string(), window, cx)
                        })
                    })
                    .log_err();
                }
            }
        })
        .detach();
    }

    /// Add the form's simulator, or save the registration being edited.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let editing = match &self.editing {
            Some(id) => match self.saved.iter().find(|simulator| &simulator.id == id) {
                Some(instance) => Some(instance.id.clone()),
                None => {
                    self.clear_form(cx);
                    return;
                }
            },
            None => None,
        };
        let Some(provider_id) = self.provider.clone() else {
            self.error = Some("Choose the simulator's provider first".into());
            cx.notify();
            return;
        };
        let provider_name = self.provider_name(&provider_id);
        let executable_name = self
            .executable_name()
            .unwrap_or_else(|| "the simulator executable".to_owned());
        let (label, executable) = self.inputs(window, cx);
        let label = label.read(cx).value().trim().to_owned();
        let label = if label.is_empty() { provider_name.clone() } else { label };
        let executable = expand_home(executable.read(cx).value().trim());
        if executable.as_os_str().is_empty() {
            self.error = Some(format!("Choose the full path to {executable_name}"));
            cx.notify();
            return;
        }
        let environment = self
            .environment
            .iter()
            .filter_map(|(name, _, _, input)| {
                let value = input.read(cx).value().trim().to_owned();
                (!value.is_empty()).then(|| (name.clone(), value))
            })
            .collect::<BTreeMap<_, _>>();
        if let Some((name, ..)) = self
            .environment
            .iter()
            .find(|(name, _, required, _)| *required && !environment.contains_key(name))
        {
            self.error = Some(format!("{name} is required by {provider_name}"));
            cx.notify();
            return;
        }
        let id = editing.unwrap_or_else(|| unique_id(&label, &self.saved));
        let instance = SimulatorInstance { id: id.clone(), provider: provider_id, label, executable, env: environment };
        self.save(id, Some(instance), self.project_only, cx);
    }

    fn remove(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.saving { return; }
        if self.editing.as_deref() == Some(id) { self.clear_form(cx); }
        self.save(id.into(), None, self.local_ids.contains(id), cx);
    }

    fn save(&mut self, id: String, instance: Option<SimulatorInstance>, project: bool, cx: &mut Context<Self>) {
        let versions = self.versions.clone();
        let submitted = instance.as_ref().map(|item| item.id.clone());
        let path = self.path.clone();
        let root = self.root.clone();
        self.saving = true;
        self.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { AppSettings::save_reviewed_simulator(&path, root.as_deref(), project, &id, instance, Some(&versions))
                    .map(|settings| settings.for_project(root.as_deref())) })
                .await;
            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(settings) => {
                        this.versions = settings.project_tool_versions.clone();
                        this.local_ids = this.root.as_ref().and_then(|root| settings.project_tools.get(root))
                            .map(|tools| tools.simulators.iter().map(|item| item.id.clone()).collect()).unwrap_or_default();
                        this.saved = settings.simulators.clone();
                        // The saved form, as resolved on save (Windows adds .exe).
                        let check = submitted.and_then(|id| this.saved.iter().find(|simulator| simulator.id == id).cloned());
                        if check.is_some() {
                            this.clear_form(cx);
                        }
                        cx.emit(SimulatorsEvent::Saved(settings, check));
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    /// Inputs need a window to change; dropping them recreates them empty on
    /// the next render.
    fn clear_form(&mut self, cx: &mut Context<Self>) {
        self.project_only = false;
        self.label = None;
        self.executable = None;
        self.environment.clear();
        self.provider = None;
        self.editing = None;
        self.adding = false;
        self.error = None;
        cx.notify();
    }

    fn title(&self, simulator: &SimulatorInstance) -> String {
        let provider = self.provider_name(&simulator.provider);
        if provider == simulator.label {
            provider
        } else {
            format!("{} · {provider}", simulator.label)
        }
    }

    fn registered(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col().gap(sp(6.));
        if self.saved.is_empty() {
            return list.child(div().text_color(p.text_dim).child("No simulator is registered on this computer yet."));
        }
        for simulator in self.saved.clone() {
            if self.editing.as_deref() == Some(simulator.id.as_str()) {
                list = list.child(self.edit_card(&simulator, p, window, cx));
                continue;
            }
            let id = simulator.id.clone();
            let checking = self
                .busy
                .as_deref()
                .is_some_and(|busy| busy == format!("Checking {}", simulator.label));
            let mut actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(sp(6.))
                .child(button(SharedString::from(format!("simulator-use-{id}")), "Use as target", p).on_click({
                    let id = id.clone();
                    cx.listener(move |_, _, _, cx| cx.emit(SimulatorsEvent::Select(id.clone())))
                }))
                .child(
                    button(
                        SharedString::from(format!("simulator-check-{id}")),
                        if checking { "Checking…" } else { "Check" },
                        p,
                    )
                    .on_click({
                        let simulator = simulator.clone();
                        cx.listener(move |this, _, _, cx| {
                            if this.busy.is_none() {
                                cx.emit(SimulatorsEvent::Inspect(simulator.clone()));
                            }
                        })
                    }),
                );
            if self.editing.is_none() {
                actions = actions.child(button(SharedString::from(format!("simulator-edit-{id}")), "Edit", p).on_click({
                    let id = id.clone();
                    cx.listener(move |this, _, window, cx| this.edit(&id, window, cx))
                }));
            }
            actions = actions.child(button(SharedString::from(format!("simulator-remove-{id}")), "Remove", p).on_click({
                let id = id.clone();
                cx.listener(move |this, _, _, cx| this.remove(&id, cx))
            }));
            let mut row = div()
                .flex()
                .flex_col()
                .gap(sp(4.))
                .p(sp(6.))
                .rounded(sp(4.))
                .bg(p.surface)
                .child(div().font_weight(FontWeight::SEMIBOLD).child(self.title(&simulator)))
                .child(if self.local_ids.contains(&id) { "This project" } else { "IDE default" })
                .child(actions)
                .child(saved_setting(
                    "Executable",
                    SharedString::from(format!("simulator-path-{id}")),
                    simulator.executable.display().to_string(),
                    p,
                ));
            for (name, value) in &simulator.env {
                row = row.child(saved_setting(
                    name.clone(),
                    SharedString::from(format!("simulator-env-{id}-{name}")),
                    value.clone(),
                    p,
                ));
            }
            let provider = self.providers.as_ref().and_then(|list| list.providers.iter().find(|provider| provider.id == simulator.provider));
            row = inspection_lines(row, current_inspection(&self.inspections, &simulator), provider, &format!("instance-{id}"), p);
            list = list.child(row);
        }
        list
    }

    fn edit_card(
        &mut self,
        simulator: &SimulatorInstance,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let saving = self.saving;
        let fields = self.fields(p, window, cx);
        div()
            .flex()
            .flex_col()
            .gap(sp(6.))
            .p(sp(6.))
            .rounded(sp(4.))
            .bg(p.surface)
            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("Edit {}", self.title(simulator))))
            .child(fields)
            .when_some(self.error.clone(), |card, error| {
                card.child(div().text_color(p.err).child(error))
                    .children(self.provider().and_then(|provider| provider_link(provider, "edit-registration", p)))
            })
            .child(
                div()
                    .flex()
                    .gap(sp(6.))
                    .child(
                        button("simulator-save", if saving { "Saving…" } else { "Save and check" }, p)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    )
                    .child(button("simulator-cancel-edit", "Cancel", p).on_click(cx.listener(|this, _, _, cx| {
                        if !this.saving {
                            this.clear_form(cx);
                        }
                    }))),
            )
    }

    /// Name, executable and environment inputs, shared by adding and editing.
    fn fields(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (label, executable) = self.inputs(window, cx);
        let saving = self.saving;
        let heading = match self.executable_name() {
            Some(name) => format!("Executable ({name})"),
            None => "Executable".to_owned(),
        };
        let mut form = div()
            .flex()
            .flex_col()
            .gap(sp(6.))
            .child(checkbox("simulator-project", if self.project_only { "This project only" } else { "This project only (off saves the IDE default)" }, self.project_only, p)
                .disabled(saving || self.root.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.saving && this.root.is_some() { this.project_only = !this.project_only; cx.notify(); }
                })))
            .child("Name")
            .child(Input::new(&label).disabled(saving))
            .child(heading)
            .child(
                div()
                    .flex()
                    .gap(sp(8.))
                    .child(div().flex_1().min_w_0().child(Input::new(&executable).disabled(saving)))
                    .child(button("simulator-browse", "Browse…", p).on_click(
                        cx.listener(|this, _, window, cx| this.browse(window, cx)),
                    )),
            );
        for (name, purpose, required, input) in &self.environment {
            form = form
                .child(div().flex().gap(sp(6.)).child(name.clone()).when(!required, |row| {
                    row.child(div().text_color(p.text_dim).child("(optional)"))
                }))
                .when(!purpose.is_empty(), |form| form.child(div().text_color(p.text_dim).child(purpose.clone())))
                .child(Input::new(input).disabled(saving));
        }
        form
    }

    fn add_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = current_palette(cx);
        let mut form = div().flex().flex_col().gap(sp(6.));
        let Some(providers) = self.providers.clone() else {
            if let Some(Err(error)) = &self.toolkit {
                return form
                    .child(div().text_color(p.warn).child(
                        "The Toolkit lists the simulator vendors it can run, and Studio has not found it yet. Set it under BKPT Tools, then load the providers here.",
                    ))
                    .child(div().text_color(p.text_dim).child(error.clone()))
                    .child(div().flex().child(button("simulator-open-tools", "Open BKPT Tools", &p).on_click(
                        cx.listener(|_, _, _, cx| cx.emit(SimulatorsEvent::OpenExternalTools)),
                    )));
            }
            let loading = self.busy.as_deref() == Some("Listing simulator providers");
            return form
                .child(div().text_color(p.text_dim).child("Toolkit lists the simulator vendors it knows how to run."))
                .child(
                    button("simulator-load-providers", if loading { "Loading…" } else { "Load providers" }, &p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.busy.is_none() {
                                cx.emit(SimulatorsEvent::LoadProviders);
                            }
                        })),
                );
        };
        let chosen = self.provider().map(|provider| provider.name.clone());
        let choices: Vec<(String, String, String)> = providers
            .providers
            .iter()
            .map(|provider| (provider.id.clone(), provider.name.clone(), provider.vendor.clone()))
            .collect();
        let weak = cx.weak_entity();
        let provider_id = self.provider.clone();
        form = form.child(
            div().flex().items_center().gap(sp(8.)).child("Provider").child(
                Button::new("simulator-provider")
                    .small()
                    .outline()
                    .label(chosen.clone().unwrap_or_else(|| "Choose a provider".into()))
                    .dropdown_caret(true)
                    .disabled(choices.is_empty())
                    .dropdown_menu(move |mut menu, _, _| {
                        for (id, name, vendor) in &choices {
                            let weak = weak.clone();
                            let id = id.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("{name} · {vendor}"))
                                    .checked(provider_id.as_deref() == Some(id.as_str()))
                                    .on_click(move |_, window, cx| {
                                        weak.update(cx, |this, cx| this.set_provider(id.clone(), window, cx))
                                            .log_err();
                                    }),
                            );
                        }
                        menu
                    }),
            ),
        );
        if providers.providers.is_empty() {
            form = form.child(div().text_color(p.warn).child("This Toolkit ships no simulator provider."));
        }
        for rejected in &providers.rejected {
            form = form.child(div().text_color(p.warn).child(format!(
                "Provider descriptor {} was rejected: {}",
                rejected.path.display(),
                rejected.reason
            )));
        }
        let cancel = (self.provider.is_some() || !self.saved.is_empty()).then(|| {
            button("simulator-cancel-add", "Cancel", &p).on_click(cx.listener(|this, _, _, cx| {
                if !this.saving {
                    this.clear_form(cx);
                }
            }))
        });
        let Some(provider) = self.provider().cloned() else {
            return form.child(div().flex().children(cancel));
        };
        for note in provider.notes.values() {
            form = form.child(div().text_color(p.text_dim).child(note.clone()));
        }
        form = form.children(provider_link(&provider, "registration", &p));
        let saving = self.saving;
        form.child(self.fields(&p, window, cx)).child(
            div()
                .flex()
                .gap(sp(6.))
                .child(
                    button("simulator-add", if saving { "Saving…" } else { "Save and check" }, &p)
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                )
                .children(cancel),
        )
    }
}

impl Render for SimulatorsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let registered = self.registered(&p, window, cx);
        let editing = self.editing.is_some();
        let add = if editing {
            None
        } else if self.saved.is_empty() || self.adding {
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(sp(10.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Add a simulator"))
                    .child(self.add_form(window, cx)),
            )
        } else {
            Some(div().flex().child(button("simulator-add-another", "Add another simulator", &p).on_click(
                cx.listener(|this, _, _, cx| {
                    this.adding = true;
                    this.error = None;
                    cx.notify();
                }),
            )))
        };
        div()
            .id("simulators-section")
            .debug_selector(|| "simulators-section".into())
            .flex()
            .flex_col()
            .gap(sp(10.))
            .text_size(sp(11.5))
            .text_color(p.text)
            .child(div().text_color(p.text_dim).child(
                "Simulators run firmware without a board. Register the ones installed on this computer here, then pick one as the debug target from the target menu. Executable paths stay out of project files.",
            ))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Registered simulators"))
            .child(registered)
            .children(add)
            .when_some(self.error.clone().filter(|_| !editing), |body, error| {
                body.child(div().text_color(p.err).child(error))
            })
    }
}

/// A registration's stored setting, its name over its value, with the full
/// value in a tooltip when it is cut short.
fn saved_setting(name: impl Into<SharedString>, id: SharedString, value: String, p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(div().text_color(p.text_dim).child(name.into()))
        .child(
            div()
                .id(id)
                .truncate()
                .child(value.clone())
                .tooltip(move |window, cx| Tooltip::new(value.clone()).build(window, cx)),
        )
}

/// The check of a registration as it is now: one made before its executable
/// was changed describes another file.
fn current_inspection<'a>(
    inspections: &'a Inspections,
    instance: &SimulatorInstance,
) -> Option<&'a Result<Arc<Inspection>, String>> {
    inspections.get(&instance.id).filter(|inspection| match inspection {
        Ok(inspection) => !instance.executable.is_absolute() || inspection.executable == instance.executable,
        Err(_) => true,
    })
}

/// What a check found, under the registration it checked.
fn provider_link(provider: &Provider, owner: &str, p: &Palette) -> Option<impl IntoElement + use<>> {
    let url = provider.docs.as_ref()?.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) { return None; }
    let url = url.to_owned();
    Some(button(SharedString::from(format!("simulator-docs-{owner}")), format!("{} installation guide", provider.name), p)
        .on_click(move |_, _, cx| cx.open_url(&url)))
}

fn check_impact(provider: &Provider, inspection: Option<&Inspection>) -> String {
    let problems = inspection.map(|i| i.problems.as_slice()).unwrap_or_default();
    let blocks_launch = problems.iter().any(|p| matches!(p.code.as_str(),
        "platform_wsl2" | "platform_unsupported" | "executable_missing" | "environment_missing"));
    // An incomplete model list affects discovery. It does not prove that a saved target cannot run.
    if !problems.is_empty() && problems.iter().all(|p| p.code.starts_with("models_")) {
        return "MCU discovery is incomplete. Check the executable and run Check again to refresh the list.".into();
    }
    let features = provider.capabilities.iter().map(|s| match s.as_str() {
        "gdb" => "debug sessions", "live-read" => "live watches", "profile" => "profiling",
        "swo" => "SWO / ITM", "live-write" => "live memory writes", other => other,
    }).collect::<Vec<_>>().join(", ");
    let features = if features.is_empty() { "simulator features" } else { &features };
    if blocks_launch {
        format!("Unavailable until this simulator can launch: {features}. Review the installation and registration, then run Check again.")
    } else {
        format!("This check could not confirm support for {features}. Review the installation and run Check again.")
    }
}

fn inspection_lines(mut body: Div, result: Option<&Result<Arc<Inspection>, String>>, provider: Option<&Provider>, owner: &str, p: &Palette) -> Div {
    let Some(result) = result else { return body; };
    let inspection = match result {
        Ok(inspection) => {
            let version = match (&inspection.version, inspection.version_ok) {
                (Some(version), Some(false)) => format!("version {version} (older than Toolkit's descriptor expects)"),
                (Some(version), _) => format!("version {version}"),
                (None, _) => "version unknown".to_owned(),
            };
            let models = if inspection.models.is_empty() && !inspection.problems.is_empty() && !inspection.problems.iter().any(|p| p.code == "models_empty") {
                "MCU list unavailable".into()
            } else { format!("{} MCU models", inspection.models.len()) };
            body = body.child(div().text_color(if inspection.problems.is_empty() { p.ok } else { p.text_dim })
                .child(format!("{version} · {models}")));
            if inspection.problems.is_empty() { return body; }
            for problem in &inspection.problems {
                body = body.child(div().text_color(p.warn).child(problem.message.clone()));
            }
            Some(inspection.as_ref())
        }
        Err(error) => { body = body.child(div().text_color(p.warn).child(format!("Check failed: {error}"))); None }
    };
    if let Some(provider) = provider {
        body = body.child(check_impact(provider, inspection)).children(provider_link(provider, owner, p));
    }
    body
}

fn expand_home(value: &str) -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    match (value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")), home) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(value),
    }
}

/// A stable id from the name: lowercase letters, digits and dashes, unique
/// among the registrations so a project's reference survives renames of others.
fn unique_id(label: &str, existing: &[SimulatorInstance]) -> String {
    let mut base = String::new();
    for character in label.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            base.push(character);
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let base: String = base.trim_end_matches('-').chars().take(48).collect();
    let base = if base.is_empty() { "simulator".to_owned() } else { base };
    let mut id = base.clone();
    let mut suffix = 2;
    while existing.iter().any(|simulator| simulator.id == id) {
        id = format!("{base}-{suffix}");
        suffix += 1;
    }
    id
}

impl DebugWorkspace {
    pub(crate) fn configure_simulators(
        &mut self,
        path: PathBuf,
        saved: Vec<SimulatorInstance>,
        root: Option<PathBuf>,
        local_ids: std::collections::BTreeSet<String>,
        versions: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|_| {
            let mut view = SimulatorsView::new(path, saved);
            view.root = root;
            view.local_ids = local_ids;
            view.versions = versions;
            view
        });
        cx.subscribe(&view, |this, _, event: &SimulatorsEvent, cx| this.simulators_event(event, cx))
            .detach();
        self.simulators_view = Some(view);
    }

    fn simulators_event(&mut self, event: &SimulatorsEvent, cx: &mut Context<Self>) {
        let result = match event {
            SimulatorsEvent::Saved(settings, check) => {
                if check.is_some() {
                    self.pending_simulator_check = check.clone();
                }
                if let Some(view) = &self.app_settings {
                    let settings = settings.clone();
                    view.update(cx, |view, cx| {
                        view.saved.simulators = settings.simulators;
                        view.saved.project_tool_versions.retain(|key, _| !key.starts_with("sim/"));
                        view.saved.project_tool_versions.extend(settings.project_tool_versions.into_iter().filter(|(key, _)| key.starts_with("sim/")));
                        cx.notify();
                    });
                }
                self.apply_app_settings(cx);
                self.run_pending_simulator_check(cx);
                Ok(())
            }
            SimulatorsEvent::LoadProviders => self.simulator_command(Command::SimulatorProviders, cx),
            SimulatorsEvent::Inspect(instance) => {
                let instance = instance.clone();
                self.simulator_command(move |setup| Command::SimulatorInspect(setup, instance), cx)
            }
            SimulatorsEvent::Select(id) => self.select_simulator(id, cx).map(|()| self.open_simulator_options(cx)),
            SimulatorsEvent::OpenExternalTools => {
                self.tool_section = crate::workspace::ToolSection::Bkpt;
                self.show_external_tools = true;
                self.reveal_panel(crate::PanelKind::Targets, cx);
                Ok(())
            }
        };
        if let Err(reason) = result {
            self.live.snapshot.record_error(reason);
        }
        cx.notify();
    }

    /// Sessionless simulator commands run on the engine like probe discovery.
    fn simulator_command(
        &mut self,
        command: impl FnOnce(Setup) -> Command,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.recordings.active() {
            return Err("Leave Recorded mode before working with simulators".into());
        }
        if self.live.snapshot.connection.is_some() {
            return Err("End the debug session before checking simulators".into());
        }
        if let Some(busy) = &self.live.snapshot.busy {
            return Err(format!("Wait for the current operation: {busy}"));
        }
        let setup = self.discovery_setup().ok_or("Open a project first")?;
        // Callers mark themselves busy only once the worker has the command.
        self.live
            .runtime
            .as_ref()
            .ok_or("Debug workspace is not ready")?
            .send(command(setup))?;
        cx.notify();
        Ok(())
    }

    /// A registration just saved is checked once the runtime is free: saving
    /// restarts it with the new registrations, so the check waits for that.
    pub(crate) fn run_pending_simulator_check(&mut self, cx: &mut Context<Self>) {
        if self.pending_simulator_check.is_none()
            || self.live.runtime.is_none()
            || self.live.snapshot.busy.is_some()
            || self.live.snapshot.connection.is_some()
            || self.recordings.active()
            || self.live.setup.is_none()
            || matches!(self.live.file_readiness.engine, Some(Err(_)))
        {
            return;
        }
        let Some(instance) = self.pending_simulator_check.take() else { return };
        if let Err(reason) = self.simulator_command(move |setup| Command::SimulatorInspect(setup, instance), cx) {
            self.live.snapshot.record_error(reason);
        }
    }

    /// Fetch the provider list the first time the Simulators section needs it;
    /// never interrupts a session or a running action.
    pub(crate) fn ensure_simulator_providers(&mut self, cx: &mut Context<Self>) {
        let snapshot = &self.live.snapshot;
        // Without a Toolkit the request can only fail; Simulators says why.
        if matches!(self.live.file_readiness.engine, Some(Err(_)))
            || snapshot.simulator_providers.is_some()
            || snapshot.connection.is_some()
            || snapshot.busy.is_some()
            || self.recordings.active()
            || self.live.setup.is_none()
        {
            return;
        }
        if let Err(reason) = self.simulator_command(Command::SimulatorProviders, cx) {
            self.live.snapshot.record_error(reason);
        }
    }

    /// A simulated target's launch options come from its provider descriptor;
    /// list providers once, while idle, so the target menu can offer them.
    pub(crate) fn load_simulator_options(&mut self, cx: &mut Context<Self>) {
        if self.live.simulator_providers_requested
            || matches!(self.live.file_readiness.engine, Some(Err(_)))
            || !self.live.setup.as_ref().is_some_and(Setup::uses_simulator)
            || self.live.snapshot.simulator_providers.is_some()
            || self.live.snapshot.connection.is_some()
            || self.live.snapshot.busy.is_some()
            || self.recordings.active()
        {
            return;
        }
        self.live.simulator_providers_requested = true;
        match self.simulator_command(Command::SimulatorProviders, cx) {
            // Busy at once, so Start is not offered while the list loads.
            Ok(()) => self.live.snapshot.busy = Some("Listing simulator providers".into()),
            Err(reason) => self.live.snapshot.record_error(reason),
        }
    }

    /// List providers again on request, even when a list is cached.
    pub(crate) fn reload_simulator_options(&mut self, cx: &mut Context<Self>) {
        match self.simulator_command(Command::SimulatorProviders, cx) {
            Ok(()) => self.live.snapshot.busy = Some("Listing simulator providers".into()),
            Err(reason) => self.live.snapshot.record_error(reason),
        }
        cx.notify();
    }

    /// The chosen simulator's provider, once Toolkit has listed providers.
    pub(crate) fn simulator_provider(&self) -> Option<&Provider> {
        let setup = self.live.setup.as_ref().filter(|setup| setup.uses_simulator())?;
        let instance = setup.simulator_instance().ok()?;
        self.live
            .snapshot
            .simulator_providers
            .as_ref()?
            .providers
            .iter()
            .find(|provider| provider.id == instance.provider)
    }

    /// The one switch behind both the target menu and Setup > Probe; Toolkit
    /// applies it when the next session starts.
    pub(crate) fn set_simulator_option(
        &mut self,
        id: &str,
        on: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.recordings.active()
            || self.live.snapshot.connection.is_some()
            || self.live.snapshot.busy.is_some()
            || self.live.saving
        {
            return Err("Disconnect or wait before changing simulator options".into());
        }
        let declared = self
            .simulator_provider()
            .map(|provider| provider.options.clone())
            .ok_or("The simulator's options are not listed yet; open Setup > Tools > Simulators")?;
        let setup = self.live.setup.as_mut().ok_or("Open a project first")?;
        setup.set_simulator_option(&declared, id, on);
        let setup = setup.clone();
        self.live.form = None;
        self.live.snapshot.error = None;
        self.live.saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
        Ok(())
    }

    pub(crate) fn sync_simulators_view(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.simulators_view.clone() else {
            return;
        };
        let snapshot = &self.live.snapshot;
        view.update(cx, |view, cx| {
            view.sync(
                &snapshot.simulator_providers,
                &snapshot.simulator_inspections,
                &snapshot.busy,
                cx,
            )
        });
    }

    pub(crate) fn inspect_simulator(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let instance = self
            .live
            .setup
            .as_ref()
            .ok_or("Open a project first")?
            .simulator_instance()?
            .clone();
        self.simulator_command(move |setup| Command::SimulatorInspect(setup, instance), cx)
    }

    pub(crate) fn set_simulator_mcu(&mut self, mcu: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active()
            || self.live.snapshot.connection.is_some()
            || self.live.snapshot.busy.is_some()
            || self.live.saving
        {
            return Err("Disconnect or wait before changing the simulated MCU".into());
        }
        let setup = self.live.setup.as_mut().ok_or("Open a project first")?;
        let board = setup
            .session
            .simulator
            .as_ref()
            .and_then(|target| target.board.clone());
        setup.session.simulator = Some(bkpt_debug_model::config::SimulatorTarget {
            mcu: mcu.to_owned(),
            board,
        });
        let setup = setup.clone();
        self.live.form = None;
        self.live.snapshot.error = None;
        self.live.saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
        Ok(())
    }

    /// The Probe section's body for a simulated target: which registration runs
    /// the firmware and on which MCU model, as the simulator itself lists them.
    pub(crate) fn simulator_target(
        &self,
        mut body: Div,
        setup: &Setup,
        idle: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let instance = match setup.simulator_instance() {
            Ok(instance) => instance,
            Err(error) => {
                return body
                    .child(div().text_color(p.warn).child(error))
                    .child(button("simulator-open-section", "Open Simulators", p).on_click(
                        cx.listener(|this, _, _, cx| this.open_simulators(cx)),
                    ));
            }
        };
        let provider = self
            .live
            .snapshot
            .simulator_providers
            .as_ref()
            .and_then(|list| list.providers.iter().find(|provider| provider.id == instance.provider))
            .map(|provider| provider.name.clone())
            .unwrap_or_else(|| instance.provider.clone());
        let full_path = instance.executable.display().to_string();
        body = body
            .child(div().child(format!("{} · {provider}", instance.label)))
            .child(
                div()
                    .id("simulator-target-path")
                    .text_color(p.text_dim)
                    .truncate()
                    .child(full_path.clone())
                    .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx)),
            )
            .child(div().text_color(p.text_dim).child("Simulated MCU"));
        let current = setup.simulator_mcu().map(str::to_owned);
        let inspection = current_inspection(&self.live.snapshot.simulator_inspections, instance);
        let checking = self
            .live
            .snapshot
            .busy
            .as_deref()
            .is_some_and(|busy| busy == format!("Checking {}", instance.label));
        let check_button = |label: &'static str, cx: &mut Context<Self>| {
            button("simulator-target-check", if checking { "Checking…" } else { label }, p)
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Err(reason) = this.inspect_simulator(cx) {
                        this.live.snapshot.record_error(reason);
                        cx.notify();
                    }
                }))
        };
        match inspection {
            Some(Ok(inspection)) if !inspection.models.is_empty() => {
                let listed = current.as_ref().is_some_and(|mcu| inspection.models.iter().any(|m| &m.model == mcu));
                body = body.child(McuPicker {
                    workspace: cx.weak_entity(), instance: instance.id.clone(),
                    inspection: inspection.clone(), current: current.clone(), idle,
                });
                if let Some(mcu) = current.filter(|_| !listed) {
                    body = body.child(div().text_color(p.warn).child(format!(
                        "{mcu} is not in this simulator's model list; choose a listed model"
                    )));
                }
                body = inspection_lines(body, Some(&Ok(inspection.clone())), self.simulator_provider(), "target", p);
                if idle {
                    body = body.child(check_button("Check again", cx));
                }
            }
            Some(Ok(inspection)) => {
                body = inspection_lines(body, Some(&Ok(inspection.clone())), self.simulator_provider(), "target", p);
                if inspection.problems.is_empty() { body = body.child(div().text_color(p.warn).child("The simulator lists no complete MCU model")); }
                if idle {
                    body = body.child(check_button("Check again", cx));
                }
            }
            Some(Err(_)) => {
                body = inspection_lines(body, inspection, self.simulator_provider(), "target", p);
                if idle {
                    body = body.child(check_button("Check again", cx));
                }
            }
            None => {
                if let Some(mcu) = &current {
                    body = body.child(div().child(mcu.clone()));
                }
                body = body.child(div().text_color(p.text_dim).child(
                    "Check the simulator to list the MCU models it can run",
                ));
                if idle {
                    body = body.child(check_button("Check simulator", cx));
                }
            }
        }
        self.simulator_launch_options(body, setup, idle, p, cx)
    }

    /// The provider's launch switches; the target menu edits the same choices.
    fn simulator_launch_options(
        &self,
        mut body: Div,
        setup: &Setup,
        idle: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let reload = |label: &'static str, cx: &mut Context<Self>| {
            button("simulator-options-reload", label, p)
                .on_click(cx.listener(|this, _, _, cx| this.reload_simulator_options(cx)))
        };
        let Some(provider) = self.simulator_provider() else {
            let listed = self.live.snapshot.simulator_providers.is_some();
            let instance = setup.simulator_instance().ok();
            body = body.child(div().text_color(if listed { p.warn } else { p.text_dim }).child(
                match instance {
                    Some(instance) if listed => format!(
                        "This Toolkit has no '{}' simulator provider, so its launch options are unavailable; update the Toolkit or register the simulator again",
                        instance.provider
                    ),
                    _ => "Launch options are listed by the Toolkit once it starts".to_owned(),
                },
            ));
            if idle && !self.live.saving {
                body = body.child(reload("Load launch options", cx));
            }
            return body;
        };
        let stale: Vec<String> = setup
            .undeclared_simulator_options(&provider.options)
            .map(str::to_owned)
            .collect();
        if provider.options.is_empty() && stale.is_empty() {
            let mut row = div()
                .flex()
                .items_center()
                .gap(sp(6.))
                .child(div().text_color(p.text_dim).child(format!("{} declares no launch options", provider.name)));
            if idle && !self.live.saving {
                row = row.child(reload("Reload", cx));
            }
            return body.child(row);
        }
        let mut heading = div()
            .flex()
            .items_center()
            .gap(sp(6.))
            .child(div().text_color(p.text_dim).child("Launch options · applied when a session starts"));
        if idle && !self.live.saving {
            heading = heading.child(reload("Reload", cx));
        }
        body = body.child(heading);
        for option in &provider.options {
            let id = option.id.clone();
            let on = setup.simulator_option(option);
            let selector = format!("simulator-option-{}", option.id);
            body = body
                .child(
                    checkbox(SharedString::from(selector), option.label.clone(), on, p)
                        .disabled(!idle || self.live.saving)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Err(reason) = this.set_simulator_option(&id, !on, cx) {
                                this.live.snapshot.record_error(reason);
                                cx.notify();
                            }
                        })),
                )
                .child(
                    div()
                        .text_color(p.text_dim)
                        .text_size(sp(10.5))
                        .child(option.description.clone()),
                );
        }
        if let Some(first) = stale.first().cloned() {
            body = body.child(div().text_color(p.warn).child(format!(
                "This version of {} has no {} option; remove it to start a session",
                provider.name,
                stale.join(", ")
            )));
            if idle && !self.live.saving {
                body = body.child(button("simulator-options-prune", "Remove", p).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Err(reason) = this.set_simulator_option(&first, false, cx) {
                            this.live.snapshot.record_error(reason);
                            cx.notify();
                        }
                    }),
                ));
            }
        }
        body
    }
}
