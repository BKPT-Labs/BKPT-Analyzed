// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelKind, SourceRequest, workspace::button};
use bkpt_debug_model as m;
use bkpt_debug_runtime::recordings as r;
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use std::{path::PathBuf, sync::Arc};
use util::ResultExt;
use va_gpui_kit::theme::{Palette, sp};

#[derive(Default)]
pub(crate) struct Recordings {
    pub original_setup: Option<Option<bkpt_debug_runtime::config::Setup>>,
    pub pending_build: Option<bkpt_debug_runtime::launch::LaunchArtifacts>,
    pub original_configuration: Option<crate::ConfigurationState>,
    pub original_selections: std::collections::BTreeMap<m::PanelId, m::Selection>,
    pub original_view_cores: std::collections::BTreeMap<PanelKind, Option<m::config::CoreRole>>,
    pub independent_core_views: std::collections::BTreeSet<PanelKind>,
    pub sync_queued: bool,
    pub inspection_stamp: Vec<u64>,
    pub preserve_inspectors: bool,
    pub projected: Option<bkpt_debug_runtime::Snapshot>,
    pub preferences: std::collections::BTreeMap<m::config::CoreRole, crate::stack_preferences::StackPreference>,
    pub live_snapshot: Option<bkpt_debug_runtime::Snapshot>,
    pub live_trace_ui: Option<crate::hardware_trace::TraceUi>,
    pub live_rtos: Option<crate::rtos::RtosUi>,
    pub history_path: Option<PathBuf>,
    pub history_beside: std::collections::BTreeMap<m::config::CoreRole, PathBuf>,
    pub history_each_core: bool,
    pub history_initialized: bool,
    pub history_note: Option<String>,
    pub timeline: crate::debug_timeline::TimelineUi,
    pub browser: bool,
    pub path: Option<PathBuf>,
    pub error: Option<String>,
    pub source_request: Option<SourceRequest>,
    pub source_suppressed: bool,
    pub generation: u64,
    pub program: Option<PathBuf>,
    guard: Option<Arc<bkpt_debug_runtime::Runtime>>,
    catalog: Vec<PathBuf>,
    catalog_truncated: bool,
    pub snapshot: Option<r::Snapshot>,
    pub selected_frame: Option<u32>,
    pub selected_context: Option<String>,
    pub selected_task: Option<String>,
    pub task_generation: u64,
    pub task_loading: bool,
    pub busy: bool,
    leaving: bool,
}
impl Recordings {
    pub fn active(&self) -> bool {
        self.path.is_some()
    }
}

pub(crate) fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    p: &Palette,
) -> Stateful<Div> {
    button(id, label, p)
        .border_1()
        .border_color(p.border)
        .bg(p.surface)
        .px(sp(8.))
        .py(sp(3.))
}

impl DebugWorkspace {
    pub(crate) fn show_recordings(&mut self, cx: &mut Context<Self>) {
        self.recordings.browser = true;
        self.reveal_panel(PanelKind::Evidence, cx);
        if self.live.snapshot.connection.is_some() {
            return;
        }
        let Some(root) = self.live.setup.as_ref().map(|setup| setup.root.clone()) else {
            cx.notify();
            return;
        };
        let generation = self.recordings.generation;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { r::catalog(&root) }).await;
            this.update(cx, |this, cx| {
                if this.recordings.generation != generation {
                    return;
                }
                match result {
                    Ok((paths, truncated)) => {
                        this.recordings.catalog = paths;
                        this.recordings.catalog_truncated = truncated;
                    }
                    Err(error) => this.recordings.error = Some(error),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn choose_recording(&mut self, cx: &mut Context<Self>) {
        let generation = self.live.generation;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Open a session folder or session.sqlite".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                if let Some(path) = paths.into_iter().next() {
                    this.update(cx, |this, cx| {
                        if generation == this.live.generation {
                            this.open_recording(path, cx);
                        }
                    })
                    .log_err();
                }
            }
        })
        .detach();
    }

    pub(crate) fn reset_recording(&mut self) {
        self.restore_live_presentation();
        self.recordings
            .timeline
            .stream_cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.recordings = Recordings {
            generation: self.recordings.generation.wrapping_add(1),
            ..Default::default()
        };
    }

    fn leave_recording(&mut self, cx: &mut Context<Self>) {
        let build = self.recordings.pending_build.take();
        self.reset_recording();
        if let Some(build) = build {
            self.offer_build_images(build, cx);
        }
    }

    pub(crate) fn close_recording(&mut self, cx: &mut Context<Self>) {
        if self.recordings.leaving {
            return;
        }
        let Some(runtime) = self.recordings.guard.as_ref() else {
            if !self.recordings.active() {
                self.recordings.browser = false;
                cx.notify();
                return;
            }
            self.leave_recording(cx);
            cx.notify();
            return;
        };
        let receiver = match runtime.recorded_mode(false) {
            Ok(receiver) => receiver,
            Err(error) => {
                self.recordings.error = Some(format!(
                    "Could not leave Recorded mode: {error}. Try Leave again."
                ));
                cx.notify();
                return;
            }
        };
        self.recordings.timeline.marker_busy = false;
        self.recordings.timeline.loading = false;
        self.recordings.timeline.queued = None;
        self.recordings.timeline.playing = false;
        self.recordings.generation = self.recordings.generation.wrapping_add(1);
        let generation = self.recordings.generation;
        self.recordings.source_request = None;
        self.recordings.busy = true;
        self.recordings.leaving = true;
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .map_err(|_| "Recorded-mode release was interrupted".to_owned())
                .and_then(|result| result);
            this.update(cx, |this, cx| {
                if this.recordings.generation != generation {
                    return;
                }
                this.recordings.busy = false;
                this.recordings.leaving = false;
                match result {
                    Ok(()) => this.leave_recording(cx),
                    Err(error) => this.recordings.error = Some(error),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn open_recording(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.recordings.active() {
            self.recordings.error =
                Some("Close this recording before opening another session".into());
            cx.notify();
            return;
        }
        if self.live.flash_cancel.is_some() {
            self.recordings.error = Some("Wait for the flash command to finish before opening a recording".into());
            self.recordings.browser = true;
            cx.notify();
            return;
        }
        if self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() || self.live.saving {
            self.recordings.error = Some(
                "Disconnect and wait for pending debug actions before opening a recording".into(),
            );
            self.recordings.browser = true;
            cx.notify();
            return;
        }
        self.locate_panel(None, cx);
        self.reset_recording();
        self.suspend_live_presentation();
        self.recordings.path = Some(path.clone());
        self.recordings.browser = true;
        self.recordings.busy = true;
        let generation = self.recordings.generation;
        let setup = self.recordings.original_setup.clone().flatten();
        let app_program = self
            .app_settings
            .as_ref()
            .and_then(|settings| settings.read(cx).saved.toolkit_path.clone());
        let runtime = self.live.runtime.clone();
        self.recordings.guard = runtime.clone();
        let admission = runtime.as_ref().map(|runtime| runtime.recorded_mode(true));
        for kind in [
            PanelKind::Traces,
            PanelKind::CallStack,
            PanelKind::Registers,
            PanelKind::Watch,
            PanelKind::Evidence,
            PanelKind::DebugTimeline,
        ] {
            self.reveal_panel(kind, cx);
        }
        cx.spawn(async move |this, cx| {
            let admitted = match admission {
                Some(Ok(receiver)) => receiver
                    .await
                    .map_err(|_| "Recorded mode admission was interrupted".to_owned())
                    .and_then(|result| result),
                Some(Err(error)) => Err(error),
                None => Ok(()),
            };
            let refused = admitted.is_err();
            let result = match admitted {
                Ok(()) => {
                    cx.background_spawn(async move {
                        let program = match setup {
                            Some(setup) => setup.engine()?,
                            None => app_program.unwrap_or_else(|| {
                                PathBuf::from(if cfg!(windows) { "bkpt.exe" } else { "bkpt" })
                            }),
                        };
                        let timeline = r::timeline(&program, &path)?;
                        Ok::<_, String>((program, timeline))
                    })
                    .await
                }
                Err(error) => Err(error),
            };
            this.update(cx, |this, cx| {
                if this.recordings.generation != generation {
                    return;
                }
                if refused {
                    this.leave_recording(cx);
                    this.recordings.browser = true;
                }
                this.recordings.busy = false;
                match result {
                    Ok((program, timeline)) => {
                        this.recordings.timeline.cache.initialize(&timeline);
                        this.install_session_timeline(timeline);
                        this.fit_trace_window();
                        this.recordings.program = Some(program);
                        this.seek_recording(0, cx);
                        this.preload_recorded_streams(cx);
                    }
                    Err(error) => {
                        this.recordings.error = Some(error);
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn select_recorded_stop(&mut self, seq: u64, cx: &mut Context<Self>) {
        let time = self
            .recordings
            .timeline
            .data
            .as_ref()
            .and_then(|data| data.points.iter().find(|point| point.seq == seq))
            .and_then(|point| {
                point
                    .inspection_ns
                    .as_ref()
                    .unwrap_or(&point.elapsed_ns)
                    .parse()
                    .ok()
            });
        if let Some(time) = time {
            self.recordings.timeline.playing = false;
            self.live.trace_ui.charts.borrow_mut().pinned = true;
            self.seek_recording(time, cx);
        }
    }

    pub(crate) fn select_recorded_frame(&mut self, level: u32, cx: &mut Context<Self>) {
        let Some(snapshot) = &self.recordings.snapshot else {
            return;
        };
        let frame = snapshot
            .stack
            .value
            .as_ref()
            .and_then(|stack| {
                stack
                    .frames
                    .iter()
                    .find(|frame| frame.level.parse::<u32>().ok() == Some(level))
            })
            .cloned();
        let core = snapshot.stop.core.core_id.clone();
        self.recordings.selected_frame = Some(level);
        let captured = self
            .recordings
            .timeline
            .playback
            .as_ref()
            .and_then(|playback| {
                playback.observations.iter().rev().find(|observation| {
                    observation.op == "registers.read"
                        && observation.context_id == self.recordings.selected_context
                        && observation.core_id.as_deref() == Some(core.as_str())
                        && observation
                            .frame_level
                            .as_deref()
                            .and_then(|level| level.parse::<u32>().ok())
                            == Some(level)
                })
            })
            .cloned();
        if let Some(snapshot) = self.recordings.snapshot.as_mut() {
            // Do not relabel another frame's unwound registers when browsing.
            snapshot.registers = match captured {
                Some(value) => match serde_json::from_value(value.value) {
                    Ok(registers) => r::Observation {
                        status: r::Availability::Captured,
                        record_seq: Some(value.seq),
                        value: Some(registers),
                        request_args: Some(value.request),
                        message: None,
                        ..Default::default()
                    },
                    Err(error) => r::Observation {
                        message: Some(format!("Invalid captured registers: {error}")),
                        ..Default::default()
                    },
                },
                None => self
                    .recordings
                    .timeline
                    .playback
                    .as_ref()
                    .and_then(|playback| {
                        playback
                            .halted
                            .iter()
                            .find(|original| original.stop.core.core_id == core)
                    })
                    .filter(|_| self.recordings.selected_context.is_none())
                    .filter(|original| {
                        let stopped = original.stop.core.stopped.as_ref();
                        stopped
                            .and_then(|stop| stop.level.as_deref())
                            .and_then(|level| level.parse::<u32>().ok())
                            == Some(level)
                            || (level == 0
                                && stopped.is_some_and(|stop| stop.reason != "frame_selection"))
                    })
                    .map(|original| original.registers.clone())
                    .unwrap_or_default(),
            };
        }
        if let Some((file, line)) = frame.and_then(|frame| {
            frame
                .fullname
                .or(frame.file)
                .zip(frame.line.and_then(|line| line.parse::<u32>().ok()))
        }) {
            self.open_recorded_source(
                r::MarkerSource {
                    file,
                    line,
                    frame: Some(level),
                },
                core,
                cx,
            );
        }
        self.project_recording(cx);
        cx.notify();
    }

    pub(crate) fn recorded_marker_source(&self) -> Option<r::MarkerSource> {
        if self.recordings.timeline.loading {
            return None;
        }
        let frame = self
            .recordings
            .snapshot
            .as_ref()?
            .stack
            .value
            .as_ref()?
            .frames
            .iter()
            .find(|frame| frame.level.parse::<u32>().ok() == self.recordings.selected_frame)?;
        Some(r::MarkerSource {
            file: frame.fullname.as_ref().or(frame.file.as_ref())?.clone(),
            line: frame.line.as_ref()?.parse().ok()?,
            frame: self.recordings.selected_frame,
        })
    }

    pub(crate) fn open_recorded_source(
        &mut self,
        source: r::MarkerSource,
        core: String,
        cx: &mut Context<Self>,
    ) {
        if self.recordings.source_suppressed {
            return;
        }
        let path = match source_path(
            &source.file,
            self.live.setup.as_ref().map(|setup| setup.root.as_path()),
        ) {
            Ok(path) => path,
            Err(error) => {
                self.recordings.error = Some(error);
                cx.notify();
                return;
            }
        };
        let request = SourceRequest {
            recorded: true,
            role: m::config::CoreRole(core),
            cursor: m::SourceCursor {
                source: m::SourceLocation {
                    path: source.file,
                    line: source.line,
                },
                frame: source.frame.unwrap_or(0),
                navigation: self.recordings.generation,
            },
            path,
            generation: self.recordings.generation,
        };
        if self.recordings.source_request.as_ref().is_some_and(|old| {
            old.path == request.path
                && old.cursor.source.line == request.cursor.source.line
                && old.cursor.frame == request.cursor.frame
                && old.role == request.role
        }) {
            return;
        }
        self.recordings.source_request = Some(request.clone());
        cx.emit(crate::DebugEvent::OpenLocation(request));
    }

    pub(crate) fn recording_transport(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let inspection = self.recordings.timeline.playback.as_ref()
            .and_then(|playback| playback.cursor_ns.parse::<f64>().ok())
            .map_or_else(|| "No inspection loaded".into(), |time| format!("Inspection at {:.3} s", time / 1e9));
        let status = format!("{}{} · current source is unverified", inspection,
            if self.recordings.timeline.loading { " · updating" } else { "" });
        div()
            .id("recorded-transport")
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(8.))
            .p(sp(8.))
            .bg(p.surface_2)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Replay · target disconnected"),
            )
            .child(
                div()
                    .flex_1()
                    .flex_basis(sp(180.))
                    .max_w_full()
                    .text_ellipsis()
                    .text_color(p.text_dim)
                    .child(status),
            )
            .when_some(self.update_button(p, cx), |bar, button| {
                bar.child(button).child(div().flex_1().min_w_0())
            })
            .child(
                control("recorded-sessions", "Sessions", p)
                    .on_click(cx.listener(|this, _, _, cx| this.show_recordings(cx))),
            )
            .child(
                control("recorded-close", "Close replay", p)
                    .on_click(cx.listener(|this, _, _, cx| this.close_recording(cx))),
            )
            .children(self.transport_tools.clone())
            .child(self.layout_controls(p, cx))
            .into_any_element()
    }

    pub(crate) fn recordings_view(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div()
            .id("recordings-view")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .whitespace_normal()
            .flex()
            .flex_col()
            .gap(sp(8.))
            .p(sp(10.))
            .bg(p.well)
            .text_size(sp(11.5));
        body = body.child(
            div()
                .flex()
                .flex_wrap()
                .gap(sp(6.))
                .child(
                    control("recordings-open", "Open session…", p)
                        .on_click(cx.listener(|this, _, _, cx| this.choose_recording(cx))),
                )
                .child(
                    control("recordings-refresh", "Refresh sessions", p)
                        .on_click(cx.listener(|this, _, _, cx| this.show_recordings(cx))),
                )
                .child(
                    control(
                        "recordings-back",
                        if self.recordings.active() {
                            "Close recording"
                        } else {
                            "Close sessions"
                        },
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.close_recording(cx))),
                ),
        );
        if let Some(error) = &self.recordings.error {
            body = body.child(div().text_color(p.err).child(error.clone()));
        }
        if self.recordings.busy {
            body = body.child(
                div()
                    .text_color(p.text_dim)
                    .child("Reading saved observations…"),
            );
        }
        if let Some(path) = &self.recordings.path {
            let detail = path.display().to_string();
            body = body.child(
                div()
                    .id("recorded-path")
                    .text_ellipsis()
                    .overflow_hidden()
                    .child(detail.clone())
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)),
            );
        }
        if !self.recordings.active() {
            body = body.child("Saved sessions in .bkpt/sessions. Use Recording in the debug toolbar to choose what to capture before connecting.");
            if self.recordings.catalog.is_empty() {
                body = body.child("No saved sessions found in this project. Open a session folder from another location.");
            }
            body = body.child(
                uniform_list(
                    "recorded-catalog",
                    self.recordings.catalog.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        let p = va_gpui_kit::theme::current_palette(cx);
                        range
                            .filter_map(|index| this.recordings.catalog.get(index))
                            .map(|path| {
                                let path = path.clone();
                                let detail = path.display().to_string();
                                control(
                                    SharedString::from(detail.clone()),
                                    path.file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or(detail.clone()),
                                    &p,
                                )
                                .h(sp(30.))
                                .w_full()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(detail.clone()).build(window, cx)
                                })
                                .on_click(cx.listener(
                                    move |this, _, _, cx| this.open_recording(path.clone(), cx),
                                ))
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1(),
            );
            if self.recordings.catalog_truncated {
                body = body.child("Session listing limited to 1,000 directory entries. Some sessions may be omitted; open them by path.");
            }
        }
        body.into_any_element()
    }

    #[cfg(feature = "automation")]
    pub(crate) fn recorded_snapshot(&self) -> serde_json::Value {
        serde_json::json!({"active":self.recordings.active(),"busy":self.recordings.busy,"error":self.recordings.error,
            "snapshot":self.recordings.snapshot,"frame":self.recordings.selected_frame,"task":self.recordings.selected_task,"context":self.recordings.selected_context,"task_loading":self.recordings.task_loading,
            "timeline":self.recordings.timeline.data,"playback":self.recordings.timeline.playback,"cursor_ns":self.recordings.timeline.cursor,"seeking":self.recordings.timeline.loading,
            "time_mode":if self.recordings.timeline.time.full {"full"}else{"compact"},"raw_window":self.raw_replay_window(),
            "playing":self.recordings.timeline.playing,"speed":self.recordings.timeline.speed.multiplier(),"following":self.recordings.timeline.follow_playback,"window":self.recorded_window(),
            "snapshot_cache":{"entries":self.recordings.timeline.cache.len(),"bytes":self.recordings.timeline.cache.bytes,"hits":self.recordings.timeline.cache.hits,"reads":self.recordings.timeline.cache.reads,"loading":self.recordings.timeline.cache.prefetching,"error":self.recordings.timeline.cache.error},
            "trace_loading":self.recordings.timeline.stream_loading,"trace_error":self.recordings.timeline.stream_error,
            "loaded_samples":self.recordings.timeline.streams.sample_count,"trace_cache":std::sync::Arc::as_ptr(&self.recordings.timeline.streams) as usize,"trace_signals":self.recordings.timeline.signals.len(),
            "guarded":self.live.snapshot.recorded_mode,"source":self.recordings.source_request.as_ref().map(|request|request.path.display().to_string())})
    }
}

fn source_path(file: &str, root: Option<&std::path::Path>) -> Result<PathBuf, String> {
    use std::path::Component;
    let path = PathBuf::from(file);
    if path.is_absolute() {
        return Ok(path);
    }
    if path.has_root()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
        || (!cfg!(windows) && (file.contains('\\') || file.contains(':')))
    {
        return Err(format!(
            "Recorded source path needs mapping on this OS: {file}"
        ));
    }
    root.map(|root| root.join(path))
        .ok_or_else(|| "Open a project to resolve a relative recorded source path".into())
}

#[cfg(test)]
mod tests {
    use super::source_path;
    #[test]
    fn relative_source_requires_a_project_and_cannot_escape_it() {
        let root = std::path::Path::new(if cfg!(windows) {
            "D:/project"
        } else {
            "/project"
        });
        assert_eq!(
            source_path("src/fault.c", Some(root)).unwrap(),
            root.join("src/fault.c")
        );
        assert!(source_path("src/fault.c", None).is_err());
        assert!(source_path("../fault.c", Some(root)).is_err());
        assert!(source_path("C:relative.c", Some(root)).is_err());
        if cfg!(windows) {
            assert!(source_path("/home/build/main.c", Some(root)).is_err());
        } else {
            assert!(source_path("C:\\build\\main.c", Some(root)).is_err());
        }
    }
}

impl DebugWorkspace {
    pub(crate) fn select_recorded_task(&mut self, task: Option<String>, cx: &mut Context<Self>) {
        self.recordings.task_generation = self.recordings.task_generation.wrapping_add(1);
        let task_generation = self.recordings.task_generation;
        self.recordings.task_loading = false;
        let Some(address) = task else {
            self.apply_recorded_task(None, cx);
            return;
        };
        let (Some(program), Some(path), Some(playback), Some(core)) = (
            self.recordings.program.clone(),
            self.recordings.path.clone(),
            self.recordings.timeline.playback.as_ref(),
            self.recordings.timeline.selected_core.clone(),
        ) else {
            return;
        };
        let seq = playback.cursor_seq;
        let previous = playback.clone();
        let setup = self.recordings.original_setup.clone().flatten();
        let at = playback.cursor_ns.parse().unwrap_or(0);
        let generation = self.recordings.generation;
        self.recordings.task_loading = true;
        cx.spawn(async move |this, cx| {
            let requested = address.clone();
            let result = cx
                .background_spawn(async move {
                    let task = r::task(&program, &path, at, seq, &core, &requested)?;
                    let mut merged = (*previous).clone();
                    merged
                        .observations
                        .retain(|v| v.context_id.is_none() && v.op != "rtos.task.open");
                    merged.observations.extend(task.observations);
                    merged.warnings.extend(task.warnings);
                    let setup = bkpt_debug_runtime::replay::setup(&merged, setup.as_ref());
                    let projected = bkpt_debug_runtime::replay::snapshot(&merged, &setup).map(|snapshot| (setup, snapshot));
                    Ok::<_, String>((Arc::new(merged), projected))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.recordings.generation != generation
                    || this.recordings.task_generation != task_generation
                {
                    return;
                }
                this.recordings.task_loading = false;
                if this.recordings.timeline.loading
                    || this
                        .recordings
                        .timeline
                        .playback
                        .as_ref()
                        .is_none_or(|p| p.cursor_seq != seq)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok((task, projected)) => {
                        this.apply_recorded_projection(projected);
                        this.recordings.timeline.playback = Some(task);
                        this.apply_recorded_task(Some(address), cx);
                    }
                    Err(error) => this.recordings.error = Some(error),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }
    fn apply_recorded_task(&mut self, task: Option<String>, cx: &mut Context<Self>) {
        let Some(playback) = &self.recordings.timeline.playback else {
            return;
        };
        let core = self.recordings.timeline.selected_core.as_deref();
        let Some(mut snapshot) = playback
            .halted
            .iter()
            .find(|s| Some(s.stop.core.core_id.as_str()) == core)
            .cloned()
        else {
            return;
        };
        self.recordings.selected_task = task.clone();
        self.recordings.selected_context = None;
        if let Some(address) = task {
            let value = playback.observations.iter().rev().find(|v| {
                v.op == "rtos.task.open"
                    && v.core_id.as_deref() == core
                    && v.value["task"]["address"] == address
            });
            self.recordings.selected_context = Some(
                value
                    .and_then(|v| v.value["context_id"].as_str())
                    .unwrap_or("not-captured")
                    .to_owned(),
            );
            snapshot.stack = value
                .and_then(|v| {
                    serde_json::from_value(serde_json::json!({"frames":v.value["frames"]}))
                        .ok()
                        .map(|stack| (v, stack))
                })
                .map(|(value, stack)| r::Observation {
                    status: r::Availability::Captured,
                    value: Some(stack),
                    record_seq: Some(value.seq),
                    request_args: Some(
                        serde_json::json!({"limit":value.request["frames"].as_u64().unwrap_or(16)}),
                    ),
                    message: None,
                    ..Default::default()
                })
                .unwrap_or_default();
            snapshot.registers = Default::default();
            snapshot.fault = Default::default();
        }
        let frame = snapshot
            .stack
            .value
            .as_ref()
            .and_then(|s| s.frames.first())
            .and_then(|f| f.level.parse().ok());
        self.recordings.snapshot = Some(snapshot);
        self.recordings.selected_frame = None;
        if frame.is_none() { self.project_recording(cx); }
        if let Some(frame) = frame {
            self.select_recorded_frame(frame, cx);
        }
        cx.notify();
    }

}
