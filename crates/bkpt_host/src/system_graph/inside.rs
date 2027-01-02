// SPDX-License-Identifier: GPL-3.0-or-later
//! The layer open below a module, and what is known of the layers there.
//! `SystemGraphView::route` ends at the module: whatever acts on a module of
//! the design keeps acting on that one.

mod catalogs;
mod code;
mod diagrams;
mod look;
mod text;

use super::{
    SystemGraphView, context_panel::{confined, path_key}, links_file::LinksFile, model::Assembly, topology::Topology,
};
use crate::code_impact::supports_code;
pub(super) use bkpt_system_graph::inside::*;
pub(super) use diagrams::{DRAW_STATES, Proven, draw_again, draw_states, drawable, files_of, suggests};
pub(super) use look::Shown;
use gpui::{App, AppContext as _, Context, Entity, EntityId, Subscription, Task};
use language::{Buffer, BufferEvent};
use project::{PathChange, buffer_store::BufferStoreEvent};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};
use util::ResultExt as _;

/// Files often change many at a time, so they are compared again only when
/// none changed for this long.
const SETTLED: Duration = Duration::from_millis(250);
/// How many changed files are told apart. When more change, as with another
/// branch, all are read again.
const MOST_TOUCHED: usize = 256;

/// The files that changed since they were last compared.
#[derive(Clone, Debug, Default, PartialEq)]
struct Touched {
    paths: BTreeSet<String>,
    more: bool,
}

impl Touched {
    fn add(&mut self, paths: impl IntoIterator<Item = String>) {
        self.paths.extend(paths);
        if self.paths.len() > MOST_TOUCHED {
            *self = Self { paths: BTreeSet::new(), more: true };
        }
    }

    /// What was read of the files that did not change.
    fn unchanged(self, mut digests: Digests) -> Digests {
        if self.more {
            return Digests::default();
        }
        for path in &self.paths {
            digests.forget(path);
        }
        digests
    }
}

#[derive(Default)]
pub(super) struct Opened {
    /// The way from the last module of the route down to the open layer.
    /// Empty while the module's own layer is open.
    stops: Vec<Stop>,
    atlas: Arc<Atlas>,
    /// What the atlas was made from.
    made: Option<Made>,
    making: Option<Task<()>>,
    /// Counts the changes to linked files on disk.
    revision: u64,
    touched: Touched,
    /// What the atlas says about itself besides: how the index is doing, and
    /// the files with edits that are not on disk.
    marks: (Stage, BTreeSet<String>),
    digests: Digests,
    watched: Arc<Watched>,
    look: look::Look,
    watch: Vec<Subscription>,
    /// The open editors' buffers of linked files.
    buffers: HashMap<EntityId, Subscription>,
    buffers_changed: bool,
    unsaved: BTreeSet<String>,
    index: code::Index,
    texts: text::Texts,
    catalogs: catalogs::Catalogs,
    diagrams: diagrams::Diagrams,
}

/// The linked files and those of the diagrams, as a change on disk or an open editor names them.
#[derive(Default, PartialEq)]
struct Watched {
    spelling: Spelling,
    /// The path each has where it is named, by the key of its whole path.
    paths: HashMap<String, String>,
}

impl Watched {
    fn path(&self, whole: &Path) -> Option<&String> {
        self.paths.get(&path_key(whole, self.spelling))
    }
}

/// The state of everything the atlas is made from.
#[derive(Clone)]
struct Made {
    links: Weak<LinksFile>,
    assembly: Weak<Assembly>,
    topology: Weak<Topology>,
    code: Option<Weak<Code>>,
    /// How the index is doing as long as it found nothing.
    stage: Stage,
    revision: u64,
    catalogs: u64,
    diagrams: diagrams::Key,
}

/// What a layer says without an index depends on no more than this. With one
/// the atlas is marked with how it is doing.
fn without_code(code: Option<&Arc<Code>>, stage: &Stage) -> Stage {
    match stage {
        _ if code.is_some() => Stage::Ready,
        Stage::Failed(_) => Stage::Failed(String::new()),
        stage => stage.clone(),
    }
}

impl PartialEq for Made {
    fn eq(&self, other: &Self) -> bool {
        self.links.ptr_eq(&other.links)
            && self.assembly.ptr_eq(&other.assembly)
            && self.topology.ptr_eq(&other.topology)
            && self.same_code(other)
            && self.stage == other.stage
            && self.revision == other.revision
            && self.catalogs == other.catalogs
            && self.diagrams == other.diagrams
    }
}

impl Made {
    fn same_code(&self, other: &Self) -> bool {
        self.code.as_ref().map(Weak::as_ptr) == other.code.as_ref().map(Weak::as_ptr)
    }
}

impl Opened {
    pub(super) fn is_open(&self) -> bool {
        !self.stops.is_empty()
    }

    /// What is open below the module, in words. Empty while nothing is.
    pub(super) fn words(&self) -> String {
        words(&self.stops)
    }

    /// Goes to `stops`, and gives the ones that were open.
    pub(super) fn go(&mut self, stops: Vec<Stop>) -> Vec<Stop> {
        std::mem::replace(&mut self.stops, stops)
    }

    /// Goes back up to the module's own layer.
    pub(super) fn leave(&mut self) {
        self.stops.clear();
    }

    /// Shows what is known now below `module`, the one of the route. A layer
    /// that is gone, as with a deleted file, gives way to the one above it.
    fn replace(&mut self, atlas: Atlas, module: Option<&str>) {
        let (stage, unsaved) = &self.marks;
        self.atlas = Arc::new(atlas.marked(stage, unsaved.iter().map(String::as_str)).after(&self.atlas));
        self.settle(module, true);
    }

    /// Says how the index is doing and which files have edits that are not on
    /// disk. The layers stay as they are but for those that show such a file.
    fn mark(&mut self, stage: Stage, unsaved: &BTreeSet<String>) {
        if self.marks.0 != stage || self.marks.1 != *unsaved {
            self.atlas = Arc::new(self.atlas.marked(&stage, unsaved.iter().map(String::as_str)));
            self.marks = (stage, unsaved.clone());
        }
    }

    /// The module of the route is `module` now, or `None` when there is no
    /// graph. A layer below another module is not one below this one.
    pub(super) fn settle(&mut self, module: Option<&str>, same: bool) {
        match module.filter(|_| same) {
            Some(module) => self.atlas.trim(module, &mut self.stops),
            None => self.leave(),
        }
    }
}

/// Everything a layer is drawn from.
#[derive(Clone)]
pub(super) struct Source {
    pub(super) assembly: Arc<Assembly>,
    pub(super) topology: Arc<Topology>,
    pub(super) atlas: Arc<Atlas>,
}

impl Source {
    /// The layer that holds the card of `layer`.
    pub(super) fn parent<'a>(&'a self, layer: &'a str) -> Option<&'a str> {
        let Some(around) = parent(layer) else { return self.topology.parent(layer) };
        Some(self.shown_by(around).unwrap_or(around))
    }

    /// The layer of all files of `module`, where the module has nothing else
    /// but diagrams drawn from them. Its own layer shows them itself then: a
    /// lone card for them would be a stop on the way where there is nothing to
    /// see.
    pub(super) fn files_of(&self, module: &str) -> Option<String> {
        let cards = self.atlas.cards(module);
        let alone = cards.iter().all(|card| matches!(card.stop, Stop::Files | Stop::Diagram { .. } | Stop::Symbol { .. }));
        if !alone || !cards.iter().any(|card| card.stop == Stop::Files) {
            return None;
        }
        let holds_none = self.topology.children(module).is_empty() && self.topology.hidden_children(module).is_empty();
        let files = below(module, &Stop::Files);
        let shown = holds_none && self.assembly.scene(module)?.contacts.is_empty() && self.atlas.sheet(&files).is_some();
        shown.then_some(files)
    }

    /// The key of what `layer` shows: its own, or the one of its files.
    pub(super) fn drawn_from<'a>(&self, layer: &'a str) -> Cow<'a, str> {
        self.files_of(layer).map_or(Cow::Borrowed(layer), Cow::Owned)
    }

    /// Whether `layer` shows files, or something inside one.
    pub(super) fn shows_files(&self, layer: &str) -> bool {
        self.atlas.shows_files(&self.drawn_from(layer))
    }

    /// What to know of the layer or the card `id` besides what it lists.
    pub(super) fn notes(&self, id: &str) -> Vec<String> {
        self.atlas.notes(&self.drawn_from(id))
    }

    /// The module whose own layer shows what `layer` holds.
    pub(super) fn shown_by<'a>(&self, layer: &'a str) -> Option<&'a str> {
        parent(layer).filter(|module| self.files_of(module).as_deref() == Some(layer))
    }

    /// Whether `layer` is drawn from a sheet and not from the modules in it.
    pub(super) fn is_sheet(&self, layer: &str) -> bool {
        is_inside(layer) || self.files_of(layer).is_some()
    }

    /// Whether files are all that `layer` holds, each a card with its name on
    /// it, so that a list of their names says nothing more.
    pub(super) fn is_of_files(&self, layer: &str) -> bool {
        self.atlas.is_of_files(layer)
            && self.topology.children(layer).is_empty()
            && self.topology.hidden_children(layer).is_empty()
            && self.assembly.scene(layer).is_none_or(|scene| scene.contacts.is_empty())
    }

    /// Another number whenever `layer` shows something else.
    pub(super) fn stamp(&self, layer: &str) -> u64 {
        let own = self.atlas.stamp(layer);
        self.files_of(layer).map_or(own, |files| own.rotate_left(1) ^ self.atlas.stamp(&files))
    }

    /// Whether there still is such a layer.
    pub(super) fn holds(&self, layer: &str) -> bool {
        self.topology.path(layer).is_some() || self.atlas.holds(layer)
    }

    /// The route and the stops that open `id`, a module, a group or a layer
    /// below one. A layer nothing is known of opens the nearest one above it.
    pub(super) fn way(&self, id: &str) -> Option<(Vec<String>, Vec<Stop>)> {
        let module = owner(id);
        let route = self.topology.path(module)?;
        let mut stops = parse(id).map(|(_, stops)| stops).unwrap_or_default();
        self.atlas.trim(module, &mut stops);
        if self.shown_by(&key(module, &stops)).is_some() {
            stops.clear();
        }
        Some((route, stops))
    }
}

/// The whole path of the file `buffer` is of.
fn file_of(buffer: &Entity<Buffer>, cx: &App) -> Option<PathBuf> {
    let file = project::File::from_dyn(buffer.read(cx).file())?;
    Some(file.worktree.read(cx).absolutize(&file.path))
}

/// Everything read and worked out off the UI thread for one atlas.
struct Read {
    atlas: Atlas,
    digests: Digests,
    watched: Watched,
    seen: look::Seen,
    scope: code::Scope,
    /// The open batches with their diagrams checked.
    proven: Vec<Proven>,
}

/// What it is made from.
struct Basis {
    links: Arc<LinksFile>,
    assembly: Arc<Assembly>,
    topology: Arc<Topology>,
    code: Option<Arc<Code>>,
    stage: Stage,
    spelling: Spelling,
    chips: Vec<Chip>,
    diagrams: diagrams::Basis,
}

fn read(root: &Path, known: &Basis, mut digests: Digests) -> Read {
    let links = files(&known.links, &known.assembly);
    // Before anything is read of them, so that no change is missed.
    let drawn_from = known.diagrams.files();
    let named = || links.iter().map(|link| link.path.as_str()).chain(drawn_from.iter().copied());
    let seen = look::Seen::new(root, named());
    let kept: Vec<_> = known.diagrams.kept.iter().collect();
    let checked = digests.check(root, &links, &kept, &known.diagrams.suggested_files());
    let found = &checked.links;
    let of_code = OfCode {
        code: known.code.as_deref(),
        stage: &known.stage,
        indexes: &|path| supports_code(Path::new(path)),
        name: &|module| known.topology.layer_label(module).to_owned(),
        spelling: known.spelling,
    };
    let mut layers = layers(&links, found, &known.assembly, of_code);
    layers.note_texts(&checked.texts);
    layers.add_chips(&known.chips, &known.assembly);
    let (drawn, proven) = known.diagrams.read(&checked, &links, known.spelling, &known.assembly);
    layers.add_diagrams(&drawn, &known.assembly);
    let there = links.iter().zip(found).filter(|(_, found)| !matches!(found, Found::Missing | Found::Unread));
    let scope = code::Scope::new(root, there.map(|(link, _)| link.path.as_str()), known.spelling);
    let paths = named().filter_map(|path| Some((path_key(&confined(root, path).ok()?, known.spelling), path.to_owned())));
    let watched = Watched { spelling: known.spelling, paths: paths.collect() };
    Read { atlas: Atlas::of(layers, known.code.clone()), watched, seen, digests, scope, proven }
}

impl SystemGraphView {
    pub(super) fn atlas(&self) -> &Arc<Atlas> {
        &self.inside.atlas
    }

    /// Makes the atlas again when what it was made from changed, one at a
    /// time. The one shown stays until then.
    pub(super) fn refresh_inside(&mut self, cx: &mut Context<Self>) {
        let (Some((links, _)), Some(assembly), Some(root)) = (self.links_file(), &self.assembly, self.design_root(cx)) else {
            if self.inside.made.is_some() {
                self.inside.made = None;
                self.set_atlas(Atlas::default());
            }
            return;
        };
        let (links, assembly) = (links.clone(), assembly.clone());
        self.watch_linked_files(cx);
        self.refresh_unsaved(cx);
        let topology = self.topology(&assembly);
        self.inside.note_diagrams(&self.document.view, &assembly, &self.edit);
        let (code, stage) = self.inside.index.known();
        let wanted = Made {
            links: Arc::downgrade(&links),
            assembly: Arc::downgrade(&assembly),
            topology: Arc::downgrade(&topology),
            code: code.as_ref().map(Arc::downgrade),
            stage: without_code(code.as_ref(), &stage),
            revision: self.inside.revision,
            catalogs: self.inside.catalogs.revision(),
            diagrams: self.inside.diagrams.key(),
        };
        // Until the layers are made from it, what the index found is still to
        // come.
        let ahead = stage == Stage::Ready && self.inside.made.as_ref().is_some_and(|made| !made.same_code(&wanted));
        let unsaved = std::mem::take(&mut self.inside.unsaved);
        self.inside.mark(if ahead { Stage::Indexing } else { stage.clone() }, &unsaved);
        self.inside.unsaved = unsaved;
        if self.inside.making.is_some() || self.inside.made.as_ref() == Some(&wanted) {
            return;
        }
        let digests = std::mem::take(&mut self.inside.touched).unchanged(std::mem::take(&mut self.inside.digests));
        let spelling = self.spelling(cx);
        let chips = self.inside.catalogs.listed();
        let diagrams = self.inside.diagrams.basis(&self.document.view);
        self.inside.making = Some(cx.spawn(async move |this, cx| {
            let known = Basis { links, assembly, topology, code, stage, spelling, chips, diagrams };
            let work = cx.background_spawn(async move { read(&root, &known, digests) });
            let Read { atlas, digests, watched, seen, scope, proven } = work.await;
            this.update(cx, |this, cx| {
                this.inside.making = None;
                this.inside.made = Some(wanted);
                this.inside.digests = digests;
                this.inside.look.read(seen);
                if *this.inside.watched != watched {
                    this.inside.watched = Arc::new(watched);
                    this.inside.buffers_changed = true;
                }
                this.set_atlas(atlas);
                this.set_code_scope(scope, cx);
                this.install_proven(proven);
                // What changed meanwhile, also while no window shows the graph.
                this.refresh_inside(cx);
                cx.notify();
            })
            .log_err();
        }));
    }

    /// How the file system of the design's project folder takes the case of
    /// letters. The project asked it when the folder was opened.
    pub(super) fn spelling(&self, cx: &App) -> Spelling {
        let root = self.design_root(cx);
        let mut folders = self.project.read(cx).visible_worktrees(cx);
        let of_design = folders.find(|tree| root.as_deref() == Some(&*tree.read(cx).abs_path()));
        let folder = of_design.as_ref().and_then(|tree| tree.read(cx).as_local());
        folder.map(|folder| Spelling { case_sensitive: folder.fs_is_case_sensitive() }).unwrap_or_default()
    }

    fn set_atlas(&mut self, atlas: Atlas) {
        self.inside.replace(atlas, self.route.last().map(String::as_str));
        self.update_change_marks();
    }

    fn watch_linked_files(&mut self, cx: &mut Context<Self>) {
        if !self.inside.watch.is_empty() {
            return;
        }
        self.inside.buffers_changed = true;
        let files = cx.subscribe(&self.project, |this, project, event: &project::Event, cx| {
            let project::Event::WorktreeUpdatedEntries(id, changes) = event else {
                return;
            };
            let Some(root) = project.read(cx).worktree_for_id(*id, cx).map(|tree| tree.read(cx).abs_path()) else {
                return;
            };
            let before = this.inside.touched.clone();
            let changes = changes.iter().map(|(path, _, change)| {
                let path = path.as_unix_str().split('/').fold(root.to_path_buf(), |whole, part| whole.join(part));
                (path, *change)
            });
            let changes: Vec<(PathBuf, PathChange)> = changes.collect();
            let watched = this.inside.watched.clone();
            this.inside.touched.add(changes.iter().filter_map(|(path, _)| watched.path(path).cloned()));
            // What is found when a folder is opened did not change.
            let changed = changes.iter().filter(|(_, change)| *change != PathChange::Loaded).map(|(path, _)| path.as_path());
            this.code_changed(changed, cx);
            if this.inside.touched != before {
                this.compare_when_settled(cx);
            }
        });
        let buffers = self.project.read(cx).buffer_store().clone();
        let buffers = cx.subscribe(&buffers, |this, _, event, cx| {
            if matches!(event, BufferStoreEvent::BufferAdded(_) | BufferStoreEvent::BufferDropped(_) | BufferStoreEvent::BufferChangedFilePath { .. }) {
                this.inside.buffers_changed = true;
                cx.notify();
            }
        });
        self.inside.watch = vec![files, buffers];
    }

    fn compare_when_settled(&mut self, cx: &mut Context<Self>) {
        let touched = self.inside.touched.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLED).await;
            this.update(cx, |this, cx| {
                // A later change waits for its own turn, and one that was
                // compared meanwhile is done.
                if touched != Touched::default() && this.inside.touched == touched {
                    this.inside.revision = this.inside.revision.wrapping_add(1);
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
    }

    /// An editor wrote the linked file `file` as a whole, so nothing more is
    /// waited for.
    fn linked_file_saved(&mut self, file: &Path, cx: &mut Context<Self>) {
        let Some(path) = self.inside.watched.path(file).cloned() else { return };
        self.inside.touched.add([path]);
        self.inside.revision = self.inside.revision.wrapping_add(1);
        self.code_saved(file, cx);
        cx.notify();
    }

    /// Works out which linked files have edits that are not on disk, when a
    /// buffer was opened, closed or changed its state.
    fn refresh_unsaved(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.inside.buffers_changed) {
            return;
        }
        let path_of = |buffer: &Entity<Buffer>, cx: &Context<Self>| self.inside.watched.path(&file_of(buffer, cx)?).cloned();
        let open: Vec<(Entity<Buffer>, String)> = self
            .project
            .read(cx)
            .opened_buffers(cx)
            .into_iter()
            .filter_map(|buffer| Some((path_of(&buffer, cx)?, buffer)))
            .map(|(path, buffer)| (buffer, path))
            .collect();
        let ids: HashSet<EntityId> = open.iter().map(|(buffer, _)| buffer.entity_id()).collect();
        self.inside.buffers.retain(|id, _| ids.contains(id));
        self.inside.unsaved = open.iter().filter(|(buffer, _)| buffer.read(cx).is_dirty()).map(|(_, path)| path.clone()).collect();
        for (buffer, _) in open {
            self.inside.buffers.entry(buffer.entity_id()).or_insert_with(|| {
                cx.subscribe(&buffer, |this, buffer, event, cx| {
                    if matches!(event, BufferEvent::DirtyChanged | BufferEvent::Saved | BufferEvent::Reloaded) {
                        this.inside.buffers_changed = true;
                        cx.notify();
                    }
                    if matches!(event, BufferEvent::Saved)
                        && let Some(file) = file_of(&buffer, cx)
                    {
                        this.linked_file_saved(&file, cx);
                    }
                })
            });
        }
    }

    /// Opens the layer that shows the file `path` of `module`, or the layer
    /// below the file when there is one, and selects its card.
    pub(super) fn open_linked_file(&mut self, module: &str, path: &str, symbol: Option<&str>) {
        let card = self.atlas().linked_card(module, path, symbol).cloned();
        if let Some(card) = card {
            self.open_inside(&card);
        }
    }

    /// Opens the layer `card` leads to, or without one the layer that shows
    /// the card, and selects it there.
    pub(super) fn open_inside(&mut self, card: &str) {
        self.navigate(card);
        self.wiring_detail = false;
        self.layer_canvas.show_diagram();
        self.select_card(card);
    }

    pub(super) fn source(&mut self, assembly: &Arc<Assembly>) -> Source {
        Source { assembly: assembly.clone(), topology: self.topology(assembly), atlas: self.inside.atlas.clone() }
    }

    /// The open layer: a module, a group, or the key of a layer below one.
    pub(super) fn open_layer(&self) -> Option<String> {
        self.route.last().map(|module| key(module, &self.inside.stops))
    }

    /// The open layer and every layer around it, the top one first.
    pub(super) fn open_layers(&self) -> Vec<String> {
        let mut layers = self.route.clone();
        if let Some(module) = self.route.last() {
            layers.extend((1..=self.inside.stops.len()).filter_map(|depth| Some(key(module, self.inside.stops.get(..depth)?))));
        }
        layers
    }

    pub(super) fn open_below(&mut self, stops: Vec<Stop>) {
        self.inside.stops = stops;
        if self.inside.is_open() {
            self.wiring_detail = false;
            self.layer_canvas.show_diagram();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        links_file,
        topology::Topology,
        view_file::{self, Op, tests::assembly},
    };
    use super::*;
    use anyhow::{Context as _, Result};
    use serde_json::json;
    use std::collections::HashMap;

    fn source(sheets: HashMap<String, Sheet>) -> Result<Source> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        Ok(Source { assembly, topology, atlas: Arc::new(Atlas::new(HashMap::new(), sheets)) })
    }

    #[test]
    fn a_key_opens_the_module_it_belongs_to_and_the_layers_known_below_it() -> Result<()> {
        let known = source(HashMap::new())?;
        let root = known.assembly.root.clone();
        let module = known.topology.children(&root).first().context("a module")?.clone();
        let files = below(&module, &Stop::Files);
        let file = Stop::File { path: "src/main.c".to_owned() };
        let known = source(HashMap::from([(files.clone(), Sheet::default())]))?;
        let route = vec![root.clone(), module.clone()];
        assert_eq!(known.way(&module), Some((route.clone(), Vec::new())));
        assert_eq!(known.way(&files), Some((route.clone(), vec![Stop::Files])));
        assert_eq!(known.way(&below(&files, &file)), Some((route.clone(), vec![Stop::Files])), "the file is not known");
        assert_eq!(known.way(&format!("{files}\u{1f}?")), Some((route, Vec::new())), "not a key");
        assert_eq!(known.way(&below("root/gone", &Stop::Files)), None);
        assert_eq!((known.parent(&files), known.parent(&module)), (Some(module.as_str()), Some(root.as_str())));
        assert!(known.holds(&files) && known.holds(&module) && !known.holds(&below(&files, &file)));
        Ok(())
    }

    #[test]
    fn a_layer_that_goes_gives_way_to_the_one_above_it() {
        let file = Stop::File { path: "src/main.c".to_owned() };
        let files = below("root/a", &Stop::Files);
        let atlas = |keys: &[&String]| Atlas::new(HashMap::new(), keys.iter().map(|key| ((*key).clone(), Sheet::default())).collect());
        let mut opened = Opened { stops: vec![Stop::Files, file.clone()], ..Opened::default() };
        opened.replace(atlas(&[&files, &below(&files, &file)]), Some("root/a"));
        assert_eq!(opened.stops.len(), 2, "still there");
        opened.replace(atlas(&[&files]), Some("root/a"));
        assert_eq!(opened.stops, [Stop::Files]);
        opened.replace(Atlas::default(), Some("root/a"));
        assert!(!opened.is_open());
    }

    const MODULE: &str = "root/CH569_MCU";

    /// Links of the module to `count` files, the first of which declares
    /// `declared`.
    fn linked(count: usize, declared: &[&str]) -> Result<(LinksFile, Atlas)> {
        let links: Vec<serde_json::Value> = (0..count)
            .map(|at| {
                json!({"id": format!("l{at}"), "subject": {"occurrence": MODULE}, "role": "implements",
                       "target": {"path": format!("src/f{at:02}.c")}, "evidence": format!("e{at}")})
            })
            .collect();
        let evidence = |at| (format!("e{at}"), json!({"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio"}));
        let evidence: serde_json::Map<String, serde_json::Value> = (0..count).map(evidence).collect();
        let file: LinksFile = serde_json::from_value(json!({"schema": links_file::SCHEMA, "links": links, "evidence": evidence}))?;
        let atlas = known(&file, declared)?;
        Ok((file, atlas))
    }

    fn known(file: &LinksFile, declared: &[&str]) -> Result<Atlas> {
        let assembly = assembly()?;
        let links = files(file, &assembly);
        let of = |(name, at): (&&str, u32)| Declaration {
            id: format!("src/f00.c#{name}"),
            name: (*name).to_owned(),
            kind: Kind::Function,
            path: "src/f00.c".to_owned(),
            first_line: at * 10 + 1,
            last_line: at * 10 + 9,
            signature: String::new(),
            block: None,
            unresolved: 0,
            indirect: 0,
        };
        let spelling = Spelling::default();
        let code = Code::new(declared.iter().zip(0..).map(of).collect(), Vec::new(), HashMap::new(), spelling);
        let of_code = OfCode { code: Some(&code), stage: &Stage::Ready, indexes: &|_| true, name: &str::to_owned, spelling };
        let layers = layers(&links, &vec![Found::Same; links.len()], &assembly, of_code);
        Ok(Atlas::of(layers, Some(Arc::new(code))))
    }

    fn open(atlas: Atlas, stops: Vec<Stop>) -> Result<Opened> {
        let mut opened = Opened { stops: stops.clone(), ..Opened::default() };
        opened.replace(atlas, Some(MODULE));
        anyhow::ensure!(opened.stops == stops, "not open to begin with: {}", opened.words());
        Ok(opened)
    }

    fn first_file() -> Stop {
        Stop::File { path: "src/f00.c".to_owned() }
    }

    /// The module with this many files linked to it and nothing else.
    fn of_files(count: usize, contacts: usize) -> Result<Source> {
        let mut assembly = assembly()?;
        let definition = assembly.instances.iter().find(|instance| instance.id == MODULE).context("the module")?.definition.clone();
        let scene = assembly.scenes.iter_mut().find(|scene| scene.id == definition).context("its definition")?;
        scene.contacts.truncate(contacts);
        let topology = Arc::new(Topology::new(&assembly));
        Ok(Source { assembly: Arc::new(assembly), topology, atlas: Arc::new(linked(count, &["run"])?.1) })
    }

    #[test]
    fn a_module_that_shows_its_many_files_asks_for_the_index_and_says_how_it_does() -> Result<()> {
        let mut source = of_files(20, 0)?;
        assert!(source.shows_files(MODULE) && source.notes(MODULE).is_empty());
        source.atlas = Arc::new(source.atlas.marked(&Stage::Indexing, std::iter::empty()));
        assert_eq!(source.notes(MODULE), ["Updating the declarations"]);
        assert!(of_files(3, 0)?.shows_files(MODULE));
        assert!(!of_files(20, 2)?.shows_files(MODULE), "it shows one card for them all");
        Ok(())
    }

    #[test]
    fn a_module_with_hidden_modules_keeps_its_own_layer_and_its_list() -> Result<()> {
        let mut source = of_files(3, 0)?;
        let root = source.assembly.root.clone();
        let inner = source.topology.children(&root).to_vec();
        let hide = Op::Hide(inner.into_iter().map(view_file::Target::Occurrence).collect());
        let view = view_file::apply(&view_file::ViewFile::default(), &source.assembly, &[root.clone()], hide);
        let view = view.map_err(|error| anyhow::anyhow!("{error}"))?;
        source.topology = Arc::new(Topology::viewed(&source.assembly, &view, false));
        let card = |key: &str| source.atlas.cards(MODULE).iter().find(|card| below(MODULE, &card.stop) == key).cloned();
        let file = card(&below(MODULE, &first_file())).context("a file")?;
        source.atlas = Arc::new(Atlas::new(HashMap::from([(root.clone(), vec![(*file).clone()])]), HashMap::new()));
        assert!(source.topology.children(&root).is_empty() && !source.topology.hidden_children(&root).is_empty());
        assert!(source.atlas.is_of_files(&root) && !source.is_of_files(&root));
        Ok(())
    }

    #[test]
    fn a_module_with_nothing_but_many_files_shows_them_itself_and_not_one_card_for_all() -> Result<()> {
        let source = of_files(20, 0)?;
        let files = below(MODULE, &Stop::Files);
        assert_eq!(source.atlas.cards(MODULE).len(), 1, "one card for all");
        assert_eq!(source.files_of(MODULE), Some(files.clone()));
        assert!(source.is_sheet(MODULE) && source.is_of_files(MODULE) && source.is_of_files(&files));
        // There is one way in and the same one out, with no stop between.
        let file = below(&files, &Stop::File { path: "src/f00.c".to_owned() });
        assert_eq!((source.parent(&file), source.parent(MODULE)), (Some(MODULE), source.topology.parent(MODULE)));
        assert_eq!(source.way(&files), source.way(MODULE));
        assert_eq!(source.way(&file).map(|(_, stops)| stops.len()), Some(2));
        assert_eq!((source.shown_by(&files), source.shown_by(&file), source.shown_by(MODULE)), (Some(MODULE), None, None));
        assert!(!source.is_of_files(&file), "it holds what the file declares");
        Ok(())
    }

    #[test]
    fn a_module_with_connections_or_few_files_keeps_its_own_layer() -> Result<()> {
        let files = below(MODULE, &Stop::Files);
        let connected = of_files(20, 2)?;
        assert_eq!((connected.files_of(MODULE), connected.is_of_files(MODULE)), (None, false), "a list names its connections");
        assert!(connected.is_of_files(&files), "the card for all files holds only them");
        assert_eq!(connected.parent(&below(&files, &Stop::File { path: "src/f00.c".to_owned() })), Some(files.as_str()));
        let few = of_files(3, 0)?;
        assert_eq!((few.files_of(MODULE), few.is_of_files(MODULE)), (None, true), "each has its card there already");
        Ok(())
    }

    #[test]
    fn a_layer_of_files_is_another_one_once_one_of_them_changes() -> Result<()> {
        let source = of_files(20, 0)?;
        let mut later = source.clone();
        assert_eq!(source.stamp(MODULE), later.stamp(MODULE));
        later.atlas = Arc::new(source.atlas.marked(&Stage::Ready, ["src/f07.c"].into_iter()));
        assert_ne!(source.stamp(&below(MODULE, &Stop::Files)), later.stamp(&below(MODULE, &Stop::Files)));
        assert_ne!(source.stamp(MODULE), later.stamp(MODULE));
        Ok(())
    }

    #[test]
    fn dismissing_a_link_that_ends_the_layer_of_all_files_opens_the_module() -> Result<()> {
        let (file, atlas) = linked(13, &[])?;
        let mut opened = open(atlas, vec![Stop::Files])?;
        let dismissed = links_file::apply(&file, links_file::LinkOp::Dismiss { id: "l12".to_owned() });
        let dismissed = dismissed.map_err(|refusal| anyhow::anyhow!("{refusal}"))?.file;
        opened.replace(known(&dismissed, &[])?, Some(MODULE));
        assert!(!opened.is_open());
        assert_eq!(opened.atlas.cards(MODULE).len(), 12, "its own layer shows the files now");
        Ok(())
    }

    #[test]
    fn deleting_the_open_declaration_opens_its_file() -> Result<()> {
        let (file, atlas) = linked(13, &["run", "stop"])?;
        let run = Stop::Symbol { path: "src/f00.c".to_owned(), id: "src/f00.c#run".to_owned() };
        let mut opened = open(atlas, vec![Stop::Files, first_file(), run])?;
        opened.replace(known(&file, &["stop"])?, Some(MODULE));
        assert_eq!(opened.stops, [Stop::Files, first_file()]);
        opened.replace(known(&file, &[])?, Some(MODULE));
        assert_eq!(opened.stops, [Stop::Files, first_file()], "it declares nothing, so its text is the layer");
        Ok(())
    }

    #[test]
    fn switching_to_a_branch_without_the_open_layer_opens_one_that_is_there() -> Result<()> {
        let (_, atlas) = linked(13, &["run"])?;
        let last = Stop::File { path: "src/f14.c".to_owned() };
        let (_, more) = linked(15, &["run"])?;
        let mut opened = open(more, vec![Stop::Files, last])?;
        opened.replace(atlas, Some(MODULE));
        assert_eq!(opened.stops, [Stop::Files], "the module has other files there");
        opened.replace(linked(2, &["run"])?.1, Some(MODULE));
        assert!(!opened.is_open(), "it has too few for a layer of them");

        let mut opened = open(linked(2, &["run"])?.1, vec![first_file()])?;
        opened.replace(linked(13, &["run"])?.1, Some(MODULE));
        assert!(!opened.is_open() && !opened.atlas.cards(MODULE).is_empty());
        opened.settle(None, false);
        assert!(!opened.is_open(), "a graph without the module");
        Ok(())
    }

    #[test]
    fn a_new_atlas_says_at_once_how_the_index_is_doing() -> Result<()> {
        let (file, atlas) = linked(13, &["run"])?;
        let mut opened = open(atlas, vec![Stop::Files])?;
        let files = below(MODULE, &Stop::Files);
        assert!(opened.atlas.notes(&files).is_empty());
        let before = opened.atlas.known();
        opened.mark(Stage::Indexing, &BTreeSet::from(["src/f03.c".to_owned()]));
        assert!(opened.atlas.known().ptr_eq(&before), "nothing else is made again");
        opened.replace(known(&file, &["run"])?, Some(MODULE));
        assert_eq!(opened.atlas.notes(&files), ["Updating the declarations"]);
        assert_eq!(opened.atlas.sheet(&files).map(|sheet| sheet.cards.iter().filter(|card| card.mark == "Unsaved").count()), Some(1));
        Ok(())
    }

    #[test]
    fn the_view_file_keeps_nothing_about_what_is_inside_a_module() -> Result<()> {
        let known = source(HashMap::new())?;
        let root = known.assembly.root.clone();
        let module = known.topology.children(&root).first().context("a module")?.clone();
        let file = view_file::ViewFile::default();
        for card in [below(&module, &Stop::Files), below(&root, &Stop::File { path: "a.c".to_owned() })] {
            let name = || "Name".to_owned();
            let edits = [
                Op::Alias { occurrence: card.clone(), name: name() },
                Op::Group { members: vec![card.clone(), module.clone()], name: name() },
                Op::Group { members: vec![card.clone(), below(&root, &Stop::Files)], name: name() },
                Op::RenameGroup { group: card.clone(), name: name() },
                Op::Hide(vec![view_file::Target::Occurrence(card.clone())]),
                Op::SetIcon { target: card.clone(), icon: Some("processor".to_owned()) },
                Op::NameRow { parent: card.clone(), members: vec![module.clone()], name: name() },
                Op::NameRow { parent: root.clone(), members: vec![card.clone()], name: name() },
            ];
            for (index, op) in edits.into_iter().enumerate() {
                let route = [root.clone(), module.clone()];
                let refused = view_file::apply_in(&file, &known.assembly, &known.topology, &route, op);
                assert!(refused.is_err(), "edit {index} of {}", shown(&card));
            }
        }
        Ok(())
    }
}
