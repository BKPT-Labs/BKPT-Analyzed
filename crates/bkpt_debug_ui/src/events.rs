// SPDX-License-Identifier: GPL-3.0-or-later
//! Virtualized live journal; collection belongs to the runtime, not panel visibility.
use crate::{DebugWorkspace, PanelKind, workspace::{button, checkbox}};
use bkpt_debug_runtime::{EventKind, JournalEvent};
use gpui::{prelude::*, *};
use gpui_component::{input::{Input, InputEvent, InputState}, button::{Button, ButtonVariants}, menu::{DropdownMenu, PopupMenuItem}, Sizable, tooltip::Tooltip};
use std::sync::Arc;
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EventsTab {
    /// What the target and the session did.
    #[default]
    Target,
    /// What Studio itself has to say.
    Log,
}
pub(crate) struct EventsUi {
    pub tab: EventsTab,
    input: Option<Entity<InputState>>,
    pub load: Option<Task<()>>,
    subscription: Option<Subscription>,
    pub kind: Option<EventKind>,
    pub query: String,
    pub follow: bool,
    pub selected: Option<u64>,
    scroll: UniformListScrollHandle,
    horizontal_scroll: ScrollHandle,
    journal_instance: Option<u64>,
    key: Option<(u64, u64, Option<EventKind>, String)>,
    pub rows: Vec<Arc<JournalEvent>>,
}
impl Default for EventsUi {
    fn default() -> Self {
        Self { tab: EventsTab::Target, input: None, load: None, subscription: None, kind: None, query: String::new(), follow: true,
            selected: None, scroll: Default::default(), horizontal_scroll: Default::default(), journal_instance: None, key: None, rows: Vec::new() }
    }
}
impl EventsUi {
    pub(crate) fn show_target(&mut self, kind: Option<EventKind>) {
        self.tab = EventsTab::Target;
        self.kind = kind;
    }
}
impl DebugWorkspace {
    /// Show one line of the log, or its end when the line is no longer there.
    pub(crate) fn open_studio_log(&mut self, line: u64, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.live.studio_log.line(line);
        let ui = &mut self.live.events;
        ui.tab = EventsTab::Log;
        ui.query.clear();
        if let Some(input) = &ui.input { input.update(cx, |input, cx| input.set_value("", window, cx)); }
        self.filter_events();
        let ui = &mut self.live.events;
        let index = ui.rows.iter().position(|row| row.id == line);
        ui.selected = index.map(|_| line);
        ui.follow = index.is_none();
        if let Some(index) = index { ui.scroll.scroll_to_item(index, ScrollStrategy::Center); }
        self.reveal_panel(PanelKind::Events, cx);
        cx.notify();
    }
    pub(crate) fn clear_events(&mut self, cx: &mut Context<Self>) {
        if self.live.events.tab == EventsTab::Log { self.live.studio_log.journal.clear(); }
        else if self.live.runtime.is_some() { self.command(bkpt_debug_runtime::Command::ClearEvents, cx); }
        else { self.live.snapshot.events.clear(); }
        self.live.events.selected = None;
        cx.notify();
    }
    pub(crate) fn filter_events(&mut self) {
        let ui = &mut self.live.events;
        let (journal, kind) = match ui.tab {
            EventsTab::Target => (&self.live.snapshot.events, ui.kind),
            EventsTab::Log => (&self.live.studio_log.journal, None),
        };
        if ui.journal_instance != Some(journal.instance_id()) {
            ui.journal_instance = Some(journal.instance_id());
            ui.key = None;
            ui.selected = None;
        }
        let key = (journal.revision, journal.generation, kind, ui.query.trim().to_lowercase());
        if ui.key.as_ref() == Some(&key) { return; }
        // UniformListScrollHandle::logical_scroll_top_index exists only with gpui's test-support.
        let top = {
            let scroll = ui.scroll.0.borrow();
            scroll.deferred_scroll_to_item.map_or_else(|| scroll.base_handle.logical_scroll_top().0, |deferred| deferred.item_index)
        };
        let anchor = ui.rows.get(top).map(|row| row.id);
        let reset = ui.key.as_ref().is_none_or(|old| old.1 != key.1 || old.2 != key.2 || old.3 != key.3);
        ui.rows = journal.rows().filter(|row| row.matches(kind, &key.3)).cloned().collect();
        if ui.selected.is_some_and(|id| !ui.rows.iter().any(|row| row.id == id)) { ui.selected = None; }
        if ui.follow { ui.scroll.scroll_to_bottom(); }
        else if reset { ui.scroll.scroll_to_item(0, ScrollStrategy::Top); }
        else if let Some(index) = anchor.and_then(|id| ui.rows.iter().position(|row| row.id == id)) {
            ui.scroll.scroll_to_item(index, ScrollStrategy::Top);
        }
        ui.key = Some(key);
    }
    /// The view a line belongs to. A line of the log names it.
    fn event_view(&self, row: &JournalEvent) -> Option<PanelKind> {
        if self.live.events.tab == EventsTab::Log {
            return PanelKind::ALL.into_iter().find(|view| view.title() == row.source);
        }
        Some(match row.kind {
            EventKind::Session => PanelKind::Source, EventKind::Trace | EventKind::Rtos => PanelKind::Traces,
            EventKind::Itm => PanelKind::ItmConsole, EventKind::Pc => PanelKind::PcSampling,
            EventKind::Exception => PanelKind::HardwareTrace, EventKind::Instruction => PanelKind::EtmHistory,
            EventKind::Diagnostic => PanelKind::Targets,
        })
    }
    pub(crate) fn events_view(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.live.events.input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search events…"));
            self.live.events.subscription = Some(cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.live.events.query = input.read(cx).value().to_string(); cx.notify();
                }
            }));
            self.live.events.input = Some(input);
        }
        self.filter_events();
        let ui = &self.live.events;
        let selected = ui.selected.and_then(|id| ui.rows.iter().find(|row| row.id == id)).cloned();
        let log = ui.tab == EventsTab::Log;
        let kind = ui.kind;
        let weak = cx.weak_entity();
        let filter = Button::new("events-kind").ghost().small().label(kind.map_or("All kinds", EventKind::label)).dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for entry in std::iter::once(None).chain(EventKind::ALL.into_iter().map(Some)) {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(entry.map_or("All kinds", EventKind::label)).checked(entry == kind)
                        .on_click(move |_, _, cx| { if let Err(error) = weak.update(cx, |this, cx| { this.live.events.kind = entry; cx.notify(); }) { log::debug!("Events view closed: {error}"); } }));
                }
                menu
            });
        let count = ui.rows.len();
        let journal = if log { &self.live.studio_log.journal } else { &self.live.snapshot.events };
        let retained = journal.len();
        let evicted = journal.evicted;
        let palette = *p;
        let mut list = uniform_list("event-rows", count, cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            range.filter_map(|index| this.live.events.rows.get(index).cloned()).map(|row| {
                let chosen = row.id;
                let selected = this.live.events.selected == Some(chosen);
                let detail = if log { row.detail.clone() } else { event_detail(&row) };
                div().id(ElementId::Name(format!("event-row-{chosen}").into())).debug_selector(move || format!("event-row-{chosen}"))
                    .w_full().h(sp(25.)).flex().items_center().gap(sp(8.)).px(sp(8.)).border_b_1().border_color(palette.border_faint)
                    .bg(if selected { palette.accent_soft } else { palette.well }).hover(|style| style.bg(palette.surface_hover)).cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| { this.live.events.selected = Some(chosen); this.live.events.follow = false; cx.notify(); }))
                    .child(cell(format!("{:.3}s", row.received_us as f64 / 1e6), 78., palette.text_faint).font_family(MONO_FONT))
                    .child(if log {
                        cell(row.observation.clone(), 74., if row.observation == "Error" { palette.danger } else { palette.text_dim })
                    } else { cell(row.kind.label().into(), 74., palette.text_dim) })
                    .child(cell(format!("{}{}{}", row.scope.core.as_deref().unwrap_or(""), if row.scope.core.is_some() { " · " } else { "" }, row.source), 165., palette.text))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(palette.text_dim)
                        .child(format!("{}{}{}", if log { String::new() } else { format!("{} · ", row.observation) }, row.detail, if row.repeats > 1 { format!(" ×{}", row.repeats) } else { String::new() })))
            }).collect::<Vec<_>>()
        })).track_scroll(&ui.scroll).flex_1().min_h_0().min_w(sp(620.));
        list.style().restrict_scroll_to_axis = Some(true);
        let input = ui.input.as_ref().map(|input| Input::new(input).small());
        let mut tabs = div().flex().gap(sp(4.)).px(sp(6.)).pt(sp(6.)).flex_shrink_0();
        for (tab, label, id) in [(EventsTab::Target, "Target events", "events-tab-target"), (EventsTab::Log, "BKPT logs", "events-tab-logs")] {
            tabs = tabs.child(button(id, label, p)
                .when(ui.tab == tab, |button| button.bg(p.surface_hover).text_color(p.accent))
                .on_click(cx.listener(move |this, _, _, cx| { this.live.events.tab = tab; cx.notify(); })));
        }
        let view = selected.as_ref().and_then(|row| self.event_view(row));
        div().id("events-view").size_full().flex().flex_col().min_h_0().min_w_0().bg(p.well).text_size(sp(11.))
            .child(tabs)
            .child(div().flex().items_center().gap(sp(6.)).p(sp(6.)).flex_shrink_0()
                .when(!log, |row| row.child(filter)).child(div().flex_1().min_w(sp(80.)).children(input))
                .child(button("events-clear", "Clear", p).on_click(cx.listener(|this, _, _, cx| this.clear_events(cx))))
                .child(checkbox("events-follow", "Follow", ui.follow, p)
                    .on_click(cx.listener(|this, _, _, cx| { this.live.events.follow = !this.live.events.follow; this.live.events.key = None; cx.notify(); }))))
            .child(div().px(sp(8.)).text_size(sp(9.)).text_color(p.text_faint).child(format!("{count} shown · {retained} retained{} · Received time, not target time",
                if evicted > 0 { format!(" · {evicted} older events discarded") } else { String::new() })))
            .child(div().flex().gap(sp(8.)).px(sp(8.)).py(sp(4.)).border_b_1().border_color(p.border).text_size(sp(10.))
                .child(cell("Received".into(), 78., p.text_faint)).child(cell("Kind".into(), 74., p.text_faint))
                .child(cell(if log { "View" } else { "Source" }.into(), 165., p.text_faint)).child(if log { "Message" } else { "Detail" }))
            .when(count == 0, |body| body.child(div().p(sp(12.)).text_color(p.text_dim).child(if log && retained == 0 {
                "Errors and notes of the views appear here. A small sign in a view leads to its line."
            } else if retained == 0 {
                "Session changes, watch/RTOS samples and available trace streams appear here, even while Events is hidden."
            } else { "No events match this filter." })))
            .child(div().id("events-scroll").debug_selector(|| "events-scroll".into()).flex_1().min_h_0().min_w_0()
                .overflow_x_scroll().restrict_scroll_to_axis().track_scroll(&ui.horizontal_scroll).flex().child(list)
                .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                    if event.delta.pixel_delta(sp(25.)).y > px(0.) { this.live.events.follow = false; cx.notify(); }
                })))
            .when_some(selected, |body, row| {
                body.child(div().flex().gap(sp(8.)).p(sp(8.)).border_t_1().border_color(p.border).text_color(p.text_dim)
                    .child(div().flex_1().min_w_0().text_size(sp(10.)).child(if log { row.detail.clone() } else { event_detail(&row) }))
                    .when_some(view, |line, view| line.child(button("events-open", "Open view", p)
                        .on_click(cx.listener(move |this, _, _, cx| this.reveal_panel(view, cx))))))
            }).into_any_element()
    }
}
fn cell(text: String, width: f32, color: Rgba) -> Div {
    div().w(sp(width)).flex_shrink_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(color).child(text)
}
fn event_detail(row: &JournalEvent) -> String {
    format!("{} · {} · {}\n{}\nSession: {} · core: {} · image: {} · capture: {} · clock: {} · producer time: {}\nEndpoint: {} · architecture: {} · security: {}",
        row.kind.label(), row.source, row.observation, row.detail, row.scope.session.as_deref().unwrap_or("—"),
        row.scope.core.as_deref().unwrap_or("—"), row.scope.image.as_deref().unwrap_or("—"), row.scope.capture.as_deref().unwrap_or("—"),
        row.scope.clock.as_deref().unwrap_or("—"), row.source_time_us.map_or("unavailable".into(), |time| format!("{time} µs")),
        row.scope.endpoint.as_deref().unwrap_or("—"), row.scope.architecture.as_deref().unwrap_or("unknown"), row.scope.security.as_deref().unwrap_or("unknown"))
}

#[cfg(feature = "automation")]
pub(crate) fn fixture_event(index: u64) -> JournalEvent {
    JournalEvent::new(EventKind::ALL[index as usize % EventKind::ALL.len()], format!("fixture-source-{}", index % 8),
        format!("Event {index} · bounded synthetic load"), bkpt_debug_runtime::EventScope {
            session: Some("synthetic".into()), core: Some(format!("core-{}", index % 2)), image: Some("test-only".into()), ..Default::default()
        })
}

#[cfg(test)]
mod tests {
    use super::{DebugWorkspace, EventKind, JournalEvent};
    use bkpt_debug_runtime::{EventJournal, EventScope};
    use std::sync::Arc;

    struct NarrowEvents(gpui::Entity<DebugWorkspace>);
    impl gpui::Render for NarrowEvents {
        fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::{prelude::*, div, px};
            let events = self.0.update(cx, |workspace, cx| {
                workspace.events_view(&va_gpui_kit::theme::current_palette(cx), window, cx)
            });
            div().w(px(400.)).h(px(260.)).flex().child(events)
        }
    }

    #[gpui::test]
    fn narrow_events_wheel_keeps_horizontal_and_vertical_offsets_independent(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext, PlatformInput, ScrollDelta, ScrollEvent, point, px};
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            workspace.live.events.follow = false;
            for index in 0..100 {
                workspace.live.snapshot.events.push(JournalEvent::new(EventKind::Itm, "test", format!("Event {index}"), EventScope::default()));
            }
        });
        let window = cx.add_window({ let workspace = workspace.clone(); move |_, _| NarrowEvents(workspace) });
        let bounds = cx.update_window(window.into(), |_, window, cx| {
            window.refresh(); window.draw(cx).clear(cx);
            window.debug_element_bounds("events-scroll").expect("events viewport")
        }).unwrap();
        let offsets = |cx: &gpui::TestAppContext| workspace.read_with(cx, |workspace, _| {
            (workspace.live.events.horizontal_scroll.offset(), workspace.live.events.scroll.0.borrow().base_handle.offset())
        });
        let send = |cx: &mut gpui::TestAppContext, delta| {
            cx.update_window(window.into(), |_, window, cx| {
                window.simulate_input(PlatformInput::Scroll(ScrollEvent { position: bounds.center(), delta: ScrollDelta::Pixels(delta), ..Default::default() }), cx);
                window.refresh(); window.draw(cx).clear(cx);
            }).unwrap();
        };
        let initial = offsets(cx);
        send(cx, point(px(0.), px(-60.)));
        let vertical = offsets(cx);
        assert_eq!(vertical.0, initial.0, "vertical wheel must not pan a narrow table sideways");
        assert!(vertical.1.y < initial.1.y, "the rows scroll vertically");
        send(cx, point(px(-60.), px(0.)));
        let horizontal = offsets(cx);
        assert!(horizontal.0.x < vertical.0.x, "horizontal gestures still reach hidden columns");
        assert_eq!(horizontal.1, vertical.1, "horizontal scrolling must not move the rows vertically");
    }

    #[gpui::test]
    fn the_mark_of_a_view_opens_its_line_in_the_log(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        cx.update(gpui_component::init);
        let role: bkpt_debug_model::config::CoreRole = "application".into();
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            workspace.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            workspace.live.snapshot.live_watches.insert(role.clone(), bkpt_debug_runtime::LiveWatches {
                capture_error: Some("No trace clock".into()), capture_reason: Some("The probe takes the samples".into()), ..Default::default()
            });
            workspace.sync_studio_log();
            workspace.sync_studio_log();
            assert_eq!(workspace.live.studio_log.journal.len(), 2);
            assert_eq!(workspace.live.studio_log.notices(crate::PanelKind::ItmConsole, Some(&role)).count(), 1);
        });
        let line = workspace.read_with(cx, |workspace, _| workspace.live.studio_log.notices(crate::PanelKind::HardwareTrace, Some(&role)).next().unwrap().1);
        let window = cx.add_window({ let workspace = workspace.clone(); move |_, _| NarrowEvents(workspace) });
        cx.update_window(window.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.open_studio_log(line, window, cx));
            window.refresh(); window.draw(cx).clear(cx);
        }).unwrap();
        workspace.update(cx, |workspace, cx| {
            let events = &workspace.live.events;
            assert_eq!(events.tab, super::EventsTab::Log);
            assert_eq!(events.selected, Some(line));
            assert_eq!(events.rows.iter().map(|row| row.detail.as_str()).collect::<Vec<_>>(), ["No trace clock", "The probe takes the samples"]);
            assert_eq!(workspace.event_view(&workspace.live.events.rows[0]), Some(crate::PanelKind::HardwareTrace));
            workspace.clear_events(cx);
            workspace.filter_events();
            assert!(workspace.live.events.rows.is_empty() && workspace.live.studio_log.journal.len() == 0);
        });
    }

    #[test]
    fn replacement_journal_drops_stale_rows_and_selection_even_with_equal_cache_keys() {
        let journal = |source: &str| {
            let mut journal = EventJournal::default();
            journal.push(JournalEvent::new(EventKind::Itm, source, "text", EventScope::default()));
            journal
        };
        let mut workspace = DebugWorkspace::new();
        workspace.live.snapshot.events = journal("old");
        workspace.live.events.kind = Some(EventKind::Itm);
        workspace.live.events.query = " text ".into();
        workspace.live.events.follow = false;
        workspace.filter_events();
        let selected = workspace.live.events.rows[0].id;
        workspace.live.events.selected = Some(selected);
        let old_row = workspace.live.events.rows[0].clone();
        workspace.live.snapshot.events = workspace.live.snapshot.events.clone();
        workspace.filter_events();
        assert_eq!(workspace.live.events.selected, Some(selected));
        assert!(Arc::ptr_eq(&old_row, &workspace.live.events.rows[0]));
        let replacement = journal("new");
        assert_eq!((replacement.revision, replacement.generation),
            (workspace.live.snapshot.events.revision, workspace.live.snapshot.events.generation));
        assert_eq!(replacement.rows().next().unwrap().id, selected, "replacement IDs restart");
        workspace.live.snapshot.events = replacement;
        workspace.filter_events();
        assert_eq!(workspace.live.events.rows[0].source, "new");
        assert!(workspace.live.events.selected.is_none());
        assert_eq!(workspace.live.events.kind, Some(EventKind::Itm));
        assert_eq!(workspace.live.events.query, " text ");
        assert!(!workspace.live.events.follow);
        workspace.live.events.selected = Some(selected);
        workspace.live.snapshot.events.clear();
        workspace.filter_events();
        assert!(workspace.live.events.rows.is_empty());
        assert!(workspace.live.events.selected.is_none());
    }
}
