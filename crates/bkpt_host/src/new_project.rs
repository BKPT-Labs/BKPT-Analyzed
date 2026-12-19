// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::generator::{Plan, Provider, Request, Runner};
use bkpt_debug_runtime::app_settings::AppSettings;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use util::ResultExt;
use va_gpui_kit::theme::{current_palette, sp};
use workspace::{AppState, DismissDecision, ModalView, Workspace};

type Defaults = BTreeMap<String, String>;
const CUSTOM_PREFIX: &str = "generator/custom/";
fn load() -> Result<Defaults> {
    Ok(AppSettings::load(&crate::preferences::path())
        .map_err(anyhow::Error::msg)?
        .build_tools)
}

pub(crate) fn open(
    workspace: &mut Workspace,
    _: &crate::NewEmbeddedProject,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let app = workspace.app_state().clone();
    workspace.toggle_modal(window, cx, move |window, cx| {
        NewProject::new(app, window, cx)
    })
}

struct NewProject {
    app: Arc<AppState>,
    provider: Provider,
    defaults: Defaults,
    parent: Entity<InputState>,
    name: Entity<InputState>,
    executable: Entity<InputState>,
    target: Entity<InputState>,
    arguments: Entity<InputState>,
    templates: Vec<String>,
    add_tasks: bool,
    plan: Option<Plan>,
    cancel: Arc<AtomicBool>,
    busy: bool,
    error: Option<String>,
}

impl EventEmitter<DismissEvent> for NewProject {}
impl ModalView for NewProject {
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        DismissDecision::Dismiss(!self.busy)
    }
}
impl Focusable for NewProject {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}
impl Drop for NewProject {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release)
    }
}

enum Operation {
    Review(Request),
    Templates(String),
    Create(Plan),
}
enum Outcome {
    Review(Plan),
    Templates(Vec<String>),
    Created(PathBuf),
}

impl NewProject {
    fn new(app: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let mut dialog = Self {
            app,
            provider: Provider::Cmsis,
            defaults: Defaults::new(),
            name: input("Project name"),
            parent: input("Existing parent folder"),
            executable: input("Absolute path or command on PATH"),
            target: input(""),
            arguments: input(""),
            templates: Vec::new(),
            add_tasks: true,
            plan: None,
            cancel: Arc::default(),
            busy: true,
            error: None,
        };
        dialog.select(Provider::Cmsis, None, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let defaults = cx.background_spawn(async { load() }).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match defaults {
                    Ok(values) => {
                        this.defaults = values;
                        this.select(this.provider, None, window, cx);
                    }
                    Err(err) => this.error = Some(format!("Could not load IDE defaults. {err:#}")),
                }
                cx.notify()
            })
            .log_err();
        })
        .detach();
        dialog
    }
    fn select(
        &mut self,
        provider: Provider,
        custom: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.provider = provider;
        self.plan = None;
        self.error = None;
        self.templates.clear();
        let program = custom
            .or_else(|| self.defaults.get(provider.key()).cloned())
            .unwrap_or_else(|| provider.command().into());
        for (entity, value) in [
            (&self.executable, program),
            (&self.target, String::new()),
            (&self.arguments, String::new()),
        ] {
            entity.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }
    fn run(&mut self, op: Operation, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.error = None;
        self.busy = true;
        self.cancel = Arc::default();
        let cancelled = self.cancel.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let runner = Runner {
                        worker: std::env::current_exe()?,
                        cancelled,
                    };
                    match op {
                        Operation::Templates(exe) => runner.templates(&exe).map(Outcome::Templates),
                        Operation::Review(req) => runner.review(req).map(Outcome::Review),
                        Operation::Create(plan) => runner.create(plan).map(Outcome::Created),
                    }
                })
                .await;
            this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match result {
                    Ok(Outcome::Review(plan)) => this.plan = Some(plan),
                    Ok(Outcome::Templates(templates)) => this.templates = templates,
                    Ok(Outcome::Created(folder)) => {
                        workspace::open_paths(
                            &[folder],
                            this.app.clone(),
                            workspace::OpenOptions {
                                workspace_matching: workspace::WorkspaceMatching::None,
                                ..Default::default()
                            },
                            cx,
                        )
                        .detach_and_log_err(cx);
                        cx.emit(DismissEvent);
                    }
                    Err(err) => this.error = Some(format!("{err:#}")),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn field(
        &self,
        id: &'static str,
        label: &'static str,
        input: &Entity<InputState>,
        browse: Option<bool>,
        cx: &mut Context<Self>,
    ) -> Div {
        let input = input.clone();
        div().flex().flex_col().gap(sp(3.)).child(label).child(
            div()
                .flex()
                .items_center()
                .gap(sp(6.))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(Input::new(&input).disabled(self.busy)),
                )
                .when_some(browse, |row, directory| {
                    row.child(
                        Button::new(id)
                            .small()
                            .label("Browse…")
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let provider = this.provider;
                                let input = input.clone();
                                let paths = cx.prompt_for_paths(PathPromptOptions {
                                    files: !directory,
                                    directories: directory,
                                    multiple: false,
                                    prompt: Some(label.into()),
                                });
                                cx.spawn_in(window, async move |this, cx| match paths.await {
                                    Ok(Ok(Some(paths))) => {
                                        if let Some(path) = paths.first() {
                                            this.update_in(cx, |this, window, cx| {
                                                if !this.busy
                                                    && this.plan.is_none()
                                                    && this.provider == provider
                                                {
                                                    input.update(cx, |input, cx| {
                                                        input.set_value(
                                                            path.display().to_string(),
                                                            window,
                                                            cx,
                                                        )
                                                    });
                                                }
                                            })
                                            .log_err();
                                        }
                                    }
                                    Ok(Ok(None)) => (),
                                    _ => {
                                        this.update(cx, |this, cx| {
                                            this.error = Some("Could not open file picker.".into());
                                            cx.notify()
                                        })
                                        .log_err();
                                    }
                                })
                                .detach();
                            })),
                    )
                }),
        )
    }
    fn request(&self, cx: &App) -> Request {
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        Request {
            provider: self.provider,
            parent: value(&self.parent).into(),
            name: value(&self.name),
            executable: value(&self.executable),
            target: value(&self.target),
            arguments: value(&self.arguments),
            tasks: self.add_tasks,
        }
    }
}

impl Render for NewProject {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let provider = self.provider;
        let mut fields = div()
            .id("project-fields")
            .overflow_y_scroll()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(sp(10.))
            .p(sp(16.));
        if let Some(plan) = &self.plan {
            fields = fields
                .child(div().text_color(p.accent).child("Review new folder"))
                .child(plan.summary.clone())
                .when_some(plan.tasks.clone(), |view, tasks| {
                    view.child(".bkpt/tasks.json")
                        .child(div().p(sp(8.)).bg(p.well).child(tasks))
                        .child(div().text_color(p.text_dim).child(
                            "Tasks use command names. Make build tools available on your terminal PATH.",
                        ))
                })
                .child(div().text_color(p.warn).child(
                    "Use only trusted templates and commands. Studio runs generators with your permissions.",
                ));
        } else {
            let mut choices = div().flex().flex_wrap().gap(sp(6.));
            for item in Provider::ALL {
                if item == Provider::Custom {
                    choices = choices.child(
                        Button::new("generator-mplab")
                            .small()
                            .label("Microchip MPLAB CLI · Planned")
                            .disabled(true),
                    );
                }
                choices = choices.child(
                    Button::new(SharedString::from(format!("generator-{:?}", item)))
                        .small()
                        .label(if item == Provider::EspIdf {
                            "ESP-IDF · RISC-V / Xtensa"
                        } else {
                            item.label()
                        })
                        .disabled(self.busy)
                        .when(item == provider, |b| b.primary())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select(item, None, window, cx)
                        })),
                );
            }
            for (key, exe) in &self.defaults {
                if let Some(name) = key.strip_prefix(CUSTOM_PREFIX) {
                    let exe = exe.clone();
                    choices = choices.child(
                        Button::new(SharedString::from(key.clone()))
                            .small()
                            .label(name.to_owned())
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select(Provider::Custom, Some(exe.clone()), window, cx)
                            })),
                    );
                }
            }
            fields = fields
                .child(choices)
                .child(self.field(
                    "parent-folder",
                    "Parent folder",
                    &self.parent,
                    Some(true),
                    cx,
                ))
                .child(self.field("folder-name", "New folder", &self.name, None, cx))
                .child(self.field(
                    "generator-bin",
                    "Generator executable",
                    &self.executable,
                    Some(false),
                    cx,
                ));
            match provider {
                Provider::Cmsis => {
                    fields = fields.child(self.field(
                        "pack-file",
                        "Self-contained pack template (.csolution.yml)",
                        &self.target,
                        Some(false),
                        cx,
                    ));
                    if self.templates.is_empty() {
                        fields = fields.child(
                            Button::new("list-templates")
                                .small()
                                .label("List installed templates")
                                .tooltip("Run csolution list templates --verbose")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let exe = this.request(cx).executable;
                                    this.run(Operation::Templates(exe), window, cx);
                                })),
                        );
                    } else {
                        let templates = self.templates.clone();
                        let weak = cx.weak_entity();
                        fields = fields.child(
                            Button::new("choose-template")
                                .small()
                                .label(format!("Choose template ({})", templates.len()))
                                .dropdown_caret(true)
                                .disabled(self.busy)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for file in &templates {
                                        let weak = weak.clone();
                                        let file = file.clone();
                                        menu =
                                            menu.item(PopupMenuItem::new(file.clone()).on_click(
                                                move |_, window, cx| {
                                                    weak.update(cx, |this, cx| {
                                                        this.target.update(cx, |input, cx| {
                                                            input.set_value(
                                                                file.clone(),
                                                                window,
                                                                cx,
                                                            )
                                                        })
                                                    })
                                                    .log_err();
                                                },
                                            ));
                                    }
                                    menu
                                }),
                        );
                    }
                }
                Provider::EspIdf => {
                    fields = fields
                        .child(self.field("esp-target", "ESP-IDF target ID (from idf.py --list-targets)", &self.target, None, cx))
                        .child(div().text_color(p.text_dim).child(
                            "Use an active ESP-IDF environment. Studio sets the target in the new folder.",
                        ));
                }
                Provider::Cube => {
                    fields = fields
                        .child(self.field(
                            "cube-board",
                            "CubeMX2 board part number",
                            &self.target,
                            None,
                            cx,
                        ))
                        .child(self.field(
                            "cube-target",
                            "CubeMX2 build target (.configuration+target)",
                            &self.arguments,
                            None,
                            cx,
                        ))
                        .child(div().text_color(p.text_dim).child(
                            "Review checks installed commands with cube --list. Local packs only.",
                        ));
                }
                Provider::Custom => {
                    fields = fields
                        .child(self.field("create-args", "Create arguments · include {name} for the new folder", &self.target, None, cx))
                        .when(self.add_tasks, |view| {
                            view.child(self.field("task-args", "Build arguments · terminal shell syntax", &self.arguments, None, cx))
                        })
                        .child(div().text_color(p.text_dim).child(
                            "Quote create arguments containing spaces. The CLI must create {name} in its working directory.",
                        ));
                }
            }
            fields = fields.child(
                Button::new("add-project-tasks")
                    .small()
                    .ghost()
                    .disabled(self.busy)
                    .label(if self.add_tasks {
                        "☑  Add .bkpt/tasks.json"
                    } else {
                        "☐  Add .bkpt/tasks.json"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.add_tasks = !this.add_tasks;
                        cx.notify()
                    })),
            );
        }
        let size = window.viewport_size();
        div()
            .id("new-embedded-project")
            .debug_selector(|| "new-embedded-project".into())
            .w(sp(640.).min(size.width * 0.93))
            .max_h(size.height * 0.83)
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .text_color(p.text)
            .text_size(sp(13.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !this.busy {
                    cx.emit(DismissEvent);
                }
            }))
            .child(
                div()
                    .p(sp(14.))
                    .border_b_1()
                    .border_color(p.border)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("New embedded project · {}", provider.label())),
            )
            .child(fields)
            .when_some(self.error.clone(), |d, error| {
                d.child(div().p(sp(10.)).text_color(p.err).child(error))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .flex_shrink_0()
                    .gap(sp(8.))
                    .p(sp(12.))
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        Button::new("cancel-create")
                            .small()
                            .label(if self.busy {
                                "Cancel operation"
                            } else {
                                "Cancel"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.busy {
                                    this.cancel.store(true, Ordering::Release)
                                } else {
                                    cx.emit(DismissEvent)
                                }
                            })),
                    )
                    .when(self.plan.is_some(), |d| {
                        d.child(
                            Button::new("back-create")
                                .small()
                                .label("Back")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.plan = None;
                                    cx.notify()
                                })),
                        )
                    })
                    .child(
                        Button::new("review-create")
                            .debug_selector(|| "review-create".into())
                            .small()
                            .primary()
                            .disabled(self.busy)
                            .label(if self.busy {
                                "Working…"
                            } else if self.plan.is_some() {
                                "Create and open"
                            } else {
                                "Review files"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                let op = match this.plan.take() {
                                    Some(plan) => Operation::Create(plan),
                                    None => Operation::Review(this.request(cx)),
                                };
                                this.run(op, window, cx);
                            })),
                    ),
            )
    }
}

pub(crate) struct VendorPaths {
    values: Defaults,
    saving: bool,
    error: Option<String>,
}

impl VendorPaths {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            values: Defaults::new(),
            saving: false,
            error: None,
        };
        view.update(None, cx);
        view
    }
    fn update(&mut self, change: Option<(String, String)>, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if let Some((key, path)) = change {
                        AppSettings::save_build_tool(&crate::preferences::path(), &key, &path)
                            .map_err(anyhow::Error::msg)?;
                    }
                    load()
                })
                .await;
            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(values) => {
                        this.values = values;
                        this.error = None;
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
    fn choose(&self, key: Option<String>, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose generator executable".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(file) = paths.first()
            {
                this.update(cx, |this, cx| {
                    let Some(path) = file.to_str() else {
                        this.error = Some("Choose a Unicode path.".into());
                        cx.notify();
                        return;
                    };
                    let key = key.unwrap_or_else(|| {
                        format!(
                            "{}{}",
                            CUSTOM_PREFIX,
                            file.file_name().unwrap_or_default().to_string_lossy()
                        )
                    });
                    this.update(Some((key, path.to_owned())), cx);
                })
                .log_err();
            }
        })
        .detach();
    }
}
impl Render for VendorPaths {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let mut fields =
            div()
                .flex()
                .flex_col()
                .gap(sp(10.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Project generators"),
                )
                .child(div().text_color(p.text_dim).child(
                    "IDE defaults for File → New Embedded Project. Clear a path to use PATH.",
                ));
        let builtins = Provider::ALL
            .into_iter()
            .filter(|p| *p != Provider::Custom)
            .map(|p| (p.key(), p.label(), p.command()));
        let custom = self.values.keys().filter_map(|key| {
            key.strip_prefix(CUSTOM_PREFIX)
                .map(|name| (key.as_str(), name, ""))
        });
        for (key, name, command) in builtins.chain(custom) {
            let saved = self.values.get(key);
            let path = saved
                .cloned()
                .unwrap_or_else(|| format!("{command} · PATH"));
            let choose = key.to_owned();
            let clear = choose.clone();
            fields = fields.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(sp(3.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(sp(6.))
                            .child(div().flex_1().child(name.to_owned()))
                            .child(
                                Button::new(SharedString::from(format!("choose-{key}")))
                                    .small()
                                    .label("Browse…")
                                    .disabled(self.saving)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.choose(Some(choose.clone()), cx)
                                    })),
                            )
                            .when(saved.is_some(), |row| {
                                row.child(
                                    Button::new(SharedString::from(format!("clear-{key}")))
                                        .small()
                                        .label("Clear")
                                        .disabled(self.saving)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.update(Some((clear.clone(), String::new())), cx)
                                        })),
                                )
                            }),
                    )
                    .child(div().text_color(p.text_dim).child(path)),
            );
        }
        fields
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(sp(6.))
                    .child(
                        Button::new("add-generator")
                            .small()
                            .label("Add custom CLI…")
                            .disabled(self.saving)
                            .on_click(cx.listener(|this, _, _, cx| this.choose(None, cx))),
                    )
                    .child(
                        Button::new("refresh-generators")
                            .small()
                            .label("Refresh")
                            .disabled(self.saving)
                            .on_click(cx.listener(|this, _, _, cx| this.update(None, cx))),
                    ),
            )
            .when_some(self.error.clone(), |d, error| {
                d.child(div().text_color(p.err).child(error))
            })
    }
}
