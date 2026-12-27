// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use gpui::{Bounds, WindowBounds, WindowOptions, point, size};
use serde_json::{Value, json};
use std::{io::Read, path::Path, sync::Arc, time::Duration};
use workspace::{AppState, MultiWorkspace};

mod agent_chat;

#[derive(Default)]
pub(super) struct Motion {
    generation: u64,
    completed: u64,
    steps: u64,
    task: Option<Task<()>>,
}

/// How the automation window opens.
#[derive(Debug, PartialEq)]
struct WindowPlacement {
    focus: bool,
    maximized: bool,
    /// Maximizing was asked for a background window and not done.
    maximize_ignored: bool,
}

/// A demonstration run wants the window as its user keeps it; measurements
/// need the fixed size. A background window is never maximized: on Windows
/// maximizing activates it, and GPUI has no maximize that does not.
fn window_placement(visible: bool, background: bool, maximize: bool) -> WindowPlacement {
    let wanted = visible && maximize;
    WindowPlacement {
        focus: visible && !background,
        maximized: wanted && !background,
        maximize_ignored: wanted && background,
    }
}

/// Creates the ordinary workspace and workbench. Hidden by default; visible
/// desktop measurements require explicit BKPT_AUTOMATION_VISIBLE=1 opt-in.
pub fn start_automation_if_requested(app_state: Arc<AppState>, cx: &mut App) -> bool {
    let Some(directory) = std::env::var_os("BKPT_ZED_AUTOMATION_DIR").map(PathBuf::from) else {
        return false;
    };
    let project_root = std::env::var_os("BKPT_ZED_PROJECT").map(PathBuf::from);
    if !directory.is_absolute()
        || !directory.is_dir()
        || project_root
            .as_ref()
            .is_none_or(|p| !p.is_absolute() || !p.is_dir())
    {
        log::error!(
            "Automation requires existing absolute BKPT_ZED_AUTOMATION_DIR and BKPT_ZED_PROJECT directories"
        );
        cx.quit();
        return true;
    }
    let project = project::Project::local(
        app_state.client.clone(),
        app_state.node_runtime.clone(),
        app_state.user_store.clone(),
        app_state.languages.clone(),
        app_state.fs.clone(),
        None,
        Default::default(),
        cx,
    );
    let visible = std::env::var("BKPT_AUTOMATION_VISIBLE").as_deref() == Ok("1");
    let restored = Bounds::new(point(px(0.), px(0.)), size(px(1800.), px(1100.)));
    let placement = window_placement(
        visible,
        std::env::var_os("BKPT_AUTOMATION_BACKGROUND").is_some(),
        std::env::var("BKPT_AUTOMATION_MAXIMIZED").as_deref() == Ok("1"),
    );
    if placement.maximize_ignored {
        log::warn!(
            "BKPT_AUTOMATION_MAXIMIZED is ignored with BKPT_AUTOMATION_BACKGROUND: maximizing activates the window, and GPUI offers no maximize that leaves it in the background."
        );
    }
    let maximized = placement.maximized;
    let options = WindowOptions {
        show: visible,
        focus: placement.focus,
        window_bounds: Some(if maximized {
            WindowBounds::Maximized(restored)
        } else {
            WindowBounds::Windowed(restored)
        }),
        ..(app_state.build_window_options)(None, cx)
    };
    let opened = cx.open_window(options, |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(None, project.clone(), app_state, window, cx));
        cx.new(|cx| MultiWorkspace::new(workspace, window, cx))
    });
    if let Err(error) = opened {
        log::error!("Cannot create automation workspace: {error:#}");
        cx.quit();
        return true;
    }
    if let Some(root) = project_root {
        Workspace::project_path_for_path(project, &root, true, cx).detach_and_log_err(cx);
    }
    true
}

impl BkptHost {
    pub(super) fn watch_automation(
        &mut self,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible = std::env::var("BKPT_AUTOMATION_VISIBLE").as_deref() == Ok("1");
        cx.spawn_in(window, async move |this, cx| {
            let mut previous = String::new();
            // The conversations the controller ran bench actions for. Their
            // watches end with `end`, when the controller goes quiet, or
            // when this loop ends.
            let mut bench_agents = std::collections::HashSet::<String>::new();
            let mut last_request = std::time::Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let path = directory.join("automation.txt");
                let request = cx
                    .background_spawn(async move {
                        let mut bytes = String::new();
                        match std::fs::File::open(path) {
                            Ok(file) => {
                                file.take(64 * 1024 + 1).read_to_string(&mut bytes)?;
                                anyhow::ensure!(bytes.len() <= 64 * 1024, "Command exceeds 64 KiB");
                                Ok(Some(bytes))
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                            Err(error) => Err(error.into()),
                        }
                    })
                    .await;
                let request = match request {
                    Ok(Some(request)) if request != previous => request,
                    Ok(_) => {
                        if !bench_agents.is_empty() && last_request.elapsed() > BENCH_CONTROLLER_QUIET {
                            end_bench_agents(&this, &mut bench_agents, cx);
                        }
                        continue;
                    }
                    Err(error) => {
                        log::error!("Automation read failed: {error:#}");
                        continue;
                    }
                };
                previous = request.clone();
                last_request = std::time::Instant::now();
                let parsed = serde_json::from_str::<Value>(&request);
                let id = parsed
                    .as_ref()
                    .ok()
                    .map(|v| v["id"].clone())
                    .unwrap_or(Value::Null);
                let quit = parsed.as_ref().is_ok_and(|v| v["action"] == "quit");
                let screenshot = parsed.as_ref().is_ok_and(|v| v["action"] == "screenshot");
                let result = match parsed {
                    Ok(request)
                        if request["action"] == "system-graph-query"
                            && request["operation"] == "view" =>
                    {
                        let project = this.read_with(cx, |host, _| host.project.entity_id());
                        project
                            .and_then(|project| {
                                cx.update(|_, cx| super::system_view_report(project, cx))
                            })
                            .map_err(|e| e.to_string())
                            .and_then(|report| report.map_err(|e| format!("{e:#}")))
                    }
                    Ok(request)
                        if request["action"] == "system-graph-query"
                            && request["operation"] == "detail_context" =>
                    {
                        let project = this.read_with(cx, |host, _| host.project.entity_id());
                        project
                            .and_then(|project| {
                                cx.update(|_, cx| super::system_context_report(project, cx))
                            })
                            .map_err(|e| e.to_string())
                            .and_then(|report| report.map_err(|e| format!("{e:#}")))
                    }
                    Ok(request) if request["action"] == "system-graph-query" => {
                        let project = this.read_with(cx, |host, _| host.project.entity_id());
                        let started = project.and_then(|project| {
                            cx.update(|_, cx| {
                                super::agent_system_query(
                                    project,
                                    "",
                                    request["operation"].as_str().unwrap_or("overview"),
                                    request["instance"].as_str(),
                                    request["contact"].as_str(),
                                    request["offset"].as_u64().unwrap_or(0) as usize,
                                    request["limit"].as_u64().unwrap_or(16) as usize,
                                    super::SystemQueryOptions {
                                        name: request["name"].as_str().map(str::to_owned),
                                        meaning: request["meaning"].as_str().map(str::to_owned),
                                        cursor: request["cursor"].as_str().map(str::to_owned),
                                        exploratory: request["exploratory"]
                                            .as_bool()
                                            .unwrap_or(false),
                                        peer: request["peer"].as_str().map(str::to_owned),
                                        section: request["section"].as_str().map(str::to_owned),
                                        function: request["function"].as_str().map(str::to_owned),
                                        planned: request["planned"].as_bool().unwrap_or(false),
                                    },
                                    cx,
                                )
                            })
                        });
                        match started {
                            Ok(Ok(task)) => task.await.map_err(|e| format!("{e:#}")),
                            Ok(Err(e)) => Err(format!("{e:#}")),
                            Err(e) => Err(e.to_string()),
                        }
                    }
                    Ok(request) if request["action"] == "system-graph-edit" && request["op"] == "draft_put" => {
                        let started = this.update(cx, |host, cx| {
                            let graph = host.owners.system_graph.get().ok_or("Open System Graph first")?;
                            Ok::<_, String>(graph.update(cx, |graph, cx| graph.automate_draft_put(&request, cx)))
                        });
                        match started.map_err(|error| error.to_string()).and_then(|started| started) {
                            Ok(put) => Ok(put.await),
                            Err(error) => Err(error),
                        }
                    }
                    Ok(request) if request["action"] == "bench-agent" => {
                        let conversation = request["conversation"].as_str().unwrap_or_default().to_owned();
                        if request["bench"] == "end" {
                            bench_agents.remove(&conversation);
                        } else {
                            bench_agents.insert(conversation);
                        }
                        let started = this
                            .update(cx, |host, cx| host.bench_agent(&request, cx))
                            .map_err(|error| error.to_string())
                            .and_then(|started| started);
                        match started {
                            Ok(BenchAgent::Answered(value)) => Ok(value),
                            Ok(BenchAgent::Running(task)) => task
                                .await
                                .map(|text| serde_json::from_str(&text).unwrap_or(json!(text))),
                            Err(error) => Err(error),
                        }
                    }
                    Ok(request) if request["action"] == "setup-agent-operation" => {
                        let operation = match request["operation"].as_str() {
                            Some("configure") => Ok(Some(false)), Some("build" | "prepare") => Ok(Some(true)),
                            Some("status") => Ok(None), _ => Err("Unknown setup operation".to_owned()),
                        };
                        let started = operation.and_then(|operation| this.update_in(cx, |host, window, cx| {
                            let directories = serde_json::from_value(request["directories"].clone())?;
                            host.builds.update(cx, |view, cx| view.agent_operation(
                                std::path::Path::new(request["root"].as_str().unwrap_or("")),
                                request["configuration"].as_str().unwrap_or(""), &directories, operation, window, cx))
                        }).map_err(|error| error.to_string()).and_then(|result| result.map_err(|error| format!("{error:#}"))));
                        match started {
                            Ok((task, _)) => task.await.map_err(|error| format!("{error:#}"))
                                .and_then(|report| serde_json::from_str(&report).map_err(|error| error.to_string())),
                            Err(error) => Err(error),
                        }
                    }
                    Ok(request) if agent_chat::handles(request["action"].as_str().unwrap_or_default()) => {
                        match this.read_with(cx, |host, _| host.workspace.clone()) {
                            Ok(workspace) => agent_chat::automate(workspace, request, cx).await,
                            Err(error) => Err(error.to_string()),
                        }
                    }
                    Ok(request) => this
                        .update_in(cx, |this, window, cx| this.automate(request, window, cx))
                        .map_err(|e| e.to_string())
                        .and_then(|r| r),
                    Err(error) => Err(error.to_string()),
                };
                // Visible measurements use the platform's real frame scheduling.
                // Polling diagnostics must not inject forced offscreen redraws.
                if !visible || screenshot {
                    let draw = cx.update(|window, cx| {
                        window.draw(cx).clear(cx);
                    });
                    if let Err(error) = draw {
                        log::error!("Automation render failed: {error}");
                        break;
                    }
                }
                let result = if screenshot {
                    match cx.update(|window, _| window.render_to_image()) {
                        Ok(Ok(image)) => {
                            let path = directory.join("render.png");
                            let saved_path = path.clone();
                            cx.background_spawn(async move {
                                image
                                    .save(&path)
                                    .map(|_| json!({"path":saved_path}))
                                    .map_err(|e| e.to_string())
                            })
                            .await
                        }
                        Ok(Err(error)) | Err(error) => Err(error.to_string()),
                    }
                } else {
                    result
                };
                let reply = match result {
                    Ok(result) => json!({"id":id,"ok":true,"result":result}),
                    Err(error) => json!({"id":id,"ok":false,"error":error}),
                };
                let path = directory.join("automation.out");
                cx.background_spawn(async move { std::fs::write(path, reply.to_string()) })
                    .await
                    .log_err();
                if quit {
                    end_bench_agents(&this, &mut bench_agents, cx);
                    cx.update(|_, cx| cx.quit()).log_err();
                    break;
                }
                if !this.is_upgradable() {
                    break;
                }
            }
            end_bench_agents(&this, &mut bench_agents, cx);
        })
        .detach();
    }

    /// One `bench-agent` request, the bkpt_bench tool's entry for a run with
    /// no model: the conversation id the controller names stands in for the
    /// agent. A reading is answered when the provider answers, outside this
    /// update.
    fn bench_agent(&mut self, request: &Value, cx: &mut Context<Self>) -> Result<BenchAgent, String> {
        let owners = self.owners.clone();
        let text = |key: &str| request[key].as_str().unwrap_or_default().to_owned();
        let conversation = text("conversation");
        let reading = || (text("instrument"), text("channel"), text("quantity"));
        let action = match request["bench"].as_str().unwrap_or_default() {
            "status" => return super::bench_status_of(&owners, &conversation, 0, 8, cx).map(BenchAgent::Answered),
            "end" => {
                super::bench_conversation_ended_of(&owners, &conversation, cx);
                return Ok(BenchAgent::Answered(json!({"ended": conversation})));
            }
            "discover" => super::AgentBenchAction::Discover,
            "measure" => {
                let (instrument, channel, quantity) = reading();
                super::AgentBenchAction::Measure { instrument, channel, quantity }
            }
            "watch_start" => {
                let (instrument, channel, quantity) = reading();
                let chart = request["chart"].as_str().map(super::chart_type).transpose()?;
                super::AgentBenchAction::WatchStart { instrument, channel, quantity, chart }
            }
            "chart" => {
                let (instrument, channel, quantity) = reading();
                let chart = request["chart"].as_str().map(super::chart_type).transpose()?;
                let window_seconds = request["window_seconds"].as_u64().map(super::trace_window).transpose()?;
                super::AgentBenchAction::Chart { instrument, channel, quantity, chart, window_seconds }
            }
            "watch_stop" => {
                let (instrument, channel, quantity) = reading();
                super::AgentBenchAction::WatchStop { instrument, channel, quantity }
            }
            "release" => super::AgentBenchAction::Release { instrument: text("instrument") },
            "test_point_add" => {
                let place = match request["label"].as_str() {
                    Some(label) => super::StatedPlace::Label(label.to_owned()),
                    None => super::StatedPlace::Graph { instance: text("instance"), contact: text("contact") },
                };
                super::AgentBenchAction::TestPointAdd {
                    place,
                    statement: text("engineer_statement"),
                    consent: Default::default(),
                }
            }
            "assign" => super::AgentBenchAction::Assign {
                instrument: text("instrument"),
                channel: text("channel"),
                test_point: text("test_point"),
                reference: request["reference"].as_str().map(str::to_owned),
                statement: text("engineer_statement"),
                consent: Default::default(),
            },
            _ => return Err("Unknown bench action".into()),
        };
        // The same check of the engineer's words and the place as the tool;
        // the shared recording boundary refuses what the tool refuses.
        let question = super::bench_question_of(&owners, &action, cx)?;
        // `question: true` answers with what the tool would ask the engineer.
        if request["question"].as_bool() == Some(true) {
            return Ok(BenchAgent::Answered(json!({"question": question.map(|question| question.text)})));
        }
        // A script is no engineer: what it records is saved, never confirmed.
        let action = match (action, question) {
            (super::AgentBenchAction::TestPointAdd { place, statement, .. }, Some(question)) => {
                super::AgentBenchAction::TestPointAdd {
                    place,
                    statement,
                    consent: super::RecordingConsent { shown: question.shown, engineer_answered: false },
                }
            }
            (super::AgentBenchAction::Assign { instrument, channel, test_point, reference, statement, .. }, Some(question)) => {
                super::AgentBenchAction::Assign {
                    instrument,
                    channel,
                    test_point,
                    reference,
                    statement,
                    consent: super::RecordingConsent { shown: question.shown, engineer_answered: false },
                }
            }
            (action, _) => action,
        };
        super::bench_action_of(&owners, &conversation, action, Default::default(), cx).map(BenchAgent::Running)
    }
    fn automate(
        &mut self,
        request: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match request["action"].as_str().unwrap_or("") {
            "test-system-dialog" => {
                let graph = self.owners.system_graph.get().ok_or("Open System Graph first")?;
                graph.update(cx, |graph, _| graph.queue_file_dialog(&request))
                    .map_err(|error| error.to_string())?;
                Ok(json!({"queued": true}))
            }
            "system-graph-edit" => {
                let graph = self.owners.system_graph.get().ok_or("Open System Graph first")?;
                graph.update(cx, |graph, cx| graph.automate_edit(&request, window, cx))
            }
            "graph-chat" => {
                let page = self.owners.system_graph_page(cx).ok_or("Open System Graph first")?;
                page.update(cx, |page, cx| page.automate(&request, window, cx))
            }
            "project-file-row" => {
                let path = Path::new(request["path"].as_str().ok_or("Missing source path")?);
                if !path.is_absolute() {
                    return Err("Provide an absolute source path".into());
                }
                let project = self.project.read(cx);
                let project_path = project.find_project_path(path, cx).ok_or("File is outside the visible workspace folders")?;
                let entry = project.entry_for_path(&project_path, cx).filter(|entry| entry.is_file()).ok_or("No such file in the Explorer")?.id;
                self.project.update(cx, |_, cx| cx.emit(project::Event::RevealInProjectPanel(entry)));
                Ok(json!({"selector":format!("project-panel-file-{}", entry.to_proto())}))
            }
            "workspace-folders" => {
                if let Some(path) = request["remove"].as_str() {
                    let tree = self.project.read(cx).visible_worktrees(cx).find(|tree| build_view::normalized_path(tree.read(cx).abs_path().as_ref()) == build_view::normalized_path(Path::new(path))).ok_or("Workspace folder not found")?;
                    let id = tree.read(cx).id();
                    self.project.update(cx, |project, cx| project.remove_worktree(id, cx));
                }
                if let Some(path) = request["add"].as_str() {
                    self.project.update(cx, |project, cx| project.find_or_create_worktree(Path::new(path), true, cx)).detach_and_log_err(cx);
                }
                Ok(json!({"roots":self.project.read(cx).visible_worktrees(cx).map(|tree|tree.read(cx).abs_path().to_path_buf()).collect::<Vec<_>>()}))
            }
            "ui-drag" => {
                let position = |key: &str| -> Result<Point<Pixels>, String> {
                    let bounds = window.debug_element_bounds(request[key].as_str().ok_or("Drag selector required")?)
                        .ok_or("Drag control is not rendered")?;
                    let fraction = |axis: &str| request[format!("{key}{axis}")].as_f64().unwrap_or(0.5).clamp(0., 1.) as f32;
                    Ok(bounds.origin + point(bounds.size.width * fraction("X"), bounds.size.height * fraction("Y")))
                };
                let start = position("from")?;
                let end = position("to")?;
                let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
                if !viewport.contains(&start) || !viewport.contains(&end) { return Err("Drag controls are outside the viewport".into()); }
                window.defer(cx, move |window, cx| {
                    window.simulate_mouse_move(start, cx);
                    window.simulate_input(PlatformInput::MouseDown(MouseDownEvent { position:start, button:MouseButton::Left, click_count:1, ..Default::default() }), cx);
                    window.simulate_input(PlatformInput::MouseMove(gpui::MouseMoveEvent { position:point(start.x + px(12.), start.y), pressed_button:Some(MouseButton::Left), ..Default::default() }), cx);
                    window.defer(cx, move |window, cx| {
                        // A drag can mount new drop targets. Paint their hitboxes before moving onto them.
                        window.draw(cx).clear(cx);
                        window.simulate_input(PlatformInput::MouseMove(gpui::MouseMoveEvent { position:end, pressed_button:Some(MouseButton::Left), ..Default::default() }), cx);
                        window.defer(cx, move |window,cx| window.simulate_input(PlatformInput::MouseUp(MouseUpEvent { position:end, button:MouseButton::Left, click_count:1, ..Default::default() }), cx));
                    });
                });
                Ok(json!({"queued":true}))
            }
            "project-includes" => {
                let actions = project_panel::build_membership::include_actions(self.project.entity_id(), cx);
                let names: Vec<_> = actions.iter().map(|(label, _)| label.clone()).collect();
                if let Some(label) = request["target"].as_str() {
                    let action = actions.iter().find(|(name, _)| name == label).ok_or("Unknown include target")?.1.clone();
                    action(PathBuf::from(request["path"].as_str().ok_or("path required")?), window, cx);
                }
                Ok(json!({"targets":names}))
            }
            "project-resources" => {
                if request["operation"] == "show" {
                    let workspace = self.workspace.upgrade().ok_or("Workspace closed")?;
                    workspace.update(cx, |workspace,cx| { workspace.toggle_panel_focus::<project_panel::ProjectPanel>(window,cx); });
                    return Ok(json!({"shown":true}));
                }
                let path = self.project_root.as_ref().ok_or("Project root unavailable")?.join(request["path"].as_str().ok_or("path required")?);
                let (label,entry,edit) = project_panel::build_membership::action(self.project.entity_id(),&path,cx).ok_or("No current membership for this path")?;
                let targets = project_panel::build_membership::targets(self.project.entity_id(), &path, cx);
                if let Some(include) = request["include"].as_bool() {
                    if let Some(target) = request["target"].as_str() {
                        let (_, path, edit) = targets.iter().find(|(label, _, _)| label == target).ok_or("Unknown core build")?;
                        edit(path.clone(), include, window, cx);
                    } else {
                        edit.ok_or("Membership is controlled by the imported recipe")?(entry.relative.clone(),include,window,cx);
                    }
                }
                Ok(json!({"target":label,"otherTargets":targets.iter().map(|(label,_,_)|label).collect::<Vec<_>>(),"membership":format!("{:?}",entry.status),"description":entry.description}))
            }
            "build-terminal" => {
                let terminal = self.builds.read(cx).build_terminal.clone().ok_or("No build terminal")?;
                let workspace = self.workspace.upgrade().ok_or("Workspace closed")?;
                let panel = workspace.read(cx).panel::<terminal_view::terminal_panel::TerminalPanel>(cx).ok_or("Terminal panel unavailable")?;
                let count = panel.read(cx).panes().iter().flat_map(|pane| pane.read(cx).items_of_type::<terminal_view::TerminalView>()).filter(|view| view.read(cx).terminal() == &terminal).count();
                Ok(json!({"tabs":count,"pty":terminal.read(cx).is_pty(),"text":terminal.read(cx).last_n_non_empty_lines(200)}))
            }
            "build-status" => self.builds.update(cx, |build, cx| build.automate(&json!({"operation":"status"}), window, cx))
                .map_err(|error| format!("{error:#}")),
            "native-build" => {
                self.debugger.update(cx, |view, cx| view.show_build_workflow(cx));
                self.builds.update(cx, |builds, cx| builds.automate(&request, window, cx)).map_err(|error| format!("{error:#}"))
            }
            "code-impact" => {
                super::code_impact::automate(&self.debugger, request, window, cx)
            }
            "automation-status" => {
                #[cfg(debug_assertions)]
                let performance_enabled = self.performance.read(cx).enabled;
                #[cfg(not(debug_assertions))]
                let performance_enabled = false;
                Ok(json!({
                "visibleOptIn": std::env::var("BKPT_AUTOMATION_VISIBLE").as_deref() == Ok("1"),
                "visible": window.is_visible(), "active": window.is_window_active(),
                "maximized": window.is_maximized(), "scale":window.scale_factor(),
                "width":f32::from(window.viewport_size().width),
                "height":f32::from(window.viewport_size().height),
                "motion": {"generation":self.automation_motion.generation,
                    "completed":self.automation_motion.completed,"steps":self.automation_motion.steps},
                "performanceEnabled":performance_enabled,
                }))
            }
            "cancel-motion" => {
                self.automation_motion.task.take();
                self.automation_motion.steps = self.automation_motion.completed;
                Ok(json!({"cancelled":true}))
            }
            "visible-resize" => {
                if std::env::var("BKPT_AUTOMATION_VISIBLE").as_deref() != Ok("1") {
                    return Err("Visible sizing requires BKPT_AUTOMATION_VISIBLE=1".into());
                }
                if self.automation_motion.completed < self.automation_motion.steps {
                    return Err("Wait for the current resize, or cancel-motion first".into());
                }
                if window.is_maximized() || window.is_fullscreen() {
                    return Err("Restore the window before measuring resize".into());
                }
                let dimension = |key: &str, min: f64, max: f64| {
                    request[key]
                        .as_f64()
                        .filter(|v| v.is_finite() && (min..=max).contains(v))
                        .map(|v| px(v as f32))
                        .ok_or_else(|| format!("Invalid {key}"))
                };
                let target = size(
                    dimension("width", 360., 3840.)?,
                    dimension("height", 240., 2160.)?,
                );
                let steps = request["steps"].as_u64().unwrap_or(1).clamp(1, 120);
                let start = window.viewport_size();
                self.automation_motion.generation += 1;
                self.automation_motion.completed = 0;
                self.automation_motion.steps = steps;
                self.automation_motion.task = Some(cx.spawn_in(window, async move |this, cx| {
                    for step in 1..=steps {
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                        if cx
                            .update(|window, _| {
                                let fraction = step as f32 / steps as f32;
                                window.resize(size(
                                    start.width + (target.width - start.width) * fraction,
                                    start.height + (target.height - start.height) * fraction,
                                ));
                            })
                            .is_err()
                        {
                            break;
                        }
                        // A completion acknowledgement follows the native resize
                        // callback, so the runner never overlaps two sweeps.
                        if step == steps {
                            cx.background_executor()
                                .timer(Duration::from_millis(16))
                                .await;
                        }
                        if this
                            .update(cx, |this, _| this.automation_motion.completed = step)
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
                Ok(
                    json!({"generation":self.automation_motion.generation,"steps":steps, "measurement":"Native visible resize; no synthetic input latency"}),
                )
            }
            #[cfg(not(debug_assertions))]
            "performance" => Err("Performance diagnostics are available only in debug builds".into()),
            #[cfg(debug_assertions)]
            "performance" => self.performance.update(cx, |overlay, cx| {
                match request["operation"].as_str().unwrap_or("snapshot") {
                    "on" if !overlay.enabled => overlay.toggle(window, cx),
                    "off" if overlay.enabled => overlay.toggle(window, cx),
                    "reset" => overlay.reset(window, cx),
                    "capture" => overlay.capture(window, cx),
                    "views" => return Ok(overlay.native_view_timings()),
                    _ => {}
                }
                Ok(overlay.snapshot())
            }),
            "ui-theme" => {
                use theme::ActiveTheme;
                if let Some(name) = request["name"].as_str() {
                    let theme = theme::ThemeRegistry::global(cx)
                        .get(name)
                        .map_err(|e| e.to_string())?;
                    theme::GlobalTheme::update_theme(cx, theme);
                }
                let palette = va_gpui_kit::theme::current_palette(cx);
                Ok(
                    json!({"name": cx.theme().name, "debugBackground": palette.surface,
                    "panelBackground": gpui::Rgba::from(cx.theme().colors().panel_background)}),
                )
            }
            "ui-bounds" | "ui-click" => {
                let selector = request["selector"].as_str().ok_or("Missing selector")?;
                let bounds = window
                    .debug_element_bounds(selector)
                    .ok_or("Control is not rendered")?;
                if request["action"] == "ui-click" {
                    let button = match request["button"].as_str().unwrap_or("left") {
                        "left" => MouseButton::Left,
                        "right" => MouseButton::Right,
                        _ => return Err("Choose left or right mouse button".into()),
                    };
                    let position = bounds.center();
                    if !Bounds::new(point(px(0.), px(0.)), window.viewport_size())
                        .contains(&position)
                    {
                        return Err("Control is outside the viewport".into());
                    }
                    let click_count = if request["double"].as_bool().unwrap_or(false) { 2 } else { 1 };
                    // `secondary` holds Ctrl, or Cmd on macOS, for the click.
                    let modifiers = if request["secondary"].as_bool().unwrap_or(false) {
                        Modifiers::secondary_key(cx)
                    } else {
                        Modifiers::default()
                    };
                    window.defer(cx, move |window, cx| {
                        window.simulate_mouse_move(position, cx);
                        window.simulate_input(
                            PlatformInput::MouseDown(MouseDownEvent {
                                position,
                                button,
                                click_count,
                                modifiers,
                                ..Default::default()
                            }),
                            cx,
                        );
                        window.simulate_input(
                            PlatformInput::MouseUp(MouseUpEvent {
                                position,
                                button,
                                click_count,
                                modifiers,
                            }),
                            cx,
                        );
                    });
                }
                Ok(
                    json!({"x":f32::from(bounds.origin.x),"y":f32::from(bounds.origin.y),
                    "width":f32::from(bounds.size.width),"height":f32::from(bounds.size.height)}),
                )
            }
            "ui-key" => {
                let keystroke = Keystroke::parse_with_os(
                    request["key"].as_str().ok_or("Missing key")?, cx.platform_info().os,
                )
                    .map_err(|e| e.to_string())?;
                window.defer(cx, move |window, cx| {
                    window.dispatch_keystroke(keystroke, cx);
                });
                Ok(json!({"queued":true}))
            }
            "ui-pointer" => {
                let selector=request["selector"].as_str().ok_or("Missing selector")?;
                let b=window.debug_element_bounds(selector).ok_or("Control is not rendered")?;
                let frac=|k:&str|request[k].as_f64().unwrap_or(0.5).clamp(0.,1.) as f32;
                let position=b.origin+point(b.size.width*frac("x"),b.size.height*frac("y"));
                window.defer(cx,move|w,cx|w.simulate_mouse_move(position,cx));
                Ok(json!({"queued":true}))
            }
            "viewalyzer-timeline" => {
                let c=self.owners.capture.get().ok_or("ViewAlyzer unavailable")?.read(cx).target(request["role"].as_str())?;
                if request["operation"].as_str()==Some("open"){
                    let path=PathBuf::from(request["path"].as_str().ok_or("Choose a recording")?);
                    c.update(cx,|c,cx|c.open_recording(path,Some(window.window_handle()),cx));
                }
                let mut state=c.read(cx).recording_snapshot(cx);
                state["focused_panel"]=if c.read(cx).session.read(cx).timeline_focused(window,cx){json!("Timeline")}else{serde_json::Value::Null};
                Ok(state)
            }
            "ui-point" => {
                let selector = request["selector"].as_str().ok_or("Missing selector")?;
                let bounds = window.debug_element_bounds(selector).ok_or("Control is not rendered")?;
                let fraction = |key: &str| request[key].as_f64().unwrap_or(0.5) as f32;
                let position = bounds.origin + point(bounds.size.width * fraction("x"), bounds.size.height * fraction("y"));
                window.defer(cx, move |window, cx| {
                    window.simulate_input(PlatformInput::MouseMove(gpui::MouseMoveEvent { position, ..Default::default() }), cx);
                });
                Ok(json!({"queued":true}))
            }
            "ui-scroll" => {
                let selector = request["selector"].as_str().ok_or("Missing selector")?;
                let bounds = window
                    .debug_element_bounds(selector)
                    .ok_or("Control is not rendered")?;
                // `lines` is what a wheel with notches sends, `pixels` a touchpad.
                let delta = match (request["lines"].as_f64(), request["pixels"].as_f64()) {
                    (Some(lines), _) => ScrollDelta::Lines(point(0., lines as f32)),
                    (None, Some(pixels)) => ScrollDelta::Pixels(point(px(0.), px(pixels as f32))),
                    (None, None) => return Err("Missing scroll lines or pixels".into()),
                };
                let fraction = |key: &str| request[key].as_f64().unwrap_or(0.5).clamp(0., 1.) as f32;
                let position = bounds.origin + point(bounds.size.width * fraction("x"), bounds.size.height * fraction("y"));
                let mut modifiers = if request["secondary"].as_bool().unwrap_or(false) {
                    Modifiers::secondary_key(cx)
                } else {
                    Modifiers::default()
                };
                modifiers.shift = request["shift"].as_bool().unwrap_or(false);
                window.defer(cx, move |window, cx| {
                    window.simulate_input(
                        PlatformInput::Scroll(ScrollEvent {
                            position,
                            delta,
                            modifiers,
                            ..Default::default()
                        }),
                        cx,
                    );
                });
                Ok(json!({"queued":true}))
            }
            "ui-focus-editor" => {
                let workspace = self.workspace.upgrade().ok_or("Workspace closed")?;
                let editor = workspace
                    .read(cx)
                    .active_item(cx)
                    .and_then(|item| item.downcast::<Editor>())
                    .ok_or("No active native editor")?;
                editor.focus_handle(cx).focus(window, cx);
                Ok(json!({"focused":true}))
            }
            "viewalyzer-capture" => {
                let sources = self.owners.capture.get().ok_or("ViewAlyzer controls unavailable")?;
                let role = request["role"].as_str();
                let mut op = request["operation"].as_str().unwrap_or("snapshot");
                if op == "set-config" {
                    let path = request["path"].as_str().ok_or("Choose a capture config")?;
                    if sources.read(cx).group_running() { return Err("Stop Live recording first".into()); }
                    let settings = sources.read(cx).settings();
                    drop(settings.update(cx, |c, cx| c.set_config(PathBuf::from(path), cx)).map_err(|e| e.to_string())?);
                    op = "snapshot";
                }
                if role.is_none() && sources.read(cx).multi() {
                    match op {
                        "start" => {
                            sources.update(cx, |s, cx| s.start_group(&self.debugger, Some(window.window_handle()), None, cx)).map_err(|e| e.to_string())?;
                            op = "snapshot";
                        }
                        "stop" => {
                            if !sources.read(cx).group_running() { return Err("No Live group is recording".into()); }
                            sources.update(cx, |s, cx| s.stop_group(cx));
                            op = "snapshot";
                        }
                        _ => {}
                    }
                }
                let controls = sources.read(cx).target(role)?;
                let mut state = controls.update(cx, |c,cx| c.automation(op,window.window_handle(),&self.debugger,cx)).map_err(|e| e.to_string())?;
                state["selection"] = sources.read(cx).selection_state(cx);
                state["config"] = serde_json::to_value(sources.read(cx).settings().read(cx).status(cx).config).map_err(|e| e.to_string())?;
                Ok(state)
            }
            "open-native-file" => {
                let path = PathBuf::from(request["path"].as_str().ok_or("Missing path")?);
                let workspace = self.workspace.upgrade().ok_or("Workspace closed")?;
                let opened = workspace.update(cx, |workspace, cx| {
                    workspace.open_abs_path(path, workspace::OpenOptions::default(), window, cx)
                });
                let line = request["line"]
                    .as_u64()
                    .map(|line| line.saturating_sub(1) as u32);
                cx.spawn_in(window, async move |_, cx| {
                    let item = opened.await?;
                    if let (Some(row), Some(editor)) = (line, item.downcast::<Editor>()) {
                        editor.update_in(cx, |editor, window, cx| {
                            let point = editor
                                .buffer()
                                .read(cx)
                                .snapshot(cx)
                                .clip_point(language::Point::new(row, 0), language::Bias::Left);
                            editor.change_selections(
                                editor::SelectionEffects::scroll(
                                    editor::scroll::Autoscroll::center(),
                                ),
                                window,
                                cx,
                                |selection| selection.select_ranges([point..point]),
                            );
                        })?;
                    }
                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
                Ok(json!({"queued":true}))
            }
            "reload-project" => {
                self.project_root = None;
                self.load_project(window, cx);
                Ok(json!({"queued":true}))
            }
            "quit" | "screenshot" => Ok(json!({"ok":true})),
            "native-gutter" => {
                let requested = Path::new(request["path"].as_str().ok_or("Missing source path")?);
                if !requested.is_absolute() { return Err("Provide an absolute source path".into()); }
                let line = request["line"].as_u64().and_then(|line| u32::try_from(line).ok())
                    .filter(|line| *line > 0).ok_or("Provide a positive source line")?;
                let row = line - 1;
                let wanted = build_view::normalized_path(requested);
                let mut editors = Vec::new();
                for (registered, (_, document)) in &self.documents {
                    if build_view::normalized_path(registered) != wanted
                        || !self.debugger.read(cx).document_registered(registered, document) { continue; }
                    for (lane, view) in document.read(cx).source_views() {
                        let view = view.read(cx);
                        let editor = &view.editor;
                        let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else { continue };
                        let Some(path) = buffer.read(cx).file().and_then(|file| file.as_local())
                            .map(|file| file.abs_path(cx)) else { continue };
                        if build_view::normalized_path(&path) != wanted { continue; }
                        let id = editor.entity_id().as_u64();
                        let selector = format!("bkpt-gutter-{id}-{row}");
                        let Some(bounds) = window.debug_element_bounds(&selector) else { continue };
                        let markers = view.gutter_markers().iter().filter(|marker| marker.row == row)
                            .map(|marker| json!({"row":marker.row,"glyph":marker.glyph.as_str(),"label":marker.label.as_str()}))
                            .collect::<Vec<_>>();
                        editors.push(json!({"path":path,"id":id,"lane":lane,"line":line,"row":row,"selector":selector,
                            "x":f32::from(bounds.origin.x),"y":f32::from(bounds.origin.y),
                            "width":f32::from(bounds.size.width),"height":f32::from(bounds.size.height),"markers":markers}));
                    }
                }
                Ok(json!({"editors":editors}))
            }
            "host-snapshot" => {
                use language::ToPoint as _;
                use settings::Settings;
                let fonts = theme_settings::ThemeSettings::get_global(cx);
                let font_sizes = json!({"buffer":f32::from(fonts.buffer_font_size(cx)),"ui":f32::from(fonts.ui_font_size(cx)),"configuredBuffer":f32::from(fonts.buffer_font_size_settings())});
                let workspace = self.workspace.upgrade().ok_or("Workspace closed")?;
                let workspace = workspace.read(cx);
                let editors = workspace.items_of_type::<Editor>(cx).map(|editor| {
                    let buffer = editor.read(cx).buffer().read(cx).as_singleton();
                    let path = buffer.as_ref().and_then(|b| b.read(cx).file()).and_then(|f|f.as_local()).map(|f|f.abs_path(cx));
                    let document = path.as_ref().and_then(|path| self.documents.get(path));
                    let editor_snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
                    let line = editor_snapshot.anchor_to_buffer_anchor(editor.read(cx).selections.newest_anchor().head())
                        .map(|(anchor, buffer)| anchor.to_point(buffer).row + 1);
                    json!({"id":editor.entity_id().as_u64(),"path":path,"line":line,
                        "registered":path.as_ref().zip(document).is_some_and(|(path, (id, document))| *id == editor.entity_id() && self.debugger.read(cx).document_registered(path, document)),
                        "sourceUnchanged":document.map(|(_, document)| !document.read(cx).unsaved(cx)),
                        "diffReady":buffer.as_ref().is_some_and(|buffer| editor.read(cx).buffer().read(cx).diff_for(buffer.read(cx).remote_id()).is_some())})
                }).collect::<Vec<_>>();
                Ok(
                    json!({"fontSizes":font_sizes,"root":self.project_root,"surface":"Studio DebugWorkspace","nativeEditors":editors,"itemCount":workspace.items(cx).count(),"panels":self.debugger.read(cx).panels().iter().map(|p|p.kind.title()).collect::<Vec<_>>()}),
                )
            }
            "load" => {
                let state = self.debugger.update(cx, |view, cx| {
                    view.automate("{\"action\":\"snapshot\"}", window, cx)
                })?;
                if !state["session"].is_null() {
                    return Err("Disconnect before loading a test setup".into());
                }
                let path = PathBuf::from(request["project"].as_str().ok_or("Missing project")?);
                let toolkit = request["toolkit"].as_str().map(PathBuf::from);
                let overrides = request["hardware"].clone();
                let core_overrides = request["coreBindings"].clone();
                cx.spawn(async move |this, cx| {
                    let setup = cx
                        .background_spawn(async move {
                            let mut setup =
                                load_workspace(&path, toolkit).map_err(|e| e.to_string())?;
                            if let Some(overrides) = overrides.as_object() {
                                let mut hardware = serde_json::to_value(&setup.local.hardware)
                                    .map_err(|e| e.to_string())?;
                                for (key, value) in overrides {
                                    hardware[key] = value.clone();
                                }
                                setup.local.hardware =
                                    serde_json::from_value(hardware).map_err(|e| e.to_string())?;
                            }
                            if !core_overrides.is_null() {
                                setup.local.cores = serde_json::from_value(core_overrides).map_err(|error| error.to_string())?;
                            }
                            setup.effective_config()?;
                            Ok::<_, String>(setup)
                        })
                        .await;
                    this.update(cx, |this, cx| {
                        this.debugger.update(cx, |view, cx| match setup {
                            Ok(setup) => view.set_setup(Some(setup), cx),
                            Err(error) => {
                                view.set_configuration(ConfigurationState::Invalid(error), cx)
                            }
                        })
                    })
                    .log_err();
                })
                .detach();
                Ok(json!({"loading":true}))
            }
            _ => self.debugger.update(cx, |view, cx| {
                view.automate(&request.to_string(), window, cx)
            }),
        }
    }
}

/// How long a controller may send nothing before the watches it started
/// through `bench-agent` stop, as when it was killed before sending `end`.
const BENCH_CONTROLLER_QUIET: Duration = Duration::from_secs(120);

enum BenchAgent {
    Answered(Value),
    Running(Task<Result<String, String>>),
}

fn end_bench_agents(
    host: &WeakEntity<BkptHost>,
    conversations: &mut std::collections::HashSet<String>,
    cx: &mut AsyncWindowContext,
) {
    for conversation in conversations.drain() {
        host.update(cx, |host, cx| {
            let owners = host.owners.clone();
            super::bench_conversation_ended_of(&owners, &conversation, cx);
        })
        .log_err();
    }
}

#[cfg(test)]
mod tests {
    use super::{WindowPlacement, window_placement};

    #[test]
    fn a_background_window_is_never_maximized_or_focused() {
        let placement = |focus, maximized, maximize_ignored| WindowPlacement { focus, maximized, maximize_ignored };
        assert_eq!(window_placement(true, true, true), placement(false, false, true));
        assert_eq!(window_placement(true, false, true), placement(true, true, false));
        assert_eq!(window_placement(true, true, false), placement(false, false, false));
        assert_eq!(window_placement(false, false, true), placement(false, false, false), "a hidden window stays its fixed size");
    }
}
