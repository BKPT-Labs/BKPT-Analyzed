// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable stop references live alongside the recording in Toolkit's session artifacts.
use super::CaptureControls;
use anyhow::{Context as _, Result, ensure};
use futures::{FutureExt, channel::oneshot, future::Shared};
use gpui::{prelude::*, *};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stop {
    session: PathBuf,
    core: String,
    id: u64,
}
impl From<(PathBuf, String, u64)> for Stop {
    fn from((session, core, id): (PathBuf, String, u64)) -> Self {
        let session = if session.file_name().is_some_and(|name| name == "session.sqlite") {
            session.parent().unwrap_or(&session).to_owned()
        } else { session };
        Self { session, core, id }
    }
}
fn folder(session: &Path) -> PathBuf {
    session.join("artifacts").join("viewalyzer")
}
impl Stop {
    fn reference(&self) -> PathBuf {
        let core: String = self
            .core
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        folder(&self.session)
            .join(format!("core-{core}"))
            .join(format!("stop-{}.json", self.id))
    }
    fn boundary(&self) -> Result<Option<Boundary>> {
        let file = match fs::File::open(self.reference()) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            file.metadata()?.len() <= 4096,
            "Invalid debugger stop reference"
        );
        Ok(Some(serde_json::from_reader(file.take(4096))?))
    }

    async fn read(&self, archives: Vec<ArchiveFinalization>) -> Result<Option<(PathBuf, Boundary)>> {
        let mut boundary = self.boundary()?;
        for archive in archives {
            let writer = &archive.writer;
            if writer.core != self.core
                || boundary.as_ref().is_some_and(|b| b.capture != writer.capture)
                || (writer.session != self.session
                    && writer.session.canonicalize().ok().zip(self.session.canonicalize().ok())
                        .is_none_or(|(writer, selected)| writer != selected))
            {
                continue;
            }
            let result = archive.finished.await;
            boundary = self.boundary()?;
            if boundary.is_none()
                && let Some((id, cause)) = writer.failed_reference.get()
                && *id == self.id
            {
                anyhow::bail!("Could not save the ViewAlyzer reference for debugger stop {id}: {cause}");
            }
            if boundary.as_ref().is_some_and(|b| b.capture == writer.capture) {
                result.context("The ViewAlyzer capture closed before finalization")?
                    .map_err(anyhow::Error::msg)?;
                break;
            }
        }
        let Some(boundary) = boundary else { return Ok(None) };
        let capture = folder(&self.session).join(format!("capture-{}.vadb", boundary.capture));
        Ok(Some((
            capture
                .canonicalize()
                .with_context(|| format!("The ViewAlyzer trace for this stop is unavailable: {}", capture.display()))?,
            boundary,
        )))
    }
}

#[derive(Serialize, Deserialize)]
struct Boundary {
    capture: Uuid,
    offset: u64,
    events: usize,
    range: Option<(i64, i64)>,
}
#[derive(Clone)]
pub(crate) struct Writer {
    session: PathBuf,
    core: String,
    capture: Uuid,
    failed_reference: Arc<OnceLock<(u64, String)>>,
}
#[derive(Clone)]
pub(super) struct ArchiveFinalization {
    writer: Writer,
    finished: Shared<oneshot::Receiver<Result<(), String>>>,
}
impl Writer {
    pub(super) fn new(session: PathBuf, core: String, capture: Uuid) -> Self {
        Self {
            session,
            core,
            capture,
            failed_reference: Default::default(),
        }
    }
    pub(super) fn folder(&self) -> PathBuf {
        folder(&self.session)
    }
    pub(super) fn capture_id(&self) -> Uuid {
        self.capture
    }
    pub(super) fn pending(&self) -> (ArchiveFinalization, oneshot::Sender<Result<(), String>>) {
        let (send, receive) = oneshot::channel();
        (ArchiveFinalization { writer: self.clone(), finished: receive.shared() }, send)
    }
    pub(crate) fn write(
        &self,
        id: u64,
        offset: u64,
        events: usize,
        range: Option<(i64, i64)>,
    ) -> Result<()> {
        let dest = Stop {
            session: self.session.clone(),
            core: self.core.clone(),
            id,
        }
        .reference();
        self.persist(&dest, Boundary { capture: self.capture, offset, events, range })
            .inspect_err(|error| {
                self.failed_reference.get_or_init(|| (id, format!("{error:#}")));
            })
    }

    fn persist(&self, dest: &Path, boundary: Boundary) -> Result<()> {
        let parent = dest.parent().context("Missing stop reference directory")?;
        fs::create_dir_all(parent)?;
        let file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(file.as_file(), &boundary)?;
        file.persist(dest)?;
        Ok(())
    }
}

impl CaptureControls {
    pub(super) fn select_recorded_halt(
        &mut self,
        stop: Option<Stop>,
        archives: Vec<ArchiveFinalization>,
        cx: &mut Context<Self>,
    ) {
        self.replay_task = None;
        self.replay_focus = None;
        let changed_source = self.replay_stop.as_ref().zip(stop.as_ref())
            .is_none_or(|(old, new)| old.session != new.session || old.core != new.core);
        if changed_source {
            self.recording_task = None;
            self.session.update(cx, |chart, cx| chart.reset(cx));
        }
        self.replay_stop = stop.clone();
        let Some(stop) = stop else {
            self.message.clear();
            self.failed = false;
            cx.notify();
            return;
        };
        self.failed = false;
        self.message = "Opening trace for the selected debugger stop".into();
        cx.notify();
        self.replay_task = Some(cx.spawn(async move |this, cx| {
            let query = stop.clone();
            let result = cx.background_spawn(async move { query.read(archives).await }).await;
            let _ = this.update(cx, |c, cx| {
                if c.replay_stop.as_ref() != Some(&stop) || c.stop_file.is_some() {
                    return;
                }
                match result {
                    Ok(Some((
                        path,
                        Boundary {
                            range: Some(range), ..
                        },
                    ))) => {
                        let loaded = c
                            .session
                            .read(cx)
                            .recording()
                            .is_some_and(|source| source.path == path);
                        if !loaded {
                            c.open_recording(path.clone(), None, cx);
                        }
                        c.replay_focus = Some((path, range));
                        if loaded {
                            c.message = format!("Viewing trace for debugger stop {}", stop.id);
                            c.session
                                .update(cx, |chart, cx| chart.focus_recorded_halt(range, cx));
                        }
                    }
                    Ok(_) => {
                        c.recording_task = None;
                        c.session.update(cx, |chart, cx| chart.reset(cx));
                        c.message = "No ViewAlyzer events at this debugger stop".into();
                    }
                    Err(error) => {
                        c.recording_task = None;
                        c.session.update(cx, |chart, cx| chart.reset(cx));
                        c.message = error.to_string();
                        c.failed = true;
                    }
                }
                cx.notify();
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::{CaptureControls, Stop, Writer};
    use futures::FutureExt;
    use gpui::{AppContext, TestAppContext};
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn first_read_waits_for_its_durable_archive_and_late_boundary() {
        let session = tempfile::tempdir().unwrap();
        let writer = Writer::new(session.path().to_owned(), "endpoint-a".into(), Uuid::new_v4());
        let stop = Stop::from((session.path().join("session.sqlite"), writer.core.clone(), 4));
        let (archive, finish) = writer.pending();
        let mut read = Box::pin(stop.read(vec![archive]));
        assert!(read.as_mut().now_or_never().is_none());
        writer.write(4, 5, 1, Some((3, 9))).unwrap();
        assert!(read.as_mut().now_or_never().is_none());
        let path = writer.folder().join(format!("capture-{}.vadb", writer.capture));
        fs::write(&path, b"published").unwrap();
        finish.send(Ok(())).unwrap();
        let (file, boundary) = read.now_or_never().unwrap().unwrap().unwrap();
        assert_eq!(file, path.canonicalize().unwrap());
        assert_eq!(boundary.range, Some((3, 9)));
    }

    #[gpui::test]
    fn following_a_recorded_stop_keeps_the_active_debug_timeline(cx: &mut TestAppContext) {
        use crate::viewalyzer_capture::{ShowTimeline, ShowTraces};
        use bkpt_debug_ui::{DebugWorkspace, PanelKind};
        use std::{cell::RefCell, rc::Rc};

        let session = tempfile::tempdir().unwrap();
        let writer = Writer::new(session.path().to_owned(), "worker".into(), Uuid::new_v4());
        writer.write(4, 10, 1, Some((2, 8))).unwrap();
        let (archive, publish) = writer.pending();
        let window = cx.add_window(|_, _| gpui::Empty).into();
        let capture = cx.new(CaptureControls::new);
        let revealed = Rc::new(RefCell::new(Vec::new()));
        let dock = cx.new(|cx| {
            let traces = revealed.clone();
            cx.subscribe(&capture, move |dock: &mut DebugWorkspace, _, _: &ShowTraces, cx| {
                traces.borrow_mut().push(PanelKind::ViewAlyzerTraces);
                dock.reveal_panel(PanelKind::ViewAlyzerTraces, cx);
            }).detach();
            let timeline = revealed.clone();
            cx.subscribe(&capture, move |dock, _, _: &ShowTimeline, cx| {
                timeline.borrow_mut().push(PanelKind::ViewAlyzerTimeline);
                dock.reveal_panel(PanelKind::ViewAlyzerTimeline, cx);
            }).detach();
            DebugWorkspace::new()
        });
        let stop = Stop::from((writer.session.clone(), writer.core.clone(), 4));
        capture.update(cx, |c, cx| c.select_recorded_halt(Some(stop), vec![archive], cx));
        cx.run_until_parked();
        dock.update(cx, |dock, cx| dock.reveal_panel(PanelKind::DebugTimeline, cx));
        let path = writer.folder().join(format!("capture-{}.vadb", writer.capture));
        fs::write(&path, b"").unwrap();
        publish.send(Ok(())).unwrap();
        cx.run_until_parked();
        capture.read_with(cx, |c, _| {
            assert_eq!(c.replay_focus, Some((path.canonicalize().unwrap(), (2, 8))));
        });
        assert!(revealed.borrow().is_empty(), "{:?}", revealed.borrow());
        assert!(dock.read_with(cx, |dock, _| dock.panel_is_active(PanelKind::DebugTimeline)));

        capture.update(cx, |c, cx| c.open_recording(path, Some(window), cx));
        cx.run_until_parked();
        assert_eq!(*revealed.borrow(), [PanelKind::ViewAlyzerTraces, PanelKind::ViewAlyzerTimeline]);
    }

    #[test]
    fn missing_corrupt_and_failed_archives_are_distinct_from_unrelated_writers() {
        let session = tempfile::tempdir().unwrap();
        let peer_session = tempfile::tempdir().unwrap();
        let writer = Writer::new(session.path().to_owned(), "a".into(), Uuid::new_v4());
        writer.write(3, 4, 1, Some((1, 2))).unwrap();
        let stop = Stop::from((writer.session.clone(), writer.core.clone(), 3));
        for unrelated in [
            Writer::new(writer.session.clone(), "b".into(), writer.capture),
            Writer::new(peer_session.path().to_owned(), writer.core.clone(), writer.capture),
            Writer::new(writer.session.clone(), writer.core.clone(), Uuid::new_v4()),
        ] {
            let (archive, _finish) = unrelated.pending();
            let error = stop.read(vec![archive]).now_or_never().unwrap().err().unwrap();
            assert!(error.to_string().contains("unavailable"));
        }
        let (archive, finish) = writer.pending();
        let mut read = Box::pin(stop.read(vec![archive]));
        assert!(read.as_mut().now_or_never().is_none());
        finish.send(Err("archive write failed".into())).unwrap();
        assert_eq!(read.now_or_never().unwrap().err().unwrap().to_string(), "archive write failed");
        fs::write(stop.reference(), b"invalid json").unwrap();
        let (archive, _finish) = writer.pending();
        assert!(stop.read(vec![archive]).now_or_never().unwrap().is_err());
    }

    #[gpui::test]
    fn changing_the_replay_stop_discards_the_previous_finalization(cx: &mut TestAppContext) {
        let session = tempfile::tempdir().unwrap();
        let writer = Writer::new(session.path().to_owned(), "worker".into(), Uuid::new_v4());
        writer.write(2, 4, 1, Some((1, 2))).unwrap();
        let (archive, finish) = writer.pending();
        let capture = cx.new(CaptureControls::new);
        let stop = Stop::from((writer.session.clone(), writer.core.clone(), 2));
        capture.update(cx, |c, cx| c.select_recorded_halt(Some(stop), vec![archive], cx));
        cx.run_until_parked();
        let next = Stop::from((writer.session.clone(), "peer".into(), 2));
        capture.update(cx, |c, cx| c.select_recorded_halt(Some(next.clone()), vec![], cx));
        cx.run_until_parked();
        let _ = finish.send(Err("previous capture failed".into()));
        cx.run_until_parked();
        capture.read_with(cx, |c, _| {
            assert_eq!(c.replay_stop.as_ref(), Some(&next));
            assert_eq!(c.message, "No ViewAlyzer events at this debugger stop");
            assert!(!c.failed);
        });
    }

    #[test]
    fn a_failed_reference_write_is_reported_only_for_the_observed_stop() {
        let session = tempfile::tempdir().unwrap();
        let writer = Writer::new(session.path().to_owned(), "a".into(), Uuid::new_v4());
        let stop = Stop::from((writer.session.clone(), writer.core.clone(), 3));
        let other = Stop::from((writer.session.clone(), writer.core.clone(), 4));
        let (archive, finished) = writer.pending();
        let mut read = Box::pin(stop.read(vec![archive.clone()]));
        assert!(read.as_mut().now_or_never().is_none());
        let artifacts = session.path().join("artifacts");
        fs::write(&artifacts, b"blocks the directory").unwrap();
        let error = writer.write(3, 10, 1, Some((1, 2))).unwrap_err();
        fs::remove_file(artifacts).unwrap();
        finished.send(Err(error.to_string())).unwrap();
        let message = read.now_or_never().unwrap().err().unwrap().to_string();
        assert!(message.contains("reference for debugger stop 3"));
        assert!(other.read(vec![archive]).now_or_never().unwrap().unwrap().is_none());
    }

    #[gpui::test]
    fn the_live_toolbar_cancels_replay_while_the_selected_archive_is_finishing(cx: &mut TestAppContext) {
        use crate::viewalyzer_capture::{CaptureSources, CaptureToolbar};
        let session = tempfile::tempdir().unwrap();
        let writer = Writer::new(session.path().to_owned(), "a".into(), Uuid::new_v4());
        writer.write(2, 4, 1, Some((1, 2))).unwrap();
        let (archive, finished) = writer.pending();
        let window = cx.add_window(|_, _| gpui::Empty).into();
        let dock = cx.new(|_| bkpt_debug_ui::DebugWorkspace::new());
        let sources = cx.new(CaptureSources::new);
        let capture = sources.read_with(cx, |s, _| s.settings());
        let stop = Stop::from((writer.session.clone(), writer.core.clone(), 2));
        capture.update(cx, |c, cx| c.select_recorded_halt(Some(stop), vec![archive], cx));
        cx.run_until_parked();
        let _toolbar = cx.new(|cx| CaptureToolbar::new(capture.clone(), None, &sources, None, &dock, window, cx));
        dock.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let _ = finished.send(Err("late result from the previous recording".into()));
        cx.run_until_parked();
        capture.read_with(cx, |c, cx| {
            assert!(c.replay_stop.is_none() && c.replay_focus.is_none());
            assert!(c.session.read(cx).recording().is_none());
            assert!(!c.failed);
        });
    }
}
