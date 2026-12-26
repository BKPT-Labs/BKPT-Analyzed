// SPDX-License-Identifier: GPL-3.0-or-later
//! The flow and state diagrams of a module, as the layers below it show them.

use super::{
    Arrow, Below, Fact, Found, Layers, Line, Place, Sheet, SheetCard, SheetLink, State, Stop, below, file_name, files::folder, last, owner, stamped,
};
use crate::{
    diagram::{self, Anchor, Diagram, Edge, Kind, Node},
    model::Assembly,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

/// The words over the row of diagrams in the layer of their module and in
/// those of the files they were drawn from.
pub(super) const DIAGRAMS: &str = "Diagrams";
/// What is said of a kept diagram, wherever it is shown. A suggested one says
/// that it is suggested, which only an agent does.
const BY_AGENT: &str = "Drawn by the agent";

/// A diagram as the layers show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    /// What its stop is called, which is no other diagram's.
    pub id: String,
    pub diagram: Diagram,
    pub standing: Standing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Kept in the view file, with what was found of each of its sources.
    Kept(Vec<Found>),
    /// Suggested by an agent, and why Keep cannot take it.
    Suggested(Option<String>),
}

impl Kind {
    /// What the graph calls it, in a word.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Flow => "flow diagram",
            Self::State => "state diagram",
        }
    }

    /// The same where it stands alone, as engineers call it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Flow => "Flow diagram",
            Self::State => "State machine",
        }
    }
}

impl SheetCard {
    /// The kind of the diagram it stands for.
    pub fn diagram(&self) -> Option<Kind> {
        let kinds = matches!(self.stop, Stop::Diagram { .. }).then_some([Kind::Flow, Kind::State]);
        kinds.into_iter().flatten().find(|kind| kind.tag() == self.tag)
    }
}

/// What the card of a file says of the diagrams drawn from it.
fn drawings(drawn: &[&Drawn]) -> String {
    let suggested = drawn.iter().filter(|drawn| drawn.ghost()).count();
    match drawn {
        [] => String::new(),
        [one] if suggested > 0 => format!("Suggested {}", one.diagram.kind.name().to_lowercase()),
        [one] => one.diagram.kind.name().to_owned(),
        _ if suggested > 0 => format!("{} diagrams, {suggested} suggested", drawn.len()),
        _ => format!("{} diagrams", drawn.len()),
    }
}

fn plain(text: impl Into<String>) -> Fact {
    Fact { text: text.into(), ..Fact::default() }
}

fn counted(count: usize, one: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {one}s") }
}

fn place(at: &Anchor) -> Place {
    Place { path: at.path.clone(), line: Some(at.line.into()), symbol: at.symbol.clone() }
}

/// A line of a file, short enough for a card.
fn spot(at: &Anchor) -> String {
    format!("{}:{}", file_name(&at.path), at.line)
}

impl Drawn {
    fn ghost(&self) -> bool {
        matches!(self.standing, Standing::Suggested(_))
    }

    /// What to know at a glance of where it comes from.
    fn mark(&self) -> &'static str {
        match self.standing {
            Standing::Suggested(_) => "Suggested",
            Standing::Kept(_) if self.diagram.by.is_empty() => "",
            Standing::Kept(_) => BY_AGENT,
        }
    }

    /// Whether a file it was drawn from is another now, or gone.
    pub fn stale(&self) -> bool {
        matches!(&self.standing, Standing::Kept(found) if found.iter().any(|found| matches!(found, Found::Differs | Found::Missing)))
    }

    /// What to say of a state that `path` has the line of.
    fn state_at(&self, path: &str) -> State {
        let found = match &self.standing {
            Standing::Kept(found) => self.diagram.sources.iter().zip(found).find(|(source, _)| source.path == path).map(|(_, found)| *found),
            Standing::Suggested(_) => return State::Plain,
        };
        match found {
            Some(Found::Same) => State::Plain,
            Some(Found::Differs) => State::Stale,
            Some(Found::Missing) => State::Missing,
            _ => State::NotChecked,
        }
    }

    /// The line about it on the card of a file it was drawn from.
    fn fact(&self) -> Fact {
        Fact {
            text: format!("{}: {}", self.diagram.kind.tag(), self.diagram.label),
            note: match self.state() {
                _ if self.ghost() => "suggested".to_owned(),
                state => state.label().unwrap_or_default().to_lowercase(),
            },
            opens: Some(below(&self.diagram.subject, &Stop::Diagram { id: self.id.clone() })),
            ..Fact::default()
        }
    }

    fn state(&self) -> State {
        match &self.standing {
            Standing::Suggested(_) => State::Plain,
            Standing::Kept(_) if self.stale() => State::Stale,
            Standing::Kept(found) if found.iter().all(|found| *found == Found::Same) => State::Plain,
            Standing::Kept(_) => State::NotChecked,
        }
    }

    /// Its card on the layer of its module. `files` has the card of a file.
    fn card(&self, files: &HashMap<String, String>) -> SheetCard {
        let Diagram { kind, label, nodes, edges, sources, why, .. } = &self.diagram;
        let (state, transition) = kind.words();
        let mut facts = Vec::new();
        if !why.is_empty() {
            facts.push(plain(why));
        }
        if let Standing::Suggested(Some(refusal)) = &self.standing {
            facts.push(plain(format!("Cannot be kept: {refusal}")));
        }
        let found = match &self.standing {
            Standing::Kept(found) => found.as_slice(),
            Standing::Suggested(_) => &[],
        };
        let noted = sources.iter().enumerate().map(|(at, source)| Fact {
            text: source.path.clone(),
            note: found.get(at).map(|found| found.words().to_owned()).unwrap_or_default(),
            opens: files.get(&source.path).cloned(),
            ..Fact::default()
        });
        facts.extend(noted);
        let first = |role: &str| nodes.iter().find(|node| node.role.as_deref() == Some(role));
        let from = kind.roles().first().and_then(|role| first(role)).or(nodes.first());
        SheetCard {
            meta: format!("{}, {}", counted(nodes.len(), state), counted(edges.len(), transition)),
            tag: kind.tag().to_owned(),
            about: why.clone(),
            state: self.state(),
            mark: self.mark().to_owned(),
            ghost: self.ghost(),
            has_inside: true,
            place: from.map(|node| place(&node.at)),
            facts,
            apart: DIAGRAMS.to_owned(),
            ..SheetCard::named(Stop::Diagram { id: self.id.clone() }, label.clone())
        }
    }

    fn node(&self, node: &Node, files: &HashMap<String, String>) -> SheetCard {
        let source = Fact {
            text: node.at.path.clone(),
            note: format!("line {}", node.at.line),
            opens: files.get(&node.at.path).cloned(),
            ..Fact::default()
        };
        SheetCard {
            meta: spot(&node.at),
            tag: match &node.role {
                Some(role) if self.diagram.kind == Kind::State && role != "choice" => format!("{role} state"),
                Some(role) => role.clone(),
                None => self.diagram.kind.words().0.to_owned(),
            },
            state: self.state_at(&node.at.path),
            about: node.at.symbol.as_ref().map(|symbol| format!("In {symbol}")).unwrap_or_default(),
            ghost: self.ghost(),
            has_text: true,
            place: Some(place(&node.at)),
            facts: vec![source],
            ..SheetCard::named(Stop::Node { id: node.id.clone() }, node.label.clone())
        }
    }

    /// The layer below its card.
    fn sheet(&self, files: &HashMap<String, String>) -> Sheet {
        let Diagram { kind, label, nodes, edges, .. } = &self.diagram;
        let (state, transition) = kind.words();
        let slots: HashMap<&str, usize> = nodes.iter().enumerate().map(|(slot, node)| (node.id.as_str(), slot)).collect();
        let ends = |edge: &Edge| Some((*slots.get(edge.from.as_str())?, *slots.get(edge.to.as_str())?));
        let mut joined: BTreeMap<(usize, usize), (usize, Vec<String>)> = BTreeMap::new();
        for edge in edges {
            let Some(ends) = ends(edge) else { continue };
            let (count, labels) = joined.entry(ends).or_default();
            *count += 1;
            if !edge.label.is_empty() {
                labels.push(edge.label.clone());
            }
        }
        let note = [kind.tag().to_owned(), counted(nodes.len(), state), counted(edges.len(), transition), self.mark().to_lowercase()];
        let note = note.into_iter().chain(self.why_stale()).filter(|part| !part.is_empty());
        // Every link is drawn, however many: without its transitions it shows
        // no states. `diagram::MAX_EDGES` is what keeps it readable.
        let mut sheet = Sheet {
            title: label.clone(),
            note: note.collect::<Vec<_>>().join(" \u{b7} "),
            cards: nodes.iter().map(|node| self.node(node, files)).collect(),
            arrows: edges
                .iter()
                .filter_map(|edge| ends(edge).map(|(from, to)| Arrow { from, to, label: edge.label.clone(), place: place(&edge.at) }))
                .collect(),
            arrow_words: match kind {
                Kind::Flow => "Arrows",
                Kind::State => "Transitions",
            },
            ..Sheet::default()
        };
        for ((from, to), (count, labels)) in joined {
            if from == to {
                let label = if labels.is_empty() { "to itself".to_owned() } else { labels.join(", ") };
                sheet.loops.push((from, format!("\u{21bb} {label}")));
                continue;
            }
            // The labels say how many there are, where there are any.
            let count = if labels.is_empty() { count } else { 1 };
            let line = if labels.is_empty() && count == 1 { Line::Plain } else { Line::Labelled };
            sheet.links.push(SheetLink { from, to, labels, count, dashed: self.ghost(), line });
        }
        sheet
    }

    /// The files that are not what it was drawn from, in words.
    fn why_stale(&self) -> Option<String> {
        let Standing::Kept(found) = &self.standing else { return None };
        let changed = self.diagram.sources.iter().zip(found).filter(|(_, found)| matches!(found, Found::Differs | Found::Missing));
        let changed: Vec<String> = changed.map(|(source, found)| format!("{} {}", source.path, found.words())).collect();
        match changed.as_slice() {
            [] => None,
            [one] => Some(format!("stale: {one}")),
            [first, others @ ..] => Some(format!("stale: {first}, and {} more", others.len())),
        }
    }
}

impl Layers {
    /// Adds the card of each diagram to the layer of its module, and its
    /// layer. The card of a file it was drawn from says so, and the layer of
    /// that file has a card that leads there. One of a module that `assembly`
    /// does not have is left out.
    pub fn add_diagrams(&mut self, diagrams: &[Drawn], assembly: &Assembly) {
        let known: HashSet<&str> = assembly.instances.iter().map(|instance| instance.id.as_str()).collect();
        let diagrams: Vec<&Drawn> = diagrams.iter().filter(|drawn| known.contains(drawn.diagram.subject.as_str())).collect();
        if diagrams.is_empty() {
            return;
        }
        let spelling = self.spelling;
        // Its file once, however many spellings of its path it uses.
        let keys = |drawn: &Drawn| -> BTreeSet<String> {
            diagram::files(&drawn.diagram.nodes, &drawn.diagram.edges).into_iter().map(|path| spelling.key(path)).collect()
        };
        let mut drawn_from: HashMap<String, Vec<&Drawn>> = HashMap::new();
        for drawn in &diagrams {
            for path in keys(drawn) {
                drawn_from.entry(path).or_default().push(drawn);
            }
        }
        let mut cards: HashMap<String, Vec<String>> = HashMap::new();
        let layers = self.cards.iter_mut().chain(self.sheets.iter_mut().map(|(layer, sheet)| (layer, &mut sheet.cards)));
        for (layer, card) in layers.flat_map(|(layer, cards)| cards.iter_mut().map(move |card| (layer, card))) {
            let Some(path) = card.file().map(|path| spelling.key(path)) else { continue };
            let Some(drawn) = drawn_from.get(&path) else { continue };
            card.facts.extend(drawn.iter().map(|drawn| drawn.fact()));
            card.drawings = drawings(drawn);
            // What was drawn from it stands beside its text.
            card.has_inside |= card.has_text;
            cards.entry(path).or_default().push(below(layer, &card.stop));
        }
        cards.values_mut().for_each(|cards| cards.sort());
        let mut of_module: BTreeMap<&str, Vec<SheetCard>> = BTreeMap::new();
        let mut of_file: HashMap<String, Vec<SheetCard>> = HashMap::new();
        for drawn in diagrams {
            let subject = drawn.diagram.subject.as_str();
            let card_of = |path: &str| {
                let cards = cards.get(&spelling.key(path))?;
                cards.iter().find(|card| owner(card) == subject).or(cards.first()).cloned()
            };
            let paths = diagram::files(&drawn.diagram.nodes, &drawn.diagram.edges);
            let files = paths.iter().filter_map(|path| Some(((*path).to_owned(), card_of(path)?))).collect();
            let card = drawn.card(&files);
            let layer = below(subject, &card.stop);
            for path in keys(drawn) {
                let there = SheetCard { has_inside: false, leads: Some(layer.clone()), ..card.clone() };
                of_file.entry(path).or_default().push(there);
            }
            self.sheets.insert(layer, drawn.sheet(&files));
            of_module.entry(subject).or_default().push(card);
        }
        for (module, diagrams) in of_module {
            self.cards.entry(module.to_owned()).or_default().splice(0..0, diagrams);
        }
        self.show_in_files(&cards, &of_file);
    }

    /// Puts the cards `drawn` from each file in the layer of that file, below
    /// each of its `cards`. They come last, so that every other card of that
    /// layer keeps its place in what joins them.
    fn show_in_files(&mut self, cards: &HashMap<String, Vec<String>>, drawn: &HashMap<String, Vec<SheetCard>>) {
        // The modules that shared a layer of a file share the new one.
        let mut made: HashMap<(Option<[*const Below; 2]>, &str), Arc<Below>> = HashMap::new();
        let mut now: Vec<(&String, Arc<Below>)> = Vec::new();
        for (path, card) in cards.iter().flat_map(|(path, cards)| cards.iter().map(move |card| (path, card))) {
            let (Some(drawn), Some(Stop::File { path: written })) = (drawn.get(path), last(card)) else { continue };
            let before = self.contents.get(card);
            // Nothing opens below a file that is gone, or that the index still
            // has to read.
            if before.is_none() && !self.has_text(card) {
                continue;
            }
            let shares = before.map(|contents| [&contents.shared, &contents.own].map(Arc::as_ptr));
            let own = made.entry((shares, path)).or_insert_with(|| {
                let mut sheet = match before.and_then(|contents| contents.sheet("")) {
                    Some((_, sheet)) => Sheet::clone(sheet),
                    None => Sheet { title: file_name(&written).to_owned(), note: folder(&written).to_owned(), ..Sheet::default() },
                };
                sheet.cards.extend(drawn.iter().cloned());
                let (mut sheets, called) = before.map(|contents| (contents.own.sheets.clone(), contents.own.called.clone())).unwrap_or_default();
                sheets.insert(String::new(), stamped(sheet));
                Arc::new(Below { sheets, called })
            });
            now.push((card, own.clone()));
        }
        for (card, own) in now {
            self.contents.entry(card.clone()).or_default().own = own;
        }
    }

    fn has_text(&self, card: &str) -> bool {
        let Some((layer, stop)) = super::parent(card).zip(last(card)) else { return false };
        let cards = self.cards.get(layer).or_else(|| Some(&self.sheets.get(layer)?.cards));
        cards.into_iter().flatten().any(|card| card.stop == stop && card.has_text)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Atlas, Code, Declaration, Digests, FileLink, OfCode, Spelling, Stage, files::layers, text::tests::block_of};
    use super::*;
    use crate::{
        diagram::tests::charging,
        view_file::{self, tests::assembly},
    };
    use anyhow::{Context as _, Result};
    use serde_json::json;
    use std::{collections::BTreeSet, sync::Arc};

    const MCU: &str = "root/CH569_MCU";
    const IO: &str = "root/Service_IO";

    /// Two states in two files with a way there and back, a second way there
    /// and one from the first to itself.
    fn charge(subject: &str) -> Result<Diagram> {
        let mut value = charging();
        value["subject"] = json!(subject);
        if let Some(edges) = value["edges"].as_array_mut() {
            edges.push(json!({"id": "heat", "from": "idle", "to": "fault", "label": "over heat", "at": {"path": "src/charge.c", "line": 8}}));
            edges.push(json!({"id": "retry", "from": "idle", "to": "idle", "label": "retry", "at": {"path": "src/charge.c", "line": 9}}));
        }
        Ok(serde_json::from_value(value)?)
    }

    fn drawn(subject: &str, standing: Standing) -> Result<Drawn> {
        Ok(Drawn { id: "charging".to_owned(), diagram: charge(subject)?, standing })
    }

    fn kept(subject: &str) -> Result<Drawn> {
        drawn(subject, Standing::Kept(vec![Found::Same, Found::Same]))
    }

    fn link(path: &str, modules: &[&str]) -> FileLink {
        FileLink {
            id: path.to_owned(),
            path: path.to_owned(),
            symbol: None,
            line: None,
            role: "implements".to_owned(),
            note: None,
            accepted: true,
            contact: None,
            sha256: None,
            modules: modules.iter().map(|module| (*module).to_owned()).collect(),
            stated: String::new(),
        }
    }

    fn atlas(links: &[FileLink], diagrams: &[Drawn], code: Option<Arc<Code>>) -> Result<Atlas> {
        let assembly = assembly()?;
        let found = vec![Found::Same; links.len()];
        let known = OfCode { code: code.as_deref(), stage: &Stage::Idle, indexes: &|_| true, name: &str::to_owned, spelling: Spelling { case_sensitive: false } };
        let mut layers = layers(links, &found, &assembly, known);
        layers.add_diagrams(diagrams, &assembly);
        Ok(Atlas::of(layers, code))
    }

    fn key(module: &str) -> String {
        below(module, &Stop::Diagram { id: "charging".to_owned() })
    }

    fn state(module: &str, id: &str) -> String {
        below(&key(module), &Stop::Node { id: id.to_owned() })
    }

    #[test]
    fn a_diagram_is_a_card_of_its_module_that_opens_onto_its_states() -> Result<()> {
        let atlas = atlas(&[], &[kept(MCU)?], None)?;
        let card = atlas.card(&key(MCU)).context("the card")?;
        assert_eq!((card.title.as_str(), card.meta.as_str(), card.tag.as_str()), ("Charging", "2 states, 4 transitions", "state diagram"));
        assert_eq!((card.state, card.ghost, card.has_inside, card.apart.as_str()), (State::Plain, false, true, "Diagrams"));
        assert_eq!(card.diagram(), Some(Kind::State));
        assert_eq!(atlas.card(&state(MCU, "idle")).context("a state")?.diagram(), None, "what is in one is none");
        assert_eq!(card.place, Some(Place { path: "src/charge.c".to_owned(), line: Some(3), symbol: None }), "where it starts");

        let sheet = atlas.sheet(&key(MCU)).context("the layer")?;
        let cards: Vec<_> = sheet.cards.iter().map(|card| (card.title.as_str(), card.tag.as_str(), card.meta.as_str(), card.has_text)).collect();
        assert_eq!(cards, [("Idle", "initial state", "charge.c:3", true), ("Fault", "state", "fault.c:1", true)]);
        let links: Vec<_> = sheet.links.iter().map(|link| (link.from, link.to, link.labels.clone(), link.dashed, link.line)).collect();
        let both = vec!["over current".to_owned(), "over heat".to_owned()];
        assert_eq!(links, [(0, 1, both, false, Line::Labelled), (1, 0, Vec::new(), false, Line::Plain)], "one line lists both ways there");
        assert_eq!(sheet.loops, [(0, "\u{21bb} retry".to_owned())]);
        let arrows: Vec<_> = sheet.arrows.iter().map(|arrow| (arrow.from, arrow.to, arrow.label.as_str(), arrow.place.path.as_str(), arrow.place.line)).collect();
        assert_eq!(arrows, [
            (0, 1, "over current", "src/charge.c", Some(7)),
            (1, 0, "", "src/fault.c", Some(2)),
            (0, 1, "over heat", "src/charge.c", Some(8)),
            (0, 0, "retry", "src/charge.c", Some(9)),
        ]);
        assert_eq!(sheet.note, "state diagram \u{b7} 2 states \u{b7} 4 transitions \u{b7} drawn by the agent");

        assert!(atlas.holds(&state(MCU, "fault")), "its text can be opened");
        assert_eq!(atlas.called(MCU, "fault in diagram charging"), Some(state(MCU, "fault")), "as a chat calls it");
        assert_eq!(atlas.drawn_from(&state(MCU, "fault")).as_deref(), Some("src/fault.c line 1"));
        assert_eq!(atlas.drawn_from(&key(MCU)).as_deref(), Some("src/charge.c, src/fault.c"));
        let found = |query: &str| atlas.declared(query).into_iter().flat_map(|(_, declared)| declared.cards()).collect::<Vec<_>>();
        assert_eq!((found("charging"), found("idle")), (vec![key(MCU)], vec![state(MCU, "idle")]), "Find knows both");

        let flow = json!({"id": "boot", "kind": "flow", "label": "Boot", "subject": MCU, "sources": [],
            "nodes": [{"id": "a", "label": "Start", "role": "start", "at": {"path": "a.c", "line": 1}}]});
        let one = Drawn { id: "boot".to_owned(), diagram: serde_json::from_value(flow)?, standing: Standing::Kept(Vec::new()) };
        let layers = super::super::Atlas::of({ let mut layers = Layers::default(); layers.add_diagrams(&[one], &assembly()?); layers }, None);
        assert_eq!(layers.cards(MCU).iter().map(|card| (card.meta.as_str(), card.tag.as_str())).collect::<Vec<_>>(), [("1 step, 0 arrows", "flow diagram")]);
        Ok(())
    }

    #[test]
    fn every_diagram_is_listed_once_with_the_suggested_ones_first() -> Result<()> {
        let named = |id: &str, label: &str, module: &str, standing: Standing| -> Result<Drawn> {
            let mut one = drawn(module, standing)?;
            one.id = id.to_owned();
            one.diagram.label = label.to_owned();
            Ok(one)
        };
        let same = || Standing::Kept(vec![Found::Same, Found::Same]);
        let all = [
            named("d-1", "zebra", MCU, same())?,
            named("d-2", "Apple", IO, Standing::Kept(vec![Found::Differs, Found::Same]))?,
            named("d-3", "Middle", MCU, Standing::Suggested(None))?,
            named("d-4", "elsewhere", "root/nowhere", same())?,
        ];
        // The layers of both files have a card of each of them as well.
        let atlas = atlas(&[link("src/charge.c", &[MCU, IO]), link("src/fault.c", &[MCU])], &all, None)?;
        let card = |module: &str, id: &str| below(module, &Stop::Diagram { id: id.to_owned() });
        assert_eq!(atlas.diagrams(), [card(MCU, "d-3"), card(IO, "d-2"), card(MCU, "d-1")]);
        assert_eq!(atlas.stale(), [card(IO, "d-2")]);
        Ok(())
    }

    #[test]
    fn find_knows_a_diagram_by_what_an_engineer_calls_its_kind() -> Result<()> {
        let mut flow = kept(IO)?;
        flow.id = "boot".to_owned();
        flow.diagram.label = "Boot".to_owned();
        flow.diagram.kind = Kind::Flow;
        let atlas = atlas(&[link("src/charge.c", &[MCU, IO])], &[kept(MCU)?, flow], None)?;
        let found = |query: &str| {
            let hits = atlas.declared(query);
            hits.iter().flat_map(|(rank, declared)| declared.cards().map(|card| (*rank, card))).collect::<Vec<_>>()
        };
        let boot = below(IO, &Stop::Diagram { id: "boot".to_owned() });
        for query in ["state machine", "state diagram"] {
            assert_eq!(found(query), [(0, key(MCU))], "{query} is the diagram, once, and none of its states");
        }
        assert_eq!(found("flow"), [(1, boot.clone())]);
        assert_eq!(found("diagram"), [(2, boot), (2, key(MCU))], "both kinds");
        Ok(())
    }

    #[test]
    fn a_diagram_was_also_drawn_from_the_file_only_a_transition_names() -> Result<()> {
        let mut one = kept(MCU)?;
        if let Some(edge) = one.diagram.edges.first_mut() {
            edge.at.path = "src/isr.c".to_owned();
        }
        let atlas = atlas(&[], &[one], None)?;
        assert_eq!(atlas.drawn_from(&key(MCU)).as_deref(), Some("src/charge.c, src/fault.c, src/isr.c"));
        Ok(())
    }

    #[test]
    fn a_module_keeps_its_file_cards_and_each_leads_to_what_was_drawn_from_it() -> Result<()> {
        let links = [link("SRC/charge.c", &[MCU, IO]), link("src/fault.c", &[IO])];
        let atlas = atlas(&links, &[kept(MCU)?, kept("root/nowhere")?], None)?;
        let titles = |module: &str| atlas.cards(module).iter().map(|card| card.title.clone()).collect::<Vec<_>>();
        assert_eq!(titles(MCU), ["Charging", "charge.c"], "what was drawn stands before the files");
        assert!(titles("root").iter().all(|title| title != "Charging"), "one of a module that is gone is not shown elsewhere");
        let cards = atlas.file("src/charge.c");
        assert_eq!(cards.len(), 2);
        for card in cards {
            let card = atlas.card(card).context("a file")?;
            let fact = card.facts.iter().find(|fact| fact.opens.is_some()).context("the way there")?;
            assert_eq!((fact.text.as_str(), fact.opens.as_ref()), ("state diagram: Charging", Some(&key(MCU))));
        }
        let card = atlas.card(&key(MCU)).context("the diagram")?;
        let opens: Vec<_> = card.facts.iter().filter(|fact| fact.opens.is_some()).map(|fact| (fact.text.as_str(), fact.opens.clone())).collect();
        let own = below(MCU, &Stop::File { path: "SRC/charge.c".to_owned() });
        assert_eq!(opens.first(), Some(&("src/charge.c", Some(own))), "the card in its own module first");
        let other = opens.get(1).and_then(|(_, opens)| opens.as_deref()).context("the other file")?;
        assert!(atlas.card(other).is_some_and(|card| card.file() == Some("src/fault.c")), "or the one of another module");
        Ok(())
    }

    fn flow(id: &str, path: &str, standing: Standing) -> Result<Drawn> {
        let flow = json!({"id": id, "kind": "flow", "label": "Boot", "subject": MCU, "sources": [],
            "nodes": [{"id": "a", "label": "Start", "role": "start", "at": {"path": path, "line": 1}}]});
        Ok(Drawn { id: id.to_owned(), diagram: serde_json::from_value(flow)?, standing })
    }

    /// The titles of the diagrams in the layer of each card of `path`, with
    /// where they lead.
    fn in_files(atlas: &Atlas, path: &str) -> Result<Vec<Vec<(String, String)>>> {
        let layers = atlas.file(path).iter().map(|file| {
            let sheet = atlas.sheet(file).with_context(|| format!("the layer of {}", super::super::shown(file)))?;
            let diagrams = sheet.cards.iter().filter(|card| matches!(card.stop, Stop::Diagram { .. }));
            Ok(diagrams.map(|card| (card.title.clone(), card.leads.clone().unwrap_or_default())).collect())
        });
        layers.collect()
    }

    fn functions(path: &str, count: u32) -> Vec<Declaration> {
        let function = |at: u32| super::super::code::tests::declared(super::super::code::Kind::Function, path, &format!("step_{at:03}"), (at * 10 + 1, at * 10 + 9));
        (0..count).map(function).collect()
    }

    fn code(declared: Vec<Declaration>) -> Arc<Code> {
        let calls = if declared.len() > 1 { vec![super::super::code::tests::call(0, 1)] } else { Vec::new() };
        Arc::new(Code::new(declared, calls, HashMap::new(), Spelling { case_sensitive: false }))
    }

    #[test]
    fn the_layer_of_a_file_leads_to_what_was_drawn_from_it_in_every_module() -> Result<()> {
        // Both modules link the file, and the diagram is on one of them.
        let links = [link("SRC/charge.c", &[MCU, IO]), link("src/fault.c", &[IO])];
        let mut declared = functions("SRC/charge.c", 2);
        declared.extend(functions("src/fault.c", 2));
        let atlas = atlas(&links, &[kept(MCU)?], Some(code(declared)))?;
        let there = vec![("Charging".to_owned(), key(MCU))];
        assert_eq!(in_files(&atlas, "src/charge.c")?, [there.clone(), there.clone()], "from the module that has it and from the other");
        assert_eq!(in_files(&atlas, "src/fault.c")?, [there], "and in the second file it was drawn from");

        for file in atlas.file("src/charge.c") {
            let shown = below(file, &Stop::Diagram { id: "charging".to_owned() });
            let card = atlas.card(&shown).context("its card there")?;
            assert_eq!((card.home(&shown), card.has_inside, card.place.is_some()), (key(MCU).as_str(), false, true), "one chat and one mark for both");
            assert!(!atlas.holds(&shown), "it has the one layer below its module");
        }
        let found: Vec<String> = atlas.declared("charging").into_iter().flat_map(|(_, declared)| declared.cards()).collect();
        assert_eq!((found, atlas.called(MCU, "diagram charging")), (vec![key(MCU)], Some(key(MCU))), "Find and a chat know it once");
        Ok(())
    }

    #[test]
    fn a_diagram_that_spells_a_file_in_two_ways_is_drawn_from_it_once() -> Result<()> {
        let mut twice = kept(MCU)?;
        if let Some(node) = twice.diagram.nodes.last_mut() {
            node.at.path = "SRC/Charge.c".to_owned();
        }
        let spelled = diagram::files(&twice.diagram.nodes, &twice.diagram.edges);
        assert!(spelled.contains("src/charge.c") && spelled.contains("SRC/Charge.c"));
        let atlas = atlas(&[link("src/charge.c", &[MCU, IO])], &[twice], Some(code(functions("src/charge.c", 2))))?;
        let one = vec![("Charging".to_owned(), key(MCU))];
        assert_eq!(in_files(&atlas, "src/charge.c")?, [one.clone(), one], "one card in the layer of the file, for both modules");
        for card in atlas.file("src/charge.c") {
            assert_eq!(atlas.card(card).context("the card")?.drawings, "State machine");
        }
        Ok(())
    }

    #[test]
    fn a_file_with_many_functions_keeps_their_places_beside_its_diagrams() -> Result<()> {
        let links = [link("src/charge.c", &[MCU, IO])];
        let code = code(functions("src/charge.c", 200));
        let (without, with) = (atlas(&links, &[], Some(code.clone()))?, atlas(&links, &[kept(MCU)?, flow("boot", "src/charge.c", Standing::Suggested(None))?], Some(code))?);
        for file in with.file("src/charge.c") {
            let (before, after) = (without.sheet(file).context("before")?, with.sheet(file).context("after")?);
            let functions = after.cards.get(..before.cards.len()).context("the functions")?;
            assert_eq!((functions, &after.links, &after.left_out), (before.cards.as_slice(), &before.links, &before.left_out));
            let drawn: Vec<_> = after.cards.iter().skip(functions.len()).map(|card| (card.title.as_str(), card.ghost, card.apart.as_str())).collect();
            assert_eq!(drawn, [("Charging", false, "Diagrams"), ("Boot", true, "Diagrams")], "all of them in the first layer of the file");
            let part = after.cards.iter().find(|card| matches!(card.stop, Stop::Part { .. })).context("a part")?;
            let part = with.sheet(&below(file, &part.stop)).context("its layer")?;
            assert!(part.cards.iter().all(|card| !matches!(card.stop, Stop::Diagram { .. })));
        }
        Ok(())
    }

    #[test]
    fn the_card_of_a_file_says_what_was_drawn_from_it() -> Result<()> {
        let of = |diagrams: &[Drawn]| -> Result<String> {
            let atlas = atlas(&[link("src/charge.c", &[MCU])], diagrams, None)?;
            let file = atlas.file("src/charge.c").first().context("the file")?;
            Ok(atlas.card(file).context("its card")?.drawings.clone())
        };
        let (kept_flow, suggested_flow) = (flow("boot", "src/charge.c", Standing::Kept(Vec::new()))?, flow("boot", "src/charge.c", Standing::Suggested(None))?);
        assert_eq!(of(&[])?, "");
        assert_eq!(of(&[kept(MCU)?])?, "State machine");
        assert_eq!(of(&[drawn(MCU, Standing::Suggested(None))?])?, "Suggested state machine");
        assert_eq!(of(std::slice::from_ref(&kept_flow))?, "Flow diagram");
        assert_eq!(of(&[kept(MCU)?, kept_flow])?, "2 diagrams");
        assert_eq!(of(&[kept(MCU)?, suggested_flow])?, "2 diagrams, 1 suggested");
        assert_eq!(of(&[flow("boot", "src/other.c", Standing::Kept(Vec::new()))?])?, "", "one of another file");
        Ok(())
    }

    #[test]
    fn what_was_drawn_from_a_file_without_declarations_stands_beside_its_text() -> Result<()> {
        let links = [link("src/charge.c", &[MCU]), link("src/fault.c", &[MCU])];
        // The index has nothing of either file.
        let atlas = atlas(&links, &[flow("boot", "src/charge.c", Standing::Kept(Vec::new()))?], Some(code(Vec::new())))?;
        let [file] = atlas.file("src/charge.c") else { anyhow::bail!("one card") };
        let boot = below(MCU, &Stop::Diagram { id: "boot".to_owned() });
        assert_eq!(in_files(&atlas, "src/charge.c")?, [[("Boot".to_owned(), boot.clone())]]);
        assert!(atlas.card(file).is_some_and(|card| card.has_inside && card.has_text));

        let text = atlas.extract(file).context("the text")?.find(b"int state;\n").map_err(anyhow::Error::msg)?;
        let (_, sheet) = atlas.read(file, Ok((text, Vec::new()))).context("the layer with its text")?;
        assert_eq!((sheet.bands.as_slice(), sheet.cards.len()), (["Named by its links".to_owned(), "Diagrams".to_owned()].as_slice(), 1));
        assert!(sheet.cards.iter().all(|card| card.band == Some(1) && card.apart.is_empty() && card.leads.as_ref() == Some(&boot)));
        let beside: Vec<_> = sheet.body.iter().flat_map(|text| &text.beside).map(|beside| (beside.card, beside.right)).collect();
        assert_eq!(beside, [(0, true)]);
        let [other] = atlas.file("src/fault.c") else { anyhow::bail!("one card") };
        assert!(atlas.sheet(other).is_none() && atlas.card(other).is_some_and(|card| card.has_text && !card.has_inside), "as before");
        Ok(())
    }

    #[test]
    fn a_diagram_whose_file_changed_or_is_gone_is_stale_and_an_unknown_one_is_neither() -> Result<()> {
        let of = |found: [Found; 2]| -> Result<(State, Vec<String>, State, String)> {
            let atlas = atlas(&[], &[drawn(MCU, Standing::Kept(found.to_vec()))?], None)?;
            let state_of = |key: &str| atlas.card(key).map(|card| card.state).context("a card");
            let note = atlas.sheet(&key(MCU)).context("the layer")?.note.clone();
            Ok((state_of(&key(MCU))?, atlas.stale().to_vec(), state_of(&state(MCU, "fault"))?, note))
        };
        let same = "state diagram \u{b7} 2 states \u{b7} 4 transitions \u{b7} drawn by the agent".to_owned();
        assert_eq!(of([Found::Same, Found::Same])?, (State::Plain, Vec::new(), State::Plain, same.clone()));
        let stale = vec![key(MCU)];
        assert_eq!(of([Found::Same, Found::Differs])?, (State::Stale, stale.clone(), State::Stale, format!("{same} \u{b7} stale: src/fault.c changed since")));
        assert_eq!(of([Found::Same, Found::Missing])?, (State::Stale, stale.clone(), State::Missing, format!("{same} \u{b7} stale: src/fault.c missing")));
        assert_eq!(of([Found::Differs, Found::Missing])?.3, format!("{same} \u{b7} stale: src/charge.c changed since, and 1 more"));
        assert_eq!(of([Found::Differs, Found::Unread])?.2, State::NotChecked, "a state says it of its own file");
        for unknown in [Found::Unread, Found::TooLarge] {
            assert_eq!(of([Found::Same, unknown])?, (State::NotChecked, Vec::new(), State::NotChecked, same.clone()), "never as fresh, never as stale");
        }
        Ok(())
    }

    #[test]
    fn a_kept_diagram_says_that_an_agent_drew_it_also_when_the_design_is_opened_again() -> Result<()> {
        let view = json!({"schema": view_file::SCHEMA, "diagrams": [charge(MCU)?]});
        let view = view_file::parse(&serde_json::to_vec(&view)?).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let again = view_file::parse(&view_file::to_bytes(&view)?).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let assembly = assembly()?;
        let shown = |diagram: &Diagram| -> Result<(String, String)> {
            let atlas = atlas(&[], &[Drawn { id: diagram.id.clone(), diagram: diagram.clone(), standing: Standing::Kept(vec![Found::Same; 2]) }], None)?;
            let card = atlas.card(&key(MCU)).context("the card")?;
            Ok((card.mark.clone(), atlas.sheet(&key(MCU)).context("the layer")?.note.clone()))
        };
        let kept = view_file::drawn_diagram(&again, &assembly, "charging").context("it is there again")?;
        let (mark, note) = shown(kept)?;
        assert_eq!(mark, "Drawn by the agent");
        assert!(note.ends_with("drawn by the agent"), "{note}");
        let (mark, note) = shown(&Diagram { by: String::new(), ..kept.clone() })?;
        assert!(mark.is_empty() && note.ends_with("4 transitions"), "nothing says so of one written by hand: {note}");
        Ok(())
    }

    #[test]
    fn a_suggested_diagram_is_dashed_and_says_why_it_cannot_be_kept() -> Result<()> {
        let refusal = "src/charge.c is not linked to root/CH569_MCU";
        let atlas = atlas(&[link("src/charge.c", &[IO])], &[drawn(MCU, Standing::Suggested(Some(refusal.to_owned())))?], None)?;
        let card = atlas.card(&key(MCU)).context("the card")?;
        assert_eq!((card.ghost, card.mark.as_str(), card.state), (true, "Suggested", State::Plain));
        assert!(card.facts.iter().any(|fact| fact.text == format!("Cannot be kept: {refusal}")));
        let sheet = atlas.sheet(&key(MCU)).context("the layer")?;
        assert!(sheet.cards.iter().all(|card| card.ghost) && sheet.links.iter().all(|link| link.dashed));
        assert!(atlas.stale().is_empty());
        let file = atlas.file("src/charge.c").first().and_then(|card| atlas.card(card)).context("the file")?;
        assert!(file.facts.iter().any(|fact| fact.note == "suggested" && fact.opens == Some(key(MCU))));
        Ok(())
    }

    #[test]
    fn a_state_opens_onto_the_lines_around_it() -> Result<()> {
        let mut lines: Vec<String> = (1..=100).map(|line| format!("    line {line};")).collect();
        if let Some(first) = lines.get_mut(49) {
            *first = "void run(void) {".to_owned();
        }
        let file = lines.join("\n");
        let mut diagram = charge(MCU)?;
        for (node, line) in diagram.nodes.iter_mut().zip([10, 60]) {
            node.at = Anchor { path: "src/charge.c".to_owned(), line, symbol: None };
        }
        let drawn = |found: Found| Drawn { id: "charging".to_owned(), diagram: diagram.clone(), standing: Standing::Kept(vec![found]) };
        let run = Declaration {
            id: "run".to_owned(),
            name: "run".to_owned(),
            kind: super::super::Kind::Function,
            path: "src/charge.c".to_owned(),
            first_line: 50,
            last_line: 70,
            signature: String::new(),
            block: block_of(&file, (50, 70)),
            unresolved: 0,
            indirect: 0,
        };
        let code = Arc::new(Code::new(vec![run], Vec::new(), HashMap::new(), Spelling { case_sensitive: false }));
        let shown = |code: Option<Arc<Code>>, id: &str, file: &str| -> Result<(u32, u32, Option<u32>, String)> {
            let atlas = atlas(&[link("src/charge.c", &[MCU])], &[drawn(Found::Same)], code)?;
            let key = state(MCU, id);
            let extract = atlas.extract(&key).context("something to read")?;
            assert_eq!(extract.path, "src/charge.c");
            let read = extract.find(file.as_bytes()).map(|excerpt| (excerpt, Vec::new()));
            let (_, sheet) = atlas.read(&key, read).context("a layer")?;
            let text = sheet.body.as_ref().context("a text")?;
            Ok((text.first_line, text.last_line(), text.marked, if text.rows.is_empty() { text.instead.clone() } else { sheet.note.clone() }))
        };
        let near = |line: u32| format!("line {line} \u{b7} src/charge.c");
        assert_eq!(shown(None, "idle", &file)?, (1, 30, Some(10), near(10)), "20 lines each way");
        assert_eq!(shown(None, "fault", &file)?, (40, 80, Some(60), near(60)));
        assert_eq!(shown(Some(code.clone()), "fault", &file)?, (50, 70, Some(60), near(60)), "no further than the function it is in");
        assert_eq!(shown(Some(code.clone()), "idle", &file)?, (1, 30, Some(10), near(10)), "which this one is not in");
        let other = file.replace("line 65;", "line 65; more");
        assert_eq!(shown(Some(code), "fault", &other)?, (40, 80, Some(60), near(60)), "the index read another file");
        let short: String = file.lines().take(59).collect::<Vec<_>>().join("\n");
        assert_eq!(shown(None, "fault", &short)?.3, "This was line 60, and the file has 59 lines now");

        let atlas = atlas(&[], &[drawn(Found::Differs)], None)?;
        let read = atlas.extract(&state(MCU, "idle")).context("something to read")?.find(file.as_bytes()).map(|excerpt| (excerpt, Vec::new()));
        let (_, sheet) = atlas.read(&state(MCU, "idle"), read).context("a layer")?;
        assert_eq!(sheet.left_out, ["The file changed since the diagram was drawn from it"]);
        Ok(())
    }

    #[test]
    fn the_sources_of_a_diagram_are_compared_with_the_files_as_they_are() -> Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::create_dir(folder.path().join("src"))?;
        let write = |path: &str, text: &str| std::fs::write(folder.path().join(path), text);
        write("src/charge.c", "one\ntwo\n")?;
        write("src/fault.c", "enter\n")?;
        let mut digests = Digests::default();
        let paths = BTreeSet::from(["src/charge.c", "src/fault.c", "src/none.c", "../fault.c"]);
        let first = digests.check(folder.path(), &[], &[], &paths);
        let lines = |path: &str| first.files.get(path).map(|read| read.as_ref().map(|read| read.lines).map_err(String::clone));
        assert_eq!((lines("src/charge.c"), lines("src/fault.c")), (Some(Ok(2)), Some(Ok(1))));
        assert_eq!(lines("src/none.c"), Some(Err("src/none.c is not a file in the project folder".to_owned())));
        assert_eq!(lines("../fault.c"), Some(Err("../fault.c cannot be read as a file of the project folder".to_owned())));

        let mut diagram = charge(MCU)?;
        for source in &mut diagram.sources {
            source.sha256 = first.files.get(&source.path).and_then(|read| read.as_ref().ok()).context("a file")?.sha256.clone();
        }
        let mut found = || digests.check(folder.path(), &[], &[&diagram], &BTreeSet::new()).diagrams;
        assert_eq!(found(), [[Found::Same, Found::Same]], "in a folder that is no repository");
        write("src/charge.c", "one\ntwo\nthree\n")?;
        assert_eq!(found(), [[Found::Differs, Found::Same]]);
        write("src/charge.c", "one\ntwo\n")?;
        std::fs::remove_file(folder.path().join("src/fault.c"))?;
        assert_eq!(found(), [[Found::Same, Found::Missing]], "as it was again, and gone");
        std::fs::create_dir(folder.path().join("src/fault.c"))?;
        assert_eq!(found(), [[Found::Same, Found::Unread]]);
        assert_eq!(digests.check(&folder.path().join("none"), &[], &[&diagram], &BTreeSet::new()).diagrams, [[Found::Unread, Found::Unread]]);
        Ok(())
    }

    #[test]
    fn the_largest_diagram_draws_every_arrow() -> Result<()> {
        let at = Anchor { path: "src/charge.c".to_owned(), line: 1, symbol: None };
        let nodes = (0..diagram::MAX_NODES).map(|number| Node { id: format!("s{number}"), label: format!("S{number}"), role: None, at: at.clone() });
        let edge = |number: usize| Edge {
            id: format!("t{number}"),
            from: format!("s{}", number % 64),
            to: format!("s{}", (number * 7 + 1) % 64),
            label: if number % 2 == 0 { format!("event {number}") } else { String::new() },
            at: at.clone(),
        };
        let diagram = Diagram { nodes: nodes.collect(), edges: (0..diagram::MAX_EDGES).map(edge).collect(), ..charge(MCU)? };
        let atlas = atlas(&[], &[Drawn { id: "charging".to_owned(), diagram, standing: Standing::Kept(vec![Found::Same]) }], None)?;
        let sheet = atlas.sheet(&key(MCU)).context("the layer")?;
        assert_eq!((sheet.cards.len(), sheet.arrows.len()), (64, 128));
        assert!(sheet.links.len() > 40 && sheet.links.iter().all(|link| link.line > Line::Selected), "none waits for a state to be selected");
        assert!(sheet.left_out.is_empty(), "{:?}", sheet.left_out);
        Ok(())
    }
}
