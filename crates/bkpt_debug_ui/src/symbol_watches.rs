// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{symbols::image_badge, workspace::{button, checkbox}, DebugWorkspace};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::{Command, ScalarType, Symbol, SymbolWatch, WatchSource};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
    Disableable, IconName, Sizable,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct SymbolPreferences(pub BTreeMap<String, BTreeMap<CoreRole, Vec<SymbolWatch>>>);

fn watch_update_command(role: CoreRole, watches: Vec<SymbolWatch>, settings: bkpt_debug_runtime::TraceSettings, settings_current: bool) -> Command {
    // Poll watches never change capture. In particular, ConfigureTrace with
    // capture Off is a stop request and does not admit the supplied watches.
    if watches.iter().any(|watch| watch.enabled && watch.source.hardware())
        && !settings_current && settings.cpu_hz > 0 {
        Command::ConfigureTrace { role, settings, watches }
    } else {
        Command::SetSymbolWatches { role, watches }
    }
}
impl SymbolPreferences {
    pub fn validate(&self) -> Result<(), String> {
        if self.0.len() > 128 {
            return Err("Too many saved live-watch workspaces".into());
        }
        for (root, cores) in &self.0 {
            if root.len() > 8192 || cores.len() > 256 {
                return Err("Invalid live-watch workspace".into());
            }
            for watches in cores.values() {
                if watches.len() > 16 {
                    return Err("Too many saved live watches on one core".into());
                }
                let mut names = std::collections::BTreeSet::new();
                for watch in watches {
                    watch.validate()?;
                    if !names.insert((&watch.image, &watch.name)) {
                        return Err("Duplicate saved symbol watch".into());
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod agent_tests {
    use super::{CoreRole, DebugWorkspace, ScalarType, SymbolWatch, WatchSource};
    use bkpt_debug_model::{CoreState, DebugSession, RunState};
    use bkpt_debug_runtime::{AgentResource, SymbolContext, WatchRow};

    #[test]
    fn poll_watch_edits_do_not_reconfigure_capture_when_saved_clocks_differ() {
        let intent = SymbolWatch {
            rtos: None, peripheral: None, image: "app".into(), name: "counter".into(),
            elf: "app.elf".into(), scalar: None, interval_ms: 10, event_interval_ms: 50,
            enabled: true, source: WatchSource::Poll, graph: false,
        };
        let clocks = bkpt_debug_runtime::TraceSettings { cpu_hz: 180_000_000, trace_hz: 0, swo_hz: 2_000_000 };
        assert!(matches!(super::watch_update_command("cpu".into(), vec![intent], clocks, false),
            bkpt_debug_runtime::Command::SetSymbolWatches { .. }));
    }

    #[gpui::test]
    fn watches_name_the_file_the_session_was_started_with(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
        let mut model = DebugSession::new(setup.session.clone()).unwrap();
        let role: CoreRole = "application".into();
        model.connect("session".into(), 0, vec![CoreState {
            role: role.clone(), endpoint: "ap0".into(), state: RunState::Halted,
            state_revision: 1, stop_id: 1, source_revision: 1,
            artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
        }]).unwrap();
        let mut launched = setup.clone();
        launched.session.cores[0].images[0].elf = "prepared/app.elf".into();
        // The project only says that Studio builds this image, not where the copy for a session is.
        setup.session.cores[0].images[0].elf = "bkpt-build:application/app".into();
        let symbol = bkpt_debug_runtime::Symbol {
            name: "counter".into(), address: 0x2000_0000, size: 4, r#type: "u32".into(), image_id: "app".into(),
            elf: launched.path("prepared/app.elf"), function: false, section: Some("bss".into()),
        };
        let mut workspace = DebugWorkspace::new();
        workspace.live.setup = Some(setup);
        workspace.live.snapshot.connection = model.connection().cloned();
        workspace.live.snapshot.launch_setup = Some(std::sync::Arc::new(launched));
        workspace.live.snapshot.busy = Some("Stepping".into());
        let workspace = cx.new(|_| workspace);
        workspace.update(cx, |workspace, cx| {
            workspace.add_symbol_watch(role.clone(), &symbol, cx);
            assert_eq!(workspace.symbol_watch_intents(&role)[0].elf, symbol.elf);
        });
    }

    #[gpui::test]
    fn accepted_agent_watch_is_visible_without_overwriting_saved_human_preferences(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
        let mut model = DebugSession::new(setup.session.clone()).unwrap();
        let role: CoreRole = "application".into();
        let identities = [("app".into(), "build".into())].into();
        model.connect("session".into(), 0, vec![CoreState {
            role: role.clone(), endpoint: "ap0".into(), state: RunState::Halted,
            state_revision: 1, stop_id: 1, source_revision: 1,
            artifacts: identities, capabilities: Default::default(),
        }]).unwrap();
        let mut workspace = DebugWorkspace::new();
        workspace.live.setup = Some(setup);
        workspace.live.snapshot.connection = model.connection().cloned();
        let intent = SymbolWatch {
            rtos: None, peripheral: None, image: "app".into(), name: "agent_counter".into(),
            elf: std::env::temp_dir().join("app.elf"), scalar: Some(ScalarType::U64),
            interval_ms: 10, event_interval_ms: 75, enabled: true, source: WatchSource::Poll, graph: true,
        };
        let mut saved = intent.clone();
        saved.name = "human_counter".into();
        let scope = workspace.watch_workspace();
        workspace.symbol_preferences.0.entry(scope).or_default().insert(role.clone(), vec![saved]);
        let watch = workspace.live.snapshot.live_watches.entry(role.clone()).or_default();
        watch.context = Some(SymbolContext {
            role: role.clone(), session: Some("session".into()), source_revision: Some(1),
            identities: [("app".into(), "build".into())].into(),
        });
        watch.activity = Some(serde_json::from_value(serde_json::json!({
            "activity_id":"agent-watch","session_id":"session","core_id":"ap0","kind":"live_memory","state":"running",
            "samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0,
        })).unwrap());
        watch.rows.push(WatchRow { intent: intent.clone(), value: None, hardware_value: None, series: Default::default() });
        workspace.live.snapshot.agent_resources.insert("agent-watch".into(), AgentResource {
            id: "agent-watch".into(), session: "session".into(), role: role.clone(), kind: "live_memory".into(),
            state: "running".into(), created_by: Some("one".into()), retained: true,
        });
        assert_eq!(workspace.symbol_watch_intents(&role), vec![intent.clone()]);
        assert_eq!(workspace.symbol_preferences.0[&workspace.watch_workspace()][&role][0].name, "human_counter");
        let scope = workspace.core_stack_scope(&role).unwrap();
        workspace.stack_preferences.0.entry(scope.clone()).or_default().activity = true;
        workspace.live.rtos.session = Some("session".into());
        let mut activity = intent.clone();
        activity.rtos = Some(serde_json::from_value(serde_json::json!({
            "context": workspace.live.snapshot.live_watches[&role].context,
            "incarnation": 0, "address": 0x20000000,
        })).unwrap());
        workspace.live.rtos.activity.insert(role.clone(), vec![activity.clone()]);
        let preferences = serde_json::to_value(&workspace.symbol_preferences).unwrap();
        let stack_preferences = workspace.stack_preferences.0.clone();
        let workspace = cx.new(|_| workspace);
        workspace.update(cx, |workspace, cx| {
            workspace.sync_rtos(cx);
            assert_eq!(workspace.stack_preferences.0, stack_preferences);
            assert_eq!(serde_json::to_value(&workspace.symbol_preferences).unwrap(), preferences);
            assert_eq!(workspace.live.rtos.activity.get(&role), Some(&vec![activity.clone()]));
            assert_eq!(workspace.symbol_watch_intents(&role), vec![intent]);
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().activity.as_mut().unwrap().state = "stopped".into();
            assert_eq!(workspace.symbol_watch_intents(&role)[0].name, "human_counter");
            workspace.live.snapshot.live_watches.get_mut(&role).unwrap().cleanup_uncertain = true;
            assert_eq!(workspace.symbol_watch_intents(&role)[0].name, "agent_counter");
            let connection = workspace.live.snapshot.connection.take();
            assert_eq!(workspace.symbol_watch_intents(&role)[0].name, "human_counter");
            workspace.live.snapshot.connection = connection;
            workspace.retry_symbol_watches(role.clone(), cx);
            assert_eq!(serde_json::to_value(&workspace.symbol_preferences).unwrap(), preferences);
            assert_eq!(workspace.stack_preferences.0, stack_preferences);
            let mut edited = workspace.symbol_watch_intents(&role);
            edited[0].enabled = false;
            workspace.set_symbol_watches(role.clone(), edited, cx);
            assert_eq!(workspace.stack_preferences.0, stack_preferences);
            assert_eq!(workspace.live.rtos.activity.get(&role), Some(&vec![activity.clone()]));
            let saved = &workspace.symbol_preferences.0[&workspace.watch_workspace()][&role];
            assert_eq!(saved[0].name, "agent_counter");
            assert!(!saved[0].enabled);
        });
    }
}
/// How a watch gets its value.
fn rate_label(watch: &SymbolWatch) -> String {
    match watch.source {
        WatchSource::Halt => "On halt".into(),
        WatchSource::Poll => format!("{} Hz", 1000. / watch.interval_ms as f64),
        WatchSource::DataWrite => "Data writes".into(),
        WatchSource::DataRead => "Data reads".into(),
        WatchSource::DataAccess => "Data access".into(),
    }
}
impl DebugWorkspace {
    fn watch_graph_button(&self, role: &CoreRole, index: usize, intent: &SymbolWatch, busy: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let role=role.clone();
        let intent=intent.clone();
        let color=if busy {p.text_faint} else if intent.graph {p.accent} else {p.text_dim};
        div().id(SharedString::from(format!("watch-graph-{}-{index}",role.0)))
            .w(sp(24.)).h(sp(24.)).flex_shrink_0().flex().items_center().justify_center().cursor_pointer()
            .tooltip(|window,cx|Tooltip::new("Graph in Traces").build(window,cx))
            .child(canvas(|_,_,_|(),move |bounds,_,window,_|{
                let mut path=PathBuilder::stroke(sp(1.4));
                for (i,(x,y)) in [(0.1,0.12),(0.1,0.87),(0.93,0.87)].into_iter().enumerate(){
                    let point=point(bounds.left()+bounds.size.width*x,bounds.top()+bounds.size.height*y);
                    if i==0{path.move_to(point);}else{path.line_to(point);}
                }
                path.move_to(point(bounds.left()+bounds.size.width*0.23,bounds.top()+bounds.size.height*0.65));
                for (x,y) in [(0.43,0.4),(0.62,0.57),(0.89,0.2)] {path.line_to(point(bounds.left()+bounds.size.width*x,bounds.top()+bounds.size.height*y));}
                if let Ok(path)=path.build(){window.paint_path(path,color);}
            }).w(sp(16.)).h(sp(16.)))
            .on_click(cx.listener(move |this,_,_,cx|{
                if busy{return;}
                let mut watches=this.symbol_watch_intents(&role);
                if let Some(w)=watches.iter_mut().find(|w|w.name==intent.name && w.image==intent.image && w.elf==intent.elf) {
                    w.graph=true;
                    this.set_symbol_watches(role.clone(),watches,cx);
                    this.reveal_panel(crate::PanelKind::Traces,cx);
                }
            })).into_any_element()
    }
    pub(crate) fn watch_workspace(&self) -> String {
        self.live
            .setup
            .as_ref()
            .map(|s| s.root.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
    pub(crate) fn symbol_watch_intents(&self, role: &CoreRole) -> Vec<SymbolWatch> {
        if self.recordings.active() {
            return self.live.snapshot.live_watches.get(role).map(|state|state.rows.iter().map(|row|row.intent.clone()).collect()).unwrap_or_default();
        }
        if let Some(watch) = self.active_agent_symbol_watches(role) {
            // Show the accepted agent acquisition even when no saved UI intent
            // exists. Human edits persist normally; handoff alone changes no preferences.
            return watch.rows.iter().map(|row| row.intent.clone()).collect();
        }
        let mut intents: Vec<SymbolWatch> = self
            .symbol_preferences
            .0
            .get(&self.watch_workspace())
            .and_then(|cores| cores.get(role))
            .cloned()
            .unwrap_or_default();
        // A stored intent names the file it was made from. The session may load the
        // same image from another path (an OS-local override, another host's view of
        // the project), so each intent is pointed at the file the setup loads now. For an
        // image that Studio built, only the setup of the session knows the prepared copy.
        if let Some(setup) = self.source_setup() {
            let config = setup.effective_config().ok();
            let core = config.as_ref().and_then(|c| c.core(role));
            for intent in &mut intents {
                if intent.peripheral.is_some() {
                    if let Some(svd) = setup.svd(role) {
                        intent.elf = svd;
                    }
                } else if let Some(image) = core.and_then(|c| c.images.iter().find(|i| i.id.0 == intent.image)) {
                    intent.elf = setup.path(&image.elf);
                }
            }
        }
        intents.extend(self.live.rtos.activity.get(role).into_iter().flatten().filter(|w| w.rtos.as_ref()
            .is_some_and(|b| b.current(self.live.snapshot.connection.as_ref(), role))).cloned());
        let delivery = self.core_stack_preference(role).delivery_interval_ms;
        for intent in &mut intents { intent.event_interval_ms = delivery; }
        intents
    }
    pub(crate) fn active_agent_symbol_watches(&self, role: &CoreRole) -> Option<&bkpt_debug_runtime::LiveWatches> {
        self.live.snapshot.live_watches.get(role).filter(|watch| {
            watch.context.as_ref().is_some_and(|context| context.current(self.live.snapshot.connection.as_ref()))
                && watch.activity.as_ref().is_some_and(|activity| {
                    (watch.cleanup_uncertain || activity.cleanup_error.is_some()
                        || !matches!(activity.state.as_str(), "stopped" | "completed" | "failed"))
                        && self.live.snapshot.agent_resources.get(&activity.activity_id).is_some_and(|resource|
                            resource.created_by.is_some() && resource.session == activity.session_id && &resource.role == role)
                })
        })
    }
    pub(crate) fn set_symbol_watches(
        &mut self,
        role: CoreRole,
        watches: Vec<SymbolWatch>,
        cx: &mut Context<Self>,
    ) {
        self.apply_symbol_watches(role, watches, true, cx);
    }
    fn retry_symbol_watches(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        let persist = self.active_agent_symbol_watches(&role).is_none();
        let watches = self.symbol_watch_intents(&role);
        self.apply_symbol_watches(role, watches, persist, cx);
    }
    fn apply_symbol_watches(
        &mut self,
        role: CoreRole,
        mut watches: Vec<SymbolWatch>,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        if self.recordings.active() { return; }
        let delivery = self.core_stack_preference(&role).delivery_interval_ms;
        for watch in &mut watches { watch.event_interval_ms = delivery; }
        if let Some(error)=watches.iter().find_map(|w|w.validate().err()) {
            self.live.snapshot.record_error(error);cx.notify();return;
        }
        if watches.len() > 16 {
            self.live.snapshot.record_error("A core supports up to 16 live watches".into());
            cx.notify();
            return;
        }
        // Agent rows omit the independently saved RTOS intent. Editing those
        // rows must not be interpreted as removing the human's Activity choice.
        if self.active_agent_symbol_watches(&role).is_none() {
            if let Some(activity) = watches.iter().find(|watch| watch.rtos.is_some()) {
                if let Some(scope) = self.core_stack_scope(&role) {
                    self.stack_preferences.0.entry(scope).or_default().activity_interval_ms = activity.interval_ms;
                }
                let active: Vec<_> = watches.iter().filter(|w| w.rtos.is_some()).cloned().collect();
                if let Some(old) = self.live.rtos.activity.insert(role.clone(), active.clone()) {
                    let removed = old.into_iter().filter_map(|w| w.rtos).filter(|b| b.slot.is_some()
                        && !active.iter().any(|w| w.rtos.as_ref() == Some(b)));
                    self.live.rtos.dismissed_slots.entry(role.clone()).or_default().extend(removed);
                }
            } else if self.live.rtos.activity.remove(&role).is_some() {
                if let Some(scope) = self.core_stack_scope(&role) {
                    self.stack_preferences.0.entry(scope).or_default().activity = false;
                }
            }
        }
        if persist {
            self.symbol_preferences
            .0
            .entry(self.watch_workspace())
            .or_default()
            .insert(role.clone(), watches.iter().filter(|w| w.rtos.is_none()).cloned().collect());
            self.save_layout();
        }
        if watches.iter().any(|w| w.enabled && w.source.hardware()) {
            let needs_setup = self.live.setup.as_ref().is_some_and(|setup|
                bkpt_debug_runtime::trace_setup(&self.trace_settings(&role), setup, self.live.snapshot.scan.as_ref(), &role).is_err());
            if needs_setup { self.reveal_panel(crate::PanelKind::HardwareTrace, cx); }
        }
        if self
            .live
            .snapshot
            .connection
            .as_ref()
            .is_some_and(|c| c.cores().contains_key(&role))
        {
            self.live.pending_symbol_watches.insert(role, watches);
            self.flush_pending_symbol_watches(cx);
        }
        cx.notify();
    }

    pub(crate) fn flush_pending_symbol_watches(&mut self, cx: &mut Context<Self>) {
        if self.live.snapshot.busy.is_some() || self.recordings.active() { return; }
        let ready: Vec<_> = self.live.pending_symbol_watches.keys().filter(|role| {
            self.live.snapshot.connection.as_ref().is_some_and(|c| c.cores().contains_key(*role))
                && self.live.snapshot.live_watches.get(*role).is_none_or(|watch| !watch.pending)
                && self.live.snapshot.controls.cores.get(*role).is_none_or(|control| control.pending.is_none())
        }).cloned().collect();
        for role in ready {
            let watches = self.live.pending_symbol_watches.remove(&role).unwrap();
            let settings = self.trace_settings(&role);
            let command = watch_update_command(role.clone(), watches, settings.clone(),
                self.live.snapshot.trace_settings.get(&role) == Some(&settings));
            self.command(command, cx);
        }
    }
    pub(crate) fn add_symbol_watch(
        &mut self,
        role: CoreRole,
        symbol: &Symbol,
        cx: &mut Context<Self>,
    ) {
        let mut watches = self.symbol_watch_intents(&role);
        if watches
            .iter()
            .any(|w| w.name == symbol.name && w.image == symbol.image_id)
        {
            return;
        }
        watches.push(SymbolWatch::from_symbol(symbol));
        self.set_symbol_watches(role, watches, cx);
    }
    pub(crate) fn remove_symbol_watch(&mut self, role: &CoreRole, image: &str, name: &str, cx: &mut Context<Self>) {
        let mut watches = self.symbol_watch_intents(role);
        watches.retain(|watch| watch.image != image || watch.name != name);
        self.set_symbol_watches(role.clone(), watches, cx);
    }
    /// What is watched out of a list, at its top, so that it can be removed there. The values are in Watch.
    pub(crate) fn watched_rows(&self, panel: crate::PanelInstance, role: &CoreRole, from_here: fn(&SymbolWatch) -> bool, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let watches: Vec<_> = self.symbol_watch_intents(role).into_iter().filter(|watch| from_here(watch)).collect();
        if watches.is_empty() { return None; }
        let id = panel.id.0;
        let mut rows = div().id(("watched-rows", id)).debug_selector(move || format!("watched-rows-{id}")).flex_shrink_0().max_h(sp(140.)).overflow_y_scroll()
            .flex().flex_col().px(sp(8.)).pb(sp(6.)).border_b_1().border_color(p.border)
            .child(div().flex().items_center().text_size(sp(10.)).text_color(p.text_faint)
                .child(div().flex_1().child(format!("WATCHED · {}", watches.len())))
                .child(button(("watched-open", id), "Open Watch", p)
                    .on_click(cx.listener(|this, _, _, cx| this.reveal_panel(crate::PanelKind::Watch, cx)))));
        for (index, watch) in watches.into_iter().enumerate() {
            let role = role.clone();
            rows = rows.child(div().debug_selector(move || format!("watched-{id}-{index}")).h(sp(24.)).flex_shrink_0().flex().items_center().gap(sp(6.))
                // A narrow tile cuts off the image and the rate, never the name or the button.
                .child(div().debug_selector(move || format!("watched-name-{id}-{index}")).flex_grow(1.).flex_shrink(1.).min_w(sp(60.)).truncate()
                    .text_color(if watch.enabled { p.accent } else { p.text_faint }).child(watch.name.clone()))
                .child(div().flex_shrink(3.).min_w_0().overflow_hidden().whitespace_nowrap().flex().items_center().gap(sp(6.))
                    .child(div().text_size(sp(10.)).text_color(p.text_dim).child(if watch.enabled { rate_label(&watch) } else { "Paused".into() }))
                    .child(image_badge(&watch.image, p)))
                .child(button(SharedString::from(format!("watched-remove-{id}-{index}")), "×", p).flex_shrink_0()
                    .tooltip(|window, cx| Tooltip::new("Stop watching").build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_symbol_watch(&role, &watch.image, &watch.name, cx)))));
        }
        Some(rows.into_any_element())
    }
    pub(crate) fn live_symbol_rows(&self, role: &CoreRole, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = div().flex().flex_col().gap(sp(3.));
        let Some(setup) = &self.live.setup else {
            return rows.into_any_element();
        };
        let mut any = false;
        for core in setup.session.cores.iter().filter(|core| role == &core.role) {
            let intents = self.symbol_watch_intents(&core.role);
            if intents.is_empty() {
                continue;
            }
            any = true;
            let state = self.live.snapshot.live_watches.get(&core.role);
            let busy = state.is_some_and(|w| w.pending);
            for (index, intent) in intents.iter().enumerate() {
                let id = format!("live-symbol-{}-{}", core.role.0, index);
                let known = state
                    .and_then(|w| w.row(intent))
                    .and_then(|r| r.value.as_ref());
                let current = state
                    .and_then(|w| w.context.as_ref())
                    .is_some_and(|c| c.current(self.live.snapshot.connection.as_ref()));
                let known = if current
                    && intent.enabled
                    && !busy
                    && state.is_none_or(|s| s.error.is_none())
                {
                    known
                } else {
                    None
                };
                let hardware = state
                    .and_then(|w| w.row(intent))
                    .and_then(|r| r.hardware_value.as_ref())
                    .filter(|_| {
                        current
                            && intent.enabled
                            && !busy
                            && state.is_some_and(|s| s.error.is_none() && s.capture_error.is_none()
                                && s.hardware.as_ref().is_some_and(|capture| capture.state == "running"))
                    });
                let value = known
                    .map(|v| {
                        if let Some(slot) = intent.rtos.as_ref().and_then(|b| b.slot.as_ref()) {
                            return v.value.scalar.as_ref().map_or("Unknown", |s| slot.label(s.value as u32)).to_owned();
                        }
                        v.value.scalar.as_ref().map_or_else(
                            || format!("{} (bytes)", v.value.contents),
                            |s| s.exact.clone().unwrap_or_else(|| s.value.to_string()),
                        )
                    })
                    .unwrap_or_else(|| {
                        if let Some(h) = hardware {
                            return h.value.to_string();
                        }
                        if busy {
                            "Updating…"
                        } else if !intent.enabled {
                            "Paused"
                        } else if self.live.snapshot.connection.is_none() {
                            "Attach to watch"
                        } else if let Some(state) = state {
                            state.watch_status(intent, self.live.snapshot.connection.as_ref())
                        } else {
                            "Not started"
                        }
                        .into()
                    });
                let sample_label = known
                    .map(|v| {
                        let latest = self
                            .live
                            .snapshot
                            .connection
                            .as_ref()
                            .and_then(|c| c.cores().get(&core.role))
                            .is_some_and(|c| c.state_revision == v.sample.state_revision);
                        if !latest {
                            "Previous sample"
                        } else if v.sample.core_state == "halted" {
                            "Halt snapshot"
                        } else {
                            "Probe sample"
                        }
                    })
                    .unwrap_or(
                        if hardware.is_some_and(|v| v.event.degraded || v.event.loss_epoch > 0) {
                            "Trace gaps"
                        } else if hardware.is_some() {
                            "Hardware event"
                        } else {
                            ""
                        },
                    );
                let detail=known.map_or_else(||format!("{} · {}\n{}",core.label,intent.image,intent.elf.display()),|v|
                    format!("{} · {}\n{}\n{} · {} · sample {}\n{}–{} μs · {}\nReads across objects are not atomic.",core.label,intent.image,intent.elf.display(),v.sample.provenance,v.sample.core_state,v.sample.sequence,v.value.host_begin_us,v.value.host_end_us,v.sample.clock));
                let detail = format!("{sample_label}\n{detail}");
                let role = core.role.clone();
                let toggle = intents.clone();
                let remove = intents.clone();
                let remove_role = role.clone();
                let mut row = div()
                    .id(SharedString::from(id.clone()))
                    .min_h(sp(28.))
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(sp(6.))
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                    .child(
                        checkbox(SharedString::from(format!("{id}-toggle")), "", intent.enabled, p)
                            .xsmall()
                            .disabled(busy)
                            .tooltip(|window, cx| Tooltip::new("Enable or pause this live watch").build(window, cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut watches = toggle.clone();
                                watches[index].enabled = !watches[index].enabled;
                                this.set_symbol_watches(role.clone(), watches, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(sp(80.))
                            .text_ellipsis()
                            .overflow_hidden()
                            .text_color(p.accent)
                            .child(intent.name.clone()),
                    )
                    .child(self.watch_graph_button(&core.role, index, intent, busy, p, cx))
                    .child(image_badge(&core.role.0, p))
                    .child(image_badge(&intent.image, p))
                    .when_some(self.image_security_tag(&core.role, &intent.image), |d, tag| d.child(image_badge(tag, p)))
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .w(sp(90.))
                            .flex_shrink_0()
                            .text_right()
                            .text_color(p.text)
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(value),
                    );
                row = row
                    .child(self.watch_rate(&core.role, index, intent, busy, p, cx))
                    .child(self.watch_menu(&core.role, index, intent, busy, p, cx))
                    .child(
                        Button::new(SharedString::from(format!("{id}-remove")))
                            .ghost()
                            .xsmall()
                            .label("×")
                            .disabled(busy)
                            .tooltip("Remove live watch")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut watches = remove.clone();
                                watches.remove(index);
                                this.set_symbol_watches(remove_role.clone(), watches, cx);
                            })),
                    );
                rows = rows.child(row);
            }
            // Capture failures matter here only for rows the capture feeds.
            let capture_error = state
                .filter(|s| s.rows.iter().any(|row| row.intent.enabled && row.intent.source.hardware()))
                .and_then(|s| s.capture_error.as_ref());
            let watch_error = state.and_then(|s| s.request_error.as_ref().or(s.error.as_ref()));
            // A failed capture is retried as a capture: a watch-only update leaves it settled.
            let retry_capture = watch_error.is_none() && capture_error.is_some();
            if watch_error.or(capture_error).is_some() {
                let role = core.role.clone();
                rows = rows.child(
                    div()
                        .flex()
                        .gap(sp(6.))
                        .items_center()
                        .text_color(p.text_dim)
                        .flex_wrap()
                        .children(self.log_mark(crate::PanelKind::Watch, Some(&core.role), p, cx))
                        .child(if retry_capture { "Not recorded over SWO" } else { "Not updated" })
                        .child(button(SharedString::from(format!("watch-setup-{}", core.role.0)), "Trace setup", p)
                            .on_click(cx.listener(|this, _, _, cx| this.reveal_panel(crate::PanelKind::HardwareTrace, cx))))
                        .child(
                            button(
                                SharedString::from(format!("restart-watches-{}", core.role.0)),
                                "Retry",
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if retry_capture {
                                        this.apply_capture(role.clone(), cx);
                                    } else {
                                        this.retry_symbol_watches(role.clone(), cx);
                                    }
                                },
                            )),
                        ),
                );
            }
        }
        if any {
            rows = rows.pb(sp(6.)).border_b_1().border_color(p.border);
        }
        rows.into_any_element()
    }
    pub(crate) fn watch_rate(
        &self,
        role: &CoreRole,
        index: usize,
        intent: &SymbolWatch,
        busy: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rtos = intent.rtos.is_some();
        let data_trace = !rtos && self.core_feature_visible(Some(role), "hardware_trace");
        let weak = cx.weak_entity();
        let role = role.clone();
        let current = intent.interval_ms;
        let source = intent.source;
        let read_safe = intent.read_safe();
        Button::new(SharedString::from(format!("watch-rate-{}-{index}", role.0)))
            .ghost()
            .xsmall()
            .w(sp(110.))
            .flex_shrink_0()
            .label(rate_label(intent))
            .dropdown_caret(true)
            .disabled(busy)
            .text_color(p.text_dim)
            .tooltip("Polling rate or hardware data trace · CPU accesses use shared hardware slots")
            .dropdown_menu(move |mut menu, _, _| {
                for (source, label) in [
                    (WatchSource::DataWrite, "Data trace · writes"),
                    (WatchSource::DataRead, "Data trace · reads"),
                    (WatchSource::DataAccess, "Data trace · reads and writes"),
                ] {
                    if !data_trace { continue; }
                    let weak = weak.clone();
                    let role = role.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let mut watches = this.symbol_watch_intents(&role);
                            let Some(watch) = watches.get_mut(index) else { return };
                            watch.source = source;
                            let watch = watch.clone();
                            this.set_symbol_watches(role.clone(), watches, cx);
                            this.show_data_slot(&role, &watch, cx);
                        });
                    }));
                }
                let halt_weak=weak.clone(); let halt_role=role.clone();
                menu=menu.item(PopupMenuItem::new("Snapshot on halt").checked(source==WatchSource::Halt).disabled(!read_safe || rtos).on_click(move |_,_,cx| {
                    let _=halt_weak.update(cx,|this,cx|{let mut watches=this.symbol_watch_intents(&halt_role);if let Some(w)=watches.get_mut(index){w.source=WatchSource::Halt;}this.set_symbol_watches(halt_role.clone(),watches,cx);});
                }));
                for hz in [1, 2, 5, 10, 20, 25, 50, 100, 250, 500, 1000] {
                    let weak = weak.clone();
                    let role = role.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{hz} Hz"))
                            .checked(source == WatchSource::Poll && current == 1000 / hz)
                            .disabled(!read_safe)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    let mut watches = this.symbol_watch_intents(&role);
                                    if rtos {
                                        for w in watches.iter_mut().filter(|w| w.rtos.is_some()) { w.interval_ms = 1000 / hz; }
                                    }
                                    if let Some(w) = watches.get_mut(index) {
                                        w.interval_ms = 1000 / hz;
                                        w.source = WatchSource::Poll;
                                    }
                                    this.set_symbol_watches(role.clone(), watches, cx);
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
    fn watch_menu(
        &self,
        role: &CoreRole,
        index: usize,
        intent: &SymbolWatch,
        busy: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.weak_entity();
        let role = role.clone();
        let intent = intent.clone();
        Button::new(SharedString::from(format!(
            "watch-settings-{}-{index}",
            role.0
        )))
        .ghost()
        .xsmall()
        .icon(IconName::Settings)
        .disabled(busy)
        .text_color(p.text_dim)
        .tooltip("Memory and value interpretation")
        .dropdown_menu(move |mut menu, _, _| {
            let graph_weak = weak.clone();
            let graph_role = role.clone();
            let graph = !intent.graph;
            menu = menu.item(
                PopupMenuItem::new("Graph in Traces")
                    .checked(intent.graph)
                    .on_click(move |_, _, cx| {
                        let _ = graph_weak.update(cx, |this, cx| {
                            let mut watches = this.symbol_watch_intents(&graph_role);
                            if let Some(w) = watches.get_mut(index) {
                                w.graph = graph;
                            }
                            this.set_symbol_watches(graph_role.clone(), watches, cx);
                            if graph {
                                this.reveal_panel(crate::PanelKind::Traces, cx);
                            }
                        });
                    }),
            );
            if intent.rtos.is_some() { return menu; }
            for (access, label) in [
                ("write", "Break on write"),
                ("read", "Break on read"),
                ("read_write", "Break on read or write"),
            ] {
                let weak = weak.clone();
                let role = role.clone();
                let symbol = intent.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        let context = this.catalog_context(&role);
                        this.command(
                            Command::SymbolWatchpoint {
                                context,
                                symbol: symbol.clone(),
                                access: access.into(),
                            },
                            cx,
                        );
                    });
                }));
            }
            let memory = weak.clone();
            let owner = role.clone();
            let symbol = intent.clone();
            menu = menu.item(PopupMenuItem::new("Show in Memory").disabled(intent.peripheral.is_some()).on_click(
                move |_, window, cx| {
                    let _ = memory.update(cx, |this, cx| {
                        this.symbol_memory(&owner, &symbol, window, cx)
                    });
                },
            ));
            for (scalar, label) in [
                (None, "ELF type / bytes"),
                (Some(ScalarType::U8), "u8"),
                (Some(ScalarType::U16), "u16"),
                (Some(ScalarType::U32), "u32"),
                (Some(ScalarType::I8), "i8"),
                (Some(ScalarType::I16), "i16"),
                (Some(ScalarType::I32), "i32"),
                (Some(ScalarType::F32), "f32"),
            ] {
                let weak = weak.clone();
                let role = role.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("Interpret as {label}"))
                        .checked(intent.scalar == scalar)
                        .disabled(intent.peripheral.is_some())
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                let mut watches = this.symbol_watch_intents(&role);
                                if let Some(w) = watches.get_mut(index) {
                                    w.scalar = scalar;
                                }
                                this.set_symbol_watches(role.clone(), watches, cx);
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element()
    }
}
