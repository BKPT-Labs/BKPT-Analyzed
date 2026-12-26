// SPDX-License-Identifier: GPL-3.0-or-later
//! The capability catalog of a chip, as the layers below its card show it.
//! Groups, relations and their words are the catalog's own: no chip and no
//! kind of hardware is named here.

use super::{
    Below, Beside, Contents, Fact, Line, RecordKind, Sheet, SheetCard, SheetLink, Stop, below,
    files::{Layers, ends, line, share},
    text::{Text, columns, wrapped},
};
use crate::model::Assembly;
use std::{
    cmp::{Ordering, Reverse},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};
use util::paths::natural_sort;

/// A band with more records than this shows their groups instead.
const MOST_IN_A_BAND: usize = 24;
/// More records of one group than this stand in parts.
const MOST_IN_A_GRID: usize = 512;
/// How many cards stand on each side of a record.
const MOST_BESIDE: usize = 8;
/// How many of the relations to records that are not there are named.
const MOST_DANGLING: usize = 8;
/// How many other records the detail pane lists for one.
const MOST_LISTED: usize = 24;
/// How wide the text of a record is, in letters.
const WIDTH: usize = 88;
/// The names of attributes stand in a column up to this wide.
const MOST_NAME: usize = 32;
/// How many attributes and records the few words about a card name.
const IN_WORDS: usize = 3;
const NOT_BOUND: &str = "Chips not bound to a module";
/// What the picture calls relations the catalog did not evaluate.
const CANDIDATE: &str = "candidate, not evaluated";
/// Stands for the module while the layers are made that all modules share.
const ANY_MODULE: &str = "any";

/// Everything a catalog says of one target.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    /// What the tools call the catalog, and the target in it.
    pub route: String,
    pub target: String,
    pub part: String,
    pub records: Vec<Record>,
    pub links: Vec<RecordLink>,
    /// Relations to records the catalog does not have.
    pub dangling: Vec<String>,
    /// What to know of the catalog as a whole.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub kind: RecordKind,
    pub id: String,
    /// Its id without what every record of its kind begins with.
    pub label: String,
    /// The catalog's own word for what it is.
    pub group: String,
    pub summary: String,
    pub attributes: BTreeMap<String, String>,
    pub conditions: BTreeMap<String, String>,
    pub evidence: Vec<String>,
}

/// A relation from one record to another, by position.
#[derive(Clone, Debug, Default)]
pub struct RecordLink {
    pub from: usize,
    pub to: usize,
    /// The catalog's own word for it.
    pub label: String,
    /// The kind of the record fits, and nothing else was looked at.
    pub candidate: bool,
    /// What else there is to know: its id, conditions and evidence.
    pub facts: Vec<(String, String)>,
}

impl RecordKind {
    /// What the catalog calls one of these, and several of them.
    pub(super) fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Capability => ("capability", "capabilities"),
            Self::Implementation => ("implementation", "implementations"),
            Self::Resource => ("resource", "resources"),
        }
    }

    /// The band its records stand in: what firmware can ask for, what
    /// delivers that, and what it runs on.
    fn band(self) -> &'static str {
        match self {
            Self::Capability => "Capabilities",
            Self::Implementation => "Implementations",
            Self::Resource => "Hardware",
        }
    }

    fn counted(self, count: usize) -> String {
        let (one, many) = self.words();
        format!("{count} {}", if count == 1 { one } else { many })
    }
}

fn counted(count: usize, one: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {one}s") }
}

/// Ids come from another tool, and a key holds none with a control character.
fn plain(name: &str) -> String {
    name.chars().map(|character| if character.is_control() { char::REPLACEMENT_CHARACTER } else { character }).collect()
}

/// The first few of `names`, and how many more there are.
fn some_of(names: impl ExactSizeIterator<Item = String>) -> String {
    let more = names.len().saturating_sub(IN_WORDS);
    let first = names.take(IN_WORDS).collect::<Vec<_>>().join(", ");
    if more > 0 { format!("{first} and {more} more") } else { first }
}

/// What the card of each record opens. Ids that a key would hold as one are
/// told apart by a number.
fn stops(records: &[Record]) -> Vec<Stop> {
    let stop = |record: &Record, id: String| Stop::Record { kind: record.kind, id };
    let whole = records.iter().filter(|record| plain(&record.id) == record.id);
    let mut taken: HashSet<Stop> = whole.map(|record| stop(record, record.id.clone())).collect();
    let mut numbers: HashMap<Stop, usize> = HashMap::new();
    let own = |record: &Record| {
        let id = plain(&record.id);
        let first = stop(record, id.clone());
        if id == record.id || taken.insert(first.clone()) {
            return first;
        }
        let number = numbers.entry(first).or_insert(1);
        loop {
            *number += 1;
            let next = stop(record, format!("{id} ({number})"));
            if taken.insert(next.clone()) {
                return next;
            }
        }
    };
    records.iter().map(own).collect()
}

impl Record {
    fn group(&self) -> String {
        if self.group.trim().is_empty() { "no group".to_owned() } else { plain(&self.group) }
    }

    /// Its group, where that says more than what kind of record it is.
    fn tag(&self) -> String {
        if self.group == self.kind.words().0 { String::new() } else { self.group() }
    }

    fn about(&self) -> String {
        let named = self.attributes.iter().take(IN_WORDS).map(|(name, value)| format!("{name}: {value}"));
        let said = Some(self.summary.trim().to_owned()).filter(|summary| !summary.is_empty());
        said.into_iter().chain(named).collect::<Vec<_>>().join(" \u{b7} ")
    }

    fn card(&self, stop: Stop) -> SheetCard {
        SheetCard { tag: self.tag(), about: self.about(), ..SheetCard::named(stop, plain(&self.label)) }
    }

    /// Everything the catalog says of it, one line each.
    fn said(&self) -> Vec<String> {
        let mut lines = wrapped(&self.summary, WIDTH);
        let column = |pairs: &BTreeMap<String, String>| pairs.keys().map(|name| columns(name)).filter(|wide| *wide <= MOST_NAME).max();
        for (heading, pairs) in [("Attributes", &self.attributes), ("Conditions", &self.conditions)] {
            if pairs.is_empty() {
                continue;
            }
            lines.extend([String::new(), heading.to_owned()]);
            let column = column(pairs).unwrap_or(0) + 2;
            for (name, value) in pairs {
                let room = WIDTH.saturating_sub(column + 2);
                let mut values = wrapped(value, room).into_iter();
                let first = values.next().unwrap_or_default();
                let wide = columns(name);
                if wide + 2 <= column {
                    lines.push(format!("  {name}{}{first}", " ".repeat(column - wide)));
                } else {
                    lines.extend([format!("  {name}"), format!("  {}{first}", " ".repeat(column))]);
                }
                lines.extend(values.map(|value| format!("  {}{value}", " ".repeat(column))));
            }
        }
        if !self.evidence.is_empty() {
            lines.extend([String::new(), "Evidence".to_owned()]);
            lines.extend(self.evidence.iter().flat_map(|evidence| wrapped(evidence, WIDTH - 2)).map(|line| format!("  {line}")));
        }
        let blank = lines.iter().take_while(|line| line.is_empty()).count();
        lines.drain(..blank);
        lines
    }
}

impl RecordLink {
    /// What it is between two records.
    fn words(&self) -> String {
        if self.candidate { format!("{}, not evaluated", self.label) } else { self.label.clone() }
    }
}

/// A record beside another, with everything that joins the two.
struct Near<'a> {
    at: usize,
    links: Vec<&'a RecordLink>,
    /// The relations go both ways.
    twice: bool,
}

/// The layers of one catalog, the same for every module that has the chip.
#[derive(Debug)]
pub struct Shaped {
    /// How many records of each kind there are, in words.
    counts: String,
    records: usize,
    facts: Vec<Fact>,
    below: Arc<Below>,
}

impl Shaped {
    /// Makes the layers of `catalog`, with the relations it did not evaluate
    /// when `candidates` are wanted.
    pub fn new(catalog: &Catalog, candidates: bool) -> Self {
        let base = below(ANY_MODULE, &Stop::Chip { route: plain(&catalog.route), target: plain(&catalog.target) });
        let mut maker = Maker {
            catalog,
            stops: stops(&catalog.records),
            touching: vec![Vec::new(); catalog.records.len()],
            hidden: vec![0; catalog.records.len()],
            homes: vec![None; catalog.records.len()],
            sheets: HashMap::new(),
            base,
        };
        let there = catalog.links.iter().filter(|link| link.from.max(link.to) < catalog.records.len());
        for link in there {
            for end in BTreeSet::from([link.from, link.to]) {
                if link.candidate && !candidates {
                    if let Some(hidden) = maker.hidden.get_mut(end) {
                        *hidden += 1;
                    }
                } else if let Some(touching) = maker.touching.get_mut(end) {
                    touching.push(link);
                }
            }
        }
        let counts = maker.chip(candidates);
        maker.find_homes();
        maker.say_facts();
        for at in 0..catalog.records.len() {
            maker.of_record(at);
        }
        let mut facts = vec![
            Fact { text: "Catalog".to_owned(), note: catalog.route.clone(), ..Fact::default() },
            Fact { text: "Target".to_owned(), note: catalog.target.clone(), ..Fact::default() },
        ];
        facts.extend(catalog.notes.iter().map(line));
        facts.extend(dangling(&catalog.dangling).into_iter().map(line));
        let Maker { sheets, base, .. } = maker;
        Self { counts, records: catalog.records.len(), facts, below: Arc::new(Below::new(&base, sheets)) }
    }
}

/// The relations that lead nowhere, as a layer and the detail pane say it.
fn dangling(relations: &[String]) -> Option<String> {
    let more = relations.len().saturating_sub(MOST_DANGLING);
    let named = relations.iter().take(MOST_DANGLING).cloned().collect::<Vec<_>>().join(", ");
    let named = if more > 0 { format!("{named} and {more} more") } else { named };
    let lead = if relations.len() == 1 { "leads" } else { "lead" };
    (!relations.is_empty()).then(|| format!("{} {lead} to records the catalog does not have: {named}", counted(relations.len(), "relation")))
}

struct Maker<'a> {
    catalog: &'a Catalog,
    /// What the card of each record opens.
    stops: Vec<Stop>,
    /// The relations of each record that are shown.
    touching: Vec<Vec<&'a RecordLink>>,
    /// How many of each are not, for want of an evaluation.
    hidden: Vec<usize>,
    /// The card of each record in its group, by its key after that of the
    /// chip. All others lead there.
    homes: Vec<Option<String>>,
    sheets: HashMap<String, Sheet>,
    base: String,
}

/// A card with the records it stands for.
type Slot = (SheetCard, Vec<usize>);

impl<'a> Maker<'a> {
    fn record(&self, at: usize) -> Option<&'a Record> {
        self.catalog.records.get(at)
    }

    fn card(&self, at: usize) -> Option<SheetCard> {
        Some(self.record(at)?.card(self.stops.get(at)?.clone()))
    }

    /// The records by what their cards open.
    fn by_stop(&self) -> HashMap<Stop, usize> {
        self.stops.iter().enumerate().map(|(at, stop)| (stop.clone(), at)).collect()
    }

    fn links_of(&self, at: usize) -> Vec<&'a RecordLink> {
        self.touching.get(at).cloned().unwrap_or_default()
    }

    fn by_id(&self, first: usize, second: usize) -> Ordering {
        let of = |at| self.record(at).map_or(("", ""), |record| (record.label.as_str(), record.id.as_str()));
        let ((first, first_id), (second, second_id)) = (of(first), of(second));
        natural_sort(first, second).then_with(|| first_id.cmp(second_id))
    }

    /// Makes the layer of the whole chip with the groups below it, and gives
    /// what there is in words.
    fn chip(&mut self, candidates: bool) -> String {
        let (mut counts, mut bands, mut slots) = (Vec::new(), Vec::new(), Vec::new());
        for kind in [RecordKind::Capability, RecordKind::Implementation, RecordKind::Resource] {
            let records = self.catalog.records.iter().enumerate().filter(|(_, record)| record.kind == kind);
            let mut records: Vec<usize> = records.map(|(at, _)| at).collect();
            if records.is_empty() {
                continue;
            }
            records.sort_by(|first, second| self.by_id(*first, *second));
            counts.push(kind.counted(records.len()));
            let layer = self.base.clone();
            let of_kind = if records.len() <= MOST_IN_A_BAND { self.cards(&records) } else { self.groups(&layer, kind, &self.grouped(&records)) };
            slots.extend(of_kind.into_iter().map(|(card, records)| (SheetCard { band: Some(bands.len()), ..card }, records)));
            bands.push(kind.band().to_owned());
        }
        let counts = counts.join(", ");
        let title = format!("Capabilities \u{b7} {}", self.catalog.part);
        self.layer(self.base.clone(), title, counts.clone(), slots, true);
        let not_shown = self.catalog.links.iter().filter(|link| link.candidate).count();
        if let Some(sheet) = self.sheets.get_mut(&self.base) {
            sheet.bands = bands;
            sheet.left_out.extend((not_shown > 0 && !candidates).then(|| hidden(not_shown)));
            sheet.left_out.extend(dangling(&self.catalog.dangling));
        }
        counts
    }

    fn cards(&self, records: &[usize]) -> Vec<Slot> {
        let card = |at: &usize| {
            let relations = self.links_of(*at).iter().filter(|link| !link.candidate).count();
            let meta = if relations == 0 { "no relations".to_owned() } else { counted(relations, "relation") };
            Some((SheetCard { meta, has_inside: true, ..self.card(*at)? }, vec![*at]))
        };
        records.iter().filter_map(card).collect()
    }

    fn grouped(&self, records: &[usize]) -> Vec<(String, Vec<usize>)> {
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for at in records {
            groups.entry(self.record(*at).map(Record::group).unwrap_or_default()).or_default().push(*at);
        }
        groups.into_iter().collect()
    }

    /// The cards in `layer` for the groups of one kind of record, with the
    /// layers below them. More than fit stand in parts.
    fn groups(&mut self, layer: &str, kind: RecordKind, groups: &[(String, Vec<usize>)]) -> Vec<Slot> {
        let share = share(groups.len());
        let mut slots = Vec::new();
        for (index, part) in groups.chunks(share).enumerate() {
            let records: Vec<usize> = part.iter().flat_map(|(_, records)| records.iter().copied()).collect();
            let (stop, title) = match part {
                [(group, _)] if share == 1 => {
                    let stop = Stop::Kind { kind, group: group.clone() };
                    self.grid(below(layer, &stop), group.clone(), self.cards(&records), true);
                    (stop, group.clone())
                }
                _ => {
                    let title = ends(part.iter().map(|(group, _)| group.clone()));
                    let stop = Stop::Part { name: format!("{} {}", kind.words().1, index + 1) };
                    let inner = below(layer, &stop);
                    let cards = self.groups(&inner, kind, part);
                    self.layer(inner, title.clone(), kind.counted(records.len()), cards, true);
                    (stop, title)
                }
            };
            slots.push((self.of_several(stop, title, &records), records));
        }
        slots
    }

    /// A card for several records, with a layer that shows them.
    fn of_several(&self, stop: Stop, title: String, records: &[usize]) -> SheetCard {
        let labels: Vec<String> = records.iter().filter_map(|at| Some(self.record(*at)?.label.clone())).collect();
        SheetCard {
            meta: counted(records.len(), "record"),
            about: some_of(labels.into_iter()),
            has_inside: true,
            ..SheetCard::named(stop, title)
        }
    }

    /// The layer `key` with a card for each record. More than fit stand in
    /// parts of about the same size, each from one id to another.
    fn grid(&mut self, key: String, title: String, slots: Vec<Slot>, joined: bool) {
        let note = counted(slots.len(), "record");
        let parts = slots.len().div_ceil(MOST_IN_A_GRID);
        if parts <= 1 {
            self.layer(key, title, note, slots, joined);
            return;
        }
        let mut cards = Vec::new();
        for (index, part) in slots.chunks(slots.len().div_ceil(parts.min(MOST_IN_A_GRID))).enumerate() {
            let title = ends(part.iter().map(|(card, _)| card.title.clone()));
            let stop = Stop::Part { name: (index + 1).to_string() };
            self.grid(below(&key, &stop), title.clone(), part.to_vec(), joined);
            let records: Vec<usize> = part.iter().flat_map(|(_, records)| records.iter().copied()).collect();
            cards.push((self.of_several(stop, title, &records), records));
        }
        self.layer(key, title, note, cards, joined);
    }

    /// Makes the layer `key` of `slots`, with what joins them.
    fn layer(&mut self, key: String, title: String, note: String, slots: Vec<Slot>, joined: bool) {
        let (cards, shown): (Vec<SheetCard>, Vec<Vec<usize>>) = slots.into_iter().unzip();
        let mut sheet = Sheet { title, note, cards, ..Sheet::default() };
        if joined {
            self.join(&mut sheet, &shown);
        }
        self.sheets.insert(key, sheet);
    }

    /// Draws the relations between the cards of `sheet`, which stand for the
    /// records in `shown`: one line for all of them between two cards.
    fn join(&self, sheet: &mut Sheet, shown: &[Vec<usize>]) {
        let slots = shown.iter().enumerate().flat_map(|(slot, records)| records.iter().map(move |at| (*at, slot)));
        let slots: HashMap<usize, usize> = slots.collect();
        let mut joined: BTreeMap<(usize, usize, bool), BTreeMap<&str, usize>> = BTreeMap::new();
        let mut leaving = 0;
        for (at, slot) in &slots {
            for link in self.links_of(*at) {
                // Each once, from where it starts if that is here.
                match (slots.get(&link.from), slots.get(&link.to)) {
                    (Some(_), Some(to)) if link.from == *at => {
                        let label = if link.candidate { CANDIDATE } else { link.label.as_str() };
                        *joined.entry((*slot, *to, link.candidate)).or_default().entry(label).or_default() += 1;
                    }
                    (Some(_), Some(_)) => {}
                    _ => leaving += 1,
                }
            }
        }
        for ((from, to, dashed), labels) in joined {
            let mut labels: Vec<(&str, usize)> = labels.into_iter().collect();
            labels.sort_by_key(|(_, count)| Reverse(*count));
            let labels: Vec<String> = labels
                .into_iter()
                .map(|(label, count)| match count {
                    1 => label.to_owned(),
                    count if dashed => format!("{count} candidates, not evaluated"),
                    count => format!("{label} {count}"),
                })
                .collect();
            if from == to {
                sheet.loops.push((from, labels.join(", ")));
            } else {
                sheet.links.push(SheetLink { from, to, labels, count: 1, dashed, line: Line::Labelled });
            }
        }
        if leaving > 0 {
            sheet.left_out.push(format!("{} to outside this layer", counted(leaving, "relation")));
        }
        sheet.thin();
    }

    /// Notes where the card of each record is. Only those are made yet.
    fn find_homes(&mut self) {
        let records = self.by_stop();
        for (layer, sheet) in &self.sheets {
            let Some(layer) = layer.get(self.base.len()..) else { continue };
            for card in &sheet.cards {
                if let Some(home) = records.get(&card.stop).and_then(|at| self.homes.get_mut(*at)) {
                    *home = Some(below(layer, &card.stop));
                }
            }
        }
    }

    fn home(&self, at: usize) -> Option<&String> {
        self.homes.get(at)?.as_ref()
    }

    /// Fills in what the detail pane says of each record.
    fn say_facts(&mut self) {
        let mut sheets = std::mem::take(&mut self.sheets);
        let records = self.by_stop();
        for sheet in sheets.values_mut() {
            let here: HashSet<usize> = sheet.cards.iter().filter_map(|card| records.get(&card.stop).copied()).collect();
            for card in &mut sheet.cards {
                if let Some(at) = records.get(&card.stop) {
                    card.facts = self.facts(*at, &here);
                }
            }
        }
        self.sheets = sheets;
    }

    /// What the detail pane says of a record on a layer that shows the ones
    /// in `here`: what joins it to those is listed there already.
    fn facts(&self, at: usize, here: &HashSet<usize>) -> Vec<Fact> {
        let Some(record) = self.record(at) else { return Vec::new() };
        let fact = |text: &str, note: &str| Fact { text: text.to_owned(), note: note.to_owned(), ..Fact::default() };
        let mut facts: Vec<Fact> = (record.id != record.label).then(|| line(&record.id)).into_iter().collect();
        facts.extend(record.attributes.iter().map(|(name, value)| fact(name, value)));
        facts.extend(record.conditions.iter().map(|(name, value)| fact(&format!("when {name}"), value)));
        if !record.evidence.is_empty() {
            facts.push(fact("Evidence", &record.evidence.join(", ")));
        }
        let away = self.links_of(at).into_iter().filter_map(|link| {
            let (way, other) = if link.from == at { ("To", link.to) } else { ("From", link.from) };
            let label = &self.record(other).filter(|_| other != at && !here.contains(&other))?.label;
            Some(Fact { text: format!("{way} {label}"), note: link.words(), opens: self.home(other).cloned(), link: None })
        });
        let mut away: Vec<Fact> = away.collect();
        let more = away.len().saturating_sub(MOST_LISTED);
        away.truncate(MOST_LISTED);
        facts.extend(away);
        if more > 0 {
            facts.push(line(format!("and {} more, in its layer", counted(more, "relation"))));
        }
        facts
    }

    /// Makes the layer of one record: what the catalog says of it, and what
    /// it is joined to on both sides.
    fn of_record(&mut self, at: usize) {
        let (Some(record), Some(home)) = (self.record(at), self.home(at)) else { return };
        let layer = format!("{}{home}", self.base);
        let (mut text, mut left_out) = Text::of_lines(record.said());
        let mut sides: [BTreeMap<usize, Vec<&RecordLink>>; 2] = Default::default();
        let [inward, outward] = &mut sides;
        let mut itself = Vec::new();
        for link in self.links_of(at) {
            match (link.from == at, link.to == at) {
                (true, true) => itself.push(link.words()),
                (true, false) => outward.entry(link.to).or_default().push(link),
                _ => inward.entry(link.from).or_default().push(link),
            }
        }
        // One that leads here and there stands on the left only.
        let mut both: HashMap<usize, Vec<&RecordLink>> = HashMap::new();
        if inward.len() <= MOST_BESIDE {
            for other in inward.keys() {
                both.extend(outward.remove(other).map(|links| (*other, links)));
            }
        }
        let mut sheet = Sheet {
            title: record.label.clone(),
            note: format!("{} \u{b7} {}", record.group(), plain(&record.id)),
            bands: vec!["From".to_owned(), "To".to_owned()],
            ..Sheet::default()
        };
        // The few on the right stand there themselves, so that one of them which
        // is among many on the left stands within its group there.
        let few = sides.iter().skip(1).filter(|outward| outward.len() <= MOST_BESIDE);
        let mut placed: HashSet<usize> = few.flat_map(|outward| outward.keys().copied()).collect();
        for (right, side) in sides.into_iter().enumerate() {
            let near = side.into_iter().map(|(at, mut links)| {
                let back = both.remove(&at);
                let twice = back.is_some();
                links.extend(back.into_iter().flatten());
                Near { at, links, twice }
            });
            let mut near: Vec<Near> = near.collect();
            near.sort_by(|first, second| self.by_id(first.at, second.at));
            for (card, dashed, twice) in self.beside(&layer, right == 1, near, &mut placed) {
                text.beside.push(Beside { card: sheet.cards.len(), right: right == 1, inward: right == 0, outward: right == 1 || twice, dashed });
                sheet.cards.push(SheetCard { band: Some(right), ..card });
            }
        }
        if !itself.is_empty() {
            left_out.push(format!("To itself: {}", itself.join(", ")));
        }
        left_out.extend(self.hidden.get(at).filter(|count| **count > 0).map(|count| hidden(*count)));
        let own = format!("{} {} ", record.kind.words().0, record.id);
        let own: Vec<String> = self.catalog.dangling.iter().filter(|relation| relation.starts_with(&own)).cloned().collect();
        left_out.extend(dangling(&own));
        sheet.left_out = left_out;
        text.instead = "The catalog says nothing more of it".to_owned();
        sheet.body = Some(Arc::new(text));
        self.sheets.insert(layer, sheet);
    }

    /// The cards for `near` on one side of the record that `layer` shows, each
    /// with whether its line is dashed and has two ways. Many stand together
    /// by what joins them to it.
    fn beside(&mut self, layer: &str, right: bool, near: Vec<Near>, placed: &mut HashSet<usize>) -> Vec<(SheetCard, bool, bool)> {
        let dashed = |near: &[&Near]| near.iter().flat_map(|near| &near.links).all(|link| link.candidate);
        if near.len() <= MOST_BESIDE {
            placed.extend(near.iter().map(|near| near.at));
            return near.iter().filter_map(|near| Some((self.neighbour(near)?, dashed(&[near]), near.twice))).collect();
        }
        let mut by_words: BTreeMap<String, Vec<&Near>> = BTreeMap::new();
        for near in &near {
            let words: BTreeSet<String> = near.links.iter().map(|link| link.words()).collect();
            for words in words {
                by_words.entry(words).or_default().push(near);
            }
        }
        let mut groups: Vec<(String, Vec<&Near>)> = by_words.into_iter().collect();
        groups.sort_by_key(|(_, near)| Reverse(near.len()));
        let rest = if groups.len() > MOST_BESIDE { groups.split_off(MOST_BESIDE - 1) } else { Vec::new() };
        if !rest.is_empty() {
            let title = format!("{} more kinds of relation", rest.len());
            let of_rest: BTreeMap<usize, &Near> = rest.into_iter().flat_map(|(_, near)| near).map(|near| (near.at, near)).collect();
            let mut of_rest: Vec<&Near> = of_rest.into_values().collect();
            of_rest.sort_by(|first, second| self.by_id(first.at, second.at));
            groups.push((title, of_rest));
        }
        let side = if right { "to" } else { "from" };
        let mut cards = Vec::new();
        for (title, near) in groups {
            let dashed = dashed(&near);
            // A layer shows no card twice.
            if let [only] = near.as_slice()
                && placed.insert(only.at)
            {
                cards.extend(self.neighbour(only).map(|card| (card, dashed, false)));
                continue;
            }
            let stop = Stop::Part { name: format!("{side} {}", plain(&title)) };
            let records: Vec<usize> = near.iter().map(|near| near.at).collect();
            let slots: Vec<Slot> = near.iter().filter_map(|near| Some((self.neighbour(near)?, vec![near.at]))).collect();
            self.grid(below(layer, &stop), title.clone(), slots, false);
            cards.push((self.of_several(stop, title, &records), dashed, false));
        }
        cards
    }

    /// The card of a record on the layer of another. It leads to its own.
    fn neighbour(&self, near: &Near) -> Option<SheetCard> {
        let record = self.record(near.at)?;
        let words: BTreeSet<String> = near.links.iter().map(|link| link.words()).collect();
        let mut facts: Vec<Fact> = (record.id != record.label).then(|| line(&record.id)).into_iter().collect();
        for link in &near.links {
            facts.push(line(link.words()));
            facts.extend(link.facts.iter().map(|(text, note)| Fact { text: text.clone(), note: note.clone(), ..Fact::default() }));
        }
        let meta = words.into_iter().collect::<Vec<_>>().join(", ");
        Some(SheetCard { meta, leads: self.home(near.at).cloned(), facts, ..self.card(near.at)? })
    }
}

fn hidden(count: usize) -> String {
    let are = if count == 1 { "is" } else { "are" };
    format!("{} the catalog did not evaluate {are} not shown", counted(count, "candidate"))
}

/// What is known of the catalog of a chip.
#[derive(Clone, Debug)]
pub enum Reading {
    /// No catalog has the chip, or why nobody knows.
    Missing(Option<String>),
    /// As many catalogs are kept as fit, and this one is not among them.
    Waiting,
    Now,
    Failed(String),
    Done(Arc<Shaped>),
}

/// A chip the workspace uses.
#[derive(Clone, Debug)]
pub struct Chip {
    pub part: String,
    /// The catalog that has it and the target there. Empty without one.
    pub route: String,
    pub target: String,
    /// The modules a firmware binding names for it, each a core or a chip.
    /// None where only the project's settings name the chip.
    pub modules: Vec<String>,
    pub catalog: Reading,
}

impl Chip {
    /// What its card opens, the same one for all of its modules.
    pub fn stop(&self) -> Stop {
        Stop::Chip { route: plain(&self.route), target: plain(&self.target) }
    }

    /// Its card on the layer of a module, or of the whole design when none of
    /// `modules` is in it. `gone` are those that are not.
    fn card(&self, gone: &[&str], bound: bool) -> SheetCard {
        let stop = match &self.catalog {
            // It has no target to be told from another by.
            Reading::Missing(_) => Stop::Part { name: plain(&self.part) },
            _ => self.stop(),
        };
        let (mut facts, meta, about, has_inside) = match &self.catalog {
            Reading::Done(shaped) => {
                let about = format!("{} of target {} in catalog {}", shaped.counts, self.target, self.route);
                (shaped.facts.clone(), counted(shaped.records, "record"), about, shaped.records > 0 && stop.checked())
            }
            Reading::Failed(reason) => (vec![line(reason)], "Catalog not read".to_owned(), format!("The catalog could not be read: {reason}"), false),
            Reading::Waiting => {
                let why = "Not read yet: select this card to read its catalog".to_owned();
                (vec![line(&why)], "Not read yet".to_owned(), why, false)
            }
            Reading::Now => (Vec::new(), "Reading".to_owned(), format!("Reading target {} of catalog {}", self.target, self.route), false),
            Reading::Missing(_) => {
                let why = self.missing().unwrap_or_default();
                (vec![line(&why)], "No catalog".to_owned(), why, false)
            }
        };
        let gone = (!gone.is_empty()).then(|| format!("A firmware binding names {}, which this design does not have", gone.join(", ")));
        let hint = (!bound && gone.is_none()).then(|| "Add a firmware binding for the module that is this chip to see it there".to_owned());
        let place: Vec<String> = gone.into_iter().chain(hint).collect();
        facts.splice(0..0, place.iter().map(line));
        let about = if bound { about } else { place.into_iter().chain([about]).collect::<Vec<_>>().join(" \u{b7} ") };
        SheetCard {
            // The name is long, and two parts of one family differ at its end.
            meta: format!("{} \u{b7} {meta}", self.part),
            about,
            has_inside,
            facts,
            apart: if bound { String::new() } else { NOT_BOUND.to_owned() },
            ..SheetCard::named(stop, format!("Capabilities \u{b7} {}", self.part))
        }
    }

    fn missing(&self) -> Option<String> {
        match &self.catalog {
            Reading::Missing(None) => Some(format!("No capability catalog for {}", self.part)),
            Reading::Missing(Some(reason)) => Some(format!("Capability catalog for {} unavailable: {reason}", self.part)),
            _ => None,
        }
    }
}

impl Layers {
    /// Adds the card of each chip to the layers of its modules, after what
    /// they show already, with the layers of its catalog. One that is bound
    /// to no module of the design stands on the layer of all of it, also
    /// where all there is to say is that no catalog has it.
    pub fn add_chips(&mut self, chips: &[Chip], assembly: &Assembly) {
        let known: HashSet<&str> = assembly.instances.iter().map(|instance| instance.id.as_str()).collect();
        for chip in chips {
            let (modules, gone): (Vec<&str>, Vec<&str>) = chip.modules.iter().map(String::as_str).partition(|module| known.contains(module));
            if let Some(missing) = chip.missing().filter(|_| !modules.is_empty()) {
                for module in modules {
                    self.without.entry(module.to_owned()).or_default().push(missing.clone());
                }
                continue;
            }
            let card = chip.card(&gone, !modules.is_empty());
            for module in if modules.is_empty() { vec![assembly.root.as_str()] } else { modules } {
                if let Reading::Done(shaped) = &chip.catalog
                    && card.has_inside
                {
                    self.contents.insert(below(module, &card.stop), Contents { shared: shaped.below.clone(), own: Arc::default() });
                }
                self.parts.insert(below(module, &card.stop), chip.part.clone());
                self.cards.entry(module.to_owned()).or_default().push(card.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Atlas, chain, led, parse, words};
    use super::*;
    use crate::view_file::tests::assembly;
    use anyhow::{Context as _, Result};

    const MCU: &str = "root/CH569_MCU";
    const OTHER: &str = "root/FID1";

    fn record(kind: RecordKind, group: &str, name: &str) -> Record {
        Record {
            kind,
            id: format!("part.{name}"),
            label: name.to_owned(),
            group: group.to_owned(),
            summary: format!("What {name} is"),
            attributes: BTreeMap::from([("width".to_owned(), "16".to_owned())]),
            conditions: BTreeMap::from([("mode".to_owned(), "run".to_owned())]),
            evidence: vec!["manual 3.1".to_owned()],
        }
    }

    fn link(from: usize, to: usize, label: &str) -> RecordLink {
        RecordLink { from, to, label: label.to_owned(), ..RecordLink::default() }
    }

    /// `asked` capabilities that one driver delivers, and `lines` lines and a
    /// clock in the hardware, each line with a relation to the clock and a
    /// candidate for the first capability.
    fn catalog(target: &str, asked: usize, lines: usize) -> Catalog {
        let mut records: Vec<Record> = (0..asked).map(|at| record(RecordKind::Capability, "capability", &format!("ask{at}"))).collect();
        records.push(record(RecordKind::Implementation, "implementation", "driver"));
        records.push(record(RecordKind::Resource, "clock", "main"));
        records.extend((0..lines).map(|at| record(RecordKind::Resource, "line", &format!("line{at}"))));
        let (driver, clock, first) = (asked, asked + 1, asked + 2);
        let mut links: Vec<RecordLink> = (0..asked).map(|at| link(at, driver, "implemented by")).collect();
        links.extend((first..first + lines).map(|at| link(at, clock, "clocked by")));
        links.extend((first..first + lines).map(|at| RecordLink { candidate: true, ..link(0, at, "candidate for role input") }));
        Catalog { route: "lab".to_owned(), target: target.to_owned(), part: format!("part {target}"), records, links, ..Catalog::default() }
    }

    fn chip(catalog: &Catalog, modules: &[&str], known: Reading) -> Chip {
        Chip {
            part: catalog.part.clone(),
            route: catalog.route.clone(),
            target: catalog.target.clone(),
            modules: modules.iter().map(|module| (*module).to_owned()).collect(),
            catalog: known,
        }
    }

    fn atlas(chips: &[Chip]) -> Result<Atlas> {
        let mut layers = Layers::default();
        layers.add_chips(chips, &assembly()?);
        Ok(Atlas::of(layers, None))
    }

    fn done(catalog: &Catalog, candidates: bool) -> Reading {
        Reading::Done(Arc::new(Shaped::new(catalog, candidates)))
    }

    fn of_target(catalog: &Catalog) -> Stop {
        Stop::Chip { route: catalog.route.clone(), target: catalog.target.clone() }
    }

    fn sheet<'a>(atlas: &'a Atlas, key: &str) -> Result<&'a Arc<Sheet>> {
        atlas.sheet(key).with_context(|| format!("no layer {}", super::super::shown(key)))
    }

    fn band(sheet: &Sheet, name: &str) -> Vec<String> {
        let band = sheet.bands.iter().position(|band| band == name);
        sheet.cards.iter().filter(|card| band.is_some() && card.band == band).map(|card| card.title.clone()).collect()
    }

    /// Opens every card below `layer` and gives how many layers there are.
    /// Each opens or leads to a layer that is there, and so does each line of
    /// the detail pane.
    fn walk(atlas: &Atlas, layer: &str) -> Result<usize> {
        let mut layers = 1;
        for card in &sheet(atlas, layer)?.cards {
            let key = below(layer, &card.stop);
            anyhow::ensure!(parse(&key).is_some(), "too deep: {}", super::super::shown(&key));
            for leads in card.leads.iter().chain(card.facts.iter().filter_map(|fact| fact.opens.as_ref())) {
                let there = led(layer, leads).context("no chip around it")?;
                anyhow::ensure!(chain(&there).last() == chain(layer).last(), "it leads out of the chip");
                sheet(atlas, &there)?;
            }
            anyhow::ensure!(card.has_inside != card.leads.is_some(), "{} opens nothing, or two layers", card.title);
            if card.has_inside {
                layers += walk(atlas, &key)?;
            }
        }
        Ok(layers)
    }

    #[test]
    fn a_band_shows_its_records_up_to_24_and_their_groups_from_25() -> Result<()> {
        for (asked, lines, wanted, hardware) in [(24, 23, 24, 24), (25, 24, 1, 2)] {
            let catalog = catalog("one", asked, lines);
            let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
            let layer = below(MCU, &of_target(&catalog));
            let sheet = sheet(&atlas, &layer)?;
            assert_eq!(sheet.bands, ["Capabilities", "Implementations", "Hardware"]);
            assert_eq!((band(sheet, "Capabilities").len(), band(sheet, "Hardware").len()), (wanted, hardware));
            assert_eq!(band(sheet, "Implementations"), ["driver"]);
            // The layer of the chip, one of each record, and those of groups:
            // each neighbour of the clock and the driver stands in one more.
            let grouped = if asked > 24 { 3 } else { 0 };
            assert_eq!(walk(&atlas, &layer)?, 1 + catalog.records.len() + grouped + 2);
        }
        let catalog = catalog("one", 25, 24);
        let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
        let layer = below(MCU, &of_target(&catalog));
        assert_eq!(band(sheet(&atlas, &layer)?, "Capabilities"), ["capability"]);
        assert_eq!(band(sheet(&atlas, &layer)?, "Hardware"), ["clock", "line"], "the catalog's own groups");
        let group = below(&layer, &Stop::Kind { kind: RecordKind::Resource, group: "line".to_owned() });
        let titles: Vec<&str> = sheet(&atlas, &group)?.cards.iter().map(|card| card.title.as_str()).collect();
        assert_eq!((titles.len(), titles.get(..3)), (24, Some(&["line0", "line1", "line2"][..])));
        assert_eq!(titles.last(), Some(&"line23"), "by number");
        assert!(sheet(&atlas, &group)?.left_out.iter().any(|text| text == "24 relations to outside this layer"));
        Ok(())
    }

    #[test]
    fn a_group_of_more_than_512_records_stands_in_parts_from_one_id_to_another() -> Result<()> {
        for (lines, parts) in [(512, 0), (513, 2)] {
            let catalog = catalog("one", 1, lines);
            let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
            let layer = below(MCU, &of_target(&catalog));
            let group = below(&layer, &Stop::Kind { kind: RecordKind::Resource, group: "line".to_owned() });
            let shown = sheet(&atlas, &group)?;
            let of_parts: Vec<(&str, &str)> =
                shown.cards.iter().filter(|card| matches!(card.stop, Stop::Part { .. })).map(|card| (card.title.as_str(), card.meta.as_str())).collect();
            assert_eq!(of_parts.len(), parts);
            assert_eq!(shown.note, format!("{lines} records"));
            if parts > 0 {
                assert_eq!(of_parts, [("line0 to line256", "257 records"), ("line257 to line512", "256 records")]);
            }
            walk(&atlas, &layer)?;
        }
        Ok(())
    }

    #[test]
    fn many_groups_stand_in_parts_and_a_record_without_one_says_so() -> Result<()> {
        let mut catalog = catalog("one", 1, 0);
        catalog.records.extend((0..80).map(|at| record(RecordKind::Resource, &format!("group{at:02}"), &format!("r{at}"))));
        catalog.records.push(record(RecordKind::Resource, " ", "alone"));
        let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
        let layer = below(MCU, &of_target(&catalog));
        let parts = band(sheet(&atlas, &layer)?, "Hardware");
        assert_eq!(parts, ["clock to group62", "group63 to no group"]);
        walk(&atlas, &layer)?;
        Ok(())
    }

    #[test]
    fn links_between_cards_are_counted_in_the_words_of_the_catalog() -> Result<()> {
        let mut catalog = catalog("one", 2, 30);
        catalog.links.push(link(3, 2, "configured by"));
        catalog.links.push(link(4, 5, "next"));
        let layer = below(MCU, &of_target(&catalog));
        let drawn = |candidates| -> Result<(Vec<(String, String, String, bool)>, Vec<String>, usize)> {
            let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, candidates))])?;
            let sheet = sheet(&atlas, &layer)?;
            let title = |slot: usize| sheet.cards.get(slot).map_or_else(String::new, |card| card.title.clone());
            let links = sheet.links.iter().map(|link| (title(link.from), title(link.to), link.labels.join(", "), link.dashed));
            Ok((links.collect(), sheet.left_out.clone(), sheet.loops.len()))
        };
        let named = |from: &str, to: &str, label: &str, dashed| (from.to_owned(), to.to_owned(), label.to_owned(), dashed);
        let (links, left_out, loops) = drawn(false)?;
        let own = [
            named("ask0", "driver", "implemented by", false),
            named("ask1", "driver", "implemented by", false),
            named("clock", "driver", "configured by", false),
            named("line", "clock", "clocked by 30", false),
        ];
        assert_eq!(links, own);
        assert_eq!(loops, 1, "one line leads to the next");
        assert_eq!(left_out, ["30 candidates the catalog did not evaluate are not shown"]);
        let (links, left_out, _) = drawn(true)?;
        assert_eq!(links.first(), Some(&own[0]));
        assert_eq!(links.iter().filter(|(.., dashed)| *dashed).collect::<Vec<_>>(), [&named("ask0", "line", "30 candidates, not evaluated", true)]);
        assert!(left_out.is_empty());
        Ok(())
    }

    #[test]
    fn a_record_shows_what_the_catalog_says_and_what_it_is_joined_to() -> Result<()> {
        let mut catalog = catalog("one", 1, 9);
        catalog.dangling = vec!["resource part.line3 implementation gone".to_owned(), "edge e7".to_owned()];
        let layer = below(MCU, &of_target(&catalog));
        let of = |kind, name: &str| below(&layer, &Stop::Record { kind, id: format!("part.{name}") });
        let known = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
        let line = sheet(&known, &of(RecordKind::Resource, "line3"))?;
        let body = line.body.as_ref().context("its text")?;
        let rows: Vec<&str> = body.rows.iter().map(|row| row.text.as_str()).collect();
        let said = ["What line3 is", "", "Attributes", "  width  16", "", "Conditions", "  mode  run", "", "Evidence", "  manual 3.1"];
        assert_eq!((rows.as_slice(), body.first_line), (&said[..], 0));
        assert_eq!(line.left_out, ["1 candidate the catalog did not evaluate is not shown", "1 relation leads to records the catalog does not have: resource part.line3 implementation gone"]);
        assert_eq!(line.cards.iter().map(|card| (card.title.as_str(), card.meta.as_str())).collect::<Vec<_>>(), [("main", "clocked by")]);
        assert_eq!(body.beside, [Beside { card: 0, right: true, inward: false, outward: true, dashed: false }]);

        let clock = sheet(&known, &of(RecordKind::Resource, "main"))?;
        let [group] = clock.cards.as_slice() else { anyhow::bail!("nine stand together: {}", clock.cards.len()) };
        assert_eq!((group.title.as_str(), group.meta.as_str(), group.band), ("clocked by", "9 records", Some(0)));

        let shown = atlas(&[chip(&catalog, &[MCU], done(&catalog, true))])?;
        let asked = sheet(&shown, &of(RecordKind::Capability, "ask0"))?;
        let titles: Vec<&str> = asked.cards.iter().map(|card| card.title.as_str()).collect();
        assert_eq!(titles, ["candidate for role input, not evaluated", "driver"]);
        let dashed: Vec<bool> = asked.body.iter().flat_map(|body| &body.beside).map(|beside| beside.dashed).collect();
        assert_eq!(dashed, [true, false]);
        walk(&shown, &layer)?;
        Ok(())
    }

    #[test]
    fn a_record_that_leads_here_and_there_has_one_card() -> Result<()> {
        let mut catalog = catalog("one", 0, 2);
        catalog.links = vec![link(2, 3, "raises"), link(3, 2, "clears")];
        let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
        let layer = below(MCU, &of_target(&catalog));
        let line = sheet(&atlas, &below(&layer, &Stop::Record { kind: RecordKind::Resource, id: "part.line0".to_owned() }))?;
        assert_eq!(line.cards.iter().map(|card| card.meta.as_str()).collect::<Vec<_>>(), ["clears, raises"]);
        let beside = line.body.as_ref().and_then(|body| body.beside.first()).copied();
        assert_eq!(beside, Some(Beside { card: 0, right: false, inward: true, outward: true, dashed: false }));
        Ok(())
    }

    #[test]
    fn two_modules_of_one_target_share_its_layers_and_each_has_its_own_cards() -> Result<()> {
        let catalog = catalog("one", 2, 2);
        let both = [MCU, OTHER];
        for modules in [both, [OTHER, MCU]] {
            let atlas = atlas(&[chip(&catalog, &modules, done(&catalog, false))])?;
            let keys = both.map(|module| below(module, &of_target(&catalog)));
            let [first, second] = &keys;
            assert!(Arc::ptr_eq(sheet(&atlas, first)?, sheet(&atlas, second)?), "made once");
            let driver = Stop::Record { kind: RecordKind::Implementation, id: "part.driver".to_owned() };
            for (module, key) in both.iter().zip(&keys) {
                let card = below(key, &driver);
                let (_, stops) = parse(&card).context("a key")?;
                let item = words(&stops);
                assert_eq!(item, "implementation part.driver of target one in catalog lab");
                assert_eq!(atlas.part(&card), Some("part one"));
                assert_eq!(atlas.called(module, &item), Some(card), "a chat about it marks the card of its own module");
                let asked = below(key, &Stop::Record { kind: RecordKind::Capability, id: "part.ask0".to_owned() });
                let leads = sheet(&atlas, &asked)?.cards.first().and_then(|card| card.leads.clone()).context("the driver")?;
                assert_eq!(led(&asked, &leads), Some(below(key, &driver)));
            }
            let found = atlas.declared("driver");
            let [(_, driver)] = found.as_slice() else { anyhow::bail!("found {}", found.len()) };
            assert_eq!(driver.cards().count(), 2);
            assert_eq!(atlas.declared("part.line1").len(), 1, "by its whole id");
        }
        Ok(())
    }

    #[test]
    fn two_targets_stay_with_their_modules_whichever_comes_first() -> Result<()> {
        let (one, two) = (catalog("one", 1, 1), catalog("two", 3, 1));
        let chips = [chip(&one, &[MCU], done(&one, false)), chip(&two, &[OTHER], done(&two, false))];
        let [first, second] = chips.clone();
        for chips in [chips, [second, first]] {
            let atlas = atlas(&chips)?;
            for (module, catalog) in [(MCU, &one), (OTHER, &two)] {
                let titles: Vec<&str> = atlas.cards(module).iter().map(|card| card.title.as_str()).collect();
                assert_eq!(titles, [format!("Capabilities \u{b7} {}", catalog.part)]);
                let sheet = sheet(&atlas, &below(module, &of_target(catalog)))?;
                assert_eq!(sheet.cards.len(), catalog.records.len());
            }
            assert!(atlas.sheet(&below(MCU, &of_target(&two))).is_none());
        }
        // Two targets on one module stand beside each other.
        let atlas = atlas(&[chip(&one, &[MCU], done(&one, false)), chip(&two, &[MCU], done(&two, false))])?;
        assert_eq!(atlas.cards(MCU).len(), 2);
        let item = |target: &str| format!("resource part.main of target {target} in catalog lab");
        let found = ["one", "two"].map(|target| atlas.called(MCU, &item(target)));
        assert!(found.iter().all(Option::is_some) && found.first() != found.last());
        Ok(())
    }

    #[test]
    fn a_chip_of_no_module_stands_apart_on_the_layer_of_the_design() -> Result<()> {
        let catalog = catalog("one", 1, 1);
        for (modules, hint) in [
            (&[][..], "Add a firmware binding for the module that is this chip to see it there"),
            (&["root/gone"][..], "A firmware binding names root/gone, which this design does not have"),
        ] {
            let atlas = atlas(&[chip(&catalog, modules, done(&catalog, false))])?;
            let [card] = atlas.cards("root") else { anyhow::bail!("one card") };
            assert_eq!((card.apart.as_str(), card.facts.first().map(|fact| fact.text.as_str())), (NOT_BOUND, Some(hint)));
            walk(&atlas, &below("root", &card.stop))?;
        }
        let atlas = atlas(&[chip(&catalog, &[MCU, "root/gone"], done(&catalog, false))])?;
        assert!(atlas.cards("root").is_empty());
        assert!(atlas.cards(MCU).first().is_some_and(|card| card.apart.is_empty() && card.facts.iter().any(|fact| fact.text.contains("root/gone"))));
        Ok(())
    }

    #[test]
    fn a_chip_opens_only_once_its_catalog_is_read() -> Result<()> {
        let catalog = catalog("one", 1, 1);
        for (known, meta) in [
            (Reading::Now, "part one \u{b7} Reading"),
            (Reading::Waiting, "part one \u{b7} Not read yet"),
            (Reading::Failed("no tool".to_owned()), "part one \u{b7} Catalog not read"),
            (done(&Catalog { records: Vec::new(), links: Vec::new(), ..catalog.clone() }, false), "part one \u{b7} 0 records"),
        ] {
            let atlas = atlas(&[chip(&catalog, &[MCU], known)])?;
            let [card] = atlas.cards(MCU) else { anyhow::bail!("one card") };
            assert_eq!((card.meta.as_str(), card.has_inside), (meta, false));
            assert!(!atlas.holds(&below(MCU, &card.stop)));
        }
        for (reason, said) in [
            (None, "No capability catalog for part one"),
            (Some("no tool".to_owned()), "Capability catalog for part one unavailable: no tool"),
        ] {
            let atlas = atlas(&[chip(&catalog, &[MCU, "root/gone"], Reading::Missing(reason))])?;
            assert!(atlas.cards(MCU).is_empty() && atlas.cards("root").is_empty());
            assert_eq!((atlas.without_catalog(MCU), atlas.without_catalog(OTHER)), (&[said.to_owned()][..], &[][..]));
        }
        Ok(())
    }

    #[test]
    fn a_chip_of_no_module_that_no_catalog_has_is_named_on_the_layer_of_the_design() -> Result<()> {
        let catalog = catalog("one", 1, 1);
        for (modules, reason, first, said) in [
            (&[][..], None, "Add a firmware binding for the module that is this chip to see it there", "No capability catalog for part one"),
            (
                &["root/gone"][..],
                Some("2 targets fit this name: one, two"),
                "A firmware binding names root/gone, which this design does not have",
                "Capability catalog for part one unavailable: 2 targets fit this name: one, two",
            ),
        ] {
            let atlas = atlas(&[chip(&catalog, modules, Reading::Missing(reason.map(str::to_owned)))])?;
            let [card] = atlas.cards("root") else { anyhow::bail!("one card, not {}", atlas.cards("root").len()) };
            assert_eq!((card.apart.as_str(), card.meta.as_str()), (NOT_BOUND, "part one \u{b7} No catalog"));
            assert_eq!(card.facts.iter().map(|fact| fact.text.as_str()).collect::<Vec<_>>(), [first, said]);
            assert!(atlas.lacks_catalog("root") && !atlas.lacks_catalog(MCU));
            let key = below("root", &card.stop);
            assert!(parse(&key).is_some() && !atlas.holds(&key), "it can be selected and opens nothing");
            assert!(atlas.without_catalog("root").is_empty(), "said once");
        }
        // Two of them are two cards.
        let missing = |part: &str| Chip { part: part.to_owned(), ..chip(&catalog, &[], Reading::Missing(None)) };
        let atlas = atlas(&[missing("first"), missing("second")])?;
        let stops: HashSet<&Stop> = atlas.cards("root").iter().map(|card| &card.stop).collect();
        assert_eq!(stops.len(), 2);
        Ok(())
    }

    #[test]
    fn records_with_ids_that_a_key_holds_as_one_open_each_its_own() -> Result<()> {
        let ids = ["a\nb", "a\rb", "a\u{fffd}b", "a\tb", "a\u{fffd}b (2)"];
        let mut catalog = catalog("one", 0, 0);
        for (at, id) in ids.iter().enumerate() {
            let own = Record { id: (*id).to_owned(), summary: format!("number {at}"), ..record(RecordKind::Resource, "line", "same") };
            catalog.records.push(own);
        }
        let first = catalog.records.len() - ids.len();
        catalog.links = (0..ids.len()).map(|at| link(first + at, 1, &format!("joins {at}"))).collect();
        let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
        let layer = below(MCU, &of_target(&catalog));
        let shown = sheet(&atlas, &layer)?;
        let cards: Vec<&SheetCard> = shown.cards.iter().filter(|card| card.title == "same").collect();
        assert_eq!(cards.iter().map(|card| &card.stop).collect::<HashSet<_>>().len(), ids.len());
        let mut said = Vec::new();
        for card in cards {
            let own = sheet(&atlas, &below(&layer, &card.stop))?;
            let text = own.body.as_ref().and_then(|body| body.rows.first()).context("its text")?;
            let joined = own.cards.first().context("what it is joined to")?.meta.clone();
            assert_eq!(text.text.replace("number", "joins"), joined, "its text and its relation are of one record");
            assert_eq!(card.about.split(' ').nth(1), text.text.split(' ').nth(1));
            said.push(text.text.clone());
        }
        said.sort();
        assert_eq!(said, (0..ids.len()).map(|at| format!("number {at}")).collect::<Vec<_>>());
        let own = Stop::Record { kind: RecordKind::Resource, id: "a\u{fffd}b".to_owned() };
        let own = sheet(&atlas, &below(&layer, &own))?;
        assert!(own.body.iter().any(|body| body.rows.iter().any(|row| row.text == "number 2")), "an id that needs no change keeps it");
        walk(&atlas, &layer)?;
        Ok(())
    }

    #[test]
    fn a_record_has_one_card_on_a_layer_with_many_on_one_side() -> Result<()> {
        // Nine lead to the first line, one of them in a way of its own, and
        // that one is led to as well. Then the same the other way round.
        for (turned, cards) in [(false, 3), (true, 9)] {
            let mut catalog = catalog("one", 0, 10);
            let mut joined: Vec<(usize, usize, &str)> = (3..11).map(|at| (at, 2, "clocked by")).collect();
            joined.extend([(11, 2, "raises"), (2, 11, "clears")]);
            catalog.links = joined.into_iter().map(|(from, to, label)| if turned { link(to, from, label) } else { link(from, to, label) }).collect();
            let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
            let layer = below(MCU, &of_target(&catalog));
            let line = below(&layer, &Stop::Record { kind: RecordKind::Resource, id: "part.line0".to_owned() });
            let shown = sheet(&atlas, &line)?;
            let titles: Vec<&str> = shown.cards.iter().map(|card| card.title.as_str()).collect();
            let stops: HashSet<&Stop> = shown.cards.iter().map(|card| &card.stop).collect();
            assert_eq!((stops.len(), titles.len()), (cards, cards), "{titles:?}");
            walk(&atlas, &layer)?;
        }
        Ok(())
    }

    #[test]
    fn a_word_without_an_end_is_broken_as_fast_as_it_is_read() {
        let letters = 2_000_000;
        let started = std::time::Instant::now();
        let lines = wrapped(&"m".repeat(letters), 88);
        // Counting the rest of the word for every line takes minutes.
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
        assert_eq!((lines.len(), lines.last().map(String::len)), (letters.div_ceil(88), Some(letters % 88)));
        assert_eq!(wrapped("\u{4e00}\u{4e00}\u{4e00}", 3), ["\u{4e00}\u{4e00}", "\u{4e00}"], "a wide letter is not cut");
    }

    #[test]
    fn a_record_is_found_again_when_its_kind_has_come_to_stand_in_groups() -> Result<()> {
        let of = |asked| -> Result<Atlas> {
            let catalog = catalog("one", asked, 1);
            atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])
        };
        let (few, many) = (of(24)?, of(25)?);
        let record = Stop::Record { kind: RecordKind::Capability, id: "part.ask3".to_owned() };
        let of_chip = Stop::Chip { route: "lab".to_owned(), target: "one".to_owned() };
        let group = Stop::Kind { kind: RecordKind::Capability, group: "capability".to_owned() };
        let mut stops = vec![of_chip.clone(), record.clone()];
        few.trim(MCU, &mut stops);
        assert_eq!(stops.len(), 2);
        many.trim(MCU, &mut stops);
        assert_eq!(stops, [of_chip, group, record]);
        Ok(())
    }

    #[test]
    fn long_words_and_ids_from_elsewhere_do_no_harm() -> Result<()> {
        assert_eq!(wrapped("one two  three\n\nfour", 7), ["one two", "three", "", "four"]);
        assert_eq!(wrapped("abcdefgh ij", 3), ["abc", "def", "gh", "ij"]);
        assert!(wrapped(" ", 3).is_empty());
        let mut catalog = catalog("one", 0, 0);
        let odd = record(RecordKind::Resource, "a\u{1f}b", "x\u{1e}y");
        catalog.records.push(Record { summary: "word ".repeat(9000), ..odd });
        let atlas = atlas(&[chip(&catalog, &[MCU], done(&catalog, false))])?;
        let layer = below(MCU, &of_target(&catalog));
        walk(&atlas, &layer)?;
        let odd = below(&layer, &Stop::Record { kind: RecordKind::Resource, id: "part.x\u{fffd}y".to_owned() });
        let shown = sheet(&atlas, &odd)?;
        assert_eq!(shown.body.as_ref().map(|body| body.rows.len()), Some(400));
        assert!(shown.left_out.iter().any(|text| text.ends_with("lines more")), "{:?}", shown.left_out);
        Ok(())
    }
}
