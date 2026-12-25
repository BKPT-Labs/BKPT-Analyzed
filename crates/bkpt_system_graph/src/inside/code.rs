// SPDX-License-Identifier: GPL-3.0-or-later
//! What the linked files declare and what refers to what in them, as the
//! code index read it from their text, and the layers that show it. The
//! index follows no pointer and expands no macro, so a call it found is a
//! possible call and never more than that.

use super::{Fact, Line, Place, Sheet, SheetCard, SheetLink, State, Stop, below, comparable, file_name, parse};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
};

/// A layer with more declarations than this shows the rest by their lines.
const MOST_CARDS: usize = 64;
/// How many such parts a layer has at most.
const MOST_PARTS: usize = 16;
/// A file with more constants and macros than this shows one card for them.
const MOST_LOOSE: usize = 8;
/// How many fields, constants and the like the detail pane lists of a card.
const MOST_LISTED: usize = 40;
/// The part of a file that holds its constants and macros.
const CONSTANTS: &str = "constants";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Function,
    Method,
    Struct,
    Class,
    Union,
    Enum,
    Typedef,
    TypeAlias,
    Trait,
    Module,
    Namespace,
    Constant,
    Static,
    Variable,
    Macro,
    Field,
    Variant,
}

impl Kind {
    /// What one is called, and several.
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Function => ("function", "functions"),
            Self::Method => ("method", "methods"),
            Self::Struct => ("struct", "structs"),
            Self::Class => ("class", "classes"),
            Self::Union => ("union", "unions"),
            Self::Enum => ("enum", "enums"),
            Self::Typedef => ("typedef", "typedefs"),
            Self::TypeAlias => ("type alias", "type aliases"),
            Self::Trait => ("trait", "traits"),
            Self::Module => ("module", "modules"),
            Self::Namespace => ("namespace", "namespaces"),
            Self::Constant => ("constant", "constants"),
            Self::Static => ("static", "statics"),
            Self::Variable => ("variable", "variables"),
            Self::Macro => ("macro", "macros"),
            Self::Field => ("field", "fields"),
            Self::Variant => ("variant", "variants"),
        }
    }

    fn callable(self) -> bool {
        matches!(self, Self::Function | Self::Method)
    }

    /// Whether it gets a card of its own. The rest are listed on the card
    /// of what holds them.
    fn shown(self) -> bool {
        !matches!(self, Self::Constant | Self::Static | Self::Variable | Self::Macro | Self::Field | Self::Variant)
    }

    fn is_type(self) -> bool {
        self.shown() && !self.callable() && !matches!(self, Self::Module | Self::Namespace)
    }
}

/// "12 functions, 3 structs", the most first.
fn kinds(kinds: impl Iterator<Item = Kind>) -> String {
    let mut counts: BTreeMap<Kind, usize> = BTreeMap::new();
    for kind in kinds {
        *counts.entry(kind).or_default() += 1;
    }
    let mut counts: Vec<(Kind, usize)> = counts.into_iter().collect();
    counts.sort_by_key(|(_, count)| Reverse(*count));
    let counts = counts.into_iter().map(|(kind, count)| {
        let (one, many) = kind.words();
        format!("{count} {}", if count == 1 { one } else { many })
    });
    counts.collect::<Vec<_>>().join(", ")
}

pub(super) fn declarations(count: usize) -> String {
    if count == 1 { "1 declaration".to_owned() } else { format!("{count} declarations") }
}

#[derive(Clone, Debug)]
pub struct Declaration {
    pub id: String,
    /// Qualified by what holds it, with `::` between.
    pub name: String,
    pub kind: Kind,
    /// From the project folder, with `/`.
    pub path: String,
    /// Counted from one, both included.
    pub first_line: u32,
    pub last_line: u32,
    /// Its first line in the file, or empty where that could not be read.
    pub signature: String,
    /// Calls in it whose target the index does not know.
    pub unresolved: u32,
    /// Calls in it through a value.
    pub indirect: u32,
}

impl Declaration {
    fn lines(&self) -> String {
        lines(self.first_line, self.last_line)
    }

    fn inside(&self, name: &str) -> bool {
        self.name.strip_prefix(name).is_some_and(|rest| rest.starts_with("::"))
    }

    /// Whether `inner` lies in it, by its lines. Two on the same lines are
    /// told apart by their names.
    fn holds(&self, inner: &Self) -> bool {
        self.first_line <= inner.first_line
            && inner.last_line <= self.last_line
            && ((self.first_line, self.last_line) != (inner.first_line, inner.last_line) || inner.inside(&self.name))
    }
}

fn lines(first: u32, last: u32) -> String {
    if first == last { format!("line {first}") } else { format!("lines {first} to {last}") }
}

/// One declaration names another, however often.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Relation {
    pub from: u32,
    pub to: u32,
    pub call: bool,
}

/// How many declarations of one side name how many of the other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Count {
    calls: usize,
    uses: usize,
}

impl Count {
    pub(super) fn of_calls(calls: usize) -> Self {
        Self { calls, uses: 0 }
    }

    pub(super) fn add(&mut self, call: bool) {
        if call {
            self.calls += 1;
        } else {
            self.uses += 1;
        }
    }

    pub(super) fn words(self) -> String {
        let of = |count: usize, one: &str, many: &str| match count {
            0 => None,
            1 => Some(format!("1 {one}")),
            count => Some(format!("{count} {many}")),
        };
        let parts = [of(self.calls, "possible call", "possible calls"), of(self.uses, "use", "uses")];
        parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
    }

    pub(super) fn link(self, from: usize, to: usize) -> SheetLink {
        SheetLink { from, to, labels: vec![self.words()], count: 1, dashed: self.calls == 0, line: if self.calls + self.uses == 1 { Line::Plain } else { Line::Labelled } }
    }
}

/// How the index is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Nothing asked for it yet.
    #[default]
    Idle,
    Indexing,
    Ready,
    /// Why there is none, or why it follows the files no more.
    Failed(String),
}

/// Everything the index says of one revision of the files.
#[derive(Debug, Default)]
pub struct Code {
    declarations: Vec<Declaration>,
    /// What each lies in, in its file.
    parents: Vec<Option<u32>>,
    /// The same the other way, sorted.
    inner: Vec<(u32, u32)>,
    /// What each file declares, from its first line down.
    files: HashMap<String, Vec<u32>>,
    /// By `from`, and by `to`.
    outward: Vec<Relation>,
    inward: Vec<Relation>,
    /// The files the index could not take, and why.
    omitted: HashMap<String, String>,
    /// What to know of the index as a whole.
    notes: Vec<String>,
}

/// The folders that hold `files`, none inside another. More than `most` of
/// them give way to the folders around them, and then the answer says so.
pub fn roots<'a>(files: impl Iterator<Item = &'a str>, most: usize) -> (BTreeSet<String>, bool) {
    fn folder(path: &str) -> &str {
        path.rsplit_once('/').map_or(".", |(folder, _)| folder)
    }
    let mut folders: BTreeSet<&str> = files.map(folder).collect();
    let mut widened = false;
    loop {
        if folders.contains(".") {
            folders = BTreeSet::from(["."]);
        }
        let around = |path: &&str| path.match_indices('/').filter_map(|(at, _)| path.get(..at)).any(|outer| folders.contains(outer));
        let outermost: BTreeSet<&str> = folders.iter().copied().filter(|path| !around(path)).collect();
        if outermost.len() <= most.max(1) {
            return (outermost.into_iter().map(str::to_owned).collect(), widened);
        }
        widened = true;
        let depth = |path: &str| path.matches('/').count();
        let deepest = outermost.iter().map(|path| depth(path)).max().unwrap_or_default();
        folders = outermost.into_iter().map(|path| if depth(path) == deepest { folder(path) } else { path }).collect();
    }
}

impl Code {
    pub fn new(declarations: Vec<Declaration>, mut relations: Vec<Relation>, omitted: HashMap<String, String>) -> Self {
        let mut files: HashMap<String, Vec<u32>> = HashMap::new();
        for (at, declared) in (0..).zip(&declarations) {
            files.entry(comparable(&declared.path)).or_default().push(at);
        }
        let get = |at: &u32| declarations.get(*at as usize);
        let mut parents = vec![None; declarations.len()];
        for listed in files.values_mut() {
            listed.sort_by_key(|at| get(at).map(|declared| (declared.first_line, Reverse(declared.last_line), declared.name.len())));
            let mut around: Vec<u32> = Vec::new();
            let mut types: HashMap<&str, u32> = HashMap::new();
            for at in listed.iter() {
                let Some(declared) = get(at) else { continue };
                while around.last().and_then(get).is_some_and(|outer| !outer.holds(declared)) {
                    around.pop();
                }
                if let Some(parent) = parents.get_mut(*at as usize) {
                    *parent = around.last().copied();
                }
                // One inside a function is part of its text, and nothing
                // outside of that function belongs to it.
                if declared.kind.is_type() && !around.iter().filter_map(get).any(|outer| outer.kind.callable()) {
                    types.entry(&declared.name).or_insert(*at);
                }
                if declared.kind.shown() {
                    around.push(*at);
                }
            }
            // A method is written outside its type in some languages, and
            // belongs to it all the same.
            for at in listed.iter() {
                let method = get(at).filter(|declared| declared.kind == Kind::Method);
                let owner = method.and_then(|declared| types.get(declared.name.rsplit_once("::")?.0));
                if let (Some(owner), Some(parent)) = (owner, parents.get_mut(*at as usize)) {
                    *parent = Some(*owner);
                }
            }
        }
        let mut inner: Vec<(u32, u32)> = (0..).zip(&parents).filter_map(|(at, parent)| Some(((*parent)?, at))).collect();
        inner.sort_unstable();
        // A call names its target too: it is no use of it besides.
        relations.retain(|relation| relation.from.max(relation.to) < declarations.len() as u32 && (relation.call || relation.from != relation.to));
        relations.sort_unstable_by_key(|relation| (relation.from, relation.to, !relation.call));
        relations.dedup_by_key(|relation| (relation.from, relation.to));
        let mut inward = relations.clone();
        inward.sort_unstable_by_key(|relation| (relation.to, relation.from));
        let omitted = omitted.into_iter().map(|(path, reason)| (comparable(&path), reason)).collect();
        Self { declarations, parents, inner, files, outward: relations, inward, omitted, notes: Vec::new() }
    }

    pub fn with_notes(self, notes: Vec<String>) -> Self {
        Self { notes, ..self }
    }

    pub(super) fn notes(&self) -> &[String] {
        &self.notes
    }

    pub fn get(&self, at: u32) -> Option<&Declaration> {
        self.declarations.get(at as usize)
    }

    /// What `path` declares, from its first line down.
    pub(super) fn of_file(&self, path: &str) -> &[u32] {
        self.files.get(&comparable(path)).map_or(&[], Vec::as_slice)
    }

    pub(super) fn omitted(&self, path: &str) -> Option<&str> {
        self.omitted.get(&comparable(path)).map(String::as_str)
    }

    fn parent(&self, at: u32) -> Option<u32> {
        self.parents.get(at as usize).copied().flatten()
    }

    fn inner(&self, at: u32) -> impl Iterator<Item = u32> + '_ {
        let from = self.inner.partition_point(|(outer, _)| *outer < at);
        self.inner.iter().skip(from).take_while(move |(outer, _)| *outer == at).map(|(_, inner)| *inner)
    }

    /// `at` and everything that lies in it, however deep.
    fn whole(&self, at: u32) -> Vec<u32> {
        let mut all = vec![at];
        let mut next = 0;
        while let Some(at) = all.get(next).copied() {
            all.extend(self.inner(at));
            next += 1;
        }
        all
    }

    pub(super) fn outward(&self, at: u32) -> impl Iterator<Item = Relation> + '_ {
        let from = self.outward.partition_point(|relation| relation.from < at);
        self.outward.iter().skip(from).take_while(move |relation| relation.from == at).copied()
    }

    fn inward(&self, at: u32) -> impl Iterator<Item = Relation> + '_ {
        let from = self.inward.partition_point(|relation| relation.to < at);
        self.inward.iter().skip(from).take_while(move |relation| relation.to == at).copied()
    }

    fn same_file(&self, relation: Relation) -> bool {
        let path = |at: u32| self.get(at).map(|declared| declared.path.as_str());
        path(relation.from) == path(relation.to)
    }

    /// Whether it has a card: what lies in a function is part of its text.
    pub(super) fn has_card(&self, at: u32) -> bool {
        let around = std::iter::successors(self.parent(at), |at| self.parent(*at));
        let kind = |at: u32| self.get(at).map(|declared| declared.kind);
        kind(at).is_some_and(Kind::shown) && !around.into_iter().filter_map(kind).any(Kind::callable)
    }

    /// How many declarations a file has, apart from what is part of a type.
    pub(super) fn declared(&self, path: &str) -> usize {
        self.counted(self.of_file(path)).count()
    }

    pub(super) fn kinds(&self, path: &str) -> String {
        kinds(self.counted(self.of_file(path)))
    }

    fn counted<'a>(&'a self, listed: &'a [u32]) -> impl Iterator<Item = Kind> + 'a {
        listed.iter().filter_map(|at| self.get(*at)).map(|declared| declared.kind).filter(|kind| !matches!(kind, Kind::Field | Kind::Variant))
    }

    /// What a file declares outside of everything that has no card.
    pub(super) fn loose(&self, path: &str) -> Vec<Fact> {
        self.listed(self.of_file(path).iter().copied().filter(|at| self.parent(*at).is_none()))
    }

    /// The declaration of `path` a link names, the one nearest to `line`
    /// where several have the name.
    pub(super) fn named(&self, path: &str, name: &str, line: Option<u64>) -> Option<u32> {
        let named = self.of_file(path).iter().filter(|at| {
            self.get(**at).is_some_and(|declared| {
                declared.name == name || declared.name.strip_suffix(name).is_some_and(|before| before.ends_with("::"))
            })
        });
        let line = line.unwrap_or(1);
        named.copied().min_by_key(|at| self.get(*at).map(|declared| (declared.name != name, line.abs_diff(declared.first_line.into()))))
    }

    /// The calls in `listed` that lead nowhere the index knows.
    pub(super) fn unknown(&self, listed: impl Iterator<Item = u32>) -> Option<String> {
        let (unresolved, indirect) = listed.filter_map(|at| self.get(at)).fold((0u64, 0u64), |(unresolved, indirect), declared| {
            (unresolved + u64::from(declared.unresolved), indirect + u64::from(declared.indirect))
        });
        (unresolved + indirect > 0).then(|| format!("Calls with no known target: {unresolved} not resolved, {indirect} indirect"))
    }

    /// The name it has beside others of its layer.
    fn title(&self, at: u32) -> String {
        let Some(declared) = self.get(at) else { return String::new() };
        let owner = self.parent(at).and_then(|outer| self.get(outer));
        if let Some(rest) = owner.and_then(|owner| declared.name.strip_prefix(owner.name.as_str())?.strip_prefix("::")) {
            return rest.to_owned();
        }
        let (before, last) = declared.name.rsplit_once("::").unwrap_or(("", &declared.name));
        match before.rsplit("::").next().filter(|owner| declared.kind == Kind::Method && !owner.is_empty()) {
            Some(owner) => format!("{owner}::{last}"),
            None => last.to_owned(),
        }
    }

    /// What to know of it in one line: how it is written, and how much of
    /// what is in it and refers to it.
    fn about(&self, at: u32) -> String {
        let Some(declared) = self.get(at) else { return String::new() };
        let mut counts = Vec::new();
        let held = kinds(self.inner(at).filter_map(|inner| self.get(inner)).map(|inner| inner.kind));
        if !held.is_empty() {
            counts.push(held);
        }
        let (calls, uses): (Vec<Relation>, Vec<Relation>) = self.inward(at).filter(|relation| relation.from != at).partition(|relation| relation.call);
        if declared.kind.callable() {
            counts.push(format!("possible callers: {}", calls.len()));
            counts.push(format!("possible calls: {}", self.outward(at).filter(|relation| relation.call && relation.to != at).count()));
        }
        if !uses.is_empty() {
            counts.push(format!("other uses: {}", uses.len()));
        }
        [declared.signature.as_str(), &counts.join(", ")].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" \u{b7} ")
    }

    /// The fields, constants and the like among `listed`, one a line.
    fn listed(&self, listed: impl Iterator<Item = u32>) -> Vec<Fact> {
        let parts: Vec<(u32, &Declaration)> =
            listed.filter_map(|at| Some((at, self.get(at)?))).filter(|(_, declared)| !declared.kind.shown()).collect();
        let more = parts.len().saturating_sub(MOST_LISTED);
        let mut facts: Vec<Fact> = parts
            .iter()
            .take(MOST_LISTED)
            .map(|(at, declared)| Fact {
                text: self.title(*at),
                note: format!("{}, {}", declared.kind.words().0, declared.lines()),
                ..Fact::default()
            })
            .collect();
        if more > 0 {
            facts.push(Fact { text: format!("and {more} more"), ..Fact::default() });
        }
        facts
    }
}

/// What the links file says of a declaration.
pub(super) struct Marked {
    pub(super) state: State,
    pub(super) facts: Vec<Fact>,
}

/// Makes the layers of declarations.
pub(super) struct Layering<'a> {
    pub(super) code: &'a Code,
    pub(super) marked: &'a HashMap<u32, Marked>,
    pub(super) made: &'a mut HashMap<String, Sheet>,
    /// The card of each declaration that got one.
    pub(super) placed: HashMap<u32, String>,
}

impl Layering<'_> {
    /// The layer `key` of a file: `named` are cards for what its links name
    /// and the index does not have.
    pub(super) fn file(&mut self, key: &str, path: &str, named: Vec<SheetCard>) {
        let code = self.code;
        let outer: Vec<u32> = code.of_file(path).iter().copied().filter(|at| code.parent(*at).is_none()).collect();
        let (cards, loose): (Vec<u32>, Vec<u32>) = outer.into_iter().partition(|at| code.has_card(*at));
        let mut sheet = Sheet { title: file_name(path).to_owned(), note: code.kinds(path), cards: named, ..Sheet::default() };
        let mut slots = HashMap::new();
        if loose.len() > MOST_LOOSE {
            slots.extend(loose.iter().map(|at| (*at, sheet.cards.len())));
            sheet.cards.push(self.constants(path, &loose));
        }
        self.layer(key, sheet, slots, &cards);
    }

    fn constants(&self, path: &str, loose: &[u32]) -> SheetCard {
        let first = loose.first().and_then(|at| self.code.get(*at));
        let kinds = kinds(loose.iter().filter_map(|at| self.code.get(*at)).map(|declared| declared.kind));
        SheetCard {
            meta: kinds.clone(),
            about: kinds,
            place: first.map(|first| Place { path: path.to_owned(), line: Some(first.first_line.into()), symbol: None }),
            facts: self.code.listed(loose.iter().copied()),
            ..SheetCard::named(Stop::Part { name: CONSTANTS.to_owned() }, "Constants and macros".to_owned())
        }
    }

    /// Finishes `sheet`, which has cards already for the declarations in
    /// `slots`, with the cards of `shown` and what joins them, and makes the
    /// layers below it.
    fn layer(&mut self, key: &str, mut sheet: Sheet, mut slots: HashMap<u32, usize>, shown: &[u32]) {
        let room = MOST_CARDS.saturating_sub(sheet.cards.len());
        let room = if shown.len() <= room { room } else { room.saturating_sub(MOST_PARTS) };
        let (shown, rest) = shown.split_at_checked(room).unwrap_or((shown, &[]));
        for at in shown {
            slots.extend(self.code.whole(*at).into_iter().map(|inner| (inner, sheet.cards.len())));
            let card = self.card(key, *at);
            sheet.cards.push(card);
        }
        for (index, part) in rest.chunks(rest.len().div_ceil(MOST_PARTS).max(MOST_CARDS)).enumerate() {
            let ends = || part.iter().filter_map(|at| self.code.get(*at));
            let (first, last) = (ends().map(|declared| declared.first_line).min(), ends().map(|declared| declared.last_line).max());
            let title = lines(first.unwrap_or(1), last.unwrap_or(1));
            let stop = Stop::Part { name: (index + 1).to_string() };
            let below = below(key, &stop);
            if parse(&below).is_none() {
                sheet.left_out.push(format!("{} at {title}: this is the last layer", declarations(part.len())));
                continue;
            }
            for at in part {
                slots.extend(self.code.whole(*at).into_iter().map(|inner| (inner, sheet.cards.len())));
            }
            let kinds = kinds(ends().map(|declared| declared.kind));
            let place = part.first().and_then(|at| self.code.get(*at)).map(|declared| Place { path: declared.path.clone(), line: Some(declared.first_line.into()), symbol: None });
            sheet.cards.push(SheetCard {
                meta: declarations(part.len()),
                about: kinds.clone(),
                has_inside: true,
                place,
                ..SheetCard::named(stop, title.clone())
            });
            self.layer(&below, Sheet { title, note: kinds, ..Sheet::default() }, HashMap::new(), part);
        }
        let mut pairs: BTreeMap<(usize, usize), Count> = BTreeMap::new();
        let mut again: BTreeSet<usize> = BTreeSet::new();
        let mut leaving = Count::default();
        for (at, slot) in &slots {
            for relation in self.code.outward(*at) {
                match slots.get(&relation.to) {
                    Some(to) if to != slot => pairs.entry((*slot, *to)).or_default().add(relation.call),
                    Some(_) if relation.from == relation.to => {
                        again.insert(*slot);
                    }
                    Some(_) => {}
                    // A macro of the file itself is not outside.
                    None if self.code.same_file(relation) && !self.code.has_card(relation.to) => {}
                    None => leaving.add(relation.call),
                }
            }
        }
        sheet.links.extend(pairs.into_iter().map(|((from, to), count)| count.link(from, to)));
        sheet.loops.extend(again.into_iter().map(|slot| (slot, "may call itself".to_owned())));
        if leaving.calls > 0 {
            sheet.left_out.push(format!("{} to outside this layer", Count::of_calls(leaving.calls).words()));
        }
        sheet.thin();
        sheet.left_out.extend(self.code.unknown(slots.keys().copied()));
        self.made.insert(key.to_owned(), sheet);
    }

    /// The card of a declaration in the layer `layer`, and the layer below
    /// it when it holds others with a card.
    fn card(&mut self, layer: &str, at: u32) -> SheetCard {
        let code = self.code;
        let Some(declared) = code.get(at) else {
            return SheetCard::named(Stop::Part { name: at.to_string() }, String::new());
        };
        let stop = Stop::Symbol { path: declared.path.clone(), id: declared.id.clone() };
        let below = below(layer, &stop);
        self.placed.insert(at, below.clone());
        let held: Vec<u32> = code.inner(at).filter(|inner| code.has_card(*inner)).collect();
        let has_inside = !held.is_empty() && !declared.kind.callable() && parse(&below).is_some();
        if has_inside {
            let note = kinds(code.inner(at).filter_map(|inner| code.get(inner)).map(|inner| inner.kind));
            self.layer(&below, Sheet { title: code.title(at), note, ..Sheet::default() }, HashMap::new(), &held);
        }
        let line = |text: String| Fact { text, ..Fact::default() };
        let mut facts: Vec<Fact> = Vec::new();
        if !declared.signature.is_empty() {
            facts.push(line(declared.signature.clone()));
        }
        facts.push(Fact { text: declared.path.clone(), note: declared.lines(), ..Fact::default() });
        let marked = self.marked.get(&at);
        facts.extend(marked.into_iter().flat_map(|marked| marked.facts.iter().cloned()));
        if declared.kind.callable() {
            let (callers, calls) = (code.inward(at).filter(|relation| relation.call), code.outward(at).filter(|relation| relation.call));
            facts.push(Fact { text: "Possible callers".to_owned(), note: callers.count().to_string(), ..Fact::default() });
            facts.push(Fact { text: "Possible calls".to_owned(), note: calls.count().to_string(), ..Fact::default() });
        }
        facts.extend(code.unknown(code.whole(at).into_iter()).map(line));
        facts.extend(code.listed(code.inner(at)));
        SheetCard {
            stop,
            title: code.title(at),
            meta: declared.lines(),
            tag: declared.kind.words().0.to_owned(),
            band: None,
            about: code.about(at),
            state: marked.map(|marked| marked.state).unwrap_or(State::Plain),
            mark: if marked.is_some() { "Linked".to_owned() } else { String::new() },
            ghost: false,
            has_inside,
            leads: None,
            place: Some(Place { path: declared.path.clone(), line: Some(declared.first_line.into()), symbol: Some(declared.name.clone()) }),
            facts,
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{Atlas, key};
    use super::*;
    use anyhow::{Context as _, Result};

    pub(in super::super) fn declared(kind: Kind, path: &str, name: &str, (first_line, last_line): (u32, u32)) -> Declaration {
        Declaration {
            id: format!("{path}::{name}#{first_line}"),
            name: name.to_owned(),
            kind,
            path: path.to_owned(),
            first_line,
            last_line,
            signature: format!("{name} {{"),
            unresolved: 0,
            indirect: 0,
        }
    }

    pub(in super::super) fn call(from: u32, to: u32) -> Relation {
        Relation { from, to, call: true }
    }

    /// The layers of the one file `code` is of, from the file down.
    fn atlas(code: &Code, path: &str) -> Atlas {
        let mut made = HashMap::new();
        let marked = HashMap::new();
        Layering { code, marked: &marked, made: &mut made, placed: HashMap::new() }.file(&file(path), path, Vec::new());
        Atlas::new(HashMap::new(), made)
    }

    fn file(path: &str) -> String {
        key("root/a", &[Stop::File { path: path.to_owned() }])
    }

    fn titles(sheet: &Sheet) -> Vec<&str> {
        sheet.cards.iter().map(|card| card.title.as_str()).collect()
    }

    fn joined(sheet: &Sheet) -> Vec<(&str, &str, &str)> {
        let title = |slot: usize| sheet.cards.get(slot).map_or("", |card| card.title.as_str());
        sheet.links.iter().map(|link| (title(link.from), title(link.to), link.labels.first().map_or("", String::as_str))).collect()
    }

    #[test]
    fn a_declaration_lies_in_what_holds_it_by_its_lines_or_by_its_name() -> Result<()> {
        let of = |kind, name, lines| declared(kind, "a.rs", name, lines);
        let code = Code::new(
            vec![
                of(Kind::Method, "Port::aim", (30, 40)),
                of(Kind::Function, "tests::aims", (60, 70)),
                of(Kind::Struct, "Port", (10, 12)),
                of(Kind::Field, "Port::at", (11, 11)),
                of(Kind::Module, "tests", (50, 90)),
                of(Kind::Struct, "Local", (31, 32)),
                of(Kind::Method, "Local::go", (33, 34)),
                of(Kind::Constant, "SIZE", (1, 1)),
                of(Kind::Method, "Away::go", (95, 99)),
                of(Kind::Typedef, "Pair::first", (100, 100)),
                of(Kind::Struct, "Pair", (100, 100)),
            ],
            Vec::new(),
            HashMap::new(),
        );
        let atlas = atlas(&code, "A.rs".to_lowercase().as_str());
        let sheet = atlas.sheet(&file("a.rs")).context("the file")?;
        assert_eq!(titles(sheet), ["Port", "tests", "Away::go", "Pair"], "from the first line down");
        let port = sheet.cards.first().context("a type")?;
        assert!(port.has_inside && port.about.ends_with("1 method, 1 field"), "{}", port.about);
        let inside = atlas.sheet(&below(&file("a.rs"), &port.stop)).context("the type")?;
        assert_eq!(titles(inside), ["aim"], "what lies in the method is part of its text");
        assert_eq!(code.declared("a.rs"), 10);
        assert_eq!(code.named("a.rs", "aim", None).and_then(|at| code.get(at)).map(|found| found.first_line), Some(30));
        assert_eq!(code.named("a.rs", "im", None), None);
        Ok(())
    }

    #[test]
    fn the_folders_to_index_hold_every_file_and_none_lies_in_another() {
        let of = |files: &[&str], most: usize| {
            let (folders, widened) = roots(files.iter().copied(), most);
            (folders.into_iter().collect::<Vec<_>>().join(" "), widened)
        };
        let files = ["src/arm/a.c", "src/b.c", "src/arm/c.c", "srcs/d.c", "lib/e/f.c"];
        assert_eq!(of(&files, 256), ("lib/e src srcs".to_owned(), false));
        assert_eq!(of(&[], 256), (String::new(), false));
        assert_eq!(of(&["main.c", "src/b.c"], 256), (".".to_owned(), false));
        let many: Vec<String> = (0..300).map(|at| format!("part{}/unit{at}/a.c", at % 3)).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(of(&many, 256), ("part0 part1 part2".to_owned(), true));
        assert_eq!(of(&many, 2), (".".to_owned(), true));
    }

    #[test]
    fn a_call_counts_once_however_often_it_is_written() -> Result<()> {
        let names = ["run", "stop", "loop"];
        let mut all: Vec<Declaration> =
            (0..).zip(names).map(|(at, name)| declared(Kind::Function, "a.c", name, (at * 10 + 1, at * 10 + 9))).collect();
        all.push(declared(Kind::Function, "b.c", "send", (1, 9)));
        let used = Relation { from: 0, to: 1, call: false };
        let code = Code::new(all, vec![call(0, 1), used, call(0, 1), call(2, 2), call(1, 3), call(0, 3), call(0, 9)], HashMap::new());
        let atlas = atlas(&code, "a.c");
        let sheet = atlas.sheet(&file("a.c")).context("the file")?;
        assert_eq!(joined(sheet), [("run", "stop", "1 possible call")]);
        assert_eq!(sheet.loops, [(2, "may call itself".to_owned())]);
        assert_eq!(sheet.left_out, ["2 possible calls to outside this layer"]);
        Ok(())
    }

    #[test]
    fn what_is_too_much_for_a_layer_is_shown_by_its_lines() -> Result<()> {
        let mut all: Vec<Declaration> =
            (0..200).map(|at| declared(Kind::Function, "a.c", &format!("f{at:03}"), (at * 10 + 1, at * 10 + 9))).collect();
        all.extend((0..9).map(|at| declared(Kind::Macro, "a.c", &format!("M{at}"), (3000 + at, 3000 + at))));
        let code = Code::new(all, vec![call(0, 199), call(1, 199), call(198, 199)], HashMap::new());
        let atlas = atlas(&code, "a.c");
        let sheet = atlas.sheet(&file("a.c")).context("the file")?;
        let last = sheet.cards.last().context("the last part")?;
        assert!(sheet.cards.len() <= MOST_CARDS && titles(sheet).contains(&"Constants and macros"));
        assert_eq!((last.title.as_str(), last.meta.as_str(), last.has_inside), ("lines 1751 to 1999", "25 declarations", true));
        assert_eq!(joined(sheet).last(), Some(&("f001", "lines 1751 to 1999", "1 possible call")));
        let part = below(&file("a.c"), &last.stop);
        let inside = atlas.sheet(&part).context("the last part's layer")?;
        assert_eq!((inside.cards.len(), joined(inside)), (25, vec![("f198", "f199", "1 possible call")]));
        let every = sheet.cards.iter().filter(|card| matches!(card.stop, Stop::Symbol { .. })).count();
        let parts = sheet.cards.iter().filter_map(|card| atlas.sheet(&below(&file("a.c"), &card.stop))).map(|part| part.cards.len());
        assert_eq!(every + parts.sum::<usize>(), 200, "nothing is dropped");
        Ok(())
    }
}
