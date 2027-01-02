// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use gpui_component::input::{Input, InputEvent, InputState};
use va_gpui_kit::theme::MONO_FONT;

// Only the read-only list can reuse its panel across unrelated workspace updates.
// A draft always renders from its live input states.
pub(crate) struct FlashListState {
    setup: Setup,
    launch: Option<bkpt_debug_runtime::launch::LaunchArtifacts>,
    preferences: FlashPreferences,
    idle: bool,
    build_tab: bool,
    palette: va_gpui_kit::theme::Palette,
    scale: Pixels,
}

impl FlashListState {
    pub(crate) fn capture(view: &DebugWorkspace, cx: &App) -> Option<Box<Self>> {
        if !view.showing_flash_list() {
            return None;
        }
        Some(Box::new(Self {
            setup: view.live.setup.clone()?,
            launch: view.live.next_launch.clone(),
            preferences: view.live.flash_preferences.clone(),
            idle: view.flash_controls_idle(),
            build_tab: view.build_view.is_some(),
            palette: current_palette(cx),
            scale: sp(12.),
        }))
    }

    pub(crate) fn unchanged(&self, view: &DebugWorkspace, cx: &App) -> bool {
        view.showing_flash_list()
            && view.live.setup.as_ref() == Some(&self.setup)
            && view.live.next_launch == self.launch
            && view.live.flash_preferences == self.preferences
            && view.flash_controls_idle() == self.idle
            && view.build_view.is_some() == self.build_tab
            && current_palette(cx) == self.palette
            && sp(12.) == self.scale
    }
}

impl DebugWorkspace {
    fn showing_flash_list(&self) -> bool {
        self.show_external_tools
            && self.tool_section == crate::workspace::ToolSection::Flash
            && self.live.flash_editor.is_none()
    }

    fn flash_controls_idle(&self) -> bool {
        self.live.snapshot.connection.is_none()
            && self.live.snapshot.busy.is_none()
            && !self.live.saving
            && !self.live.editing
            && self.live.flash_cancel.is_none()
            && !self.recordings.active()
    }
}

struct Field {
    input: Entity<InputState>,
    _subscription: Subscription,
}
impl Field {
    fn new(
        value: String,
        hint: &'static str,
        window: &mut Window,
        cx: &mut Context<DebugWorkspace>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(hint)
                .default_value(value)
        });
        let subscription = cx.subscribe(&input, |view, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(editor) = &mut view.live.flash_editor {
                    editor.error = None;
                }
                cx.notify();
            }
        });
        Self {
            input,
            _subscription: subscription,
        }
    }

    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn render(&self, id: String, disabled: bool) -> impl IntoElement {
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id)
            .flex_1()
            .min_w_0()
            .child(Input::new(&self.input).small().disabled(disabled))
    }
}

pub(crate) struct FlashEditor {
    reload_root: Option<std::path::PathBuf>,
    previous: Option<FlashProfile>,
    name: Field,
    executable: Field,
    kind: Field,
    serial: Field,
    arguments: Vec<Field>,
    pending: bool,
    error: Option<String>,
}

impl FlashEditor {
    pub(crate) fn retain_on_reload(&mut self, setup: Option<&Setup>) -> bool {
        let Some(root) = &self.reload_root else { return false };
        let Some(setup) = setup else { return true };
        if root != &setup.root { return false; }
        self.reload_root = None;
        // Never replace another editor's version of the same command.
        let profiles = flash::profiles(setup).unwrap_or_default();
        self.previous = self.previous.take().filter(|profile| profiles.contains(profile));
        self.error = None;
        true
    }

    fn profile(&self, cx: &App) -> FlashProfile {
        let kind = self.kind.value(cx).trim().to_owned();
        let serial = self.serial.value(cx).trim().to_owned();
        FlashProfile {
            name: self.name.value(cx).trim().into(),
            executable: self.executable.value(cx).trim().into(),
            probe: (!kind.is_empty() || !serial.is_empty())
                .then_some(flash::FlashProbe { kind, serial }),
            arguments: self.arguments.iter().map(|arg| arg.value(cx)).collect(),
        }
    }
}

// Display only. The worker receives the original arguments without a shell.
fn display_command(executable: &str, arguments: &[String]) -> String {
    std::iter::once(executable)
        .chain(arguments.iter().map(String::as_str))
        .map(|word| {
            if word.is_empty() || word.contains(char::is_whitespace) || word.contains('"') {
                format!(
                    "\"{}\"",
                    word.replace('"', "\\\"")
                        .replace('\n', "\\n")
                        .replace('\r', "\\r")
                )
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn line(text: String, cx: &App) -> Div {
    let p = current_palette(cx);
    div()
        .w_full()
        .min_w_0()
        .p(sp(9.))
        .rounded(sp(4.))
        .bg(p.surface_2)
        .text_color(p.text)
        .font_family(MONO_FONT)
        .text_size(sp(12.))
        // Give long Windows paths the same wrapping points as slash-separated paths.
        .child(text.replace('\\', "\\\u{200b}"))
}

/// What an argument can stand for, named the way the rest of Setup names it, with its placeholder.
fn placeholders(setup: &Setup) -> Vec<(String, String)> {
    let cores = &setup.session.cores;
    let images = cores.iter().filter(|_| !setup.has_draft_firmware()).flat_map(|core| {
        let shared = cores.iter().filter(|other| other.label == core.label).count() > 1;
        let cpu = if shared { format!("{} ({})", core.label, core.role.0) } else { core.label.clone() };
        core.images.iter().map(move |image| {
            let elf = setup.local.cores.get(&core.role).and_then(|local| local.image_paths.get(&image.id)).unwrap_or(&image.elf);
            let file = if bkpt_debug_runtime::launch::follows_build(image) {
                "build output".into()
            } else {
                std::path::Path::new(elf).file_name().unwrap_or_default().to_string_lossy()
            };
            let name = if core.images.len() > 1 { format!("{cpu} · {} · {file}", image.id.0) } else { format!("{cpu} · {file}") };
            (name, format!("${{image:{}/{}}}", core.role.0, image.id.0))
        })
    });
    images.chain(std::iter::once(("Probe serial".into(), "${probeSerial}".into()))).collect()
}

pub(super) fn command_line(plan: &FlashPlan, cx: &App) -> Div {
    line(
        display_command(&plan.executable.to_string_lossy(), &plan.arguments),
        cx,
    )
}

impl DebugWorkspace {
    fn edit_flash_profile(
        &mut self,
        previous: Option<FlashProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live.flash_editor.is_some() {
            return;
        }
        let profile = previous.clone().unwrap_or_else(|| {
            let executable = self
                .app_settings
                .as_ref()
                .and_then(|settings| settings.read(cx).saved.flash_program.as_ref())
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            FlashProfile {
                executable,
                ..FlashProfile::default()
            }
        });
        let (kind, serial) = profile
            .probe
            .map(|p| (p.kind, p.serial))
            .unwrap_or_default();
        self.live.flash_editor = Some(FlashEditor {
            previous,
            reload_root: None,
            name: Field::new(profile.name, "Command name", window, cx),
            executable: Field::new(
                profile.executable,
                "Executable or script interpreter",
                window,
                cx,
            ),
            kind: Field::new(kind, "Probe type", window, cx),
            serial: Field::new(serial, "Serial", window, cx),
            arguments: profile
                .arguments
                .into_iter()
                .map(|arg| Field::new(arg, "Argument", window, cx))
                .collect(),
            pending: false,
            error: None,
        });
        cx.notify();
    }

    fn insert_argument(
        &mut self,
        index: usize,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &mut self.live.flash_editor else {
            return;
        };
        if editor.pending || index > editor.arguments.len() || editor.arguments.len() >= 4096 {
            return;
        }
        let field = Field::new(value, "Argument", window, cx);
        field.input.update(cx, |input, cx| input.focus(window, cx));
        editor.arguments.insert(index, field);
        editor.error = None;
        cx.notify();
    }

    fn submit_flash_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.live.flash_editor else {
            return;
        };
        if editor.pending {
            return;
        }
        let old = editor.previous.clone();
        let profile = editor.profile(cx);
        let result = self.save_flash_profile(old.as_ref(), Some(profile), cx);
        if let Some(editor) = &mut self.live.flash_editor {
            editor.pending = result.is_ok();
            editor.error = result.err();
        }
        cx.notify();
    }

    pub(crate) fn finish_flash_edit(
        &mut self,
        result: &Result<Setup, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self
            .live
            .flash_editor
            .as_mut()
            .filter(|editor| editor.pending)
        else {
            return;
        };
        if let Err(error) = result {
            editor.pending = false;
            editor.error = Some(error.clone());
            return;
        }
        if let Some(previous) = &editor.previous {
            let preferences = &mut self.live.flash_preferences;
            preferences.approved.remove(&previous.name);
            if preferences.last.as_ref() == Some(&previous.name) {
                preferences.last = Some(editor.name.value(cx).trim().to_owned());
            }
            self.save_layout();
        }
        self.live.flash_editor = None;
        let view = cx.entity();
        cx.defer(move |cx| view.update(cx, |view, cx| { view.apply_app_settings(cx); }));
    }

    fn command_preview(&self, setup: &Setup, profile: &FlashProfile, cx: &App) -> Div {
        match profile.plan(setup, self.live.next_launch.as_ref()) {
            Ok(plan) => command_line(&plan, cx),
            Err(error) => div()
                .flex()
                .flex_col()
                .gap(sp(4.))
                .child(line(
                    display_command(&profile.executable, &profile.arguments),
                    cx,
                ))
                .child(
                    div()
                        .text_color(current_palette(cx).text_dim)
                        .child(format!("Template · {error}")),
                ),
        }
    }

    pub(crate) fn flash_settings(&self, setup: &Setup, cx: &mut Context<Self>) -> Div {
        let p = current_palette(cx);
        let mut body = div()
            .flex()
            .flex_col()
            .gap(sp(10.))
            .text_color(p.text)
            .text_size(sp(12.));
        if setup.uses_simulator() {
            return body.child("Flash commands are unavailable for simulated targets.");
        }
        let profiles = match flash::profiles(setup) {
            Ok(profiles) => profiles,
            Err(error) => return body.child(error),
        };
        let idle = self.flash_controls_idle();
        if let Some(editor) = &self.live.flash_editor {
            return body.child(self.flash_editor_panel(setup, editor, idle, cx));
        }
        body = body.child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(sp(6.))
                .child(div().flex_1().text_size(sp(15.)).child("Flash commands"))
                .child(
                    Button::new("flash-add-profile")
                        .small()
                        .outline()
                        .debug_selector(|| "flash-add-profile".into())
                        .label("Add command")
                        .disabled(!idle)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.edit_flash_profile(None, window, cx)
                        })),
                ),
        );
        if profiles.is_empty() {
            return body.child("Add a programmer and its arguments for this project. Choose a default programmer under Debug & analysis.");
        }
        let preferences = &self.live.flash_preferences;
        let selected = preferences.selected(&profiles);
        for profile in &profiles {
            let edit = profile.clone();
            let remove = profile.clone();
            let name = profile.name.clone();
            let id = format!("flash-edit-{name}");
            let mut header = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(sp(6.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                .when(selected == Some(profile), |row| {
                    row.child(div().text_color(p.text_dim).child("Toolbar default"))
                })
                .child(div().flex_1())
                .child(
                    Button::new(SharedString::from(id.clone()))
                        .small()
                        .outline()
                        .label("Edit")
                        .debug_selector(move || id.clone())
                        .disabled(!idle)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.edit_flash_profile(Some(edit.clone()), window, cx)
                        })),
                );
            if preferences.approved.contains_key(&name) {
                let restore = name.clone();
                header = header.child(
                    Button::new(SharedString::from(format!("flash-ask-{name}")))
                        .small()
                        .ghost()
                        .label("Ask before flashing")
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.live.flash_preferences.approved.remove(&restore);
                            view.save_layout();
                            cx.notify();
                        })),
                );
            }
            header = header.child(
                Button::new(SharedString::from(format!("flash-remove-{name}")))
                    .small()
                    .ghost()
                    .label("Remove")
                    .disabled(!idle)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Err(error) = view.save_flash_profile(Some(&remove), None, cx) {
                            view.show_debug_error(error, cx);
                        }
                    })),
            );
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(sp(7.))
                    .border_1()
                    .border_color(p.border)
                    .rounded(sp(6.))
                    .p(sp(9.))
                    .child(header)
                    .child(self.command_preview(setup, profile, cx)),
            );
        }
        body
    }

    fn flash_editor_panel(
        &self,
        setup: &Setup,
        editor: &FlashEditor,
        idle: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = current_palette(cx);
        let profile = editor.profile(cx);
        let disabled = !idle || editor.pending;
        let count = editor.arguments.len();
        let mut panel = div()
            .flex()
            .flex_col()
            .gap(sp(7.))
            .border_1()
            .border_color(p.border)
            .rounded(sp(6.))
            .p(sp(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(6.))
                    .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(
                        if editor.previous.is_some() {
                            "Edit command"
                        } else {
                            "New command"
                        },
                    ))
                    .child(
                        Button::new("flash-cancel-edit")
                            .small()
                            .ghost()
                            .label("Cancel")
                            .debug_selector(|| "flash-cancel-edit".into())
                            .disabled(editor.pending)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.live.flash_editor = None;
                                view.apply_app_settings(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("flash-save-edit")
                            .small()
                            .primary()
                            .debug_selector(|| "flash-save-edit".into())
                            .label(if editor.pending { "Saving…" } else { "Save" })
                            .disabled(disabled || editor.previous.as_ref() == Some(&profile))
                            .on_click(cx.listener(|view, _, _, cx| view.submit_flash_edit(cx))),
                    ),
            )
            .when_some(editor.error.clone(), |panel, error| {
                if !error.contains("Debug settings changed on disk") {
                    return panel.child(div().text_color(p.err).child(error));
                }
                let root = setup.root.clone();
                panel.child(div().text_color(p.warn).child(
                    "Debug settings changed. Reload to review your draft before saving. If the original command changed or was removed, your draft will be a new command."
                )).child(Button::new("flash-reload-draft").small().label("Reload and keep edits")
                    .debug_selector(|| "flash-reload-draft".into())
                    .disabled(disabled)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !view.flash_controls_idle() { return; }
                        let Some(mut editor) = view.live.flash_editor.take() else { return };
                        if let Some(reason) = view.reload_blocker(cx) {
                            editor.error = Some(format!("Debug settings changed on disk. Before reloading, {reason}."));
                            view.live.flash_editor = Some(editor);
                            cx.notify();
                            return;
                        }
                        editor.reload_root = Some(root.clone());
                        view.live.flash_editor = Some(editor);
                        cx.emit(DebugEvent::ReloadSetup);
                    })))
            })
            .child("Name")
            .child(
                div()
                    .flex()
                    .child(editor.name.render("flash-name".into(), disabled)),
            )
            .child("Executable or script interpreter")
            .child(
                div().flex().child(
                    editor
                        .executable
                        .render("flash-executable".into(), disabled),
                ),
            )
            .child("Arguments in order")
            .child(
                div()
                    .text_color(p.text_dim)
                    .child("One argument per row. Spaces stay inside the argument. A placeholder can also stand inside one: sn=${probeSerial}"),
            );
        for (index, field) in editor.arguments.iter().enumerate() {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(5.))
                    .child(
                        div()
                            .w(sp(24.))
                            .text_color(p.text_dim)
                            .child((index + 1).to_string()),
                    )
                    .child(field.render(format!("flash-arg-{index}"), disabled))
                    .child(
                        Button::new(("flash-insert", index))
                            .small()
                            .ghost()
                            .label("+")
                            .tooltip("Insert argument below")
                            .disabled(disabled || count >= 4096)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.insert_argument(index + 1, String::new(), window, cx)
                            })),
                    )
                    .child(
                        Button::new(("flash-delete", index))
                            .small()
                            .ghost()
                            .label("Remove")
                            .debug_selector(move || format!("flash-delete-{index}"))
                            .disabled(disabled)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(editor) = &mut view.live.flash_editor {
                                    if index < editor.arguments.len() && !editor.pending {
                                        editor.arguments.remove(index);
                                        editor.error = None;
                                        cx.notify();
                                    }
                                }
                            })),
                    ),
            );
        }
        let owner = cx.weak_entity();
        let placeholders = placeholders(setup);
        panel
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(sp(6.))
                    .child(
                        Button::new("flash-add-argument")
                            .small()
                            .outline()
                            .label("Add argument")
                            .debug_selector(|| "flash-add-argument".into())
                            .disabled(disabled || count >= 4096)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.insert_argument(count, String::new(), window, cx)
                            })),
                    )
                    .child(
                        Button::new("flash-insert-token")
                            .small()
                            .outline()
                            .label("Add image or serial")
                            .debug_selector(|| "flash-insert-token".into())
                            .dropdown_caret(true)
                            .disabled(disabled || count >= 4096)
                            .dropdown_menu(move |mut menu, _, _| {
                                for (index, (label, token)) in placeholders.iter().enumerate() {
                                    let owner = owner.clone();
                                    let token = token.clone();
                                    let label = label.clone();
                                    menu =
                                        menu.item(
                                            PopupMenuItem::element(move |_, _| {
                                                div()
                                                    .debug_selector(move || {
                                                        format!("flash-token-{index}")
                                                    })
                                                    .child(label.clone())
                                            })
                                            .on_click(move |_, window, cx| {
                                                owner
                                                    .update(cx, |view, cx| {
                                                        view.insert_argument(
                                                            count,
                                                            token.clone(),
                                                            window,
                                                            cx,
                                                        )
                                                    })
                                                    .log_err();
                                            }),
                                        );
                                }
                                menu.scrollable(true)
                            }),
                    ),
            )
            .child("Probe override (optional)")
            .child(
                div()
                    .text_color(p.text_dim)
                    .child("Leave both fields blank to use the probe selected in Debug."),
            )
            .child(
                div()
                    .flex()
                    .gap(sp(6.))
                    .child(editor.kind.render("flash-kind".into(), disabled))
                    .child(editor.serial.render("flash-serial".into(), disabled)),
            )
            // Last, so that a command that grows while it is typed moves no field.
            .child("This runs")
            .child(div().debug_selector(|| "flash-command-preview".into()).child(self.command_preview(setup, &profile, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{placeholders, Setup};

    #[test]
    fn placeholders_are_offered_by_cpu_and_file() {
        let mut setup = Setup::draft(std::env::temp_dir());
        assert_eq!(placeholders(&setup), [("Probe serial".to_owned(), "${probeSerial}".to_owned())], "no firmware is chosen yet");
        let mut second = setup.session.cores[0].clone();
        second.role = "core-1".into();
        for (core, label) in setup.session.cores.iter_mut().chain([&mut second]).zip(["Cortex-M7", "Cortex-M4"]) { core.label = label.into(); }
        setup.session.cores[0].images[0].elf = "build/CM7/freertos.elf".into();
        setup.session.cores.push(second);
        let image = setup.session.cores[1].images[0].id.clone();
        setup.local.cores.entry("core-1".into()).or_default().image_paths.insert(image, "build/CM4/zephyr.elf".into());
        let names = |setup: &Setup| placeholders(setup).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        assert_eq!(names(&setup), ["Cortex-M7 · freertos.elf", "Cortex-M4 · zephyr.elf", "Probe serial"]);
        assert_eq!(placeholders(&setup)[1].1, "${image:core-1/app}");

        for core in &mut setup.session.cores { core.label = "Cortex-M33".into(); }
        assert_eq!(names(&setup)[..2], ["Cortex-M33 (application) · freertos.elf", "Cortex-M33 (core-1) · zephyr.elf"]);
    }
}
