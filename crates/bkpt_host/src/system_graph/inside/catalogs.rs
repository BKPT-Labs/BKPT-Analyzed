// SPDX-License-Identifier: GPL-3.0-or-later
//! The capability catalogs of the chips the workspace uses. They are read and
//! made into layers off the UI thread, and a few of them are kept.

use super::{Atlas, Catalog, Chip, Reading, Record, RecordKind, RecordLink, Shaped, Stop, SystemGraphView, chip};
use crate::capability_graph;
use bkpt_firmware_client::graph::{CapabilityGraph, Edge, NodeKind, Relation};
use gpui::{AppContext as _, Context, Task};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use util::ResultExt as _;

/// How many catalogs are kept at a time.
const KEPT: usize = 4;

#[derive(Default)]
pub(super) struct Catalogs {
    /// The chips of the workspace as last listed, with what each card opens.
    chips: Vec<(Stop, Chip)>,
    /// They were listed since the design was opened, if only to say that
    /// there are none.
    given: bool,
    /// What was read, the one asked for last at the end.
    kept: Vec<(Stop, Kept)>,
    failed: HashMap<Stop, String>,
    running: Option<Running>,
    shaping: Option<Task<()>>,
    /// Whether relations the catalogs did not evaluate are shown.
    candidates: bool,
    /// Counts the changes to what the cards of the chips say and open.
    revision: u64,
}

struct Kept {
    catalog: Arc<Catalog>,
    /// The SHA-256 of the catalog it was read from.
    digest: String,
    shaped: Arc<Shaped>,
    /// What `shaped` was made with.
    candidates: bool,
    /// The catalog has other content since, or can have.
    stale: bool,
}

struct Running {
    chip: Stop,
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Catalogs {
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    fn change(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// The chips with what is known of the catalog of each.
    pub(super) fn listed(&self) -> Vec<Chip> {
        let listed = self.chips.iter().map(|(stop, chip)| match &chip.catalog {
            Reading::Missing(_) => chip.clone(),
            _ => Chip { catalog: self.known(stop), ..chip.clone() },
        });
        listed.collect()
    }

    fn known(&self, chip: &Stop) -> Reading {
        let reading = self.running.as_ref().is_some_and(|running| running.chip == *chip);
        if let Some((_, kept)) = self.kept.iter().find(|(kept, _)| kept == chip) {
            Reading::Done(kept.shaped.clone())
        } else if let Some(reason) = self.failed.get(chip) {
            Reading::Failed(reason.clone())
        } else if reading || self.kept.len() < KEPT {
            Reading::Now
        } else {
            Reading::Waiting
        }
    }

    fn list(&mut self, chips: Vec<Chip>) {
        self.chips = chips.into_iter().map(|chip| (chip.stop(), chip)).collect();
        let chips = &self.chips;
        let has = |chip: &Stop| chips.iter().any(|(stop, known)| stop == chip && !matches!(known.catalog, Reading::Missing(_)));
        self.kept.retain(|(chip, _)| has(chip));
        self.running.take_if(|running| !has(&running.chip));
        self.failed.clear();
        self.change();
    }

    /// The catalog `route` was installed again or removed. What was read of it
    /// is shown until it is read again.
    fn renew(&mut self, route: &str) {
        let of_route = |chip: &Stop| matches!(chip, Stop::Chip { route: of, .. } if of == route);
        self.kept.iter_mut().filter(|(chip, _)| of_route(chip)).for_each(|(_, kept)| kept.stale = true);
        self.failed.retain(|chip, _| !of_route(chip));
        self.running.take_if(|running| of_route(&running.chip));
        self.change();
    }

    /// The catalogs were listed with these digests, by route. What was read of
    /// one that has another since is shown until it is read again.
    fn identify(&mut self, digests: &HashMap<String, String>) {
        for (chip, kept) in &mut self.kept {
            if let Stop::Chip { route, .. } = chip {
                kept.stale |= digests.get(route.as_str()).is_some_and(|digest| *digest != kept.digest);
            }
        }
        // It can have begun before the change.
        self.running = None;
        self.change();
    }

    /// Reads the catalog of `chip` again though nothing says that it changed.
    fn reread(&mut self, chip: &Stop) {
        self.kept.iter_mut().filter(|(kept, _)| kept == chip).for_each(|(_, kept)| kept.stale = true);
        self.failed.remove(chip);
        self.change();
    }

    /// The chip whose catalog is read next: one of `first`, which takes the
    /// place of the one not asked for longest, or else one of `seen`, as long
    /// as there is room.
    fn next(&mut self, first: &[Stop], seen: &[Stop]) -> Option<Chip> {
        for chip in seen.iter().chain(first) {
            if let Some(at) = self.kept.iter().position(|(kept, _)| kept == chip) {
                let kept = self.kept.remove(at);
                self.kept.push(kept);
            }
        }
        let room = self.kept.len() < KEPT;
        let to_read = |chip: &Stop, room: bool| {
            let kept = self.kept.iter().find(|(kept, _)| kept == chip);
            let due = kept.map_or(room && !self.failed.contains_key(chip), |(_, kept)| kept.stale);
            let (_, chip) = self.chips.iter().find(|(stop, _)| stop == chip).filter(|_| due)?;
            (!matches!(chip.catalog, Reading::Missing(_))).then(|| chip.clone())
        };
        let mut wanted = first.iter().map(|chip| (chip, true)).chain(seen.iter().map(|chip| (chip, room)));
        wanted.find_map(|(chip, room)| to_read(chip, room))
    }

    fn run(&mut self, running: Running) {
        self.running = Some(running);
        // Until here its card said that it waits.
        if self.kept.len() >= KEPT {
            self.change();
        }
    }

    fn finish(&mut self, chip: Stop, made: Result<Kept, String>) {
        self.running = None;
        self.kept.retain(|(kept, _)| *kept != chip);
        match made {
            Ok(kept) => {
                // Other targets of it were read before it changed.
                let route = |chip: &Stop| if let Stop::Chip { route, .. } = chip { Some(route.clone()) } else { None };
                let of_catalog = route(&chip);
                let others = self.kept.iter_mut().filter(|(other, other_kept)| route(other) == of_catalog && other_kept.digest != kept.digest);
                others.for_each(|(_, other)| other.stale = true);
                self.kept.push((chip, kept));
                let over = self.kept.len().saturating_sub(KEPT);
                self.kept.drain(..over);
            }
            Err(reason) => {
                self.failed.insert(chip, reason);
            }
        }
        self.change();
    }

    /// Why Find does not search the records of every chip.
    fn unsearched(&self) -> Option<String> {
        let counted = |count: usize| if count == 1 { "1 catalog".to_owned() } else { format!("{count} catalogs") };
        let (mut reading, mut waiting, mut failed) = (0, 0, 0);
        for (stop, _) in self.chips.iter().filter(|(_, chip)| !matches!(chip.catalog, Reading::Missing(_))) {
            match self.known(stop) {
                Reading::Now => reading += 1,
                Reading::Waiting => waiting += 1,
                Reading::Failed(_) => failed += 1,
                Reading::Done(_) | Reading::Missing(_) => {}
            }
        }
        let said = [
            (reading, "still being read"),
            (waiting, "not searched: Studio keeps 4 at a time"),
            (failed, "could not be read"),
        ];
        let said = said.into_iter().filter(|(count, _)| *count > 0).map(|(count, what)| format!("{} {what}", counted(count)));
        Some(said.collect::<Vec<_>>().join(". ")).filter(|said| !said.is_empty())
    }
}

/// What a catalog says, without what only the tools need.
fn catalog(graph: &CapabilityGraph, part: &str, notes: Vec<String>) -> Catalog {
    let records = graph.nodes.iter().zip(graph.labels()).map(|(node, label)| Record {
        kind: match node.kind {
            NodeKind::Capability => RecordKind::Capability,
            NodeKind::Implementation => RecordKind::Implementation,
            NodeKind::Resource => RecordKind::Resource,
        },
        id: node.id.clone(),
        label,
        group: node.group.clone(),
        summary: node.summary.clone(),
        attributes: node.attributes.clone(),
        conditions: node.conditions.clone(),
        evidence: node.evidence.clone(),
    });
    let link = |edge: &Edge| {
        let mut facts = Vec::new();
        match &edge.relation {
            Relation::Catalog { id, .. } => facts.push(("Relation".to_owned(), id.clone())),
            Relation::Candidate { parameter_dependent: true, .. } => facts.push(("Depends on request parameters".to_owned(), String::new())),
            _ => {}
        }
        facts.extend(edge.conditions.iter().map(|(name, value)| (format!("when {name}"), value.clone())));
        if !edge.evidence.is_empty() {
            facts.push(("Evidence".to_owned(), edge.evidence.join(", ")));
        }
        RecordLink { from: edge.from, to: edge.to, label: edge.relation.label(), candidate: edge.relation.is_candidate(), facts }
    };
    Catalog {
        route: graph.route.clone(),
        target: graph.target.clone(),
        part: part.to_owned(),
        records: records.collect(),
        links: graph.edges.iter().map(link).collect(),
        dangling: graph.dangling.clone(),
        notes,
    }
}

/// Blocking: reads the catalog of `chip` and makes its layers.
fn read(chip: &Chip, candidates: bool, cancelled: &AtomicBool) -> Result<Kept, String> {
    let (firmware, graph) = capability_graph::read(&chip.route, &chip.target, cancelled)?;
    let catalog = Arc::new(catalog(&graph, &chip.part, firmware.qualification));
    Ok(Kept { shaped: Arc::new(Shaped::new(&catalog, candidates)), catalog, digest: graph.catalog_sha256, candidates, stale: false })
}

/// The chips that `layers` show a card or something inside of.
fn chips_in<'a>(atlas: &Atlas, layers: impl Iterator<Item = &'a str>) -> Vec<Stop> {
    let mut chips = Vec::new();
    for layer in layers {
        let cards = atlas.cards(layer).iter().filter(|card| matches!(card.stop, Stop::Chip { .. }));
        for chip in cards.map(|card| card.stop.clone()).chain(chip(layer)) {
            if !chips.contains(&chip) {
                chips.push(chip);
            }
        }
    }
    chips
}

impl SystemGraphView {
    /// The workspace uses `chips` now.
    pub(in super::super) fn list_chips(&mut self, chips: Vec<Chip>) {
        let catalogs = &mut self.inside.catalogs;
        catalogs.given = true;
        if !(chips.is_empty() && catalogs.chips.is_empty()) {
            catalogs.list(chips);
        }
    }

    /// Whether the open design was given the chips of the workspace.
    pub(in super::super) fn has_listed_chips(&self) -> bool {
        self.inside.catalogs.given
    }

    pub(in super::super) fn identify_catalogs(&mut self, digests: &HashMap<String, String>) {
        self.inside.catalogs.identify(digests);
    }

    /// Reads the catalog of `chip` again, and which targets there are now.
    pub(in super::super) fn reread_catalog(&mut self, chip: &Stop, cx: &mut Context<Self>) {
        self.inside.catalogs.reread(chip);
        self.chips.list_anew();
        cx.notify();
    }

    pub(in super::super) fn renew_catalog(&mut self, route: &str) {
        self.inside.catalogs.renew(route);
    }

    /// `layers` are open or drawn, and `first` are the open one and what is
    /// picked on it. Reads the catalogs of the chips among them, one at a time.
    pub(in super::super) fn want_catalogs(&mut self, first: &[String], layers: &[String], cx: &mut Context<Self>) {
        self.shape_catalogs(cx);
        if self.inside.catalogs.chips.is_empty() {
            return;
        }
        let first: Vec<Stop> = first.iter().filter_map(|id| chip(id)).collect();
        let mut seen = chips_in(&self.inside.atlas, layers.iter().map(String::as_str));
        if self.is_searching(cx) {
            seen.extend(self.inside.catalogs.chips.iter().map(|(stop, _)| stop.clone()));
        }
        let catalogs = &mut self.inside.catalogs;
        let Some(next) = catalogs.next(&first, &seen).filter(|_| catalogs.running.is_none()) else { return };
        let (chip, cancelled, candidates) = (next.stop(), Arc::new(AtomicBool::new(false)), catalogs.candidates);
        let task = cx.spawn({
            let (chip, cancelled) = (chip.clone(), cancelled.clone());
            async move |this, cx| {
                let made = cx.background_spawn(async move { read(&next, candidates, &cancelled) }).await;
                this.update(cx, |this, cx| {
                    this.inside.catalogs.finish(chip, made);
                    cx.notify();
                })
                .log_err();
            }
        });
        self.inside.catalogs.run(Running { chip, cancelled, _task: task });
    }

    /// Makes the layers again of the catalogs that were made with another
    /// choice of candidates. Those stay until then.
    fn shape_catalogs(&mut self, cx: &mut Context<Self>) {
        let catalogs = &mut self.inside.catalogs;
        let candidates = catalogs.candidates;
        let others = catalogs.kept.iter().filter(|(_, kept)| kept.candidates != candidates);
        let others: Vec<(Stop, Arc<Catalog>)> = others.map(|(chip, kept)| (chip.clone(), kept.catalog.clone())).collect();
        if others.is_empty() || catalogs.shaping.is_some() {
            return;
        }
        catalogs.shaping = Some(cx.spawn(async move |this, cx| {
            let work = cx.background_spawn(async move {
                let shaped = others.into_iter().map(|(chip, catalog)| (chip, Arc::new(Shaped::new(&catalog, candidates)), catalog));
                shaped.collect::<Vec<_>>()
            });
            let shaped = work.await;
            this.update(cx, |this, cx| {
                let catalogs = &mut this.inside.catalogs;
                catalogs.shaping = None;
                for (chip, shaped, catalog) in shaped {
                    let same = |(of, kept): &&mut (Stop, Kept)| *of == chip && Arc::ptr_eq(&kept.catalog, &catalog);
                    if let Some((_, kept)) = catalogs.kept.iter_mut().find(same) {
                        (kept.shaped, kept.candidates) = (shaped, candidates);
                    }
                }
                catalogs.change();
                cx.notify();
            })
            .log_err();
        }));
    }

    /// Whether relations are shown that the catalogs did not evaluate.
    pub(in super::super) fn shows_candidates(&self) -> bool {
        self.inside.catalogs.candidates
    }

    pub(in super::super) fn show_candidates(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.inside.catalogs.candidates = shown;
        cx.notify();
    }

    /// Whether the catalog of a chip on `layer`, or the list of all catalogs
    /// where the module is a chip, could not be read.
    pub(in super::super) fn catalogs_failed(&self, layer: &str) -> bool {
        let unlisted = self.inside.atlas.lacks_catalog(layer) && self.chip_catalog_error().is_some();
        let failed = &self.inside.catalogs.failed;
        unlisted || (!failed.is_empty() && chips_in(&self.inside.atlas, std::iter::once(layer)).iter().any(|chip| failed.contains_key(chip)))
    }

    pub(in super::super) fn retry_catalogs(&mut self, cx: &mut Context<Self>) {
        self.inside.catalogs.failed.clear();
        self.inside.catalogs.change();
        if self.chip_catalog_error().is_some() {
            self.chips.list_again();
        }
        cx.notify();
    }

    /// What to know where Find does not search every catalog.
    pub(in super::super) fn unsearched_catalogs(&self) -> Option<String> {
        self.inside.catalogs.unsearched()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(target: &str) -> Chip {
        Chip {
            part: target.to_owned(),
            route: "lab".to_owned(),
            target: target.to_owned(),
            modules: vec![format!("root/{target}")],
            catalog: Reading::Waiting,
        }
    }

    fn kept() -> Kept {
        kept_of("first")
    }

    fn kept_of(digest: &str) -> Kept {
        let catalog = Arc::new(Catalog::default());
        Kept { shaped: Arc::new(Shaped::new(&catalog, false)), catalog, digest: digest.to_owned(), candidates: false, stale: false }
    }

    fn of(targets: &[&str]) -> Vec<Stop> {
        targets.iter().map(|target| chip(target).stop()).collect()
    }

    /// Reads what is wanted until there is nothing left to, and gives the
    /// targets in the order they were read.
    fn read_all(catalogs: &mut Catalogs, first: &[&str], seen: &[&str]) -> Vec<String> {
        let mut read = Vec::new();
        while let Some(next) = catalogs.next(&of(first), &of(seen)) {
            catalogs.finish(next.stop(), Ok(kept()));
            read.push(next.target);
            assert!(read.len() <= 10, "read over and over: {read:?}");
        }
        read
    }

    fn done(catalogs: &Catalogs) -> Vec<String> {
        catalogs.listed().into_iter().filter(|chip| matches!(chip.catalog, Reading::Done(_))).map(|chip| chip.target).collect()
    }

    #[test]
    fn four_catalogs_are_kept_and_only_a_picked_chip_takes_the_place_of_another() {
        let all = ["a", "b", "c", "d", "e", "f"];
        let mut catalogs = Catalogs::default();
        catalogs.list(all.map(chip).to_vec());
        assert!(catalogs.next(&[], &[]).is_none(), "none is read before its card is seen");
        assert_eq!(read_all(&mut catalogs, &[], &all), ["a", "b", "c", "d"]);
        assert_eq!(done(&catalogs), ["a", "b", "c", "d"]);
        assert!(matches!(catalogs.known(&chip("e").stop()), Reading::Waiting));
        assert_eq!(read_all(&mut catalogs, &["e"], &["a", "b"]), ["e"]);
        assert_eq!(done(&catalogs), ["a", "b", "d", "e"], "c was not asked for longest");
        assert_eq!(read_all(&mut catalogs, &["e"], &all), Vec::<String>::new());
        assert_eq!(catalogs.unsearched().as_deref(), Some("2 catalogs not searched: Studio keeps 4 at a time"));
    }

    #[test]
    fn a_catalog_that_was_installed_again_is_shown_until_it_is_read() {
        let mut catalogs = Catalogs::default();
        catalogs.list(vec![chip("a"), chip("b")]);
        read_all(&mut catalogs, &[], &["a", "b"]);
        catalogs.renew("other");
        assert_eq!(read_all(&mut catalogs, &[], &["a", "b"]), Vec::<String>::new());
        catalogs.renew("lab");
        catalogs.list(vec![chip("a"), chip("b")]);
        assert_eq!(done(&catalogs), ["a", "b"]);
        assert_eq!(read_all(&mut catalogs, &[], &["a", "b"]).len(), 2);
        catalogs.list(vec![chip("b")]);
        assert_eq!(catalogs.kept.len(), 1, "what is not used any more is let go");
    }

    #[test]
    fn a_catalog_with_other_content_is_read_again_and_no_other() {
        let mut catalogs = Catalogs::default();
        let other = Chip { route: "shop".to_owned(), ..chip("c") };
        catalogs.list(vec![chip("a"), chip("b"), other.clone()]);
        let seen: Vec<Stop> = vec![chip("a").stop(), chip("b").stop(), other.stop()];
        let read = |catalogs: &mut Catalogs, digest: &str| {
            let mut read = Vec::new();
            while let Some(next) = catalogs.next(&[], &seen) {
                catalogs.finish(next.stop(), Ok(kept_of(digest)));
                read.push(next.target);
                assert!(read.len() <= 10, "read over and over: {read:?}");
            }
            read
        };
        assert_eq!(read(&mut catalogs, "first"), ["a", "b", "c"]);
        let listed = |lab: &str| HashMap::from([("lab".to_owned(), lab.to_owned()), ("shop".to_owned(), "first".to_owned())]);
        catalogs.identify(&listed("first"));
        assert!(read(&mut catalogs, "first").is_empty(), "the same content");
        catalogs.identify(&listed("second"));
        assert_eq!(done(&catalogs), ["a", "b", "c"], "shown until it is read");
        assert_eq!(read(&mut catalogs, "second"), ["a", "b"]);
        // One is asked for by hand, and turns out to have changed again.
        catalogs.reread(&chip("b").stop());
        assert_eq!(read(&mut catalogs, "third"), ["b", "a"]);
        assert!(!catalogs.given);
    }

    #[test]
    fn a_catalog_that_can_not_be_read_is_read_again_only_when_asked() {
        let mut catalogs = Catalogs::default();
        catalogs.list(vec![chip("a")]);
        catalogs.finish(chip("a").stop(), Err("no tool".to_owned()));
        assert!(matches!(catalogs.known(&chip("a").stop()), Reading::Failed(reason) if reason == "no tool"));
        assert!(catalogs.next(&of(&["a"]), &[]).is_none());
        catalogs.renew("lab");
        assert!(catalogs.next(&of(&["a"]), &[]).is_some());
    }

    #[test]
    fn a_chip_without_a_catalog_is_never_read() {
        let mut catalogs = Catalogs::default();
        catalogs.list(vec![Chip { route: String::new(), target: String::new(), catalog: Reading::Missing(None), ..chip("a") }]);
        let listed = catalogs.listed();
        let stops: Vec<Stop> = listed.iter().map(Chip::stop).collect();
        assert!(catalogs.next(&stops, &stops).is_none());
        assert!(matches!(listed.first().map(|chip| &chip.catalog), Some(Reading::Missing(None))));
        assert_eq!(catalogs.unsearched(), None);
    }

    #[test]
    fn a_catalog_keeps_its_own_words_and_what_it_did_not_evaluate_is_marked() {
        let node = |kind, id: &str| bkpt_firmware_client::graph::Node {
            kind,
            id: id.to_owned(),
            group: "g".to_owned(),
            summary: String::new(),
            attributes: Default::default(),
            conditions: Default::default(),
            evidence: Vec::new(),
        };
        let edge = |from, to, relation| Edge {
            from,
            to,
            relation,
            conditions: std::collections::BTreeMap::from([("mode".to_owned(), "run".to_owned())]),
            evidence: vec!["manual".to_owned()],
        };
        let mut graph = CapabilityGraph::default();
        graph.nodes = vec![node(NodeKind::Capability, "ask"), node(NodeKind::Resource, "line"), node(NodeKind::Resource, "clock")];
        graph.edges = vec![
            edge(0, 1, Relation::Candidate { role: "input".to_owned(), parameter_dependent: true }),
            edge(1, 2, Relation::Catalog { id: "e1".to_owned(), relation: "clocked by".to_owned() }),
        ];
        let made = catalog(&graph, "part one", vec!["Reviewed".to_owned()]);
        let links: Vec<(&str, bool)> = made.links.iter().map(|link| (link.label.as_str(), link.candidate)).collect();
        assert_eq!(links, [("candidate for role input", true), ("clocked by", false)]);
        let facts: Vec<&str> = made.links.iter().filter_map(|link| link.facts.first()).map(|(name, _)| name.as_str()).collect();
        assert_eq!(facts, ["Depends on request parameters", "Relation"]);
        assert_eq!((made.records.len(), made.part.as_str(), made.notes.len()), (3, "part one", 1));
    }
}
