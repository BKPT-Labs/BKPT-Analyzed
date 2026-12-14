// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    stack_preferences::StackPreference,
    workspace::button,
    DebugWorkspace,
};
use bkpt_debug_model::PanelId;
use gpui::{prelude::*, *};
use gpui_component::input::Input;
use va_gpui_kit::theme::{sp, Palette};

impl DebugWorkspace {
    pub(crate) fn submit_stack_expression(
        &mut self,
        parent: PanelId,
        frame: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.stack_expression_input(parent, frame).map(|i| i.text.clone()) else {
            return;
        };
        let expression = field.read(cx).value().to_string();
        match self.change_stack_preference(parent, Some(&expression), None, cx) {
            Ok(()) => field.update(cx, |field, cx| field.set_value("", window, cx)),
            Err(error) => {
                self.stack_input_errors.insert(parent, error);
            }
        }
        cx.notify();
    }

    fn stack_expression_input(&self, parent: PanelId, frame: Option<u32>) -> Option<&crate::live::PaneInput> {
        match frame {
            Some(frame) => self.live.stack_inspectors.get(&(parent, frame))?.input.as_ref(),
            None => self.live.inputs.get(&parent),
        }
    }

    pub(crate) fn stack_scope(&self, parent: PanelId) -> Option<String> {
        let role = &self.live.inputs.get(&parent)?.selection.core_role;
        self.core_stack_scope(role)
    }

    pub(crate) fn core_stack_scope(&self, role: &bkpt_debug_model::config::CoreRole) -> Option<String> {
        let setup = self.live.setup.as_ref()?;
        let hardware = &setup.local.hardware;
        serde_json::to_string(&(
            setup.root.to_string_lossy(),
            &hardware.probe_kind,
            &hardware.serial,
            role,
        ))
        .ok()
    }

    pub(crate) fn core_stack_preference(&self, role: &bkpt_debug_model::config::CoreRole) -> StackPreference {
        self.core_stack_scope(role).and_then(|k| self.stack_preferences.0.get(&k)).cloned().unwrap_or_default()
    }

    pub(crate) fn stack_preference(&self, parent: PanelId) -> StackPreference {
        if self.recordings.active() {
            if let Some(preference) = self.live.inputs.get(&parent).and_then(|input| self.recordings.preferences.get(&input.selection.core_role)) {
                return preference.clone();
            }
        }
        self.stack_scope(parent)
            .and_then(|k| self.stack_preferences.0.get(&k))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn change_stack_preference(
        &mut self,
        parent: PanelId,
        add: Option<&str>,
        remove: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let scope = self
            .stack_scope(parent)
            .ok_or("Configure a session first")?;
        if !self.stack_preferences.0.contains_key(&scope) && self.stack_preferences.0.len() >= 128 {
            return Err("Saved expression context limit reached".into());
        }
        let mut preference = self.stack_preference(parent);
        if let Some(expression) = add {
            preference.add(expression)?;
        }
        if let Some(expression) = remove {
            preference.expressions.retain(|e| e != expression);
        }
        self.stack_preferences.0.insert(scope, preference);
        self.stack_input_errors.remove(&parent);
        self.save_layout();
        self.sync_stack_inspectors(cx);
        Ok(())
    }

    pub(crate) fn stack_controls(
        &self,
        parent: PanelId,
        frame: Option<u32>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let preference = self.stack_preference(parent);
        let mut controls = div().flex().flex_wrap().items_center().gap(sp(6.))
            .child(div().flex_shrink_0().text_color(p.text_dim).child("Locals / Args"))
            .child(div().flex_shrink_0().text_color(p.text_dim).child("Expressions"));
        if let Some(input) = self.stack_expression_input(parent, frame) {
            controls = controls
                .child(div().flex_1().min_w(sp(80.)).max_w(sp(320.)).child(Input::new(&input.text)))
                .child(button(SharedString::from(format!("stack-expression-add-{}-{frame:?}", parent.0)), "Add", p)
                    .flex_shrink_0().on_click(cx.listener(move |this, _, window, cx| {
                        this.submit_stack_expression(parent, frame, window, cx);
                    })));
        }
        controls = controls.child(div().flex_1());
        if let Some(frame) = frame {
            controls = controls
                .child(div().text_color(p.text_faint).child(format!("frame #{frame}")))
                .child(button(SharedString::from(format!("frame-variables-refresh-{}-{frame}", parent.0)), "↻", p)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_stack_frame((parent, frame), cx);
                        this.sync_stack_inspectors(cx);
                        cx.notify();
                    })));
        }
        let mut body = div().flex().flex_col().px(sp(8.)).py(sp(4.)).gap(sp(4.)).child(controls);
        if frame.is_none() {
            for expression in preference.expressions {
                let remove = expression.clone();
                body = body.child(div().flex().items_center().gap(sp(6.))
                    .child(div().flex_1().min_w_0().child(expression.clone()))
                    .child(div().text_size(sp(9.)).text_color(p.text_dim).border_1()
                        .border_color(p.border).rounded(sp(2.)).px(sp(4.)).child("Expression"))
                    .child(div().text_color(p.text_faint).child("—"))
                    .child(button(SharedString::from(format!("stack-expression-remove-{}-{expression}", parent.0)), "×", p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = this.change_stack_preference(parent, None, Some(&remove), cx);
                        }))));
            }
            body = body.child(div().text_color(p.text_dim).child("Values update when this core is halted."));
        }
        if let Some(error) = self.stack_input_errors.get(&parent) {
            body = body.child(div().text_color(p.danger).child(error.clone()));
        }
        body.into_any_element()
    }
}
