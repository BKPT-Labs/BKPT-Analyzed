// SPDX-License-Identifier: GPL-3.0-or-later
//! Bind one installed engine to a project's native recording views.
use super::{CaptureControls, ShowLog, ShowTimeline, ShowTraces, connection::Attachment};
use anyhow::{Context as _, ensure};
use futures::{FutureExt, StreamExt, channel::mpsc};
use gpui::{prelude::*, *};
use std::{path::{Path, PathBuf}, sync::Arc, time::Duration};
use util::command::{Command as Process, Stdio, new_command};
use va_view_session::{
    LogLevel, LogLine, RecordingSource,
    wire::{Command, Data},
};

async fn catalog(
    engine: &Attachment,
) -> Result<
    (
        Data,
        String,
        Vec<va_view_session::wire::Lane>,
        Vec<va_view_session::wire::Channel>,
    ),
    String,
> {
    let opened = engine.opened().await?;
    let mut lanes = Vec::new();
    let mut os = String::new();
    let mut channels = Vec::new();
    loop {
        let Data::Lanes {
            lanes: page,
            next,
            os: platform,
        } = engine
            .query(Command::Lanes {
                offset: lanes.len(),
            })
            .await?
        else {
            return Err("Expected ViewAlyzer lanes".into());
        };
        if lanes.is_empty() {
            os = platform;
        }
        lanes.extend(page);
        if next.is_none() {
            break;
        }
        if next != Some(lanes.len()) {
            return Err("Invalid lane page".into());
        }
    }
    loop {
        let Data::Channels {
            channels: page,
            next,
        } = engine
            .query(Command::Channels {
                offset: channels.len(),
            })
            .await?
        else {
            return Err("Expected ViewAlyzer channels".into());
        };
        channels.extend(page);
        if next.is_none() {
            break;
        }
        if next != Some(channels.len()) {
            return Err("Invalid channel page".into());
        }
    }
    Ok((opened, os, lanes, channels))
}

/// What the ViewAlyzer app can do with the recording in these views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppState {
    Ready,
    /// The app was asked for a moment ago and its window is on the way.
    Starting,
    /// The file is complete once the recording has stopped and been saved.
    Unsaved,
}

/// The start a double-click on the recording makes: same argument, same folder.
fn app_command(app: &Path, recording: &Path) -> Process {
    let mut command = new_command(app);
    command.arg(recording).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(folder) = recording.parent() {
        command.current_dir(folder);
    }
    command
}

/// The app runs on its own. Neither program closes with the other.
async fn start_app(selected: PathBuf, recording: PathBuf, settle: impl Future<Output = ()>) -> anyhow::Result<()> {
    let app = bkpt_debug_runtime::viewalyzer::app(&selected).with_context(|| {
        format!("No ViewAlyzer app belongs to {}. Choose a complete ViewAlyzer installation in Setup under Tools", selected.display())
    })?;
    ensure!(recording.is_file(), "{} is no longer there", recording.display());
    let mut child = app_command(&app, &recording).spawn().with_context(|| format!("Could not start {}", app.display()))?;
    let ended = child.status().fuse();
    let settle = settle.fuse();
    futures::pin_mut!(ended, settle);
    futures::select_biased! {
        status = ended => {
            let status = status?;
            ensure!(status.success(), "ViewAlyzer closed right after it started ({status})");
        }
        () = settle => {}
    }
    Ok(())
}

impl CaptureControls {
    /// `None` while these views hold nothing the app could open.
    pub(super) fn app_state(&self, cx: &App) -> Option<AppState> {
        if self.session.read(cx).recording().is_some() {
            return Some(if self.app_start.is_some() { AppState::Starting } else { AppState::Ready });
        }
        let opening = self.recording_task.is_some() && !self.failed;
        (self.stop_file.is_some() || opening).then_some(AppState::Unsaved)
    }

    /// Open the recording in these views in the ViewAlyzer app. `log` is the one
    /// the engineer sees, which can belong to another core.
    pub(super) fn open_in_app(
        &mut self,
        log: Entity<super::LogStore>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        if self.app_start.is_some() {
            return;
        }
        let Some(recording) = self.session.read(cx).recording().map(|s| dunce::simplified(&s.path).to_owned()) else {
            return;
        };
        let root = self.root.clone();
        // Long enough to hear of a program that cannot start, and for its window
        // to appear before the button takes another click.
        let settle = cx.background_executor().timer(Duration::from_secs(3));
        self.app_start = Some(cx.spawn(async move |this, cx| {
            let started = cx.background_spawn(async move {
                start_app(super::capture_executable(root.as_deref())?, recording, settle).await
            }).await;
            let _ = this.update(cx, |c, cx| {
                c.app_start = None;
                if let Err(error) = started {
                    log.update(cx, |log, cx| {
                        log.append(false, LogLine::system(LogLevel::Error, &format!("{error:#}")));
                        cx.notify();
                    });
                    cx.emit(ShowLog(window));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn choose_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open ViewAlyzer recording (.vadb)".into()),
        });
        cx.spawn(async move |this, cx| {
            let Some(path) = choose
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|mut v| v.pop())
            else {
                return;
            };
            let _ = this.update(cx, |c, cx| c.open_recording(path, Some(handle), cx));
        })
        .detach();
    }

    /// `window` shows Traces and Timeline; `None` reveals nothing.
    pub(crate) fn open_recording(
        &mut self,
        path: PathBuf,
        window: Option<AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        if self.stop_file.is_some() {
            self.message = "Stop capture before opening a recording".into();
            cx.notify();
            return;
        }
        self.recording_task = None;
        self.session.update(cx, |chart, cx| chart.reset(cx));
        self.replay_focus=None;
        self.message = format!("Opening {}", path.display());
        self.failed = false;
        if let Some(window) = window {
            cx.emit(ShowTraces(window));
            cx.emit(ShowTimeline(window));
        }
        self.attach_recording(path, false, cx);
    }
    pub(super) fn attach_recording(
        &mut self,
        path: PathBuf,
        finalized: bool,
        cx: &mut Context<Self>,
    ) {
        let root = self.root.clone();
        self.recording_task=Some(cx.spawn(async move |this,cx|{
            let result:Result<(),String>=async {
                let requested=path.clone();
                let (engine,(opened,os,lanes,channels))=cx.background_spawn(async move{
                    let binary = super::capture_executable(root.as_deref()).map_err(|e| e.to_string())?;
                    let engine=Attachment::join(&binary,&path)?;
                    let data=catalog(&engine).await?;
                    Ok::<_,String>((engine,data))
                }).await?;
                let (send,mut receive)=mpsc::unbounded();
                let source=Arc::new(RecordingSource::new(opened,os,lanes,channels,move|q|{let _=send.unbounded_send(q);})?);
                this.update(cx,|c,cx|{if !finalized{c.message=format!("Opened {}",source.path.display());}c.session.update(cx,|chart,cx|if finalized{chart.open_finalized_capture(source.clone(),cx)}else{chart.open_recording(source.clone(),cx)});
                    if let Some((_,range))=c.replay_focus.as_ref().filter(|(p,_)|p==&requested){c.session.update(cx,|chart,cx|chart.focus_recorded_halt(*range,cx));}
                    cx.notify();}).map_err(|e|e.to_string())?;
                let stopped=engine.stopped().fuse();
                futures::pin_mut!(stopped);
                let mut jobs=futures::stream::FuturesUnordered::new();
                let mut current=std::collections::HashMap::<va_view_session::QuerySlot,(Command,futures::future::AbortHandle)>::new();
                loop {
                    futures::select_biased!{
                        reason=stopped=>{source.stop(reason.clone());return Err(reason);},
                        demand=receive.next().fuse()=> {
                            let Some(command)=demand else{return Ok(())};
                            let Some(slot)=va_view_session::query_slot(&command) else{continue};
                            let (handle,registration)=futures::future::AbortHandle::new_pair();
                            if let Some((_,previous))=current.insert(slot.clone(),(command.clone(),handle)){previous.abort();}
                            let engine=engine.clone();
                            jobs.push(futures::future::Abortable::new(async move{
                                let result=engine.query(command.clone()).await;
                                (slot,command,result)
                            },registration));
                        }
                        response=jobs.select_next_some()=> {
                            if let Ok((slot,command,result))=response{
                                if !current.get(&slot).is_some_and(|(active,_)|active==&command){continue;}
                                current.remove(&slot);
                                this.update(cx,|c,cx|c.session.update(cx,|chart,cx|chart.recording_result(command,result,cx)))
                                    .map_err(|e|e.to_string())?;
                            }
                        }
                    }
                }
            }.await;
            if let Err(e)=result{let _=this.update(cx,|c,cx|{c.message=e;c.failed=true;c.session.update(cx,|_,cx|cx.notify());cx.notify();});}
        }));
        cx.notify();
    }

    pub(crate) fn agent_query(
        &self, role: Option<String>, query: crate::TraceQuery, cx: &App,
    ) -> Result<Task<Result<String, String>>, String> {
        use crate::TraceQuery;
        if self.stop_file.is_some() { return Err("Finish the recording before querying its archive. Use status for the current fault drain.".into()); }
        let path = self.session.read(cx).recording().map(|s| s.path.clone())
            .ok_or_else(|| if self.failed { self.message.clone() } else { "Wait for the saved recording to open before querying it".into() })?;
        let root = self.root.clone();
        Ok(cx.background_spawn(async move {
            let binary = super::capture_executable(root.as_deref()).map_err(|e| e.to_string())?;
            let engine = Attachment::join(&binary, &path)?;
            let Data::Opened { events, start_ns, end_ns, .. } = engine.opened().await? else { return Err("Expected an opened recording".into()); };
            let command = match query {
                TraceQuery::Tasks { offset } => Command::Lanes { offset },
                TraceQuery::Channels { offset } => Command::Channels { offset },
                TraceQuery::Statistics { channel } => Command::Summary { channel, start_ns, end_ns, bins: 16 },
            };
            let data = engine.query(command).await?;
            let reply = serde_json::json!({"core_role":role, "recording":path, "events":events, "range_ns":[start_ns,end_ns], "result":data}).to_string();
            if reply.len() > 65536 { return Err("Trace catalog page exceeds the agent reply budget".into()); }
            Ok(reply)
        }))
    }

    pub(crate) fn recording_status(&self, cx: &App) -> Option<super::RecordingStatus> {
        let source = self.session.read(cx).recording()?;
        Some(super::RecordingStatus {
            path: source.path.clone(),
            events: source.events,
            range: source.bounds,
            pending: source.busy(),
            error: source.status().or_else(|| self.failed.then(|| self.message.clone())),
        })
    }

    #[cfg(feature = "automation")]
    pub(crate) fn recording_snapshot(&self, cx: &App) -> serde_json::Value {
        use serde_json::json;
        let chart = self.session.read(cx);
        let (Some(s), Some(status)) = (chart.recording(), self.recording_status(cx)) else {
            return json!({"pending":!self.failed,"error":self.failed.then_some(&self.message)});
        };
        let (cells, events, complete, range) = s.timeline_state();
        json!({"source_path":status.path,"source_events":status.events,"source_range":status.range,"view":chart.view(),
            "pending":status.pending,"error":status.error,"summary_cells":cells,"window_range":range,"window_events":events,"events_complete":complete,
            "cursor_ns":chart.cursor(),"painted":s.timeline_paint().map(|(view,summary,cursor)|json!({"view":view,"summary":summary,"cursor_ns":cursor})),
            "trace_painted":s.trace_paint().map(|(view,cursor,sample)|json!({"view":view,"cursor_ns":cursor,
                "sample":sample.map(|(channel,t_ns,value)|json!({"channel":channel,"t_ns":t_ns,"value":value}))}))})
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::{AppState, app_command, start_app};
    use crate::viewalyzer_capture::{CaptureControls, selected_executable};
    use bkpt_debug_runtime::app_settings::AppSettings;
    use gpui::{AppContext, Context, TestAppContext};
    use std::{path::{Path, PathBuf}, sync::Arc};
    use va_view_session::{RecordingSource, wire::Data};

    /// Show a saved recording the way the finished `attach_recording` does.
    pub(in crate::viewalyzer_capture) fn show(capture: &CaptureControls, path: &str, cx: &mut Context<CaptureControls>) {
        let opened = Data::Opened {
            path: path.into(), events: 1, start_ns: 0, end_ns: 10, disk_backed: false, settings: Default::default(),
        };
        let source = Arc::new(RecordingSource::new(opened, String::new(), Vec::new(), Vec::new(), |_| {}).unwrap());
        capture.session.update(cx, |chart, cx| chart.open_recording(source, cx));
    }

    #[gpui::test]
    fn only_a_saved_recording_can_go_to_the_app(cx: &mut TestAppContext) {
        let capture = cx.new(CaptureControls::new);
        capture.update(cx, |c, cx| {
            assert_eq!(c.app_state(cx), None);
            c.stop_file = Some("recording".into());
            assert_eq!(c.app_state(cx), Some(AppState::Unsaved));
            c.finalizing = true;
            assert_eq!(c.app_state(cx), Some(AppState::Unsaved));
            // Saved, and the views are opening the file.
            (c.stop_file, c.finalizing) = (None, false);
            c.recording_task = Some(gpui::Task::ready(()));
            assert_eq!(c.app_state(cx), Some(AppState::Unsaved));
            show(c, "saved.vadb", cx);
            assert_eq!(c.app_state(cx), Some(AppState::Ready));
            // A second click of a double-click starts no second app.
            c.app_start = Some(gpui::Task::ready(()));
            assert_eq!(c.app_state(cx), Some(AppState::Starting));
            c.app_start = None;
            // The views could not open the file, so there is nothing to hand over.
            c.session.update(cx, |chart, cx| chart.reset(cx));
            c.failed = true;
            assert_eq!(c.app_state(cx), None);
        });
    }

    #[test]
    fn the_app_gets_the_recording_like_a_double_click_on_the_file() {
        let recording = Path::new("traces").join("run 1").join("capture.vadb");
        let command = app_command(Path::new("viewalyzer"), &recording);
        assert_eq!(command.get_program(), "viewalyzer");
        assert_eq!(command.get_args().collect::<Vec<_>>(), [recording.as_os_str()]);
    }

    #[gpui::test]
    async fn a_missing_app_or_recording_is_named(_: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let program = |stem: &str| folder.path().join(format!("{stem}{}", std::env::consts::EXE_SUFFIX));
        let recording = folder.path().join("capture.vadb");
        let start = |selected: PathBuf| start_app(selected, recording.clone(), std::future::ready(()));
        let error = start(program("viewalyzer-cli")).await.unwrap_err().to_string();
        assert!(error.contains("viewalyzer-cli") && error.contains("Setup"), "{error}");
        let error = start(std::env::current_exe().unwrap()).await.unwrap_err().to_string();
        assert!(error.contains("capture.vadb"), "{error}");
    }

    #[test]
    fn the_program_chosen_in_setup_comes_before_the_installed_one() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        let (project, other, settings) = (at("project"), at("other"), at("settings.json"));
        let (general, own, installed) = (at("general"), at("own"), at("installed"));
        let program = |root: &Path| selected_executable(&settings, Some(root), || Some(installed.clone())).unwrap();
        assert_eq!(program(&project), installed);

        let mut saved = AppSettings { viewalyzer_path: Some(general.clone()), ..Default::default() };
        let save = |saved: &AppSettings| std::fs::write(&settings, serde_json::to_vec(saved).unwrap()).unwrap();
        save(&saved);
        assert_eq!(program(&project), general);

        // A project's choice counts once the user has accepted it on this computer.
        let file = bkpt_build::settings::path(&project);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let tools = serde_json::json!({"debug": {"tools": {"paths": {"viewalyzerPath": own}}}});
        std::fs::write(&file, serde_json::to_vec(&tools).unwrap()).unwrap();
        assert_eq!(program(&project), general);
        saved = saved.load_project_tools(Some(&project));
        saved.trusted_tools.insert(AppSettings::project_key(&project), saved.project_tool_versions.clone());
        save(&saved);
        assert_eq!(program(&project), own);
        assert_eq!(program(&other), general);
        // Nothing chosen and nothing installed is said, not guessed.
        let missing = selected_executable(&at("none.json"), None, || None).unwrap_err();
        assert!(missing.to_string().contains("Setup"), "{missing}");
    }
}
