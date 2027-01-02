// SPDX-License-Identifier: GPL-3.0-or-later
//! Symbol browsing and navigation share the catalog's explicit core/image identity.
use crate::{workspace::button, DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::{
    self as m,
    config::{CoreRole, ImageId},
};
use bkpt_debug_runtime::{Command, Symbol, SymbolContext, SymbolWatch};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
    scroll::{Scrollbar, ScrollbarShow},
    Disableable, IconName, Sizable,
};
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

impl DebugWorkspace {
    fn awaiting_firmware(&self) -> bool {
        self.live.snapshot.connection.is_none()
            && self.live.setup.as_ref().is_some_and(|setup| setup.has_draft_firmware())
    }

    pub(crate) fn schedule_symbol_search(&mut self, panel: PanelInstance, cx: &mut Context<Self>) {
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return;
        };
        if self
            .live
            .symbol_requested
            .get(&panel.id)
            .is_some_and(|(context, filter)| {
                context.role == input.selection.core_role
                    && filter == input.text.read(cx).value().as_str()
            })
        {
            self.live.symbol_searches.remove(&panel.id);
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.refresh_symbols(panel, cx);
            }) {
                log::debug!("Symbols closed during search: {error}");
            }
        });
        self.live.symbol_searches.insert(panel.id, Some(task));
    }

    pub(crate) fn refresh_symbols(&mut self, panel: PanelInstance, cx: &mut Context<Self>) {
        self.live.symbol_searches.remove(&panel.id);
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return;
        };
        if self.live.snapshot.busy.is_some() || self.awaiting_firmware() {
            // The next idle snapshot retries the latest input, including an empty filter.
            self.live.symbol_searches.insert(panel.id, None);
            return;
        }
        let role = input.selection.core_role.clone();
        let filter = input.text.read(cx).value().to_string();
        self.live.symbol_scroll.entry(panel.id).or_default().scroll_to_item(0, ScrollStrategy::Top);
        let image = input.selection.image_id.as_ref().map(|i| i.0.clone());
        self.live
            .symbol_requested
            .insert(panel.id, (self.catalog_context(&role), filter.clone()));
        self.command(
            Command::Symbols {
                panel: panel.id,
                role,
                filter,
                image,
            },
            cx,
        );
    }
    pub(crate) fn catalog_context(&self, role: &CoreRole) -> SymbolContext {
        let connection = self.live.snapshot.connection.as_ref();
        let core = connection.and_then(|c| c.cores().get(role));
        SymbolContext {
            role: role.clone(),
            session: core.and(connection).map(|c| c.session_id().into()),
            source_revision: core.map(|c| c.source_revision),
            identities: core.map(|c| c.artifacts.clone()).unwrap_or_default(),
        }
    }
    pub(crate) fn sync_symbols(&mut self, cx: &mut Context<Self>) {
        if self.live.snapshot.busy.is_some() {
            return;
        }
        let revision = self.live.snapshot.symbols_revision;
        if std::mem::replace(&mut self.live.symbols_revision, revision) != revision {
            self.live.symbol_requested.clear();
        }
        for panel in self
            .visible_lanes()
            .into_iter()
            .filter(|p| p.kind == PanelKind::Symbols)
        {
            let Some(input) = self.live.inputs.get(&panel.id) else {
                continue;
            };
            if let Some(search) = self.live.symbol_searches.get(&panel.id) {
                if search.is_none() {
                    self.refresh_symbols(panel, cx);
                }
                continue;
            }
            let context = self.catalog_context(&input.selection.core_role);
            if self.live.snapshot.symbols.get(&panel.id).is_some_and(|catalog| {
                !catalog.loading && catalog.error.is_none()
                    && catalog.context.role == context.role
                    && catalog.context.current(self.live.snapshot.connection.as_ref())
            }) {
                self.live.symbol_requested.entry(panel.id).or_insert_with(|| {
                    (context, self.live.snapshot.symbols[&panel.id].filter.clone())
                });
                continue;
            }
            if self.live.symbol_requested.get(&panel.id).map(|(requested, _)| requested) != Some(&context) {
                self.refresh_symbols(panel, cx);
            }
        }
        if self.recordings.active() { return; }
        self.flush_pending_symbol_watches(cx);
        let Some(connection) = self.live.snapshot.connection.as_ref() else {
            return;
        };
        let session = connection.session_id().to_owned();
        // A core that has not started takes its watches and its capture when it has.
        let roles: Vec<_> = connection.cores().keys()
            .filter(|role| !self.live.snapshot.controls.waits_to_start(role)).cloned().collect();
        for role in roles {
            if self
                .live
                .watch_restored
                .insert((session.clone(), role.clone()))
            {
                let limit = self.core_stack_preference(&role).watch_history;
                let current = self.live.snapshot.live_watches.get(&role).map(|watch| watch.history_limit).unwrap_or_default();
                if current != limit {
                    self.command(Command::SetWatchHistory { role: role.clone(), limit }, cx);
                }
                let watches = self.symbol_watch_intents(&role);
                if !watches.is_empty() {
                    self.command(Command::SetSymbolWatches { role, watches }, cx);
                    continue;
                }
            }
            if let Some(command) = self.restore_capture_command(&role) {
                self.command(command, cx);
            }
        }
    }
    pub(crate) fn symbols_view(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.awaiting_firmware() {
            return div().w_full().min_w_0().p(sp(8.)).whitespace_normal().text_size(sp(11.5)).text_color(p.text_dim)
                .child("Build firmware or choose an ELF in Setup > Debug > CPUs & firmware.")
                .into_any_element();
        }
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return div()
                .child("Configure ELF images in Setup.")
                .into_any_element();
        };
        let mut body = div()
            .id(("symbols", panel.id.0))
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .text_size(sp(11.5))
            .text_color(p.text);
        body =
            body.child(
                div()
                    .flex()
                    .gap(sp(6.))
                    .p(sp(6.))
                    .items_center()
                    .child(div().flex_1().min_w_0()
                        .on_action(|_: &gpui_component::input::Enter, _, cx| cx.stop_propagation())
                        .debug_selector(move || format!("symbol-filter-{}", panel.id.0))
                        .child(Input::new(&input.text).cleanable(true)))
                    .child(button(("symbol-search", panel.id.0), "Refresh", p).on_click(
                        cx.listener(move |this, _, _, cx| this.refresh_symbols(panel, cx)),
                    )),
            );
        if self.has_memory_pin(panel.id) {
            body = body.child(div().id(("symbol-editor", panel.id.0)).min_h_0().overflow_y_scroll()
                .child(self.memory_header(panel, p, cx)));
        }
        let mut rows = div()
            .id(("symbol-rows", panel.id.0))
            .flex_1()
            .min_h_0()
            .px(sp(8.))
            .pb(sp(8.))
            .flex()
            .flex_col()
            .gap(sp(3.));
        body = body.children(self.watched_rows(panel, &input.selection.core_role, |watch| watch.peripheral.is_none() && watch.rtos.is_none(), p, cx));
        let Some(catalog) = self.live.snapshot.symbols.get(&panel.id) else {
            return body
                .child(rows.child("Loading symbols from the configured ELF images…"))
                .into_any_element();
        };
        if let Some(error) = &catalog.error {
            rows = rows.child(div().text_color(p.danger).child(error.clone()));
        }
        let current = catalog.context.current(self.live.snapshot.connection.as_ref());
        let label = if catalog.loading {
            "Reading ELF symbols…"
        } else if !current {
            "ELF context changed · refresh Symbols"
        } else if catalog.context.session.is_some() {
            "Data symbols · loaded images"
        } else {
            "Data symbols · configured ELF files"
        };
        rows = rows.child(
            div()
                .mt(sp(6.))
                .mb(sp(4.))
                .text_color(p.text_dim)
                .child(label),
        );
        let count = catalog.symbols.len();
        let generation = catalog.generation;
        let context = catalog.context.clone();
        let handle = self.live.symbol_scroll.get(&panel.id).cloned().unwrap_or_default();
        let palette = *p;
        let list = uniform_list(
            ("symbol-rows-list", panel.id.0),
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let _timing = this.perf.scope(crate::perf::Scope::SymbolRows);
                let Some(catalog) = this.live.snapshot.symbols.get(&panel.id)
                    .filter(|catalog| catalog.generation == generation && catalog.context == context)
                else { return Vec::new(); };
                let current = catalog.context.current(this.live.snapshot.connection.as_ref());
                let intents = this.symbol_watch_intents(&catalog.context.role);
                let p = &palette;
                let mut built = Vec::with_capacity(range.len());
                for index in range {
                    let Some(symbol) = catalog.symbols.get(index) else { continue; };
                    let watched = intents
                        .iter()
                        .any(|i| i.image == symbol.image_id && i.name == symbol.name);
                    let context = catalog.context.clone();
                    let chosen = symbol.clone();
                    let edit = symbol.clone();
                    let edit_context = context.clone();
                    let detail = format!(
                        "{}\n{} · {}\n0x{:08x} · {} bytes · {}",
                        symbol.name,
                        this.core_label(&context.role),
                        symbol.image_id,
                        symbol.address,
                        symbol.size,
                        symbol.elf.display()
                    );
                    built.push(
                        div()
                            .id(SharedString::from(format!("symbol-{}-{index}", panel.id.0)))
                            .debug_selector(move || format!("symbol-row-{}-{index}", panel.id.0))
                            .w_full()
                            .whitespace_nowrap()
                            .flex()
                            .items_center()
                            .gap(sp(6.))
                            .h(sp(44.))
                            .flex_shrink_0()
                            .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                            .child(
                                Button::new(SharedString::from(format!(
                                    "symbol-watch-{}-{index}",
                                    panel.id.0
                                )))
                                .ghost()
                                .xsmall()
                                .label(if watched { "✓" } else { "+" })
                                .disabled(!watched && (symbol.size == 0 || !current || catalog.loading))
                                .tooltip(if watched {
                                    "Stop watching this symbol"
                                } else if symbol.size == 0 {
                                    "Linker address: open in Memory; it is not a data object"
                                } else {
                                    "Watch this symbol live"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if watched { this.remove_symbol_watch(&context.role, &chosen.image_id, &chosen.name, cx) }
                                    else { this.add_symbol_watch(context.role.clone(), &chosen, cx) }
                                })),
                            )
                            .child(div().flex_1().min_w_0().flex().flex_col().gap(sp(2.))
                                .child(div().w_full().overflow_hidden().text_ellipsis().text_color(p.accent).child(symbol.name.clone()))
                                .child(div().flex().items_center().gap(sp(5.)).overflow_hidden().font_family(MONO_FONT).text_size(sp(10.)).text_color(p.text_dim)
                                    .child(image_badge(&catalog.context.role.0, p))
                                    .child(image_badge(&symbol.image_id, p))
                                    .when_some(this.image_security_tag(&catalog.context.role, &symbol.image_id), |row, tag| row.child(image_badge(tag, p)))
                                    .child(format!("0x{:08x}", symbol.address))
                                    .child(if symbol.size == 0 { "addr".into() } else { format!("{} B", symbol.size) })))
                            .when(symbol.size > 0 && !this.recordings.active(), |row| row.child(
                                Button::new(SharedString::from(format!("symbol-edit-{}-{index}", panel.id.0)))
                                    .ghost().xsmall().label("Edit")
                                    .disabled(!current || catalog.loading || edit_context.session.is_none() || this.live.memory.writing(panel.id))
                                    .tooltip("Inspect and edit bytes here while attached")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.edit_symbol_here(panel.id, &edit_context, &edit, cx);
                                    }))
                            ))
                            .child(this.symbol_menu(
                                panel,
                                index,
                                symbol,
                                &catalog.context,
                                current && !catalog.loading,
                                p,
                                cx,
                            )),
                    );
                }
                this.perf.count(crate::perf::Counter::SymbolRows, built.len() as u64);
                built
            }),
        ).track_scroll(&handle).size_full();
        let list = div().id(("symbol-list-viewport", panel.id.0)).debug_selector(move || format!("symbol-list-{}", panel.id.0)).relative().flex_1().min_h_0().pr(Scrollbar::width()).child(list)
            .child(div().absolute().inset_0().child(
                Scrollbar::vertical(&handle).id(("symbol-scrollbar", panel.id.0))
                    .scrollbar_show(ScrollbarShow::Always)
            ));
        if catalog.truncated {
            rows = rows.child(
                div()
                    .text_color(p.text_dim)
                    .child("First 1000 symbols per catalog · narrow the search to find more."),
            );
        }
        if !catalog.loading && catalog.symbols.is_empty() && catalog.error.is_none() {
            rows = rows.child("No data symbols match this search.");
        }
        body.child(rows.flex_initial()).child(list).into_any_element()
    }
    fn symbol_menu(
        &self,
        panel: PanelInstance,
        index: usize,
        symbol: &Symbol,
        context: &SymbolContext,
        current: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stored = symbol.clone();
        let symbol = SymbolWatch::from_symbol(symbol);
        let context = context.clone();
        let weak = cx.weak_entity();
        Button::new(SharedString::from(format!(
            "symbol-actions-{}-{index}",
            panel.id.0
        )))
        .ghost()
        .xsmall()
        .icon(IconName::Settings)
        .text_color(p.text_dim)
        .disabled(!current)
        .tooltip("Show memory or set a watchpoint")
        .dropdown_menu(move |mut menu, _, _| {
            for (action, label) in [
                ("memory", if stored.size == 0 { "Browse address in Memory" } else { "Send to Memory View" }),
                ("write", "Break on write"),
                ("read", "Break on read"),
                ("read_write", "Break on read or write"),
            ] {
                let weak = weak.clone();
                let symbol = symbol.clone();
                let stored = stored.clone();
                let context = context.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if action == "memory" {
                            this.pin_memory_symbol(&context, &stored, window, cx);
                        } else {
                            this.command(
                                Command::SymbolWatchpoint {
                                    context: context.clone(),
                                    symbol: symbol.clone(),
                                    access: action.into(),
                                },
                                cx,
                            );
                        }
                    });
                }));
            }
            menu
        })
        .into_any_element()
    }
    pub(crate) fn symbol_memory(
        &mut self,
        role: &CoreRole,
        symbol: &SymbolWatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if symbol.peripheral.is_none() {
            let matched = self.live.snapshot.symbols.values().filter(|catalog| catalog.context.role == *role && !catalog.loading
                && catalog.context.current(self.live.snapshot.connection.as_ref())).find_map(|catalog| {
                    let mut rows = catalog.symbols.iter().filter(|s| s.size > 0 && s.name == symbol.name && s.image_id == symbol.image && s.elf == symbol.elf);
                    let first = rows.next()?;
                    rows.next().is_none().then(|| (catalog.context.clone(), first.clone()))
                });
            if let Some((context, stored)) = matched { self.pin_memory_symbol(&context, &stored, window, cx); return; }
        }
        self.browse_memory(role,&symbol.image,symbol.name.clone(),window,cx);
    }
    pub(super) fn browse_memory(&mut self,role: &CoreRole,image: &str,address: String,window: &mut Window,cx: &mut Context<Self>) {
        self.reveal_panel(PanelKind::Memory, cx);
        self.inputs(window, cx);
        let Some(view) = self.presentations.views.get_mut(&PanelKind::Memory) else {
            return;
        };
        view.selected = Some(role.clone());
        let Some((_, panel)) = view.slots.iter().find(|(r, _)| r == role) else {
            return;
        };
        let panel = *panel;
        if let Some(input) = self.live.inputs.get_mut(&panel.id) {
            input.selection = m::Selection {
                core_role: role.clone(),
                image_id: Some(ImageId(image.into())),
                frame: 0,
                saved_context: None,
            };
            input.text.update(cx, |input, cx| {
                input.set_value(address, window, cx)
            });
        }
        self.refresh(panel, cx);
    }
}
pub(crate) fn image_badge(image: &str, p: &Palette) -> Div {
    div()
        .px(sp(4.))
        .rounded(sp(2.))
        .border_1()
        .border_color(p.border)
        .text_color(p.text_dim)
        .text_size(sp(10.))
        .child(image.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{DebugWorkspace, PanelKind};
    use gpui::{
        AppContext, Context, EntityInputHandler, IntoElement, Render, TestAppContext, Window, div,
    };

    struct Host;
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// About as wide as the tiles beside the code when a project is opened for the first time.
    const NARROW_TILE: f32 = 170.;

    struct Lane(gpui::Entity<DebugWorkspace>, PanelKind);
    impl Render for Lane {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            use gpui::{Styled, ParentElement, px};
            let view = self.0.update(cx, |ws, cx| {
                let panel = ws.presentations.views[&self.1].slots[0].1;
                let palette = va_gpui_kit::theme::current_palette(cx);
                if self.1 == PanelKind::Symbols { ws.symbols_view(panel, &palette, cx) } else { ws.peripherals_view(panel, &palette, cx) }
            });
            div().w(px(NARROW_TILE)).h(px(600.)).child(view)
        }
    }

    #[gpui::test]
    fn each_list_keeps_only_what_is_watched_from_it_and_removes_it_there(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        let role: bkpt_debug_model::config::CoreRole = "application".into();
        for (kind, own, other) in [(PanelKind::Symbols, "ticks", "GPIOA.ODR"), (PanelKind::Peripherals, "GPIOA.ODR", "ticks")] {
            let window = cx.add_window(|_, _| Host);
            let panel = cx.update_window(window.into(), |_, window, cx| workspace.update(cx, |ws, cx| {
                ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
                ws.live.snapshot = crate::agent_activity::tests::snapshot();
                ws.reveal_panel(kind, cx);
                ws.inputs(window, cx);
                let base = serde_json::json!({"image": "app", "elf": "app.elf", "interval_ms": 100, "enabled": true});
                let watch = |name: &str, peripheral: serde_json::Value| -> bkpt_debug_runtime::SymbolWatch {
                    let mut value = base.clone();
                    value["name"] = name.into();
                    if !peripheral.is_null() { value["image"] = "SVD".into(); }
                    value["peripheral"] = peripheral;
                    serde_json::from_value(value).unwrap()
                };
                let workspace = ws.watch_workspace();
                ws.symbol_preferences.0.entry(workspace).or_default().insert(role.clone(), vec![
                    watch("ticks", serde_json::Value::Null),
                    watch("GPIOA.ODR", serde_json::json!({"svd_identity": "device", "peripheral": "GPIOA", "register": "ODR", "address": 0x48000014u64, "size_bits": 32,
                        "access": "read-write", "read_safe": true})),
                ]);
                ws.presentations.views[&kind].slots[0].1.id.0
            })).unwrap();
            let lane = cx.add_window({ let workspace = workspace.clone(); move |window, cx| {
                let lane = cx.new(|_| Lane(workspace, kind));
                gpui_component::Root::new(lane, window, cx)
            }});
            let mut visual = gpui::VisualTestContext::from_window(lane.into(), cx);
            let remove = visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                assert!(window.debug_element_bounds(&format!("watched-{panel}-1")).is_none(), "{kind:?} must not show {other}");
                let name = window.debug_element_bounds(&format!("watched-name-{panel}-0")).expect("the watched row");
                let remove = window.debug_element_bounds(&format!("watched-remove-{panel}-0")).expect("the watched row");
                assert!(name.size.width >= gpui::px(50.) && name.right() <= remove.left(), "{kind:?}: {name:?} {remove:?}");
                assert!(remove.right() <= gpui::px(NARROW_TILE), "{kind:?}: {remove:?}");
                remove
            });
            visual.simulate_click(remove.center(), Default::default());
            visual.run_until_parked();
            workspace.read_with(&visual, |ws, _| {
                let left: Vec<_> = ws.symbol_watch_intents(&role).into_iter().map(|watch| watch.name).collect();
                assert_eq!(left, [other], "{kind:?} removes {own} only");
            });
        }
    }

    #[gpui::test]
    fn symbol_filter_submits_typing_and_clearing_without_enter(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        let window = cx.add_window(|_, _| Host);
        let panel = cx
            .update_window(window.into(), |_, window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(
                        std::env::temp_dir(),
                    ));
                    ws.live.snapshot = crate::agent_activity::tests::snapshot();
                    ws.reveal_panel(PanelKind::Symbols, cx);
                    ws.inputs(window, cx);
                    // Replay echoes the exact filter sent through Command::Symbols without a probe.
                    ws.recordings.path = Some("test".into());
                    ws.presentations.views[&PanelKind::Symbols].slots[0].1
                })
            })
            .unwrap();
        for query in ["trigger", ""] {
            if query.is_empty() {
                workspace.update(cx, |ws, _| {
                    ws.live.snapshot.busy = Some("Refreshing".into())
                });
            }
            cx.update_window(window.into(), |_, window, cx| {
                workspace.read(cx).live.inputs[&panel.id]
                    .text
                    .clone()
                    .update(cx, |input, cx| {
                        let len = input.value().len();
                        input.replace_text_in_range(Some(0..len), query, window, cx);
                    });
            })
            .unwrap();
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(250));
            cx.run_until_parked();
            if query.is_empty() {
                workspace.update(cx, |ws, cx| {
                    assert_eq!(ws.live.snapshot.symbols[&panel.id].filter, "trigger");
                    ws.live.snapshot.busy = None;
                    ws.sync_symbols(cx);
                });
            }
            workspace.read_with(cx, |ws, _| {
                assert_eq!(
                    ws.live
                        .snapshot
                        .symbols
                        .get(&panel.id)
                        .map(|catalog| catalog.filter.as_str()),
                    Some(query)
                );
            });
        }
        workspace.update(cx, |ws, cx| {
            ws.live.snapshot.symbols.clear();
            ws.sync_symbols(cx);
            assert!(ws.live.snapshot.symbols.is_empty(), "the list was asked for and is on its way");
            // The worker threw its lists away, for example because Setup has another ELF now.
            ws.live.snapshot.symbols_revision += 1;
            ws.sync_symbols(cx);
            assert!(ws.live.snapshot.symbols.contains_key(&panel.id));
        });
    }
}
