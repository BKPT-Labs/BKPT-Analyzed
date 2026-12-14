// SPDX-License-Identifier: GPL-3.0-or-later
use crate::DebugWorkspace;
use bkpt_debug_model::config::CoreRole;
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    Disableable, Sizable,
};
use va_gpui_kit::theme::Palette;

impl DebugWorkspace {
    pub fn select_session_core(
        &mut self,
        role: Option<CoreRole>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() {
            return Err("End the session before changing which cores to debug".into());
        }
        let setup = self.live.setup.as_ref().ok_or("Open a project first")?;
        setup.for_core(role.as_ref())?;
        self.live.single_core = role;
        cx.notify();
        Ok(())
    }

    pub(crate) fn core_choice(
        &self,
        id: &'static str,
        compact: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(setup) = &self.live.setup else {
            return div().into_any_element();
        };
        if setup.session.cores.len() < 2 {
            return div().into_any_element();
        }
        let selected = self.live.single_core.clone();
        let label = selected
            .as_ref()
            .and_then(|r| setup.session.core(r))
            .map_or("Debug multiple cores".into(), |c| c.label.clone());
        let entries = std::iter::once((None, "Debug multiple cores".to_string()))
            .chain(
                setup
                    .session
                    .cores
                    .iter()
                    .map(|c| (Some(c.role.clone()), format!("{} only", c.label))),
            )
            .collect::<Vec<_>>();
        let weak = cx.weak_entity();
        Button::new(id)
            .ghost()
            .small()
            .debug_selector(move || id.into())
            .when(compact, |button| button.child(crate::transport::transport_glyph("icons/list_tree.svg")))
            .when(!compact, |button| button.label(label.clone()))
            .dropdown_caret(true)
            .text_color(p.text_dim)
            .disabled(self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some())
            .tooltip(format!("Debug cores: {label}. Choose all configured cores or one core."))
            .dropdown_menu(move |mut menu, _, _| {
                for (role, label) in &entries {
                    let weak = weak.clone();
                    let role = role.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(role == selected)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if let Err(reason) = this.select_session_core(role.clone(), cx)
                                    {
                                        this.live.snapshot.record_error(reason);
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}
