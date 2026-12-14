// SPDX-License-Identifier: GPL-3.0-or-later
//! Bind one installed engine to a project's native recording views.
use super::{CaptureControls, ShowTimeline, ShowTraces, connection::Attachment};
use bkpt_debug_runtime::app_settings::AppSettings;
use futures::{FutureExt, StreamExt, channel::mpsc};
use gpui::{prelude::*, *};
use std::{path::PathBuf, sync::Arc};
use va_view_session::{
    RecordingSource,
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

impl CaptureControls {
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
                    let binary=AppSettings::load(&super::super::preferences::path())?.for_project(root.as_deref()).viewalyzer_path.ok_or("Choose ViewAlyzer in Setup under Tools")?;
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
