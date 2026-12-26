// SPDX-License-Identifier: GPL-3.0-or-later
//! Edit mode of the System Graph: the engine's capabilities, the Edit
//! toggle, starting a design in a blank project, and the realization and
//! intent of the picked element in the detail pane.
use super::*;
use bkpt_system_graph::{
    diagram::{Diagram, Files},
    draft, journal,
};
use bkpt_toolkit_client::system::Capabilities;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

/// What the engine must publish before Studio offers edit mode.
pub(super) const EDIT_FEATURES: [&str; 4] = ["planned", "intent", "draft", "new"];

/// The folder of the project a started design is written to.
const DESIGN_FOLDER: &str = "system-graph";

/// The most intent rows one module answers with.
const INTENT_LIMIT: usize = 64;

/// The engine Studio resolved and what it said it can do, or why it could
/// not be asked.
#[derive(Clone)]
pub(super) struct Engine {
    pub(super) answer: std::result::Result<(PathBuf, Capabilities), String>,
}

#[derive(Default)]
pub(super) struct State {
    /// The last answer is kept while a new one is asked for.
    engine: Option<Engine>,
    checking: Option<Task<()>>,
    /// The graphs, by design file, the engineer turned edit mode on for in
    /// this session.
    on: HashSet<PathBuf>,
    /// The name field of "Start a design", while it is open.
    start: Option<Starting>,
    start_task: Option<Task<()>>,
    /// The full intent of the picked element, fetched for it alone.
    intent: Option<(IntentKey, std::result::Result<Option<String>, String>)>,
    intent_task: Option<(IntentKey, Task<()>)>,
    /// The intent being typed for an element added by hand.
    field: Option<IntentField>,
    /// Structure writes not answered yet, and an undo of one in the links file.
    writes: usize,
    undoing: bool,
    /// The agent's open suggestion batches for the open graph, in memory only.
    pub(super) drafts: Option<Drafts>,
    /// A Keep or Discard that takes more items than were chosen, waiting
    /// for the engineer to confirm it.
    pub(super) confirm: Option<Confirm>,
    /// The batch each Keep in the Undo history took, to put back as ghosts
    /// when that Keep is undone.
    restores: Vec<(std::sync::Weak<super::document::StructureStep>, Restore)>,
    /// What each structure step in the Undo history did, for the chat when
    /// it is undone.
    described: Vec<(std::sync::Weak<super::document::StructureStep>, String)>,
    /// What the engineer did on the graph, for the chats that were not told.
    pub(super) journal: journal::Journal,
    /// The open batches whose last drawing has items that need refresh.
    needs_refresh: BTreeSet<String>,
    /// The picture without ghosts, for bench evidence. The same `Arc` while
    /// only the ghosts change, so a new suggestion revision is no new
    /// placement revision.
    bench: Option<Arc<Assembly>>,
}

/// The open suggestion batches of one graph: never written anywhere.
pub(super) struct Drafts {
    /// The design file the batches belong to for their whole life.
    pub(super) design: PathBuf,
    pub(super) store: draft::Store,
    /// Per batch, the conversion its ghosts were drawn from and the
    /// engine's verdict on each entry. A Keep uses that same conversion.
    previews: HashMap<String, Preview>,
    /// The conversion each batch was drawn from, before its diagrams were
    /// checked. The one of its preview has them once their files were read.
    bases: HashMap<String, Arc<draft::Conversion>>,
    /// The ref each ghost has in the picture: its batch and its ref there.
    drawn: Arc<BTreeMap<String, (String, String)>>,
    /// The preview being drawn, and whether a newer request waits for it.
    task: Option<Task<()>>,
    waiting: bool,
    /// The batch a Keep is validating and writing.
    keeping: Option<String>,
}

#[derive(Clone)]
pub(super) struct Preview {
    revision: u32,
    conversion: std::result::Result<Arc<draft::Conversion>, String>,
    report: Option<DraftReport>,
    /// Why the engine was not asked to draw this batch.
    left_out: Option<String>,
}

/// A Keep's batch as it was before it, and the revision of the rest it left.
#[derive(Clone)]
pub(super) struct Restore {
    pub(super) batch: draft::Batch,
    pub(super) left: Option<u32>,
}

/// A Keep or Discard of some items that takes `also` along.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Confirm {
    pub(super) batch: String,
    pub(super) revision: u32,
    pub(super) keep: bool,
    pub(super) chosen: Vec<String>,
    pub(super) also: Vec<String>,
}

/// How the list shows one item of a batch.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum GhostState {
    /// The engine has not drawn this revision yet.
    Checking,
    Drawn,
    /// Not drawn with the others; Keep still checks it on its own.
    NotDrawn(String),
    /// Drawn as a proposal that Keep cannot apply.
    PreviewOnly(String),
    Invalid(String),
    NeedsRefresh(String),
}

impl GhostState {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Drawn => "drawn",
            Self::NotDrawn(_) => "not_drawn",
            Self::PreviewOnly(_) => "preview_only",
            Self::Invalid(_) => "invalid",
            Self::NeedsRefresh(_) => "needs_refresh",
        }
    }

    pub(super) fn text(&self) -> &'static str {
        match self {
            Self::Checking => "Checking",
            Self::Drawn => "Drawn",
            Self::NotDrawn(_) => "Not drawn",
            Self::PreviewOnly(_) => "Preview only",
            Self::Invalid(_) => "Invalid",
            Self::NeedsRefresh(_) => "Needs refresh",
        }
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self {
            Self::Checking | Self::Drawn => None,
            Self::NotDrawn(reason) | Self::PreviewOnly(reason) | Self::Invalid(reason) | Self::NeedsRefresh(reason) => Some(reason),
        }
    }
}

/// One item of a batch as the list and the report show it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct GhostItem {
    pub(super) reference: String,
    pub(super) kind: &'static str,
    pub(super) label: String,
    pub(super) why: String,
    pub(super) state: GhostState,
    pub(super) keepable: bool,
    /// The module and the file to link to it before a diagram can be kept.
    pub(super) unlinked: Option<(String, String)>,
}

/// A diagram an open batch suggests, as the layers show it on `card`.
pub(super) struct SuggestedDiagram<'a> {
    pub(super) batch: &'a str,
    pub(super) reference: String,
    pub(super) card: String,
    pub(super) diagram: Diagram,
}

/// The batches a redraw of the document draws again with it.
pub(super) struct GhostBatches {
    pub(super) batches: Vec<draft::Batch>,
}

impl GhostBatches {
    pub(super) fn versions(&self) -> Vec<(String, u32)> {
        versions(&self.batches)
    }
}

fn versions(batches: &[draft::Batch]) -> Vec<(String, u32)> {
    batches.iter().map(|batch| (batch.id.clone(), batch.revision)).collect()
}

/// What the ghosts are drawn from: the design and links file as the
/// picture shows them, the graph without ghosts, and the open batches.
pub(super) struct DraftInputs {
    pub(super) design: Arc<str>,
    pub(super) design_sha256: String,
    /// The design's file name, as a links file names it.
    pub(super) design_name: String,
    pub(super) links: PathBuf,
    pub(super) links_sha256: Option<String>,
    pub(super) graph: declared::Graph,
    pub(super) batches: Vec<draft::Batch>,
}

/// The picture with the open batches drawn as ghosts.
pub(super) struct Drawing {
    assembly: Assembly,
    previews: HashMap<String, Preview>,
    drawn: BTreeMap<String, (String, String)>,
}

/// The links file changed while the ghosts were drawn: the document's own
/// redraw draws them again.
#[derive(Debug)]
struct Superseded;

impl std::fmt::Display for Superseded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the links file changed while the suggestions were drawn")
    }
}

impl std::error::Error for Superseded {}

const LEFT_OUT: &str =
    "Not drawn: the open suggestions are more than the graph engine draws at once. Keep or discard another batch to see this one.";

/// `bytes` in a temporary file of this task, outside the project, removed
/// when it is dropped.
fn temporary_json(bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    use std::io::Write as _;
    let mut file = tempfile::Builder::new().prefix("bkpt-studio-").suffix(".json").tempfile()?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(file)
}

/// The engine's `command` as Studio draws the picture (exploratory), with
/// a links file and a draft when given.
fn engine_arguments(command: &str, links: Option<&Path>, draft: Option<&Path>) -> Vec<String> {
    let mut arguments = vec![command.to_owned(), "--exploratory".to_owned()];
    if let Some(links) = links {
        arguments.push(format!("--links={}", links.display()));
    }
    if let Some(draft) = draft {
        arguments.push(format!("--draft={}", draft.display()));
    }
    arguments
}

fn links_digest_now(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|bytes| bkpt_system_graph::sidecar::digest(&bytes))
}

/// Converts every batch against the links file the picture was drawn with,
/// newest first, and has the engine draw them as one draft. The draft goes
/// to the engine through a temporary file, never into the project.
pub(super) async fn draw_drafts(inputs: DraftInputs) -> Result<Drawing> {
    let loaded = links_file::load(&inputs.links);
    if loaded.hash != inputs.links_sha256 {
        return Err(Superseded.into());
    }
    let current = draft::Current {
        file: &loaded.file,
        graph: &inputs.graph,
        design_sha256: &inputs.design_sha256,
        links_sha256: inputs.links_sha256.as_deref(),
        design_name: &inputs.design_name,
    };
    let mut previews: HashMap<String, Preview> = HashMap::new();
    let mut converted: Vec<Arc<draft::Conversion>> = Vec::new();
    for batch in inputs.batches.iter().rev() {
        let conversion = match &loaded.warning {
            Some(warning) => Err(warning.clone()),
            None => draft::convert(batch, &current).map(Arc::new),
        };
        if let Ok(conversion) = &conversion {
            converted.push(conversion.clone());
        }
        previews.insert(batch.id.clone(), Preview { revision: batch.revision, conversion, report: None, left_out: None });
    }
    let ordered: Vec<&draft::Conversion> = converted.iter().map(|conversion| conversion.as_ref()).collect();
    let merged = draft::merge(&ordered).map_err(anyhow::Error::msg)?;
    let draft_file = merged
        .draft
        .as_ref()
        .map(|draft| serde_json::to_vec(draft).map_err(anyhow::Error::from).and_then(|bytes| temporary_json(&bytes)))
        .transpose()?;
    let links = inputs.links.is_file().then_some(inputs.links.as_path());
    let projection = super::system_engine(&engine_arguments("project", links, draft_file.as_ref().map(|file| file.path())), &inputs.design).await?;
    drop(draft_file);
    if links_digest_now(&inputs.links) != inputs.links_sha256 {
        return Err(Superseded.into());
    }
    let assembly = Assembly::parse(&projection)?;
    let reports = match (&assembly.draft, merged.draft.is_some()) {
        (Some(report), true) => draft::split(report, &merged, &ordered),
        _ => BTreeMap::new(),
    };
    for (id, preview) in &mut previews {
        preview.report = reports.get(id).cloned();
        if merged.left_out.contains(id) {
            preview.left_out = Some(LEFT_OUT.to_owned());
        }
    }
    Ok(Drawing { assembly, previews, drawn: merged.refs })
}

/// What a Keep validates and writes, off the UI thread.
struct KeepJob {
    design_path: PathBuf,
    root: PathBuf,
    design: Arc<str>,
    batch: draft::Batch,
    conversion: Arc<draft::Conversion>,
    selection: draft::Selection,
    /// What its diagrams are checked with, when it keeps any.
    diagrams: Option<DiagramCheck>,
}

/// What the diagrams of a batch are checked with once more before a Keep.
struct DiagramCheck {
    links: Arc<links_file::LinksFile>,
    spelling: inside::Spelling,
    assembly: Arc<Assembly>,
    view: Arc<view_file::ViewFile>,
    /// The ids the diagrams of other batches are shown with.
    taken: HashSet<String>,
}

impl DiagramCheck {
    /// Reads the files of the chosen diagrams again. Refused when one of them
    /// cannot be kept in the view file.
    fn check(mut self, root: &Path, batch: &draft::Batch, conversion: &draft::Conversion, selection: &draft::Selection) -> Result<draft::Conversion, String> {
        let files = inside::files_of(root, batch);
        let links = inside::files(&self.links, &self.assembly);
        let current = draft::CurrentSources { files: &files, links: &links, spelling: self.spelling, assembly: &self.assembly, view: &self.view };
        let conversion = conversion.clone().with_diagrams(batch, &current, &mut self.taken);
        draft::keep_diagrams(batch, &conversion, selection, &self.view)?;
        Ok(conversion)
    }
}

/// What a Keep wrote in the links file, and the diagrams it may keep in the
/// view file.
struct Keeping {
    structure: Option<draft::Kept>,
    diagrams: Option<draft::Conversion>,
}

/// Both parts of a Keep are checked before the first is written.
async fn keep_in_background(mut job: KeepJob) -> Result<Keeping> {
    let check = job.diagrams.take();
    let diagrams = check.map(|check| check.check(&job.root, &job.batch, &job.conversion, &job.selection)).transpose().map_err(anyhow::Error::msg)?;
    let structure = match job.conversion.keeps_structure(&job.batch, &job.selection) {
        true => Some(keep_structure(job).await?),
        false => None,
    };
    Ok(Keeping { structure, diagrams })
}

/// The engine checks the batch's own draft as the preview converted it,
/// Keep builds the links file from those verdicts, the engine validates
/// that file, and it is written once, only while the links file is still
/// the one the conversion read.
async fn keep_structure(job: KeepJob) -> Result<draft::Kept> {
    let KeepJob { design_path, root, design, batch, conversion, selection, diagrams: _ } = job;
    let links = links_file::links_path(&design_path);
    let current = links.is_file().then(|| links.clone());
    let draft_file = temporary_json(&conversion.draft_bytes()?)?;
    let checked = super::system_engine(&engine_arguments("validate", current.as_deref(), Some(draft_file.path())), &design).await?;
    drop(draft_file);
    let reply: Value = serde_json::from_slice(&checked)?;
    let report: DraftReport = serde_json::from_value(
        reply.get("draft").cloned().ok_or_else(|| anyhow::anyhow!("The graph engine did not report on the suggestion"))?,
    )?;
    let kept = draft::keep(&batch, &conversion, &report, &selection).map_err(anyhow::Error::msg)?;
    // `validate` stops at the first bad entry with only a message, so the
    // projection's per-entry report is compared instead: the Keep may not
    // add a bad entry the links file does not already have.
    let candidate = temporary_json(&kept.bytes)?;
    let after = super::system_engine(&engine_arguments("project", Some(candidate.path()), None), &design)
        .await
        .map_err(|problem| anyhow::anyhow!("the graph engine refused the result: {problem:#}"))?;
    drop(candidate);
    let before = super::system_engine(&engine_arguments("project", current.as_deref(), None), &design).await?;
    let added = draft::new_overlay_errors(&serde_json::from_slice(&before)?, &serde_json::from_slice(&after)?);
    if !added.is_empty() {
        anyhow::bail!("the graph engine refused the result: {}", added.join("; "));
    }
    links_file::design_unchanged(&design_path, &conversion.base.design_sha256).map_err(|error| {
        anyhow::anyhow!("the design file changed on disk since these suggestions were checked ({error:#}). Wait until they are checked again.")
    })?;
    bkpt_system_graph::transaction::commit_beside(&design_path, &root, &kept.file, kept.expected_links_sha256.as_deref())?;
    Ok(kept)
}

/// The diagrams of a Keep, ready to be put in the view file.
struct KeptDrawn {
    view: view_file::ViewFile,
    /// The batch as it was open until now, for Undo.
    restore: Option<Restore>,
    /// The refs, each with what it became.
    kept: Vec<(String, String)>,
}

/// Keeps the chosen diagrams of `before` in `view` and takes them out of the
/// batch open under its id. That is `before`, or what the other part of the
/// same Keep left of it.
fn keep_drawn(
    store: &mut draft::Store,
    before: &draft::Batch,
    conversion: &draft::Conversion,
    selection: &draft::Selection,
    view: &view_file::ViewFile,
) -> std::result::Result<Option<KeptDrawn>, String> {
    let Some(kept) = draft::keep_diagrams(before, conversion, selection, view)? else {
        return Ok(None);
    };
    let restore = match store.get(&before.id).cloned() {
        Some(batch) => {
            let references: Vec<String> = kept.kept.iter().map(|(reference, _)| reference.clone()).collect();
            let (_, left) = store.discard_items(&before.id, &references)?;
            Some(Restore { batch, left })
        }
        None => None,
    };
    let named = kept.kept.into_iter().map(|(reference, id)| {
        let subject = match before.item(&reference) {
            Some(draft::Item::Diagram(item)) => item.subject.occurrence.as_str(),
            _ => "",
        };
        let named = format!("diagram {id} of {subject}");
        (reference, named)
    });
    let named = named.collect();
    Ok(Some(KeptDrawn { view: kept.view, restore, kept: named }))
}

fn item_kind(item: &draft::Item) -> &'static str {
    match item {
        draft::Item::Module(_) => "module",
        draft::Item::Point(_) => "point",
        draft::Item::Connection(_) => "connection",
        draft::Item::Intent(_) => "intent",
        draft::Item::Diagram(_) => "diagram",
    }
}

/// An item as the list names it.
fn item_label(batch: &draft::Batch, item: &draft::Item) -> String {
    let point = |point: &draft::PointRef| match point {
        draft::PointRef::At(end) => format!("{} {}", end.occurrence, end.contact),
        draft::PointRef::Item(reference) => batch
            .items
            .iter()
            .find_map(|item| match item {
                draft::Item::Point(new) if new.reference == *reference => Some(new.label.clone()),
                draft::Item::Module(module) => module
                    .points
                    .iter()
                    .find(|new| new.reference == *reference)
                    .map(|new| format!("{} {}", module.label, new.label)),
                _ => None,
            })
            .unwrap_or_else(|| reference.clone()),
    };
    match item {
        draft::Item::Module(module) => module.label.clone(),
        draft::Item::Point(new) => new.label.clone(),
        draft::Item::Connection(connection) => format!("{} to {}", point(&connection.from), point(&connection.to)),
        draft::Item::Intent(change) => match (&change.subject.contact, &change.subject.relation) {
            (Some(contact), _) => format!("Intent of {} {contact}", change.subject.occurrence),
            (None, Some(relation)) => format!("Intent of {} {relation}", change.subject.occurrence),
            (None, None) => format!("Intent of {}", change.subject.occurrence),
        },
        draft::Item::Diagram(diagram) => diagram.label.clone(),
    }
}

/// Each item's state and whether Keep can take it, from the preview of the
/// batch's current revision against the design and links file shown now.
fn ghost_items(batch: &draft::Batch, preview: Option<&Preview>, design_sha256: &str, links_sha256: Option<&str>) -> Vec<GhostItem> {
    let preview = preview.filter(|preview| preview.revision == batch.revision);
    let states: Vec<(String, GhostState, bool)> = match preview.map(|preview| (&preview.conversion, preview)) {
        None => batch.items.iter().map(|item| (item.reference().to_owned(), GhostState::Checking, false)).collect(),
        Some((Err(reason), _)) => batch
            .items
            .iter()
            .map(|item| {
                let state = if batch.is_stale(design_sha256, links_sha256) {
                    GhostState::NeedsRefresh(reason.clone())
                } else {
                    GhostState::Invalid(reason.clone())
                };
                (item.reference().to_owned(), state, false)
            })
            .collect(),
        Some((Ok(conversion), preview)) => draft::item_states(batch, conversion, preview.report.as_ref(), design_sha256, links_sha256)
            .into_iter()
            .map(|(reference, state)| {
                let keepable = conversion.keepable(&reference).is_ok();
                match state {
                    draft::ItemState::Drawn => match conversion.outcome(&reference) {
                        Some(draft::Outcome::PreviewOnly(reason)) => (reference, GhostState::PreviewOnly(reason.clone()), false),
                        Some(outcome @ draft::Outcome::Draws { .. }) => match outcome.refusal() {
                            Some(reason) => (reference, GhostState::PreviewOnly(reason), false),
                            None => (reference, GhostState::Drawn, keepable),
                        },
                        _ => (reference, GhostState::Drawn, keepable),
                    },
                    // The engine draws no diagram, so none is left out by it.
                    draft::ItemState::Pending if conversion.outcome(&reference) == Some(&draft::Outcome::Unread) => {
                        (reference, GhostState::Checking, false)
                    }
                    draft::ItemState::Pending => match &preview.left_out {
                        Some(reason) => match conversion.outcome(&reference) {
                            Some(draft::Outcome::PreviewOnly(why)) => (reference, GhostState::PreviewOnly(why.clone()), false),
                            _ => (reference, GhostState::NotDrawn(reason.clone()), keepable),
                        },
                        None => (reference, GhostState::Checking, false),
                    },
                    draft::ItemState::Invalid(reason) => (reference, GhostState::Invalid(reason), false),
                    draft::ItemState::NeedsRefresh(reason) => (reference, GhostState::NeedsRefresh(reason), false),
                }
            })
            .collect(),
    };
    batch
        .items
        .iter()
        .zip(states)
        .map(|(item, (reference, state, keepable))| GhostItem {
            unlinked: match preview.and_then(|preview| preview.conversion.as_ref().ok()?.outcome(&reference)) {
                Some(draft::Outcome::Draws { diagram, unlinked, .. }) => unlinked.first().map(|path| (diagram.subject.clone(), path.clone())),
                _ => None,
            },
            reference,
            kind: item_kind(item),
            label: item_label(batch, item),
            why: item.why().to_owned(),
            state,
            keepable,
        })
        .collect()
}

struct Starting {
    input: Entity<InputState>,
    _events: Subscription,
}

/// What the full intent was read for: the element in this design with this
/// links file.
#[derive(Clone, PartialEq, Eq)]
struct IntentKey {
    design: (PathBuf, String),
    links: Option<String>,
    element: declared::Element,
}

struct IntentField {
    design: Option<(PathBuf, String)>,
    element: declared::Element,
    input: Entity<InputState>,
    /// The intent as the field opened, so an unchanged field writes nothing.
    original: Option<String>,
    _events: Subscription,
}

impl State {
    /// A structure write or an undo of one is running: the next undo waits,
    /// so they reach the links file in the order the engineer acted.
    pub(super) fn structure_busy(&self) -> bool {
        self.writes > 0 || self.undoing
    }

    /// A structure write (a hand edit or a Keep) is running.
    pub(super) fn writing(&self) -> bool {
        self.writes > 0
    }

    pub(super) fn write_started(&mut self) {
        self.writes += 1;
    }

    pub(super) fn write_finished(&mut self) {
        self.writes = self.writes.saturating_sub(1);
    }

    /// Another graph opened: what was read or typed for the last one goes.
    /// Edit mode stays remembered per graph for the session.
    pub(super) fn forget_document(&mut self) {
        self.field = None;
        self.intent = None;
        self.intent_task = None;
    }

    /// The open batches go: their design was closed or replaced.
    pub(super) fn forget_ghosts(&mut self) {
        self.drafts = None;
        self.confirm = None;
        self.journal.clear();
        self.needs_refresh.clear();
    }

    /// Remembers what a structure step did, while the history holds it.
    pub(super) fn describe_step(&mut self, step: &Arc<super::document::StructureStep>, what: String) {
        self.described.retain(|(step, _)| step.strong_count() > 0);
        self.described.push((Arc::downgrade(step), what));
    }

    fn described(&self, step: &Arc<super::document::StructureStep>) -> Option<String> {
        self.described
            .iter()
            .find(|(recorded, _)| recorded.upgrade().is_some_and(|recorded| Arc::ptr_eq(&recorded, step)))
            .map(|(_, what)| what.clone())
    }

    /// A preview or a Keep of the open batches is running.
    pub(super) fn draft_busy(&self) -> bool {
        self.drafts.as_ref().is_some_and(|drafts| drafts.task.is_some() || drafts.keeping.is_some())
    }

    /// The ids the diagrams of every batch but `batch` are shown with.
    fn drawn_diagram_ids(&self, batch: &str) -> HashSet<String> {
        let others = self.drafts.iter().flat_map(|drafts| &drafts.previews).filter(|(id, _)| *id != batch);
        let conversions = others.filter_map(|(_, preview)| preview.conversion.as_ref().ok());
        let ids = conversions.flat_map(|conversion| &conversion.items).filter_map(|item| match &item.outcome {
            draft::Outcome::Draws { diagram, .. } | draft::Outcome::Changed { diagram, .. } => Some(diagram.id.clone()),
            _ => None,
        });
        ids.collect()
    }

    pub(super) fn store(&self) -> Option<&draft::Store> {
        self.drafts.as_ref().map(|drafts| &drafts.store)
    }

    /// The open batches that suggest diagrams, each with the conversion it
    /// was drawn from. `None` while one is still to be drawn as it is now, as
    /// after a Keep of a part of it.
    pub(super) fn suggested(&self) -> Option<Vec<(&draft::Batch, &Arc<draft::Conversion>)>> {
        let Some(drafts) = &self.drafts else {
            return Some(Vec::new());
        };
        if drafts.task.is_some() {
            return None;
        }
        let mut drawn = Vec::new();
        for batch in drafts.store.batches().iter().filter(|batch| inside::suggests(batch)) {
            let preview = drafts.previews.get(&batch.id).filter(|preview| preview.revision == batch.revision)?;
            // One that cannot be drawn is not waited for.
            if preview.conversion.is_ok() {
                drawn.push((batch, drafts.bases.get(&batch.id)?));
            }
        }
        Some(drawn)
    }

    pub(super) fn suggested_diagrams(&self) -> Vec<SuggestedDiagram<'_>> {
        let drafts = self.drafts.iter();
        let batches = drafts.flat_map(|drafts| drafts.store.batches().iter().map(move |batch| (drafts, batch)));
        let drawn = batches.flat_map(|(drafts, batch)| {
            let preview = drafts.previews.get(&batch.id).filter(|preview| preview.revision == batch.revision);
            let conversion = preview.and_then(|preview| preview.conversion.as_ref().ok());
            let drawn = conversion.map(|conversion| conversion.drawn_diagrams(batch)).unwrap_or_default();
            drawn.into_iter().map(|(reference, drawn)| {
                let card = inside::below(&drawn.diagram.subject, &inside::Stop::Diagram { id: drawn.id });
                SuggestedDiagram { batch: &batch.id, reference, card, diagram: drawn.diagram }
            })
        });
        drawn.collect()
    }

    /// The suggestion batch and item a ghost of the picture comes from.
    pub(super) fn ghost_origin(&self, drawn: &str) -> Option<(&draft::Batch, &draft::Item)> {
        let drafts = self.drafts.as_ref()?;
        let (batch, reference) = drafts.drawn.get(drawn)?;
        let batch = drafts.store.get(batch)?;
        let owner = batch.items.iter().find(|item| match item {
            draft::Item::Module(module) => module.reference == *reference || module.points.iter().any(|point| point.reference == *reference),
            other => other.reference() == reference,
        })?;
        Some((batch, owner))
    }

    /// The ref a ghost of this batch's item has in the picture, its own
    /// ref first, else one of its points'.
    fn drawn_refs_of(&self, batch: &str, reference: &str) -> Vec<String> {
        self.drafts.as_ref().map_or_else(Vec::new, |drafts| {
            drafts
                .drawn
                .iter()
                .filter(|(_, (owner, own))| owner == batch && own == reference)
                .map(|(drawn, _)| drawn.clone())
                .collect()
        })
    }
}

/// Why edit mode cannot be offered with this engine answer; `None` when it
/// can. Names the missing capability and where the Toolkit is chosen.
pub(super) fn engine_blocker(engine: Option<&Engine>, wanted: &[&str]) -> Option<String> {
    const CHOOSE: &str = "Choose the BKPT Toolkit under Setup > Tools > BKPT Tools.";
    let Some(engine) = engine else {
        return Some("Checking what the graph engine of the BKPT Toolkit can do.".to_owned());
    };
    match &engine.answer {
        Err(error) => Some(format!("The graph engine (bkpt-system) could not be checked: {error}. {CHOOSE}")),
        Ok((path, known)) => known.missing(wanted).map(|missing| {
            format!(
                "Edit mode needs a BKPT Toolkit whose graph engine (bkpt-system) has the \"{missing}\" capability. {} does not. {CHOOSE}",
                plain_path(path).display()
            )
        }),
    }
}

/// A file name for a new design called `name` in `folder`: its slug, then
/// `-2`, `-3` and so on, skipping any name whose design, links or view
/// file is already there.
pub(super) fn new_design_path(folder: &Path, name: &str) -> Result<PathBuf> {
    let base = declared::slug(name, "design", &HashSet::new());
    for number in 1..=999 {
        let stem = if number == 1 { base.clone() } else { format!("{base}-{number}") };
        let path = folder.join(format!("{stem}.system.json"));
        let taken = [path.clone(), links_file::links_path(&path), view_file::view_path(&path)]
            .iter()
            .map(|candidate| candidate.try_exists())
            .collect::<std::io::Result<Vec<bool>>>()?
            .into_iter()
            .any(|exists| exists);
        if !taken {
            return Ok(path);
        }
    }
    anyhow::bail!("{} already holds 999 designs named {base}. Choose another name.", folder.display())
}

/// Writes a new design under `system-graph/` in the project folder `root`.
/// The file is created, never replaced, and never outside the project.
pub(super) fn write_new_design(root: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let folder = root.join(DESIGN_FOLDER);
    std::fs::create_dir_all(&folder)?;
    let path = new_design_path(&folder, name)?;
    bkpt_system_graph::sidecar::ensure_inside(root, &path)?;
    bkpt_system_graph::sidecar::replace_sidecar(
        &path,
        bytes,
        None,
        &format!("{} appeared while the design was written. Nothing was replaced; start the design again.", path.display()),
    )?;
    Ok(path)
}

/// What the projection says about one element: whether it exists yet,
/// whether it was added by hand, and the start of its intent.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Facts {
    pub(super) planned: bool,
    pub(super) declared: bool,
    pub(super) preview: Option<IntentPreview>,
    /// The ref of a ghost of a suggestion batch, as the picture draws it.
    pub(super) ghost: Option<String>,
    /// Intents a suggestion batch proposes for the element, by drawn ref.
    pub(super) proposed: Vec<DraftIntent>,
}

/// The intents a draft proposes for `element`, from its occurrence's row.
fn proposed_intents(assembly: &Assembly, element: &declared::Element) -> Vec<DraftIntent> {
    assembly
        .instances
        .iter()
        .find(|instance| instance.id == element.occurrence)
        .map(|instance| {
            instance
                .draft_intents
                .iter()
                .filter(|proposed| proposed.contact == element.contact && proposed.relation == element.relation)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn declared_by_hand(provenance: Option<&Value>) -> bool {
    provenance.and_then(|provenance| provenance.get("declared")).and_then(Value::as_bool) == Some(true)
}

pub(super) fn element_facts(assembly: &Assembly, element: &declared::Element) -> Option<Facts> {
    match (&element.contact, &element.relation) {
        (None, None) => {
            let instance = assembly.instances.iter().find(|instance| instance.id == element.occurrence)?;
            let own = assembly.scene(&element.occurrence).and_then(|scene| scene.intent.clone());
            let slot = || {
                let parent = assembly.scene(instance.parent.as_deref()?)?;
                let mount = instance.mount.as_deref()?;
                parent.parts.iter().find(|part| part.id == mount)?.intent.clone()
            };
            Some(Facts {
                planned: !instance.operational(),
                declared: declared::module_entry(&instance.definition).is_some(),
                preview: own.or_else(slot),
                ghost: instance.draft.then(|| instance.reference.clone()).flatten(),
                proposed: proposed_intents(assembly, element),
            })
        }
        (Some(contact), None) => {
            let found = assembly.scene(&element.occurrence)?.contacts.iter().find(|candidate| candidate.id == *contact)?;
            let endpoint = Endpoint { instance: element.occurrence.clone(), contact: contact.clone() };
            let provenance = found.provenance.as_ref();
            let ghost = provenance.and_then(|provenance| provenance.get("draft")).and_then(Value::as_bool) == Some(true);
            Some(Facts {
                planned: !assembly.operational_contact(&endpoint),
                declared: declared_by_hand(provenance),
                preview: found.intent.clone(),
                ghost: ghost
                    .then(|| provenance.and_then(|provenance| provenance.get("ref")).and_then(Value::as_str).map(str::to_owned))
                    .flatten(),
                proposed: proposed_intents(assembly, element),
            })
        }
        (None, Some(relation)) => assembly.connections.iter().find_map(|connection| {
            let Connection::Documented(record) = connection else {
                return None;
            };
            let named = |key: &str| record.provenance.get(key).and_then(Value::as_str);
            (named("occurrence") == Some(element.occurrence.as_str()) && named("relation") == Some(relation.as_str())).then(|| Facts {
                planned: !connection.operational(),
                declared: declared_by_hand(Some(&record.provenance)),
                preview: connection.intent(),
                ghost: connection.draft().then(|| connection.reference().map(str::to_owned)).flatten(),
                proposed: proposed_intents(assembly, element),
            })
        }),
        (Some(_), Some(_)) => None,
    }
}

/// The full intent of `element` from the engine's `context --section intent`
/// reply for its occurrence; `None` when it has none.
pub(super) fn intent_text(reply: &Value, element: &declared::Element) -> Option<String> {
    let rows = reply.get("rows")?.as_array()?;
    let text = |row: &Value| row.get("intent").and_then(Value::as_str).map(str::to_owned);
    let of = |row: &Value, kind: &str| row.get("of").and_then(Value::as_str) == Some(kind);
    match (&element.contact, &element.relation) {
        (Some(contact), _) => rows
            .iter()
            .find(|row| of(row, "contact") && row.get("contact").and_then(Value::as_str) == Some(contact))
            .and_then(text),
        (None, Some(relation)) => rows
            .iter()
            .find(|row| of(row, "relation") && row.get("relation").and_then(Value::as_str) == Some(relation))
            .and_then(text),
        (None, None) => rows
            .iter()
            .find(|row| of(row, "definition"))
            .or_else(|| rows.iter().find(|row| of(row, "slot")))
            .and_then(text),
    }
}

/// The realization and intent of the picked element, as the detail pane
/// draws them.
#[derive(Clone)]
pub(crate) struct IntentShown {
    pub(super) element: declared::Element,
    pub(super) facts: Facts,
    /// The whole intent once known; the preview until then.
    pub(super) text: Option<SharedString>,
    /// The rest of a long intent is being read.
    pub(super) loading: bool,
    /// Why the intent cannot be changed here, if it cannot.
    pub(super) locked: Option<&'static str>,
    /// The field, while the engineer types.
    pub(super) field: Option<Entity<InputState>>,
    /// For a ghost: what the agent suggests and why.
    pub(super) suggestion: Option<Suggestion>,
    /// Intents a suggestion batch proposes for this element, with why.
    pub(super) proposed: Vec<(SharedString, SharedString)>,
}

/// A ghost as the detail pane explains it.
#[derive(Clone)]
pub(crate) struct Suggestion {
    pub(super) label: SharedString,
    pub(super) why: SharedString,
    pub(super) summary: SharedString,
}

/// Whether a long intent (the preview says there is more) could not be
/// read whole: an error, or an empty answer. It is then shown and kept as
/// the preview, never replaced from it.
pub(super) fn intent_unreadable(more: bool, full: &Option<std::result::Result<Option<String>, String>>) -> bool {
    more && matches!(full, Some(Err(_)) | Some(Ok(None)))
}

/// Why a suggestion offers no view edits or route.
pub(super) const SUGGESTION_MENU: &str = "This is a suggestion and is not saved. Keep or discard it in Graph proposals before naming, grouping, hiding or routing it.";

/// Whether `instance`, or its point `contact`, is drawn as a suggestion of
/// an open batch.
pub(super) fn suggested(assembly: &Assembly, instance: &str, contact: Option<&str>) -> bool {
    if assembly.instances.iter().any(|candidate| candidate.id == instance && candidate.draft) {
        return true;
    }
    contact.is_some_and(|contact| {
        let element = declared::Element { occurrence: instance.to_owned(), contact: Some(contact.to_owned()), relation: None };
        element_facts(assembly, &element).is_some_and(|facts| facts.ghost.is_some())
    })
}

/// Where the picture shows each diagram of `batch`, in the words it uses, so
/// that the agent can tell the engineer. `drawn` has the refs of those it
/// shows, and `items` says of the others why it does not.
fn diagram_places(batch: &draft::Batch, topology: &super::topology::Topology, drawn: &HashSet<String>, items: &[GhostItem]) -> Vec<Value> {
    let place = |item: &draft::Item| {
        let draft::Item::Diagram(diagram) = item else { return None };
        let module = diagram.subject.occurrence.as_str();
        let mut place = json!({"ref": diagram.reference, "label": diagram.label});
        match topology.path(module).filter(|_| drawn.contains(&diagram.reference)) {
            Some(route) => {
                let names = route.iter().map(|id| topology.layer_label(id)).chain([diagram.label.as_str()]);
                place["module"] = json!(topology.layer_label(module));
                place["layer"] = json!(names.collect::<Vec<_>>().join(" \u{203a} "));
            }
            None => {
                let item = items.iter().find(|item| item.reference == diagram.reference);
                place["not_drawn"] = json!(item.and_then(|item| item.state.reason()).unwrap_or("Studio has not checked it yet"));
            }
        }
        Some(place)
    };
    batch.items.iter().filter_map(place).collect()
}

impl SystemGraphView {
    pub(super) fn is_suggestion(&self, instance: &str, contact: Option<&str>) -> bool {
        self.assembly.as_ref().is_some_and(|assembly| suggested(assembly, instance, contact))
    }

    /// Follows the picture just installed with the one bench evidence is
    /// made against: it without its ghosts.
    pub(super) fn settle_bench_picture(&mut self) {
        let Some(assembly) = self.assembly.clone() else {
            self.edit.bench = None;
            return;
        };
        let Some(stripped) = assembly.without_drafts() else {
            self.edit.bench = Some(assembly);
            return;
        };
        let unchanged = self.edit.bench.as_deref().is_some_and(|known| {
            matches!((serde_json::to_vec(known), serde_json::to_vec(&stripped)), (Ok(known), Ok(now)) if known == now)
        });
        if !unchanged {
            self.edit.bench = Some(Arc::new(stripped));
        }
    }

    /// The picture without ghosts, for bench evidence and placements.
    pub(super) fn bench_assembly(&self) -> Option<Arc<Assembly>> {
        self.edit.bench.clone()
    }
}

const RECORDED: &str = "Recorded in the design file. Studio changes the intent only of what was added by hand.";
const SUGGESTED: &str = "Suggested by the agent and not saved. Keep or discard it in Graph proposals.";

impl SystemGraphView {
    /// Asks the engine Studio resolves what it can do, off the UI thread.
    /// The answer shown so far stays until the new one arrives.
    pub(super) fn check_engine(&mut self, cx: &mut Context<Self>) {
        self.edit.checking = Some(cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move {
                    super::system_engine_capabilities().await.map_err(|error| format!("{error:#}"))
                })
                .await;
            this.update(cx, |this, cx| {
                // An engine that cannot say it reads links v2 files cannot
                // read them: Studio leaves such a file untouched.
                links_file::set_engine_reads_v2(
                    answer.as_ref().is_ok_and(|(_, known)| known.links.iter().any(|schema| schema == links_file::SCHEMA_V2)),
                );
                this.edit.engine = Some(Engine { answer });
                this.edit.checking = None;
                cx.notify();
            })
            .log_err();
        }));
    }

    /// Why edit mode is not available now, if it is not.
    pub(super) fn edit_blocker(&self) -> Option<String> {
        if let Some(blocker) = engine_blocker(self.edit.engine.as_ref(), &EDIT_FEATURES) {
            return Some(blocker);
        }
        self.document.source_path().is_none().then(|| "Open or start a design first.".to_owned())
    }

    /// Edit mode is on for the open graph.
    pub(crate) fn edit_mode(&self) -> bool {
        self.edit_blocker().is_none()
            && self.document.source_path().is_some_and(|path| self.edit.on.contains(path))
    }

    pub(super) fn set_edit_mode(&mut self, on: bool, cx: &mut Context<Self>) -> std::result::Result<(), String> {
        if on && let Some(blocker) = self.edit_blocker() {
            return Err(blocker);
        }
        let Some(path) = self.document.source_path().map(Path::to_owned) else {
            return Err("Open or start a design first.".to_owned());
        };
        if on {
            self.edit.on.insert(path);
        } else {
            self.edit.on.remove(&path);
            self.edit.field = None;
        }
        // The pane lists planned elements in edit mode only.
        self.invalidate_context();
        cx.notify();
        Ok(())
    }

    /// Why a hand edit that stores links v2 fields (planned, intent) cannot
    /// be written with this engine, if it cannot.
    pub(super) fn links_v2_blocker(&self, op: &declared::EditOp) -> Option<String> {
        use declared::EditOp;
        let wanted: &[&str] = match op {
            EditOp::AddModule { planned, intent, .. }
            | EditOp::AddPoint { planned, intent, .. }
            | EditOp::Connect { planned, intent, .. } => match (*planned, intent.is_some()) {
                (false, false) => return None,
                (true, false) => &["planned"],
                (false, true) => &["intent"],
                (true, true) => &["planned", "intent"],
            },
            EditOp::SetIntent { .. } => &["intent"],
            _ => return None,
        };
        engine_blocker(self.edit.engine.as_ref(), wanted)
    }

    /// The Edit toggle of the top bar. It keeps one width on or off, so its
    /// neighbours never move.
    pub(super) fn edit_toggle(&self, cx: &Context<Self>) -> AnyElement {
        let blocker = self.edit_blocker();
        let on = self.edit_mode();
        let button = Button::new("system-edit-mode")
            .small()
            .w(sp(64.))
            .label("Edit")
            .debug_selector(|| "system-edit-mode".into())
            .tooltip(match &blocker {
                Some(blocker) => blocker.clone(),
                None if on => "Edit mode is on: what you add is planned until you say it exists. Click to turn it off.".to_owned(),
                None => "Turn on edit mode: add planned modules, points and connections and say what they should do.".to_owned(),
            })
            .disabled(blocker.is_some())
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Err(refusal) = view.set_edit_mode(!on, cx) {
                    view.refuse(refusal, cx);
                }
            }));
        if on {
            look::engaged(button.label("Editing"), self.view_radius, cx).into_any_element()
        } else {
            look::quiet(button, self.view_radius, cx).into_any_element()
        }
    }

    /// Why a design cannot be started here, if it cannot.
    fn start_blocker(&self, cx: &App) -> Option<String> {
        if !self.project.read(cx).is_local() {
            return Some("Starting a design needs a project on this machine.".to_owned());
        }
        if self.project_folder(cx).is_none() {
            return Some("Open a project folder to start a design in it.".to_owned());
        }
        engine_blocker(self.edit.engine.as_ref(), &["new"]).or_else(|| engine_blocker(self.edit.engine.as_ref(), &EDIT_FEATURES))
    }

    /// "Start a design" in the empty state: the button, or the name field
    /// once it was pressed.
    pub(super) fn start_design_controls(&self, cx: &Context<Self>) -> AnyElement {
        let blocker = self.start_blocker(cx);
        let radius = self.view_radius;
        if let Some(start) = &self.edit.start {
            let busy = self.edit.start_task.is_some();
            return div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(sp(6.))
                .child(
                    div()
                        .id("system-start-design-name")
                        .debug_selector(|| "system-start-design-name".into())
                        .w(sp(220.))
                        .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                            if event.keystroke.key == "escape" {
                                view.edit.start = None;
                                cx.notify();
                            }
                        }))
                        .child(Input::new(&start.input).small()),
                )
                .child(look::amber(
                    Button::new("system-start-design-create")
                        .small()
                        .label("Create")
                        .debug_selector(|| "system-start-design-create".into())
                        .disabled(busy || blocker.is_some())
                        .on_click(cx.listener(|view, _, window, cx| view.apply_start_design(window, cx))),
                    radius,
                    cx,
                ))
                .child(
                    Button::new("system-start-design-cancel")
                        .small()
                        .ghost()
                        .label("Cancel")
                        .debug_selector(|| "system-start-design-cancel".into())
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.edit.start = None;
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        look::quiet(
            Button::new("system-start-design")
                .small()
                .label("Start a design\u{2026}")
                .debug_selector(|| "system-start-design".into())
                .tooltip(blocker.clone().unwrap_or_else(|| {
                    "Name a new design and draw it by hand in edit mode. It is saved under system-graph/ in this project and becomes the workspace's graph. No sources, git or agent needed.".to_owned()
                }))
                .disabled(blocker.is_some())
                .on_click(cx.listener(|view, _, window, cx| view.begin_start_design(window, cx))),
            radius,
            cx,
        )
        .into_any_element()
    }

    fn begin_start_design(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Design name"));
        input.focus_handle(cx).focus(window, cx);
        let events = cx.subscribe_in(&input, window, |view, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                view.apply_start_design(window, cx);
            }
        });
        self.edit.start = Some(Starting { input, _events: events });
        cx.notify();
    }

    fn apply_start_design(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = &self.edit.start else {
            return;
        };
        let name = start.input.read(cx).value().to_string();
        if let Err(refusal) = self.start_design(name, window, cx) {
            self.refuse(refusal, cx);
        }
    }

    /// Asks the engine for a new design called `name`, writes it under
    /// `system-graph/` in the project folder, links it as the workspace's
    /// graph and opens it with edit mode on. Nothing blocks the UI thread.
    pub(super) fn start_design(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) -> std::result::Result<(), String> {
        let name = name.trim().to_owned();
        if !links_file::plain_label(&name) {
            return Err("The design name must be plain text on one line, 1 to 512 bytes.".to_owned());
        }
        if let Some(blocker) = self.start_blocker(cx) {
            return Err(blocker);
        }
        if self.edit.start_task.is_some() || self.document.busy() || self.document.opening_workspace {
            return Err("System Graph is opening or saving a graph. Try again when it is idle.".to_owned());
        }
        if self.catalog_link_busy() {
            return Err("Another workspace graph link is still being written. Try again in a moment.".to_owned());
        }
        let root = self.project_folder(cx).ok_or("Open a project folder to start a design in it.")?;
        let written = cx.background_spawn(async move {
            let (engine, known) = super::system_engine_capabilities().await?;
            if let Some(missing) = known.missing(&["new"]) {
                anyhow::bail!(
                    "The graph engine {} has no \"{missing}\" capability. Choose the BKPT Toolkit under Setup > Tools > BKPT Tools.",
                    plain_path(&engine).display()
                );
            }
            let bytes = bkpt_toolkit_client::system::new_design(&engine, &name).await?;
            ensure!(super::document::is_design(&bytes), "The graph engine did not answer with a system design");
            let path = write_new_design(&root, &name, &bytes)?;
            super::catalog::store_link(&root, Some(&path))?;
            Ok((path, bytes))
        });
        self.edit.start_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = written.await;
            this.update_in(cx, |this, window, cx| {
                this.edit.start_task = None;
                match result {
                    Ok((path, bytes)) => {
                        this.edit.start = None;
                        this.edit.on.insert(path.clone());
                        this.refresh_graph_files(cx);
                        let opened = this.open_file_reporting(path, bytes, window, cx);
                        cx.spawn(async move |this, cx| {
                            if let Ok(Err(refusal)) = opened.await {
                                this.update(cx, |this, cx| {
                                    this.error = Some(format!("The new design was saved but could not be opened: {refusal}"));
                                    cx.notify();
                                })
                                .log_err();
                            }
                        })
                        .detach();
                    }
                    Err(error) => this.error = Some(format!("The design could not be started: {error:#}")),
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
        Ok(())
    }

    /// The realization and intent of `element` for the detail pane; reads
    /// the rest of a long intent for this element only, off the UI thread.
    pub(super) fn intent_shown(&mut self, element: declared::Element, cx: &mut Context<Self>) -> Option<IntentShown> {
        let assembly = self.assembly.clone()?;
        let facts = element_facts(&assembly, &element)?;
        let editing = self.edit_mode();
        if !editing && !facts.planned && facts.preview.is_none() && facts.proposed.is_empty() {
            return None;
        }
        let suggestion = facts.ghost.as_deref().and_then(|drawn| self.edit.ghost_origin(drawn)).map(|(batch, item)| Suggestion {
            label: item_label(batch, item).into(),
            why: item.why().to_owned().into(),
            summary: batch.summary.clone().into(),
        });
        let proposed: Vec<(SharedString, SharedString)> = facts
            .proposed
            .iter()
            .map(|intent| {
                let text = if intent.more { format!("{}\u{2026}", intent.preview) } else { intent.preview.clone() };
                let why = self.edit.ghost_origin(&intent.reference).map(|(_, item)| item.why().to_owned()).unwrap_or_default();
                (text.into(), why.into())
            })
            .collect();
        let design = self.design_identity()?;
        let key = IntentKey { design, links: self.projected_links(), element: element.clone() };
        // A ghost is not in the design, so the engine has no full intent of
        // it to read: its preview is what there is.
        let more = facts.ghost.is_none() && facts.preview.as_ref().is_some_and(|preview| preview.more);
        let full = self
            .edit
            .intent
            .as_ref()
            .filter(|(known, _)| *known == key)
            .map(|(_, text)| text.clone());
        let in_flight = self.edit.intent_task.as_ref().is_some_and(|(asked, _)| *asked == key);
        if more && full.is_none() && !in_flight {
            self.read_full_intent(key, cx);
        }
        let unreadable = intent_unreadable(more, &full);
        let text: Option<SharedString> = match &full {
            Some(Ok(Some(text))) if more => Some(text.clone().into()),
            _ => facts.preview.as_ref().map(|preview| {
                if preview.more { format!("{}\u{2026}", preview.preview).into() } else { preview.preview.clone().into() }
            }),
        };
        let field = self
            .edit
            .field
            .as_ref()
            .filter(|field| field.element == element && field.design == self.design_identity())
            .map(|field| field.input.clone());
        let locked = if facts.ghost.is_some() {
            Some(SUGGESTED)
        } else if !facts.declared {
            Some(RECORDED)
        } else if !editing {
            Some("Turn on edit mode to change the intent.")
        } else if unreadable {
            // Editing from the preview would cut the intent short.
            Some("The whole intent could not be read from the graph engine, so it cannot be changed here.")
        } else {
            None
        };
        Some(IntentShown {
            element,
            loading: more && !matches!(full, Some(Ok(_))),
            facts,
            text,
            locked,
            field,
            suggestion,
            proposed,
        })
    }

    fn read_full_intent(&mut self, key: IntentKey, cx: &mut Context<Self>) {
        let Some(source) = self.portable_source() else {
            return;
        };
        let options = crate::SystemQueryOptions { section: Some("intent".to_owned()), ..Default::default() };
        let query = self
            .engine_query(source, "context", Some(&key.element.occurrence), None, INTENT_LIMIT, options, cx)
            .including_planned();
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let reply = cx.background_spawn(query.run()).await;
                this.update(cx, |this, cx| {
                    if this.edit.intent_task.as_ref().is_none_or(|(asked, _)| *asked != key) {
                        return;
                    }
                    this.edit.intent_task = None;
                    let text = reply.map(|reply| intent_text(&reply, &key.element)).map_err(|error| format!("{error:#}"));
                    this.edit.intent = Some((key, text));
                    cx.notify();
                })
                .log_err();
            }
        });
        self.edit.intent_task = Some((key, task));
    }

    /// Opens the intent field of an element added by hand, with its whole
    /// intent. Typing changes nothing until the field is committed.
    pub(super) fn begin_intent_edit(&mut self, element: declared::Element, current: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let state = InputState::new(window, cx).auto_grow(2, 8).placeholder("What it should do or how it should behave");
            match &current {
                Some(text) => state.default_value(text.clone()),
                None => state,
            }
        });
        input.focus_handle(cx).focus(window, cx);
        let events = cx.subscribe(&input, |view, _, event: &InputEvent, cx| match event {
            InputEvent::Blur | InputEvent::PressEnter { secondary: true } => view.commit_intent(cx),
            _ => {}
        });
        self.edit.field = Some(IntentField {
            design: self.design_identity(),
            element,
            input,
            original: current,
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn cancel_intent_edit(&mut self, cx: &mut Context<Self>) {
        self.edit.field = None;
        cx.notify();
    }

    /// Saves the field once: one write of the links file through
    /// `EditOp::SetIntent`. An empty field clears the intent. A refusal
    /// keeps the field open with the reason in the error row.
    pub(super) fn commit_intent(&mut self, cx: &mut Context<Self>) {
        let Some(field) = self.edit.field.take() else {
            return;
        };
        if field.design != self.design_identity() {
            cx.notify();
            return;
        }
        let typed = field.input.read(cx).value().to_string();
        let intent = if typed.trim().is_empty() {
            None
        } else {
            match links_file::checked_intent(&typed) {
                Ok(intent) => Some(intent),
                Err(refusal) => {
                    self.error = Some(refusal);
                    self.edit.field = Some(field);
                    cx.notify();
                    return;
                }
            }
        };
        let unchanged = intent.as_deref().map(str::trim_end) == field.original.as_deref().map(str::trim_end);
        if unchanged {
            cx.notify();
            return;
        }
        let op = declared::EditOp::SetIntent { element: field.element.clone(), intent };
        let seen = self.picture_seen();
        if !self.write_declared(op, seen, cx) {
            self.edit.field = Some(field);
        }
        cx.notify();
    }

    /// Undoes one structure edit in the links file: the entries it changed
    /// go back to their earlier values through one guarded write. A refusal
    /// is shown with its reason. A refusal before anything is written hands
    /// the step back, so it stays in the history; one after it is not
    /// tried again.
    pub(super) fn undo_structure(
        &mut self,
        step: Arc<super::document::StructureStep>,
        cx: &mut Context<Self>,
    ) -> std::result::Result<(), Arc<super::document::StructureStep>> {
        let refuse = |view: &mut Self, reason: String, cx: &mut Context<Self>| {
            view.refuse(format!("Could not undo the hand edit: {reason}"), cx);
        };
        if self.document.source_path() != Some(step.design.as_path()) {
            refuse(self, "another design is open.".to_owned(), cx);
            return Err(step);
        }
        if let Some(blocker) = self.links_blocker(cx) {
            refuse(self, blocker.to_owned(), cx);
            return Err(step);
        }
        let (Some(root), Some(assembly)) = (self.design_root(cx), self.assembly.clone()) else {
            return Err(step);
        };
        // What the restored entries may attach to: the picture as drawn now,
        // without the suggestions.
        let graph = declared::Graph::of(&assembly);
        self.edit.undoing = true;
        let undone_step = step.clone();
        let undone = cx.background_spawn(async move {
            let path = links_file::links_path(&step.design);
            let loaded = links_file::load(&path);
            if let Some(warning) = loaded.warning {
                anyhow::bail!(warning);
            }
            let next = bkpt_system_graph::transaction::undo(&loaded.file, &step.transaction, &graph).map_err(anyhow::Error::msg)?;
            bkpt_system_graph::transaction::commit_beside(&step.design, &root, &next, loaded.hash.as_deref())
        });
        cx.spawn(async move |this, cx| {
            let result = undone.await;
            this.update(cx, |this, cx| {
                this.edit.undoing = false;
                match result {
                    Ok(_) => {
                        this.error = None;
                        this.edit.field = None;
                        let what = this.edit.described(&undone_step).unwrap_or_else(|| "a hand edit".to_owned());
                        let restored = this.restore_kept_batch(&undone_step);
                        this.journal_write(journal::Event::Undone { what, restored });
                    }
                    Err(error) if bkpt_system_graph::sidecar::changed_on_disk(&error) => {
                        refuse(this, links_file::ENGINEER_CONFLICT.to_owned(), cx)
                    }
                    Err(error) => refuse(this, format!("{error:#}"), cx),
                }
                this.reproject(cx);
                this.invalidate_context();
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
        Ok(())
    }

    fn catalog_link_busy(&self) -> bool {
        self.catalog.link_busy()
    }

    /// Edit mode as the automation report shows it: on or off, the engine's
    /// capabilities, whether Undo can run, and each module of the open
    /// layer with whether it is planned and its intent preview.
    #[cfg(feature = "automation")]
    pub(crate) fn edit_report(&self) -> Value {
        let engine = self.edit.engine.as_ref().map(|engine| match &engine.answer {
            Ok((path, known)) => serde_json::json!({
                "engine": plain_path(path).display().to_string(),
                "features": known.features,
                "design": known.design,
                "links": known.links,
                "draft": known.draft,
            }),
            Err(error) => serde_json::json!({"error": error}),
        });
        let layer = self.current_instance().map(str::to_owned);
        let modules: Vec<Value> = match (&self.assembly, &layer) {
            (Some(assembly), Some(layer)) => self
                .topology
                .latest()
                .children(layer)
                .iter()
                .filter_map(|id| {
                    let element = declared::Element { occurrence: id.clone(), contact: None, relation: None };
                    let facts = element_facts(assembly, &element)?;
                    let origin = facts.ghost.as_deref().and_then(|drawn| self.edit.drafts.as_ref()?.drawn.get(drawn).cloned());
                    Some(serde_json::json!({
                        "id": id,
                        "label": self.topology.latest().layer_label(id),
                        "planned": facts.planned,
                        "declared": facts.declared,
                        "draft": facts.ghost.is_some(),
                        "ref": origin.as_ref().map(|(_, reference)| reference),
                        "batch": origin.as_ref().map(|(batch, _)| batch),
                        "intent": facts.preview.map(|preview| serde_json::json!({"preview": preview.preview, "more": preview.more})),
                    }))
                })
                .collect(),
            _ => Vec::new(),
        };
        serde_json::json!({
            "on": self.edit_mode(),
            "blocker": self.edit_blocker(),
            "capabilities": engine,
            "can_undo": self.can_undo(),
            "structure_busy": self.edit.structure_busy(),
            "starting": self.edit.start_task.is_some(),
            "layer": layer,
            "modules": modules,
            "drafts": self.draft_list(),
            "draft_busy": self.edit.draft_busy(),
            "intent_field": self.edit.field.as_ref().map(|field| serde_json::json!({
                "occurrence": field.element.occurrence,
                "contact": field.element.contact,
                "relation": field.element.relation,
            })),
        })
    }
}

impl SystemGraphView {
    /// The edit-mode and edits lines as a message would carry them now: for
    /// the page's chat of `conversation` as its thread is known to hold
    /// them, or as for a new thread. `edits_since_start` is the edits line of
    /// a thread told before the first edit, so the journal can be checked.
    #[cfg(feature = "automation")]
    pub(crate) fn edit_lines_report(&self, conversation: Option<&str>, cx: &App) -> Value {
        let known = conversation.and_then(|conversation| super::chat_panel::chat_page(self, cx)?.read(cx).told_state(conversation));
        let (held, told) = known.clone().unwrap_or((None, None));
        let facts = self.edit_mode_facts(cx);
        json!({
            "conversation": conversation,
            "known": known.is_some(),
            "told": told,
            "edit_mode": journal::edit_mode_to_send(facts.as_ref(), conversation.unwrap_or_default(), held.as_deref()),
            "edits": self.edit.journal.line(told),
            "edits_since_start": self.edit.journal.line(Some(0)),
            "journal_last": self.edit.journal.last(),
        })
    }
}

/// What `draft_keep` did: kept and wrote, or waits for the engineer to
/// confirm the items that come along.
pub(crate) enum KeepAnswer {
    Started { kept: Vec<String> },
    NeedsConfirm { also: Vec<String> },
}

impl SystemGraphView {
    /// The name a batch's `base.document` gives the open graph: its design
    /// file relative to the project folder, with `/` between folders.
    pub(crate) fn draft_document(&self, cx: &App) -> Option<String> {
        let path = self.document.source_path()?;
        let plain = plain_path(path);
        let relative = self.design_root(cx).and_then(|root| plain.strip_prefix(plain_path(&root)).ok().map(Path::to_owned));
        Some(match relative {
            Some(relative) => relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            None => view_file::file_name(path),
        })
    }

    /// What a batch's `base` must say for the open graph now: the design,
    /// and the digests of its file and links file as the picture shows them.
    pub(crate) fn draft_base(&self, cx: &App) -> std::result::Result<Value, String> {
        let document = self.draft_document(cx).ok_or(super::NO_OPEN_DESIGN)?;
        let (_, design_sha256) = self.design_identity().ok_or(super::NO_OPEN_DESIGN)?;
        Ok(json!({"document": document, "design_sha256": design_sha256, "links_sha256": self.projected_links()}))
    }

    /// Why no batch can be put on the open graph now, if none can.
    fn draft_blocker(&self, cx: &App) -> Option<String> {
        if let Some(blocker) = self.links_blocker(cx) {
            return Some(blocker.to_owned());
        }
        engine_blocker(self.edit.engine.as_ref(), &["draft", "planned"])
    }

    /// Puts a suggestion batch on the open graph, in memory only: nothing
    /// is written in the project. It is checked against the design and the
    /// links file as the picture shows them, then drawn as ghosts in the
    /// background. `files` are the ones its diagrams name, as they were when
    /// it came in. Answers how the batch was taken; a refusal says why.
    pub(crate) fn draft_put(&mut self, batch: Value, files: &Files, cx: &mut Context<Self>) -> std::result::Result<Value, String> {
        if let Some(blocker) = self.draft_blocker(cx) {
            return Err(blocker);
        }
        let batch = draft::Batch::from_value(batch)?.drawn_from(files);
        if let Some(refusal) = self.keeping_refusal(&batch.id) {
            return Err(refusal);
        }
        let document = self.draft_document(cx).ok_or(super::NO_OPEN_DESIGN)?;
        let (design, design_sha256) = self.design_identity().ok_or(super::NO_OPEN_DESIGN)?;
        if !self.projection_settled() {
            return Err("The graph is being drawn again after a change. Read it again and put the batch then.".to_owned());
        }
        let links_sha256 = self.projected_links();
        let drafts = self.edit.drafts.get_or_insert_with(|| Drafts {
            design: design.clone(),
            store: draft::Store::new(document.clone()),
            previews: HashMap::new(),
            bases: HashMap::new(),
            drawn: Arc::default(),
            task: None,
            waiting: false,
            keeping: None,
        });
        if drafts.design != design || drafts.store.document() != document {
            return Err("The open batches belong to another design. Reopen it, or have the engineer discard them.".to_owned());
        }
        let (id, revision) = (batch.id.clone(), batch.revision);
        let stored = drafts.store.put(batch, &design_sha256, links_sha256.as_deref())?;
        if stored != draft::Stored::Unchanged {
            if self.edit.confirm.as_ref().is_some_and(|confirm| confirm.batch == id) {
                self.edit.confirm = None;
            }
            self.request_ghosts(cx);
        }
        let stored = match stored {
            draft::Stored::New => "new",
            draft::Stored::Replaced => "replaced",
            draft::Stored::Unchanged => "unchanged",
        };
        Ok(json!({"batch": id, "revision": revision, "stored": stored}))
    }

    /// Reads the files the diagrams of `batch` name, off the UI thread.
    fn read_files_of(&self, batch: &draft::Batch, cx: &App) -> Task<Files> {
        match self.design_root(cx).filter(|_| inside::suggests(batch)) {
            Some(root) => {
                let batch = batch.clone();
                cx.background_spawn(async move { inside::files_of(&root, &batch) })
            }
            None => Task::ready(Files::new()),
        }
    }

    /// Why batch `id` cannot be replaced or cleared now: the engineer's Keep
    /// of it is being checked and written.
    fn keeping_refusal(&self, id: &str) -> Option<String> {
        let keeping = self.edit.drafts.as_ref()?.keeping.as_deref()?;
        (keeping == id).then(|| {
            format!("The engineer is keeping items of batch {id} right now. Read it again with draft_read when that is done, then put your revision.")
        })
    }

    /// One open batch as it was put, with each item's state.
    pub(crate) fn draft_read(&self, id: &str) -> std::result::Result<Value, String> {
        let drafts = self.edit.drafts.as_ref().ok_or_else(|| format!("No batch {id} is open."))?;
        let batch = drafts.store.get(id).ok_or_else(|| format!("No batch {id} is open."))?;
        let mut value = serde_json::to_value(batch).map_err(|error| error.to_string())?;
        self.report_states(batch, &mut value);
        Ok(value)
    }

    /// Adds to `reply` the state of each item of `batch`, and where its
    /// diagrams are drawn.
    fn report_states(&self, batch: &draft::Batch, reply: &mut Value) {
        let items = self.ghost_items_of(batch);
        reply["states"] = json!(items.iter().map(item_report).collect::<Vec<_>>());
        let drawn = self.edit.suggested_diagrams().into_iter().filter(|of| of.batch == batch.id).map(|of| of.reference).collect();
        let diagrams = diagram_places(batch, self.topology.latest(), &drawn, &items);
        if !diagrams.is_empty() {
            reply["diagrams"] = json!(diagrams);
        }
    }

    /// Every open batch: id, revision, summary and items with their states.
    pub(crate) fn draft_list(&self) -> Value {
        let batches: Vec<Value> = self
            .edit
            .drafts
            .iter()
            .flat_map(|drafts| drafts.store.batches())
            .map(|batch| {
                json!({
                    "id": batch.id,
                    "revision": batch.revision,
                    "summary": batch.summary,
                    "conversation": batch.conversation,
                    "items": self.ghost_items_of(batch).iter().map(item_report).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!(batches)
    }

    /// Discards a whole batch, or some of its items with every item that
    /// needs them. Nothing is written in the project. Answers what went.
    pub(crate) fn draft_clear(&mut self, id: &str, items: Option<Vec<String>>, cx: &mut Context<Self>) -> std::result::Result<Value, String> {
        let drafts = self.edit.drafts.as_mut().ok_or_else(|| format!("No batch {id} is open."))?;
        if drafts.keeping.is_some() {
            return Err("A Keep is being written. Try again when it is done.".to_owned());
        }
        let answer = match items {
            None => {
                let batch = drafts.store.remove(id).ok_or_else(|| format!("No batch {id} is open."))?;
                drafts.previews.remove(id);
                json!({"discarded": batch.items.iter().map(|item| item.reference()).collect::<Vec<_>>(), "also": [], "left": null})
            }
            Some(references) => {
                let batch = drafts.store.get(id).ok_or_else(|| format!("No batch {id} is open."))?;
                let chosen: Vec<String> = references.iter().map(|reference| batch.owner_of(reference)).collect();
                let (removed, left) = drafts.store.discard_items(id, &references)?;
                if left.is_none() {
                    drafts.previews.remove(id);
                }
                let also: Vec<&String> = removed.iter().filter(|reference| !chosen.contains(reference)).collect();
                json!({"discarded": removed, "also": also, "left": left})
            }
        };
        if self.edit.confirm.as_ref().is_some_and(|confirm| confirm.batch == id) {
            self.edit.confirm = None;
        }
        self.request_ghosts(cx);
        cx.notify();
        Ok(answer)
    }

    /// Each item of `batch` with its state, as the list shows it now.
    pub(super) fn ghost_items_of(&self, batch: &draft::Batch) -> Vec<GhostItem> {
        let design = self.design_identity().map(|(_, hash)| hash).unwrap_or_default();
        let preview = self.edit.drafts.as_ref().and_then(|drafts| drafts.previews.get(&batch.id));
        ghost_items(batch, preview, &design, self.projected_links().as_deref())
    }

    /// The open batches a redraw of the document draws with it.
    pub(super) fn ghost_batches(&self) -> Option<GhostBatches> {
        let drafts = self.edit.drafts.as_ref()?;
        (self.document.source_path() == Some(drafts.design.as_path()) && !drafts.store.is_empty())
            .then(|| GhostBatches { batches: drafts.store.batches().to_vec() })
    }

    /// Draws the open batches again as ghosts, in the background: one
    /// request runs and at most one waits, and the newest wins. Until the
    /// new picture is ready the one shown stays, never dimmed.
    pub(super) fn request_ghosts(&mut self, cx: &mut Context<Self>) {
        let ghosts_drawn = self.assembly.as_ref().is_some_and(|assembly| assembly.draft.is_some());
        let shown = match (self.document.design(), self.design_identity(), self.assembly.clone()) {
            (Some(design), Some((path, hash)), Some(assembly)) => Some((design, path, hash, assembly)),
            _ => None,
        };
        let links_sha256 = self.projected_links();
        let marker = self.document.drawing_marker();
        let Some(drafts) = self.edit.drafts.as_mut() else {
            return;
        };
        if drafts.task.is_some() {
            drafts.waiting = true;
            return;
        }
        if drafts.store.is_empty() && !ghosts_drawn {
            drafts.previews.clear();
            drafts.bases.clear();
            drafts.drawn = Arc::default();
            return;
        }
        let Some((design, path, design_sha256, assembly)) = shown.filter(|(_, path, _, _)| *path == drafts.design) else {
            return;
        };
        let batches = drafts.store.batches().to_vec();
        drafts.task = Some(cx.spawn(async move |this, cx| {
            let drawing = cx
                .background_spawn(async move {
                    draw_drafts(DraftInputs {
                        design,
                        design_sha256,
                        design_name: view_file::file_name(&path),
                        links: links_file::links_path(&path),
                        links_sha256,
                        graph: declared::Graph::of(&assembly),
                        batches,
                    })
                    .await
                })
                .await;
            this.update(cx, |this, cx| this.finish_ghosts(marker, drawing, cx)).log_err();
        }));
        cx.notify();
    }

    fn finish_ghosts(&mut self, marker: (uuid::Uuid, Option<String>, Option<String>), drawing: Result<Drawing>, cx: &mut Context<Self>) {
        let Some(drafts) = self.edit.drafts.as_mut() else {
            return;
        };
        drafts.task = None;
        if std::mem::take(&mut drafts.waiting) {
            self.request_ghosts(cx);
            cx.notify();
            return;
        }
        // A redraw of the document since draws the batches with it.
        if self.document.drawing_marker() != marker {
            cx.notify();
            return;
        }
        match drawing {
            Ok(drawing) => self.install_ghosts(drawing, cx),
            Err(error) if error.downcast_ref::<Superseded>().is_some() => {}
            Err(error) => self.error = Some(format!("The suggestions could not be drawn: {error:#}")),
        }
        cx.notify();
    }

    fn install_ghosts(&mut self, drawing: Drawing, cx: &mut Context<Self>) {
        if let Some(drafts) = self.edit.drafts.as_mut() {
            let bases = drawing.previews.iter().filter_map(|(id, preview)| Some((id.clone(), preview.conversion.as_ref().ok()?.clone())));
            drafts.bases = bases.collect();
            drafts.previews = drawing.previews;
            drafts.drawn = Arc::new(drawing.drawn);
        }
        self.install_reprojected(drawing.assembly);
        self.note_refresh();
        // An agent waits for its diagrams, whether or not a window shows them.
        self.refresh_proposals(cx);
        self.refresh_inside(cx);
    }

    /// The files the diagrams of open batches name were read: the batches
    /// that are still drawn from the same conversion take what was found.
    pub(super) fn install_proven(&mut self, proven: Vec<inside::Proven>) {
        let Some(drafts) = self.edit.drafts.as_mut().filter(|_| !proven.is_empty()) else {
            return;
        };
        for inside::Proven { batch, revision, base, conversion } in proven {
            if drafts.bases.get(&batch).is_some_and(|now| Arc::ptr_eq(now, &base))
                && let Some(preview) = drafts.previews.get_mut(&batch).filter(|preview| preview.revision == revision)
            {
                preview.conversion = Ok(conversion);
            }
        }
        self.note_refresh();
    }

    /// The document was drawn again: with its ghosts when they could be
    /// drawn, otherwise without them. Batches that changed meanwhile are
    /// drawn again.
    pub(super) fn install_with_ghosts(&mut self, base: Assembly, drawing: Result<Drawing>, versions: &[(String, u32)], cx: &mut Context<Self>) {
        match drawing {
            Ok(drawing) => self.install_ghosts(drawing, cx),
            Err(error) => {
                if error.downcast_ref::<Superseded>().is_none() {
                    self.error = Some(format!("The suggestions could not be drawn: {error:#}"));
                }
                if let Some(drafts) = self.edit.drafts.as_mut() {
                    drafts.drawn = Arc::default();
                }
                self.install_reprojected(base);
            }
        }
        let now = self.edit.drafts.as_ref().map(|drafts| versions_of(&drafts.store)).unwrap_or_default();
        if now != versions {
            self.request_ghosts(cx);
        }
    }

    /// A design opened: the batches of another design go, and those of
    /// this one are drawn on it.
    pub(super) fn ghosts_after_open(&mut self, cx: &mut Context<Self>) {
        let same = self
            .edit
            .drafts
            .as_ref()
            .is_some_and(|drafts| self.document.source_path() == Some(drafts.design.as_path()));
        if same {
            self.request_ghosts(cx);
        } else {
            self.edit.forget_ghosts();
        }
    }

    /// Why opening `chosen` would lose the open batches, for the engineer
    /// to confirm; `None` when it would not.
    pub(super) fn ghosts_lost_by_opening(&self, chosen: Option<&Path>) -> Option<String> {
        let drafts = self.edit.drafts.as_ref().filter(|drafts| !drafts.store.is_empty())?;
        if chosen.is_some_and(|chosen| chosen == drafts.design.as_path()) {
            return None;
        }
        let count = drafts.store.batches().len();
        Some(format!(
            "{count} suggestion {} from the agent {} open on this graph. Suggestions are held only while the graph is open; opening another design discards them. Nothing in the project changes.",
            if count == 1 { "batch" } else { "batches" },
            if count == 1 { "is" } else { "are" },
        ))
    }

    pub(super) fn discard_all_ghosts(&mut self, cx: &mut Context<Self>) {
        self.edit.forget_ghosts();
        cx.notify();
    }

    /// Why the agent may not open another design now: the engineer has
    /// suggestions open that only Studio's memory holds.
    pub(crate) fn open_suggestions(&self) -> Option<String> {
        let drafts = self.edit.drafts.as_ref().filter(|drafts| !drafts.store.is_empty())?;
        Some(format!(
            "{} suggestion batches are open on the graph and live only in Studio's memory. The engineer must keep or discard them in Graph proposals before another graph opens.",
            drafts.store.batches().len()
        ))
    }

    /// Keeps the chosen items of a batch, and what they need, as planned
    /// hand edits: one guarded write of the links file and one Undo step.
    /// When the selection grows, nothing happens until it is confirmed.
    pub(crate) fn draft_keep(&mut self, id: &str, selection: draft::Selection, confirmed: bool, cx: &mut Context<Self>) -> std::result::Result<KeepAnswer, String> {
        if let Some(blocker) = self.draft_blocker(cx) {
            return Err(blocker);
        }
        if self.edit.structure_busy() {
            return Err("Another hand edit or Undo is being written. Try again when it is done.".to_owned());
        }
        let (Some(design), Some((design_path, design_sha256)), Some(root)) = (self.document.design(), self.design_identity(), self.design_root(cx)) else {
            return Err(super::NO_OPEN_DESIGN.to_owned());
        };
        let links_sha256 = self.projected_links();
        let drafts = self.edit.drafts.as_ref().ok_or_else(|| format!("No batch {id} is open."))?;
        if drafts.keeping.is_some() {
            return Err("A Keep is being written. Try again when it is done.".to_owned());
        }
        let batch = drafts.store.get(id).cloned().ok_or_else(|| format!("No batch {id} is open."))?;
        let conversion = match drafts.previews.get(id).filter(|preview| preview.revision == batch.revision).map(|preview| &preview.conversion) {
            Some(Ok(conversion)) if conversion.is_current(&design_sha256, links_sha256.as_deref()) => conversion.clone(),
            Some(Ok(_)) => return Err("The design or the links file changed since this batch was checked. Wait until it is checked again.".to_owned()),
            Some(Err(reason)) => return Err(format!("Batch {id} cannot be kept: {reason}")),
            None => return Err("This revision of the batch is still being checked. Try again in a moment.".to_owned()),
        };
        let items = self.ghost_items_of(&batch);
        let kept = match &selection {
            draft::Selection::All => {
                let kept: Vec<String> = items.iter().filter(|item| item.keepable).map(|item| item.reference.clone()).collect();
                if kept.is_empty() {
                    return Err("Nothing in this batch can be kept.".to_owned());
                }
                kept
            }
            draft::Selection::Items(references) => {
                let (kept, also) = batch.keep_closure(references)?;
                for reference in &kept {
                    let item = items.iter().find(|item| item.reference == *reference).ok_or_else(|| format!("This batch has no item {reference}."))?;
                    if !item.keepable {
                        let reason = item.state.reason().map_or_else(|| "it is still being checked".to_owned(), str::to_owned);
                        return Err(format!("{reference} cannot be kept: {reason}"));
                    }
                }
                if !also.is_empty() && !confirmed {
                    let chosen = kept.iter().filter(|reference| !also.contains(reference)).cloned().collect();
                    self.edit.confirm = Some(Confirm { batch: id.to_owned(), revision: batch.revision, keep: true, chosen, also: also.clone() });
                    cx.notify();
                    return Ok(KeepAnswer::NeedsConfirm { also });
                }
                kept
            }
        };
        self.edit.confirm = None;
        // Exactly the items counted now: an item whose state changes by the
        // time the engine checks again refuses the Keep, naming it.
        let selection = draft::Selection::Items(kept.clone());
        let draws = kept.iter().any(|reference| matches!(batch.item(reference), Some(draft::Item::Diagram(_))));
        let diagrams = match (draws, self.links_file(), self.assembly.clone()) {
            (false, ..) => None,
            (true, Some((links, _)), Some(assembly)) => {
                let (links, view) = (links.clone(), self.document.view.clone());
                Some(DiagramCheck { links, spelling: self.spelling(cx), assembly, view, taken: self.edit.drawn_diagram_ids(&batch.id) })
            }
            _ => return Err("The links file is still being read. Try again in a moment.".to_owned()),
        };
        let kept_selection = selection.clone();
        let job = KeepJob { design_path: design_path.clone(), root, design, batch: batch.clone(), conversion, selection, diagrams };
        if let Some(drafts) = self.edit.drafts.as_mut() {
            drafts.keeping = Some(batch.id.clone());
        }
        self.edit.write_started();
        let written = cx.background_spawn(keep_in_background(job));
        cx.spawn(async move |this, cx| {
            let result = written.await;
            this.update(cx, |this, cx| {
                this.edit.write_finished();
                if let Some(drafts) = this.edit.drafts.as_mut() {
                    drafts.keeping = None;
                }
                let mut only_diagrams = false;
                match result {
                    Ok(Keeping { structure, diagrams }) => {
                        only_diagrams = structure.is_none();
                        if let Some(kept) = structure {
                            this.after_keep(design_path.clone(), batch.clone(), kept);
                        }
                        // As with the other part, not on another design.
                        if let Some(conversion) = diagrams.filter(|_| this.document.source_path() == Some(design_path.as_path())) {
                            this.after_keep_of_diagrams(&batch, &conversion, &kept_selection, cx);
                        }
                    }
                    Err(error) => {
                        this.error = Some(if bkpt_system_graph::sidecar::changed_on_disk(&error) {
                            format!("Nothing was kept: {}", links_file::ENGINEER_CONFLICT)
                        } else {
                            format!("Nothing was kept: {error:#}")
                        })
                    }
                }
                if only_diagrams {
                    this.request_ghosts(cx);
                } else {
                    this.reproject(cx);
                }
                this.invalidate_context();
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
        Ok(KeepAnswer::Started { kept })
    }

    /// A Keep was written: it becomes one Undo step that remembers the
    /// batch as it was, and the batch is replaced by what is left of it,
    /// unless the agent sent a newer revision meanwhile.
    fn after_keep(&mut self, design: PathBuf, before: draft::Batch, kept: draft::Kept) {
        self.error = None;
        // Another design opened meanwhile: its history, journal and batches
        // are not this Keep's.
        if self.document.source_path() != Some(design.as_path()) {
            return;
        }
        let event = journal::kept(&before.id, before.revision, &kept);
        // Undo puts the batch back only over the rest this Keep left open;
        // when the agent's newer revision stayed instead, nothing matches.
        let left = self.keep_rest(&before, kept.remaining.clone());
        if !kept.transaction.is_empty() {
            let step = self.document.record_structure_step(super::document::StructureStep { design, transaction: kept.transaction.clone() });
            self.edit.restores.retain(|(step, _)| step.strong_count() > 0);
            self.edit.restores.push((Arc::downgrade(&step), Restore { batch: before.clone(), left }));
            self.edit.describe_step(&step, format!("the Keep from batch {:?} revision {}", before.id, before.revision));
        }
        self.journal_write(event);
    }

    /// The diagrams of a Keep go in the view file as it is now, as one Undo
    /// step after the one of the links file.
    fn after_keep_of_diagrams(&mut self, before: &draft::Batch, conversion: &draft::Conversion, selection: &draft::Selection, cx: &mut Context<Self>) {
        let Some(drafts) = self.edit.drafts.as_mut() else {
            return;
        };
        match keep_drawn(&mut drafts.store, before, conversion, selection, &self.document.view) {
            Ok(None) => {}
            Ok(Some(KeptDrawn { view, restore, kept })) => {
                let left = restore.as_ref().and_then(|restore| restore.left);
                if left.is_none() {
                    drafts.previews.remove(&before.id);
                }
                let revision = restore.as_ref().map_or(before.revision, |restore| restore.batch.revision);
                self.replace_view(view, restore, cx);
                self.journal_write(journal::Event::Kept { batch: before.id.clone(), revision, kept, left });
            }
            Err(refusal) => self.error = Some(format!("The diagrams were not kept: {refusal}")),
        }
    }

    /// Undo of a Keep of diagrams: the batch is open again as it was.
    pub(super) fn reopen_kept_batch(&mut self, restore: Restore, cx: &mut Context<Self>) {
        let (id, revision) = (restore.batch.id.clone(), restore.batch.revision);
        let what = format!("the Keep of diagrams from batch {id:?} revision {revision}");
        let restored = self.put_back(restore);
        self.journal_write(journal::Event::Undone { what, restored });
        self.request_ghosts(cx);
    }

    /// The batch a Keep took is replaced by what is left of it, unless the
    /// agent sent a newer revision meanwhile. Answers the revision of the
    /// rest it stored, if it stored one.
    fn keep_rest(&mut self, before: &draft::Batch, remaining: Option<draft::Batch>) -> Option<u32> {
        let drafts = self.edit.drafts.as_mut()?;
        if drafts.store.get(&before.id).map(|open| open.revision) != Some(before.revision) {
            return None;
        }
        drafts.store.remove(&before.id);
        drafts.previews.remove(&before.id);
        let rest = remaining?;
        let revision = rest.revision;
        let (design_sha256, links_sha256) = (rest.base.design_sha256.clone(), rest.base.links_sha256.clone());
        match drafts.store.put(rest, &design_sha256, links_sha256.as_deref()) {
            Ok(_) => Some(revision),
            Err(refusal) => {
                self.error = Some(format!("The rest of the batch could not stay open: {refusal}"));
                None
            }
        }
    }

    /// An undone Keep puts its batch back as ghosts, when the batch open
    /// with its id is still what the Keep left.
    /// Answers the batch and revision put back, if one was.
    pub(super) fn restore_kept_batch(&mut self, step: &Arc<super::document::StructureStep>) -> Option<(String, u32)> {
        let index = self
            .edit
            .restores
            .iter()
            .position(|(recorded, _)| recorded.upgrade().is_some_and(|recorded| Arc::ptr_eq(&recorded, step)))?;
        let (_, restore) = self.edit.restores.remove(index);
        self.edit.drafts.as_ref().filter(|drafts| drafts.design == step.design)?;
        self.put_back(restore)
    }

    /// Answers the batch and revision put back, if it was.
    fn put_back(&mut self, restore: Restore) -> Option<(String, u32)> {
        let drafts = self.edit.drafts.as_mut()?;
        drafts.previews.remove(&restore.batch.id);
        let put_back = (restore.batch.id.clone(), restore.batch.revision);
        match drafts.store.restore(restore.batch, restore.left) {
            Ok(()) => Some(put_back),
            Err(refusal) => {
                self.error = Some(format!("The Keep was undone, but its suggestions were not put back: {refusal}"));
                None
            }
        }
    }

    /// Records what the engineer just wrote, after the write succeeded. The
    /// batches it leaves needing refresh are recorded once the suggestions
    /// are drawn again on the new file.
    pub(super) fn journal_write(&mut self, event: journal::Event) {
        self.edit.journal.record(event);
    }

    /// After the suggestions were drawn: the batches that now have items
    /// needing refresh and did not before are recorded for the chats.
    fn note_refresh(&mut self) {
        let now: BTreeSet<String> = self
            .edit
            .drafts
            .iter()
            .flat_map(|drafts| drafts.store.batches())
            .filter(|batch| {
                // One still being checked is told of when that is done.
                let before = self.edit.needs_refresh.contains(&batch.id);
                let needs = |item: &GhostItem| matches!(item.state, GhostState::NeedsRefresh(_)) || (before && item.state == GhostState::Checking);
                self.ghost_items_of(batch).iter().any(needs)
            })
            .map(|batch| batch.id.clone())
            .collect();
        let newly: Vec<String> = now.difference(&self.edit.needs_refresh).cloned().collect();
        if !newly.is_empty() {
            self.edit.journal.record(journal::Event::NeedsRefresh(newly));
        }
        self.edit.needs_refresh = now;
    }

    /// The engineer's Discard of a whole batch or of some of its items.
    /// The agent's own clear goes through `draft_clear` and is not told back.
    pub(crate) fn engineer_discard(&mut self, id: &str, items: Option<Vec<String>>, cx: &mut Context<Self>) -> std::result::Result<Value, String> {
        let whole = items.is_none();
        let answer = self.draft_clear(id, items, cx)?;
        let items = if whole {
            Vec::new()
        } else {
            answer["discarded"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
        };
        let left = answer["left"].as_u64().and_then(|revision| u32::try_from(revision).ok());
        self.edit.journal.record(journal::Event::Discarded { batch: id.to_owned(), items, left });
        Ok(answer)
    }

    /// What the edit-mode line says about the open graph; `None` while edit
    /// mode is off.
    pub(crate) fn edit_mode_facts(&self, cx: &App) -> Option<journal::EditMode> {
        if !self.edit_mode() {
            return None;
        }
        let document = self.draft_document(cx)?;
        let layer = self.current_instance().map(|instance| {
            let name = self.topology.latest().layer_label(instance);
            (instance.to_owned(), [name.to_owned(), self.inside.words()].join(": ").trim_end_matches(": ").to_owned())
        });
        let batches = self
            .edit
            .drafts
            .iter()
            .filter(|drafts| self.document.source_path() == Some(drafts.design.as_path()))
            .flat_map(|drafts| drafts.store.batches())
            .map(|batch| journal::OpenBatch {
                id: batch.id.clone(),
                revision: batch.revision,
                conversation: batch.conversation.clone(),
                items: batch.items.len(),
                needs_refresh: self.edit.needs_refresh.contains(&batch.id),
            })
            .collect();
        Some(journal::EditMode { document, layer, batches })
    }

    /// Asks the engineer to confirm a Keep or Discard that takes more
    /// items along, or does it at once when nothing comes along.
    pub(super) fn confirm_ghosts(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.edit.confirm.take() else {
            return;
        };
        let current = self.edit.drafts.as_ref().and_then(|drafts| drafts.store.get(&confirm.batch)).map(|batch| batch.revision);
        if current != Some(confirm.revision) {
            self.error = Some("The batch changed since. Choose the items again.".to_owned());
            cx.notify();
            return;
        }
        let result = if confirm.keep {
            self.draft_keep(&confirm.batch, draft::Selection::Items(confirm.chosen), true, cx).map(|_| ())
        } else {
            self.engineer_discard(&confirm.batch, Some(confirm.chosen), cx).map(|_| ())
        };
        if let Err(refusal) = result {
            self.error = Some(refusal);
        }
        cx.notify();
    }

    /// Discard from the list: one item, after saying which items that
    /// need it go too.
    pub(super) fn discard_ghost_item(&mut self, id: &str, reference: &str, cx: &mut Context<Self>) {
        let Some(batch) = self.edit.drafts.as_ref().and_then(|drafts| drafts.store.get(id)) else {
            return;
        };
        let chosen = vec![reference.to_owned()];
        match batch.discarding(&chosen) {
            Ok(removed) if removed.len() > 1 => {
                let also = removed.into_iter().filter(|other| other != reference).collect();
                self.edit.confirm = Some(Confirm { batch: id.to_owned(), revision: batch.revision, keep: false, chosen, also });
            }
            Ok(_) => {
                if let Err(refusal) = self.engineer_discard(id, Some(chosen), cx) {
                    self.error = Some(refusal);
                }
            }
            Err(refusal) => self.error = Some(refusal),
        }
        cx.notify();
    }

    /// Shows the ghost of an item of a batch, opening its layer when it is
    /// on another.
    pub(super) fn reveal_ghost(&mut self, id: &str, reference: &str, cx: &mut Context<Self>) {
        let Some(assembly) = self.assembly.clone() else {
            return;
        };
        let drawn = self.edit.drawn_refs_of(id, reference);
        let mut module = assembly
            .instances
            .iter()
            .find(|instance| instance.reference.as_ref().is_some_and(|own| drawn.contains(own)))
            .map(|instance| instance.id.clone());
        if module.is_none() {
            module = assembly.connections.iter().find_map(|connection| {
                connection.reference().filter(|own| drawn.iter().any(|drawn| drawn == own))?;
                Some(connection.ends()[0].instance.clone())
            });
        }
        if module.is_none() {
            module = assembly.scenes.iter().find_map(|scene| {
                scene.contacts.iter().find_map(|contact| {
                    let provenance = contact.provenance.as_ref()?;
                    let own = provenance.get("ref").and_then(Value::as_str)?;
                    drawn.iter().any(|drawn| drawn == own).then(|| provenance.get("occurrence").and_then(Value::as_str).map(str::to_owned))?
                })
            });
        }
        if module.is_none()
            && let Some(draft::Item::Intent(change)) = self.edit.drafts.as_ref().and_then(|drafts| drafts.store.get(id)).and_then(|batch| batch.item(reference))
        {
            module = Some(change.subject.occurrence.clone());
        }
        let diagram = self.edit.suggested_diagrams().into_iter().find(|of| of.batch == id && of.reference == reference).map(|of| of.card);
        if let Some(card) = diagram {
            self.open_inside(&card);
            self.error = None;
            cx.notify();
            return;
        }
        match module {
            Some(module) => {
                super::layers::matrix::reveal(self, &module, reference.to_owned());
                self.error = None;
            }
            None => self.error = Some(format!("{reference} is not drawn in the picture.")),
        }
        cx.notify();
    }
}

/// A suggestion write the agent asks for. Neither one writes the project.
#[derive(Clone, Debug)]
pub(crate) enum DraftWrite {
    /// A batch in the `draft::Batch` JSON form.
    Put(Value),
    /// A whole batch, or some of its items with what needs them.
    Clear { id: String, items: Option<Vec<String>> },
}

/// An agent's suggestion write checked against the open graph, and what
/// the engineer is asked before it is shown.
pub(crate) struct AgentDraft {
    write: DraftWrite,
    conversation: String,
    design: PathBuf,
    /// The design file, relative to the project folder: what a permission
    /// rule matches besides the operation.
    pub(crate) document: String,
    pub(crate) question: String,
    pub(crate) details: String,
    /// The files its diagrams name.
    files: Files,
}

/// How long the agent's `draft_put` waits for the picture to draw a batch
/// before it answers that the preview is still being drawn.
pub(crate) const PREVIEW_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

impl SystemGraphView {
    /// Checks an agent's suggestion write before the engineer is asked: the
    /// graph can take it, the batch is well formed, and a batch it replaces
    /// or clears is this conversation's. The tool fills `conversation`, and
    /// `base` when the agent left it out; a `base` it sent is kept, so a
    /// batch planned against an older graph is refused. The files its
    /// diagrams name are read at once, so that one that changes while the
    /// engineer decides is noticed.
    pub(crate) fn plan_agent_draft(&self, conversation: &str, write: DraftWrite, cx: &App) -> std::result::Result<Task<AgentDraft>, String> {
        if let Some(blocker) = self.draft_blocker(cx) {
            return Err(blocker);
        }
        let (design, _) = self.design_identity().ok_or(super::NO_OPEN_DESIGN)?;
        let document = self.draft_document(cx).ok_or(super::NO_OPEN_DESIGN)?;
        if let Some(drafts) = &self.edit.drafts
            && (drafts.design != design || drafts.store.document() != document)
        {
            return Err("The open batches belong to another design. Reopen it, or have the engineer discard them.".to_owned());
        }
        let store = self.edit.drafts.as_ref().map(|drafts| &drafts.store);
        let writable = |id: &str| store.map_or(Ok(()), |store| store.writable_by(id, conversation));
        let mut reading = Task::ready(Files::new());
        let (write, question, details) = match write {
            DraftWrite::Put(mut value) => {
                if !value.is_object() {
                    return Err("draft_put needs draft: the batch object, with id, revision, summary and items.".to_owned());
                }
                value["conversation"] = json!(conversation);
                if value.get("base").is_none_or(Value::is_null) {
                    value["base"] = self.draft_base(cx)?;
                }
                let batch = draft::Batch::from_value(value.clone())?;
                batch.validate()?;
                writable(&batch.id)?;
                if let Some(refusal) = self.keeping_refusal(&batch.id) {
                    return Err(refusal);
                }
                reading = self.read_files_of(&batch, cx);
                let mut details = vec![format!("Batch {} revision {}: {}", batch.id, batch.revision, draft::one_line(&batch.summary))];
                details.extend(batch.items.iter().map(|item| {
                    format!("- {} {}: {}", item_kind(item), draft::one_line(&item_label(&batch, item)), draft::one_line(item.why()))
                }));
                (
                    DraftWrite::Put(value),
                    "Show the agent's suggestions on the graph? Nothing is saved until you keep them.".to_owned(),
                    details.join("\n"),
                )
            }
            DraftWrite::Clear { id, items } => {
                let batch = store.and_then(|store| store.get(&id)).ok_or_else(|| format!("No batch {id} is open."))?;
                writable(&id)?;
                if let Some(refusal) = self.keeping_refusal(&id) {
                    return Err(refusal);
                }
                let details = match &items {
                    None => format!("Batch {id} revision {}: {}", batch.revision, draft::one_line(&batch.summary)),
                    Some(references) => format!("Batch {id} revision {}: items {}", batch.revision, draft::one_line(&references.join(", "))),
                };
                (DraftWrite::Clear { id, items }, "Clear the agent's suggestions from the graph? Nothing in the project changes.".to_owned(), details)
            }
        };
        let conversation = conversation.to_owned();
        Ok(cx.spawn(async move |_| {
            let files = reading.await;
            AgentDraft { write, conversation, design, document, question, details, files }
        }))
    }

    /// Applies a write the engineer allowed, checked again against the
    /// graph now. Answers how the batch was taken, or what was cleared.
    pub(crate) fn apply_agent_draft(&mut self, planned: AgentDraft, cx: &mut Context<Self>) -> std::result::Result<Value, String> {
        if self.design_identity().map(|(design, _)| design) != Some(planned.design.clone()) {
            return Err("Another design was opened while this was being confirmed. Nothing was shown.".to_owned());
        }
        let writable = |view: &Self, id: &str| {
            view.edit.drafts.as_ref().map_or(Ok(()), |drafts| drafts.store.writable_by(id, &planned.conversation))
        };
        match planned.write {
            DraftWrite::Put(value) => {
                let id = value.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                writable(self, &id)?;
                let mut reply = self.draft_put(value, &planned.files, cx)?;
                reply["base"] = self.draft_base(cx)?;
                Ok(reply)
            }
            DraftWrite::Clear { id, items } => {
                writable(self, &id)?;
                self.draft_clear(&id, items, cx)
            }
        }
    }

    /// The batch `id` with its item states, or every open batch with the
    /// base a new batch is planned against. Each says whether it is this
    /// conversation's to change.
    pub(crate) fn agent_draft_read(&self, conversation: &str, id: Option<&str>, cx: &App) -> std::result::Result<Value, String> {
        let base = self.draft_base(cx).ok();
        match id {
            Some(id) => {
                let mut value = self.draft_read(id)?;
                value["yours"] = json!(value["conversation"].as_str() == Some(conversation));
                value["current_base"] = json!(base);
                Ok(value)
            }
            None => {
                let mut batches = self.draft_list();
                for batch in batches.as_array_mut().into_iter().flatten() {
                    batch["yours"] = json!(batch["conversation"].as_str() == Some(conversation));
                }
                Ok(json!({"batches": batches, "base": base}))
            }
        }
    }

    /// The chat that sent batch `id`, and the cards of its diagrams.
    pub(crate) fn diagram_cards_of(&self, id: &str) -> Option<(String, Vec<String>)> {
        let batch = self.edit.store()?.get(id)?;
        let cards = self.edit.suggested_diagrams().into_iter().filter(|of| of.batch == id).map(|of| of.card);
        Some((batch.conversation.clone(), cards.collect()))
    }

    /// Adds to `reply` what became of batch `id` at `revision`, once the
    /// picture has checked that revision. Says whether it has.
    pub(crate) fn report_drawn(&self, id: &str, revision: u32, reply: &mut Value) -> bool {
        let batch = self.edit.store().and_then(|store| store.get(id)).filter(|batch| batch.revision == revision);
        let checked = batch.filter(|batch| self.ghost_items_of(batch).iter().all(|item| item.state != GhostState::Checking));
        let Some(batch) = checked else { return false };
        self.report_states(batch, reply);
        true
    }
}

fn versions_of(store: &draft::Store) -> Vec<(String, u32)> {
    versions(store.batches())
}

fn item_report(item: &GhostItem) -> Value {
    json!({
        "ref": item.reference,
        "kind": item.kind,
        "label": item.label,
        "why": item.why,
        "state": item.state.name(),
        "reason": item.state.reason(),
        "keepable": item.keepable,
    })
}

impl SystemGraphView {
    /// The `draft_put` operation of the `system-graph-edit` automation hook.
    /// A refusal is the reply's `error`.
    #[cfg(feature = "automation")]
    pub(crate) fn automate_draft_put(&mut self, request: &Value, cx: &mut Context<Self>) -> Task<Value> {
        let batch = (|| {
            let mut batch = request.get("batch").cloned().filter(Value::is_object).ok_or("draft_put needs batch: the batch object")?;
            if batch.get("base").is_none_or(Value::is_null) {
                batch["base"] = self.draft_base(cx)?;
            }
            Ok::<_, String>((draft::Batch::from_value(batch.clone())?, batch))
        })();
        let (reading, batch) = match batch {
            Ok((read, batch)) => (self.read_files_of(&read, cx), batch),
            Err(refusal) => return Task::ready(json!({"error": refusal})),
        };
        cx.spawn(async move |this, cx| {
            let files = reading.await;
            let put = this.update(cx, |this, cx| this.draft_put(batch, &files, cx));
            put.map_err(|error| error.to_string()).and_then(|put| put).unwrap_or_else(|refusal| json!({"error": refusal}))
        })
    }

    /// The other `draft_*` operations of the hook.
    #[cfg(feature = "automation")]
    pub(crate) fn automate_draft(&mut self, request: &Value, cx: &mut Context<Self>) -> Value {
        let id = || request["batch"].as_str().map(str::to_owned).ok_or_else(|| "this operation needs batch: the batch id".to_owned());
        let names = |value: &Value| -> std::result::Result<Vec<String>, String> {
            value
                .as_array()
                .ok_or("items is a list of refs")?
                .iter()
                .map(|item| item.as_str().map(str::to_owned).ok_or_else(|| "items is a list of refs".to_owned()))
                .collect()
        };
        let result: std::result::Result<Value, String> = match request["op"].as_str().unwrap_or_default() {
            "draft_read" => id().and_then(|id| self.draft_read(&id)),
            "draft_list" => Ok(json!({"batches": self.draft_list(), "base": self.draft_base(cx).ok()})),
            "draft_keep" => (|| {
                let id = id()?;
                let selection = match &request["items"] {
                    Value::String(all) if all == "all" => draft::Selection::All,
                    Value::Null => draft::Selection::All,
                    items => draft::Selection::Items(names(items)?),
                };
                let confirm = request["confirm"].as_bool().unwrap_or(false);
                match self.draft_keep(&id, selection, confirm, cx)? {
                    KeepAnswer::Started { kept } => Ok(json!({"queued": true, "kept": kept})),
                    KeepAnswer::NeedsConfirm { also } => Ok(json!({"queued": false, "needs_confirm": true, "also": also})),
                }
            })(),
            "draft_discard" => (|| {
                let id = id()?;
                let items = match &request["items"] {
                    Value::Null => None,
                    items => Some(names(items)?),
                };
                self.engineer_discard(&id, items, cx)
            })(),
            other => Err(format!("Unknown draft operation {other:?}")),
        };
        result.unwrap_or_else(|refusal| json!({"error": refusal}))
    }
}

/// The realization and intent rows of the detail pane, and the intent field
/// or its Edit button.
pub(super) fn intent_section(shown: &IntentShown, p: va_gpui_kit::theme::Palette, radius: f32, cx: &mut Context<SystemGraphView>) -> Stateful<Div> {
    let what = match (&shown.element.contact, &shown.element.relation) {
        (Some(_), _) => "point",
        (None, Some(_)) => "connection",
        (None, None) => "module",
    };
    let realization = if shown.facts.ghost.is_some() {
        format!("Suggested: this {what} is not saved yet")
    } else if shown.facts.planned {
        format!("Planned: this {what} does not exist yet")
    } else {
        "Built".to_owned()
    };
    let mut section = div()
        .id("system-edit-intent")
        .debug_selector(|| "system-edit-intent".into())
        .pt(sp(6.))
        .flex()
        .flex_col()
        .gap(sp(4.))
        .text_size(sp(11.))
        .child(
            div()
                .id("system-edit-realization")
                .debug_selector(|| "system-edit-realization".into())
                .text_color(if shown.facts.planned { p.accent } else { p.text_dim })
                .child(realization),
        );
    if let Some(suggestion) = &shown.suggestion {
        section = section.child(
            div()
                .id("system-edit-suggestion")
                .debug_selector(|| "system-edit-suggestion".into())
                .flex()
                .flex_col()
                .gap(sp(2.))
                .whitespace_normal()
                .child(div().text_color(p.text).child(suggestion.label.clone()))
                .child(div().text_color(p.text_dim).child(format!("Why: {}", suggestion.why)))
                .child(div().text_size(sp(10.)).text_color(p.text_dim).child(format!("From: {}", suggestion.summary))),
        );
    }
    for (index, (text, why)) in shown.proposed.iter().enumerate() {
        section = section.child(
            div()
                .id(("system-edit-proposed-intent", index))
                .debug_selector(move || format!("system-edit-proposed-intent-{index}"))
                .flex()
                .flex_col()
                .gap(sp(2.))
                .p(sp(4.))
                .border_1()
                .border_dashed()
                .border_color(p.accent)
                .rounded(sp(radius / 3.))
                .whitespace_normal()
                .child(div().text_size(sp(10.)).text_color(p.accent).child("Suggested intent, not saved"))
                .child(div().text_color(p.text).child(text.clone()))
                .when(!why.is_empty(), |row| row.child(div().text_size(sp(10.)).text_color(p.text_dim).child(format!("Why: {why}")))),
        );
    }
    if let Some(input) = &shown.field {
        return section.child(
            div()
                .id("system-edit-intent-field")
                .debug_selector(|| "system-edit-intent-field".into())
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        view.cancel_intent_edit(cx);
                    }
                }))
                .flex()
                .flex_col()
                .gap(sp(2.))
                .child(Input::new(input).small())
                .child(
                    div()
                        .text_size(sp(10.))
                        .text_color(p.text_dim)
                        .child("Saved when you click away or press Ctrl+Enter. Esc cancels."),
                ),
        );
    }
    section = section.child(
        div()
            .id("system-edit-intent-text")
            .debug_selector(|| "system-edit-intent-text".into())
            .whitespace_normal()
            .text_color(if shown.text.is_some() { p.text } else { p.text_dim })
            .child(shown.text.clone().unwrap_or_else(|| "No intent yet.".into())),
    );
    match shown.locked {
        Some(reason) => section.child(
            div()
                .id("system-edit-intent-locked")
                .debug_selector(|| "system-edit-intent-locked".into())
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .child(reason),
        ),
        None => {
            let element = shown.element.clone();
            let current = shown.text.as_ref().map(ToString::to_string);
            let loading = shown.loading;
            section.child(
                div().child(look::quiet(
                    Button::new("system-edit-intent-edit")
                        .xsmall()
                        .label(if current.is_some() { "Edit intent\u{2026}" } else { "Add intent\u{2026}" })
                        .debug_selector(|| "system-edit-intent-edit".into())
                        .disabled(loading)
                        .tooltip(if loading { "Reading the whole intent" } else { "Say what it should do or how it should behave" })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.begin_intent_edit(element.clone(), current.clone(), window, cx)
                        })),
                    radius,
                    cx,
                )),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob of the page would bring gpui's `test` macro.
    use super::{EDIT_FEATURES, Engine, IntentPreview, declared, draft, element_facts, engine_blocker, inside, intent_text, write_new_design};
    use super::super::{links_file, model::Assembly, view_file};
    use anyhow::{Context as _, Result};
    use bkpt_toolkit_client::system::Capabilities;
    use serde_json::{Value, json};
    use std::{collections::{HashMap, HashSet}, path::PathBuf, sync::Arc};

    fn engine(features: &[&str]) -> Engine {
        Engine {
            answer: Ok((
                PathBuf::from("toolkit/bkpt-system"),
                Capabilities { features: features.iter().map(|name| (*name).to_owned()).collect(), ..Default::default() },
            )),
        }
    }

    #[test]
    fn edit_mode_names_the_missing_capability_and_where_the_toolkit_is_chosen() {
        assert!(engine_blocker(Some(&engine(&EDIT_FEATURES)), &EDIT_FEATURES).is_none());
        let refused = engine_blocker(Some(&engine(&["planned", "intent"])), &EDIT_FEATURES).unwrap_or_default();
        assert!(refused.contains("\"draft\"") && refused.contains("Setup > Tools > BKPT Tools"), "{refused}");
        let old = engine_blocker(Some(&engine(&[])), &EDIT_FEATURES).unwrap_or_default();
        assert!(old.contains("\"planned\"") && old.contains("bkpt-system"), "{old}");
        let unreadable = Engine { answer: Err("cannot start".to_owned()) };
        assert!(engine_blocker(Some(&unreadable), &EDIT_FEATURES).is_some_and(|text| text.contains("cannot start")));
        assert!(engine_blocker(None, &EDIT_FEATURES).is_some(), "nothing is offered before the engine answered");
    }

    #[test]
    fn a_started_design_is_created_under_system_graph_and_never_replaces_a_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let first = write_new_design(root, "Tank pump", b"{\"schema\":\"bkpt.system-design.v2\"}")?;
        assert_eq!(first, root.join("system-graph").join("tank-pump.system.json"));
        std::fs::write(root.join("system-graph").join("tank-pump-2.system.links.json"), b"{}")?;
        let second = write_new_design(root, "Tank pump", b"second")?;
        assert_eq!(second, root.join("system-graph").join("tank-pump-3.system.json"), "a leftover links file keeps its name taken");
        assert_eq!(std::fs::read(&first)?, b"{\"schema\":\"bkpt.system-design.v2\"}", "the first design is untouched");
        Ok(())
    }

    fn projection() -> Result<Assembly> {
        use serde_json::json;
        let part = |id: &str, x: f32, extra: Value| {
            let mut part = json!({"id": id, "label": id.to_uppercase(), "shape": "enclosure", "at": [x, 0.0, 0.0], "size": [1.0, 1.0, 1.0]});
            if let (Some(part), Some(extra)) = (part.as_object_mut(), extra.as_object()) {
                part.extend(extra.clone());
            }
            part
        };
        let contact = |id: &str, provenance: Value| json!({"id": id, "label": id, "signal": "", "at": [0.0, 0.0, 0.0], "provenance": provenance});
        let hand = json!({"declared": true, "review": "accepted"});
        let planned = json!({"declared": true, "planned": true, "review": "accepted"});
        let scenes = vec![
            json!({"id": "root@1#root", "name": "Pump", "links": [], "contacts": [], "parts": [
                part("a", 0.0, json!({})),
                part("b", 1.0, json!({"planned": true})),
                part("c", 2.0, json!({"intent": {"preview": "Hosts the MCU.", "more": false}})),
            ]}),
            json!({"id": "declared.m-a@1", "name": "A", "links": [], "parts": [], "provenance": hand.clone(),
                   "intent": {"preview": "Holds the logic", "more": true}, "contacts": [contact("x", hand.clone())]}),
            json!({"id": "declared.m-b@1", "name": "B", "links": [], "parts": [], "provenance": planned.clone(),
                   "contacts": [contact("y", planned.clone())]}),
            json!({"id": "board@1", "name": "C", "links": [], "parts": [],
                   "contacts": [{"id": "p", "label": "P", "signal": "", "at": [0.0, 0.0, 0.0]}]}),
        ];
        let instances = vec![
            json!({"id": "root", "definition": "root@1#root"}),
            json!({"id": "root/a", "definition": "declared.m-a@1", "parent": "root", "mount": "a"}),
            json!({"id": "root/b", "definition": "declared.m-b@1", "parent": "root", "mount": "b", "planned": true}),
            json!({"id": "root/c", "definition": "board@1", "parent": "root", "mount": "c"}),
        ];
        let end = |instance: &str, contact: &str| json!({"instance": instance, "contact": contact});
        let mut planned_wire = json!({"declared": true, "planned": true, "review": "accepted", "kind": "continuity", "occurrence": "root", "relation": "r-1"});
        planned_wire["intent"] = json!({"preview": "Feeds B.", "more": false});
        let connections = vec![
            json!({"endpoints": [end("root/a", "x"), end("root/b", "y")], "provenance": planned_wire}),
            json!({"endpoints": [end("root/a", "x"), end("root/c", "p")],
                   "provenance": {"review": "accepted", "kind": "continuity", "occurrence": "root", "relation": "wire"}}),
        ];
        let projection = json!({"schema": "bkpt.system-assembly.v1", "name": "Pump", "basis": "test", "root": "root",
            "instances": instances, "scenes": scenes, "connections": connections});
        Assembly::parse(&serde_json::to_vec(&projection)?)
    }

    fn element(occurrence: &str, contact: Option<&str>, relation: Option<&str>) -> declared::Element {
        declared::Element { occurrence: occurrence.into(), contact: contact.map(str::to_owned), relation: relation.map(str::to_owned) }
    }

    #[test]
    fn the_pane_reads_realization_and_intent_where_the_engine_projects_them() -> Result<()> {
        let assembly = projection()?;
        let facts = |element: declared::Element| element_facts(&assembly, &element).ok_or_else(|| anyhow::anyhow!("no facts"));
        let declared_module = facts(element("root/a", None, None))?;
        assert!(!declared_module.planned && declared_module.declared);
        assert_eq!(declared_module.preview, Some(IntentPreview { preview: "Holds the logic".into(), more: true }));
        let planned = facts(element("root/b", None, None))?;
        assert!(planned.planned && planned.declared && planned.preview.is_none());
        let recorded = facts(element("root/c", None, None))?;
        assert!(!recorded.planned && !recorded.declared, "a recorded module is not editable");
        assert_eq!(recorded.preview.map(|preview| preview.preview).as_deref(), Some("Hosts the MCU."), "the slot's intent");
        assert!(facts(element("root/b", Some("y"), None))?.planned, "a point on a planned module is planned");
        assert!(!facts(element("root/c", Some("p"), None))?.declared);
        let wire = facts(element("root", None, Some("r-1")))?;
        assert!(wire.planned && wire.declared && wire.preview.is_some_and(|preview| preview.preview == "Feeds B."));
        assert!(!facts(element("root", None, Some("wire")))?.planned);
        assert!(element_facts(&assembly, &element("root", None, Some("missing"))).is_none());
        Ok(())
    }

    #[test]
    fn the_full_intent_is_taken_from_the_row_of_the_element() {
        let reply = serde_json::json!({"rows": [
            {"intent": "Holds the logic.", "of": "definition"},
            {"contact": "x", "intent": "Carries the clock.", "of": "contact"},
            {"intent": "Joins x and y.", "of": "relation", "relation": "r-1"}
        ]});
        assert_eq!(intent_text(&reply, &element("root/a", None, None)).as_deref(), Some("Holds the logic."));
        assert_eq!(intent_text(&reply, &element("root/a", Some("x"), None)).as_deref(), Some("Carries the clock."));
        assert_eq!(intent_text(&reply, &element("root/a", None, Some("r-1"))).as_deref(), Some("Joins x and y."));
        assert_eq!(intent_text(&reply, &element("root/a", Some("y"), None)), None);
        let slot = serde_json::json!({"rows": [{"intent": "In the slot.", "of": "slot"}]});
        assert_eq!(intent_text(&slot, &element("root/c", None, None)).as_deref(), Some("In the slot."));
    }

    #[test]
    fn a_long_intent_that_came_back_empty_is_kept_as_its_preview() {
        assert!(super::intent_unreadable(true, &Some(Ok(None))), "empty is not an intent to replace");
        assert!(super::intent_unreadable(true, &Some(Err("engine failed".into()))));
        assert!(!super::intent_unreadable(true, &Some(Ok(Some("Holds the logic.".into())))));
        assert!(!super::intent_unreadable(true, &None), "still being read");
        assert!(!super::intent_unreadable(false, &Some(Ok(None))), "a short intent is the preview itself");
    }

    #[test]
    fn a_suggested_module_or_point_is_known_as_one_and_a_kept_one_is_not() -> Result<()> {
        use serde_json::json;
        let contact = |id: &str, provenance: Value| json!({"id": id, "label": id, "signal": "", "at": [0.0, 0.0, 0.0], "provenance": provenance});
        let projection = json!({"schema": "bkpt.system-assembly.v1", "name": "Pump", "basis": "test", "root": "root",
            "instances": [
                {"id": "root", "definition": "root@1#root"},
                {"id": "root/horn", "definition": "declared.horn@1", "parent": "root", "mount": "horn", "draft": true, "ref": "horn"},
                {"id": "root/pump", "definition": "declared.m-pump@1", "parent": "root", "mount": "pump", "planned": true}
            ],
            "scenes": [
                {"id": "root@1#root", "name": "Pump", "links": [], "contacts": [], "parts": [
                    {"id": "horn", "label": "Horn", "shape": "enclosure", "at": [0.0, 0.0, 0.0], "size": [1.0, 1.0, 1.0], "draft": true, "ref": "horn"},
                    {"id": "pump", "label": "Pump", "shape": "enclosure", "at": [1.0, 0.0, 0.0], "size": [1.0, 1.0, 1.0], "planned": true}
                ]},
                {"id": "declared.horn@1", "name": "Horn", "links": [], "parts": [], "contacts": [contact("in", json!({"declared": true, "draft": true, "ref": "horn-in"}))]},
                {"id": "declared.m-pump@1", "name": "Pump", "links": [], "parts": [],
                 "contacts": [contact("out", json!({"declared": true, "planned": true})), contact("spare", json!({"declared": true, "draft": true, "ref": "spare"}))]}
            ],
            "connections": []});
        let assembly = Assembly::parse(&serde_json::to_vec(&projection)?)?;
        assert!(super::suggested(&assembly, "root/horn", None), "a ghost module");
        assert!(super::suggested(&assembly, "root/pump", Some("spare")), "a ghost point on a kept module");
        assert!(!super::suggested(&assembly, "root/pump", None), "a kept, planned module keeps its menus");
        assert!(!super::suggested(&assembly, "root/pump", Some("out")));
        Ok(())
    }

    /// Every file under `root` with its bytes, in path order.
    fn snapshot(root: &std::path::Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let mut files = Vec::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder)? {
                let path = entry?.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let bytes = std::fs::read(&path)?;
                    files.push((path, bytes));
                }
            }
        }
        files.sort();
        Ok(files)
    }

    #[test]
    fn suggestions_live_in_memory_and_a_keep_is_one_write_that_undo_takes_back_exactly() -> Result<()> {
        use bkpt_system_graph::{declared as core, draft, links_file as links, model, sidecar, transaction};
        use serde_json::json;
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let design = root.join("tankguard.system.json");
        std::fs::write(&design, b"{\"schema\":\"bkpt.system-design.v2\"}")?;
        let graph = core::Graph::of(&core::tests::tankguard()?);
        let by_hand = core::apply(
            &links::LinksFile::default(),
            core::EditOp::AddModule { parent: "root".into(), label: "Pump".into(), point: None, planned: true, intent: None },
            &core::Author::Engineer,
            &graph,
        )
        .map_err(anyhow::Error::msg)?;
        let mut file = by_hand.file;
        file.design = Some("tankguard.system.json".into());
        let links_path = links::links_path(&design);
        let before = links::to_bytes(&file)?;
        std::fs::write(&links_path, &before)?;
        let initial = snapshot(root)?;
        let design_sha256: String = std::iter::repeat_n('a', 64).collect();
        let links_sha256 = sidecar::digest(&before);
        let batch = draft::Batch::from_value(json!({
            "id": "b-1", "revision": 1,
            "base": {"document": "tankguard.system.json", "design_sha256": design_sha256, "links_sha256": links_sha256},
            "conversation": "thread-1", "summary": "An alarm horn.",
            "items": [
                {"kind": "module", "ref": "horn", "why": "The tank needs an alarm", "parent": {"occurrence": "root"},
                 "label": "Horn", "points": [{"ref": "horn-in", "label": "In"}]},
                {"kind": "connection", "ref": "drive", "why": "The controller drives it",
                 "from": {"occurrence": "root/controller", "contact": "a"}, "to": {"ref": "horn-in"}}
            ]
        }))
        .map_err(anyhow::Error::msg)?;

        let mut store = draft::Store::new("tankguard.system.json");
        store.put(batch.clone(), &design_sha256, Some(&links_sha256)).map_err(anyhow::Error::msg)?;
        let loaded = links::load(&links_path);
        assert_eq!(loaded.hash.as_deref(), Some(links_sha256.as_str()));
        let current = draft::Current {
            file: &loaded.file,
            graph: &graph,
            design_sha256: &design_sha256,
            links_sha256: Some(&links_sha256),
            design_name: "tankguard.system.json",
        };
        let conversion = draft::convert(&batch, &current).map_err(anyhow::Error::msg)?;
        let merged = draft::merge(&[&conversion]).map_err(anyhow::Error::msg)?;
        let draft_file = super::temporary_json(&serde_json::to_vec(&merged.draft)?)?;
        assert!(!draft_file.path().starts_with(root), "the draft goes to the engine from outside the project");
        drop(draft_file);
        store.remove("b-1");
        assert_eq!(snapshot(root)?, initial, "putting and discarding a batch changes nothing in the project");

        store.put(batch.clone(), &design_sha256, Some(&links_sha256)).map_err(anyhow::Error::msg)?;
        let mut entries = Vec::new();
        for list in ["modules", "contacts", "relations"] {
            for value in conversion.draft["declared"][list].as_array().into_iter().flatten() {
                entries.push(model::DraftEntry {
                    kind: "declared".into(),
                    reference: value["ref"].as_str().map(str::to_owned),
                    index: None,
                    status: model::DraftStatus::Drawn,
                    error: None,
                });
            }
        }
        let report = model::DraftReport { schema: draft::DRAFT_SCHEMA.into(), batch: "b-1".into(), revision: 1, drawn: entries.len(), invalid: 0, entries };
        let kept = draft::keep(&batch, &conversion, &report, &draft::Selection::All).map_err(anyhow::Error::msg)?;
        transaction::commit_beside(&design, root, &kept.file, kept.expected_links_sha256.as_deref())?;
        assert_eq!(std::fs::read(&links_path)?, kept.bytes, "one write, of exactly what Keep built");
        let mut history = super::super::document::State::default();
        assert!(!history.can_undo());
        let step = history.record_structure_step(super::super::document::StructureStep { design: design.clone(), transaction: kept.transaction.clone() });
        assert!(history.can_undo(), "the Keep is one step of the Undo history");
        assert!(kept.remaining.is_none());
        store.remove("b-1");

        let now = links::load(&links_path);
        let undone = transaction::undo(&now.file, &step.transaction, &graph).map_err(anyhow::Error::msg)?;
        transaction::commit_beside(&design, root, &undone, now.hash.as_deref())?;
        assert_eq!(std::fs::read(&links_path)?, before, "Undo puts the links file back exactly");
        store.restore(batch.clone(), None).map_err(anyhow::Error::msg)?;
        assert_eq!(store.get("b-1"), Some(&batch), "the batch is back as ghosts");
        assert!(!batch.is_stale(&design_sha256, Some(&sidecar::digest(&std::fs::read(&links_path)?))), "and it is current again");
        assert_eq!(snapshot(root)?, initial);
        Ok(())
    }

    #[test]
    fn the_agent_is_told_where_its_diagrams_are_in_the_words_of_the_graph() -> Result<()> {
        let DiagramBatch { batch, assembly, .. } = diagram_batch(true)?;
        let topology = crate::system_graph::topology::Topology::new(&assembly);
        let (board, module) = (topology.layer_label("root"), topology.layer_label("root/CH569_MCU"));
        assert_ne!(module, "root/CH569_MCU", "a name and no path");
        let place = |label: &str| json!({"ref": label, "label": label, "module": module, "layer": format!("{board} \u{203a} {module} \u{203a} {label}")});
        let told = |drawn: &[&str], items: &[super::GhostItem]| super::diagram_places(&batch, &topology, &drawn.iter().map(|of| (*of).to_owned()).collect(), items);
        assert_eq!(told(&["charge", "fault"], &[]), [place("charge"), place("fault")], "the module of the batch is no diagram");

        let state = super::GhostState::Invalid("src/fault.c has 1 line, and this is on line 9".to_owned());
        let refused = super::GhostItem { reference: "fault".to_owned(), kind: "diagram", label: "fault".to_owned(), why: String::new(), state, keepable: false, unlinked: None };
        let without = json!({"ref": "fault", "label": "fault", "not_drawn": "src/fault.c has 1 line, and this is on line 9"});
        assert_eq!(told(&["charge"], &[refused]), [place("charge"), without], "nobody is sent to what is not there");
        Ok(())
    }

    /// A batch of one diagram of `src/charge.c`, one of `src/fault.c` and, when
    /// `mixed`, one module, in a project folder where only the first file is
    /// linked.
    struct DiagramBatch {
        folder: tempfile::TempDir,
        batch: draft::Batch,
        conversion: draft::Conversion,
        store: draft::Store,
        links: Arc<links_file::LinksFile>,
        assembly: Arc<Assembly>,
    }

    fn diagram_batch(mixed: bool) -> Result<DiagramBatch> {
        let folder = tempfile::tempdir()?;
        std::fs::create_dir(folder.path().join("src"))?;
        std::fs::write(folder.path().join("src/charge.c"), "int state;\nstate = IDLE;\n")?;
        std::fs::write(folder.path().join("src/fault.c"), "void fault(void);\n")?;
        let assembly = view_file::tests::assembly()?;
        let subject = "root/CH569_MCU";
        let diagram = |reference: &str, path: &str| {
            json!({"kind": "diagram", "ref": reference, "why": "How it charges", "subject": {"occurrence": subject}, "diagram_kind": "state", "label": reference,
                   "nodes": [{"id": "idle", "label": "Idle", "at": {"path": path, "line": 1}}], "edges": []})
        };
        let mut items = vec![diagram("charge", "src/charge.c"), diagram("fault", "src/fault.c")];
        if mixed {
            items.push(json!({"kind": "module", "ref": "horn", "why": "An alarm", "parent": {"occurrence": "root"}, "label": "Horn"}));
        }
        let design = "a".repeat(64);
        let batch = json!({"id": "b-1", "revision": 1, "conversation": "thread-1", "summary": "Charging", "items": items,
                           "base": {"document": "board.system.json", "design_sha256": design, "links_sha256": null}});
        let batch = draft::Batch::from_value(batch).map_err(anyhow::Error::msg)?;
        let batch = batch.clone().drawn_from(&inside::files_of(folder.path(), &batch));
        let file = links_file::LinksFile::default();
        let graph = declared::Graph::of(&assembly);
        let current = draft::Current { file: &file, graph: &graph, design_sha256: &design, links_sha256: None, design_name: "board.system.json" };
        let conversion = draft::convert(&batch, &current).map_err(anyhow::Error::msg)?;
        let mut store = draft::Store::new("board.system.json");
        store.put(batch.clone(), &design, None).map_err(anyhow::Error::msg)?;
        let links = serde_json::from_value(json!({
            "schema": links_file::SCHEMA,
            "links": [{"id": "l", "subject": {"occurrence": subject}, "role": "implements", "target": {"path": "src/charge.c"}, "evidence": "e"}],
            "evidence": {"e": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio"}}
        }))?;
        Ok(DiagramBatch { folder, batch, conversion, store, links: Arc::new(links), assembly: Arc::new(assembly) })
    }

    impl DiagramBatch {
        fn check(&self, chosen: &[&str], view: &view_file::ViewFile) -> std::result::Result<draft::Conversion, String> {
            let (links, assembly, view) = (self.links.clone(), self.assembly.clone(), Arc::new(view.clone()));
            let check = super::DiagramCheck { links, spelling: inside::Spelling::default(), assembly, view, taken: HashSet::new() };
            check.check(self.folder.path(), &self.batch, &self.conversion, &selection(chosen))
        }
    }

    fn selection(chosen: &[&str]) -> draft::Selection {
        draft::Selection::Items(chosen.iter().map(|chosen| (*chosen).to_owned()).collect())
    }

    #[test]
    fn a_kept_diagram_goes_in_the_view_file_and_undo_opens_its_batch_again() -> Result<()> {
        let mut of = diagram_batch(true)?;
        let before = view_file::ViewFile::default();
        let conversion = of.check(&["charge"], &before).map_err(anyhow::Error::msg)?;
        let kept = super::keep_drawn(&mut of.store, &of.batch, &conversion, &selection(&["charge"]), &before).map_err(anyhow::Error::msg)?;
        let kept = kept.context("a diagram")?;
        assert_eq!(kept.kept, [("charge".to_owned(), "diagram charge of root/CH569_MCU".to_owned())]);
        let diagram = view_file::drawn_diagram(&kept.view, &of.assembly, "charge").context("it is in the view")?;
        let text = std::fs::read(of.folder.path().join("src/charge.c"))?;
        assert_eq!(diagram.sources.iter().map(|source| source.sha256.clone()).collect::<Vec<_>>(), [bkpt_system_graph::sidecar::digest(&text)]);
        let left: Vec<&str> = of.store.get("b-1").context("the rest")?.items.iter().map(draft::Item::reference).collect();
        assert_eq!(left, ["fault", "horn"]);
        let restore = kept.restore.context("a batch for Undo")?;
        assert_eq!(restore.left, Some(2));

        of.store.restore(restore.batch, restore.left).map_err(anyhow::Error::msg)?;
        assert_eq!(of.store.get("b-1"), Some(&of.batch), "as it was, with what its files were");
        Ok(())
    }

    #[test]
    fn the_other_suggested_diagrams_stay_while_the_rest_of_a_keep_is_drawn() -> Result<()> {
        let of = diagram_batch(false)?;
        let empty = view_file::ViewFile::default();
        let checked = Arc::new(of.check(&["charge"], &empty).map_err(anyhow::Error::msg)?);
        let preview = |conversion| super::Preview { revision: 1, conversion, report: None, left_out: None };
        let drafts = super::Drafts {
            design: PathBuf::from("board.system.json"),
            store: of.store,
            previews: HashMap::from([("b-1".to_owned(), preview(Ok(checked.clone())))]),
            bases: HashMap::from([("b-1".to_owned(), Arc::new(of.conversion))]),
            drawn: Arc::default(),
            task: None,
            waiting: false,
            keeping: None,
        };
        let mut edit = super::State { drafts: Some(drafts), ..Default::default() };
        let shown = |edit: &super::State| edit.suggested().map(|open| open.iter().map(|(batch, _)| batch.items.len()).collect::<Vec<_>>());
        assert_eq!(shown(&edit), Some(vec![2]));

        let drafts = edit.drafts.as_mut().context("the batch")?;
        super::keep_drawn(&mut drafts.store, &of.batch, &checked, &selection(&["charge"]), &empty).map_err(anyhow::Error::msg)?.context("a diagram")?;
        assert_eq!(drafts.store.get("b-1").map(|batch| batch.items.len()), Some(1));
        assert_eq!(shown(&edit), None, "the ones shown stay until the rest is drawn");

        let drafts = edit.drafts.as_mut().context("the batch")?;
        let refused = super::Preview { revision: 2, ..preview(Err("the design changed".to_owned())) };
        drafts.previews.insert("b-1".to_owned(), refused);
        assert_eq!(shown(&edit), Some(Vec::new()), "what cannot be drawn is not waited for");
        Ok(())
    }

    #[test]
    fn a_keep_that_replaces_a_diagram_is_refused_when_that_one_changed_since_the_check() -> Result<()> {
        let mut of = diagram_batch(false)?;
        let empty = view_file::ViewFile::default();
        let first = of.check(&["charge"], &empty).map_err(anyhow::Error::msg)?;
        let view = draft::keep_diagrams(&of.batch, &first, &selection(&["charge"]), &empty).map_err(anyhow::Error::msg)?.context("a diagram")?.view;
        let Some(draft::Item::Diagram(item)) = of.batch.items.first_mut() else { anyhow::bail!("the first diagram") };
        item.replaces = Some("charge".to_owned());
        item.label = "Charge again".to_owned();
        let conversion = of.check(&["charge"], &view).map_err(anyhow::Error::msg)?;

        let old = view_file::drawn_diagram(&view, &of.assembly, "charge").cloned().context("the kept one")?;
        let removed = view_file::apply_diagrams(&view, view_file::DiagramOp::Remove(old)).map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        let open = of.store.get("b-1").cloned();
        let refused = super::keep_drawn(&mut of.store, &of.batch, &conversion, &selection(&["charge"]), &removed).err().unwrap_or_default();
        assert!(refused.contains("The kept diagram charge changed or was removed since"), "{refused}");
        assert_eq!(of.store.get("b-1").cloned(), open, "the batch stays open as it was");

        let kept = super::keep_drawn(&mut of.store, &of.batch, &conversion, &selection(&["charge"]), &view).map_err(anyhow::Error::msg)?;
        let kept = kept.context("a diagram")?.view;
        assert_eq!(view_file::drawn_diagram(&kept, &of.assembly, "charge").map(|diagram| diagram.label.as_str()), Some("Charge again"));
        Ok(())
    }

    #[test]
    fn after_the_links_part_of_a_keep_undo_goes_back_one_part_at_a_time() -> Result<()> {
        let mut of = diagram_batch(true)?;
        let view = view_file::ViewFile::default();
        let conversion = of.check(&["horn", "charge"], &view).map_err(anyhow::Error::msg)?;
        // What the part in the links file leaves open.
        let rest = draft::Batch { revision: 2, items: of.batch.items.iter().take(2).cloned().collect(), ..of.batch.clone() };
        of.store.restore(rest.clone(), Some(1)).map_err(anyhow::Error::msg)?;
        let kept = super::keep_drawn(&mut of.store, &of.batch, &conversion, &selection(&["horn", "charge"]), &view).map_err(anyhow::Error::msg)?;
        let restore = kept.and_then(|kept| kept.restore).context("a batch for Undo")?;
        assert_eq!((restore.batch.revision, restore.left), (2, Some(3)));
        of.store.restore(restore.batch, restore.left).map_err(anyhow::Error::msg)?;
        assert_eq!(of.store.get("b-1"), Some(&rest));
        of.store.restore(of.batch.clone(), Some(2)).map_err(anyhow::Error::msg)?;
        assert_eq!(of.store.get("b-1"), Some(&of.batch));
        Ok(())
    }

    #[test]
    fn a_keep_is_refused_before_anything_is_written_when_a_diagram_does_not_hold() -> Result<()> {
        let of = diagram_batch(false)?;
        let view = view_file::ViewFile::default();
        let refused = |of: &DiagramBatch, chosen: &[&str], view: &view_file::ViewFile| of.check(chosen, view).err().unwrap_or_default();
        assert!(refused(&of, &["fault"], &view).contains("src/fault.c is not linked to root/CH569_MCU"));
        let locked = view_file::ViewFile { locked: Some("board.view.json".to_owned()), ..Default::default() };
        assert!(refused(&of, &["charge"], &locked).contains("board.view.json"));
        std::fs::write(of.folder.path().join("src/charge.c"), "int state;\n\nstate = IDLE;\n")?;
        assert!(refused(&of, &["charge"], &view).contains("src/charge.c changed since the diagram was drawn from it"));
        std::fs::remove_file(of.folder.path().join("src/charge.c"))?;
        assert!(refused(&of, &["charge"], &view).contains("src/charge.c is not a file in the project folder"));
        Ok(())
    }

    #[test]
    fn a_diagram_with_a_file_that_is_not_linked_says_which_to_link() -> Result<()> {
        let of = diagram_batch(false)?;
        let checked = of.check(&["charge"], &view_file::ViewFile::default()).map_err(anyhow::Error::msg)?;
        let of_preview = |conversion: draft::Conversion| super::Preview { revision: 1, conversion: Ok(Arc::new(conversion)), report: None, left_out: Some("too many".to_owned()) };
        let items = super::ghost_items(&of.batch, Some(&of_preview(of.conversion.clone())), &"a".repeat(64), None);
        assert!(items.iter().all(|item| item.state == super::GhostState::Checking && !item.keepable), "until its files are read");
        let items = super::ghost_items(&of.batch, Some(&of_preview(checked)), &"a".repeat(64), None);
        let shown: Vec<_> = items.iter().map(|item| (item.state.name(), item.keepable, item.unlinked.clone())).collect();
        let link = ("root/CH569_MCU".to_owned(), "src/fault.c".to_owned());
        assert_eq!(shown, [("drawn", true, None), ("preview_only", false, Some(link))]);
        Ok(())
    }

    #[test]
    fn an_item_shows_its_state_and_only_a_drawn_one_is_kept() -> Result<()> {
        use bkpt_system_graph::{declared as core, draft, links_file as links, model};
        use serde_json::json;
        let graph = core::Graph::of(&core::tests::tankguard()?);
        let design: String = std::iter::repeat_n('a', 64).collect();
        let batch = draft::Batch::from_value(json!({
            "id": "b-1", "revision": 2,
            "base": {"document": "tankguard.system.json", "design_sha256": design, "links_sha256": null},
            "conversation": "thread-1", "summary": "Two points.",
            "items": [
                {"kind": "point", "ref": "spare", "why": "A spare input", "on": {"occurrence": "root/panel"}, "label": "Spare"},
                {"kind": "point", "ref": "lost", "why": "On a module that is gone", "on": {"occurrence": "root/gone"}, "label": "Lost"},
                {"kind": "intent", "ref": "says", "why": "What the panel is for", "subject": {"occurrence": "root/panel"}, "intent": "Shows the level."}
            ]
        }))
        .map_err(anyhow::Error::msg)?;
        let file = links::LinksFile::default();
        let current = draft::Current { file: &file, graph: &graph, design_sha256: &design, links_sha256: None, design_name: "tankguard.system.json" };
        let conversion = std::sync::Arc::new(draft::convert(&batch, &current).map_err(anyhow::Error::msg)?);
        let checking = super::ghost_items(&batch, None, &design, None);
        assert!(checking.iter().all(|item| item.state == super::GhostState::Checking && !item.keepable));
        let entry = |reference: &str| model::DraftEntry {
            kind: "declared_contact".into(),
            reference: Some(reference.into()),
            index: None,
            status: model::DraftStatus::Drawn,
            error: None,
        };
        let preview = super::Preview {
            revision: 2,
            conversion: Ok(conversion.clone()),
            report: Some(model::DraftReport { schema: draft::DRAFT_SCHEMA.into(), batch: "b-1".into(), revision: 2, drawn: 2, invalid: 0, entries: vec![entry("spare"), entry("says")] }),
            left_out: None,
        };
        let items = super::ghost_items(&batch, Some(&preview), &design, None);
        assert_eq!((items[0].state.clone(), items[0].keepable, items[0].kind), (super::GhostState::Drawn, true, "point"));
        assert!(matches!(&items[1].state, super::GhostState::Invalid(reason) if reason.contains("root/gone")) && !items[1].keepable);
        assert!(matches!(items[2].state, super::GhostState::PreviewOnly(_)) && !items[2].keepable, "an intent of a recorded module is preview only");
        assert_eq!(items[2].label, "Intent of root/panel");
        let other: String = std::iter::repeat_n('b', 64).collect();
        let stale = super::ghost_items(&batch, Some(&preview), &other, None);
        assert!(stale.iter().all(|item| matches!(item.state, super::GhostState::NeedsRefresh(_)) && !item.keepable), "a changed design needs a refresh");
        let left_out = super::Preview { report: None, left_out: Some(super::LEFT_OUT.to_owned()), ..preview };
        let items = super::ghost_items(&batch, Some(&left_out), &design, None);
        assert!(matches!(items[0].state, super::GhostState::NotDrawn(_)) && items[0].keepable, "Keep checks a batch that was not drawn on its own");
        Ok(())
    }
}
