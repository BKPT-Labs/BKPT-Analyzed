// SPDX-License-Identifier: GPL-3.0-or-later
//! The diagrams an agent drew: the ones kept in the view file, compared with
//! the files they were drawn from, and the ones open suggestions hold, checked
//! against the files they name.

use super::super::{
    SystemGraphView,
    edit_mode::GhostItem,
    layers::matrix::reveal,
    view_file::{self, DiagramOp, ViewFile},
};
use super::{Assembly, Checked, Digests, Drawn, FileLink, Opened, SheetCard, Spelling, Standing};
use bkpt_system_graph::{
    diagram::{self, Diagram, Files, SourceFile},
    draft::{Batch, Conversion, CurrentSources, Item, Selection, Store},
};
use gpui::{AppContext as _, Context, Window};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
    sync::{Arc, Weak},
};
use util::ResultExt as _;

/// An open batch that suggests diagrams, with the conversion the picture was
/// drawn from. None of its diagrams is checked in that.
#[derive(Clone)]
pub(in super::super) struct Suggested {
    batch: Batch,
    base: Arc<Conversion>,
}

/// The same after its diagrams were checked.
pub(in super::super) struct Proven {
    pub(in super::super) batch: String,
    pub(in super::super) revision: u32,
    pub(in super::super) base: Arc<Conversion>,
    pub(in super::super) conversion: Arc<Conversion>,
}

/// What there is to draw.
#[derive(Default)]
pub(super) struct Diagrams {
    /// What `kept` was read from.
    of: (Weak<ViewFile>, Weak<Assembly>),
    /// The same while the kept diagrams do not change.
    kept: Arc<Vec<Diagram>>,
    /// How many others the view file has that are not shown.
    not_shown: usize,
    open: Vec<Suggested>,
}

/// The state of what there is to draw, to know when to read it again.
#[derive(Clone)]
pub(super) struct Key {
    kept: Weak<Vec<Diagram>>,
    open: Vec<(String, u32, usize, Weak<Conversion>)>,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        let same = |((batch, revision, items, base), other): (&(String, u32, usize, Weak<Conversion>), &(String, u32, usize, Weak<Conversion>))| {
            (batch, revision, items) == (&other.0, &other.1, &other.2) && base.ptr_eq(&other.3)
        };
        self.kept.ptr_eq(&other.kept) && self.open.len() == other.open.len() && self.open.iter().zip(&other.open).all(same)
    }
}

fn key_of(batch: &Batch, base: &Arc<Conversion>) -> (String, u32, usize, Weak<Conversion>) {
    (batch.id.clone(), batch.revision, batch.items.len(), Arc::downgrade(base))
}

/// Whether the batch suggests a diagram.
pub(in super::super) fn suggests(batch: &Batch) -> bool {
    batch.items.iter().any(|item| matches!(item, Item::Diagram(_)))
}

impl Diagrams {
    fn keep(&mut self, view: &Arc<ViewFile>, assembly: &Arc<Assembly>) {
        let of = (Arc::downgrade(view), Arc::downgrade(assembly));
        if self.of.0.ptr_eq(&of.0) && self.of.1.ptr_eq(&of.1) {
            return;
        }
        self.of = of;
        let (kept, issues) = view_file::diagrams(view, assembly);
        self.not_shown = issues.len();
        if !kept.iter().copied().eq(self.kept.iter()) {
            self.kept = Arc::new(kept.into_iter().cloned().collect());
        }
    }

    /// The batches open now, or `None` while they are drawn again. Until then
    /// the ones shown stay, without the items that are gone.
    fn suggest(&mut self, open: Option<Vec<(&Batch, &Arc<Conversion>)>>, store: Option<&Store>) {
        let Some(open) = open else {
            self.open.retain_mut(|shown| {
                let Some(open) = store.and_then(|store| store.get(&shown.batch.id)) else {
                    return false;
                };
                shown.batch.items.retain(|item| open.item(item.reference()).is_some());
                true
            });
            return;
        };
        let now = open.iter().map(|(batch, base)| key_of(batch, base)).collect();
        if (Key { open: now, ..self.key() }) != self.key() {
            self.open = open.into_iter().map(|(batch, base)| Suggested { batch: batch.clone(), base: base.clone() }).collect();
        }
    }

    pub(super) fn key(&self) -> Key {
        Key { kept: Arc::downgrade(&self.kept), open: self.open.iter().map(|open| key_of(&open.batch, &open.base)).collect() }
    }

    pub(super) fn basis(&self, view: &Arc<ViewFile>) -> Basis {
        Basis { view: view.clone(), kept: self.kept.clone(), open: self.open.clone() }
    }
}

impl Opened {
    /// How many kept diagrams are not shown. `view_file::diagrams` says why.
    pub(in super::super) fn diagrams_not_shown(&self) -> usize {
        self.diagrams.not_shown
    }

    /// Takes up what there is to draw now.
    pub(super) fn note_diagrams(&mut self, view: &Arc<ViewFile>, assembly: &Arc<Assembly>, edit: &super::super::edit_mode::State) {
        self.diagrams.keep(view, assembly);
        self.diagrams.suggest(edit.suggested(), edit.store());
    }
}

/// What the diagrams are read from, off the UI thread.
pub(super) struct Basis {
    view: Arc<ViewFile>,
    pub(super) kept: Arc<Vec<Diagram>>,
    open: Vec<Suggested>,
}

impl Basis {
    /// The files the suggested ones name.
    pub(super) fn suggested_files(&self) -> BTreeSet<&str> {
        self.open.iter().flat_map(|open| open.batch.diagram_files()).collect()
    }

    /// Every file a diagram was drawn from.
    pub(super) fn files(&self) -> BTreeSet<&str> {
        let kept = self.kept.iter().flat_map(|diagram| &diagram.sources).map(|source| source.path.as_str());
        kept.chain(self.suggested_files()).collect()
    }

    /// The cards to add, and the open batches with their diagrams checked.
    pub(super) fn read(&self, read: &Checked, links: &[FileLink], spelling: Spelling, assembly: &Assembly) -> (Vec<Drawn>, Vec<Proven>) {
        let kept = self.kept.iter().zip(&read.diagrams);
        let kept = kept.map(|(diagram, found)| Drawn { id: diagram.id.clone(), diagram: diagram.clone(), standing: Standing::Kept(found.clone()) });
        let mut drawn: Vec<Drawn> = kept.collect();
        let current = CurrentSources { files: &read.files, links, spelling, assembly, view: &self.view };
        let mut taken = HashSet::new();
        let mut proven = Vec::new();
        for open in &self.open {
            let batch = &open.batch;
            let conversion = (*open.base).clone().with_diagrams(batch, &current, &mut taken);
            drawn.extend(conversion.drawn_diagrams(batch).into_iter().map(|(_, drawn)| drawn));
            proven.push(Proven { batch: batch.id.clone(), revision: batch.revision, base: open.base.clone(), conversion: Arc::new(conversion) });
        }
        (drawn, proven)
    }
}

const NOT_KEPT: &str = "This diagram is not kept any more.";

/// Asks the agent to draw what the engineer has open. Nothing is sent before
/// the engineer sends it.
pub(in super::super) const DRAW_STATES: &str = "Draw the state machine with agent";

/// The file of a file card that an agent can draw. It reads the file itself,
/// so the languages of the code index do not matter.
pub(in super::super) fn drawable(card: &SheetCard) -> Option<&str> {
    card.file().filter(|_| card.is_text)
}

/// What the engineer sends to have the states of a file drawn.
pub(in super::super) fn draw_states(path: &str) -> String {
    format!("Draw the state machine in {path} as a diagram on the System Graph.")
}

/// The same for a diagram that is there already.
pub(in super::super) fn draw_again(id: &str) -> String {
    format!("Draw the diagram {id} again from its files as they are now, to replace it.")
}

/// The files that the diagrams of `batch` name, as they are now. Reads the
/// disk.
pub(in super::super) fn files_of(root: &Path, batch: &Batch) -> Files {
    Digests::default().check(root, &[], &[], &batch.diagram_files()).files
}

/// Each file of `diagram` as it is now, unless one is gone or something in
/// the diagram is past its end.
fn sources_now(root: &Path, diagram: &Diagram) -> Result<Vec<SourceFile>, String> {
    let paths = diagram.sources.iter().map(|source| source.path.as_str()).collect();
    let files = Digests::default().check(root, &[], &[], &paths).files;
    let lines = |path: &str| files.get(path).and_then(|read| Some(read.as_ref().ok()?.lines));
    diagram::check_lines(diagram.kind, &diagram.nodes, &diagram.edges, lines)?;
    let now = diagram.sources.iter().map(|source| {
        let read = files.get(&source.path).ok_or_else(|| format!("{} was not read", source.path))?.as_ref().map_err(String::clone)?;
        Ok(SourceFile { path: source.path.clone(), sha256: read.sha256.clone() })
    });
    now.collect()
}

impl SystemGraphView {
    /// The batch and the item of the suggested diagram whose card is `card`.
    fn suggested_diagram(&self, card: &str) -> Option<(String, GhostItem)> {
        let (batch, reference) = self.edit.suggested_diagrams().into_iter().find(|(_, _, of)| of == card).map(|(batch, reference, _)| (batch, reference))?;
        let item = self.ghost_items_of(self.edit.store()?.get(batch)?).into_iter().find(|item| item.reference == reference)?;
        Some((batch.to_owned(), item))
    }

    /// Keep on the card of a suggested diagram. One with a file that is not
    /// linked opens the form to link it instead.
    pub(in super::super) fn keep_diagram(&mut self, card: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((batch, item)) = self.suggested_diagram(card) else {
            return self.refuse("This suggestion is not open any more.", cx);
        };
        if let Some((module, path)) = item.unlinked {
            self.link_diagram_file(module, path, window, cx);
            return self.refuse(format!("{} cannot be kept: {}", item.label, item.state.reason().unwrap_or_default()), cx);
        }
        let kept = self.draft_keep(&batch, Selection::Items(vec![item.reference]), false, cx);
        self.report_refusal(kept.map(|_| ()), cx);
    }

    pub(in super::super) fn discard_diagram(&mut self, card: &str, cx: &mut Context<Self>) {
        match self.suggested_diagram(card) {
            Some((batch, item)) => self.discard_ghost_item(&batch, &item.reference, cx),
            None => self.refuse("This suggestion is not open any more.", cx),
        }
    }

    /// Offers to link the file to the module, in the module's own details.
    pub(in super::super) fn link_diagram_file(&mut self, module: String, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(blocker) = self.links_blocker(cx) {
            return self.refuse(blocker, cx);
        }
        reveal(self, &module, path.clone());
        self.open_link_form(self.design_identity(), module, None, path, window, cx);
        cx.notify();
    }

    /// The kept diagram whose card has this id.
    fn kept_diagram(&self, id: &str) -> Option<Diagram> {
        view_file::drawn_diagram(&self.document.view, self.assembly.as_ref()?, id).cloned()
    }

    /// The engineer compared the diagram with its files as they are now, and
    /// it still holds.
    pub(in super::super) fn check_diagram(&mut self, id: String, cx: &mut Context<Self>) {
        let (Some(root), Some(diagram)) = (self.design_root(cx), self.kept_diagram(&id)) else {
            return self.refuse(NOT_KEPT, cx);
        };
        let session = self.document.session();
        cx.spawn(async move |this, cx| {
            let read = diagram.clone();
            let now = cx.background_spawn(async move { sources_now(&root, &read) }).await;
            this.update(cx, |this, cx| {
                if this.document.session() != session {
                    return this.refuse("Another design was opened while the files were read. Nothing was marked as checked.", cx);
                }
                match now {
                    Ok(sources) => this.edit_diagrams(DiagramOp::Checked { of: diagram, sources }, cx),
                    Err(reason) => this.refuse(format!("{} cannot be marked as checked: {reason}. Draw it again instead.", diagram.label), cx),
                }
            })
            .log_err();
        })
        .detach();
    }

    pub(in super::super) fn remove_diagram(&mut self, id: String, cx: &mut Context<Self>) {
        match self.kept_diagram(&id) {
            Some(diagram) => self.edit_diagrams(DiagramOp::Remove(diagram), cx),
            None => self.refuse(NOT_KEPT, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Digests, Read, Stage, State, Stop, below, read};
    use super::*;
    use crate::system_graph::{links_file::LinksFile, topology::Topology, view_file::tests::assembly};
    use anyhow::{Context as _, Result};
    use bkpt_system_graph::{declared::Graph, draft, sidecar};
    use serde_json::{Value, json};
    use std::path::Path;

    const MCU: &str = "root/CH569_MCU";

    fn drawing(reference: &str) -> Value {
        json!({"kind": "diagram", "ref": reference, "why": "How it charges", "subject": {"occurrence": MCU}, "diagram_kind": "state", "label": "Charging",
               "nodes": [{"id": "idle", "label": "Idle", "role": "initial", "at": {"path": "src/charge.c", "line": 2}}], "edges": []})
    }

    /// The same as the view file keeps it, drawn from a file with this digest.
    fn kept(sha256: &str) -> Value {
        json!({"id": "charging", "kind": "state", "label": "Charging", "subject": MCU, "nodes": drawing("d")["nodes"], "edges": [],
               "sources": [{"path": "src/charge.c", "sha256": sha256}]})
    }

    fn batch(revision: u32, items: Vec<Value>) -> Result<Batch> {
        let value = json!({"id": "b-1", "revision": revision, "conversation": "thread-1", "summary": "Charging", "items": items,
                           "base": {"document": "board.system.json", "design_sha256": "a".repeat(64), "links_sha256": null}});
        Batch::from_value(value).map_err(anyhow::Error::msg)
    }

    fn converted(batch: &Batch, assembly: &Assembly) -> Result<Arc<Conversion>> {
        let (file, graph, design) = (LinksFile::default(), Graph::of(assembly), "a".repeat(64));
        let current = draft::Current { file: &file, graph: &graph, design_sha256: &design, links_sha256: None, design_name: "board.system.json" };
        Ok(Arc::new(draft::convert(batch, &current).map_err(anyhow::Error::msg)?))
    }

    fn read_in(folder: &Path, diagrams: &Diagrams, view: &Arc<ViewFile>, assembly: &Arc<Assembly>, digests: Digests) -> Read {
        read_with(folder, LinksFile::default(), diagrams, view, assembly, digests)
    }

    fn read_with(folder: &Path, links: LinksFile, diagrams: &Diagrams, view: &Arc<ViewFile>, assembly: &Arc<Assembly>, digests: Digests) -> Read {
        let known = super::super::Basis {
            links: Arc::new(links),
            assembly: assembly.clone(),
            topology: Arc::new(Topology::new(assembly)),
            code: None,
            stage: Stage::Idle,
            spelling: Spelling::default(),
            chips: Vec::new(),
            diagrams: diagrams.basis(view),
        };
        read(folder, &known, digests)
    }

    #[test]
    fn an_agent_can_draw_every_linked_text_file() -> Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::write(folder.path().join("states.py"), "state = IDLE\n")?;
        std::fs::write(folder.path().join("image.bin"), [0; 4])?;
        let link = |path: &str| json!({"id": path, "subject": {"occurrence": MCU}, "role": "implements", "target": {"path": path}, "evidence": "e"});
        let links = json!({
            "schema": crate::system_graph::links_file::SCHEMA,
            "links": [link("states.py"), link("image.bin")],
            "evidence": {"e": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio"}},
        });
        let read = read_with(folder.path(), serde_json::from_value(links)?, &Diagrams::default(), &Arc::default(), &Arc::new(assembly()?), Digests::default());
        let cards = read.atlas.cards(MCU);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards.iter().filter_map(|card| drawable(card)).collect::<Vec<_>>(), ["states.py"], "the code index does not read Python");
        Ok(())
    }

    #[test]
    fn a_suggestion_is_checked_against_the_files_as_they_were_when_it_came_in() -> Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::create_dir(folder.path().join("src"))?;
        let write = |text: &str| std::fs::write(folder.path().join("src/charge.c"), text);
        write("int state;\nstate = IDLE;\n")?;
        let (assembly, view) = (Arc::new(assembly()?), Arc::new(ViewFile::default()));
        let sent = batch(1, vec![drawing("d")])?;
        let open = sent.clone().drawn_from(&files_of(folder.path(), &sent));
        let base = converted(&open, &assembly)?;
        let mut diagrams = Diagrams::default();
        diagrams.suggest(Some(vec![(&open, &base)]), None);
        let card = below(MCU, &Stop::Diagram { id: "charging".to_owned() });

        let first = read_in(folder.path(), &diagrams, &view, &assembly, Digests::default());
        assert!(first.atlas.card(&card).is_some_and(|card| card.ghost));
        assert_eq!(first.watched.paths.values().collect::<Vec<_>>(), ["src/charge.c"], "a change of it is noticed");
        let outcome = |read: &Read| read.proven.first().and_then(|proven| proven.conversion.outcome("d").and_then(draft::Outcome::refusal));
        assert_eq!(outcome(&first).as_deref(), Some("src/charge.c is not linked to root/CH569_MCU, to a module in it or to one around it"));
        assert!(first.proven.iter().all(|proven| Arc::ptr_eq(&proven.base, &base)));

        write("int state;\n\nstate = IDLE;\n")?;
        let changed = Some("src/charge.c changed since the diagram was drawn from it");
        let second = read_in(folder.path(), &diagrams, &view, &assembly, first.digests);
        assert_eq!(outcome(&second).as_deref(), changed);
        assert!(second.atlas.card(&card).is_some(), "and it is still there to look at");
        let never_drawn = read_in(folder.path(), &diagrams, &view, &assembly, Digests::default());
        assert_eq!(outcome(&never_drawn).as_deref(), changed, "also when it changed before the first picture");
        Ok(())
    }

    #[test]
    fn a_kept_diagram_is_stale_when_its_file_changed_and_not_after_it_was_put_back() -> Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::create_dir(folder.path().join("src"))?;
        let write = |text: &str| std::fs::write(folder.path().join("src/charge.c"), text);
        let text = "int state;\nstate = IDLE;\n";
        write(text)?;
        let assembly = Arc::new(assembly()?);
        let diagram = kept(&sidecar::digest(text.as_bytes()));
        let view = |x: i32| -> Result<Arc<ViewFile>> {
            let mut view = ViewFile::default();
            view.diagrams.push(view_file::Entry::Known(serde_json::from_value(diagram.clone())?));
            view.graph = Some(format!("board-{x}"));
            Ok(Arc::new(view))
        };
        let (one, other) = (view(1)?, view(2)?);
        let mut diagrams = Diagrams::default();
        diagrams.keep(&one, &assembly);
        let key = diagrams.key();
        diagrams.keep(&other, &assembly);
        assert!(diagrams.key() == key, "another edit of the view reads nothing again");

        let card = below(MCU, &Stop::Diagram { id: "charging".to_owned() });
        let state = |read: &Read| read.atlas.card(&card).map(|card| card.state).context("the card");
        let fresh = read_in(folder.path(), &diagrams, &one, &assembly, Digests::default());
        assert_eq!((state(&fresh)?, fresh.atlas.stale().len()), (State::Plain, 0));
        write("int state;\n// more\nstate = IDLE;\n")?;
        let stale = read_in(folder.path(), &diagrams, &one, &assembly, fresh.digests);
        assert_eq!((state(&stale)?, stale.atlas.stale()), (State::Stale, [card.clone()].as_slice()));
        write(text)?;
        let back = read_in(folder.path(), &diagrams, &one, &assembly, stale.digests);
        assert_eq!(state(&back)?, State::Plain);
        std::fs::remove_file(folder.path().join("src/charge.c"))?;
        let gone = read_in(folder.path(), &diagrams, &one, &assembly, back.digests);
        assert_eq!(state(&gone)?, State::Stale);
        let nowhere = read_in(&folder.path().join("none"), &diagrams, &one, &assembly, gone.digests);
        assert_eq!((state(&nowhere)?, nowhere.atlas.stale().len()), (State::NotChecked, 0), "unknown is not fresh and not stale");

        diagrams.keep(&Arc::default(), &assembly);
        assert!(diagrams.key() != key && diagrams.kept.is_empty());
        Ok(())
    }

    #[test]
    fn marking_a_diagram_as_checked_takes_its_files_as_they_are_now() -> Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::create_dir(folder.path().join("src"))?;
        let file = folder.path().join("src/charge.c");
        let diagram = kept(&"0".repeat(64));
        let diagram: Diagram = serde_json::from_value(diagram)?;
        let text = "int state;\n// more\nstate = IDLE;\n";
        std::fs::write(&file, text)?;
        let now = sources_now(folder.path(), &diagram).map_err(anyhow::Error::msg)?;
        assert_eq!(now, [SourceFile { path: "src/charge.c".to_owned(), sha256: sidecar::digest(text.as_bytes()) }]);
        // Its state is said to be in line 2.
        std::fs::write(&file, "int state;\n")?;
        let refused = sources_now(folder.path(), &diagram).err().context("a line that is gone")?;
        assert!(refused.contains("that file ends at line 1"), "{refused}");
        std::fs::remove_file(&file)?;
        assert!(sources_now(folder.path(), &diagram).is_err_and(|refused| refused.contains("is not a file in the project folder")));
        Ok(())
    }

    #[test]
    fn while_the_suggestions_are_drawn_again_the_ones_shown_stay_without_what_went() -> Result<()> {
        let assembly = Arc::new(assembly()?);
        let open = batch(1, vec![drawing("one"), drawing("two")])?;
        let base = converted(&open, &assembly)?;
        let mut store = Store::new("board.system.json");
        store.put(open.clone(), &"a".repeat(64), None).map_err(anyhow::Error::msg)?;
        let mut diagrams = Diagrams::default();
        diagrams.suggest(Some(vec![(&open, &base)]), Some(&store));
        let key = diagrams.key();
        diagrams.suggest(Some(vec![(&open, &base)]), Some(&store));
        diagrams.suggest(None, Some(&store));
        assert!(diagrams.key() == key, "nothing to read again");
        store.discard_items("b-1", &["one".to_owned()]).map_err(anyhow::Error::msg)?;
        diagrams.suggest(None, Some(&store));
        let shown: Vec<&str> = diagrams.open.iter().flat_map(|open| open.batch.items.iter().map(Item::reference)).collect();
        assert_eq!(shown, ["two"]);
        assert!(diagrams.key() != key);
        store.remove("b-1");
        diagrams.suggest(None, Some(&store));
        assert!(diagrams.open.is_empty());
        Ok(())
    }

    #[test]
    fn many_changed_files_are_read_again_without_a_list_of_them() {
        let mut touched = super::super::Touched::default();
        touched.add((0..super::super::MOST_TOUCHED).map(|at| at.to_string()));
        assert!(!touched.more);
        touched.add(["one more".to_owned()]);
        assert!(touched.more && touched.paths.is_empty());
    }
}
