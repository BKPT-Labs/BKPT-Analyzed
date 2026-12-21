// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared per-core SVD browser. Toolkit owns parsing, access policy and acquisition.
use crate::{symbols::image_badge, workspace::button, DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::{config::CoreRole, PanelId};
use bkpt_debug_runtime::{Command, SvdRegister, SymbolWatch, WatchSource};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
    Sizable,
};
use std::collections::{BTreeMap, BTreeSet};
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Default)]
pub(crate) struct PeripheralUi {
    pub(crate) scroll: BTreeMap<PanelId, ScrollHandle>,
    pub(crate) open: BTreeSet<(PanelId, String)>,
}
impl DebugWorkspace {
    pub(crate) fn refresh_peripherals(&mut self, panel: PanelInstance, cx: &mut Context<Self>) {
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return;
        };
        if self.live.snapshot.busy.is_some() {
            return;
        }
        let role = input.selection.core_role.clone();
        if self
            .live
            .setup
            .as_ref()
            .and_then(|s| s.svd(&role))
            .is_none()
        {
            return;
        }
        let filter = input.text.read(cx).value().to_string();
        self.peripheral_ui.scroll.entry(panel.id).or_default();
        self.command(
            Command::Peripherals {
                panel: panel.id,
                role,
                filter,
            },
            cx,
        );
    }
    pub(crate) fn monitor_peripheral(
        &mut self,
        role: CoreRole,
        mut intent: SymbolWatch,
        source: WatchSource,
        cx: &mut Context<Self>,
    ) {
        intent.source = source;
        let mut watches = self.symbol_watch_intents(&role);
        if let Some(old) = watches
            .iter_mut()
            .find(|w| w.image == intent.image && w.name == intent.name)
        {
            intent.graph = old.graph;
            intent.interval_ms = old.interval_ms;
            *old = intent;
        } else {
            watches.push(intent);
        }
        self.set_symbol_watches(role, watches, cx);
    }
    pub(crate) fn peripherals_view(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .text_size(sp(11.5))
            .text_color(p.text);
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return body
                .child("Configure a core in Setup.")
                .into_any_element();
        };
        let role = &input.selection.core_role;
        let path = self.live.setup.as_ref().and_then(|s| s.svd(role));
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(sp(4.))
                .p(sp(5.))
                .child(Input::new(&input.text).small().flex_1())
                .child(button(("svd-refresh", panel.id.0), "Refresh", p).on_click(
                    cx.listener(move |this, _, _, cx| this.refresh_peripherals(panel, cx)),
                )),
        );
        let Some(path) = path else {
            return body.child(div().p(sp(10.)).child("Choose peripheral register descriptions under Setup > Debug > CPUs & firmware > Edit firmware & peripherals, then Save.")
                .child(button(("svd-targets",panel.id.0), "Setup", p)
                    .on_click(cx.listener(|this, _, _, cx| this.reveal_panel(PanelKind::Targets, cx)))))
                .into_any_element();
        };
        let detail = path.display().to_string();
        body = body.child(
            div()
                .px(sp(8.))
                .pb(sp(5.))
                .flex()
                .gap(sp(5.))
                .child(image_badge(&self.core_label(role), p))
                .child(
                    div()
                        .id(("svd-file", panel.id.0))
                        .text_ellipsis()
                        .overflow_hidden()
                        .text_color(p.text_dim)
                        .tooltip(move |w, cx| Tooltip::new(detail.clone()).build(w, cx))
                        .child(
                            path.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        ),
                ),
        );
        let Some(catalog) = self.live.snapshot.peripherals.get(&panel.id) else {
            return body
                .child("Refresh to load the SVD register tree.")
                .into_any_element();
        };
        if catalog.path != path || &catalog.role != role {
            return body
                .child("SVD binding changed. Refresh Peripherals.")
                .into_any_element();
        }
        if catalog.loading {
            return body
                .child("Loading register descriptions…")
                .into_any_element();
        }
        if let Some(error) = &catalog.error {
            return body
                .child(div().p(sp(8.)).text_color(p.danger).child(error.clone()))
                .into_any_element();
        }
        let mut groups: BTreeMap<&str, Vec<(usize, &SvdRegister)>> = BTreeMap::new();
        for (i, row) in catalog.registers.iter().enumerate() {
            groups.entry(&row.peripheral).or_default().push((i, row));
        }
        let mut tree = div()
            .id(("svd-tree", panel.id.0))
            .when_some(self.peripheral_ui.scroll.get(&panel.id), |tree, handle| tree.track_scroll(handle))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_x_hidden()
            .overflow_y_scroll();
        for (name, registers) in groups {
            let key = (panel.id, name.to_owned());
            let open = self.peripheral_ui.open.contains(&key) || !catalog.filter.is_empty();
            let description = registers[0]
                .1
                .peripheral_description
                .clone()
                .unwrap_or_default();
            let base = registers[0]
                .1
                .base_address
                .map(|a| format!("0x{a:08X}"))
                .unwrap_or_default();
            tree = tree.child(
                div()
                    .id(SharedString::from(format!(
                        "svd-group-{}-{name}",
                        panel.id.0
                    )))
                    .flex()
                    .items_center()
                    .gap(sp(6.))
                    .px(sp(7.))
                    .py(sp(5.))
                    .cursor_pointer()
                    .bg(p.surface)
                    .border_b_1()
                    .border_color(p.border)
                    .tooltip(move |w, cx| Tooltip::new(description.clone()).build(w, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.peripheral_ui.open.remove(&key) {
                            this.peripheral_ui.open.insert(key.clone());
                        }
                        cx.notify();
                    }))
                    .child(if open { "▾" } else { "▸" })
                    .child(name.to_owned())
                    .child(
                        div()
                            .text_color(p.text_faint)
                            .text_size(sp(10.))
                            .child(format!("{} · {base}", registers.len())),
                    ),
            );
            if !open {
                continue;
            }
            for (index, row) in registers {
                tree = tree.child(self.peripheral_row(panel, role, index, row, p, cx));
                let key = (panel.id, format!("{}.{}", row.peripheral, row.register));
                if self.peripheral_ui.open.contains(&key) {
                    let value = self.peripheral_value(role, row);
                    for field in &row.fields {
                        let value = value
                            .map(|v| {
                                let mask = if field.bit_width >= 32 {
                                    u32::MAX
                                } else {
                                    (1u32 << field.bit_width) - 1
                                };
                                let bits = v.checked_shr(field.bit_offset).unwrap_or(0) & mask;
                                let meaning = field
                                    .enumerated_values
                                    .iter()
                                    .find(|e| e.value == Some(bits))
                                    .map(|e| e.name.as_str())
                                    .unwrap_or("");
                                format!("0x{bits:X} {meaning}")
                            })
                            .unwrap_or_else(|| "—".into());
                        let description = field.description.clone();
                        tree = tree.child(
                            div()
                                .id(SharedString::from(format!(
                                    "svd-field-{}-{index}-{}",
                                    panel.id.0, field.name
                                )))
                                .pl(sp(28.))
                                .pr(sp(8.))
                                .h(sp(24.))
                                .min_w_0()
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .gap(sp(6.))
                                .tooltip(move |w, cx| {
                                    Tooltip::new(description.clone()).build(w, cx)
                                })
                                .child(div().w(sp(54.)).flex_shrink_0().text_color(p.text_faint).child(format!(
                                    "[{}:{}]",
                                    field.bit_offset + field.bit_width.saturating_sub(1),
                                    field.bit_offset
                                )))
                                .child(
                                    div()
                                        .w(sp(100.))
                                        .min_w(sp(48.))
                                        .text_ellipsis()
                                        .overflow_hidden()
                                        .child(field.name.clone()),
                                )
                                .child(svd_description(field.description.as_str(), p))
                                .child(div().w(sp(90.)).flex_shrink_0().text_ellipsis().overflow_hidden().font_family(MONO_FONT).child(value)),
                        );
                    }
                    if let Some(error) = &row.fields_error {
                        tree = tree.child(
                            div()
                                .pl(sp(26.))
                                .text_color(p.danger)
                                .child(error.to_string()),
                        );
                    }
                }
            }
        }
        if catalog.registers.is_empty() {
            tree = tree.child("No registers match this search.");
        }
        body.child(tree).into_any_element()
    }
    fn peripheral_value(&self, role: &CoreRole, row: &SvdRegister) -> Option<u32> {
        let watch = self.live.snapshot.live_watches.get(role)?;
        if watch.pending
            || watch.error.is_some()
            || !watch
                .context
                .as_ref()?
                .current(self.live.snapshot.connection.as_ref())
        {
            return None;
        }
        let intent = SymbolWatch::from_peripheral(row).ok()?;
        let row = watch.rows.iter().find(|r| {
            r.intent.enabled
                && r.intent.peripheral == intent.peripheral
                && r.intent.elf == intent.elf
        })?;
        // A hardware value is current only while its capture runs.
        if row.intent.source.hardware()
            && (watch.capture_error.is_some() || !watch.hardware.as_ref().is_some_and(|capture| capture.state == "running"))
        {
            return None;
        }
        row.value
            .as_ref()
            .and_then(|v| v.value.scalar.as_ref().map(|s| s.value as u32))
            .or_else(|| row.hardware_value.as_ref().map(|v| v.value as u32))
    }
    fn peripheral_row(
        &self,
        panel: PanelInstance,
        role: &CoreRole,
        index: usize,
        row: &SvdRegister,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (panel.id, format!("{}.{}", row.peripheral, row.register));
        let open = self.peripheral_ui.open.contains(&key);
        let value = self
            .peripheral_value(role, row)
            .map(|v| format!("0x{v:08X}"))
            .unwrap_or_else(|| "—".into());
        let detail = format!(
            "{}\n{} · {}{}",
            row.description,
            row.address.as_deref().unwrap_or("Address unavailable"),
            row.metadata
                .as_ref()
                .map(|m| m.access.as_str())
                .unwrap_or("unknown"),
            row.reset_value
                .map(|v| format!(" · reset 0x{v:08X}"))
                .unwrap_or_default()
        );
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .overflow_hidden()
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .gap(sp(5.))
                    .px(sp(7.))
                    .h(sp(29.))
                    .child(
                        button(
                            SharedString::from(format!("svd-expand-{}-{index}", panel.id.0)),
                            if open { "▾" } else { "▸" },
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.peripheral_ui.open.remove(&key) {
                                this.peripheral_ui.open.insert(key.clone());
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "svd-register-{}-{index}",
                                panel.id.0
                            )))
                            .w(sp(130.))
                            .min_w(sp(55.))
                            .text_ellipsis()
                            .overflow_hidden()
                            .tooltip(move |w, cx| Tooltip::new(detail.clone()).build(w, cx))
                            .child(row.display_name.as_ref().unwrap_or(&row.register).clone()),
                    )
                    .child(
                        svd_description(&row.description, p)
                            .id(SharedString::from(format!("svd-description-{}-{index}", panel.id.0)))
                            .tooltip({
                                let description = row.description.clone();
                                move |w, cx| Tooltip::new(description.clone()).build(w, cx)
                            }),
                    )
                    .child(
                        div()
                            .w(sp(90.))
                            .flex_shrink_0()
                            .text_size(sp(10.))
                            .font_family(MONO_FONT)
                            .text_color(p.text_dim)
                            .child(value),
                    )
                    .child(div().flex_shrink_0().child(self.peripheral_actions(panel, role, index, row, p, cx))),
            )
            .into_any_element()
    }
    fn peripheral_actions(
        &self,
        panel: PanelInstance,
        role: &CoreRole,
        index: usize,
        row: &SvdRegister,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let intent = SymbolWatch::from_peripheral(row);
        let data_trace = self.core_feature_visible(Some(role), "hardware_trace");
        let reason=row.error.as_ref().map(ToString::to_string).unwrap_or_else(||if row.requires_consent {"SVD describes read side effects; use hardware observation where supported.".into()} else {"Poll adds bus traffic. Hardware data trace observes CPU accesses; DMA-only changes require polling. Break actions halt the core.".into()});
        let weak = cx.weak_entity();
        let role = role.clone();
        let watches = self.symbol_watch_intents(&role);
        let existing = intent.as_ref().ok().and_then(|i| {
            watches
                .iter()
                .find(|w| w.name == i.name && w.image == i.image)
        });
        let label = existing
            .filter(|w| w.enabled)
            .map(|w| match w.source {
                WatchSource::Poll => "Polling",
                WatchSource::Halt => "On halt",
                _ => self.live.snapshot.live_watches.get(&role)
                    .map(|state| state.watch_status(w, self.live.snapshot.connection.as_ref()))
                    .unwrap_or("Not started"),
            })
            .unwrap_or("Monitor");
        Button::new(SharedString::from(format!(
            "svd-action-{}-{index}",
            panel.id.0
        )))
        .ghost()
        .xsmall()
        .label(label)
        .dropdown_caret(true)
        .text_color(p.text_dim)
        .tooltip(reason)
        .dropdown_menu(move |mut menu, _, _| {
            let Ok(intent) = &intent else {
                return menu
                    .item(PopupMenuItem::new("Register metadata unavailable").disabled(true));
            };
            for (source, label) in [
                (WatchSource::Halt, "Snapshot on halt"),
                (WatchSource::Poll, "Poll value"),
                (WatchSource::DataWrite, "DWT · trace writes"),
                (WatchSource::DataRead, "DWT · trace reads"),
                (WatchSource::DataAccess, "DWT · trace reads and writes"),
            ] {
                if source.hardware() && !data_trace { continue; }
                let weak = weak.clone();
                let role = role.clone();
                let intent = intent.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .disabled(!source.hardware() && !intent.read_safe())
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.monitor_peripheral(role.clone(), intent.clone(), source, cx);
                                this.reveal_panel(PanelKind::Symbols, cx);
                                if source.hardware() {
                                    this.reveal_panel(PanelKind::HardwareTrace, cx);
                                }
                            });
                        }),
                );
            }
            for (access, label) in [
                ("write", "Break on write"),
                ("read", "Break on read"),
                ("read_write", "Break on read or write"),
            ] {
                let weak = weak.clone();
                let role = role.clone();
                let mut intent = intent.clone();
                let label = if intent.read_safe() {
                    label.to_owned()
                } else {
                    intent.peripheral.as_mut().unwrap().allow_watchpoint_reads = true;
                    format!("{label} · allow GDB reads with side effects")
                };
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        let context = this.catalog_context(&role);
                        this.command(
                            Command::SymbolWatchpoint {
                                context,
                                symbol: intent.clone(),
                                access: access.into(),
                            },
                            cx,
                        );
                        this.reveal_panel(PanelKind::Breakpoints, cx);
                    });
                }));
            }
            let weak = weak.clone();
            let role = role.clone();
            let name = intent.name.clone();
            menu.item(
                PopupMenuItem::new("Stop monitoring").on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        let mut watches = this.symbol_watch_intents(&role);
                        watches.retain(|w| w.peripheral.is_none() || w.name != name);
                        this.set_symbol_watches(role.clone(), watches, cx);
                    });
                }),
            )
        })
        .into_any_element()
    }
}

fn svd_description(description: &str, p: &Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .whitespace_nowrap()
        .text_ellipsis()
        .overflow_hidden()
        .text_color(p.text_dim)
        .child(description.split_whitespace().collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::{CoreRole, DebugWorkspace, PanelKind};
    use gpui::AppContext;

    #[gpui::test]
    fn svd_catalog_lives_until_the_lane_is_discarded(cx: &mut gpui::TestAppContext) {
        use std::sync::Arc;
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |ws, cx| {
            let role: CoreRole = "application".into();
            let panel = PanelKind::Peripherals.primary();
            let catalog = Arc::new(bkpt_debug_runtime::PeripheralCatalog {
                role,
                path: "test.svd".into(),
                generation: 2,
                filter: "STATUS".into(),
                loading: false,
                registers: vec![],
                error: None,
            });
            ws.live.snapshot.peripherals.insert(panel.id, catalog.clone());
            let key = (panel.id, "PORT".to_string());
            ws.peripheral_ui.open.insert(key.clone());
            ws.peripheral_ui.scroll.entry(panel.id).or_default();
            ws.close_lane(panel, false, cx);
            assert!(Arc::ptr_eq(&catalog, &ws.live.snapshot.peripherals[&panel.id]));
            assert!(ws.peripheral_ui.open.contains(&key));
            assert!(ws.peripheral_ui.scroll.contains_key(&panel.id));
            ws.close_lane(panel, true, cx);
            assert!(!ws.live.snapshot.peripherals.contains_key(&panel.id));
            assert!(!ws.peripheral_ui.open.contains(&key));
            assert!(!ws.peripheral_ui.scroll.contains_key(&panel.id));
        });
    }
}
