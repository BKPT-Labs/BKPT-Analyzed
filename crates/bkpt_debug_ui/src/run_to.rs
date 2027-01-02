// SPDX-License-Identifier: GPL-3.0-or-later
//! Setting a destination is a saved preference, never an execution command.
use crate::{DebugEvent, DebugWorkspace, PanelKind};
use bkpt_debug_model::config::{CoreRole, ImageId, RunTo};
use bkpt_debug_runtime::{source_index::choose_image, SourceContext};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    dialog::DialogButtonProps,
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    notification::Notification,
    WindowExt,
};
use std::path::Path;
use va_gpui_kit::theme::sp;

impl DebugWorkspace {
    pub(crate) fn run_to_destination(&self, role: &CoreRole) -> Option<&RunTo> {
        self.live.setup.as_ref()
            .and_then(|setup| setup.session.core(role))
            .and_then(|core| core.run_to.as_ref())
    }

    pub(crate) fn run_to_edit_blocker(&self) -> Option<String> {
        if self.recordings.active() { return Some("Leave Recorded mode before changing Run to".into()); }
        if self.live.saving { return Some("Wait for the current settings save".into()); }
        if self.live.editing { return Some("Save or cancel the target configuration before changing Run to".into()); }
        self.live.snapshot.busy.as_ref().map(|busy| format!("Wait for the current operation: {busy}"))
    }

    pub(crate) fn source_role(&self, view: &Entity<crate::native_source::SourceView>) -> Option<CoreRole> {
        self.code_sources
            .inputs
            .iter()
            .find(|(_, input)| *input == view)
            .map(|(r, _)| r.clone())
            .or_else(|| {
                self.presentations
                    .views
                    .get(&PanelKind::Source)?
                    .selected
                    .clone()
            })
            .or_else(|| self.live.single_core.clone())
    }
    pub(crate) fn source_run_to(
        &mut self,
        path: &Path,
        view: &Entity<crate::native_source::SourceView>,
        word: &str,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(role) = self.source_role(view) else {
            return;
        };
        let role = self.file_role(&role, path).clone();
        // Run to names a function, so unsaved edits elsewhere in the file do not
        // change where it stops.
        let result = if view.read(cx).buffer_revision(cx) != revision {
            Err("The file changed while the click was handled; try Set Run to again".into())
        } else {
            self.set_run_to_symbol(
                &role,
                self.source_image_at(&role, path).as_deref(),
                word,
                cx,
            )
        };
        if let Err(reason) = result {
            self.code_sources.marker_messages.insert(role, reason);
        }
        cx.notify();
    }
    pub(crate) fn set_run_to_symbol(
        &mut self,
        role: &CoreRole,
        preferred: Option<&str>,
        symbol: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(reason) = self.run_to_edit_blocker() { return Err(reason); }
        let index = self
            .code_sources
            .index
            .as_ref()
            .ok_or("Reading compiled functions; try again shortly")?;
        let owners = index
            .images
            .iter()
            .filter_map(|((r, image), data)| {
                let data = data.as_ref().ok()?;
                if r != role || !data.functions.contains(symbol) {
                    return None;
                }
                if let Some(connection) = &self.live.snapshot.connection {
                    let context = SourceContext::capture(connection, role, &image.0)?;
                    if context.artifact != data.identity {
                        return None;
                    }
                }
                Some(image.0.clone())
            })
            .collect::<Vec<_>>();
        if owners.is_empty() {
            return Err(format!(
                "‘{symbol}’ is not a compiled function in this CPU’s firmware. Build the project and choose a function from its ELF images"
            ));
        }
        let image = choose_image(&owners, preferred).ok_or(
            "This function belongs to multiple images. Choose its image in the Run to menu",
        )?;
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        let core = setup
            .session
            .cores
            .iter_mut()
            .find(|c| &c.role == role)
            .ok_or("Unknown core")?;
        core.run_to = Some(RunTo {
            image_id: ImageId(image),
            symbol: symbol.into(),
            extra: Default::default(),
        });
        setup.session.validate()?;
        self.live.saving = true;
        self.code_sources.marker_messages.remove(role);
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
        Ok(())
    }
    pub(crate) fn run_to_picker(
        &mut self,
        role: CoreRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.run_to_edit_blocker() {
            window.push_notification(Notification::error(reason), cx);
            return;
        }
        self.ensure_source_index(cx);
        let Some(core) = self.live.setup.as_ref().and_then(|s| s.session.core(&role)) else {
            return;
        };
        let images = core
            .images
            .iter()
            .map(|i| i.id.0.clone())
            .collect::<Vec<_>>();
        let selected = core
            .run_to
            .as_ref()
            .map(|d| d.image_id.0.clone())
            .or_else(|| self.source_image(&role))
            .unwrap_or_default();
        let symbol = core
            .run_to
            .as_ref()
            .map(|d| d.symbol.clone())
            .unwrap_or_default();
        let symbol = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(symbol)
                .placeholder("Function name")
        });
        let image = cx.new(|cx| InputState::new(window, cx).default_value(selected));
        let weak = cx.weak_entity();
        let focus = symbol.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let selected = image.read(cx).value().to_string();
            let image_field = image.clone();
            let choices = images.clone();
            let weak = weak.clone();
            let role = role.clone();
            let input = symbol.clone();
            let image = image.clone();
            dialog.title("Set Run to destination")
                .child(div().debug_selector(|| "run-to-function".into()).py(sp(6.)).child(Input::new(&symbol)))
                .when(images.len() > 1, |dialog| dialog.child(
                    Button::new("run-to-image").ghost().label(if selected.is_empty() { "Image: automatic".into() } else { format!("Image: {selected}") })
                        .dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
                            for choice in &choices {
                                let choice = choice.clone();
                                let field = image_field.clone();
                                menu = menu.item(PopupMenuItem::new(choice.clone()).on_click(move |_, window, cx| {
                                    field.update(cx, |s, cx| s.set_value(choice.clone(), window, cx));
                                }));
                            }
                            menu
                        })
                ))
                .child(div().text_size(sp(12.)).child("Start resets the CPU and stops at this function. Attach keeps its normal behavior. You can also use Run to while paused. Saving does not connect to or run the target."))
                .confirm().button_props(DialogButtonProps::default().ok_text("Save")).on_ok(move |_, window, cx| {
                    let name = input.read(cx).value().trim().to_owned();
                    let image = image.read(cx).value().to_string();
                    let result = weak.update(cx, |this, cx| this.set_run_to_symbol(&role, (!image.is_empty()).then_some(image.as_str()), &name, cx));
                    match result {
                        Ok(Ok(())) => true,
                        Ok(Err(error)) => { window.push_notification(Notification::error(error), cx); false },
                        Err(_) => false,
                    }
                })
        });
        focus.update(cx, |input, cx| input.focus(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use crate::{DebugEvent, DebugWorkspace};
    use gpui::{AppContext, Entity, TestAppContext};
    use bkpt_debug_runtime::{config::Setup, source_index::{ImageSources, SourceIndex}};
    use std::{cell::RefCell, rc::Rc};

    fn offline_workspace(cx: &mut TestAppContext) -> Entity<DebugWorkspace> {
        cx.new(|_| {
            let mut workspace = DebugWorkspace::new();
            let mut setup = Setup::draft(std::env::temp_dir());
            let mut worker = setup.session.cores[0].clone();
            worker.role = "worker".into();
            worker.label = "Worker".into();
            setup.session.cores.push(worker);
            workspace.code_sources.index = Some(SourceIndex {
                images: setup.session.cores.iter().map(|core| {
                    ((core.role.clone(), "app".into()), Ok(ImageSources {
                        code: Default::default(), ambiguous_zero: Default::default(), identity: core.role.0.clone(), files: Default::default(),
                        functions: ["main".into(), "worker_entry".into()].into(), built: None,
                    }))
                }).collect(),
            });
            workspace.live.setup = Some(setup);
            workspace
        })
    }

    #[gpui::test]
    fn saving_run_to_before_connecting_only_saves_the_selected_cpu(cx: &mut TestAppContext) {
        let workspace = offline_workspace(cx);
        let saved = Rc::new(RefCell::new(Vec::new()));
        let observed = saved.clone();
        let _subscription = cx.update(|cx| cx.subscribe(&workspace, move |_, event, _| {
            if let DebugEvent::SaveSetup(setup) = event { observed.borrow_mut().push(setup.clone()); }
        }));
        workspace.update(cx, |workspace, cx| {
            workspace.set_run_to_symbol(&"worker".into(), None, "worker_entry", cx).unwrap();
            assert!(workspace.live.snapshot.connection.is_none());
            assert!(workspace.live.snapshot.busy.is_none());
            assert!(workspace.live.saving);
        });
        let saved = saved.borrow();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].session.cores[0].run_to.is_none());
        let destination = saved[0].session.core(&"worker".into()).unwrap().run_to.as_ref().unwrap();
        assert_eq!(destination.image_id.0, "app");
        assert_eq!(destination.symbol, "worker_entry");
    }

    #[gpui::test]
    fn run_to_rejects_unknown_functions_and_unfinished_configuration_edits(cx: &mut TestAppContext) {
        let workspace = offline_workspace(cx);
        workspace.update(cx, |workspace, cx| {
            let role = "application".into();
            assert!(workspace.set_run_to_symbol(&role, None, "missing_function", cx).unwrap_err().contains("not a compiled function"));
            assert!(!workspace.live.saving);
            workspace.live.editing = true;
            assert!(workspace.set_run_to_symbol(&role, None, "main", cx).unwrap_err().contains("Save or cancel"));
            assert!(!workspace.live.saving);
            assert!(workspace.live.setup.as_ref().unwrap().session.core(&role).unwrap().run_to.is_none());
        });
    }
}
