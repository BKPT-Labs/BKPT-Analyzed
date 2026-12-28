// SPDX-License-Identifier: GPL-3.0-or-later
//! Semantic acceptance driver for the same actions and state used by both hosts.
use crate::{CorePresentation, DebugWorkspace, PanelKind};
use bkpt_debug_runtime::{Command, GroupAction, RunAction};
use gpui::*;
use serde_json::{json, Value};

impl DebugWorkspace {
    /// Optional development-only command file for thin hosts without their own
    /// automation adapter. No command source is opened in ordinary builds.
    pub fn watch_automation(
        &mut self,
        directory: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let mut previous = None;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                if !this.is_upgradable() {
                    break;
                }
                let path = directory.join("automation.txt");
                let request = cx
                    .background_spawn(async move {
                        let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
                        if Some(modified) == previous {
                            return None;
                        }
                        Some((modified, std::fs::read_to_string(path).ok()?))
                    })
                    .await;
                let Some((modified, request)) = request else {
                    continue;
                };
                previous = Some(modified);
                for line in request.lines().filter(|l| !l.trim().is_empty()) {
                    let quit = line.trim() == "quit";
                    let reply = if quit {
                        "ok".into()
                    } else {
                        this.update_in(cx, |this, window, cx| {
                            let result = this.automate(
                                line.strip_prefix("debug ").unwrap_or(line),
                                window,
                                cx,
                            );
                            cx.notify();
                            result
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                        .map(|r| r.to_string())
                        .unwrap_or_else(|e| format!("error: {e}"))
                    };
                    let path = directory.join("automation.out");
                    if std::env::var_os("BKPT_AUTOMATION_BACKGROUND").is_some() {
                        let _ = cx.update(|window, cx| { window.draw(cx).clear(cx); });
                    }
                    let reply = format!("> {line}\n{reply}\n");
                    cx.background_spawn(async move {
                        use std::io::Write;
                        if let Ok(mut file) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                        {
                            let _ = file.write_all(reply.as_bytes());
                        }
                    })
                    .await;
                    if quit {
                        let _ = cx.update(|_, cx| cx.quit());
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// Hidden automation windows never receive paint messages; synthetic ticks draw one
    /// frame each and record the whole draw as `window draw`.
    fn draw_timed(this: &WeakEntity<Self>, cx: &mut AsyncWindowContext) {
        let started = std::time::Instant::now();
        let _ = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let elapsed = started.elapsed();
        let _ = this.update(cx, |this, _| this.perf.record(crate::perf::Scope::WindowDraw, elapsed));
    }

    pub fn automate(
        &mut self,
        request: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let v: Value = serde_json::from_str(request).map_err(|e| e.to_string())?;
        let text = |key: &str| v[key].as_str().unwrap_or("");
        match text("action") {
            "views" => return Ok(json!({"views": self.view_rows(cx)})),
            "agent-status" => return Ok(json!({"control":self.live.snapshot.control,"error":self.live.snapshot.error,
                "generation":self.live.snapshot.agent_generation})),
            "agent-release" => {
                self.command(Command::ReleaseAgent(None), cx);
                return Ok(json!({"queued":true}));
            }
            "agent-workflow" => return Err("Predefined debug recipes were removed; use ordinary agent commands".into()),
            "recording" => {
                match text("operation") {
                    "open" => self.open_recording(text("path").into(),cx),
                    "stop" => self.select_recorded_stop(v["seq"].as_u64().ok_or("Missing stop sequence")?,cx),
                    "seek" => {let at=v["at_ns"].as_u64().ok_or("Missing cursor time")?;self.live.trace_ui.charts.borrow_mut().pinned=true;self.recordings.timeline.playing=false;self.seek_recording(at,cx);},
                    "mark" => self.save_evidence_marker(text("title").into(),text("note").into(),false,cx),
                    "frame" => self.select_recorded_frame(v["frame"].as_u64().ok_or("Missing frame")? as u32,cx),
                    "close" => self.close_recording(cx),
                    "browse" => self.show_recordings(cx),
                    "snapshot" => {},
                    "play" => { if !self.recordings.timeline.playing { self.toggle_playback(cx); } },
                    "pause" => { if self.recordings.timeline.playing { self.toggle_playback(cx); } },
                    "time-mode" => {
                        let full = match text("mode") { "compact" => false, "full" => true, _ => return Err("Choose compact or full".into()) };
                        self.set_replay_time_mode(full, cx);
                    }
                    "speed" => {
                        self.recordings.timeline.speed = match v["speed"].as_f64() {
                            Some(0.5) => crate::replay_cache::PlaybackSpeed::Half,
                            Some(1.0) => crate::replay_cache::PlaybackSpeed::Normal,
                            Some(2.0) => crate::replay_cache::PlaybackSpeed::Double,
                            _ => return Err("Playback speed must be 0.5, 1 or 2".into()),
                        };
                        cx.notify();
                    },
                    _ => return Err("recording operation: open|seek|mark|stop|frame|close|browse|snapshot|play|pause|speed".into()),
                }
                return Ok(self.recorded_snapshot());
            }

            "disassembly-state" => return Ok(json!(self.code_sources.disassembly.borrow().values().map(|view|view.read(cx).diagnostics()).collect::<Vec<_>>())),
            "events" => {
                if let Some(log) = v["log"].as_bool() {
                    self.live.events.tab = if log { crate::events::EventsTab::Log } else { crate::events::EventsTab::Target };
                }
                match text("operation") {
                    "clear" => self.clear_events(cx),
                    "filter" => {
                        self.live.events.kind = bkpt_debug_runtime::EventKind::ALL.into_iter().find(|kind| kind.label().eq_ignore_ascii_case(text("kind")));
                        self.live.events.query = text("query").into();
                    }
                    "snapshot" => {}
                    _ => return Err("events operation: snapshot|filter|clear".into()),
                }
                self.filter_events();
                cx.notify();
                let journal = if self.live.events.tab == crate::events::EventsTab::Log { &self.live.studio_log.journal } else { &self.live.snapshot.events };
                return Ok(json!({"log":self.live.studio_log.snapshot(),"tab":format!("{:?}",self.live.events.tab),"retained":journal.len(),"evicted":journal.evicted,
                    "revision":journal.revision,"shown":self.live.events.rows.len(),"selected":self.live.events.selected,"follow":self.live.events.follow,
                    "ids":v["includeIds"].as_bool().unwrap_or(false).then(|| self.live.events.rows.iter().map(|row|row.id).collect::<Vec<_>>()),
                    "rows":self.live.events.rows.iter().rev().take(100).map(|r|r.as_ref()).collect::<Vec<_>>()}));
            }
            "test-events-load" => {
                if self.live.snapshot.connection.is_some() { return Err("Synthetic events require a disconnected session".into()); }
                let count=v["rows"].as_u64().unwrap_or(20_000).min(30_000);
                let frames=v["frames"].as_u64().unwrap_or(0).min(10_000);
                let batch=v["perTick"].as_u64().unwrap_or(50).clamp(1,1000);
                let tick=v["tickMs"].as_u64().unwrap_or(50).clamp(1,1000);
                self.live.snapshot.events.clear();
                for index in 0..count { self.live.snapshot.events.push(crate::events::fixture_event(index)); }
                self.live.events.load=Some(cx.spawn_in(window,async move|this,cx| {
                    let mut next=count;
                    for _ in 0..frames {
                        cx.background_executor().timer(std::time::Duration::from_millis(tick)).await;
                        if this.update(cx,|this,cx| {
                            for index in next..next+batch {this.live.snapshot.events.push(crate::events::fixture_event(index));}
                            next+=batch;this.notify_live_samples(cx);
                        }).is_err() {break;}
                        if std::env::var_os("BKPT_AUTOMATION_BACKGROUND").is_some() {Self::draw_timed(&this,cx);}
                    }
                }));
                cx.notify();
            }
            "setup-form" => {
                self.inputs(window, cx);
                let form = self.live.form.clone().ok_or("Open Configure first")?;
                return form.update(cx, |form, cx| form.automate(&v, window, cx));
            }
            "build-launch" => {
                match text("operation") {
                    "adopt-roles" => self.adopt_build_roles(cx)?,
                    "reuse-core" => { self.live.build_core_reuse.insert(text("oldRole").into(), serde_json::from_value(v["target"].clone()).map_err(|error| error.to_string())?); cx.notify(); },
                    "manual" => self.use_manual_images(cx),
                    "status" | "" => {},
                    _ => return Err("build-launch operation: status|adopt-roles|manual".into()),
                }
                return Ok(json!({"next":self.live.next_launch.as_ref().map(|build|json!({"configuration":build.source().label(),"images":build.source().images().iter().map(|image|json!({"target":image.target,"path":image.path,"sourcePath":image.source_path,"coreLabel":image.core_label,"imageLabel":image.image_label})).collect::<Vec<_>>()})),
                    "error":self.next_launch_setup().err(),"saving":self.live.saving,"setup":self.live.setup.as_ref().map(|setup|&setup.session),"active":self.live.snapshot.launch_setup.is_some(),
                    "sourceOwners":self.source_setup().map(|setup|setup.session.cores.iter().map(|core|(core.role.0.clone(),self.source_owners(&core.role,std::path::Path::new(text("path"))))).collect::<std::collections::BTreeMap<_,_>>())}));
            }
            "session-readiness" => return Ok(json!({"enabled": self.session_blocker().is_none(), "reason": self.session_blocker()})),
            "history-state" => {
                let history = &self.live.snapshot.history;
                return Ok(json!({
                    "history": {"selected": history.selected.is_some(), "pending": history.pending,
                        "error": history.error.as_ref().or_else(|| history.captures.values().find_map(|capture| capture.error.as_ref())),
                        "followed": history.followed, "path": history.selected.as_ref().map(|recording| &recording.path),
                        "core": history.selected.as_ref().map(|recording| &recording.summary.source.core_id),
                        "analysis_error":history.analysis_error,"navigation_epoch":history.navigation_epoch,
                        "summary": history.selected.as_ref().and_then(|recording| recording.summary.summary.as_ref()),
                        "analysis": history.analysis.as_ref().map(|data| json!({"functions":data.functions.len(),
                            "edges":data.edges.len(),"dynamic_complete":data.dynamic_complete,"warnings":data.warnings}))},
                    "historyGraph": self.live.trace_ui.history.graph.as_ref().map(|graph| graph.read(cx).summary_snapshot()),
                    "historyGraphSweep": self.live.trace_ui.history.sweep_frames,
                    "historyAnalysis": self.live.trace_ui.history.analysis.snapshot(),
                    "views": self.panels().iter().map(|panel| panel.kind.title()).collect::<Vec<_>>()
                }));
            }
            "history-graph" => {
                match text("operation") {
                    "fit" | "back" => {
                        let graph=self.live.trace_ui.history.graph.clone().ok_or("Open a history graph first")?;
                        let back=text("operation")=="back";
                        cx.defer(move|cx|graph.update(cx,|graph,cx|if back {graph.back(cx)}else{graph.fit(cx)}));
                    }
                    "sweep" => {
                        let graph=self.live.trace_ui.history.graph.clone().ok_or("Open a history graph first")?;
                        let frames=v["frames"].as_u64().unwrap_or(120).clamp(1,500);
                        let row=v["row"].as_u64().unwrap_or(0).min(1024) as u32;
                        let shift=v["shift"].as_bool().unwrap_or(false);
                        let reverse=v["reverse"].as_bool().unwrap_or(false);
                        self.perf.set_enabled(true);self.perf.reset();
                        self.live.trace_ui.history.sweep_frames=0;
                        self.live.trace_ui.benchmark=Some(cx.spawn_in(window,async move|this,cx|{
                            for frame in 0..frames {
                                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                                let fraction=(frame as f64+0.5)/frames as f64;
                                graph.update(cx,|graph,cx|graph.hover_at_fraction(if reverse {1.-fraction}else{fraction},row,shift,cx));
                                Self::draw_timed(&this,cx);
                                if this.update(cx,|this,_|this.live.trace_ui.history.sweep_frames=frame+1).is_err(){break;}
                            }
                        }));
                    }
                    "preference" => self.set_history_view_preference(text("key"), v["value"].as_bool().ok_or("Missing value")?, cx),
                    "live" => self.return_to_live_code(cx),
                    "input" => {
                        let position=point(px(v["x"].as_f64().ok_or("Missing x")? as f32),px(v["y"].as_f64().ok_or("Missing y")? as f32));
                        let modifiers=Modifiers { shift:v["shift"].as_bool().unwrap_or(false), control:v["control"].as_bool().unwrap_or(false),
                            platform:v["platform"].as_bool().unwrap_or(false), alt:v["alt"].as_bool().unwrap_or(false), ..Default::default() };
                        let button=if text("button")=="right" {MouseButton::Right}else{MouseButton::Left};
                        let click_count=v["clicks"].as_u64().unwrap_or(1) as usize;
                        let event=match text("event") {
                            "move"=>PlatformInput::MouseMove(MouseMoveEvent{position,modifiers,pressed_button:v["dragging"].as_bool().unwrap_or(false).then_some(button)}),
                            "down"=>PlatformInput::MouseDown(MouseDownEvent{position,modifiers,button,click_count,..Default::default()}),
                            "up"=>PlatformInput::MouseUp(MouseUpEvent{position,modifiers,button,click_count}),
                            "wheel"=>PlatformInput::Scroll(ScrollWheelEvent{position,modifiers,delta:ScrollDelta::Pixels(point(px(v["dx"].as_f64().unwrap_or(0.) as f32),px(v["dy"].as_f64().unwrap_or(0.) as f32))),..Default::default()}),
                            _=>return Err("Unknown history input event".into()),
                        };
                        let graph=self.live.trace_ui.history.graph.clone().ok_or("Open a history graph first")?;
                        // GPUI's dispatch_event return type is private. Exercise the exact
                        // registered handlers against painted bounds without OS input/focus.
                        cx.defer(move|cx|graph.update(cx,|graph,cx|graph.input(event,cx)));
                    }
                    _=>return Err("Unknown history graph operation".into()),
                }
            }
            "app-settings" => {
                if text("operation") == "open" { self.open_app_settings(window, cx); }
                let settings = self.app_settings.clone().ok_or("Application settings are unavailable")?;
                let mut result = settings.update(cx, |settings, cx| settings.automate(text("operation"), text("field"), text("path"), window, cx));
                result["activeToolkitPath"] = json!(self.live.setup.as_ref().and_then(|s| s.app_toolkit.as_ref()));
                return Ok(result);
            }
            "history" => {
                use bkpt_debug_runtime::{CaptureCommand as C, HistoryCommand as H};
                if text("operation") == "configure" {
                    let role = self.history_core(text("role"))?;
                    self.automate_history_settings(&role, &v["settings"], cx)?;
                    return Ok(json!({"cores": self.history_setup_snapshot(cx)}));
                }
                // Without a core it is the first one.
                let core=|| self.history_core(text("role"));
                let command=match text("operation") {
                    "discover"=>C::Discover.on(core()?),
                    "arm"=>C::Arm(serde_json::from_value(v["settings"].clone()).map_err(|e|e.to_string())?).on(core()?),
                    "stop"=>C::Disarm.on(core()?),
                    "snapshot"=>C::Snapshot.on(core()?),
                    "follow-core"=>H::FollowCore(core()?),
                    "follow"=>H::Follow,
                    "recordings"=>H::RefreshRecordings,
                    "open"=>H::Open(text("path").into()),
                    "clear"=>H::ClearRecordings,
                    "delete"=>H::DeleteSession(text("path").into()),
                    "select"=>H::SelectInvocation(v["id"].as_u64().ok_or("Missing native invocation ID")?.try_into().map_err(|_|"Invocation ID out of range")?),
                    "window"=>H::Window{start:v["start"].as_u64().ok_or("Missing window start")?,end:v["end"].as_u64().ok_or("Missing window end")?,pixels:1024,max_depth:1024},
                    "disassembly"=>H::Disassembly{pc:v["pc"].as_u64().ok_or("Missing PC")?.try_into().map_err(|_|"PC out of range")?,toolchain_prefix:v["toolchain_prefix"].as_str().map(str::to_owned)},
                    _=>return Err("Unknown history operation".into()),
                };
                if let H::Open(path) = command {
                    self.open_history_recording(path, cx);
                } else {
                    self.history_action(command,cx);
                }
            }
            "message-fixture" => {
                if self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() {
                    return Err("Message fixtures require a disconnected, idle workspace".into());
                }
                if text("operation") == "dismiss" {
                    self.message_banner.dismiss(&self.live.snapshot, self.live.generation);
                } else {
                    self.live.snapshot.record_error(text("message").to_owned());
                }
                cx.notify();
            }
            "trace-chart" => {
                self.reveal_panel(PanelKind::Traces,cx);
                let mut charts=self.live.trace_ui.charts.borrow_mut();
                let id=v["id"].as_u64().unwrap_or(0);
                match text("operation") {
                    "type"=>{let kind=crate::trace_chart_types::ChartType::from_label(text("kind")).ok_or("Unknown chart type")?;if !charts.signals.contains_key(&id){return Err("Unknown signal".into());}charts.styles.entry(id).or_default().kind=kind;},
                    "dock"=>{let tile=v["tile"].as_u64().ok_or("Missing target tile")?;let edge=match text("edge"){"left"=>Some(va_gpui_kit::layout::DropEdge::Left),"right"=>Some(va_gpui_kit::layout::DropEdge::Right),"top"=>Some(va_gpui_kit::layout::DropEdge::Top),"bottom"=>Some(va_gpui_kit::layout::DropEdge::Bottom),_=>None};charts.dock(id,tile,edge);},
                    "normalize"=>{charts.styles.entry(id).or_default().normalized=v["enabled"].as_bool().unwrap_or(true);},
                    "stats"=>{charts.styles.entry(id).or_default().stats=v["enabled"].as_bool().unwrap_or(true);},
                    "separate"=>charts.separate(id),
                    "wheel" => {
                        let tile = v["tile"].as_u64().ok_or("Missing chart tile")?;
                        let ids = charts.layout.tile_items(tile).ok_or("Unknown chart tile")?;
                        let first = ids.first().and_then(|id| charts.signals.get(id)).ok_or("Empty chart tile")?;
                        let clock = first.clock.clone();
                        let (start, end) = charts.window(first);
                        let rtos = ids.iter().any(|id| charts.styles.get(id)
                            .is_some_and(|s| s.kind == crate::trace_chart_types::ChartType::Rtos));
                        let element = window.debug_element_bounds(&format!("chart-plot-{tile}")).ok_or("Chart plot is not visible")?;
                        let bounds = crate::trace_plot::plot_bounds(element, rtos);
                        let fraction = v["fraction"].as_f64().unwrap_or(0.5).clamp(0., 1.) as f32;
                        let event = ScrollEvent {
                            position: point(bounds.origin.x + bounds.size.width * fraction, bounds.center().y),
                            modifiers: Modifiers { control: v["control"].as_bool().unwrap_or(false),
                                shift: v["shift"].as_bool().unwrap_or(false), ..Default::default() },
                            delta: ScrollDelta::Pixels(point(px(v["dx"].as_f64().unwrap_or(0.) as f32),
                                px(v["dy"].as_f64().unwrap_or(0.) as f32))),
                            ..Default::default()
                        };
                        drop(charts);
                        self.scroll_trace_window(&clock, start, end, bounds, &event, cx);
                        let charts = self.live.trace_ui.charts.borrow();
                        return Ok(json!({"clock":clock,"span":charts.span,"ends":charts.ends}));
                    }
                    "fit"=>{drop(charts);self.fit_trace_window();cx.notify();return Ok(json!({"ok":true}));},
                    "freeze"=>{if self.recordings.active(){return Err("Replay already contains saved history".into());}charts.hold_all();drop(charts);cx.notify();return Ok(json!({"ok":true}));},
                    "follow"=>{if self.recordings.active(){return Err("Replay already contains saved history".into());}charts.follow_live();drop(charts);cx.notify();return Ok(json!({"ok":true}));},
                    _=>return Err("Unknown chart operation".into()),
                }
                drop(charts);self.save_layout();cx.notify();
            },
            // Synthetic sampled rows for timing the Traces panel without hardware. Only
            // reachable through the automation hook, and never over a live session.
            // `rows` (1..=64), `points` per row (up to `historySamples`), then `frames` ticks every
            // `tickMs` appending `samplesPerTick` samples per row (default: 1 kHz).
            // `midpointGap` introduces a discontinuity in the preloaded data.
            // Hidden automation windows draw one frame per tick explicitly.
            "test-trace-load"=>{
                if self.live.snapshot.connection.is_some() {return Err("Synthetic trace load requires a disconnected session".into());}
                let limit = v.get("historySamples").map(|value|
                    serde_json::from_value::<bkpt_debug_runtime::WatchHistoryLimit>(value.clone())
                ).transpose().map_err(|error| error.to_string())?.unwrap_or_default();
                let midpoint_gap = v["midpointGap"].as_bool().unwrap_or(false);
                self.live.snapshot.live_watches.clear();
                let count=v["rows"].as_u64().unwrap_or(32).clamp(1,64) as usize;
                let points=v["points"].as_u64().unwrap_or(8192).clamp(1,limit.samples() as u64);
                let tick_ms=v["tickMs"].as_u64().unwrap_or(16).clamp(1,1000);
                let frames=v["frames"].as_u64().unwrap_or(120).min(100_000);
                let per_tick=v["samplesPerTick"].as_u64().unwrap_or(tick_ms).min(4096);
                for n in 0..count {
                    let role=bkpt_debug_model::config::CoreRole(format!("test-core-{}",n/16));
                    let mut series=bkpt_debug_runtime::TraceSeries::default();
                    series.set_limit(limit);
                    for x in 0..points {
                        if midpoint_gap && x == points / 2 { series.break_segment(); }
                        series.push(x*1000,((x+n as u64)%997) as f64);
                    }
                    let watches = self.live.snapshot.live_watches.entry(role).or_default();
                    watches.history_limit = limit;
                    watches.rows.push(bkpt_debug_runtime::WatchRow{
                        intent:bkpt_debug_runtime::SymbolWatch{peripheral:None,rtos:None,image:format!("image-{}",n%2),name:format!("signal-{n}"),elf:"test-only.elf".into(),scalar:None,interval_ms:1,event_interval_ms:50,enabled:true,source:bkpt_debug_runtime::WatchSource::Poll,graph:true},value:None,hardware_value:None,series,
                    });
                }
                self.perf.set_enabled(true);
                self.perf.reset();
                self.reveal_panel(PanelKind::Traces,cx);
                let background=std::env::var_os("BKPT_AUTOMATION_BACKGROUND").is_some();
                self.live.trace_ui.benchmark=Some(cx.spawn_in(window,async move|this,cx|{
                    let mut next=points;
                    for _ in 0..frames {
                        cx.background_executor().timer(std::time::Duration::from_millis(tick_ms)).await;
                        if this.update(cx,|this,cx|{
                            for state in this.live.snapshot.live_watches.values_mut(){for row in &mut state.rows{for n in 0..per_tick {let t=next+n;row.series.push(t*1000,(t%997) as f64);}}}
                            next+=per_tick;
                            this.perf.count(crate::perf::Counter::NotifyTick,1);
                            this.notify_live_samples(cx);
                        }).is_err(){break;}
                        if background {Self::draw_timed(&this,cx);}
                    }
                }));
            },
            // Semantic hover: the cursor at `fraction` of the first chart's window. With
            // `sweep`, moves it across the window in that many steps every `intervalMs`.
            "trace-cursor"=>{
                let fraction=v["fraction"].as_f64().unwrap_or(0.5);
                let sweep=v["sweep"].as_u64().unwrap_or(0).min(100_000);
                let interval_ms=v["intervalMs"].as_u64().unwrap_or(8).clamp(1,1000);
                if sweep==0 {self.hover_cursor_at(fraction,cx)?;}
                else {
                    let background=std::env::var_os("BKPT_AUTOMATION_BACKGROUND").is_some();
                    self.live.trace_ui.benchmark=Some(cx.spawn_in(window,async move|this,cx|{
                        for step in 0..sweep {
                            cx.background_executor().timer(std::time::Duration::from_millis(interval_ms)).await;
                            let fraction=(step as f64+0.5)/sweep as f64;
                            if !matches!(this.update(cx,|this,cx|this.hover_cursor_at(fraction,cx)),Ok(Ok(()))) {break;}
                            if background {Self::draw_timed(&this,cx);}
                        }
                    }));
                }
            },
            "trace-perf"=>{
                match text("operation") {
                    "on"=>self.perf.set_enabled(true),
                    "off"=>self.perf.set_enabled(false),
                    "reset"=>self.perf.reset(),
                    "snapshot"=>return Ok(json!(self.perf.snapshot())),
                    _=>return Err("trace-perf operation: on|off|reset|snapshot".into()),
                }
            },
            "peripheral-search"=>{
                self.reveal_panel(PanelKind::Peripherals,cx);self.inputs(window,cx);
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                self.select_view_core(PanelKind::Peripherals,role.clone(),cx);
                let panel=self.presentations.views[&PanelKind::Peripherals].slots.iter().find(|(r,_)|r==&role).ok_or("Unknown core")?.1;
                let input=self.live.inputs.get_mut(&panel.id).ok_or("No peripheral input")?;
                input.text.update(cx,|i,cx|i.set_value(text("filter").to_owned(),window,cx));self.refresh_peripherals(panel,cx);
            },
            "peripheral-expand"=>{
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                let panel=self.presentations.views.get(&PanelKind::Peripherals).and_then(|v|v.slots.iter().find(|(r,_)|r==&role)).ok_or("No peripheral lane")?.1;
                let key=(panel.id,text("name").to_owned());
                if !self.peripheral_ui.open.remove(&key){self.peripheral_ui.open.insert(key);}
                cx.notify();
            },
            "peripheral-action"=>{
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                let row=self.live.snapshot.peripherals.values().filter(|c|c.role==role && !c.loading)
                    .flat_map(|c|c.registers.iter()).find(|r|r.peripheral==text("peripheral") && r.register==text("register")).ok_or("Register not loaded")?;
                let intent=bkpt_debug_runtime::SymbolWatch::from_peripheral(row)?;
                if let Some(access)=v["access"].as_str(){
                    let context=self.catalog_context(&role);self.command(Command::SymbolWatchpoint{context,symbol:intent,access:access.into()},cx);
                }else{
                    let source=serde_json::from_value(v.get("source").cloned().unwrap_or(json!("poll"))).map_err(|e|e.to_string())?;
                    self.monitor_peripheral(role,intent,source,cx);
                }
            },
            "symbol-search"=>{
                self.reveal_panel(PanelKind::Symbols,cx);self.inputs(window,cx);
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                self.select_view_core(PanelKind::Symbols,role.clone(),cx);
                let panel=self.presentations.views[&PanelKind::Symbols].slots.iter().find(|(r,_)|r==&role).ok_or("Unknown core")?.1;
                let input=self.live.inputs.get_mut(&panel.id).ok_or("No symbol input")?;
                input.selection.image_id=v["image"].as_str().map(|s|bkpt_debug_model::config::ImageId(s.into()));
                input.text.update(cx,|i,cx|i.set_value(text("filter").to_owned(),window,cx));self.refresh_symbols(panel,cx);
            },
            "symbol-action"=>{
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                let catalog=self.live.snapshot.symbols.values().find(|c|c.context.role==role && !c.loading).ok_or("Catalog not ready")?;
                let mut matches = catalog.symbols.iter().filter(|s| s.name == text("name") && s.image_id == text("image")
                    && v.get("address").is_none_or(|a| a.as_u64().or_else(|| a.as_str().and_then(bkpt_debug_runtime::parse_address)) == Some(s.address.into())));
                let symbol = matches.next().ok_or("Symbol not found")?.clone();
                if matches.next().is_some() { return Err("Multiple symbols match. Supply the symbol address.".into()); }
                let context=catalog.context.clone();
                let intent=bkpt_debug_runtime::SymbolWatch::from_symbol(&symbol);
                match text("choice") {
                    "live"=>self.add_symbol_watch(role,&symbol,cx),
                    "memory"=>self.pin_memory_symbol(&context,&symbol,window,cx),
                    access=>self.command(Command::SymbolWatchpoint{context,symbol:intent,access:access.into()},cx),
                }
            },
            "trace-settings"=>{
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                self.trace_inputs(window,cx);
                let inputs=self.live.trace_ui.inputs.get(&role).ok_or("Unknown trace core")?.clone();
                for (input,key) in inputs.iter().zip(["cpuHz","traceHz","swoHz"]) {
                    let value=v[key].as_u64().filter(|n| *n>0).map(|n|n.to_string()).unwrap_or_default();
                    input.update(cx,|i,cx|i.set_value(value,window,cx));
                }
                self.apply_trace_settings(role,cx);
            },
            "trace-capture"=>{
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                let pc=match text("source") { "itm"=>false, "pc"=>true, _=>return Err("Trace source must be itm or pc".into()) };
                self.capture_inputs(window,cx);
                let inputs=self.live.trace_ui.acquisition.inputs.get(&role).ok_or("Unknown trace core")?.clone();
                if let Some(value)=v[if pc {"cycles"} else {"ports"}].as_u64() {
                    inputs[usize::from(pc)].update(cx,|input,cx|input.set_value(value.to_string(),window,cx));
                    let value=u32::try_from(value).map_err(|error|error.to_string())?;
                    self.edit_capture(role.clone(),|channels| if pc {channels.pc_sample_cycles=value} else {channels.itm_ports=value},cx);
                }
                self.configure_capture(role,pc,v["enabled"].as_bool().unwrap_or(true),cx);
            },
            "capture-config"=>{
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                self.capture_inputs(window,cx);
                let inputs=self.live.trace_ui.acquisition.inputs.get(&role).ok_or("Unknown capture core")?.clone();
                for (input,key) in inputs.iter().zip(["ports","cycles","intervalMs","burstMs"]) {
                    if let Some(value)=v.get(key) {
                        let value=value.as_str().map(str::to_owned).unwrap_or_else(||value.to_string());
                        input.update(cx,|input,cx|input.set_value(value,window,cx));
                    }
                }
                let clocks=self.live.trace_ui.inputs.get(&role).ok_or("Unknown trace core")?.clone();
                for (input,key) in clocks.iter().zip(["cpuHz","traceHz","swoHz"]) {
                    if let Some(value)=v.get(key) {
                        let value=value.as_str().map(str::to_owned).unwrap_or_else(||value.to_string());
                        input.update(cx,|input,cx|input.set_value(value,window,cx));
                    }
                }
                let mode=v.get("mode").map(|mode|serde_json::from_value::<bkpt_debug_runtime::CaptureMode>(mode.clone())).transpose().map_err(|error|error.to_string())?;
                let counters=v.get("counters").map(|value|serde_json::from_value::<Vec<bkpt_debug_runtime::CounterName>>(value.clone())).transpose().map_err(|error|error.to_string())?;
                self.edit_capture(role.clone(),|channels| {
                    if let Some(mode)=mode {channels.mode=mode;}
                    if let Some(enabled)=v["pc"].as_bool() {channels.pc_sample_cycles=if enabled {16384}else{0};}
                    if v.get("ports").is_some() {channels.itm_ports=if v["ports"].as_u64()==Some(0){0}else{1};}
                    if let Some(enabled)=v["itm"].as_bool() {channels.itm_ports=if enabled {channels.itm_ports.max(1)}else{0};}
                    if let Some(exceptions)=v["exceptions"].as_bool() {channels.exceptions=exceptions;}
                    if let Some(counters)=counters {channels.counters=counters;}
                },cx);
                if v["apply"].as_bool().unwrap_or(true) {self.apply_whole_capture_form(role,cx);}
            },
            "trace-tab"=>{
                self.live.trace_ui.acquisition.etm_tab=match text("tab") {
                    "itm"=>false,"instruction"=>true,_=>return Err("Trace tab must be itm or instruction".into())
                };
                self.reveal_panel(PanelKind::HardwareTrace,cx);
            },
            "map-target-core"=>self.map_target_core(bkpt_debug_model::config::CoreRole(text("role").into()),text("endpoint").into(),cx)?,
            "resources"=>self.command(Command::ReadResources(bkpt_debug_model::config::CoreRole(text("role").into())),cx),
            "watch-settings" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let parent = self.presentations.views.get(&PanelKind::Watch)
                    .and_then(|view| view.slots.iter().find(|(core, _)| core == &role))
                    .map(|(_, panel)| panel.id).ok_or("Open Watch for this core first")?;
                if let Some(samples) = v.get("historySamples") {
                    if self.recordings.active() { return Err("History capacity applies to live watches".into()); }
                    let limit = serde_json::from_value(samples.clone()).map_err(|e| e.to_string())?;
                    self.stack_scope(parent).ok_or("Configure Watch for this project and core first")?;
                    self.set_watch_history(parent, limit, cx);
                }
                if let Some(open) = v.get("rtosExpanded") {
                    self.set_rtos_card_open(parent, open.as_bool().ok_or("Expected rtosExpanded to be a Boolean")?, cx);
                }
                let preference = self.stack_preference(parent);
                return Ok(json!({"historySamples": preference.watch_history, "rtosExpanded": preference.rtos_card_open()}));
            }
            "symbol-watch"=>{
                let role=bkpt_debug_model::config::CoreRole(text("role").into());
                let mut watches=self.symbol_watch_intents(&role);
                let index=watches.iter().position(|w|w.name==text("name") && w.image==text("image")).ok_or("Watch not found")?;
                if v["remove"]==true {watches.remove(index);}else{
                    if let Some(interval)=v["intervalMs"].as_u64(){watches[index].interval_ms=interval;}
                    if let Some(enabled)=v["enabled"].as_bool(){watches[index].enabled=enabled;}
                    if let Some(graph)=v["graph"].as_bool(){watches[index].graph=graph;}
                    if let Some(source)=v.get("source"){watches[index].source=serde_json::from_value(source.clone()).map_err(|e|e.to_string())?;}
                    if let Some(scalar)=v.get("scalar"){watches[index].scalar=serde_json::from_value(scalar.clone()).map_err(|e|e.to_string())?;}
                }
                self.set_symbol_watches(role,watches,cx);
            },
            "test-window-size" => {
                if std::env::var_os("BKPT_AUTOMATION_BACKGROUND").is_none() {
                    return Err("Test sizing requires an isolated hidden window".into());
                }
                // Windows does not establish client geometry until the hidden
                // window receives a resize. Keep acceptance off the desktop.
                window.resize(size(px(v["width"].as_f64().unwrap_or(1440.) as f32), px(v["height"].as_f64().unwrap_or(960.) as f32)));
            }
            "globals" => {
                self.load_stack_globals(bkpt_debug_model::PanelId(v["inspector"].as_u64().ok_or("inspector required")?), v["filter"].as_str().unwrap_or("").into(),cx);
            }
            "value-action" => {
                self.value_choice(bkpt_debug_model::PanelId(v["parent"].as_u64().unwrap_or(0)),
                    bkpt_debug_model::PanelId(v["inspector"].as_u64().ok_or("inspector required")?),
                    bkpt_debug_model::VariableNodeId(v["node"].as_u64().ok_or("node required")?),
                    v["choice"].as_str().ok_or("choice required")?,window,cx);
            }
            "value-set" => {
                let input=self.live.value_editor.as_ref().ok_or("No value editor")?.input.clone();
                input.update(cx,|i,cx|i.set_value(v["value"].as_str().unwrap_or_default().to_owned(),window,cx));
                self.submit_value(cx);
            }
            "capture-health-view" => {
                let pc = match text("source") {"pc"=>true,"itm"=>false,_=>return Err("Capture source must be pc or itm".into())};
                return Ok(self.capture_health_view_snapshot(pc,v["limit"].as_u64().unwrap_or(100).min(100) as usize));
            },
            "pc-line-hits" => {
                if let Some(enabled) = v["enabled"].as_bool() {
                    self.live.trace_ui.acquisition.show_line_hits = enabled;
                    self.sync_source_markers(cx);
                }
                return Ok(json!({"enabled":self.live.trace_ui.acquisition.show_line_hits,
                    "evictedLines":self.live.snapshot.pc_profiles.evicted_lines,
                    "panes":self.code_sources.state.cores.keys().map(|role| json!({
                        "role":role.0,"counts":self.displayed_source_input(role,cx).and_then(|view|
                            view.read(cx).sample_counts().cloned())
                    })).collect::<Vec<_>>()}));
            },
            "snapshot" => {
                let s = &self.live.snapshot;
                let mut snapshot=json!({
                    "uiScale": va_gpui_kit::theme::ui_scale(),
                    "phase": format!("{:?}", s.phase), "busy": s.busy, "error": s.error,
                    "completed": s.completed_actions, "editing": self.live.editing,
                    "renderCache": {
                        "panels": self.panel_bodies.borrow().iter().map(|(panel, view)| json!({"kind":panel.kind.title(), "entity":format!("{:?}",view.entity_id())})).collect::<Vec<_>>(),
                        "chartControls": self.live.trace_ui.controls.borrow().len(),
                    },
                    "session": s.connection.as_ref().map(|c| json!({"id":c.session_id(),"incarnation":c.incarnation(),"sequence":c.sequence(),"synchronized":c.synchronized()})),
                    "codeMode": self.code_mode.label(),
                    "tabs": self.tab_geometry.borrow().iter().map(|(kind,b)| json!({"view":kind.title(),"x":f32::from(b.origin.x),"y":f32::from(b.origin.y),"width":f32::from(b.size.width),"height":f32::from(b.size.height)})).collect::<Vec<_>>(),
                    "sourcePanes": self.code_sources.state.cores.iter().map(|(r,c)| json!({"role": r.0, "state": format!("{:?}", c.state), "path": c.cursor.as_ref().map(|s| &s.source.path), "line": c.cursor.as_ref().map(|s| s.source.line), "frame": c.cursor.as_ref().map(|s| s.frame), "navigation": c.cursor.as_ref().map(|s| s.navigation), "image": self.source_image(r), "input": self.displayed_source_input(r, cx).map(|i| format!("{:?}", i.entity_id())), "bufferRevision": self.displayed_source_input(r, cx).map(|i| i.read(cx).buffer_revision(cx)), "error": self.code_sources.errors.get(r), "markerMessage": self.code_sources.marker_messages.get(r), "gutter": self.displayed_source_input(r, cx).map(|i| i.read(cx).gutter_markers().iter().map(|m| json!({"row": m.row, "glyph": m.glyph.as_str(), "label": m.label.as_str()})).collect::<Vec<_>>())})).collect::<Vec<_>>(),
                    "sessionCore": self.live.single_core.as_ref().map(|r| &r.0),
                    "stackPreferences": self.stack_preferences,
                    "valueOutcome": s.value_outcome,
                    "valueEditor": self.live.value_editor.as_ref().map(|e|json!({"inspector":e.inspector.0,"node":e.node.0,"info":e.info,"error":e.error,"ticket":e.ticket})),
                    "stackInspectors": self.live.stack_inspectors.iter().map(|((parent, _), i)| json!({"parent":parent.0,"id":i.panel.0,"context":i.context,"tree":i.tree,"expressions":i.expressions,"globals":i.globals,"globalsError":i.globals_error,"globalsPending":i.globals_read.is_some(),"formatted":i.formatted,"preference":i.preference,"pendingRoots":i.root_reads.len(),"queuedRoots":i.queued.len(),"pendingChildren":i.children.keys().map(|id|id.0).collect::<Vec<_>>()})).collect::<Vec<_>>(),
                    "variableGeometry": self.variable_geometry.borrow().iter().map(|((inspector, node), g)| {
                        let bounds = |b: Option<Bounds<Pixels>>| b.map(|b| json!({"x":f32::from(b.origin.x),"y":f32::from(b.origin.y),"width":f32::from(b.size.width),"height":f32::from(b.size.height)}));
                        json!({"inspector":inspector,"node":node,"text":g.text,"expression":g.expression,"row":bounds(g.row),"value":bounds(g.value)})
                    }).collect::<Vec<_>>(),
                    "views": self.panels().iter().map(|p| json!({"kind": p.kind.title(), "id": p.id.0,
                        "presentation": self.presentations.views.get(&p.kind).map(|v| json!({"mode": format!("{:?}", v.mode), "selected": v.selected.as_ref().map(|r| &r.0), "slots": v.slots.iter().map(|(r, p)| json!({"role": r.0, "id": p.id.0})).collect::<Vec<_>>(), "visible": v.visible().iter().map(|p| p.id.0).collect::<Vec<_>>() })) })).collect::<Vec<_>>(),
                    "controls": {"continueAll": s.controls.continue_all.enabled, "pauseAll": s.controls.pause_all.enabled, "cores": s.controls.cores.iter().map(|(r,c)| json!({"role": r.0, "state": c.status, "pending": format!("{:?}", c.pending), "continue": c.continue_.enabled, "pause": c.pause.enabled, "step": c.step_over.enabled, "error": c.error, "needsRefresh": c.needs_refresh})).collect::<Vec<_>>()},
                    "probes": s.probes, "scan": s.scan, "cleanup": s.cleanup, "architecture": s.architecture, "targetCapabilities": s.target_capabilities, "probeSourcesUnavailable": s.probe_sources_unavailable, "sourceBreakpoints": s.source_breakpoints,
                    "sourceIndexReady": self.code_sources.index.is_some(),
                    "savedBreakpoints": self.live.snapshot.saved_breakpoints,
                    "savedBreakpointRows": self.live.setup.as_ref().map(|s| s.session.cores.iter().flat_map(|c| self.saved_point_rows(&c.role).into_iter().map(|p| json!({"source":p.source,"role":p.target.core_role,"image":p.target.image_id,"message":p.message,"point":p.point}))).collect::<Vec<_>>()),
                    "sourceIndexErrors": self.code_sources.index.as_ref().map(|i| i.images.iter().filter_map(|((r, id), result)| result.as_ref().err().map(|e| format!("{}:{}: {e}", r.0, id.0))).collect::<Vec<_>>()),
                    "breakpointRows": s.panels.values().filter_map(|p| if let bkpt_debug_model::PanelStatus::Ready { context, data: bkpt_debug_model::InspectionData::Breakpoints(points) } = p.status() { Some(points.iter().map(|point| self.breakpoint_row_label(&context.selection.core_role, point)).collect::<Vec<_>>()) } else { None }).flatten().collect::<Vec<_>>(),
                    "runToLabels": self.live.setup.as_ref().map(|s| s.session.cores.iter().map(|c| (c.role.0.clone(), c.run_to.as_ref().map_or("Run to".to_owned(), |d| d.symbol.clone()))).collect::<std::collections::BTreeMap<_,_>>()),
                    "setup": self.live.setup.as_ref().map(|s| json!({"session": s.session, "local": s.local})),
                    "cores": s.connection.as_ref().map(|c| c.cores().iter().map(|(r, c)| json!({"role": r.0, "endpoint": c.endpoint, "state": format!("{:?}", c.state), "revision": c.state_revision, "stop": c.stop_id})).collect::<Vec<_>>()),
                    "panels": s.panels.iter().map(|(id, panel)| json!({"id": id.0, "role": panel.selection().core_role.0, "frame": panel.selection().frame, "status": format!("{:?}", panel.status()), "typedStatus": panel.status()})).collect::<Vec<_>>()
                });
                snapshot["waitingBreakpoints"] = json!(s.waiting_breakpoints);
                snapshot["scanRestored"] = json!(s.scan_restored);
                let recorders: std::collections::BTreeMap<_, _> = s.recorders.iter().map(|(role, r)| (&role.0, json!({
                    "state": r.state, "observation": r.observation, "bytes": r.bytes,
                    "drained_stop_id": r.drained_stop_id, "dropped_packets": r.dropped_packets, "error": r.error
                }))).collect();
                snapshot["recorder"] = if recorders.len() == 1 { json!(recorders.values().next()) } else { Value::Null };
                snapshot["recorders"] = json!(recorders);
                snapshot["saving"] = json!(self.live.saving);
                snapshot["security"] = json!(s.security);
                snapshot["faults"] = json!(s.faults.iter().map(|(role, fault)| (&role.0, json!({
                    "configuration": fault.configuration, "capture": fault.capture,
                    "error": fault.error, "pending": fault.pending, "register": self.fault_registers.get(role).map(|s| &s.name),
                    "stale": fault.capture.as_ref().is_some_and(|c| !c.current(s.connection.as_ref())),
                    "visible": self.panel_is_active(PanelKind::FaultAnalyzer)
                }))).collect::<std::collections::BTreeMap<_, _>>());
                snapshot["securityStrips"] = json!(s.security.keys().filter_map(|role| self.security_strip_state(role).map(|(text, stale, tooltip)| json!({"role":role.0,"text":text,"stale":stale,"tooltip":tooltip}))).collect::<Vec<_>>());
                snapshot["sourceSecurityStrips"] = json!(self.code_sources.state.cores.keys().filter_map(|role| self.source_security_label(role).map(|(text, tooltip)| json!({"role":role.0,"text":text,"tooltip":tooltip}))).collect::<Vec<_>>());
                snapshot["pcProfiles"] = json!({"revision":s.pc_profiles.revision,"generation":s.pc_profiles.generation,"evictedRows":s.pc_profiles.evicted_rows,"evictedSamples":s.pc_profiles.evicted_samples,"rows":s.pc_profiles.rows().map(|row|json!({"samples":row.samples,"event":row.event})).collect::<Vec<_>>()});
                let health_count=s.capture_health.records().count();
                snapshot["captureHealth"]=json!({"revision":s.capture_health.revision,"count":health_count,"truncated":health_count>256,"records":s.capture_health.records().take(256).collect::<Vec<_>>()});
                snapshot["errorRevision"] = json!(s.error_revision);
                snapshot["studioLog"] = self.live.studio_log.snapshot();
                snapshot["errorBanner"] = json!(self.message_banner.visible(s, self.live.generation));
                snapshot["peripherals"]=json!(s.peripherals.iter().map(|(id,c)|json!({"panel":id.0,"catalog":c.as_ref()})).collect::<Vec<_>>());
                snapshot["symbols"]=json!(s.symbols.iter().map(|(id,c)|json!({"panel":id.0,"catalog":c})).collect::<Vec<_>>());
                snapshot["liveWatches"]=json!(s.live_watches);
                snapshot["hardwareResources"]=json!(s.resources);
                snapshot["history"]=json!(s.history);
                self.add_first_capture(&mut snapshot["history"]);
                snapshot["historySetup"]=self.history_setup_snapshot(cx);
                snapshot["historyCallBlocks"]=json!(self.history_call_blocks(cx));
                snapshot["historyGraph"]=self.live.trace_ui.history.graph.as_ref().map(|g|g.read(cx).snapshot()).unwrap_or(Value::Null);
                snapshot["historyCode"]=self.history_code_snapshot(cx);
                snapshot["historyGraphSweep"]=json!(self.live.trace_ui.history.sweep_frames);
                snapshot["historyAnalysis"]=self.live.trace_ui.history.analysis.snapshot();
                snapshot["targetDiscovery"]=json!(s.target_summary(self.live.setup.as_ref(),self.live.single_core.as_ref()));
                snapshot["traceSettings"]=json!(s.trace_settings);
                snapshot["traceChannels"]=json!(s.trace_channels);
                snapshot["captureOperations"]=json!(s.capture_operations);
                snapshot["captureSetup"]=json!(self.live.setup.as_ref().map(|setup|setup.session.cores.iter().map(|core| {
                    let mut form = self.capture_form_snapshot(&core.role, cx);
                    form["slots"] = json!(self.core_data_slots(&core.role));
                    form["highlight"] = json!(self.live.trace_ui.highlight.as_ref().filter(|(role, _, _)| role == &core.role).map(|(_, image, name)| format!("{image}:{name}")));
                    form
                }).collect::<Vec<_>>()));
                snapshot["tracePerformance"]=json!(self.perf.snapshot());
                {let charts=self.live.trace_ui.charts.borrow();snapshot["charts"]=json!({"layout":charts.layout,"signals":charts.signals.values().map(|s|json!({"id":s.id,"key":s.key,"label":s.label,"clock":s.clock,"window":charts.window(s),"held":charts.is_held(&s.clock),"segments":s.segments.len(),"points":s.ring.borrow().len(),"readout":s.readout(&charts.styles.get(&s.id).cloned().unwrap_or_default(), charts.cursor.as_ref().filter(|(clock,_)|clock==&s.clock).map(|(_,time)|*time)),"style":charts.styles.get(&s.id).cloned().unwrap_or_default()})).collect::<Vec<_>>(),"message":charts.message,"span":charts.span,"ends":charts.ends,"retainedNs":charts.retained_durations(),"cursor":charts.cursor,"frozen":charts.holding_history()});}

                snapshot["symbolPreferences"]=json!(self.symbol_preferences);
                snapshot["rtos"]=json!(self.live.setup.as_ref().map(|s| s.session.cores.iter()
                    .map(|c| (c.role.0.clone(), self.rtos_snapshot(&c.role))).collect::<std::collections::BTreeMap<_, _>>()));
                return Ok(snapshot);
            }
            // Explicitly isolated from live runtime/session state. Used by UI acceptance
            // tests to exercise source routing without claiming a hardware connection.
            "source-preview" => {
                use bkpt_debug_model::{
                    CoreState, DebugSession, InspectionCapabilities, RunState, SourceLocation,
                };
                if self.live.snapshot.connection.is_some() {
                    return Err("Source preview requires a disconnected session".into());
                }
                let setup = self
                    .live
                    .setup
                    .as_ref()
                    .ok_or("Configure logical cores first")?;
                let mut model = self
                    .code_sources
                    .preview
                    .take()
                    .unwrap_or(DebugSession::new(setup.session.clone())?);
                let rows = v["cores"]
                    .as_array()
                    .ok_or("Expected source preview cores")?;
                let mut locations = std::collections::BTreeMap::new();
                let cores: Vec<_> = setup
                    .session
                    .cores
                    .iter()
                    .map(|core| {
                        let row = rows
                            .iter()
                            .find(|r| r["role"].as_str() == Some(&core.role.0));
                        if let Some(row) = row.filter(|row| row["path"].as_str().is_some()) {
                            locations.insert(
                                core.role.clone(),
                                SourceLocation {
                                    path: row["path"].as_str().unwrap().into(),
                                    line: row["line"].as_u64().unwrap_or(1) as u32,
                                },
                            );
                        }
                        CoreState {
                            role: core.role.clone(),
                            endpoint: core.role.0.clone(),
                            state: if row.is_some_and(|r| r["running"] == true) {
                                RunState::Running
                            } else {
                                RunState::Halted
                            },
                            stop_id: row.and_then(|r| r["stop"].as_u64()).unwrap_or(1),
                            state_revision: row.and_then(|r| r["revision"].as_u64()).unwrap_or(1),
                            source_revision: 1,
                            artifacts: core
                                .images
                                .iter()
                                .map(|image| (image.id.clone(), format!("preview:{}", image.id.0)))
                                .collect(),
                            capabilities: InspectionCapabilities::default(),
                        }
                    })
                    .collect();
                if let Some(connection) = model.connection() {
                    model.observe_many(
                        connection.incarnation(),
                        connection.sequence() + 1,
                        cores,
                    )?;
                } else {
                    model.connect("source-preview".into(), 1, cores)?;
                }
                self.code_sources
                    .state
                    .observe(model.connection(), &locations);
                self.code_sources.preview = Some(model);
                self.code_sources.preview_breakpoints.clear();
                for row in rows {
                    let role: bkpt_debug_model::config::CoreRole = row["role"].as_str().unwrap_or("").into();
                    let points = row["breakpoints"].as_array().into_iter().flatten().map(|point| bkpt_debug_model::Breakpoint { locations: Vec::new(),
                        kind: point["kind"].as_str().map(Into::into),
                        number: point["number"].as_str().unwrap_or("1").into(), address: None, location: String::new(),
                        verified: point["verified"].as_bool().unwrap_or(true), enabled: point["enabled"].as_bool().unwrap_or(true),
                        pending: point["pending"].as_bool().unwrap_or(false), condition: point["condition"].as_str().map(Into::into),
                        image_id: point["image"].as_str().map(Into::into), message: None,
                        source: Some(SourceLocation { path: row["path"].as_str().unwrap_or("").into(), line: point["line"].as_u64().unwrap_or(1) as u32 }),
                    }).collect();
                    self.code_sources.preview_breakpoints.insert(role, bkpt_debug_runtime::SourceBreakpoints { points, ..Default::default() });
                }
                self.inputs(window, cx);
            }
            "source-image" => {
                let role = text("role").into();
                if let Some(cursor) = self.code_sources.state.cores.get(&role).and_then(|c| c.cursor.as_ref()) {
                    self.code_sources.images.insert((role, self.source_path(&cursor.source.path)), text("image").into());
                }
                self.code_sources.marker_messages.remove(&text("role").into());
            }
            "source-scale" => {
                va_gpui_kit::theme::set_ui_scale(v["scale"].as_f64().unwrap_or(1.) as f32);
                let palette = va_gpui_kit::theme::current_palette(cx);
                crate::component_theme::apply(&palette, Some(window), cx);
            }
            "source-gutter" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let input = self.displayed_source_input(&role, cx).ok_or("Source is not loaded")?;
                let row = v["line"].as_u64().filter(|line| *line > 0 && *line <= u32::MAX as u64).ok_or("Invalid source line")? - 1;
                let selector = format!("bkpt-gutter-{}-{row}", input.read(cx).editor.entity_id().as_u64());
                let bounds = window.debug_element_bounds(&selector).ok_or("Source row is not visible")?;
                return Ok(json!({"selector":selector,"x":f32::from(bounds.origin.x),"y":f32::from(bounds.origin.y),"width":f32::from(bounds.size.width),"height":f32::from(bounds.size.height)}));
            }
            "source-scroll" | "source-key" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let input = self.displayed_source_input(&role, cx).ok_or("Source is not loaded")?.clone();
                input.update(cx, |input, cx| {
                    input.select_row(v["line"].as_u64().unwrap_or(1).saturating_sub(1) as u32, window, cx);
                    if text("action") == "source-key" {
                        input.editor.update(cx, |editor, cx| editor.toggle_breakpoint(&editor::actions::ToggleBreakpoint, window, cx));
                    }
                });
            }
            "stack-select" | "stack-toggle" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let level = v["frame"].as_u64().unwrap_or(0) as u32;
                let frame = self.live.snapshot.panels.values().find_map(|state| {
                    if state.selection().core_role != role { return None; }
                    match state.status() {
                        bkpt_debug_model::PanelStatus::Ready { data: bkpt_debug_model::InspectionData::Stack(frames), .. } => frames.iter().find(|f| f.level == level).cloned(),
                        _ => None,
                    }
                }).ok_or("Read the call stack first")?;
                let parent = self.presentations.views.get(&PanelKind::CallStack)
                    .and_then(|view| view.slots.iter().find(|(r, _)| r == &role)).map(|(_, panel)| panel.id)
                    .ok_or("Open Call Stack for this core first")?;
                if text("action") == "stack-toggle" {
                    self.toggle_stack_card(parent, role, frame, cx);
                } else {
                    if let Some(open) = self.live.open_stack_frames.get_mut(&parent) { open.frames.insert(frame.level); }
                    self.select_stack_frame(role, frame, cx);
                }
            }
            "stack-variable" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let frame = v["frame"].as_u64().map(|n| n as u32)
                    .unwrap_or_else(|| self.selected_stack_frame(&role).map_or(0, |f| f.frame));
                let ((parent, _), inspector) = self.live.stack_inspectors.iter()
                    .find(|(_, i)| i.context.selection.core_role == role && i.context.selection.frame == frame)
                    .ok_or("Read the call stack first")?;
                self.request_variable_page(*parent, inspector.panel,
                    bkpt_debug_model::VariableNodeId(v["node"].as_u64().ok_or("Expected variable node")?),
                    v["more"].as_bool().unwrap_or(false), cx);
            }
            "rtos" => return self.automate_rtos(&v, cx),
            "stack-expressions" => {
                let parent = self.presentations.views.get(&PanelKind::CallStack)
                    .and_then(|view| view.slots.iter().find(|(role, _)| role.0 == text("role")))
                    .map(|(_, panel)| panel.id).ok_or("Open Call Stack for this core first")?;
                self.change_stack_preference(parent, v["add"].as_str(), v["remove"].as_str(), cx)?;
                return Ok(serde_json::to_value(self.stack_preference(parent)).unwrap());
            }
            "source-browse" => self.browse_source(&text("role").into(), text("path").into(), cx),
            "source-select" => self.navigate_source(
                text("role").into(),
                bkpt_debug_model::SourceLocation {
                    path: text("path").into(),
                    line: v["line"].as_u64().unwrap_or(1) as u32,
                },
                v["frame"].as_u64().unwrap_or(0) as u32,
                cx,
            ),
            "source-run-to" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let input = self.displayed_source_input(&role, cx).ok_or("Source is not loaded")?.clone();
                let word = text("symbol").to_owned();
                input.update(cx, |input, cx| cx.emit(crate::native_source::SourceEvent::ContextAction {
                    id: "set-run-to".into(), word, row: 0, revision: input.buffer_revision(cx),
                }));
            }
            "run-to-saved" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let destination = self.live.setup.as_ref().and_then(|s| s.session.core(&role)).and_then(|c| c.run_to.as_ref()).ok_or("Run to is unset")?;
                self.run_core(role, RunAction::RunTo { image: destination.image_id.0.clone(), symbol: destination.symbol.clone() }, cx);
            }
            "source-undo" | "source-redo" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let input = self
                    .displayed_source_input(&role, cx)
                    .ok_or("Source is not loaded")?
                    .clone();
                input.update(cx, |input, cx| input.focus(window, cx));
                if text("action") == "source-undo" {
                    window.dispatch_action(Box::new(editor::actions::Undo), cx);
                } else {
                    window.dispatch_action(Box::new(editor::actions::Redo), cx);
                }
            }
            "source-edit" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let input = self
                    .displayed_source_input(&role, cx)
                    .ok_or("Source is not loaded")?
                    .clone();
                input.update(cx, |input, cx| {
                    input.select_row(v["line"].as_u64().unwrap_or(0) as u32, window, cx);
                    input.editor.update(cx, |editor, cx| editor.insert(text("text"), window, cx));
                });
            }
            "source-text" => {
                let role = bkpt_debug_model::config::CoreRole(text("role").into());
                let input = self
                    .displayed_source_input(&role, cx)
                    .ok_or("Source is not loaded")?;
                return Ok(json!({"text": input.read(cx).value(cx)}));
            }
            "layout" => {
                return serde_json::to_value(self.saved_layout()).map_err(|e| e.to_string())
            }
            "dock-view" | "tab-activate" => {
                let kind = self.view_named(text("view")).ok_or("Unknown view")?;
                if text("action") == "dock-view" {
                    let target = self.view_named(text("target")).ok_or("Unknown target view")?;
                    self.dock_view(kind, target, cx)?;
                } else {
                    self.show_view(kind, cx)?;
                }
            }
            "restore-layout" => {
                self.restore_layout(
                    serde_json::from_value(v["layout"].clone()).map_err(|e| e.to_string())?,
                )?;
                cx.notify();
            }
            "resize" => {
                let path = serde_json::from_value(v["path"].clone()).map_err(|e| e.to_string())?;
                self.layout.set_ratio(
                    &path,
                    v["index"].as_u64().ok_or("Missing boundary index")? as usize,
                    v["ratio"].as_f64().ok_or("Missing ratio")? as f32,
                );
                cx.notify();
            }
            "code-mode" => self.set_code_mode(
                match text("mode") {
                    "source" => crate::CodeMode::Source,
                    "mixed" => crate::CodeMode::Mixed,
                    "disassembly" => crate::CodeMode::Disassembly,
                    _ => return Err("Unknown code mode".into()),
                },
                cx,
            ),
            "readiness" => return Ok(self.readiness_json()),
            "recorder" => {
                if let Some(enabled) = v["enabled"].as_bool() {
                    self.set_recorder_enabled(enabled, cx);
                }
                return Ok(serde_json::json!({"enabled": self.recorder_enabled(), "saving": self.live.saving}));
            }
            "probe" => self.select_probe(text("kind"), text("serial"), cx)?,
            "architecture" => self.select_architecture(text("arch"), text("probe"), cx)?,
            "session-core" => self.select_session_core(v["role"].as_str().map(Into::into), cx)?,
            "elf" => self.set_image_path(
                text("role").into(),
                text("image").into(),
                text("path").into(),
                cx,
            )?,
            "read" => {
                let kind = PanelKind::ALL
                    .into_iter()
                    .find(|k| k.matches_title(text("view")))
                    .ok_or("Unknown view")?;
                if !self.layout.is_open(kind.primary()) {
                    return Err("Open that view first".into());
                }
                self.inputs(window, cx);
                if !text("role").is_empty() {
                    self.select_view_core(kind, text("role").into(), cx);
                }
                let view = self
                    .presentations
                    .views
                    .get(&kind)
                    .ok_or("Not an inspection view")?;
                let panel = view
                    .slots
                    .iter()
                    .find(|(role, panel)| {
                        if let Some(id) = v["panel"].as_u64() {
                            panel.id.0 == id
                        } else if !text("role").is_empty() {
                            role.0 == text("role")
                        } else {
                            Some(role) == view.selected.as_ref()
                        }
                    })
                    .map(|(_, p)| *p)
                    .ok_or("Unknown core inspection lane")?;
                if !view.visible().contains(&panel) {
                    return Err("That inspection lane is hidden".into());
                }
                let input = self
                    .live
                    .inputs
                    .get_mut(&panel.id)
                    .ok_or("Not an inspection view")?;
                if v.get("frame").is_some() { self.code_sources.pinned_frames.insert(panel.id); }
                input.selection.frame = u32::try_from(v["frame"].as_u64().unwrap_or(input.selection.frame as u64))
                    .ok()
                    .filter(|frame| *frame <= 127)
                    .ok_or("Frame must be between 0 and 127")?;
                if v.get("image").is_some() {
                    input.selection.image_id = v["image"].as_str().map(Into::into);
                    if input.selection.image_id.is_some() { self.code_sources.pinned_images.insert(panel.id); }
                    else { self.code_sources.pinned_images.remove(&panel.id); }
                }
                if let Some(allowed) = v["allowSideEffects"].as_bool() {
                    input.allow_side_effects = allowed;
                }
                input.text.update(cx, |input, cx| {
                    input.set_value(text("text").to_owned(), window, cx)
                });
                self.refresh(panel, cx);
            }
            "view" => {
                let kind = self.view_named(text("view")).ok_or("Unknown view")?;
                let mode = match text("mode") {
                    "" => CorePresentation::Selected,
                    name => CorePresentation::from_name(name).ok_or("Unknown core presentation")?,
                };
                self.open_view(kind, Some(mode), window, cx);
                if !text("role").is_empty() {
                    self.select_view_core(kind, text("role").into(), cx);
                }
            }
            "close-view" => {
                let kind = self.view_named(text("view")).ok_or("Unknown view")?;
                self.close_panel(kind.primary(), cx);
            }
            "group" => {
                let action = match text("command") {
                    "continue" => GroupAction::Continue,
                    "pause" => GroupAction::Pause,
                    _ => return Err("Unknown group command".into()),
                };
                self.run_group(action, cx);
            }
            "run" => {
                let action = match text("command") {
                    "continue" => RunAction::Continue,
                    "pause" => RunAction::Pause,
                    "over" => RunAction::StepOver,
                    "into" => RunAction::StepInto,
                    "out" => RunAction::StepOut,
                    "instruction" => RunAction::StepInstruction,
                    "to" => RunAction::RunTo {
                        image: text("image").into(),
                        symbol: text("symbol").into(),
                    },
                    _ => return Err("Unknown execution command".into()),
                };
                self.run_core(text("role").into(), action, cx);
            }
            "breakpoint" => self.command(
                Command::AddBreakpoint {
                    role: text("role").into(),
                    image: v["image"].as_str().map(Into::into),
                    location: text("location").into(),
                },
                cx,
            ),
            "remove-breakpoint" => self.command(
                Command::RemoveBreakpoint {
                    role: text("role").into(),
                    number: text("number").into(),
                },
                cx,
            ),
            action => self.target_action(action, cx)?,
        }
        Ok(json!({"queued": true}))
    }
}
