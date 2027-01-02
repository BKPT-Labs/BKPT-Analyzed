// SPDX-License-Identifier: GPL-3.0-or-later
//! Project-owned controls for the installed ViewAlyzer capture engine.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::viewalyzer_stream::{Decoder, SenderToChart, Update};
use anyhow::{Context as _, Result, ensure};
use bkpt_build::execution::{self, Cleanup, CommandSpec, OutputBuffer, RunControl, Stream};
use bkpt_debug_runtime::{
    app_settings::AppSettings,
    flash::{ProbeClient, reserve_streaming_probe, retain_unconfirmed_probe},
};
use bkpt_toolkit_client::configuration;
use futures::StreamExt;
use gpui::{prelude::*, *};
use serde_json::Value;
mod toolbar;
mod sources;
pub(super) use sources::{CaptureSources, SourceToolbar, SourceView};
mod debug_feed;
mod group;
pub(super) mod stop_history;
mod connection;
mod recording;
mod live_timeline;
pub(super) struct ShowTimeline(pub AnyWindowHandle);
impl EventEmitter<ShowTimeline> for CaptureControls {}
pub(super) use toolbar::CaptureToolbar;
use va_view_session::{PresentationSession, LogStore, LogLine, LogLevel};
pub(super) struct ShowLog(pub AnyWindowHandle);
impl EventEmitter<ShowLog> for CaptureControls {}
pub(super) struct ShowTraces(pub AnyWindowHandle);
impl EventEmitter<ShowTraces> for CaptureControls {}

/// The capture and the open recording as the toolbar and the views show them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CaptureStatus {
    pub enabled: bool,
    pub configured: bool,
    pub config: Option<PathBuf>,
    pub running: bool,
    pub finalizing: bool,
    pub held: bool,
    pub debug_mode: bool,
    /// A Debug Mode capture is draining the recorder at halts.
    pub debug_capture: bool,
    pub last: Option<PathBuf>,
    pub message: String,
    pub failed: bool,
    pub loading: bool,
    pub view: Option<(i64, i64)>,
    pub cursor_ns: Option<i64>,
    pub recording: Option<RecordingStatus>,
}

/// The recording the Timeline and Traces views have open.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecordingStatus {
    pub path: PathBuf,
    pub events: u64,
    pub range: (i64, i64),
    pub pending: bool,
    pub error: Option<String>,
}

struct RegularCapture {
    config: PathBuf,
    reset_board: Option<bool>,
    elf: Option<PathBuf>,
}

pub(super) struct CaptureControls {
    sources: Option<WeakEntity<sources::CaptureSources>>,
    core_capture: bool,
    pub(super) session: Entity<PresentationSession>,
    pub(super) log: Entity<LogStore>,
    root: Option<PathBuf>,
    config: Option<PathBuf>,
    stop_file: Option<PathBuf>,
    finalizing: bool,
    cancellation: Option<Arc<AtomicBool>>,
    generation: u64,
    pub(crate) timed_elapsed: bool,
    last: Option<PathBuf>,
    message: String,
    failed: bool,
    stream_error: Option<String>,
    recording_task:Option<Task<()>>,
    app_start:Option<Task<()>>,
    save_timeline:Option<Task<()>>,
    binding: Option<Task<()>>,
    binding_busy: bool,
    debug_mode: bool,
    replay_stop: Option<stop_history::Stop>,
    replay_focus: Option<(PathBuf,(i64,i64))>,
    replay_task: Option<Task<()>>,
    archive_finalization: Option<stop_history::ArchiveFinalization>,
    last_halt: Option<(u64, u64, usize)>,
    debug_session_id: Option<String>,
    debug_stop: Option<Arc<AtomicBool>>,
}

impl Drop for CaptureControls {
    fn drop(&mut self) {
        if let Some(path) = &self.stop_file {
            let _ = fs::write(path, b"stop");
            if let Some(cancel) = self.cancellation.take() {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(30));
                    cancel.store(true, Ordering::Release);
                });
            }
        }
    }
}

fn configured_path(root: &Path) -> Result<Option<PathBuf>> {
    let settings = configuration::load_settings(root)?;
    Ok(settings
        .get("debug")
        .and_then(|d| d.pointer("/vaTrace/configPath"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| root.join(s)))
}

impl CaptureControls {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let chart=cx.new(|_|{
            let mut panel=PresentationSession::default();
            if let Ok(prefs)=AppSettings::load(&super::preferences::path()){
                if let Some(options)=prefs.extra.get("viewalyzerTimeline").and_then(|v|serde_json::from_value(v.clone()).ok()){
                    panel.set_timeline_overrides(options);
                }
            }
            panel
        });
        cx.subscribe(&chart,|this,_,options:&va_view_session::wire::TimelineSettings,cx|{
            let Ok(value)=serde_json::to_value(options)else{return};
            this.save_timeline=Some(cx.spawn(async move|this,cx|{
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let result=cx.background_spawn(async move{AppSettings::save_viewalyzer_timeline(&super::preferences::path(),value)}).await;
                if let Err(message)=result{let _=this.update(cx,|c,cx|{c.message=message;c.failed=true;cx.notify();});}
            }));
        }).detach();
        Self {
            sources: None,
            core_capture: false,
            session: chart,
            save_timeline:None,
            log: cx.new(|_| LogStore::default()),
            root: None,
            config: None,
            stop_file: None,
            finalizing: false,
            cancellation: None,
            generation: 0,
            timed_elapsed: false,
            last: None,
            message: String::new(),
            failed: false,
            stream_error: None,
            binding: None,
            recording_task:None,
            app_start:None,
            binding_busy: false,
            debug_mode: false,
            replay_stop: None, replay_focus: None, replay_task: None,
            archive_finalization: None,
            last_halt: None,
            debug_session_id: None,
            debug_stop: None,
        }
    }
    pub(super) fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.root == root {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        if self.stop_file.is_some() && !self.finalizing {
            self.stop(cx);
        }
        self.clear_views(cx);
        self.last = None;
        self.root = root.clone();
        self.debug_mode = false;
        self.debug_session_id = None;
        self.archive_finalization = None;
        self.replay_stop = None;
        self.config = None;
        self.binding = None;
        self.binding_busy = false;
        if let Some(root) = root {
            self.binding_busy = true;
            self.binding = Some(cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move { configured_path(&root) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.binding_busy = false;
                    match result {
                        Ok(path) => this.config = path,
                        Err(e) => { this.message = e.to_string(); this.failed = true; },
                    }
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    fn clear_views(&mut self, cx: &mut Context<Self>) {
        self.recording_task = None;
        self.replay_task = None;
        // Keep the current replay stop selected. Only a newly selected stop should reload data.
        self.replay_focus = None;
        self.last_halt = None;
        self.session.update(cx, |chart, cx| chart.reset(cx));
        self.log.update(cx, |log, cx| {
            log.clear(false);
            log.clear(true);
            cx.notify();
        });
        if self.stop_file.is_none() {
            self.message.clear();
            self.failed = false;
            self.stream_error = None;
        }
        cx.notify();
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select ViewAlyzer capture configuration (.vacf or .vacfg)".into()),
        });
        // The engineer sees the outcome on the toolbar; nobody waits for it here.
        drop(self.bind_config(
            async move {
                choice
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
                    .and_then(|paths| paths.into_iter().next())
            },
            cx,
        ));
    }

    /// Uses `path` as the project's capture settings, the way choosing it
    /// in Capture settings does. The receiver gets the outcome.
    pub(crate) fn set_config(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Result<futures::channel::oneshot::Receiver<Result<Option<PathBuf>, String>>> {
        ensure!(!self.core_capture, "Choose the project capture settings in the ViewAlyzer menu");
        ensure!(self.stop_file.is_none(), "Stop the capture before choosing capture settings");
        ensure!(!self.binding_busy, "The capture settings are still loading. Try again.");
        Ok(self.bind_config(async move { Some(path) }, cx))
    }

    /// Checks the chosen capture settings file and saves it as the project's
    /// choice; `None` from `choice` leaves the settings as they are.
    fn bind_config(
        &mut self,
        choice: impl std::future::Future<Output = Option<PathBuf>> + 'static,
        cx: &mut Context<Self>,
    ) -> futures::channel::oneshot::Receiver<Result<Option<PathBuf>, String>> {
        let root = self.root.clone();
        let (outcome, receiver) = futures::channel::oneshot::channel();
        self.binding_busy = true;
        self.binding = Some(cx.spawn(async move |this, cx| {
            let choice = choice.await;
            let result: Result<Option<PathBuf>> = cx
                .background_spawn(async move {
                    let Some(path) = choice else { return Ok(None) };
                    ensure!(
                        path.is_file()
                            && path
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("vacf")
                                    || ext.eq_ignore_ascii_case("vacfg")),
                        "Choose a ViewAlyzer capture configuration (.vacf or .vacfg)"
                    );
                    if let Some(root) = root {
                        configuration::save_viewalyzer_config(
                            &root,
                            &path,
                        )?;
                    }
                    Ok(Some(path))
                })
                .await;
            let reply = this.update(cx, |this, cx| {
                this.binding_busy = false;
                let reply = match result {
                    Ok(Some(path)) => {
                        this.config = Some(path.clone());
                        this.message.clear();
                        this.failed = false;
                        Ok(Some(path))
                    }
                    Ok(None) => Ok(None),
                    Err(e) => {
                        this.message = e.to_string();
                        this.failed = true;
                        Err(this.message.clone())
                    }
                };
                cx.notify();
                reply
            });
            let reply = reply.unwrap_or_else(|_| Err("ViewAlyzer capture controls closed".into()));
            if outcome.send(reply).is_err() {
                log::debug!("Nobody waited for the capture settings outcome");
            }
        }));
        cx.notify();
        receiver
    }

    /// `window` shows Traces when the capture starts; `None` reveals nothing.
    fn start(&mut self, window: Option<AnyWindowHandle>, elf: Option<PathBuf>, duration: Option<Duration>, cx: &mut Context<Self>) {
        if !self.regular_allowed(cx) || self.debug_mode || self.binding_busy {return;}
        let Some(config) = self.config.clone() else {return};
        let reset_board = self.sources.as_ref().and_then(WeakEntity::upgrade).and_then(|s| s.read(cx).reset_policy());
        self.start_session(window, Some(RegularCapture { config, elf, reset_board }), None, duration, cx);
    }

    fn start_session(&mut self, window: Option<AnyWindowHandle>, config: Option<RegularCapture>, debug: Option<debug_feed::DebugSession>, duration: Option<Duration>, cx: &mut Context<Self>) {
        self.begin_session(window, config, debug, None, duration, cx);
    }

    fn begin_session(
        &mut self,
        window: Option<AnyWindowHandle>,
        config: Option<RegularCapture>,
        debug: Option<debug_feed::DebugSession>,
        member: Option<group::Plan>,
        duration: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> Option<group::Member> {
        if self.stop_file.is_some() { return None; }
        let root = self.root.clone().or_else(|| config.as_ref()?.config.parent().map(Path::to_owned))?;
        let (scratch, cancel, target) = if let Some(plan) = member {
            (plan.scratch, plan.cancel, Some(plan.target))
        } else {
            match tempfile::tempdir() {
                Ok(dir) => (dir, Arc::new(AtomicBool::new(false)), None),
                Err(error) => {
                    self.failed = true;
                    self.message = error.to_string();
                    cx.notify();
                    return None;
                }
            }
        };
        if let Some(window) = window.filter(|_| debug.is_none()) { cx.emit(ShowTraces(window)); }
        self.stop_file = Some(scratch.path().join("stop"));
        self.finalizing = false;
        self.last_halt = None;
        self.replay_stop=None;self.replay_focus=None;self.replay_task=None;
        self.debug_stop = debug.as_ref().map(|s| s.stop.clone());
        self.archive_finalization = None;
        let archive_finished = debug.as_ref().and_then(|s| s.archive.as_ref()).map(|writer| {
            let (pending, finished) = writer.pending();
            self.archive_finalization = Some(pending);
            finished
        });
        self.last = None;
        self.failed = false;
        self.stream_error = None;
        self.message = if debug.is_some() { "Arming debugger halt snapshots…" } else { "Starting ViewAlyzer capture…" }.into();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.cancellation = target.is_none().then(|| cancel.clone());
        let owner_root = self.root.clone();
        self.timed_elapsed = false;
        self.recording_task=None;
        let demand=live_timeline::Demand::default();
        self.session.update(cx, |chart, cx| {chart.reset(cx);chart.attach_live_timeline(demand.clone());if debug.is_some(){chart.debugger_mode();}});
        let (tx, mut rx) = futures::channel::mpsc::channel::<super::viewalyzer_stream::PreviewBatch>(8);
        let (flushed, drained) = futures::channel::oneshot::channel();
        cx.spawn(async move |this,cx| {
            while let Some(batch)=rx.next().await {
                if this.update(cx,|this,cx|{
                    if this.generation!=generation{return;}
                    if !batch.logs.rows.is_empty() {
                        this.log.update(cx, |log, cx| {
                            if let Some(error) = batch.logs.last_error { this.stream_error = Some(error); }
                            for (user, line) in batch.logs.rows { log.append(user, line); }
                            if batch.logs.omitted > 0 {
                                log.append(false, LogLine::system(LogLevel::Warning, &format!("{} log entries omitted during a display stall", batch.logs.omitted)));
                            }
                            cx.notify();
                        });
                    }
                    if batch.charts.is_empty() { return; }
                    this.session.update(cx,|chart,cx|{
                        for update in batch.charts { match update {
                            Update::Watermark(end)=>chart.watermark(end),
                            Update::Halt(id,offset,events,range) => {
                                chart.focus_halt(id,range,cx);
                                this.last_halt = Some((id,offset,events));
                                this.message = format!("Debugger stop {id} · {offset} bytes · {events} decoded events");
                            }
                            Update::Timeline(frame)=>chart.preview_timeline(*frame),
                            Update::Meta(c)=>chart.channel(c),
                            Update::Samples(rows)=>for s in rows {chart.sample(s);},
                            Update::Shift(ids,delta)=>chart.shift(&ids,delta),
                            Update::Gap(n)=>this.message=format!("Live preview skipped {n} samples during a display stall."),
                        }}
                        chart.publish(cx);
                    });
                }).is_err(){break;}
            }
            let _=flushed.send(());
        }).detach();
        let (started, ready) = futures::channel::oneshot::channel();
        let timed_cancel = cancel.clone();
        cx.spawn(async move |this, cx| {
            let ready = if duration.is_some() {
                let deadline = cx.background_executor().timer(Duration::from_secs(30));
                matches!(futures::future::select(ready, Box::pin(deadline)).await, futures::future::Either::Left((Ok(()), _)))
            } else {
                ready.await.is_ok()
            };
            if ready {
                let _ = this.update(cx, |this, cx| {
                    if this.generation == generation && this.stop_file.is_some() && !this.finalizing
                    {
                        if this.debug_stop.is_none() {
                            this.message = "Recording with ViewAlyzer".into();
                        } else if this.last_halt.is_none() {
                            this.message = "Debugger owns the probe. Waiting for a halt snapshot.".into();
                        }
                    }
                    cx.notify();
                });
            }
            if let Some(duration) = duration {
                if ready { cx.background_executor().timer(duration).await; }
                let _ = this.update(cx, |capture, cx| {
                    if capture.generation == generation && capture.stop_file.is_some() && !capture.finalizing {
                        capture.timed_elapsed = ready;
                        capture.stop(cx);
                    }
                });
                cx.background_executor().timer(Duration::from_secs(45)).await;
                let _ = this.read_with(cx, |capture, _| {
                    if capture.generation == generation && capture.stop_file.is_some() {
                        timed_cancel.store(true, Ordering::Release);
                    }
                });
            }
        })
        .detach();
        let (finished, result) = futures::channel::oneshot::channel();
        let member = if let Some(target) = target {
            Some(group::Member::new(target, scratch, demand, tx, started, finished))
        } else {
            cx.background_spawn(async move {
                let outcome = (|| {
                    let executable = capture_executable(Some(&root))?;
                    run_capture(
                        &std::env::current_exe()?, &executable, &root, config.as_ref(), debug,
                        &scratch, demand, cancel, tx, || { let _ = started.send(()); },
                    )
                })();
                let _ = finished.send(outcome);
            }).detach();
            None
        };
        cx.spawn(async move |this, cx| {
            let result = result.await.unwrap_or_else(|_| Err(anyhow::anyhow!("Capture worker closed")));
            let _ = drained.await;
            let _ = this.update(cx, |this, cx| {
                this.finalizing = false;
                this.stop_file = None;
                this.cancellation = None;
                this.debug_stop = None;
                if let Some(finished) = archive_finished {
                    let _ = finished.send(result.as_ref().map(|_| ()).map_err(|e| format!("{e:#}")));
                }
                if this.root != owner_root || this.generation != generation {
                    this.message.clear();
                        this.failed = false;
                    cx.notify();
                    return;
                }
                this.session.update(cx, |chart, cx| chart.finish_capture(cx));
                match result {
                    Ok((None, message)) => {
                        this.message = message.unwrap_or_else(|| "Stopped before the first trace event.".into());
                    }
                    Ok((Some(path), warning)) => {
                        this.message = warning
                            .map(|w| format!("Recording saved. {w}"))
                            .unwrap_or_else(|| "Recording saved".into());
                        this.last = Some(path.clone());
                        this.attach_recording(path,true,cx);
                    }
                    Err(error) => {
                        this.failed = true;
                        this.message = format!("{error:#}");
                        this.log.update(cx, |log, cx| {
                            let already_logged = this.stream_error.take().is_some_and(|msg| this.message.contains(&msg));
                            if !already_logged { log.append(false, LogLine::system(LogLevel::Error, &this.message)); }
                            cx.notify();
                        });
                        if let Some(window) = window { cx.emit(ShowLog(window)); }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        member
    }

    fn regular_allowed(&self, cx: &App) -> bool {
        !self.core_capture && !self.sources.as_ref().and_then(WeakEntity::upgrade).is_some_and(|s| s.read(cx).core_armed(cx))
    }
    fn debug_allowed(&self, cx: &App) -> bool {
        self.sources.as_ref().and_then(WeakEntity::upgrade).is_none_or(|s| {
            if self.core_capture { !s.read(cx).regular_busy(cx) } else { !s.read(cx).multi() }
        })
    }

    /// REC, refused with what to do when the toolbar would not record.
    pub(crate) fn start_checked(&mut self, window: Option<AnyWindowHandle>, elf: Option<PathBuf>, duration: Option<Duration>, cx: &mut Context<Self>) -> Result<()> {
        ensure!(bkpt_debug_ui::ViewAlyzerTools::enabled(cx), "Enable ViewAlyzer in Views first");
        ensure!(bkpt_debug_ui::ViewAlyzerTools::configured_for(self.root.as_deref(), cx), "Choose the ViewAlyzer executable in Setup under Tools");
        ensure!(self.stop_file.is_none(), "A capture is already running");
        ensure!(!self.binding_busy, "The capture settings are still loading. Try again.");
        ensure!(self.regular_allowed(cx) && !self.debug_mode, "Select Live before starting a recording");
        ensure!(self.config.is_some(), "Choose capture settings first");
        self.start(window, elf, duration, cx);
        Ok(())
    }

    /// The agent's STOP: what the toolbar's STOP button offers the engineer.
    /// The toolbar offers FORCE STOP while the recording is written and no
    /// STOP while the debugger drives a Debug Mode capture.
    pub(crate) fn stop_for_agent(&mut self, cx: &mut Context<Self>) -> Result<()> {
        ensure!(self.stop_file.is_some(), "No capture is running");
        ensure!(!self.finalizing, "The recording is being written. Call status until finalizing is false.");
        ensure!(
            self.debug_stop.is_none(),
            "Debug Follow captures at each halt. Select Live or end the debug session to stop it."
        );
        self.stop(cx);
        Ok(())
    }

    /// Hold keeps the live view still; follow returns it to the newest samples.
    pub(crate) fn set_held(&mut self, held: bool, cx: &mut Context<Self>) {
        self.session.update(cx, |chart, cx| if held { chart.hold(cx) } else { chart.follow(cx) });
    }

    /// The toolbar's Debug Mode switch. Turning it on is refused while a
    /// continuous capture records; turning it off ends a debugger capture.
    pub(crate) fn set_debug_mode(&mut self, enabled: bool, cx: &mut Context<Self>) -> Result<()> {
        if enabled == self.debug_mode {
            return Ok(());
        }
        ensure!(
            !enabled || self.stop_file.is_none() || self.finalizing,
            "Stop Live recording before switching to Debug Follow"
        );
        ensure!(!enabled || self.debug_allowed(cx), "Stop Live recording and select a core for Debug Follow");
        self.apply_debug_mode(enabled, cx);
        Ok(())
    }

    fn apply_debug_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.debug_mode == enabled { return; }
        self.debug_mode = enabled;
        self.debug_session_id = None;
        if !enabled && self.debug_stop.is_some() && !self.finalizing {
            self.stop(cx);
        }
        cx.notify();
    }

    pub(crate) fn generation(&self) -> u64 { self.generation }

    pub(crate) fn last_halt(&self) -> Option<(u64, u64, usize)> { self.last_halt }

    pub(crate) fn debug_mode(&self) -> bool {
        self.debug_mode
    }

    /// The project folder whose capture settings these are.
    pub(crate) fn group_status(&self, cx: &App) -> Option<Value> {
        let owner = self.sources.as_ref()?.upgrade()?;
        owner.read(cx).multi().then(|| owner.read(cx).selection_state(cx))
    }

    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// The recording the last capture saved.
    pub(crate) fn last_recording(&self) -> Option<&Path> {
        self.last.as_deref()
    }

    pub(crate) fn status(&self, cx: &App) -> CaptureStatus {
        let chart = self.session.read(cx);
        CaptureStatus {
            enabled: bkpt_debug_ui::ViewAlyzerTools::enabled(cx),
            configured: bkpt_debug_ui::ViewAlyzerTools::configured_for(self.root.as_deref(), cx),
            config: self.config.clone(),
            running: self.stop_file.is_some(),
            finalizing: self.finalizing,
            held: chart.is_held(),
            debug_mode: self.debug_mode,
            debug_capture: self.debug_stop.is_some(),
            last: self.last.clone(),
            message: self.message.clone(),
            failed: self.failed,
            loading: self.binding_busy,
            view: chart.view(),
            cursor_ns: chart.cursor(),
            recording: self.recording_status(cx),
        }
    }

    #[cfg(feature = "automation")]
    pub(super) fn automation(
        &mut self,
        operation: &str,
        window: AnyWindowHandle,
        debugger: &Entity<bkpt_debug_ui::DebugWorkspace>,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        match operation {
            "start" => self.start_checked(Some(window), debugger.read(cx).recording_elf(), None, cx)?,
            "stop" => {
                ensure!(self.stop_file.is_some(), "No capture is running");
                if !self.finalizing { self.stop(cx); }
            }
            "hold" => self.set_held(true, cx),
            "follow" => self.set_held(false, cx),
            "show" => cx.emit(ShowTraces(window)),
            "snapshot" => (),
            _ => anyhow::bail!("Unknown ViewAlyzer capture action"),
        }
        let status = self.status(cx);
        let chart = self.session.read(cx);
        Ok(
            serde_json::json!({"live_timeline":chart.live_timeline_state(),"paint":chart.paint_state(),"view":status.view,"channels":chart.counts(),"enabled":status.enabled,"configured":status.configured,"log":{"system":self.log.read(cx).system.len(),"user":self.log.read(cx).user.len()},"held":status.held,"config":status.config,"running":status.running,"debug_mode":status.debug_mode,"last_halt":self.last_halt,"debug_capture":status.debug_capture,"finalizing":status.finalizing,"last":status.last,"message":status.message,"loading":status.loading}),
        )
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.finalizing {
            if let Some(cancel) = &self.cancellation {
                cancel.store(true, Ordering::Release);
            }
            self.message = "Stopping capture process…".into();
            cx.notify();
            return;
        }
        if let Some(stop) = &self.debug_stop {
            stop.store(true, Ordering::Release);
            self.finalizing = true;
            self.message = "Finishing debugger capture…".into();
            cx.notify();
            return;
        }
        if let Some(path) = &self.stop_file {
            match fs::write(path, b"stop") {
                Ok(()) => {
                    self.finalizing = true;
                    self.message = "Finalizing recording…".into();
                }
                Err(error) => { self.failed = true; self.message = format!("Could not request Stop: {error}"); },
            }
            cx.notify();
        }
    }
}

fn resolve_probe_serial(probes: &Value, kind: &str, requested: &str) -> Result<String> {
    let serials: Vec<_> = probes["probes"]
        .as_array()
        .context("Missing probe inventory")?
        .iter()
        .filter(|p| p["type"].as_str() == Some(kind))
        .filter_map(|p| p["serial"].as_str())
        .collect();
    bkpt_debug_runtime::flash::canonical_probe_serial(requested, serials)
        .map_err(anyhow::Error::msg)
}

fn capture_serial(kind: &str, configured: &str, hardware: Option<&bkpt_debug_runtime::config::Hardware>, probes: &Value) -> Result<(String, bool)> {
    let setup = hardware.filter(|hw| !hw.serial.trim().is_empty() && !hw.serial.eq_ignore_ascii_case("auto"));
    let serial = if configured.is_empty() {
        &setup.filter(|hw| hw.probe_kind.eq_ignore_ascii_case(kind))
            .with_context(|| format!("Choose a {kind} serial in Debug Setup or in the ViewAlyzer config"))?.serial
    } else { configured };
    let serial = resolve_probe_serial(probes, kind, serial)?;
    let same_kind = hardware.is_none_or(|hw| hw.probe_kind.is_empty() || hw.probe_kind.eq_ignore_ascii_case(kind));
    let same_serial = setup.is_none_or(|hw| resolve_probe_serial(probes, kind, &hw.serial).ok().as_ref() == Some(&serial));
    Ok((serial, same_kind && same_serial))
}

fn capture_executable(root: Option<&Path>) -> Result<PathBuf> {
    selected_executable(&super::preferences::path(), root, bkpt_debug_runtime::viewalyzer::installed_cli)
}

/// The project's own choice, then the one for every project, then the installed program.
fn selected_executable(settings: &Path, root: Option<&Path>, installed: impl FnOnce() -> Option<PathBuf>) -> Result<PathBuf> {
    AppSettings::load(settings).map_err(anyhow::Error::msg)?.for_project(root)
        .viewalyzer_path
        .or_else(installed)
        .context("Install ViewAlyzer or choose its executable in Setup under Tools")
}

fn capture_command(executable: &Path, directory: &Path, arguments: Vec<String>) -> CommandSpec {
    let mut environment = execution::base_environment();
    for key in ["PATH", "VIEWALYZER_STATE_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
        "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
        if let Ok(value) = std::env::var(key) { environment.insert(key.into(), value); }
    }
    CommandSpec { executable: executable.into(), directory: directory.into(), arguments, environment }
}

fn freeze_config(config: &Path, frozen: &Path, reset_board: Option<bool>) -> Result<()> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    fs::File::open(config)?.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "Capture configuration exceeds 1 MiB");
    let mut value: Value = serde_json::from_slice(&bytes)?;
    if let Some(reset) = reset_board {
        value.as_object_mut().context("Capture config must be an object")?.insert("no-reset".into(), Value::Bool(!reset));
    }
    for field in ["elf", "map"] {
        if let Some(path) = value[field].as_str().filter(|s| !s.is_empty() && Path::new(s).is_relative()) {
            let path = config.parent().context("Capture config needs a parent directory")?.join(path);
            value[field] = serde_json::to_value(path)?;
        }
    }
    fs::write(frozen, serde_json::to_vec(&value)?)?;
    Ok(())
}

fn run_capture(
    worker: &Path,
    executable: &Path,
    root: &Path,
    regular: Option<&RegularCapture>,
    debug: Option<debug_feed::DebugSession>,
    scratch: &tempfile::TempDir,
    demand:live_timeline::Demand,
    cancelled: Arc<AtomicBool>,
    mut tx: SenderToChart,
    started: impl FnOnce(),
) -> Result<(Option<PathBuf>, Option<String>)> {
    let config = regular.map(|capture| capture.config.as_path());
    let mut elf = regular.and_then(|capture| capture.elf.as_deref()).filter(|path| path.is_file());
    let frozen = scratch.path().join("capture.vacf");
    if let Some(config) = config { freeze_config(config, &frozen, regular.and_then(|r| r.reset_board))?; }
    let stop = scratch.path().join("stop");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let archive = debug.as_ref().and_then(|s| s.archive.clone());
    let capture_id = archive.as_ref().map(|a| a.capture_id()).unwrap_or_else(uuid::Uuid::new_v4);
    let folder = archive.as_ref().map(|a| a.folder()).unwrap_or_else(|| root.join(".va").join("trace"));
    let mut preview_warning = None;
    let timeline=live_timeline::Preview::start(scratch.path(),demand)?;
    let mut run = |arguments: Vec<String>,
                   timeout,
                   mut ready: Option<Box<dyn FnOnce()>>|
     -> Result<(execution::RunResult, String, String)> {
        let output = Arc::new(Mutex::new(OutputBuffer::new(if ready.is_some() {
            8 * 1024 * 1024
        } else {
            256 * 1024
        })?));
        let spec = capture_command(executable, config.and_then(Path::parent).unwrap_or(root), arguments);
        let live = ready.is_some();
        let mut decoder = Decoder::default();
        if live {decoder.stop_artifact=archive.clone();}
        let mut display_error = None;
        let result = runtime.block_on(async {
            let task = execution::run(
                worker,
                spec,
                RunControl {
                    cancelled: cancelled.clone(),
                    output: output.clone(),
                    timeout,
                },
            );
            tokio::pin!(task);
            if !live {
                return task.await;
            }
            loop {
                let finished = tokio::select! {
                    result = &mut task => Some(result),
                    _ = tokio::time::sleep(Duration::from_millis(16)) => None,
                };
                let (chunks, dropped) = {
                    let mut output = output.lock().unwrap_or_else(|p| p.into_inner());
                    (output.take_chunks(), output.dropped_bytes)
                };
                let (control, data): (Vec<_>, Vec<_>) =
                    chunks.into_iter().partition(|c| c.stream == Stream::Stdout);
                decoder.read(control)?;
                if let Some(frame)=timeline.take(){decoder.timeline(frame);}
                if display_error.is_none() {
                    let update = if dropped > 0 {
                        Err(anyhow::anyhow!(
                            "Live preview exceeded its bounded buffer ({dropped} bytes lost)"
                        ))
                    } else {
                        decoder.deliver(data, &mut tx)
                    };
                    if let Err(error) = update {
                        display_error = Some(error);
                    }
                }
                if decoder.recording
                    && let Some(notify) = ready.take()
                {
                    notify();
                }
                if let Some(result) = finished {
                    if display_error.is_none() {
                        display_error = decoder.finish(&mut tx).await.err();
                    }
                    return result;
                }
            }
        })?;
        if live {
            preview_warning = display_error.map(|e| format!("{e:#}"));
            return Ok((result, decoder.report, decoder.diagnostic));
        }
        let retained = output.lock().unwrap_or_else(|p| p.into_inner());
        let stream = |which| {
            let bytes: Vec<_> = retained
                .chunks()
                .iter()
                .filter(|c| c.stream == which)
                .flat_map(|c| c.bytes.iter().copied())
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        Ok((result, stream(Stream::Stdout), stream(Stream::Stderr)))
    };
    let args = |verb: &str| {
        vec![
            "--headless".into(),
            verb.into(),
            "--config".into(),
            frozen.to_string_lossy().into_owned(),
        ]
    };
    let mut feed = debug.map(debug_feed::Feed::listen).transpose()?;
    let (mut args, lease) = if let Some(feed) = &feed {
        (vec!["--headless".into(), "capture".into(), "--debug-input".into(), feed.endpoint.clone(), "--debug-metadata".into(), "--elf".into(), feed.elf.to_string_lossy().into_owned()], None)
    } else {
    let (check, stdout, stderr) = run(args("config"), Duration::from_secs(30), None)?;
    ensure!(
        check.succeeded(),
        "ViewAlyzer could not read {}: {} {}",
        config.unwrap_or(root).display(),
        stdout.trim(),
        stderr.trim()
    );
    let info: Value =
        serde_json::from_str(stdout.trim()).context("Invalid ViewAlyzer config reply")?;
    ensure!(info["capture_error"].is_null(), "{}", info["capture_error"]);
    let mut args = args("capture");
    let spec = info["probe_spec"]
        .as_str()
        .context("Missing ViewAlyzer probe selection")?;
    let lease = if spec.is_empty() {
        None
    } else {
        let (kind, serial) = spec
            .split_once(':')
            .context("Invalid ViewAlyzer probe selection")?;
        let hardware = if serial.is_empty() || elf.is_some() {
            Some(configuration::load_workspace(root, None)?.local.hardware)
        } else {
            None
        };
        let (found, stdout, stderr) = run(
            vec!["--headless".into(), "probes".into()],
            Duration::from_secs(30),
            None,
        )?;
        ensure!(
            found.succeeded(),
            "Could not enumerate {kind} probes: {stderr}"
        );
        let probes: Value = serde_json::from_str(stdout.trim())?;
        let (serial, same_probe) = capture_serial(kind, serial, hardware.as_ref(), &probes)?;
        if !same_probe { elf = None; }
        args.extend([format!("--{kind}-serial"), serial.clone()]);
        Some(
            reserve_streaming_probe(kind, &serial, ProbeClient::ViewAlyzer)
                .map_err(anyhow::Error::msg)?,
        )
    };
    if let Some(elf) = elf {
        args.extend(["--elf".into(), elf.to_string_lossy().into_owned()]);
    }
    (args, lease)
    };
    ensure!(!stop.exists(), "Capture stopped before acquisition");
    fs::create_dir_all(&folder)?;
    let output = folder.join(format!("capture-{capture_id}.vadb"));
    args.extend([
        "--stream".into(),
        "--stream-batches".into(),
        "--timeline-control".into(),
        scratch.path().to_string_lossy().into_owned(),
        "--output".into(),
        output.to_string_lossy().into_owned(),
        "--stop-file".into(),
        stop.to_string_lossy().into_owned(),
    ]);
    let result = run(args, Duration::MAX, Some(Box::new(started)));
    if result
        .as_ref()
        .is_ok_and(|(r, _, _)| r.cleanup == Cleanup::Failed)
    {
        if let Some(lease) = lease {
            lease.into_iter().for_each(retain_unconfirmed_probe);
        }
        anyhow::bail!("Capture process cleanup could not be confirmed");
    }
    let feed_error = feed.as_mut().and_then(|feed| feed.finish().err());
    let (result, stdout, stderr) = result?;
    let report = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .last();
    if !result.succeeded() {
        let retained = if output.is_file() { format!(" Recording retained at {}.", output.display()) } else { String::new() };
        if let Some(error) = feed_error { anyhow::bail!("{error:#}{retained}"); }
        if report.as_ref().is_some_and(|r| r["error"] == "empty_capture")
            && let Some(feed) = feed.as_ref().filter(|f| f.ended_by_debugger.load(Ordering::Acquire)) {
            let message = if feed.waiting_for_first_checkpoint.load(Ordering::Acquire) { "Stopped before the first metadata checkpoint." } else { "Stopped before the first trace event." };
            return Ok((None, Some(message.into())));
        }
        let message = report.as_ref().and_then(|r| r["message"].as_str())
            .or_else(|| stderr.lines().rfind(|line| !line.trim().is_empty()))
            .or_else(|| stdout.lines().rfind(|line| !line.trim().is_empty()));
        anyhow::bail!("{}{retained}", message.map(str::to_owned).unwrap_or_else(|| format!("ViewAlyzer exited with {:?}.", result.status)));
    }
    let path = report
        .as_ref()
        .and_then(|r| r["path"].as_str())
        .map(PathBuf::from)
        .context("ViewAlyzer did not report a finalized recording")?;
    ensure!(
        path.is_file(),
        "The reported recording does not exist: {}",
        path.display()
    );
    if let Some(error) = feed_error {
        preview_warning = Some(format!("Debugger feed interrupted: {error:#}"));
    }
    Ok((Some(path), preview_warning))
}
