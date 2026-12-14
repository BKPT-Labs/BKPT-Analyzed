// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Report, SystemGraphView, notes};
use crate::system_graph::look;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::Button,
    popover::{Popover, PopoverState},
};
use std::sync::Arc;
use util::ResultExt as _;
use va_gpui_kit::theme::{current_palette, sp};
use workspace::Workspace;

/// Lets the editor's popover menu open from one of the graph view's own buttons.
#[derive(IntoElement)]
struct PickerTrigger {
    button: Button,
    tooltip: &'static str,
    open: bool,
    radius: f32,
}

impl ui::Clickable for PickerTrigger {
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.button = self.button.on_click(handler);
        self
    }

    fn cursor_style(self, _: CursorStyle) -> Self {
        self
    }
}

impl ui::Toggleable for PickerTrigger {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }
}

impl RenderOnce for PickerTrigger {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        if self.open {
            look::tinted(self.button, self.radius, cx)
        } else {
            look::quiet(self.button.tooltip(self.tooltip), self.radius, cx)
        }
    }
}

impl SystemGraphView {
    /// Which commit the change marks are measured from: the last commit, or the
    /// point where this branch left a base branch the user picks.
    pub(in crate::system_graph) fn change_base_controls(&self, cx: &Context<Self>) -> Option<AnyElement> {
        self.design_identity()?;
        let repository = self.changes.repo.clone()?;
        let radius = self.view_radius;
        let branch_mode = self.changes.branch_base;
        let scope = |id: &'static str, label: &'static str, tooltip: &'static str, branch: bool| {
            Button::new(id).small().label(label).debug_selector(move || id.into()).tooltip(tooltip)
                .on_click(cx.listener(move |this, _, _, cx| this.set_change_branch_mode(branch, cx)))
        };
        let scopes = look::segmented("system-change-scope", vec![
            (scope("system-change-uncommitted", "Uncommitted", "Mark what the saved files change since the last commit", false), !branch_mode),
            (scope("system-change-branch", "Branch", "Mark everything changed since the merge base with a base branch, committed or not", true), branch_mode),
        ], radius, cx);
        let picker = branch_mode.then(|| {
            let selected = self.change_base_branch();
            let owner = cx.weak_entity();
            let repository_id = repository.entity_id();
            let on_select: git_ui::branch_picker::SelectBranchCallback = Arc::new(move |branch, _, cx| {
                owner.update(cx, |view, cx| view.set_change_base_branch(repository_id, branch.ref_name.clone(), cx)).log_err();
            });
            ui::PopoverMenu::new("system-change-base-picker")
                .menu(move |window, cx| {
                    let workspace = Workspace::for_window(window, cx)?.downgrade();
                    Some(git_ui::branch_picker::select_popover(workspace, Some(repository.clone()), selected.clone(), on_select.clone(), window, cx))
                })
                .trigger(PickerTrigger {
                    button: Button::new("system-change-base").small().label(self.change_base_name()).dropdown_caret(true)
                        .debug_selector(|| "system-change-base".into()),
                    tooltip: "Choose the base branch. Changes are measured from the merge base with it.",
                    open: false,
                    radius,
                })
                .anchor(Anchor::TopLeft)
        });
        Some(div().flex().flex_none().items_center().gap(sp(6.)).child(scopes).children(picker).into_any_element())
    }

    pub(in crate::system_graph) fn git_changes_menu(&self, cx: &Context<Self>) -> Option<AnyElement> {
        self.design_identity()?;
        let radius = self.view_radius;
        let owner = cx.weak_entity();
        let report = &self.changes.report;
        let label = if self.changes.message.is_some() {
            "Git changes".to_owned()
        } else {
            format!(
                "Git changes · {}/{} reviewed · {} off map",
                report.reviewed,
                report.modules.len(),
                report.unmapped.len()
            )
        };
        Some(Popover::new("system-git-changes-popover")
            .anchor(Anchor::TopRight)
            .trigger(super::super::look::quiet(
                Button::new("system-git-changes")
                    .small()
                    .label(label)
                    .debug_selector(|| "system-git-changes".into())
                    .tooltip("Changed modules and files in the current Git comparison"),
                radius, cx,
            ))
            .content(move |_, _, cx| {
                let Ok((report, info, ready)) = owner.read_with(cx, |view, _| (
                    view.changes.report.clone(),
                    view.change_description(),
                    !view.change_refresh_pending() && view.changes.message.is_none() && view.changes.report.notes_error.is_none(),
                )) else { return div().into_any_element() };
                let pending = report.modules.values().filter(|change| change.readable && !change.reviewed).count();
                let shown = report.clone();
                let review_owner = owner.clone();
                let row_owner = owner.clone();
                let count = report.order.len() + report.unmapped.len();
                let palette = current_palette(cx);
                let list = uniform_list("system-git-changes-list", count, cx.processor(
                    move |_: &mut PopoverState, range: std::ops::Range<usize>, _, cx| {
                        let mut rows = Vec::with_capacity(range.len());
                        let row = || div().w_full().h(sp(26.)).px(sp(6.)).flex().items_center().gap(sp(6.));
                        let label = |name: &str| div().flex_1().min_w_0().truncate().child(name.to_owned());
                        for index in range.start..range.end.min(report.order.len()) {
                            let id = &report.order[index];
                            let change = &report.modules[id];
                            let status = if change.reviewed { "Reviewed" } else if change.note.is_some() { "Changed" } else { "No agent note" };
                            let owner = row_owner.clone();
                            let selector = format!("system-change-{id}");
                            let id = id.clone();
                            rows.push(row().id(SharedString::from(selector.clone()))
                                .debug_selector(move || selector.clone()).cursor_pointer()
                                .hover(|row| row.bg(palette.surface_hover))
                                .child(label(&id)).child(div().text_color(palette.text_dim).child(status))
                                .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                                    owner.update(cx, |view, cx| {
                                        super::super::layers::matrix::reveal(view, &id, String::new());
                                        cx.notify();
                                    }).log_err();
                                    state.dismiss(window, cx);
                                })).into_any_element());
                        }
                        if range.end > report.order.len() {
                            let start = range.start.saturating_sub(report.order.len());
                            let length = range.end - report.order.len() - start;
                            for path in report.unmapped.iter().skip(start).take(length) {
                                rows.push(row().child(label(path)).child("Off map").into_any_element());
                            }
                        }
                        rows
                    }
                )).size_full();
                div().id("system-git-changes-menu").debug_selector(|| "system-git-changes-menu".into())
                    .w(sp(460.)).flex().flex_col().gap(sp(8.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Git changes"))
                    .child(div().flex().flex_wrap().gap(sp(6.))
                        .child(Button::new("system-mark-all-reviewed").small().label("Mark all as reviewed")
                            .debug_selector(|| "system-mark-all-reviewed".into())
                            .disabled(!ready || pending == 0)
                            .tooltip(format!("Mark {pending} changed modules with readable files as reviewed"))
                            .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                                review_owner.update(cx, |view, cx| view.mark_comparison_reviewed(&shown, cx)).log_err();
                                state.dismiss(window, cx);
                            }))))
                    .child(div().text_size(sp(10.)).text_color(palette.text_dim).child(info))
                    .when(count > 0, |menu| menu.child(div().h(sp(26. * count.min(14) as f32)).child(list)))
                    .into_any_element()
            }).into_any_element())
    }

    fn mark_comparison_reviewed(&mut self, shown: &Arc<Report>, cx: &mut Context<Self>) {
        if self.change_refresh_pending()
            || !Arc::ptr_eq(shown, &self.changes.report)
            || shown.notes_error.is_some()
            || self.changes.message.is_some()
        {
            self.error = Some("Git changes were refreshed. Open the current comparison before marking it reviewed.".into());
            cx.notify();
            return;
        }
        let Some(key) = self.changes.key.clone() else {
            return;
        };
        let report = shown.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { notes::mark_all_reviewed(&key, &report) })
                .await;
            this.update(cx, |view, cx| {
                if let Err(error) = result {
                    view.error = Some(error.to_string());
                }
                view.changes.dirty = true;
                view.refresh_changes(cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
}
