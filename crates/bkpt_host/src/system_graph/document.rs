// SPDX-License-Identifier: GPL-3.0-or-later
use super::edit_mode::Restore;
use super::view_file::{self, ViewFile};
use super::*;
use bkpt_system_graph::sidecar::{ChangedOnDisk, digest, ensure_inside, read, replace_sidecar};
use futures::lock::Mutex;
use sha2::{Digest as _, Sha256};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Default)]
pub(super) struct State {
    #[cfg(feature = "automation")]
    file_dialogs: VecDeque<(Picker, Selection)>,
    pub(super) epoch: u64,
    pub(super) opening_workspace: bool,
    key: String,
    session_id: uuid::Uuid,
    source: Option<Source>,
    busy: bool,
    last: Option<Revision>,
    /// View edits and structure edits, in the order they were made.
    history: VecDeque<Step>,
    /// The engineer's view overlay for this graph. Replaced, never mutated,
    /// so a new pointer is exactly a view edit.
    pub(super) view: Arc<ViewFile>,
    /// What the view writer believes is on disk. It lives inside the writer's
    /// lock so two quick edits never see a false conflict.
    view_disk: Arc<Mutex<ViewDisk>>,
    /// The newest write generation of this document's overlay. A debounced
    /// write that finds a newer one leaves the writing to it.
    view_latest: Arc<AtomicU64>,
    /// The sidecar changed underneath. Writes pause until Reload or Overwrite.
    pub(super) view_conflict: bool,
    /// Test points were edited while no graph was open.
    pub(super) graphless: bool,
    /// Label-only points a graph could not take (its sidecar is locked or
    /// full), kept for the next graph that can.
    held_labels: Option<Arc<ViewFile>>,
    /// Writes still waiting for their delay, one per document. Each carries
    /// its own path, so switching graphs or quitting can flush them first.
    view_jobs: Vec<ViewJob>,
    /// Only a local project reads or writes a sidecar on this machine.
    local: bool,
    /// The icons in the graph's icons folder, read off the UI thread when
    /// the graph opens or on request. Nothing reads the disk per render.
    pub(super) icons: Arc<super::icon::IconSet>,
    /// The digest of the links file the picture was drawn with; `None`:
    /// there was none.
    projected_links: Option<String>,
    projection_generation: u64,
    /// The open project folder holding the design, as last looked up; view
    /// file writes must stay inside it.
    project_root: Option<PathBuf>,
    /// The links file changed and the picture is being drawn again, or that
    /// failed: what is shown is from before the change.
    pub(super) projection_stale: bool,
    file_watch: Option<Task<()>>,
    // Unsaved sidecar edits survive an external deletion for this session only.
    // Restoring a different design at the same path must never adopt these edits.
    detached_views: std::collections::HashMap<(PathBuf, String), Arc<ViewFile>>,
    reprojection: Option<Task<()>>,
}

/// What the engine draws the picture from: the design and the links file
/// beside it, whose hand edits it applies.
#[derive(Clone)]
pub(super) struct Projection {
    pub(super) design: Arc<str>,
    pub(super) links: Option<PathBuf>,
}

/// Turns a design into the picture Studio draws: the design engine in the
/// app, a fixed picture in tests, which have no engine.
pub(super) type Projector = fn(Projection) -> futures::future::BoxFuture<'static, Result<Vec<u8>>>;

/// The design engine's `project`, with the hand edits of the links file.
/// Proposed edits are drawn too, marked as proposals.
pub(super) fn engine_projector(projection: Projection) -> futures::future::BoxFuture<'static, Result<Vec<u8>>> {
    use futures::FutureExt as _;
    async move {
        let mut args = vec!["project".to_owned(), "--exploratory".to_owned()];
        if let Some(links) = projection.links.filter(|links| links.is_file()) {
            args.push(format!("--links={}", links.display()));
        }
        super::system_engine(&args, &projection.design).await
    }
    .boxed()
}

/// The digest of the links file now, `None` when there is none.
fn links_digest(links: Option<&Path>) -> Option<String> {
    let path = links?;
    std::fs::read(path).ok().map(|bytes| digest(&bytes))
}

/// One pending write of one document's overlay.
#[derive(Clone)]
struct ViewJob {
    path: PathBuf,
    /// The project folder the view file must be inside; `None` when the
    /// design is outside every open folder, which refuses the write.
    root: Option<PathBuf>,
    graph: String,
    view: Arc<ViewFile>,
    disk: Arc<Mutex<ViewDisk>>,
    latest: Arc<AtomicU64>,
    generation: u64,
}

const VIEW_WRITE_DELAY: std::time::Duration = std::time::Duration::from_millis(400);

/// Where a recording by the agent is kept, as its reply says.
const SAVED: &str = "saved";
const SESSION_ONLY: &str = "kept for this session only";

fn conflict_text(path: &Path) -> String {
    format!(
        "{} changed on disk. Reload it to use that version, or Overwrite to keep the view you have here.",
        view_file::file_name(path)
    )
}

/// Writes the overlay as of the job's generation unless a later one was
/// written first. An empty overlay never creates a file, and an existing
/// file is never deleted. The file is replaced only while it still has the
/// digest Studio last read or wrote; with no sidecar expected, one that
/// appeared meanwhile is a conflict, and an expected one that is gone is too.
async fn write_view(job: ViewJob) -> Result<()> {
    let mut disk = job.disk.lock().await;
    ensure!(!disk.detached, "The design was removed before its view edits were saved");
    if disk.written >= job.generation {
        return Ok(());
    }
    if disk.hash.is_none() && job.view.is_empty() {
        disk.written = job.generation;
        return Ok(());
    }
    let root = job.root.as_deref().ok_or_else(|| {
        anyhow::anyhow!("The design is outside the open project folders, so its view file is not written")
    })?;
    ensure_inside(root, &job.path)?;
    let mut view = (*job.view).clone();
    if view.graph.is_none() {
        view.graph = Some(job.graph.clone());
    }
    let bytes = view_file::to_bytes(&view)?;
    replace_view_file(&job.path, &bytes, disk.hash.as_deref())?;
    disk.hash = Some(digest(&bytes));
    disk.written = job.generation;
    Ok(())
}

fn leaves_writing_to_newer(debounced: bool, latest: u64, generation: u64) -> bool {
    debounced && latest != generation
}

fn replace_view_file(path: &Path, bytes: &[u8], expected: Option<&str>) -> Result<()> {
    replace_sidecar(path, bytes, expected, &conflict_text(path))
}

/// One step of the undo history: the graph and the view overlay together,
/// so graph edits and view edits undo in the order they were made.
#[derive(Clone)]
struct Revision {
    /// `None` while no graph is open: test point edits are undone then too.
    assembly: Option<Arc<Assembly>>,
    view: Arc<ViewFile>,
}

const UNDO_LIMIT: usize = 12;

/// One step of the one ordered history the Undo button walks back: a view
/// edit, or one structure edit of the links file that was written.
enum Step {
    /// With the batch whose diagrams it kept, to open it again when the edit
    /// is undone.
    View(Revision, Option<Restore>),
    Structure(Arc<StructureStep>),
}

/// A structure edit that reached the links file of `design`, as the entries
/// it changed before and after.
pub(super) struct StructureStep {
    pub(super) design: PathBuf,
    pub(super) transaction: bkpt_system_graph::transaction::Transaction,
}

/// What an undo put back: the view file only. The drawing stays the one
/// shown, so an undo never brings back the picture of older hand edits. A
/// structure step is handed back to be undone in the links file.
struct Undone {
    view_changed: bool,
    structure: Option<Arc<StructureStep>>,
    restore: Option<Restore>,
}

#[derive(Default)]
struct ViewDisk {
    /// The digest of the sidecar as last read or written; `None` when Studio
    /// believes there is no sidecar.
    hash: Option<String>,
    written: u64,
    detached: bool,
}

/// A sidecar as read beside a graph. Reading never fails the graph open.
pub(super) struct LoadedView {
    view: Arc<ViewFile>,
    hash: Option<String>,
    warning: Option<String>,
}

impl LoadedView {
    fn empty() -> Self {
        Self {
            view: Arc::default(),
            hash: None,
            warning: None,
        }
    }
}

fn read_view(graph: &Path) -> LoadedView {
    let path = view_file::view_path(graph);
    let file = view_file::file_name(&path);
    let refused = |hash: Option<String>, reason: view_file::Unreadable| LoadedView {
        view: Arc::new(ViewFile::locked(file.clone())),
        hash,
        warning: Some(reason.warning(&file)),
    };
    match path.try_exists() {
        Ok(false) => return LoadedView::empty(),
        Ok(true) => {}
        Err(error) => return refused(None, view_file::Unreadable::Broken(error.to_string())),
    }
    let bytes = match read(&path) {
        Ok(bytes) => bytes,
        Err(error) => return refused(None, view_file::Unreadable::Broken(format!("{error:#}"))),
    };
    let hash = Some(digest(&bytes));
    match view_file::parse(&bytes) {
        Ok(view) => LoadedView {
            view: Arc::new(view),
            hash,
            warning: None,
        },
        Err(reason) => refused(hash, reason),
    }
}

fn joined(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first} {second}")),
        (first, second) => first.or(second),
    }
}
/// The design file that is open, the digest of its bytes and the bytes.
#[derive(Clone)]
struct Source {
    path: PathBuf,
    hash: String,
    design: Arc<str>,
    /// The digest of the links file the drawing was made from; read with
    /// the drawing, off the UI thread.
    links: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Picker {
    Open,
    /// "Link a file…" in the detail pane.
    LinkFile,
}

struct Selection {
    paths: Option<Vec<PathBuf>>,
}

impl Selection {
    fn single(self) -> Option<PathBuf> {
        self.paths.and_then(|mut paths| paths.pop())
    }
}
impl State {
    /// An open: nothing before it can be undone into it.
    fn forget_history(&mut self) {
        self.history.clear();
        let assembly = self.last.take().and_then(|last| last.assembly);
        self.settle_last(assembly);
    }

    /// The revision the next change is compared with, without recording one.
    fn settle_last(&mut self, assembly: Option<Arc<Assembly>>) {
        self.last = Some(Revision {
            assembly,
            view: self.view.clone(),
        });
    }

    /// Records the revision that was current before a change. A view edit
    /// counts when the graph stayed the same; another graph is an open, not
    /// an edit. Returns whether the graph and the view changed.
    fn note_revision(&mut self, assembly: Option<&Arc<Assembly>>) -> (bool, bool) {
        let assembly_changed = !match (assembly, self.last.as_ref().map(|last| &last.assembly)) {
            (Some(current), Some(Some(last))) => Arc::ptr_eq(current, last),
            (None, Some(None)) | (None, None) => true,
            _ => false,
        };
        let view_changed = self
            .last
            .as_ref()
            .is_some_and(|last| !Arc::ptr_eq(&last.view, &self.view));
        if !assembly_changed && !view_changed {
            return (false, false);
        }
        if view_changed && !assembly_changed {
            if let Some(previous) = self.last.take() {
                self.push_step(Step::View(previous, None));
            }
        }
        self.settle_last(assembly.cloned());
        (assembly_changed, view_changed)
    }

    /// Puts the previous revision's overlay back. The drawing it was made
    /// on is not: the view resolves against the drawing shown now.
    fn undo(&mut self) -> Option<Undone> {
        let (revision, restore) = match self.history.pop_back()? {
            Step::View(revision, restore) => (revision, restore),
            Step::Structure(step) => return Some(Undone { view_changed: false, structure: Some(step), restore: None }),
        };
        let view_changed = !Arc::ptr_eq(&self.view, &revision.view);
        self.view = revision.view.clone();
        let current = self.last.take().and_then(|last| last.assembly);
        self.last = Some(Revision {
            assembly: current,
            view: revision.view,
        });
        Some(Undone { view_changed, structure: None, restore })
    }

    /// Puts `view` in place as a step of its own, whatever changed before and
    /// is not recorded yet.
    fn keep_view(&mut self, view: ViewFile, assembly: Option<&Arc<Assembly>>, restore: Option<Restore>) {
        self.note_revision(assembly);
        let before = Revision { assembly: assembly.cloned(), view: std::mem::replace(&mut self.view, Arc::new(view)) };
        self.push_step(Step::View(before, restore));
        self.settle_last(assembly.cloned());
    }

    fn push_step(&mut self, step: Step) {
        if self.history.len() >= UNDO_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back(step);
    }

    /// A structure edit that was written joins the history after the view
    /// edits made before it.
    #[cfg(test)]
    pub(super) fn record_structure(&mut self, step: StructureStep) {
        self.record_structure_step(step);
    }

    /// `record_structure`, answering with the step as the history holds it,
    /// so what belongs to it can be found again when it is undone.
    pub(super) fn record_structure_step(&mut self, step: StructureStep) -> Arc<StructureStep> {
        let step = Arc::new(step);
        self.push_step(Step::Structure(step.clone()));
        step
    }

    /// The overlay of a document that just started. Returns its warning.
    fn adopt_view(&mut self, loaded: LoadedView) -> Option<String> {
        self.view = loaded.view;
        self.view_disk = Arc::new(Mutex::new(ViewDisk {
            hash: loaded.hash,
            written: 0,
            detached: false,
        }));
        self.view_latest = Arc::default();
        self.view_conflict = false;
        loaded.warning
    }

    fn detach_source(&mut self) -> Option<String> {
        let source = self.source.take()?;
        self.unsaved_view_edits()?;
        let message = format!(
            "{} was removed. Unsaved view edits are held in this session. Reopen the same design to resolve them.",
            source.path.display()
        );
        self.detached_views.insert((source.path, source.hash), self.view.clone());
        Some(message)
    }

    fn restore_unsaved_view(&mut self, loaded: &mut LoadedView) -> bool {
        let Some(source) = &self.source else { return false };
        let key = (source.path.clone(), source.hash.clone());
        if loaded.view.locked.is_some() {
            return false;
        }
        if let Some(view) = self.detached_views.remove(&key) && *view != *loaded.view {
            loaded.view = view;
            return true;
        }
        false
    }

    /// Why the overlay held here is not what its view file holds: a write is
    /// waiting or running, failed, or stopped at a conflict.
    fn unsaved_view_edits(&self) -> Option<String> {
        let file = || self.view_path().map(|path| view_file::file_name(&path)).unwrap_or_default();
        if self.view_conflict {
            return Some(format!(
                "{} changed on disk while the open graph's test points or assignments were being saved. The engineer must choose Reload or Overwrite in System Graph or Instruments first.",
                file()
            ));
        }
        let latest = self.view_latest.load(Ordering::SeqCst);
        // A write holding the lock is still running.
        let written = self.view_disk.try_lock().map(|disk| disk.written);
        if written.is_none_or(|written| written < latest) {
            return Some(format!(
                "The open graph's test point and assignment edits are not saved to {} yet (still being written, or the write failed). Wait for the save, or have the engineer resolve the error in System Graph, first.",
                file()
            ));
        }
        None
    }

    /// The next write of the open overlay, unless writing is off, paused by
    /// a conflict, or the graph has no file on this machine yet.
    fn view_job(&self) -> Option<ViewJob> {
        if !self.view_writable() || self.view_conflict {
            return None;
        }
        let path = self.view_path()?;
        let graph = view_file::file_name(self.source_path()?);
        let generation = self.view_latest.fetch_add(1, Ordering::SeqCst) + 1;
        Some(ViewJob {
            path,
            root: self.project_root.clone(),
            graph,
            view: self.view.clone(),
            disk: self.view_disk.clone(),
            latest: self.view_latest.clone(),
            generation,
        })
    }

    /// The write that saves the overlay now, or `None` when the graph has no
    /// file on this machine and the overlay lives only in this session.
    /// Refused while the sidecar is locked or changed on disk.
    fn view_persistence(&self) -> std::result::Result<Option<ViewJob>, String> {
        if let Some(file) = &self.view.locked {
            return Err(view_file::Refusal::Locked { file: file.clone() }.to_string());
        }
        if self.view_conflict {
            let file = self.view_path().map(|path| view_file::file_name(&path)).unwrap_or_default();
            return Err(format!(
                "{file} changed on disk. Nothing is saved until the engineer chooses Reload or Overwrite in System Graph or Instruments."
            ));
        }
        Ok(self.view_job())
    }

    /// A graph is being opened, saved or inserted.
    pub(super) fn busy(&self) -> bool {
        self.busy
    }

    pub(super) fn view_writable(&self) -> bool {
        self.view.locked.is_none()
    }

    /// This document instance, as readings record it.
    pub(super) fn session(&self) -> String {
        self.session_id.to_string()
    }

    /// What the picture shown was drawn from: another document, another
    /// design text or another links file changes it.
    pub(super) fn drawing_marker(&self) -> (uuid::Uuid, Option<String>, Option<String>) {
        (self.session_id, self.source.as_ref().map(|source| source.hash.clone()), self.projected_links.clone())
    }

    /// Where the sidecar of the open graph is, once the graph has a file
    /// on this machine.
    pub(super) fn view_path(&self) -> Option<PathBuf> {
        self.source_path()
            .filter(|_| self.local)
            .map(view_file::view_path)
    }

    pub(super) fn design(&self) -> Option<Arc<str>> {
        Some(self.source.as_ref()?.design.clone())
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    /// The next Undo would undo a structure edit in the links file.
    pub(super) fn next_undo_is_structure(&self) -> bool {
        matches!(self.history.back(), Some(Step::Structure(_)))
    }

    /// Puts back a structure step whose undo was refused before anything
    /// was written, so it can be tried again.
    pub(super) fn put_back(&mut self, step: Arc<StructureStep>) {
        self.history.push_back(Step::Structure(step));
    }

    pub(super) fn source_path(&self) -> Option<&std::path::Path> {
        self.source.as_ref().map(|source| source.path.as_path())
    }

    /// The graph file and the digest of its saved bytes.
    pub(super) fn source_identity(&self) -> Option<(&std::path::Path, &str)> {
        self.source.as_ref().map(|source| (source.path.as_path(), source.hash.as_str()))
    }

    pub(super) fn observation_origin(&self) -> serde_json::Value {
        serde_json::json!({
            "workspace": self.key,
            "source_sha256": self.source.as_ref().map(|s| &s.hash),
            "document_session": self.session_id.to_string(),
            "source_path": self.source.as_ref().map(|s| s.path.to_string_lossy()),
        })
    }
    pub(super) fn new(project: &Entity<project::Project>, cx: &App) -> Self {
        let mut roots: Vec<_> = project
            .read(cx)
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).abs_path().to_path_buf())
            .collect();
        roots.sort();
        let key = if roots.is_empty() {
            format!("bkpt.system.empty.{}", uuid::Uuid::new_v4())
        } else {
            format!(
                "bkpt.system.workspace.{:x}",
                Sha256::digest(serde_json::to_vec(&roots).unwrap_or_default())
            )
        };
        Self {
            key,
            session_id: uuid::Uuid::new_v4(),
            local: project.read(cx).is_local(),
            ..Default::default()
        }
    }
}
fn same_revision(a: &Option<Arc<Assembly>>, b: &Option<Arc<Assembly>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// Writes every job, each to its own sidecar, and reports the first failure.
async fn write_jobs(jobs: Vec<ViewJob>) -> Result<()> {
    let mut first = None;
    for job in jobs {
        if let Err(error) = write_view(job).await
            && first.is_none()
        {
            first = Some(error);
        }
    }
    first.map_or(Ok(()), Err)
}

const NOT_A_DESIGN: &str = "This file is not a system design (bkpt.system-design.v1). Create one with Map this workspace with agent, or ask in the chat.";

/// Whether `bytes` say they are a portable system design.
pub(super) fn is_design(bytes: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Header {
        schema: String,
    }
    serde_json::from_slice::<Header>(bytes)
        .is_ok_and(|header| matches!(header.schema.as_str(), "bkpt.system-design.v1" | "bkpt.system-design.v2"))
}

/// A portable design and the picture the engine projects from it with the
/// hand edits of `links`.
async fn open_design(
    bytes: &[u8],
    links: Option<PathBuf>,
    project: Projector,
) -> Result<(Assembly, Arc<str>, Option<String>)> {
    ensure!(is_design(bytes), NOT_A_DESIGN);
    let design: Arc<str> = std::str::from_utf8(bytes)?.into();
    let (assembly, links) = projected_with_digest(design.clone(), links, project).await?;
    Ok((assembly, design, links))
}

/// The drawing with the digest of the links file it was drawn from. The
/// file is hashed before and after the engine reads it; a change in
/// between draws again, so the pair always belongs together.
async fn projected_with_digest(
    design: Arc<str>,
    links: Option<PathBuf>,
    project: Projector,
) -> Result<(Assembly, Option<String>)> {
    for _ in 0..3 {
        let before = links_digest(links.as_deref());
        let projection = project(Projection { design: design.clone(), links: links.clone() }).await?;
        if links_digest(links.as_deref()) == before {
            return Ok((Assembly::parse(&projection)?, before));
        }
    }
    anyhow::bail!("The links file kept changing while the picture was drawn")
}

/// The links file beside a design that is read on this machine.
fn links_beside(path: &Path, local: bool) -> Option<PathBuf> {
    local.then(|| super::links_file::links_path(path))
}

/// What the picture holds that exists: planned elements and ghosts are
/// drawn but counted by neither the occurrences nor the connections.
pub(super) fn projected_counts(assembly: &Assembly) -> serde_json::Value {
    let mut flows = 0;
    let mut wires = 0;
    for edge in assembly.connections.iter().filter(|edge| edge.admitted() && edge.operational()) {
        if edge.directed() {
            flows += 1;
        } else {
            wires += 1;
        }
    }
    let occurrences = assembly.instances.iter().filter(|instance| instance.operational()).count();
    serde_json::json!({
        "occurrences": occurrences, "connections": flows + wires,
        "directed_flows": flows, "continuity": wires
    })
}

pub(super) fn topology_sha256(assembly: &Assembly) -> Result<String> {
    Ok(digest(&serde_json::to_vec(assembly)?))
}
impl SystemGraphView {
    /// A document started with this overlay. The previous document's
    /// pending write goes to its own sidecar first, and "show hidden" starts
    /// off again.
    fn adopt_view(&mut self, mut loaded: LoadedView, cx: &mut Context<Self>) -> Option<String> {
        self.flush_other_documents(cx);
        self.show_hidden = false;
        let restored = self.document.restore_unsaved_view(&mut loaded);
        let (carried, refused) = self.carry_graphless(&mut loaded);
        let warning = joined(self.document.adopt_view(loaded), refused);
        self.confirmed = Default::default();
        self.reload_icons(cx);
        self.document.view_conflict = restored;
        if carried && !restored {
            self.schedule_view_write(cx);
        }
        warning
    }

    /// Label-only points added while no graph was open go into the view of
    /// the graph that opens next, never silently dropped.
    /// A graph that cannot take them leaves them held, with a warning.
    fn carry_graphless(&mut self, loaded: &mut LoadedView) -> (bool, Option<String>) {
        let Some(labels) = self.graphless_labels() else {
            return (false, None);
        };
        match view_file::carry_labels(&labels, &loaded.view) {
            Ok(next) if next == *loaded.view => (false, None),
            Ok(next) => {
                loaded.view = Arc::new(next);
                (true, None)
            }
            Err(refusal) => {
                let warning = format!("Test points typed with no graph open are kept for the next graph: {refusal}");
                self.document.held_labels = Some(labels);
                (false, Some(warning))
            }
        }
    }

    /// The label-only points made with no graph open, or held from a graph
    /// that could not take them. Taken: a refusal holds them again.
    fn graphless_labels(&mut self) -> Option<Arc<ViewFile>> {
        let held = self.document.held_labels.take();
        if std::mem::take(&mut self.document.graphless) {
            return Some(self.document.view.clone());
        }
        held
    }

    /// Reads the icons folder beside the graph again, off the UI thread.
    /// Only a local project with a graph file has one.
    pub(super) fn reload_icons(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self
            .document
            .view_path()
            .and_then(|path| path.parent().map(Path::to_owned))
        else {
            self.document.icons = Arc::default();
            return;
        };
        let graph = self.document.source_path().map(Path::to_owned);
        cx.spawn(async move |this, cx| {
            let icons = cx
                .background_spawn({
                    let folder = folder.clone();
                    async move { super::icon::load_folder(&folder) }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.document.source_path().map(Path::to_owned) == graph {
                    this.document.icons = Arc::new(icons);
                    cx.notify();
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn flush_other_documents(&mut self, cx: &mut Context<Self>) {
        let current = self.document.view_disk.clone();
        let (others, kept): (Vec<ViewJob>, Vec<ViewJob>) =
            std::mem::take(&mut self.document.view_jobs)
                .into_iter()
                .partition(|job| !Arc::ptr_eq(&job.disk, &current));
        self.document.view_jobs = kept;
        if others.is_empty() {
            return;
        }
        let flush = cx.background_spawn(write_jobs(others));
        cx.spawn(async move |this, cx| {
            if let Err(error) = flush.await {
                this.update(cx, |this, cx| {
                    this.error = Some(format!(
                        "View edits of the previous graph could not be saved: {error:#}"
                    ));
                    cx.notify();
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    #[cfg(feature = "automation")]
    pub(crate) fn queue_file_dialog(&mut self, request: &serde_json::Value) -> Result<()> {
        let picker: Picker = serde_json::from_value(request["dialog"].clone())?;
        let path = request.get("path").ok_or_else(|| anyhow::anyhow!("Missing path"))?;
        let paths = if path.is_null() {
            None
        } else {
            Some(vec![serde_json::from_value::<PathBuf>(path.clone())?])
        };
        if let Some(paths) = &paths {
            ensure!(
                paths.iter().all(|p| p.is_absolute()),
                "Choose an absolute path, or null to cancel"
            );
        }
        ensure!(
            self.document.file_dialogs.len() < 8,
            "The system graph file dialog queue is full"
        );
        self.document.file_dialogs.push_back((picker, Selection { paths }));
        Ok(())
    }

    fn take_file_dialog(&mut self, picker: Picker) -> Result<Option<Selection>> {
        #[cfg(feature = "automation")]
        if let Some((expected, selection)) = self.document.file_dialogs.pop_front() {
            ensure!(
                expected == picker,
                "The queued path selection belongs to a different system graph dialog"
            );
            return Ok(Some(selection));
        }
        #[cfg(not(feature = "automation"))]
        let _ = picker;
        Ok(None)
    }

    /// The file a queued automation dialog picked for "Link a file…":
    /// `None` when nothing is queued, `Some(None)` for a cancel.
    pub(super) fn take_link_file(&mut self) -> Result<Option<Option<PathBuf>>> {
        Ok(self
            .take_file_dialog(Picker::LinkFile)?
            .map(Selection::single))
    }

    pub(super) fn initialize_document(&mut self, cx: &mut Context<Self>) {
        self.document.opening_workspace = true;
        let workspace_root = super::catalog::settings_root(&self.project, cx);
        let start = self.assembly.clone();
        let local = self.document.local;
        cx.spawn(async move |this, cx| {
            let (opened, warning) = cx.background_spawn(async move {
                let (opened, warning) = open_startup(workspace_root, local, engine_projector).await;
                let opened = opened.map(|(assembly, source)| {
                    let view = if local { read_view(&source.path) } else { LoadedView::empty() };
                    (assembly, source, view)
                });
                (opened, warning)
            }).await;
            this.update(cx, |this, cx| {
                this.document.opening_workspace = false;
                if same_revision(&this.assembly, &start) {
                    if let Some((assembly, source, view)) = opened {
                        this.install(Ok(assembly));
                        this.document.projected_links = source.links.clone();
                        this.document.source = Some(source);
                        this.watch_open_document(cx);
                        this.refresh_changes(cx);
                        let view_warning = this.adopt_view(view, cx);
                        this.error = joined(warning, view_warning);
                        this.document.settle_last(this.assembly.clone());
                        this.ghosts_after_open(cx);
                    } else if warning.is_some() {
                        this.error = warning;
                    }
                }
                cx.notify();
            })
        }).detach_and_log_err(cx);

        self.document.settle_last(self.assembly.clone());
        cx.observe_self(|this, _| {
            this.document.note_revision(this.assembly.as_ref());
        }).detach();
        cx.on_app_quit(|this, cx| {
            let jobs = std::mem::take(&mut this.document.view_jobs);
            let view = cx.background_spawn(write_jobs(jobs));
            async move { view.await.log_err(); }
        }).detach();
    }

    /// Undoes the most recent edit of either kind. Returns whether there was
    /// one; a structure edit is undone in the links file off the UI thread.
    pub(super) fn undo_edit(&mut self, cx: &mut Context<Self>) -> bool {
        // A structure write still running joins the history only once it is
        // written, so Undo now would undo the edit before it out of order.
        // An undo of a structure edit still running is already off the
        // history: a view edit before it can be undone meanwhile.
        if self.edit.writing() || (self.edit.structure_busy() && self.document.next_undo_is_structure()) {
            return false;
        }
        let Some(undone) = self.document.undo() else {
            return false;
        };
        if let Some(step) = undone.structure {
            if let Err(step) = self.undo_structure(step, cx) {
                self.document.put_back(step);
                return false;
            }
            return true;
        }
        self.selected = None;
        self.naming = None;
        self.settle_route();
        self.explorer.reveal(&self.route);
        if undone.view_changed {
            self.schedule_view_write(cx);
        }
        if let Some(restore) = undone.restore {
            self.reopen_kept_batch(restore, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn can_undo(&self) -> bool {
        self.document.can_undo() && !self.edit.writing() && !(self.edit.structure_busy() && self.document.next_undo_is_structure())
    }

    /// The one way the view overlay changes: a pure edit of the file model,
    /// refused with a message in the error row, or applied and saved. An
    /// edit that changes nothing is no undo step and writes nothing.
    pub(super) fn edit_view(&mut self, op: view_file::Op, cx: &mut Context<Self>) -> bool {
        let Some(assembly) = self.assembly.clone() else {
            return false;
        };
        // A suggestion is not saved, so the view file never names it.
        if op.names().into_iter().any(|node| self.is_suggestion(node, None)) {
            self.refuse(super::edit_mode::SUGGESTION_MENU, cx);
            return false;
        }
        let topology = self.topology(&assembly);
        match view_file::apply_in(&self.document.view, &assembly, &topology, &self.route, op) {
            Err(refusal) => {
                self.refuse(refusal.to_string(), cx);
                false
            }
            Ok(next) if next == *self.document.view => true,
            Ok(next) => {
                self.document.view = Arc::new(next);
                self.error = None;
                self.settle_route();
                self.schedule_view_write(cx);
                cx.notify();
                true
            }
        }
    }

    /// `edit_view` for the kept diagrams, which the layers of the design and
    /// their names do not depend on.
    pub(super) fn edit_diagrams(&mut self, op: view_file::DiagramOp, cx: &mut Context<Self>) {
        match view_file::apply_diagrams(&self.document.view, op) {
            Err(refusal) => self.refuse(refusal.to_string(), cx),
            Ok(next) if next == *self.document.view => {}
            Ok(next) => {
                self.error = None;
                self.replace_view(next, None, cx);
            }
        }
    }

    /// Puts an edited overlay in place and saves it, as one step of Undo.
    pub(super) fn replace_view(&mut self, view: ViewFile, restore: Option<Restore>, cx: &mut Context<Self>) {
        self.document.keep_view(view, self.assembly.as_ref(), restore);
        self.settle_route();
        self.schedule_view_write(cx);
        self.refresh_inside(cx);
        cx.notify();
    }

    /// Debounce writes to the view sidecar during a burst of edits.
    pub(super) fn schedule_view_write(&mut self, cx: &mut Context<Self>) {
        self.queue_view_write(Some(VIEW_WRITE_DELAY), cx);
    }

    fn queue_view_write(&mut self, delay: Option<std::time::Duration>, cx: &mut Context<Self>) {
        self.document.project_root = self.design_root(cx);
        let Some(job) = self.document.view_job() else {
            return;
        };
        self.start_view_write(job, delay, cx).detach();
    }

    /// Writes the overlay now and answers with where it is kept: on disk,
    /// or only in this session for a graph without a file on this machine.
    /// A conflict or a locked sidecar is the error the views show.
    pub(super) fn save_view_now(&mut self, cx: &mut Context<Self>) -> Task<Result<&'static str, String>> {
        self.document.project_root = self.design_root(cx);
        match self.document.view_persistence() {
            Err(refusal) => Task::ready(Err(refusal)),
            Ok(None) => Task::ready(Ok(SESSION_ONLY)),
            Ok(Some(job)) => {
                let written = self.start_view_write(job, None, cx);
                cx.spawn(async move |_, _| written.await.map(|()| SAVED))
            }
        }
    }

    fn start_view_write(
        &mut self,
        job: ViewJob,
        delay: Option<std::time::Duration>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        self.document
            .view_jobs
            .retain(|pending| !Arc::ptr_eq(&pending.disk, &job.disk));
        self.document.view_jobs.push(job.clone());
        let timer = delay.map(|delay| cx.background_executor().timer(delay));
        cx.spawn(async move |this, cx| {
            // A newer edit's write carries this one's view too, so a debounced
            // write leaves the writing to it. A write someone waits on is
            // written now instead: its answer must be what reached the disk,
            // not the hope that the newer write will.
            let debounced = timer.is_some();
            if let Some(timer) = timer {
                timer.await;
            }
            if leaves_writing_to_newer(debounced, job.latest.load(Ordering::SeqCst), job.generation) {
                return Ok(());
            }
            let result = cx.background_spawn(write_view(job.clone())).await;
            this.update(cx, |this, cx| {
                this.document.view_jobs.retain(|pending| {
                    !Arc::ptr_eq(&pending.disk, &job.disk) || pending.generation > job.generation
                });
                let current = Arc::ptr_eq(&job.disk, &this.document.view_disk);
                let Err(error) = result else {
                    return Ok(());
                };
                let message = if current && error.downcast_ref::<ChangedOnDisk>().is_some() {
                    this.document.view_conflict = true;
                    format!(
                        "{} Nothing is saved until the engineer chooses Reload or Overwrite in System Graph or Instruments.",
                        conflict_text(&job.path)
                    )
                } else {
                    let message = format!(
                        "View edits could not be saved to {}: {error:#}. They are kept for this session.",
                        job.path.display()
                    );
                    this.error = Some(message.clone());
                    message
                };
                cx.notify();
                Err(message)
            })
            .map_err(|error| error.to_string())?
        })
    }

    /// Takes the sidecar as it now is on disk, like opening it: the view held
    /// here is dropped and no undo step can bring it back over that file.
    pub(crate) fn reload_view(&mut self, cx: &mut Context<Self>) {
        let Some(graph) = self.document.source_path().map(Path::to_owned) else {
            return;
        };
        let disk = self.document.view_disk.clone();
        let latest = self.document.view_latest.clone();
        self.document
            .view_jobs
            .retain(|pending| !Arc::ptr_eq(&pending.disk, &disk));
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn({
                    let disk = disk.clone();
                    async move {
                        let mut disk = disk.lock().await;
                        let loaded = read_view(&graph);
                        disk.hash = loaded.hash.clone();
                        disk.written = latest.load(Ordering::SeqCst);
                        loaded
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if !Arc::ptr_eq(&disk, &this.document.view_disk) {
                    return;
                }
                this.document.view = loaded.view;
                this.document.view_conflict = false;
                this.document.forget_history();
                this.error = loaded.warning;
                this.naming = None;
                this.settle_route();
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    /// Replaces the sidecar on disk with the view held here.
    pub(crate) fn overwrite_view(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.document.view_path() else {
            return;
        };
        let disk = self.document.view_disk.clone();
        cx.spawn(async move |this, cx| {
            cx.background_spawn({
                let disk = disk.clone();
                async move {
                    let mut disk = disk.lock().await;
                    disk.hash = match path.try_exists() {
                        Ok(true) => Some(digest(&read(&path)?)),
                        Ok(false) => None,
                        Err(error) => return Err(error.into()),
                    };
                    anyhow::Ok(())
                }
            })
            .await?;
            this.update(cx, |this, cx| {
                if !Arc::ptr_eq(&disk, &this.document.view_disk) {
                    return;
                }
                this.document.view_conflict = false;
                this.queue_view_write(None, cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }
    /// No redraw for a links file change is pending.
    pub(super) fn projection_settled(&self) -> bool {
        !self.document.projection_stale
    }

    /// The digest of the links file the picture was drawn from.
    pub(super) fn projected_links(&self) -> Option<String> {
        self.document.projected_links.clone()
    }

    fn watch_open_document(&mut self, cx: &mut Context<Self>) {
        // A graph opens: ask again what the engine can do, since the
        // Toolkit may have been chosen anew under Setup since the last ask.
        self.check_engine(cx);
        let Some(path) = self.document.source_path().filter(|_| self.document.local) else { return };
        let Some(folder) = path.parent().map(Path::to_owned) else { return };
        let design = super::context_panel::watch_key(path);
        let links = super::context_panel::watch_key(&super::links_file::links_path(path));
        let fs = self.project.read(cx).fs().clone();
        self.document.file_watch = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            let (mut events, _watcher) = cx.background_spawn(async move {
                fs.watch(&folder, std::time::Duration::from_millis(150)).await
            }).await;
            // The design can change between its first read and watcher registration.
            if this.update(cx, |this, cx| this.reproject(cx)).is_err() { return; }
            while let Some(batch) = events.next().await {
                if batch.iter().any(|event| {
                    let changed = super::context_panel::watch_key(&event.path);
                    let ancestor = matches!(event.kind, None | Some(fs::PathEventKind::Removed | fs::PathEventKind::Rescan));
                    changed == links || touches_open_file(&design, &changed, ancestor)
                }) {
                    if this.update(cx, |this, cx| this.reproject(cx)).is_err() { break; }
                }
            }
        }));
    }

    /// Draws the picture again from the same design with the links file as
    /// it is now, off the UI thread. Until the new picture arrives, or when
    /// it cannot be drawn, the one shown is marked out of date.
    pub(super) fn reproject(&mut self, cx: &mut Context<Self>) {
        self.refresh_projection(cx);
    }

    pub(super) fn refresh_projection(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.document.source.clone() else {
            return;
        };
        let Some(links) = links_beside(&source.path, self.document.local) else {
            return;
        };
        self.document.projection_generation += 1;
        let generation = self.document.projection_generation;
        let session = self.document.session_id;
        let original = source.clone();
        let view_disk = self.document.view_disk.clone();
        // The open suggestions are drawn again with the new document, so the
        // picture never shows the new design without its ghosts.
        let ghosts = self.ghost_batches();
        let versions = ghosts.as_ref().map(|ghosts| ghosts.versions()).unwrap_or_default();
        self.document.projection_stale = true;
        self.document.reprojection = Some(cx.spawn(async move |this, cx| {
            let (result, drawing) = cx
                .background_spawn(async move {
                    let result = refresh_from_disk(original, links.clone(), engine_projector).await;
                    let drawing = match (&result, ghosts) {
                        (Ok(DiskUpdate::Updated(assembly, updated)), Some(ghosts)) => Some(
                            super::edit_mode::draw_drafts(super::edit_mode::DraftInputs {
                                design: updated.design.clone(),
                                design_sha256: updated.hash.clone(),
                                design_name: view_file::file_name(&updated.path),
                                links,
                                links_sha256: updated.links.clone(),
                                graph: super::declared::Graph::of(assembly),
                                batches: ghosts.batches,
                            })
                            .await,
                        ),
                        _ => None,
                    };
                    (result, drawing)
                })
                .await;
            // Finish an in-flight sidecar write before detaching and retiring its pending jobs.
            let retired = if matches!(&result, Ok(DiskUpdate::Missing)) {
                Some(view_disk.lock().await)
            } else {
                None
            };
            this.update(cx, |this, cx| {
                let same_design = this.document.source.as_ref().is_some_and(|open| open.hash == source.hash && open.path == source.path);
                if this.document.projection_generation != generation || this.document.session_id != session || !same_design {
                    return;
                }
                match result {
                    Ok(DiskUpdate::Unchanged) => this.document.projection_stale = false,
                    Ok(DiskUpdate::Missing) => {
                        if let Some(mut disk) = retired {
                            disk.detached = true;
                        }
                        this.close_missing_design(cx);
                    }
                    Ok(DiskUpdate::Updated(assembly, updated)) => {
                        if updated.hash != source.hash {
                            this.document.epoch += 1;
                            this.document.session_id = uuid::Uuid::new_v4();
                            this.document.history.clear();
                            this.naming = None;
                            this.connecting = None;
                            this.selected = None;
                            this.confirmed = Default::default();
                            this.test_points = Default::default();
                        }
                        this.document.projected_links = updated.links.clone();
                        this.document.source = Some(updated);
                        this.document.projection_stale = false;
                        match drawing {
                            Some(drawing) => this.install_with_ghosts(assembly, drawing, &versions, cx),
                            None => {
                                this.install_reprojected(assembly);
                                // A batch put while the document was drawn.
                                if this.ghost_batches().is_some() {
                                    this.request_ghosts(cx);
                                }
                            }
                        }
                        this.refresh_changes(cx);
                    }
                    Err(error) => {
                        this.error = Some(format!(
                            "The updated design or links could not be drawn ({error:#}). Showing the last readable graph."
                        ))
                    }
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    fn close_missing_design(&mut self, cx: &mut Context<Self>) {
        let warning = self.document.detach_source();
        self.document.view_jobs.retain(|job| !Arc::ptr_eq(&job.disk, &self.document.view_disk));
        self.document.file_watch = None;
        self.document.projected_links = None;
        self.document.projection_stale = false;
        self.document.session_id = uuid::Uuid::new_v4();
        self.document.epoch += 1;
        self.document.history.clear();
        self.document.adopt_view(LoadedView::empty());
        self.document.settle_last(None);
        self.document.icons = Default::default();
        self.assembly = None;
        self.settle_bench_picture();
        self.route.clear();
        self.inside = Default::default();
        self.selected = None;
        self.naming = None;
        self.connecting = None;
        self.show_chip = false;
        self.wiring_detail = false;
        self.show_hidden = false;
        self.topology = Default::default();
        self.wiring = Default::default();
        self.explorer = Default::default();
        self.layer_canvas = Default::default();
        self.test_points = Default::default();
        self.confirmed = Default::default();
        self.proposals = Default::default();
        self.diagram_list = Default::default();
        self.selection = Default::default();
        self.selection_draft = None;
        self.shapes = Default::default();
        self.wiring_names = Default::default();
        self.context = Default::default();
        self.edit.forget_ghosts();
        self.refresh_changes(cx);
        self.error = warning;
    }

    pub(super) fn open(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_from(None, None, None, w, cx)
    }

    /// Opens a known design file without showing the file dialog.
    pub(super) fn open_file(&mut self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        self.open_from(Some(path), None, None, w, cx)
    }

    /// Why opening another graph now would lose the engineer's test point
    /// or assignment edits: their view file write is still pending, failed
    /// or stopped at a conflict, so the only copy is the overlay held here.
    pub(crate) fn unsaved_view_edits(&self) -> Option<String> {
        self.document.unsaved_view_edits()
    }

    /// The open document: its name, file, saved digest and instance.
    pub(crate) fn opened_document(&self) -> serde_json::Value {
        let source = self.document.source_identity();
        serde_json::json!({
            "name": self.assembly.as_ref().map(|assembly| assembly.name.clone()),
            "path": source.map(|(path, _)| path.display().to_string()),
            "source_sha256": source.map(|(_, hash)| hash.to_owned()),
            "document_session": self.document.session(),
        })
    }

    /// Counts from the installed projection, using the same admission rule as the drawing.
    pub(crate) fn projected_counts(&self) -> Option<serde_json::Value> {
        self.assembly.as_deref().map(projected_counts)
    }

    /// The file the open graph was read from.
    pub(crate) fn open_graph_file(&self) -> Option<&Path> {
        self.document.source_path()
    }

    /// `open_file` for bytes already read and checked from `path`: the graph
    /// installed is exactly those bytes, never a second read of the path.
    /// Answers when the file is open, or why it is not.
    pub(crate) fn open_file_reporting(
        &mut self,
        path: PathBuf,
        bytes: Vec<u8>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> futures::channel::oneshot::Receiver<std::result::Result<(), String>> {
        let (done, opened) = futures::channel::oneshot::channel();
        self.open_from(Some(path), Some(bytes), Some(done), w, cx);
        opened
    }

    fn open_from(
        &mut self,
        chosen: Option<PathBuf>,
        preloaded: Option<Vec<u8>>,
        done: Option<futures::channel::oneshot::Sender<std::result::Result<(), String>>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let report = |done: Option<futures::channel::oneshot::Sender<std::result::Result<(), String>>>,
                      outcome: std::result::Result<(), String>| {
            if let Some(done) = done
                && done.send(outcome).is_err()
            {
                log::debug!("Nobody waits for this graph to open");
            }
        };
        if self.document.busy || self.document.opening_workspace {
            report(done, Err("System Graph is opening or saving a graph. Try again when it is idle.".into()));
            return;
        }
        // Suggestions are held in memory only: opening another design
        // would lose them, so the engineer chooses first.
        if let Some(detail) = self.ghosts_lost_by_opening(chosen.as_deref()) {
            let answer = w.prompt(
                PromptLevel::Warning,
                "Discard the open suggestions?",
                Some(&detail),
                &["Cancel", "Discard and open"],
                cx,
            );
            cx.spawn_in(w, async move |this, cx| {
                if answer.await == Ok(1) {
                    this.update_in(cx, |this, w, cx| {
                        this.discard_all_ghosts(cx);
                        this.open_from(chosen, preloaded, done, w, cx);
                    })
                    .log_err();
                } else if let Some(done) = done
                    && done.send(Err("The engineer kept the open suggestions, so another graph was not opened.".into())).is_err()
                {
                    log::debug!("Nobody waits for this graph to open");
                }
            })
            .detach();
            return;
        }
        let queued = match chosen {
            Some(path) => Some(Selection {
                paths: Some(vec![path]),
            }),
            None => match self.take_file_dialog(Picker::Open) {
                Ok(value) => value,
                Err(error) => {
                    self.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            },
        };
        let original = self.assembly.clone();
        let local = self.document.local;
        self.document.busy = true;
        self.open_task = Some(cx.spawn_in(w, async move |this, cx| {
            let result: Result<_> = async {
                let path = if let Some(selection) = queued {
                    selection.single()
                } else {
                    let prompt = cx.update(|_, cx| {
                        cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Open a system design".into()),
                        })
                    })?;
                    prompt.await??.and_then(|mut paths| paths.pop())
                };
                let Some(path) = path else {
                    return Ok(None);
                };
                cx.background_spawn(async move {
                    let (a, source) = load_graph_from(path, preloaded, local, engine_projector).await?;
                    let view = if local {
                        read_view(&source.path)
                    } else {
                        LoadedView::empty()
                    };
                    let links = source.links.clone();
                    Ok(Some((a, source, view, links)))
                })
                .await
            }
            .await;
            this.update(cx, |this, cx| {
                this.document.busy = false;
                match result {
                    Ok(Some((a, source, view, links))) if same_revision(&original, &this.assembly) => {
                        report(done, Ok(()));
                        this.install(Ok(a));
                        this.document.projected_links = links;
                        this.document.projection_stale = false;
                        this.document.session_id = uuid::Uuid::new_v4();
                        this.document.source = Some(source);
                        this.watch_open_document(cx);
                        this.refresh_changes(cx);
                        this.document.history.clear();
                        this.error = this.adopt_view(view, cx);
                        this.ghosts_after_open(cx);
                    }
                    Ok(Some(_)) => {
                        let message = "The graph changed while opening. Retry on the current document.";
                        report(done, Err(message.into()));
                        this.error = Some(message.into())
                    }
                    Err(e) => {
                        report(done, Err(format!("{e:#}")));
                        this.error = Some(format!("{e:#}"))
                    }
                    Ok(None) => report(done, Err("The engineer cancelled opening the graph.".into())),
                }
                cx.notify()
            })?;
            Ok(())
        }));
    }
}

/// The graph of `path` from `preloaded` when the caller already read and
/// checked its bytes, so a file replaced since is never what opens. A local
/// design is drawn with the hand edits of its links file.
async fn load_graph_from(
    path: PathBuf,
    preloaded: Option<Vec<u8>>,
    local: bool,
    project: Projector,
) -> Result<(Assembly, Source)> {
    let bytes = match preloaded {
        Some(bytes) => {
            ensure!(bytes.len() <= 1024 * 1024, "The design exceeds 1 MiB");
            bytes
        }
        None => read(&path)?,
    };
    let (assembly, design, links) = open_design(&bytes, links_beside(&path, local), project).await?;
    let source = Source {
        path,
        hash: digest(&bytes),
        design,
        links,
    };
    Ok((assembly, source))
}
fn touches_open_file(file: &str, changed: &str, ancestor: bool) -> bool {
    file == changed || (ancestor && Path::new(file).starts_with(changed))
}

enum DiskUpdate {
    Unchanged,
    Missing,
    Updated(Assembly, Source),
}

async fn refresh_from_disk(mut source: Source, links: PathBuf, project: Projector) -> Result<DiskUpdate> {
    let bytes = match read(&source.path) {
        Ok(bytes) => bytes,
        Err(error) if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {
            return Ok(DiskUpdate::Missing);
        }
        Err(error) => return Err(error),
    };
    let hash = digest(&bytes);
    if hash == source.hash && links_digest(Some(&links)) == source.links {
        return Ok(DiskUpdate::Unchanged);
    }
    if hash != source.hash {
        ensure!(is_design(&bytes), NOT_A_DESIGN);
        source.hash = hash;
        source.design = String::from_utf8(bytes)?.into();
    }
    let (assembly, digest) = projected_with_digest(source.design.clone(), Some(links), project).await?;
    source.links = digest;
    Ok(DiskUpdate::Updated(assembly, source))
}

async fn open_startup(root: Option<PathBuf>, local: bool, project: Projector) -> (Option<(Assembly, Source)>, Option<String>) {
    let Some(root) = root else {
        return (None, None);
    };
    let (path, setting_warning) = super::catalog::startup_file(super::catalog::linked_graph(&root));
    let Some(path) = path else {
        return (None, setting_warning);
    };
    match load_graph_from(path.clone(), None, local, project).await {
        Ok(opened) => (Some(opened), setting_warning),
        Err(error) => (
            None,
            Some(format!(
                "The workspace graph {} could not be opened: {error:#}. Choose another graph from Graphs.",
                path.display()
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{Source, digest, open_startup};
    use anyhow::Result;

    #[test]
    fn counts_leave_out_planned_and_suggested_occurrences_like_connections() -> Result<()> {
        use serde_json::json;
        let scene = |id: &str| json!({"id": id, "name": id, "links": [], "parts": [], "contacts": [
            {"id": "a", "label": "a", "signal": "", "at": [0.0, 0.0, 0.0]}]});
        let end = |instance: &str| json!({"instance": instance, "contact": "a"});
        let parts: Vec<serde_json::Value> = ["a", "b", "c"]
            .iter()
            .map(|id| json!({"id": id, "label": id, "shape": "enclosure", "at": [0.0, 0.0, 0.0], "size": [1.0, 1.0, 1.0]}))
            .collect();
        let projection = json!({"schema": "bkpt.system-assembly.v1", "name": "Pump", "basis": "test", "root": "root",
            "instances": [
                {"id": "root", "definition": "root@1"},
                {"id": "root/a", "definition": "a@1", "parent": "root", "mount": "a"},
                {"id": "root/b", "definition": "b@1", "parent": "root", "mount": "b", "planned": true},
                {"id": "root/c", "definition": "c@1", "parent": "root", "mount": "c", "draft": true, "ref": "c"}
            ],
            "scenes": [
                {"id": "root@1", "name": "root", "links": [], "contacts": [{"id": "a", "label": "a", "signal": "", "at": [0.0, 0.0, 0.0]}],
                 "parts": parts},
                scene("a@1"), scene("b@1"), scene("c@1")
            ],
            "connections": [
                {"endpoints": [end("root"), end("root/a")], "provenance": {"review": "accepted", "kind": "continuity", "occurrence": "root", "relation": "w"}},
                {"endpoints": [end("root/a"), end("root/b")], "provenance": {"declared": true, "planned": true, "review": "accepted", "kind": "continuity", "occurrence": "root", "relation": "r"}}
            ]});
        let assembly = super::super::model::Assembly::parse(&serde_json::to_vec(&projection)?)?;
        assert_eq!(super::projected_counts(&assembly), json!({"occurrences": 2, "connections": 1, "directed_flows": 0, "continuity": 1}));
        Ok(())
    }

    fn job(
        path: std::path::PathBuf,
        view: std::sync::Arc<super::ViewFile>,
        disk: std::sync::Arc<futures::lock::Mutex<super::ViewDisk>>,
        generation: u64,
    ) -> super::ViewJob {
        super::ViewJob {
            graph: "board.system.json".into(),
            root: path.parent().map(std::path::Path::to_path_buf),
            path,
            view,
            disk,
            latest: std::sync::Arc::default(),
            generation,
        }
    }

    #[test]
    fn a_recording_without_a_graph_file_is_kept_for_the_session_and_a_conflict_saves_nothing() {
        // No graph open, so no file: the overlay lives in this session only.
        let mut state = super::State::default();
        assert!(matches!(state.view_persistence(), Ok(None)));
        // A remote project has no sidecar on this machine even with a graph file.
        state.source = Some(Source { path: "board.system.json".into(), hash: String::new(), design: "{}".into(), links: None });
        assert!(matches!(state.view_persistence(), Ok(None)));
        state.local = true;
        assert!(matches!(state.view_persistence(), Ok(Some(_))), "a local graph file saves its sidecar");
        state.view_conflict = true;
        let refused = state.view_persistence().err().unwrap_or_default();
        assert!(refused.contains("changed on disk") && refused.contains("Reload or Overwrite"), "{refused}");
        state.view_conflict = false;
        state.view = std::sync::Arc::new(super::ViewFile::locked("board.view.json".into()));
        assert!(state.view_persistence().is_err(), "a locked sidecar is never overwritten");
    }

    #[test]
    fn edits_not_on_disk_keep_another_graph_from_replacing_them() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let graph = directory.path().join("a.system.json");
        let mut state = super::State::default();
        state.local = true;
        state.project_root = Some(directory.path().to_path_buf());
        state.source = Some(Source { path: graph.clone(), hash: String::new(), design: "{}".into(), links: None });
        assert!(state.unsaved_view_edits().is_none(), "nothing edited yet");

        // An edit of A's test points is waiting for its write.
        state.view = std::sync::Arc::new(view_with_point()?);
        let pending = state.view_job().ok_or_else(|| anyhow::anyhow!("a write of A's edit"))?;
        assert!(state.unsaved_view_edits().is_some_and(|why| why.contains("not saved")));

        // The sidecar changed underneath: the write stops at a conflict and
        // the overlay held here is the only copy of the edit.
        std::fs::write(super::view_file::view_path(&graph), b"{}")?;
        let refused = futures::executor::block_on(super::write_view(pending.clone()));
        assert!(refused.is_err_and(|error| error.downcast_ref::<super::ChangedOnDisk>().is_some()));
        state.view_conflict = true;
        let why = state.unsaved_view_edits().unwrap_or_default();
        assert!(why.contains("Reload or Overwrite"), "{why}");
        assert_eq!(state.view.test_points.len(), 1, "A's edit is still held");

        // Once written, nothing is lost by opening another graph.
        std::fs::remove_file(super::view_file::view_path(&graph))?;
        state.view_conflict = false;
        let again = state.view_job().ok_or_else(|| anyhow::anyhow!("a write"))?;
        futures::executor::block_on(super::write_view(again))?;
        assert!(state.unsaved_view_edits().is_none());
        Ok(())
    }

    fn view_with_point() -> Result<super::ViewFile> {
        super::view_file::apply_test_points(
            &super::ViewFile::default(),
            super::view_file::TestPointOp::Add { label: "TP1".into(), at: None },
        )
        .map_err(|error| anyhow::anyhow!("{error}"))
    }

    #[test]
    fn only_a_debounced_write_leaves_its_writing_to_a_newer_edit() {
        assert!(super::leaves_writing_to_newer(true, 3, 2));
        assert!(!super::leaves_writing_to_newer(true, 2, 2));
        assert!(!super::leaves_writing_to_newer(false, 3, 2), "a write someone waits on is written");
    }

    #[test]
    fn a_stale_workspace_link_leaves_the_graph_empty_with_a_warning() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("firmware");
        std::fs::create_dir_all(root.join(".bkpt"))?;
        for target in ["missing.json", "notes.json"] {
            std::fs::write(root.join("notes.json"), br#"{"title": "not a graph"}"#)?;
            std::fs::write(
                root.join(".bkpt").join("bkpt.json"),
                format!(r#"{{"system": {{"graph": "{target}"}}}}"#),
            )?;
            let (opened, warning) = futures::executor::block_on(open_startup(Some(root.clone()), true, drone));
            assert!(opened.is_none());
            assert!(warning.is_some_and(|w| w.contains(target)), "{target}");
        }
        let (opened, warning) = futures::executor::block_on(open_startup(None, true, drone));
        assert!(opened.is_none() && warning.is_none(), "A remote project reads no link");
        Ok(())
    }
    #[test]
    fn a_file_that_is_not_a_system_design_is_refused_with_one_message() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("board.system.json");
        let assembly = serde_json::json!({"schema":"bkpt.system-assembly.v1","name":"Board","basis":"Engineer declaration","root":"r",
            "instances":[{"id":"r","definition":"r"}],"scenes":[{"id":"r","name":"Board","parts":[],"links":[],"contacts":[]}]});
        for bytes in [assembly.to_string().into_bytes(), b"{\"title\": \"notes\"}".to_vec(), b"not json".to_vec()] {
            std::fs::write(&path, &bytes)?;
            let error = futures::executor::block_on(super::load_graph_from(path.clone(), None, true, drone))
                .err()
                .ok_or_else(|| anyhow::anyhow!("opened"))?;
            assert_eq!(error.to_string(), super::NOT_A_DESIGN);
        }
        Ok(())
    }

    /// The engine is not in the test environment: the drone fixture stands
    /// for what it projects from any design.
    fn drone(_: super::Projection) -> futures::future::BoxFuture<'static, Result<Vec<u8>>> {
        use futures::FutureExt as _;
        async { Ok(include_bytes!("drone.json").to_vec()) }.boxed()
    }

    /// A projection named after the design, so a test can tell which bytes
    /// were drawn.
    fn named(projection: super::Projection) -> futures::future::BoxFuture<'static, Result<Vec<u8>>> {
        use futures::FutureExt as _;
        async move {
            let design: serde_json::Value = serde_json::from_str(&projection.design)?;
            let name = design["name"].as_str().unwrap_or("Design").to_owned();
            Ok(serde_json::to_vec(&serde_json::json!({
                "schema": "bkpt.system-assembly.v1", "name": name, "basis": "test", "root": "r",
                "instances": [{"id": "r", "definition": "r"}],
                "scenes": [{"id": "r", "name": name, "parts": [], "links": [], "contacts": []}]
            }))?)
        }
        .boxed()
    }

    fn design(name: &str) -> Vec<u8> {
        serde_json::json!({"schema": "bkpt.system-design.v1", "name": name}).to_string().into_bytes()
    }

    #[test]
    fn an_open_installs_the_bytes_that_were_checked_not_the_file_now() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("board.system.json");
        let checked = design("Checked board");
        std::fs::write(&path, &checked)?;
        // Replaced between the check and the install.
        std::fs::write(&path, design("Swapped board"))?;
        let (assembly, source) = futures::executor::block_on(super::load_graph_from(path.clone(), Some(checked.clone()), true, named))?;
        assert_eq!(assembly.name, "Checked board");
        assert_eq!(source.hash, digest(&checked));
        assert_eq!(source.design.as_bytes(), checked.as_slice());
        assert_eq!(source.path, path);
        let (reread, _) = futures::executor::block_on(super::load_graph_from(path, None, true, named))?;
        assert_eq!(reread.name, "Swapped board", "without checked bytes the file is read");
        Ok(())
    }

    /// TP8 on the controller's tp8 and TP7 on tp7, with CH1 of the bench
    /// scope on TP8 and its reference on TP7.
    fn hookup() -> Result<super::ViewFile> {
        use super::super::view_file::{self, Place, TestPointOp};
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let mut view = super::ViewFile::default();
        for (label, contact) in [("TP8", "tp8"), ("TP7", "tp7")] {
            let at = Place { occurrence: "controller".into(), contact: contact.into(), net: false };
            view = view_file::apply_test_points(&view, TestPointOp::Add { label: label.into(), at: Some(at) }).map_err(refused)?;
        }
        let point = |view: &super::ViewFile, contact: &str| {
            view.known_test_points()
                .find(|point| point.at.as_ref().is_some_and(|at| at.contact == contact))
                .map(|point| point.id.clone())
        };
        let (tip, reference) = (point(&view, "tp8"), point(&view, "tp7"));
        view = view_file::apply_test_points(
            &view,
            TestPointOp::Assign { instrument: "bench.scope".into(), channel: "CH1".into(), test_point: tip, remember: None },
        )
        .map_err(refused)?;
        view_file::apply_test_points(
            &view,
            TestPointOp::Reference { instrument: "bench.scope".into(), channel: "CH1".into(), reference },
        )
        .map_err(refused)
    }

    fn lead(view: &super::ViewFile, assembly: &super::Assembly) -> Option<(String, Option<String>)> {
        super::super::test_points::effective_bindings(view, Some(assembly), &Default::default())
            .into_iter()
            .find(|binding| binding.instrument == "bench.scope" && binding.channel == "CH1")
            .map(|binding| (binding.tip.contact, binding.reference.map(|reference| reference.contact)))
    }

    #[test]
    fn registering_a_generated_design_replaces_a_stale_link_and_reopens_the_new_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        let settings = root.join(".bkpt/bkpt.json");
        std::fs::create_dir_all(settings.parent().unwrap())?;
        std::fs::write(&settings, br#"{"system":{"graph":"system-graph/deleted.system.json","other":1},"keep":true}"#)?;
        let graph = root.join("system-graph/generated.system.json");
        std::fs::create_dir_all(graph.parent().unwrap())?;
        let generated = design("Generated");
        std::fs::write(&graph, &generated)?;
        super::super::catalog::store_link(&root, Some(&graph))?;
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(settings)?)?;
        assert_eq!(stored["system"]["graph"], "system-graph/generated.system.json");
        assert_eq!(stored["system"]["other"], 1);
        assert_eq!(stored["keep"], true);
        let (opened, warning) = futures::executor::block_on(open_startup(Some(root), true, drone));
        assert!(warning.is_none(), "{warning:?}");
        let (_, source) = opened.unwrap();
        assert_eq!(source.path.canonicalize()?, graph.canonicalize()?);
        assert_eq!(source.design.as_bytes(), generated);
        Ok(())
    }

    #[test]
    fn reopening_uses_the_current_design_and_leaves_its_placements_on_disk() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        std::fs::create_dir(root.join(".bkpt"))?;
        std::fs::write(root.join(".bkpt/bkpt.json"), br#"{"system":{"graph":"board.system.json"}}"#)?;
        let path = root.join("board.system.json");
        let sidecar = super::view_file::view_path(&path);
        let placements = super::view_file::to_bytes(&hookup()?)?;
        std::fs::write(&sidecar, &placements)?;
        let open = || futures::executor::block_on(open_startup(Some(root.to_owned()), true, drone));
        for name in ["Board", "Replacement"] {
            let current = design(name);
            std::fs::write(&path, &current)?;
            let (opened, warning) = open();
            assert!(warning.is_none(), "{warning:?}");
            let (assembly, source) = opened.unwrap();
            assert_eq!(source.design.as_bytes(), current);
            assert_eq!(source.hash, digest(&current));
            assert_eq!(lead(&super::read_view(&path).view, &assembly), Some(("tp8".into(), Some("tp7".into()))));
        }
        std::fs::write(&path, b"partial external save")?;
        let (opened, warning) = open();
        assert!(opened.is_none() && warning.is_some());
        assert_eq!(std::fs::read(&path)?, b"partial external save");
        std::fs::remove_file(&path)?;
        let (opened, warning) = open();
        assert!(opened.is_none() && warning.is_some());
        assert!(!path.exists());
        assert_eq!(std::fs::read(sidecar)?, placements);
        Ok(())
    }

    #[test]
    fn view_edits_never_reach_the_saved_graph_or_the_hookups() -> Result<()> {
        use super::super::view_file::{self, Op, Target};
        use super::{read_view, topology_sha256};
        let projected = super::Assembly::parse(include_bytes!("drone.json"))?;
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("firmware");
        std::fs::create_dir_all(root.join(".bkpt"))?;
        let graph = root.join("board.system.json");
        std::fs::write(root.join(".bkpt").join("bkpt.json"), br#"{"system": {"graph": "board.system.json"}}"#)?;
        let recorded = design("Drone");
        std::fs::write(&graph, &recorded)?;
        let open = ["airframe".to_owned()];
        let mut view = view_file::apply(
            &hookup()?,
            &projected,
            &open,
            Op::Alias { occurrence: "controller".into(), name: "Flight computer".into() },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        view = view_file::apply(&view, &projected, &open, Op::Hide(vec![Target::Occurrence("processor".into())]))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        view.groups.push(view_file::Entry::Known(view_file::Group {
            id: "g-0000000b".into(),
            name: "Avionics".into(),
            parent: Target::Occurrence("airframe".into()),
            members: vec![view_file::Entry::Known(view_file::Member {
                target: Target::Occurrence("controller".into()),
                recorded: None,
                rest: Default::default(),
            })],
            rest: Default::default(),
        }));
        std::fs::write(view_file::view_path(&graph), view_file::to_bytes(&view)?)?;
        let (opened, warning) = futures::executor::block_on(super::open_startup(Some(root), true, drone));
        assert!(warning.is_none(), "{warning:?}");
        let (opened, source) = opened.ok_or_else(|| anyhow::anyhow!("graph not reopened"))?;
        assert_eq!(std::fs::read(&graph)?, recorded, "the design file is never written");
        assert_eq!(source.design.as_bytes(), recorded.as_slice());
        assert_eq!(topology_sha256(&opened)?, topology_sha256(&projected)?);
        let design_text = std::str::from_utf8(&recorded)?;
        for name in ["Flight computer", "Avionics", "bench.scope"] {
            assert!(!design_text.contains(name), "{name} reached the design");
        }
        let loaded = read_view(&source.path);
        let topology = super::super::topology::Topology::viewed(&opened, &loaded.view, false);
        assert_eq!(topology.layer_label("controller"), "Flight computer");
        assert!(topology.is_hidden("processor"));
        // The alias, hide and group edits left the hookup where it was.
        assert_eq!(lead(&loaded.view, &opened), Some(("tp8".into(), Some("tp7".into()))));
        Ok(())
    }

    #[test]
    fn a_lead_taken_off_its_point_stays_off_after_reopen() -> Result<()> {
        use super::super::view_file::{self, TestPointOp};
        use super::read_view;
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("firmware");
        std::fs::create_dir_all(root.join(".bkpt"))?;
        let graph = root.join("board.system.json");
        std::fs::write(root.join(".bkpt").join("bkpt.json"), br#"{"system": {"graph": "board.system.json"}}"#)?;
        std::fs::write(&graph, design("Drone"))?;
        let taken_off = view_file::apply_test_points(
            &hookup()?,
            TestPointOp::Assign { instrument: "bench.scope".into(), channel: "CH1".into(), test_point: None, remember: None },
        )
        .map_err(refused)?;
        let sidecar = view_file::view_path(&graph);
        let disk = std::sync::Arc::new(futures::lock::Mutex::new(super::ViewDisk::default()));
        futures::executor::block_on(super::write_view(job(sidecar, std::sync::Arc::new(taken_off), disk, 1)))?;
        for _ in 0..2 {
            let (opened, warning) = futures::executor::block_on(super::open_startup(Some(root.clone()), true, drone));
            assert!(warning.is_none(), "{warning:?}");
            let (opened, source) = opened.ok_or_else(|| anyhow::anyhow!("graph not reopened"))?;
            let loaded = read_view(&source.path);
            assert!(loaded.view.assignment("bench.scope", "CH1").is_none());
            assert!(lead(&loaded.view, &opened).is_none(), "the lead came back after reopening");
        }
        Ok(())
    }

    #[test]
    fn view_edits_undo_in_reverse_order_and_opening_another_design_is_not_an_edit() -> Result<()> {
        use super::super::view_file::tests::{assembly, grouped};
        use super::State;
        use std::sync::Arc;
        let first = Arc::new(assembly()?);
        let mut state = State::default();
        state.settle_last(Some(first.clone()));
        let empty = state.view.clone();
        state.view = Arc::new(grouped(&first)?);
        let grouped_view = state.view.clone();
        assert_eq!(state.note_revision(Some(&first)), (false, true));
        assert!(state.can_undo());
        let undone = state.undo().ok_or_else(|| anyhow::anyhow!("no undo"))?;
        assert!(undone.view_changed);
        assert!(Arc::ptr_eq(&state.view, &empty));
        assert!(!state.can_undo());

        let opened = Arc::new((*first).clone());
        state.view = grouped_view;
        assert_eq!(state.note_revision(Some(&opened)), (true, true));
        assert!(!state.can_undo(), "opening another design with its overlay is not an edit");
        Ok(())
    }

    #[test]
    fn keeping_diagrams_is_one_step_whatever_was_edited_just_before() -> Result<()> {
        use anyhow::Context as _;
        use std::sync::Arc;
        let assembly = Arc::new(crate::system_graph::view_file::tests::assembly()?);
        let mut state = super::State::default();
        state.settle_last(Some(assembly.clone()));
        let named = |name: &str| super::ViewFile { graph: Some(name.to_owned()), ..Default::default() };
        // An edit that no redraw recorded yet.
        state.view = Arc::new(named("moved"));
        let batch = bkpt_system_graph::draft::Batch::from_value(serde_json::json!({
            "id": "b-1", "revision": 1, "conversation": "thread-1", "summary": "One",
            "items": [{"kind": "intent", "ref": "says", "why": "Why", "subject": {"occurrence": "root/CH569_MCU"}, "intent": "Runs it."}],
            "base": {"document": "a.system.json", "design_sha256": "a".repeat(64), "links_sha256": null}
        }));
        let restore = super::Restore { batch: batch.map_err(anyhow::Error::msg)?, left: Some(2) };
        state.keep_view(named("kept"), Some(&assembly), Some(restore));
        assert_eq!(state.note_revision(Some(&assembly)), (false, false), "nothing is left to record");
        let undone = state.undo().context("the Keep")?;
        assert_eq!((undone.view_changed, undone.structure.is_none()), (true, true));
        assert_eq!(undone.restore.map(|restore| (restore.batch.id, restore.left)), Some(("b-1".to_owned(), Some(2))));
        assert_eq!(state.view.graph.as_deref(), Some("moved"));
        let undone = state.undo().context("the edit before it")?;
        assert!(undone.restore.is_none() && state.view.graph.is_none());
        assert!(!state.can_undo());
        Ok(())
    }

    #[test]
    fn undoing_a_view_edit_after_the_picture_was_redrawn_keeps_the_new_picture() -> Result<()> {
        use super::super::view_file::tests::{assembly, grouped};
        use super::State;
        use std::sync::Arc;
        let before = Arc::new(assembly()?);
        let mut state = State::default();
        state.settle_last(Some(before.clone()));
        state.view = Arc::new(grouped(&before)?);
        assert_eq!(state.note_revision(Some(&before)), (false, true));
        // A hand edit drew the design again: a new drawing, the same view.
        let redrawn = Arc::new((*before).clone());
        assert_eq!(state.note_revision(Some(&redrawn)), (true, false));
        let undone = state.undo().ok_or_else(|| anyhow::anyhow!("no undo"))?;
        assert!(undone.view_changed && state.view.groups.is_empty());
        let kept = state.last.as_ref().and_then(|last| last.assembly.clone());
        assert!(kept.is_some_and(|kept| Arc::ptr_eq(&kept, &redrawn)), "the older drawing came back");
        // The next change compares with the drawing shown, not the old one.
        assert_eq!(state.note_revision(Some(&redrawn)), (false, false));
        Ok(())
    }

    #[test]
    fn writes_never_leave_the_project_folder_by_a_link_or_dot_dot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let project = directory.path().join("project");
        let outside = directory.path().join("outside");
        std::fs::create_dir_all(project.join("graph"))?;
        std::fs::create_dir_all(&outside)?;
        super::ensure_inside(&project, &project.join("graph").join("board.system.view.json"))?;
        let climbed = project.join("graph").join("..").join("..").join("outside").join("board.system.view.json");
        assert!(super::ensure_inside(&project, &climbed).is_err(), "a .. path got out");
        let linked = project.join("linked");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&linked)
            .arg(&outside)
            .output()
            .is_ok_and(|output| output.status.success());
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(&outside, &linked).is_ok();
        assert!(made, "the test could not make a junction or link");
        let through = linked.join("board.system.links.json");
        assert!(super::ensure_inside(&project, &through).is_err(), "a junction got out");
        std::fs::write(outside.join("real.json"), b"{}")?;
        assert!(super::ensure_inside(&project, &linked.join("real.json")).is_err());
        let escaping = super::ViewJob { root: Some(project.clone()), ..job(through.clone(), std::sync::Arc::new(view_with_point()?), Default::default(), 1) };
        assert!(futures::executor::block_on(super::write_view(escaping)).is_err());
        assert!(!outside.join("board.system.links.json").exists(), "nothing was written outside");
        let homeless = super::ViewJob { root: None, ..job(project.join("graph").join("a.system.view.json"), std::sync::Arc::new(view_with_point()?), Default::default(), 1) };
        assert!(futures::executor::block_on(super::write_view(homeless)).is_err(), "a design outside every folder writes no view file");
        Ok(())
    }

    #[test]
    fn a_detached_writer_cannot_save_into_a_regenerated_graph_folder() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let sidecar = directory.path().join("board.system.view.json");
        let disk = std::sync::Arc::new(futures::lock::Mutex::new(super::ViewDisk::default()));
        let pending = job(sidecar.clone(), std::sync::Arc::new(view_with_point()?), disk.clone(), 1);
        futures::executor::block_on(disk.lock()).detached = true;
        std::fs::write(directory.path().join("board.system.json"), design("Replacement"))?;
        assert!(futures::executor::block_on(super::write_view(pending)).is_err());
        assert!(!sidecar.exists());
        Ok(())
    }

    #[test]
    fn deleting_a_design_releases_it_even_if_its_sidecar_has_unsaved_edits() -> Result<()> {
        let mut state = super::State::default();
        let source = Source { path: "board.system.json".into(), hash: digest(b"design"), design: "design".into(), links: None };
        state.source = Some(source.clone());
        state.view = std::sync::Arc::new(view_with_point()?);
        state.view_conflict = true;
        assert!(state.detach_source().is_some());
        state.adopt_view(super::LoadedView::empty());
        assert!(state.source_path().is_none());
        assert!(state.unsaved_view_edits().is_none());
        let mut loaded = super::LoadedView::empty();
        state.source = Some(Source { hash: digest(b"replacement"), ..source.clone() });
        assert!(!state.restore_unsaved_view(&mut loaded));
        assert!(loaded.view.test_points.is_empty());
        state.source = Some(source);
        assert!(state.restore_unsaved_view(&mut loaded));
        assert_eq!(loaded.view.test_points.len(), 1);
        Ok(())
    }

    #[test]
    fn removing_a_containing_directory_refreshes_the_open_design() {
        let file = "/project/graphs/board.system.json";
        assert!(super::touches_open_file(file, file, false));
        assert!(super::touches_open_file(file, "/project/graphs", true));
        assert!(!super::touches_open_file(file, "/project/graph", true));
        assert!(!super::touches_open_file(file, "/project/graphs", false));
    }

    #[test]
    fn live_refresh_distinguishes_a_removed_directory_from_a_changed_design() -> Result<()> {
        use super::{DiskUpdate, load_graph_from, refresh_from_disk};
        use futures::executor::block_on;
        let directory = tempfile::tempdir()?;
        let folder = directory.path().join("system-graph");
        std::fs::create_dir(&folder)?;
        let path = folder.join("board.system.json");
        let links = super::links_beside(&path, true).unwrap();
        std::fs::write(&path, design("First"))?;
        let (_, source) = block_on(load_graph_from(path.clone(), None, true, drone))?;
        let refresh = || block_on(refresh_from_disk(source.clone(), links.clone(), drone));
        assert!(matches!(refresh()?, DiskUpdate::Unchanged));
        std::fs::write(&path, b"broken partial save")?;
        assert!(refresh().is_err());
        let next = design("Second");
        std::fs::write(&path, &next)?;
        assert!(matches!(refresh()?, DiskUpdate::Updated(_, source) if source.design.as_bytes() == next));
        std::fs::remove_file(&path)?;
        std::fs::remove_dir(&folder)?;
        assert!(matches!(refresh()?, DiskUpdate::Missing));
        assert!(!folder.exists());
        Ok(())
    }

    #[test]
    fn a_broken_or_newer_sidecar_is_a_warning_and_turns_view_edits_off() -> Result<()> {
        use super::super::view_file::{self, Op, tests::assembly};
        use super::read_view;
        let a = assembly()?;
        let directory = tempfile::tempdir()?;
        let graph = directory.path().join("board.system.json");
        std::fs::write(&graph, serde_json::to_vec(&a)?)?;
        let absent = read_view(&graph);
        assert!(absent.warning.is_none() && absent.hash.is_none());
        assert!(absent.view.locked.is_none());
        let sidecar = directory.path().join("board.system.view.json");
        for (bytes, expected) in [
            (&b"{ not json"[..], "could not be read"),
            (&br#"{"schema": "bkpt.system-view.v2"}"#[..], "newer BKPT Studio"),
        ] {
            std::fs::write(&sidecar, bytes)?;
            let loaded = read_view(&graph);
            assert!(loaded.warning.as_ref().is_some_and(|w| w.contains(expected)));
            assert_eq!(loaded.hash, Some(digest(bytes)));
            let refusal = view_file::apply(
                &loaded.view,
                &a,
                &["root".into()],
                Op::Unalias {
                    occurrence: "root".into(),
                },
            )
            .err()
            .map(|refusal| refusal.to_string());
            assert!(refusal.is_some_and(|text| text.contains("board.system.view.json")));
            assert_eq!(std::fs::read(&sidecar)?, bytes);
            assert!(super::Assembly::parse(&std::fs::read(&graph)?).is_ok());
        }
        Ok(())
    }

    #[test]
    fn a_label_point_added_and_removed_with_no_graph_undoes() -> Result<()> {
        use super::super::view_file::TestPointOp;
        use super::State;
        use std::sync::Arc;
        let refused = |error: super::view_file::Refusal| anyhow::anyhow!("{error}");
        let mut state = State::default();
        state.settle_last(None);
        let empty = state.view.clone();
        state.view = Arc::new(
            super::view_file::apply_test_points(&state.view, TestPointOp::Add { label: "Rail".into(), at: None })
                .map_err(refused)?,
        );
        assert_eq!(state.note_revision(None), (false, true));
        let added = state.view.clone();
        let id = added.known_test_points().next().map(|point| point.id.clone()).unwrap_or_default();
        state.view = Arc::new(super::view_file::apply_test_points(&added, TestPointOp::Remove { id }).map_err(refused)?);
        assert_eq!(state.note_revision(None), (false, true));
        let undone = state.undo().ok_or_else(|| anyhow::anyhow!("the removal does not undo"))?;
        assert!(undone.view_changed);
        assert_eq!(state.view, added);
        state.undo().ok_or_else(|| anyhow::anyhow!("the addition does not undo"))?;
        assert_eq!(state.view, empty);
        Ok(())
    }
    #[test]
    fn a_sidecar_changed_or_created_underneath_is_never_overwritten() -> Result<()> {
        use super::super::view_file::{self, tests::{assembly, grouped}};
        use super::{ChangedOnDisk, ViewDisk, write_view};
        use futures::lock::Mutex;
        use std::sync::Arc;
        let a = assembly()?;
        let view = Arc::new(grouped(&a)?);
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("board.system.view.json");
        let write = |disk: &Arc<Mutex<ViewDisk>>, generation| {
            futures::executor::block_on(write_view(job(path.clone(), view.clone(), disk.clone(), generation)))
        };
        let conflict = |result: Result<()>| {
            result
                .err()
                .is_some_and(|error| error.downcast_ref::<ChangedOnDisk>().is_some())
        };
        std::fs::write(&path, b"{\"schema\": \"bkpt.system-view.v1\"}")?;
        let disk = Arc::new(Mutex::new(ViewDisk::default()));
        assert!(conflict(write(&disk, 1)), "a sidecar that appeared is a conflict");
        assert_eq!(std::fs::read(&path)?, b"{\"schema\": \"bkpt.system-view.v1\"}");
        std::fs::remove_file(&path)?;
        write(&disk, 2)?;
        let mut stamped = (*view).clone();
        stamped.graph = Some("board.system.json".into());
        assert_eq!(std::fs::read(&path)?, view_file::to_bytes(&stamped)?, "the first write names its graph");
        std::fs::write(&path, b"edited elsewhere")?;
        assert!(conflict(write(&disk, 3)), "a sidecar changed underneath is a conflict");
        assert_eq!(std::fs::read(&path)?, b"edited elsewhere");
        write(&disk, 2)?;
        assert_eq!(std::fs::read(&path)?, b"edited elsewhere", "an older generation is not written");
        let empty = directory.path().join("empty.view.json");
        futures::executor::block_on(write_view(job(
            empty.clone(),
            Arc::default(),
            Arc::new(Mutex::new(ViewDisk::default())),
            1,
        )))?;
        assert!(!empty.exists(), "an empty overlay creates no file");
        Ok(())
    }

    #[test]
    fn regenerating_the_graph_keeps_entries_whose_target_is_gone() -> Result<()> {
        use super::super::view_file::{self, Op, tests::{assembly, grouped}};
        use super::{ViewDisk, read_view, write_view};
        use futures::lock::Mutex;
        use std::sync::Arc;
        let first = assembly()?;
        let directory = tempfile::tempdir()?;
        let graph = directory.path().join("bkpt1-rev1.system.json");
        std::fs::write(&graph, serde_json::to_vec(&first)?)?;
        let view = Arc::new(grouped(&first)?);
        let sidecar = view_file::view_path(&graph);
        futures::executor::block_on(write_view(job(
            sidecar.clone(),
            view,
            Arc::new(Mutex::new(ViewDisk::default())),
            1,
        )))?;
        let mut regenerated = first.clone();
        regenerated.instances.retain(|i| i.id != "root/Service_IO/J6");
        regenerated.connections.retain(|edge| {
            edge.ends().iter().all(|end| end.instance != "root/Service_IO/J6")
        });
        let regenerated = super::Assembly::parse(&serde_json::to_vec(&regenerated)?)?;
        std::fs::write(&graph, serde_json::to_vec(&regenerated)?)?;
        let loaded = read_view(&graph);
        assert!(loaded.warning.is_none());
        let resolved = view_file::resolve(&loaded.view, &regenerated);
        assert_eq!(resolved.issues.len(), 1);
        assert!(resolved.issues.iter().all(|issue| issue.text.contains("root/Service_IO/J6")));
        let edited = view_file::apply(
            &loaded.view,
            &regenerated,
            &["root".into()],
            Op::Alias {
                occurrence: "root/CH569_MCU".into(),
                name: "Probe MCU".into(),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let disk = Arc::new(Mutex::new(ViewDisk {
            hash: loaded.hash.clone(),
            written: 0,
            detached: false,
        }));
        futures::executor::block_on(write_view(job(sidecar.clone(), Arc::new(edited), disk, 1)))?;
        let text = std::fs::read_to_string(&sidecar)?;
        assert!(text.contains("root/Service_IO/J6") && text.contains("Probe MCU"));
        Ok(())
    }

    #[test]
    fn a_sidecar_that_is_gone_locked_or_replaced_by_another_window_is_a_conflict() -> Result<()> {
        use super::{ChangedOnDisk, replace_view_file};
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("board.system.view.json");
        let conflict = |result: Result<()>| {
            result.err().is_some_and(|error| error.downcast_ref::<ChangedOnDisk>().is_some())
        };
        assert!(conflict(replace_view_file(&path, b"new", Some(&digest(b"old")))), "an expected sidecar that is gone");
        assert!(!path.exists(), "and it is not recreated");
        std::fs::write(&path, b"old")?;
        let lock = directory.path().join("board.system.view.json.lock");
        std::fs::write(&lock, b"")?;
        assert!(conflict(replace_view_file(&path, b"new", Some(&digest(b"old")))), "another window holds the lock");
        std::fs::remove_file(&lock)?;
        replace_view_file(&path, b"first", Some(&digest(b"old")))?;
        assert!(
            conflict(replace_view_file(&path, b"second", Some(&digest(b"old")))),
            "two writers from the same digest: only the first replaces it"
        );
        assert_eq!(std::fs::read(&path)?, b"first");
        assert!(!lock.exists(), "the lock goes with the write");
        Ok(())
    }

    #[test]
    fn pending_writes_of_two_documents_each_reach_their_own_sidecar() -> Result<()> {
        use super::super::view_file::{self, Op, tests::{assembly, grouped}};
        use super::{ViewDisk, write_jobs};
        use futures::lock::Mutex;
        use std::sync::Arc;
        let a = assembly()?;
        let directory = tempfile::tempdir()?;
        let first = directory.path().join("a.system.view.json");
        let second = directory.path().join("b.system.view.json");
        let named = view_file::apply(
            &Default::default(),
            &a,
            &["root".into()],
            Op::Alias { occurrence: "root/FID1".into(), name: "Mark".into() },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        futures::executor::block_on(write_jobs(vec![
            job(first.clone(), Arc::new(grouped(&a)?), Arc::new(Mutex::new(ViewDisk::default())), 1),
            job(second.clone(), Arc::new(named), Arc::new(Mutex::new(ViewDisk::default())), 1),
        ]))?;
        assert!(std::fs::read_to_string(&first)?.contains("User Controls"));
        let other = std::fs::read_to_string(&second)?;
        assert!(other.contains("Mark") && !other.contains("User Controls"));
        Ok(())
    }

    #[test]
    fn a_remote_project_never_writes_a_sidecar_and_reload_leaves_nothing_to_undo() -> Result<()> {
        use super::super::view_file::tests::{assembly, grouped};
        use super::State;
        use std::sync::Arc;
        let a = Arc::new(assembly()?);
        let mut state = State::default();
        state.source = Some(Source { path: "/remote/board.system.json".into(), hash: String::new(), design: "{}".into(), links: None });
        state.view = Arc::new(grouped(&a)?);
        assert!(state.view_path().is_none() && state.view_job().is_none(), "a remote project writes nothing");
        state.local = true;
        assert!(state.view_job().is_some());
        state.settle_last(Some(a.clone()));
        state.view = Arc::default();
        state.note_revision(Some(&a));
        assert!(state.can_undo());
        state.forget_history();
        assert!(!state.can_undo(), "Reload is an open: the discarded view cannot come back");
        Ok(())
    }

    #[test]
    fn choosing_an_icon_is_one_undo_step_and_never_reaches_the_graph() -> Result<()> {
        use super::super::view_file::{self, Op, tests::assembly};
        use super::State;
        use std::sync::Arc;
        let a = Arc::new(assembly()?);
        let before = serde_json::to_vec(&*a)?;
        let mut state = State::default();
        state.settle_last(Some(a.clone()));
        let chosen = view_file::apply(
            &state.view,
            &a,
            &["root".into()],
            Op::SetIcon { target: "root/Service_IO".into(), icon: Some("controls".into()) },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        state.view = Arc::new(chosen);
        assert_eq!(state.note_revision(Some(&a)), (false, true));
        let undone = state.undo().ok_or_else(|| anyhow::anyhow!("no undo"))?;
        assert!(undone.view_changed);
        assert!(state.view.icons.is_empty());
        assert!(!state.can_undo(), "exactly one step");
        let after = serde_json::to_vec(&*a)?;
        assert_eq!(after, before);
        assert!(!String::from_utf8(after)?.contains("controls"));
        Ok(())
    }

    #[test]
    fn view_edits_and_structure_edits_undo_from_one_history_newest_first() -> Result<()> {
        use super::super::view_file::{self, Op, tests::assembly};
        use super::{State, StructureStep};
        use std::sync::Arc;
        let a = Arc::new(assembly()?);
        let mut state = State::default();
        state.settle_last(Some(a.clone()));
        let named = view_file::apply(
            &state.view,
            &a,
            &["root".into()],
            Op::Alias { occurrence: "root/FID1".into(), name: "Mark".into() },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        state.view = Arc::new(named);
        state.note_revision(Some(&a));
        state.record_structure(StructureStep { design: "board.system.json".into(), transaction: Default::default() });
        assert!(state.can_undo());
        let first = state.undo().ok_or_else(|| anyhow::anyhow!("no undo"))?;
        assert!(first.structure.is_some() && !first.view_changed, "the newest step, the structure edit, goes first");
        assert!(!state.view.aliases.is_empty(), "the view edit is still there");
        let second = state.undo().ok_or_else(|| anyhow::anyhow!("no second undo"))?;
        assert!(second.structure.is_none() && second.view_changed);
        assert!(!state.can_undo());
        state.record_structure(StructureStep { design: "board.system.json".into(), transaction: Default::default() });
        state.forget_history();
        assert!(!state.can_undo(), "an open drops structure steps with the view steps");
        Ok(())
    }
}
