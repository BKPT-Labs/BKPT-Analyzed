// SPDX-License-Identifier: GPL-3.0-or-later
mod flow_review;
mod flow_rows;

use super::SystemGraphView;
pub(super) use flow_review::FlowRow;
use flow_review::{Approval, FlowPage, FLOW_PAGE_SIZE};
use super::declared::{self, EntryRef, Section};
use super::inside;
use super::links_file::{self, LinksFile};
use super::model::FlowReview;
use super::topology::Topology;
use super::view_file::Entry;
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    button::Button,
    popover::{Popover, PopoverState},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Weak},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{MONO_FONT, Palette, current_palette, sp};

const UNNAMED_SOURCE: &str = "an unnamed source";
const ROW_HEIGHT: f32 = 26.;
const LIST_WIDTH: f32 = 460.;
/// Rows the review list shows at once; the rest scroll.
const LIST_ROWS: usize = 14;
/// A row of the suggestion list: an item's line and its reason or why.
const GHOST_ROW_HEIGHT: f32 = 40.;

/// One row of the suggestion batches at the top of the list.
#[derive(Clone)]
enum GhostRow {
    /// A Keep or Discard that takes more items than were chosen.
    Confirm { text: SharedString, keep: bool },
    Batch { id: String, summary: SharedString, counts: SharedString },
    Actions { id: String, keepable: usize, total: usize, diagrams: usize },
    Item { id: String, item: super::edit_mode::GhostItem },
    /// Over the kept diagrams that need a look.
    Diagrams,
    Stale { id: String, card: String, label: SharedString, why: SharedString },
}

/// An entry of the links file that waits for the engineer's review.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    Link(String),
    Edit(EntryRef),
}

impl Item {
    fn id(&self) -> &str {
        match self {
            Self::Link(id) => id,
            Self::Edit(at) => at.id(),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Link(_) => "Link",
            Self::Edit(at) if at.section == Section::Disputes => "Dispute",
            Self::Edit(_) => "Hand edit",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Proposal {
    pub(crate) item: Item,
    pub(crate) text: String,
    /// Where its source states it, or what the agent read.
    pub(crate) locator: String,
    /// The modules it is about, the one to open first.
    pub(crate) on: Vec<String>,
    /// A link about a definition, not one occurrence: the definition's id.
    /// Every copy of it is what the link is about.
    pub(crate) definition: Option<String>,
}

/// The proposals whose evidence names one source: links first, then hand
/// edits and disputes, each in the order of the file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Group {
    /// A project file the links were imported from, or `agent`.
    pub(crate) source: String,
    pub(crate) proposals: Vec<Proposal>,
}

impl Group {
    pub(crate) fn links(&self) -> usize {
        self.proposals.iter().filter(|proposal| matches!(proposal.item, Item::Link(_))).count()
    }

    pub(crate) fn edits(&self) -> usize {
        self.proposals.len() - self.links()
    }
}

fn record<'a>(file: &'a LinksFile, evidence: &str) -> Option<&'a Value> {
    file.evidence.get(evidence).filter(|record| record.is_object())
}

fn source_of(record: &Value) -> String {
    record
        .get("source")
        .and_then(Value::as_str)
        .filter(|source| !source.trim().is_empty())
        .unwrap_or(UNNAMED_SOURCE)
        .to_owned()
}

fn locator_of(record: &Value) -> String {
    record.get("locator").and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// The unreviewed links and hand edits of the links file, grouped by the
/// source their evidence names, each source where it first appears.
pub(crate) fn groups(file: &LinksFile) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut place = |source: String, proposal: Proposal| match groups.iter_mut().find(|group| group.source == source) {
        Some(group) => group.proposals.push(proposal),
        None => groups.push(Group { source, proposals: vec![proposal] }),
    };
    for link in file.known_links() {
        let Some(record) = record(file, &link.evidence) else {
            continue;
        };
        if record.get("review").and_then(Value::as_str) != Some("unreviewed") {
            continue;
        }
        let target = match &link.target.symbol {
            Some(symbol) => format!("{} {symbol}", link.target.path),
            None => link.target.path.clone(),
        };
        let text = match &link.subject.contact {
            Some(contact) => format!("{target}, {} at {contact}", link.role),
            None => format!("{target}, {}", link.role),
        };
        place(
            source_of(record),
            Proposal {
                item: Item::Link(link.id.clone()),
                text,
                locator: locator_of(record),
                on: link.subject.occurrence.iter().cloned().collect(),
                definition: link.subject.definition().map(|(id, _)| id.to_owned()),
            },
        );
    }
    for listed in declared::proposed(file) {
        let Some(record) = listed
            .at
            .content
            .get("evidence")
            .and_then(Value::as_str)
            .and_then(|evidence| record(file, evidence))
        else {
            continue;
        };
        place(
            source_of(record),
            Proposal {
                locator: locator_of(record),
                text: listed.text,
                on: declared::occurrences(&listed.at),
                definition: None,
                item: Item::Edit(listed.at),
            },
        );
    }
    groups
}

/// Every occurrence of a definition: the copies a link about the
/// definition applies to.
fn copies_of(assembly: &super::model::Assembly, definition: &str) -> Vec<String> {
    assembly
        .instances
        .iter()
        .filter(|instance| instance.definition == definition)
        .map(|instance| instance.id.clone())
        .collect()
}

/// A file, or a symbol in one, that the links file links to modules, as
/// Find matches it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LinkedFile {
    /// The path, the file name and the symbol, lowercased.
    terms: Vec<String>,
    pub(crate) path: String,
    pub(crate) symbol: Option<String>,
    /// The file name, and the symbol when the link names one.
    pub(crate) label: String,
    /// The occurrences it is linked to, every copy of a linked definition
    /// included, in the order of the file.
    pub(crate) occurrences: Vec<String>,
}

impl LinkedFile {
    /// How well a lowercased query matches, by the rule of Find's results.
    pub(crate) fn rank(&self, query: &str) -> Option<u8> {
        super::topology::rank_terms(&self.terms, query)
    }
}

/// Every linked file and symbol of the links file with the occurrences of
/// `assembly` it is linked to. Links to the same file and symbol are one
/// entry; a dismissed link, or one to nothing `assembly` has, is left out.
pub(crate) fn linked_files(file: &LinksFile, assembly: &super::model::Assembly) -> Vec<LinkedFile> {
    let links = inside::files(file, assembly);
    let mut linked: Vec<LinkedFile> = Vec::new();
    let mut places: HashMap<(&str, Option<&str>), usize> = HashMap::new();
    for link in &links {
        let (path, symbol) = (link.path.as_str(), link.symbol.as_deref());
        if let Some(entry) = places.get(&(path, symbol)).and_then(|place| linked.get_mut(*place)) {
            for occurrence in &link.modules {
                if !entry.occurrences.contains(occurrence) {
                    entry.occurrences.push(occurrence.clone());
                }
            }
            continue;
        }
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let mut terms = vec![path.to_lowercase(), name.to_lowercase()];
        terms.extend(symbol.map(str::to_lowercase));
        terms.retain(|term| !term.is_empty());
        let label = match symbol {
            Some(symbol) => format!("{name} · {symbol}"),
            None => name.to_owned(),
        };
        places.insert((path, symbol), linked.len());
        linked.push(LinkedFile { terms, path: path.to_owned(), symbol: link.symbol.clone(), label, occurrences: link.modules.clone() });
    }
    linked
}

/// Every module with a proposal on it, and every layer above one (`parent`
/// of each), so the dots lead down to it.
pub(crate) fn pending_marks<'a>(
    on: impl IntoIterator<Item = &'a str>,
    parent: impl Fn(&str) -> Option<String>,
) -> HashSet<String> {
    let mut marks = HashSet::new();
    for occurrence in on {
        let mut at = Some(occurrence.to_owned());
        // A layer already marked has its ancestors marked too.
        while let Some(id) = at {
            if !marks.insert(id.clone()) {
                break;
            }
            at = parent(&id);
        }
    }
    marks
}

fn repoint(next: &mut LinksFile, item: &Item, evidence: &str) {
    match item {
        Item::Link(id) => {
            if let Some(link) = next.links.iter_mut().find_map(|entry| match entry {
                Entry::Known(link) if link.id == *id => Some(link),
                _ => None,
            }) {
                link.evidence = evidence.to_owned();
            }
        }
        Item::Edit(at) => {
            if let Some(entry) = next.declared.list_mut(at.section).get_mut(at.index) {
                entry["evidence"] = json!(evidence);
            }
        }
    }
}

/// Gives every listed proposal the same review in one edit of the links
/// file. A record that entries outside the list cite too is copied for the
/// listed ones, so nothing outside the list changes.
pub(crate) fn review_all(file: &LinksFile, items: &[Item], review: &str) -> Result<LinksFile, String> {
    if let Some(locked) = &file.locked {
        return Err(links_file::Refusal::Locked { file: locked.clone() }.to_string());
    }
    let mut citing: Vec<(String, Vec<&Item>)> = Vec::new();
    for item in items {
        let evidence = match item {
            Item::Link(id) => file
                .link(id)
                .ok_or_else(|| links_file::Refusal::Gone { id: id.clone() }.to_string())?
                .evidence
                .clone(),
            Item::Edit(at) => declared::resolve(file, &declared::Which::At(at.clone()))?
                .content
                .get("evidence")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("The hand edit {} cites no evidence, so its review cannot change.", at.id()))?,
        };
        if record(file, &evidence).is_none() {
            return Err(links_file::Refusal::NoEvidence { id: item.id().to_owned() }.to_string());
        }
        match citing.iter_mut().find(|(cited, _)| *cited == evidence) {
            Some((_, items)) => items.push(item),
            None => citing.push((evidence, vec![item])),
        }
    }
    let mut next = file.clone();
    for (evidence, items) in citing {
        let mut changed = record(&next, &evidence)
            .cloned()
            .ok_or_else(|| links_file::Refusal::NoEvidence { id: evidence.clone() }.to_string())?;
        changed["review"] = json!(review);
        if next.evidence_users(&evidence) == items.len() {
            next.evidence.insert(evidence, changed);
        } else {
            let own = links_file::fresh_id("ev", |taken| next.evidence.contains_key(taken));
            next.evidence.insert(own.clone(), changed);
            for item in items {
                repoint(&mut next, item, &own);
            }
        }
    }
    if !links_file::within_limits(&next) {
        return Err(links_file::Refusal::TooLarge.to_string());
    }
    Ok(next)
}

/// Writes one review of every listed proposal beside `design`, off the UI
/// thread, only while the links file is still the one the list was built
/// from (`seen`).
fn review_beside(design: &Path, design_digest: &str, root: &Path, items: &[Item], review: &str, seen: Option<&str>, flows: Option<&Approval>) -> anyhow::Result<()> {
    let path = links_file::links_path(design);
    bkpt_system_graph::sidecar::ensure_inside(root, design)?;
    bkpt_system_graph::sidecar::ensure_inside(root, &path)?;
    let loaded = links_file::load(&path);
    if let Some(warning) = loaded.warning {
        anyhow::bail!(warning);
    }
    // Flows come from the design, so their first approval can create the links file.
    // File-backed proposals always require the digest of an existing file.
    let first_flow_review = flows.is_some() && items.is_empty() && seen.is_none() && loaded.hash.is_none();
    if !first_flow_review {
        links_file::unchanged_since_seen(loaded.hash.as_deref(), seen).map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    }
    let mut next = review_all(&loaded.file, items, review).map_err(anyhow::Error::msg)?;
    if let Some(flows) = flows {
        anyhow::ensure!(review == "accepted", "Flow evidence requires an explicit acceptance.");
        flows.apply(&mut next, design_digest)?;
    }
    links_file::design_unchanged(design, design_digest)?;
    links_file::save_with(&path, &next, loaded.hash.as_deref(), links_file::ENGINEER_CONFLICT)?;
    Ok(())
}

/// The group a bulk action from the list acts on: the one of its source, as
/// long as the list is still the one read from the links file `seen`.
pub(crate) fn chosen_group(groups: &[Group], current: Option<&str>, source: &str, seen: Option<&str>) -> Result<usize, String> {
    if current != seen {
        return Err("The proposals were read again since this list was shown. Review them again.".to_owned());
    }
    groups
        .iter()
        .position(|group| group.source == source)
        .ok_or_else(|| format!("Nothing from {source} waits for review any more."))
}

/// One line of the review list.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    Source(usize),
    Actions(usize),
    Proposal(usize, usize),
}

/// What the list was read for: the design and the links file the picture
/// was drawn from.
#[derive(Clone, Debug, PartialEq)]
struct Key {
    design_path: PathBuf,
    design: String,
    projected: Option<String>,
}

struct Shown {
    key: Key,
    /// The digest of the links file the list was built from; every review
    /// from the list carries it.
    links: Option<String>,
    file: Arc<LinksFile>,
    groups: Rc<[Group]>,
    /// What Find matches among the linked files, read with the list.
    linked: Rc<[LinkedFile]>,
}

pub(in crate::system_graph) struct SelectedFlow {
    key: Key,
    offer: FlowReview,
    pub(in crate::system_graph) row: FlowRow,
}

/// What the list and the dots show for one list and one drawing of the view.
struct Marks {
    topology: Weak<Topology>,
    marks: Rc<HashSet<String>>,
    /// Each line of the list with its text: a source head, or a proposal's
    /// module and what is proposed.
    lines: Rc<[(Line, SharedString, SharedString)]>,
    /// The modules each proposal is about, by group and position, with
    /// every copy of a definition a link names.
    copies: Vec<Vec<Vec<String>>>,
}

#[derive(Default)]
pub(super) struct State {
    shown: Option<Shown>,
    pending: Option<(Key, Task<()>)>,
    /// A review from the list was written: read it again.
    stale: bool,
    marks: Option<Marks>,
    menu_open: bool,
    flow_offset: usize,
    previous_flow_pages: Vec<usize>,
    flow_page: Option<Rc<FlowPage>>,
    flow_error: Option<String>,
    flow_read_for: Option<(Key, usize)>,
    flow_read: Option<Task<()>>,
    flow_writing: Option<Rc<Key>>,
    selected_flow: Option<Rc<SelectedFlow>>,
}

impl SystemGraphView {
    fn proposals_key(&self, cx: &App) -> Option<Key> {
        if self.links_blocker(cx).is_some() {
            return None;
        }
        let (design_path, design) = self.design_identity()?;
        Some(Key { design_path, design, projected: self.projected_links() })
    }

    /// Reads the links file off the UI thread when the design or the links
    /// file the picture follows changed.
    pub(super) fn refresh_proposals(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.proposals_key(cx) else {
            self.proposals = State::default();
            return;
        };
        if self.proposals.flow_writing.as_ref().is_some_and(|w| w.design != key.design || w.design_path != key.design_path) {
            self.proposals.flow_writing = None;
        }
        self.refresh_flow_page(&key, cx);
        let state = &self.proposals;
        if state.shown.as_ref().is_some_and(|shown| shown.key == key) && !state.stale {
            return;
        }
        if state.pending.as_ref().is_some_and(|(pending, _)| *pending == key) {
            return;
        }
        self.proposals.stale = false;
        let path = links_file::links_path(&key.design_path);
        let assembly = self.assembly.clone();
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let (groups, linked, links, file) = cx
                    .background_spawn(async move {
                        let loaded = links_file::load(&path);
                        let linked = assembly.map_or_else(Vec::new, |assembly| linked_files(&loaded.file, &assembly));
                        (groups(&loaded.file), linked, loaded.hash, Arc::new(loaded.file))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if this.proposals.pending.as_ref().is_none_or(|(pending, _)| *pending != key) {
                        return;
                    }
                    this.proposals.pending = None;
                    this.proposals.marks = None;
                    this.proposals.shown = Some(Shown { key, links, file, groups: groups.into(), linked: linked.into() });
                    this.refresh_inside(cx);
                    cx.notify();
                })
                .log_err();
            }
        });
        self.proposals.pending = Some((key, task));
    }

    /// The linked files Find matches, as last read from the links file.
    pub(super) fn linked_files(&self) -> Option<Rc<[LinkedFile]>> {
        self.links_read().map(|shown| shown.linked.clone())
    }

    /// The links file as last read, with its digest.
    pub(super) fn links_file(&self) -> Option<(&Arc<LinksFile>, Option<&str>)> {
        self.links_read().map(|shown| (&shown.file, shown.links.as_deref()))
    }

    fn links_read(&self) -> Option<&Shown> {
        let shown = self.proposals.shown.as_ref()?;
        // The read of the graph shown before stays until this one's arrives.
        let (design_path, _) = self.document.source_identity()?;
        (shown.key.design_path.as_path() == design_path).then_some(shown)
    }

    /// The modules and layers with a proposal on them or inside them, worked
    /// out once per list and drawing of the view.
    pub(super) fn pending_marks(&mut self) -> Rc<HashSet<String>> {
        let topology = self.topology.latest().clone();
        if let Some(marks) = &self.proposals.marks
            && marks.topology.as_ptr() == Arc::as_ptr(&topology)
        {
            return marks.marks.clone();
        }
        let groups = self
            .proposals
            .shown
            .as_ref()
            .map_or_else(|| Rc::from([]), |shown| shown.groups.clone());
        let copies: Vec<Vec<Vec<String>>> = groups
            .iter()
            .map(|group| {
                group
                    .proposals
                    .iter()
                    .map(|proposal| match (&proposal.definition, &self.assembly) {
                        (Some(definition), Some(assembly)) => copies_of(assembly, definition),
                        _ => proposal.on.clone(),
                    })
                    .collect()
            })
            .collect();
        let marks = Rc::new(pending_marks(
            copies.iter().flatten().flatten().map(String::as_str),
            |id| topology.parent(id).map(str::to_owned),
        ));
        let mut lines = Vec::new();
        for (index, group) in groups.iter().enumerate() {
            lines.push((
                Line::Source(index),
                format!("{} · {} links, {} hand edits", group.source, group.links(), group.edits()).into(),
                SharedString::default(),
            ));
            // The actions name their source and the list they were built
            // from, never a position a later read could give another source.
            let seen = self.proposals.shown.as_ref().and_then(|shown| shown.links.clone()).unwrap_or_default();
            lines.push((Line::Actions(index), group.source.clone().into(), seen.into()));
            for (position, proposal) in group.proposals.iter().enumerate() {
                let on = copies.get(index).and_then(|group| group.get(position));
                let module = on.and_then(|on| on.first()).map_or("no module", |id| topology.layer_label(id));
                let mut detail = format!("{}: {}", proposal.item.kind(), proposal.text);
                if proposal.definition.is_some() {
                    detail.push_str(&format!(", applies to {} copies", on.map_or(0, Vec::len)));
                }
                lines.push((Line::Proposal(index, position), module.to_owned().into(), detail.into()));
            }
        }
        self.proposals.marks = Some(Marks {
            topology: Arc::downgrade(&topology),
            marks: marks.clone(),
            lines: lines.into(),
            copies,
        });
        marks
    }

    /// Whether something waits for review on `id` or inside it, as worked
    /// out for this drawing.
    pub(super) fn is_pending(&self, id: &str) -> bool {
        self.proposals.marks.as_ref().is_some_and(|marks| marks.marks.contains(id))
    }

    fn proposal_total(&self) -> usize {
        self.proposals
            .shown
            .as_ref()
            .map_or(0, |shown| shown.groups.iter().map(|group| group.proposals.len()).sum::<usize>())
            + self.pending_flow_review().map_or(0, |flows| flows.pending)
    }

    fn pending_flow_review(&self) -> Option<&FlowReview> {
        let shown = self.proposals.shown.as_ref()?;
        if !self.projection_settled() || shown.links != shown.key.projected || self.proposals.stale {
            return None;
        }
        self.assembly.as_ref()?.flow_review.as_ref().filter(|flows| flows.pending > 0)
    }

    fn proposal(&self, index: usize, position: usize) -> Option<&Proposal> {
        self.proposals.shown.as_ref()?.groups.get(index)?.proposals.get(position)
    }

    /// Accepts or dismisses every proposal of `source`, as the list built
    /// from the links file `seen` showed it: refused when the list was read
    /// again since.
    fn review_source(&mut self, source: &str, seen: Option<&str>, review: &'static str, cx: &mut Context<Self>) -> Result<(), String> {
        let shown = self
            .proposals
            .shown
            .as_ref()
            .ok_or("The proposals are still being read. Try again.")?;
        let index = chosen_group(&shown.groups, shown.links.as_deref(), source, seen)?;
        self.review_group(index, review, cx)
    }

    /// Accepts or dismisses every proposal of one source the list shows, in
    /// one write that acts only on the links file the list was built from.
    fn review_group(&mut self, index: usize, review: &'static str, cx: &mut Context<Self>) -> Result<(), String> {
        let shown = self.proposals.shown.as_ref().ok_or("The proposals are still being read. Try again.")?;
        let group = shown.groups.get(index).ok_or("That source is no longer listed. Review the proposals again.")?;
        let items = group.proposals.iter().map(|proposal| proposal.item.clone()).collect();
        self.write_proposal_review(items, review, None, cx)
    }

    fn check_proposal_snapshot(&self, key: &Key, digest: Option<&str>, flows: Option<&FlowReview>, cx: &App) -> Result<&Shown, String> {
        let shown = self.proposals.shown.as_ref().ok_or("The proposals are still being read. Try again.")?;
        if shown.key != *key || shown.links.as_deref() != digest || self.proposals_key(cx).as_ref() != Some(key)
            || !self.projection_settled() || self.proposals.stale || shown.key.projected != shown.links || self.pending_flow_review() != flows {
            return Err("The graph proposals changed. Open the refreshed list.".into());
        }
        Ok(shown)
    }

    fn accept_listed_proposals(&mut self, key: &Key, digest: Option<&str>, flows: Option<&FlowReview>, include_file_proposals: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let shown = self.check_proposal_snapshot(key, digest, flows, cx)?;
        let items = if include_file_proposals {
            shown.groups.iter().flat_map(|group| &group.proposals).map(|proposal| proposal.item.clone()).collect()
        } else {
            Vec::new()
        };
        self.write_proposal_review(items, "accepted", flows.map(|flow| Approval::All(flow.fingerprint.clone())), cx)
    }

    fn write_proposal_review(&mut self, items: Vec<Item>, review: &'static str, flows: Option<Approval>, cx: &mut Context<Self>) -> Result<(), String> {
        if self.proposals.flow_writing.is_some() {
            return Err("The previous review is still being saved.".into());
        }
        if let Some(blocker) = self.links_blocker(cx) {
            return Err(blocker.to_owned());
        }
        let (Some((design, digest)), Some(root)) = (self.design_identity(), self.design_root(cx)) else {
            return Err(super::NO_OPEN_DESIGN.to_owned());
        };
        let shown = self
            .proposals
            .shown
            .as_ref()
            .ok_or("The proposals are still being read. Try again.")?;
        if shown.key.design_path != design || shown.key.design != digest {
            return Err("The design changed since the proposals were listed. Review them again.".to_owned());
        }
        let seen = shown.links.clone();
        let writing = Rc::new(shown.key.clone());
        self.proposals.flow_writing = Some(writing.clone());
        cx.notify();
        let write = cx.background_spawn(async move {
            review_beside(&design, &digest, &root, &items, review, seen.as_deref(), flows.as_ref())
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                if !this.proposals.flow_writing.as_ref().is_some_and(|current| Rc::ptr_eq(current, &writing)) {
                    return;
                }
                this.proposals.flow_writing = None;
                if this.document.source_identity() != Some((writing.design_path.as_path(), writing.design.as_str())) {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => this.error = None,
                    Err(error) => {
                        this.error = Some(if bkpt_system_graph::sidecar::changed_on_disk(&error) {
                            links_file::ENGINEER_CONFLICT.to_owned()
                        } else {
                            format!("{error:#}")
                        })
                    }
                }
                this.proposals.stale = true;
                this.reproject(cx);
                this.invalidate_context();
                cx.notify();
            })
            .log_err();
        })
        .detach();
        Ok(())
    }

    pub(in crate::system_graph) fn report_refusal(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        if let Err(refusal) = result {
            self.error = Some(refusal);
            cx.notify();
        }
    }

    /// Opens the layer of a proposal with its module picked and the detail
    /// pane at its row, where it is accepted or dismissed.
    fn open_proposal(&mut self, index: usize, position: usize, cx: &mut Context<Self>) {
        let Some(proposal) = self.proposal(index, position) else {
            return;
        };
        let entry = proposal.item.id().to_owned();
        let first = self
            .proposals
            .marks
            .as_ref()
            .and_then(|marks| marks.copies.get(index)?.get(position)?.first().cloned());
        let Some(module) = first.or_else(|| proposal.on.first().cloned()) else {
            self.error = Some("This proposal names no module of the open design.".to_owned());
            cx.notify();
            return;
        };
        super::layers::matrix::reveal(self, &module, entry);
        cx.notify();
    }

    /// The `accept_source` and `dismiss_source` hand edits of the automation
    /// hook: every proposal of that source as the list shows it.
    #[cfg(feature = "automation")]
    pub(crate) fn automate_review_source(&mut self, source: &str, review: &'static str, cx: &mut Context<Self>) -> Result<(), String> {
        let index = self
            .proposals
            .shown
            .as_ref()
            .and_then(|shown| shown.groups.iter().position(|group| group.source == source))
            .ok_or_else(|| format!("No proposals from {source} are listed"))?;
        self.review_group(index, review, cx)
    }

    /// The `open_proposal` hand edit of the automation hook: the same as
    /// choosing the proposal with this entry id in the review list.
    #[cfg(feature = "automation")]
    pub(crate) fn automate_open_proposal(&mut self, entry: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let (index, position) = self
            .proposals
            .shown
            .as_ref()
            .and_then(|shown| {
                shown.groups.iter().enumerate().find_map(|(index, group)| {
                    let position = group.proposals.iter().position(|proposal| proposal.item.id() == entry)?;
                    Some((index, position))
                })
            })
            .ok_or_else(|| format!("No proposal {entry} is listed"))?;
        self.open_proposal(index, position, cx);
        Ok(())
    }

    /// The proposals the header counts, for the automation report.
    #[cfg(feature = "automation")]
    pub(crate) fn proposals_report(&self) -> Value {
        let Some(shown) = &self.proposals.shown else {
            return json!({"loaded": false, "total": 0, "sources": [], "marked": []});
        };
        let mut marked: Vec<&String> = self.proposals.marks.iter().flat_map(|marks| marks.marks.iter()).collect();
        marked.sort();
        json!({
            "loaded": true,
            "links_file": shown.links,
            "total": self.proposal_total(),
            "pending_source_flows": self.pending_flow_review().map_or(0, |flows| flows.pending),
            "sources": shown.groups.iter().map(|group| json!({
                "source": group.source,
                "links": group.links(),
                "hand_edits": group.edits(),
            })).collect::<Vec<_>>(),
            "marked": marked,
        })
    }

    /// The open suggestion batches as the list shows them: each batch's
    /// summary and counts, its actions, then every item. Nothing is cut:
    /// "Keep all" acts only on what the list shows.
    fn ghost_rows(&self) -> Vec<GhostRow> {
        let Some(drafts) = self.edit.drafts.as_ref() else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        if let Some(confirm) = &self.edit.confirm {
            let name = |references: &[String]| references.join(", ");
            let text = if confirm.keep {
                format!("Keeping {} also keeps {}, which it needs.", name(&confirm.chosen), name(&confirm.also))
            } else {
                format!("Discarding {} also discards {}, which need it.", name(&confirm.chosen), name(&confirm.also))
            };
            rows.push(GhostRow::Confirm { text: text.into(), keep: confirm.keep });
        }
        for batch in drafts.store.batches() {
            let items = self.ghost_items_of(batch);
            let count = |state: &str| items.iter().filter(|item| item.state.name() == state).count();
            let mut counts = vec![format!("{} items", items.len())];
            for (state, word) in [("drawn", "drawn"), ("invalid", "invalid"), ("needs_refresh", "need refresh"), ("preview_only", "preview only"), ("not_drawn", "not drawn")] {
                let number = count(state);
                if number > 0 && !(state == "drawn" && number == items.len()) {
                    counts.push(format!("{number} {word}"));
                }
            }
            rows.push(GhostRow::Batch { id: batch.id.clone(), summary: batch.summary.clone().into(), counts: counts.join(", ").into() });
            rows.push(GhostRow::Actions {
                id: batch.id.clone(),
                keepable: items.iter().filter(|item| item.keepable).count(),
                total: items.len(),
                diagrams: items.iter().filter(|item| item.keepable && item.kind == "diagram").count(),
            });
            rows.extend(items.into_iter().map(|item| GhostRow::Item { id: batch.id.clone(), item }));
        }
        rows
    }

    fn ghost_item_count(&self) -> usize {
        self.edit.drafts.as_ref().map_or(0, |drafts| drafts.store.batches().iter().map(|batch| batch.items.len()).sum())
    }

    /// The kept diagrams that are stale.
    fn diagram_rows(&self) -> Vec<GhostRow> {
        let atlas = self.atlas();
        let stale = atlas.stale().iter().filter_map(|key| {
            let card = atlas.card(key)?;
            let inside::Stop::Diagram { id } = &card.stop else { return None };
            let why = atlas.sheet(key).map(|sheet| sheet.note.clone()).unwrap_or_default();
            Some(GhostRow::Stale { id: id.clone(), card: key.clone(), label: card.title.clone().into(), why: why.into() })
        });
        let mut rows: Vec<GhostRow> = stale.collect();
        if !rows.is_empty() {
            rows.insert(0, GhostRow::Diagrams);
        }
        rows
    }

    /// "N to review" in the header while anything waits for review: an
    /// amber drop-down that lists every proposal by source.
    pub(super) fn proposals_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_component::Disableable as _;

        let total = self.proposal_total() + self.ghost_item_count() + self.atlas().stale().len();
        if total == 0 && !self.proposals.menu_open {
            return None;
        }
        self.pending_marks();
        let radius = self.view_radius;
        let owner = cx.weak_entity();
        let menu_owner = owner.clone();
        Some(
            Popover::new("system-review-popover")
                .anchor(Anchor::TopRight)
                .on_open_change(move |open, _, cx| {
                    menu_owner.update(cx, |view, cx| {
                        view.proposals.menu_open = *open;
                        cx.notify();
                    }).log_err();
                })
                .trigger(super::look::amber_outline(
                    Button::new("system-review-proposals")
                        .small()
                        .label(format!("Proposals ({total})"))
                        .debug_selector(|| "system-review-proposals".into())
                        .tooltip("Review source flows, proposed graph edits and file links"),
                    radius,
                    cx,
                ))
                .content(move |_, window, cx| {
                    let p = current_palette(cx);
                    let (lines, shown, refreshing) = owner.read_with(cx, |view, _| (
                        view.proposals.marks.as_ref().map(|marks| marks.lines.clone()).unwrap_or_default(),
                        view.proposals.shown.as_ref().map(|shown| (shown.key.clone(), shown.links.clone(), view.pending_flow_review().cloned())),
                        !view.projection_settled() || view.proposals.stale || view.proposals.flow_writing.is_some()
                            || view.proposals.pending.is_some()
                            || view.proposals.shown.as_ref().is_some_and(|shown| shown.key.projected != shown.links),
                    )).unwrap_or_default();
                    let (mut ghosts, diagrams) = owner.read_with(cx, |view, _| (view.ghost_rows(), view.diagram_rows())).unwrap_or_default();
                    let suggestions = !ghosts.is_empty();
                    ghosts.extend(diagrams);
                    let ghosts: Rc<[GhostRow]> = ghosts.into();
                    let ghost_count = ghosts.len();
                    let count = lines.len();
                    let has_flows = shown.as_ref().is_some_and(|(_, _, flows)| flows.is_some());
                    let viewport = window.viewport_size();
                    let accept_owner = owner.clone();
                    let owner = owner.clone();
                    let list = uniform_list(
                        "system-review-list",
                        count,
                        cx.processor(move |_: &mut PopoverState, range: std::ops::Range<usize>, _, cx| {
                            let p = current_palette(cx);
                            range
                                .filter_map(|index| {
                                    let (line, text, detail) = lines.get(index)?.clone();
                                    Some(review_line(line, text, detail, &owner, radius, p, cx))
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .size_full();
                    let ghost_owner = accept_owner.clone();
                    let ghost_list = uniform_list(
                        "system-draft-list",
                        ghost_count,
                        cx.processor(move |_: &mut PopoverState, range: std::ops::Range<usize>, _, cx| {
                            let p = current_palette(cx);
                            range
                                .filter_map(|index| Some(ghost_line(index, ghosts.get(index)?.clone(), &ghost_owner, radius, p, cx)))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .size_full();
                    div()
                        .id("system-review-menu")
                        .debug_selector(|| "system-review-menu".into())
                        .w(sp(LIST_WIDTH).min((viewport.width - sp(48.)).max(sp(1.))))
                        .max_h((viewport.height - sp(56.)).max(sp(1.)))
                        .min_w_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(sp(5.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.warn)
                                .child("Graph proposals"),
                        )
                        .when(suggestions, |menu| menu
                            .child(div().text_size(sp(10.)).text_color(p.text_dim)
                                .child("Suggestions from the agent, held only in memory. Keep saves a diagram as drawn and the rest as planned; Discard changes nothing.")))
                        .when(ghost_count > 0, |menu| menu
                            .child(div()
                                .id("system-draft-area")
                                .debug_selector(|| "system-draft-list".into())
                                .flex_none()
                                .h(sp(GHOST_ROW_HEIGHT * ghost_count.min(8) as f32).min(viewport.height * 0.4))
                                .child(ghost_list)))
                        .when_some(shown, |menu, (key, digest, flows)| {
                            let mut actions = div().flex().flex_wrap().gap(sp(4.));
                            for (id, label, include_files) in [
                                ("system-accept-flow-evidence", "Accept all flow evidence", false),
                                ("system-accept-all-proposals", "Accept all proposals", true),
                            ] {
                                if (include_files && count == 0) || (!include_files && flows.is_none()) {
                                    continue;
                                }
                                let owner = accept_owner.clone();
                                let (key, digest, flows) = (key.clone(), digest.clone(), flows.clone());
                                actions = actions.child(Button::new(id).xsmall().label(label)
                                    .debug_selector(move || id.into())
                                    .disabled(refreshing)
                                    .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                                        owner.update(cx, |view, cx| {
                                            let result = view.accept_listed_proposals(&key, digest.as_deref(), flows.as_ref(), include_files, cx);
                                            view.report_refusal(result, cx);
                                        }).log_err();
                                        state.dismiss(window, cx);
                                    })));
                            }
                            menu.when(count > 0 || flows.is_some(), |menu| menu.child(actions))
                                .when_some(flows, |menu, flow| menu.child(flow_rows::section(
                                    &accept_owner, &key, digest.as_deref(), &flow,
                                    viewport.height * if count > 0 { 0.27 } else { 0.50 }, cx,
                                )))
                        })
                        .when(refreshing, |menu| menu.child(div().text_size(sp(11.)).text_color(p.text_dim)
                            .child("Updating proposals…")))
                        .when(!refreshing && !has_flows && count == 0 && ghost_count == 0, |menu| menu.child("No pending proposals"))
                        .when(count > 0, |menu| menu
                            .child(div().flex_none().h(sp(ROW_HEIGHT * count.min(LIST_ROWS) as f32)
                                .min(viewport.height * if has_flows { 0.24 } else { 0.50 })).child(list))
                            .child(div().text_size(sp(10.)).text_color(p.text_dim)
                                .child("Choose one to open it in the graph with its details.")))
                })
                .into_any_element(),
        )
    }

}

/// One row of the suggestion batches. Keep and Discard never close the
/// list, so a confirmation or the next item is right there.
fn ghost_line(
    index: usize,
    row: GhostRow,
    owner: &WeakEntity<SystemGraphView>,
    radius: f32,
    p: Palette,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    use gpui_component::Disableable as _;
    let line = |id: SharedString| div().id(id).h(sp(GHOST_ROW_HEIGHT)).w_full().px(sp(6.)).flex().items_center().gap(sp(6.));
    let act = |owner: &WeakEntity<SystemGraphView>, action: Rc<dyn Fn(&mut SystemGraphView, &mut Context<SystemGraphView>)>| {
        let owner = owner.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            owner.update(cx, |view, cx| action(view, cx)).log_err();
        }
    };
    match row {
        GhostRow::Confirm { text, keep } => {
            let yes = Button::new("system-draft-confirm-yes")
                .xsmall()
                .label(if keep { "Keep these" } else { "Discard these" })
                .debug_selector(|| "system-draft-confirm-yes".into())
                .on_click(act(owner, Rc::new(|view, cx| view.confirm_ghosts(cx))));
            line(format!("system-draft-confirm-{index}").into())
                .debug_selector(|| "system-draft-confirm".into())
                .child(div().flex_1().min_w_0().whitespace_normal().text_size(sp(11.)).child(text))
                .child(if keep { super::look::amber(yes, radius, cx) } else { super::look::quiet(yes, radius, cx) })
                .child(super::look::quiet(
                    Button::new("system-draft-confirm-cancel")
                        .xsmall()
                        .label("Cancel")
                        .debug_selector(|| "system-draft-confirm-cancel".into())
                        .on_click(act(owner, Rc::new(|view, cx| {
                            view.edit.confirm = None;
                            cx.notify();
                        }))),
                    radius,
                    cx,
                ))
                .into_any_element()
        }
        GhostRow::Batch { id, summary, counts } => line(format!("system-draft-batch-{index}").into())
            .debug_selector(move || format!("system-draft-batch-{id}"))
            .items_end()
            .tooltip(ui::Tooltip::text(summary.clone()))
            .child(super::look::section_label(summary, p).flex_1().min_w_0().truncate())
            .child(div().flex_none().text_size(sp(10.)).text_color(p.text_dim).child(counts))
            .into_any_element(),
        GhostRow::Diagrams => line("system-diagrams-heading".into())
            .items_end()
            .child(super::look::section_label("Diagrams to look at", p).flex_1().min_w_0().truncate())
            .into_any_element(),
        GhostRow::Stale { id, card, label, why } => {
            let (check_id, remove_id) = (id.clone(), id.clone());
            let (check_selector, remove_selector) = (format!("system-diagram-check-{id}"), format!("system-diagram-remove-{id}"));
            let reveal_owner = owner.clone();
            line(format!("system-diagram-row-{index}").into())
                .debug_selector(move || format!("system-diagram-{id}"))
                .cursor_pointer()
                .hover(|el| el.bg(p.surface_hover))
                .rounded(sp(radius))
                .child(div().flex_none().size(sp(6.)).rounded_full().bg(p.warn))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(sp(6.))
                                .child(div().min_w_0().truncate().text_size(sp(12.)).child(label))
                                .child(div().flex_none().text_size(sp(10.)).text_color(p.warn).child("Stale")),
                        )
                        .child(div().min_w_0().truncate().text_size(sp(10.)).text_color(p.text_dim).child(why.clone())),
                )
                .tooltip(ui::Tooltip::text(why))
                .child(super::look::quiet(
                    Button::new(SharedString::from(format!("system-diagram-check-{index}")))
                        .xsmall()
                        .label("Mark checked")
                        .debug_selector(move || check_selector.clone())
                        .tooltip("The diagram still holds for its files as they are now")
                        .on_click(act(owner, Rc::new(move |view, cx| view.check_diagram(check_id.clone(), cx)))),
                    radius,
                    cx,
                ))
                .child(super::look::quiet(
                    Button::new(SharedString::from(format!("system-diagram-remove-{index}")))
                        .xsmall()
                        .label("Remove")
                        .debug_selector(move || remove_selector.clone())
                        .on_click(act(owner, Rc::new(move |view, cx| view.remove_diagram(remove_id.clone(), cx)))),
                    radius,
                    cx,
                ))
                .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                    reveal_owner
                        .update(cx, |view, cx| {
                            view.open_inside(&card);
                            cx.notify();
                        })
                        .log_err();
                    state.dismiss(window, cx);
                }))
                .into_any_element()
        }
        GhostRow::Actions { id, keepable, total, diagrams } => {
            let keep_id = id.clone();
            let discard_id = id.clone();
            let keep = Button::new(SharedString::from(format!("system-draft-keep-all-{index}")))
                .xsmall()
                .label(format!("Keep all ({keepable})"))
                .debug_selector({
                    let id = id.clone();
                    move || format!("system-draft-keep-all-{id}")
                })
                .disabled(keepable == 0)
                .tooltip({
                    let items = if keepable == total { format!("all {total} items") } else { format!("the {keepable} of {total} items that can be kept") };
                    match diagrams {
                        0 => format!("Keep {items} as planned, in one step you can undo"),
                        _ if diagrams == keepable => format!("Keep {items}, in one step you can undo"),
                        _ => format!("Keep {items}, the diagrams in a step of their own you can undo first"),
                    }
                })
                .on_click(act(owner, Rc::new(move |view, cx| {
                    let result = view.draft_keep(&keep_id, bkpt_system_graph::draft::Selection::All, false, cx).map(|_| ());
                    view.report_refusal(result, cx);
                })));
            line(format!("system-draft-actions-{index}").into())
                .child(super::look::amber(keep, radius, cx))
                .child(super::look::quiet(
                    Button::new(SharedString::from(format!("system-draft-discard-all-{index}")))
                        .xsmall()
                        .label("Discard")
                        .debug_selector(move || format!("system-draft-discard-{id}"))
                        .tooltip("Discard this batch. Nothing in the project changes.")
                        .on_click(act(owner, Rc::new(move |view, cx| {
                            let result = view.engineer_discard(&discard_id, None, cx).map(|_| ());
                            view.report_refusal(result, cx);
                        }))),
                    radius,
                    cx,
                ))
                .into_any_element()
        }
        GhostRow::Item { id, item } => {
            let tone = match &item.state {
                super::edit_mode::GhostState::Invalid(_) => p.err,
                super::edit_mode::GhostState::NeedsRefresh(_) => p.warn,
                super::edit_mode::GhostState::Drawn => p.accent,
                _ => p.text_dim,
            };
            let below = match item.state.reason() {
                Some(reason) => format!("{reason} · why: {}", item.why),
                None => format!("Why: {}", item.why),
            };
            let selector = format!("system-draft-item-{id}-{}", item.reference);
            let (reveal_id, reveal_reference) = (id.clone(), item.reference.clone());
            let (keep_id, keep_reference) = (id.clone(), item.reference.clone());
            let (discard_id, discard_reference) = (id.clone(), item.reference.clone());
            let keep_selector = format!("system-draft-keep-{id}-{}", item.reference);
            let discard_selector = format!("system-draft-discard-{id}-{}", item.reference);
            let link_selector = format!("system-draft-link-{id}-{}", item.reference);
            let reveal_owner = owner.clone();
            line(format!("system-draft-row-{index}").into())
                .debug_selector(move || selector.clone())
                .cursor_pointer()
                .hover(|el| el.bg(p.surface_hover))
                .rounded(sp(radius))
                .child(div().flex_none().size(sp(6.)).rounded_full().border_1().border_color(p.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(sp(6.))
                                .child(div().min_w_0().truncate().text_size(sp(12.)).child(item.label.clone()))
                                .child(div().flex_none().text_size(sp(10.)).text_color(p.text_dim).child(item.kind))
                                .child(div().flex_none().text_size(sp(10.)).text_color(tone).child(item.state.text())),
                        )
                        .child(div().min_w_0().truncate().text_size(sp(10.)).text_color(p.text_dim).child(below.clone())),
                )
                .tooltip(ui::Tooltip::text(format!("{}\n{below}", item.label)))
                .when_some(item.unlinked.clone(), |row, (module, path)| {
                    let owner = owner.clone();
                    row.child(super::look::quiet(
                        Button::new(SharedString::from(format!("system-draft-link-{index}")))
                            .xsmall()
                            .label("Link file")
                            .debug_selector(move || link_selector.clone())
                            .tooltip(format!("Link {path} to the module, so that the diagram can be kept"))
                            .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                                cx.stop_propagation();
                                owner.update(cx, |view, cx| view.link_diagram_file(module.clone(), path.clone(), window, cx)).log_err();
                                state.dismiss(window, cx);
                            })),
                        radius,
                        cx,
                    ))
                })
                .child(super::look::quiet(
                    Button::new(SharedString::from(format!("system-draft-keep-{index}")))
                        .xsmall()
                        .label("Keep")
                        .debug_selector(move || keep_selector.clone())
                        .disabled(!item.keepable)
                        .on_click(act(owner, Rc::new(move |view, cx| {
                            let result = view
                                .draft_keep(&keep_id, bkpt_system_graph::draft::Selection::Items(vec![keep_reference.clone()]), false, cx)
                                .map(|_| ());
                            view.report_refusal(result, cx);
                        }))),
                    radius,
                    cx,
                ))
                .child(super::look::quiet(
                    Button::new(SharedString::from(format!("system-draft-discard-{index}")))
                        .xsmall()
                        .label("Discard")
                        .debug_selector(move || discard_selector.clone())
                        .on_click(act(owner, Rc::new(move |view, cx| view.discard_ghost_item(&discard_id, &discard_reference, cx)))),
                    radius,
                    cx,
                ))
                .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                    reveal_owner.update(cx, |view, cx| view.reveal_ghost(&reveal_id, &reveal_reference, cx)).log_err();
                    state.dismiss(window, cx);
                }))
                .into_any_element()
        }
    }
}

fn review_line(
    line: Line,
    text: SharedString,
    detail: SharedString,
    owner: &WeakEntity<SystemGraphView>,
    radius: f32,
    p: Palette,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let row = |id: SharedString| div().id(id).h(sp(ROW_HEIGHT)).w_full().px(sp(6.)).flex().items_center().gap(sp(6.));
    match line {
        Line::Source(index) => row(format!("system-review-source-{index}").into())
            .items_end()
            .child(super::look::section_label(text, p).flex_1().min_w_0().truncate())
            .into_any_element(),
        Line::Actions(index) => {
            let source = text.to_string();
            let seen = (!detail.is_empty()).then(|| detail.to_string());
            let total = owner
                .read_with(cx, |view, _| {
                    let shown = view.proposals.shown.as_ref()?;
                    let group = shown.groups.iter().find(|group| group.source == source)?;
                    Some(group.proposals.len())
                })
                .ok()
                .flatten()
                .unwrap_or_default();
            // A long source path is shortened to its file name; the tooltip
            // holds it whole.
            let short = source.rsplit(['/', '\\']).next().unwrap_or(&source).to_owned();
            let action = |label: String, selector: String, review: &'static str, cx: &mut Context<PopoverState>| {
                let owner = owner.clone();
                let (source, seen) = (source.clone(), seen.clone());
                let tip = format!("{label}\n{source}");
                let button = Button::new(SharedString::from(selector.clone()))
                    .xsmall()
                    .label(label)
                    .tooltip(tip)
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                        owner
                            .update(cx, |view, cx| {
                                let result = view.review_source(&source, seen.as_deref(), review, cx);
                                view.report_refusal(result, cx);
                            })
                            .log_err();
                        state.dismiss(window, cx);
                    }));
                if review == "accepted" {
                    super::look::amber(button, radius, cx)
                } else {
                    super::look::quiet(button, radius, cx)
                }
            };
            row(format!("system-review-actions-{index}").into())
                .child(action(
                    format!("Accept all from {short} ({total})"),
                    format!("system-review-accept-source-{index}"),
                    "accepted",
                    cx,
                ))
                .child(action(
                    format!("Dismiss all from {short}"),
                    format!("system-review-dismiss-source-{index}"),
                    "disputed",
                    cx,
                ))
                .into_any_element()
        }
        Line::Proposal(index, position) => {
            let owner = owner.clone();
            let selector = format!("system-review-row-{index}-{position}");
            row(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .cursor_pointer()
                .hover(|el| el.bg(p.surface_hover))
                .rounded(sp(radius))
                .child(div().flex_none().size(sp(6.)).rounded_full().bg(p.warn))
                .child(div().flex_none().w(sp(130.)).truncate().text_size(sp(12.)).child(text))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(sp(11.))
                        .text_color(p.text_dim)
                        .child(detail),
                )
                .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                    owner
                        .update(cx, |view, cx| view.open_proposal(index, position, cx))
                        .log_err();
                    state.dismiss(window, cx);
                }))
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Approval, Item, groups, pending_marks, review_all, review_beside};
    use crate::system_graph::{
        declared::{self, Author, EditOp, Graph},
        links_file::{self, LinkOp, LinkRequest, LinksFile},
    };
    use anyhow::Result;
    use serde_json::{Value, json};

    fn link(file: &LinksFile, path: &str, basis: &str) -> Result<LinksFile> {
        let request = LinkRequest {
            occurrence: "root/controller/mcu".into(),
            contact: None,
            path: path.into(),
            symbol: None,
            role: "implements".into(),
            sha256: None,
        };
        Ok(links_file::apply(file, LinkOp::Propose { request, basis: basis.into() })
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
            .file)
    }

    /// Two links imported from docs/architecture.md that share one record,
    /// which an opaque function entry cites too; one imported from a second
    /// document; one link, one point and one dispute proposed by the agent;
    /// and one accepted declaration.
    fn mixed() -> Result<LinksFile> {
        let mut file: LinksFile = serde_json::from_value(json!({
            "schema": links_file::SCHEMA,
            "links": [
                {"id": "imp-1", "subject": {"occurrence": "root/controller/mcu", "contact": "PD11"}, "role": "implements",
                 "target": {"path": "firmware/sounder.c", "symbol": "sounder_update"}, "evidence": "ev-arch"},
                {"id": "imp-2", "subject": {"occurrence": "root/panel"}, "role": "documents",
                 "target": {"path": "docs/panel.md"}, "evidence": "ev-arch"},
                {"id": "imp-3", "subject": {"occurrence": "root/panel"}, "role": "schematic",
                 "target": {"path": "hardware/panel.kicad_sch"}, "evidence": "ev-index"},
                {"id": "mine", "subject": {"occurrence": "root/panel"}, "role": "notes",
                 "target": {"path": "notes.md"}, "evidence": "ev-engineer"}
            ],
            "functions": [{"id": "alarm", "label": "Alarm", "members": [{"occurrence": "root/panel"}], "evidence": "ev-arch"}],
            "evidence": {
                "ev-arch": {"origin": "exact_import", "review": "unreviewed", "source": "docs/architecture.md", "locator": "Section 3", "sha256": "aa"},
                "ev-index": {"origin": "exact_import", "review": "unreviewed", "source": "docs/index.md", "locator": "Table 1", "sha256": "bb"},
                "ev-engineer": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio, System Graph"}
            }
        }))?;
        file = link(&file, "firmware/main.c", "main.c:85 calls sounder_update")?;
        let graph = Graph::of(&declared::tests::tankguard()?);
        let agent = Author::Agent { basis: "panel notes".into() };
        for op in [
            EditOp::AddPoint { occurrence: "root/panel".into(), label: "Spare".into(), probe: true, planned: false, intent: None },
            EditOp::Dispute { owner: "root".into(), relation: "panel_b".into(), reason: "Not fitted".into() },
        ] {
            file = declared::apply(&file, op, &agent, &graph).map_err(anyhow::Error::msg)?.file;
        }
        Ok(file)
    }

    fn review(file: &LinksFile, id: &str) -> Option<String> {
        let link = file.link(id)?;
        file.review(link).map(str::to_owned)
    }

    #[test]
    fn proposals_are_grouped_by_the_source_their_evidence_names() -> Result<()> {
        let file = mixed()?;
        let found = groups(&file);
        let sources: Vec<(&str, usize, usize)> = found
            .iter()
            .map(|group| (group.source.as_str(), group.links(), group.edits()))
            .collect();
        assert_eq!(sources, [("docs/architecture.md", 2, 0), ("docs/index.md", 1, 0), ("agent", 1, 2)]);
        let first = &found[0].proposals[0];
        assert_eq!(first.item, Item::Link("imp-1".into()));
        assert_eq!(first.text, "firmware/sounder.c sounder_update, implements at PD11");
        assert_eq!(first.locator, "Section 3");
        assert_eq!(first.on, ["root/controller/mcu"]);
        let agent: Vec<(&str, &str, Vec<String>)> = found[2]
            .proposals
            .iter()
            .map(|proposal| (proposal.item.kind(), proposal.text.as_str(), proposal.on.clone()))
            .collect();
        assert_eq!(
            agent,
            [
                ("Link", "firmware/main.c, implements", vec!["root/controller/mcu".to_owned()]),
                ("Hand edit", "point Spare on root/panel", vec!["root/panel".to_owned()]),
                ("Dispute", "dispute of panel_b in root", vec!["root".to_owned()]),
            ]
        );
        assert!(found.iter().all(|group| group.proposals.iter().all(|proposal| proposal.item != Item::Link("mine".into()))));
        Ok(())
    }

    #[test]
    fn a_link_about_a_definition_applies_to_every_copy() -> Result<()> {
        let file: LinksFile = serde_json::from_value(json!({
            "schema": links_file::SCHEMA,
            "links": [{"id": "def-1", "subject": {"definition": {"id": "panel", "revision": "1"}}, "role": "documents",
                       "target": {"path": "docs/panel.md"}, "evidence": "ev"}],
            "evidence": {"ev": {"origin": "exact_import", "review": "unreviewed", "source": "docs/index.md", "locator": "1", "sha256": "aa"}}
        }))?;
        let found = groups(&file);
        let proposal = &found[0].proposals[0];
        assert_eq!(proposal.definition.as_deref(), Some("panel"));
        assert!(proposal.on.is_empty());
        let assembly = declared::tests::tankguard()?;
        assert_eq!(super::copies_of(&assembly, "panel"), ["root/panel"]);
        Ok(())
    }

    #[test]
    fn find_reaches_a_linked_file_by_path_name_or_symbol_and_every_copy_of_a_linked_definition() -> Result<()> {
        let mut assembly = declared::tests::tankguard()?;
        let mut copy = assembly
            .instances
            .iter()
            .find(|instance| instance.id == "root/panel")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no panel"))?;
        copy.id = "root/spare_panel".into();
        assembly.instances.push(copy);
        let mut file = mixed()?;
        let more: LinksFile = serde_json::from_value(json!({
            "schema": links_file::SCHEMA,
            "links": [
                {"id": "def-1", "subject": {"definition": {"id": "panel"}}, "role": "documents",
                 "target": {"path": "docs/Panel Guide.pdf"}, "evidence": "ev-index"},
                {"id": "gone", "subject": {"occurrence": "root/nowhere"}, "role": "implements",
                 "target": {"path": "firmware/lost.c"}, "evidence": "ev-index"}
            ]
        }))?;
        file.links.extend(more.links);
        let linked = super::linked_files(&file, &assembly);
        let find = |query: &str| -> Vec<(String, Vec<String>)> {
            linked
                .iter()
                .filter(|entry| entry.rank(&query.to_lowercase()).is_some())
                .map(|entry| (entry.label.clone(), entry.occurrences.clone()))
                .collect()
        };
        let mcu = vec!["root/controller/mcu".to_owned()];
        let sounder = vec![("sounder.c · sounder_update".to_owned(), mcu.clone())];
        assert_eq!(find("firmware/sounder.c"), sounder);
        assert_eq!(find("Sounder_Upd"), sounder);
        assert_eq!(find("main.c"), [("main.c".to_owned(), mcu.clone())]);
        let bare = linked
            .iter()
            .find(|entry| entry.label == "main.c")
            .ok_or_else(|| anyhow::anyhow!("main.c is not linked"))?;
        assert_eq!(bare.rank("main.c"), Some(0), "a bare file name is an exact match");
        assert_eq!(
            find("panel guide"),
            [("Panel Guide.pdf".to_owned(), vec!["root/panel".to_owned(), "root/spare_panel".to_owned()])]
        );
        assert!(find("lost").is_empty(), "a link to no module of the drawing is left out");
        assert!(find("unrelated").is_empty());
        Ok(())
    }

    #[test]
    fn a_bulk_action_acts_on_its_own_source_and_list_only() -> Result<()> {
        let file = mixed()?;
        let shown = groups(&file);
        let first = shown[0].source.clone();
        assert_eq!(super::chosen_group(&shown, Some("d1"), &first, Some("d1")), Ok(0));
        // The first source was accepted elsewhere and the list read again:
        // another source now sits where the first one was.
        let later: Vec<_> = shown.iter().skip(1).cloned().collect();
        assert!(super::chosen_group(&later, Some("d2"), &first, Some("d1")).is_err(), "a newer list refuses the old action");
        assert!(super::chosen_group(&later, Some("d1"), &first, Some("d1")).is_err(), "the source is gone: nothing else is accepted");
        Ok(())
    }

    #[test]
    fn every_layer_above_a_proposal_is_marked_so_the_dots_lead_down_to_it() {
        let parent = |id: &str| -> Option<String> {
            match id {
                "root/controller/mcu" => Some("~board".into()),
                "~board" => Some("root/controller".into()),
                "root/controller" | "root/panel" => Some("root".into()),
                _ => None,
            }
        };
        let marks = pending_marks(["root/controller/mcu", "root/panel", "root/panel"], parent);
        let mut marked: Vec<&str> = marks.iter().map(String::as_str).collect();
        marked.sort_unstable();
        assert_eq!(marked, ["root", "root/controller", "root/controller/mcu", "root/panel", "~board"]);
        assert!(pending_marks([], parent).is_empty());
        let looping = |id: &str| Some(if id == "a" { "b".to_owned() } else { "a".to_owned() });
        assert_eq!(pending_marks(["a"], looping).len(), 2, "a cycle ends");
    }

    #[test]
    fn accepting_a_source_changes_only_its_entries_and_copies_a_record_others_cite() -> Result<()> {
        let file = mixed()?;
        let found = groups(&file);
        let items: Vec<Item> = found[0].proposals.iter().map(|proposal| proposal.item.clone()).collect();
        let accepted = review_all(&file, &items, "accepted").map_err(anyhow::Error::msg)?;
        assert_eq!(review(&accepted, "imp-1").as_deref(), Some("accepted"));
        assert_eq!(review(&accepted, "imp-2").as_deref(), Some("accepted"));
        let copy = accepted.link("imp-1").map(|link| link.evidence.clone()).unwrap_or_default();
        assert_ne!(copy, "ev-arch", "the function cites ev-arch too");
        assert_eq!(accepted.link("imp-2").map(|link| link.evidence.clone()), Some(copy.clone()), "one copy for the group");
        assert_eq!(accepted.evidence["ev-arch"]["review"], "unreviewed");
        assert_eq!(accepted.functions[0]["evidence"], "ev-arch");
        assert_eq!(accepted.evidence[&copy]["locator"], "Section 3");
        assert_eq!(review(&accepted, "imp-3").as_deref(), Some("unreviewed"), "another source is untouched");
        let after = groups(&accepted);
        let left: Vec<&str> = after.iter().map(|group| group.source.as_str()).collect();
        assert_eq!(left, ["docs/index.md", "agent"]);

        // A record only the group cites changes in place.
        let items: Vec<Item> = after[0].proposals.iter().map(|proposal| proposal.item.clone()).collect();
        let accepted_index = review_all(&accepted, &items, "accepted").map_err(anyhow::Error::msg)?;
        assert_eq!(accepted_index.evidence["ev-index"]["review"], "accepted");
        assert_eq!(accepted_index.evidence.len(), accepted.evidence.len());
        Ok(())
    }

    #[test]
    fn dismissing_a_source_covers_links_and_hand_edits_and_one_entry_can_still_be_dismissed_alone() -> Result<()> {
        let file = mixed()?;
        let found = groups(&file);
        let agent: Vec<Item> = found[2].proposals.iter().map(|proposal| proposal.item.clone()).collect();
        let dismissed = review_all(&file, &agent, "disputed").map_err(anyhow::Error::msg)?;
        assert!(groups(&dismissed).iter().all(|group| group.source != "agent"));
        let Item::Edit(at) = &agent[1] else {
            anyhow::bail!("expected a hand edit");
        };
        assert_eq!(declared::review_of(&dismissed, &at.content), "disputed");
        assert_eq!(review(&dismissed, "imp-1").as_deref(), Some("unreviewed"));

        // Dismissing one link of a shared record copies its evidence first.
        let one = links_file::apply(&file, LinkOp::Dismiss { id: "imp-1".into() })
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
            .file;
        assert_eq!(review(&one, "imp-1").as_deref(), Some("disputed"));
        assert_eq!(review(&one, "imp-2").as_deref(), Some("unreviewed"));
        assert_ne!(one.link("imp-1").map(|link| link.evidence.as_str()), Some("ev-arch"));
        assert_eq!(one.evidence["ev-arch"]["review"], "unreviewed");
        Ok(())
    }

    #[test]
    fn a_bulk_review_of_entries_that_are_gone_or_changed_is_refused() -> Result<()> {
        let file = mixed()?;
        assert!(review_all(&file, &[Item::Link("nothing".into())], "accepted").is_err());
        let found = groups(&file);
        let Item::Edit(mut at) = found[2].proposals[1].item.clone() else {
            anyhow::bail!("expected a hand edit");
        };
        at.content["label"] = json!("Renamed meanwhile");
        assert!(review_all(&file, &[Item::Edit(at)], "accepted").is_err());
        let locked = LinksFile::locked("board.system.links.json".into());
        assert!(review_all(&locked, &[], "accepted").is_err());
        Ok(())
    }

    #[test]
    fn first_flow_review_creates_the_links_file_for_one_or_all_flows() -> Result<()> {
        let digest = bkpt_system_graph::sidecar::digest(b"{}");
        let fingerprint = "a".repeat(64);
        for approval in [
            Approval::One { fingerprint: fingerprint.clone(), id: 7 },
            Approval::All(fingerprint.clone()),
        ] {
            let directory = tempfile::tempdir()?;
            let root = directory.path();
            let design = root.join("board.system.json");
            std::fs::write(&design, b"{}")?;
            let path = links_file::links_path(&design);
            review_beside(&design, &digest, root, &[], "accepted", None, Some(&approval))?;
            let saved = links_file::load(&path);
            let review = &saved.file.rest["flow_review"];
            assert_eq!(review["design_sha256"], digest);
            assert_eq!(review["fingerprint"], fingerprint);
            match approval {
                Approval::One { .. } => assert_eq!(review["accepted"], json!([7])),
                Approval::All(_) => assert!(review.get("accepted").is_none()),
            }
        }
        Ok(())
    }

    #[test]
    fn first_flow_review_refuses_when_the_design_changes_or_a_links_file_appears() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let design = root.join("board.system.json");
        let digest = bkpt_system_graph::sidecar::digest(b"{}");
        let path = links_file::links_path(&design);
        let approval = Approval::All("a".repeat(64));
        let accept = || review_beside(&design, &digest, root, &[], "accepted", None, Some(&approval));
        std::fs::write(&design, b"{ }")?;
        let error = accept().expect_err("the design changed before approval");
        assert!(error.to_string().starts_with("The design file changed"), "{error}");
        assert!(!path.try_exists()?);

        std::fs::write(&design, b"{}")?;
        let other = links_file::save(&path, &mixed()?, None)?;
        assert_eq!(accept().expect_err("another writer created the file").to_string(), links_file::ENGINEER_CONFLICT);
        assert_eq!(links_file::load(&path).hash, Some(other));
        Ok(())
    }

    #[test]
    fn a_bulk_review_is_one_write_refused_when_the_links_file_changed_since_it_was_listed() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root)?;
        let design = root.join("board.system.json");
        use sha2::Digest as _;
        std::fs::write(&design, b"{}")?;
        let digest = format!("{:x}", sha2::Sha256::digest(b"{}"));
        let path = links_file::links_path(&design);
        links_file::save(&path, &mixed()?, None)?;
        let listed = links_file::load(&path);
        let items: Vec<Item> = groups(&listed.file)[0].proposals.iter().map(|proposal| proposal.item.clone()).collect();

        let changed = link(&listed.file, "firmware/other.c", "read other.c")?;
        links_file::save(&path, &changed, listed.hash.as_deref())?;
        let before = std::fs::read(&path)?;
        let refused = review_beside(&design, &digest, &root, &items, "accepted", listed.hash.as_deref(), None)
            .err()
            .ok_or_else(|| anyhow::anyhow!("refused"))?;
        assert_eq!(refused.to_string(), links_file::ENGINEER_CONFLICT);
        assert_eq!(std::fs::read(&path)?, before, "nothing was written");

        let current = links_file::load(&path);
        review_beside(&design, &digest, &root, &items, "accepted", current.hash.as_deref(), None)?;
        let written = links_file::load(&path).file;
        assert_eq!(review(&written, "imp-1").as_deref(), Some("accepted"));
        assert_eq!(review(&written, "imp-2").as_deref(), Some("accepted"));
        assert_eq!(written.links.len(), changed.links.len());
        let unchanged: Vec<Value> = written.functions.clone();
        assert_eq!(unchanged, changed.functions);
        Ok(())
    }
}
