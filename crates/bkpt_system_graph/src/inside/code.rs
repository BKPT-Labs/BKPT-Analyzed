// SPDX-License-Identifier: GPL-3.0-or-later
//! What the linked files declare and what refers to what in them, as the
//! code index read it from their text, and the layers that show it. The
//! index follows no pointer and expands no macro, so a call it found is a
//! possible call and never more than that.

use super::{
    Beside, Block, Extract, Fact, Header, Line, Place, Sheet, SheetCard, SheetLink, Spelling, Stop, Text, below, file_name, parse,
};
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
/// More cards than this on one side of a text stand for the files they are in.
const MOST_BESIDE: usize = 8;
/// The parts of a text layer for the files past the most, on either side.
const MORE: [&str; 2] = ["more callers", "more calls"];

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

    /// Whether others lie in it that are more than a part of its text.
    fn holds(self) -> bool {
        self.shown() && !self.callable()
    }

    fn is_type(self) -> bool {
        self.holds() && !matches!(self, Self::Module | Self::Namespace)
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
    /// What tells its lines from others, where the file is still the one that
    /// was indexed.
    pub block: Option<Block>,
    /// Calls in it whose target the index does not know.
    pub unresolved: u32,
    /// Calls in it through a value.
    pub indirect: u32,
}

impl Declaration {
    fn lines(&self) -> String {
        lines(self.first_line, self.last_line)
    }

    /// What the text of others is found by that lie in it. `lines` are those
    /// of its file.
    pub fn header(&self, lines: &[&str]) -> Option<Header> {
        self.kind.holds().then(|| Header::of(lines, (self.first_line, self.last_line), &self.name))?
    }

    /// The line it starts at in the file `bytes` it was read from, unless it
    /// moved where it is not found.
    pub fn line_in(&self, bytes: &[u8]) -> Option<u32> {
        let lines = (self.first_line, self.last_line);
        match &self.block {
            Some(block) => Extract { path: String::new(), lines: Some((lines, Some(block.clone()))), around: None }.find(bytes).ok().map(|found| found.first_line()),
            // Nothing is kept of the lines of a file that no layer shows.
            None => {
                let text = String::from_utf8_lossy(bytes);
                Header::of(&text.lines().collect::<Vec<_>>(), lines, &self.name).map(|_| self.first_line)
            }
        }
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

pub(super) fn lines(first: u32, last: u32) -> String {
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
#[derive(Clone, Debug, Default)]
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
    spelling: Spelling,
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
    pub fn new(declarations: Vec<Declaration>, mut relations: Vec<Relation>, omitted: HashMap<String, String>, spelling: Spelling) -> Self {
        let mut files: HashMap<String, Vec<u32>> = HashMap::new();
        for (at, declared) in (0..).zip(&declarations) {
            files.entry(spelling.key(&declared.path)).or_default().push(at);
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
        let omitted = omitted.into_iter().map(|(path, reason)| (spelling.key(&path), reason)).collect();
        Self { declarations, parents, inner, files, outward: relations, inward, omitted, notes: Vec::new(), spelling }
    }

    pub fn with_notes(self, notes: Vec<String>) -> Self {
        Self { notes, ..self }
    }

    pub fn spelling(&self) -> Spelling {
        self.spelling
    }

    pub(super) fn notes(&self) -> &[String] {
        &self.notes
    }

    pub fn get(&self, at: u32) -> Option<&Declaration> {
        self.declarations.get(at as usize)
    }

    /// The innermost declaration of `path` that has the line in its text.
    pub(super) fn around(&self, path: &str, line: u32) -> Option<&Declaration> {
        let has = |declared: &&Declaration| declared.kind.shown() && (declared.first_line..=declared.last_line).contains(&line);
        self.of_file(path).iter().rev().filter_map(|at| self.get(*at)).find(has)
    }

    /// The declaration of `path` with this id.
    pub(super) fn find(&self, path: &str, id: &str) -> Option<u32> {
        self.of_file(path).iter().copied().find(|at| self.get(*at).is_some_and(|declared| declared.id == id))
    }

    /// What `path` declares, from its first line down.
    pub(super) fn of_file(&self, path: &str) -> &[u32] {
        self.files.get(&self.spelling.key(path)).map_or(&[], Vec::as_slice)
    }

    pub(super) fn omitted(&self, path: &str) -> Option<&str> {
        self.omitted.get(&self.spelling.key(path)).map(String::as_str)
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

    /// Whether the layer of a file has cards for what it declares.
    pub(super) fn has_cards(&self, path: &str) -> bool {
        let outer = || self.of_file(path).iter().filter(|at| self.parent(**at).is_none());
        outer().any(|at| self.has_card(*at)) || outer().count() > MOST_LOOSE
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

    /// Puts what may call the declaration `at`, or uses that type, on the left
    /// of its `text` and what it may call on the right, each a card that
    /// opens what `leads` finds for its path and id. Without `room` below the
    /// layer there are no cards.
    pub(super) fn beside(&self, at: u32, room: bool, leads: &dyn Fn(&str, Option<&str>) -> Option<String>, sheet: &mut Sheet, text: &mut Text) {
        let Some(declared) = self.get(at) else { return };
        let callable = declared.kind.callable();
        let own: BTreeSet<u32> = self.whole(at).into_iter().collect();
        // What lies in a function is part of its text and stands for it.
        let shown = |other: u32| std::iter::successors(Some(other), |at| self.parent(*at)).find(|at| self.has_card(*at)).unwrap_or(other);
        let into = own.iter().flat_map(|at| self.inward(*at)).filter(|relation| !own.contains(&relation.from));
        let (drawn, others): (Vec<Relation>, Vec<Relation>) = into.partition(|relation| relation.call == callable);
        let callers: BTreeSet<u32> = drawn.into_iter().map(|relation| shown(relation.from)).collect();
        let out = own.iter().flat_map(|at| self.outward(*at)).filter(|relation| !own.contains(&relation.to));
        let (calls, uses): (Vec<Relation>, Vec<Relation>) = out.partition(|relation| relation.call);
        let calls: BTreeSet<u32> = calls.into_iter().map(|relation| shown(relation.to)).collect();

        let words = if callable { ["Possible callers", "Possible calls"] } else { ["Used by", "Possible calls"] };
        if room {
            sheet.bands = words.map(str::to_owned).to_vec();
            let (sides, both) = self.sides(&callers, &calls);
            for (right, groups) in sides.into_iter().enumerate() {
                for group in groups {
                    let twice = right == 0 && both.contains(&group.stop());
                    text.beside.push(Beside { card: sheet.cards.len(), right: right == 1, inward: right == 0, outward: right == 1 || twice, dashed: false });
                    let said = if twice { "Possible caller, and possibly called".to_owned() } else { words.get(right).copied().unwrap_or_default().to_owned() };
                    sheet.cards.push(SheetCard { band: Some(right), ..self.group_card(group, said, leads) });
                }
            }
        } else if callers.len() + calls.len() > 0 {
            sheet.left_out.push(format!("{}: {}, {}: {}. This is the last layer", words[0], callers.len(), words[1], calls.len()));
        }
        if self.outward(at).any(|relation| relation.call && relation.to == at) {
            sheet.left_out.push("May call itself".to_owned());
        }
        for (count, of) in [(others.len(), "of it elsewhere"), (uses.len(), "of other declarations")] {
            let count = Count { calls: 0, uses: count }.words();
            if !count.is_empty() {
                sheet.left_out.push(format!("{count} {of}"));
            }
        }
        sheet.left_out.extend(self.unknown(own.iter().copied()));
    }

    /// The cards for `callers` and for `calls`, and the ones that both have.
    /// Those stand on the left only. Two cards of one file stand for other
    /// declarations of it, so both stay.
    fn sides(&self, callers: &BTreeSet<u32>, calls: &BTreeSet<u32>) -> ([Vec<Group<'_>>; 2], Vec<Stop>) {
        let [left, mut right] = [(callers, MORE[0]), (calls, MORE[1])].map(|(side, more)| self.groups(side, more));
        let stops: Vec<Stop> = left.iter().map(Group::stop).collect();
        let mut both = Vec::new();
        right.retain(|group| {
            let twice = matches!(group, Group::One(..)) && stops.contains(&group.stop());
            both.extend(twice.then(|| group.stop()));
            !twice
        });
        ([left, right], both)
    }

    fn groups(&self, side: &BTreeSet<u32>, more: &'static str) -> Vec<Group<'_>> {
        let mut files: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
        for at in side {
            if let Some(declared) = self.get(*at) {
                files.entry(&declared.path).or_default().push(*at);
            }
        }
        files.values_mut().for_each(|listed| listed.sort_by_key(|at| self.get(*at).map(|declared| declared.first_line)));
        if side.len() <= MOST_BESIDE {
            return files.into_values().flatten().filter_map(|at| Some(Group::One(at, self.get(at)?))).collect();
        }
        let mut files: Vec<(&str, Vec<u32>)> = files.into_iter().collect();
        files.sort_by_key(|(_, listed)| Reverse(listed.len()));
        let rest = if files.len() > MOST_BESIDE { files.split_off(MOST_BESIDE - 1) } else { Vec::new() };
        let groups = files.into_iter().map(|(path, listed)| Group::File(more, path, listed));
        groups.chain((!rest.is_empty()).then_some(Group::Rest(more, rest))).collect()
    }

    /// The card of what stands beside a text. `said` is what it is to it.
    fn group_card(&self, group: Group, said: String, leads: &dyn Fn(&str, Option<&str>) -> Option<String>) -> SheetCard {
        let stop = group.stop();
        let place = |declared: &Declaration| Place { path: declared.path.clone(), line: Some(declared.first_line.into()), symbol: Some(declared.name.clone()) };
        match group {
            Group::One(at, declared) => {
                let leads = leads(&declared.path, Some(&declared.id));
                let mut facts = vec![
                    Fact { text: said, ..Fact::default() },
                    Fact { text: declared.signature.clone(), ..Fact::default() },
                    Fact { text: declared.path.clone(), note: declared.lines(), ..Fact::default() },
                ];
                facts.retain(|fact| !fact.text.is_empty());
                if leads.is_none() {
                    facts.push(Fact { text: "It has no card in this graph".to_owned(), ..Fact::default() });
                }
                SheetCard {
                    meta: format!("{}, line {}", file_name(&declared.path), declared.first_line),
                    tag: declared.kind.words().0.to_owned(),
                    about: self.about(at),
                    leads,
                    place: Some(place(declared)),
                    facts,
                    ..SheetCard::named(stop, self.whole_title(declared))
                }
            }
            Group::File(_, path, listed) => {
                let listed = listed.iter().filter_map(|at| self.get(*at));
                let mut facts = vec![Fact { text: said, note: path.to_owned(), ..Fact::default() }];
                facts.extend(listed.map(|declared| Fact {
                    text: self.whole_title(declared),
                    note: declared.lines(),
                    opens: leads(path, Some(&declared.id)),
                    link: None,
                }));
                SheetCard {
                    meta: declarations(facts.len() - 1),
                    about: format!("{} in {path}", declarations(facts.len() - 1)),
                    leads: leads(path, None),
                    place: Some(Place { path: path.to_owned(), line: None, symbol: None }),
                    facts,
                    ..SheetCard::named(stop, file_name(path).to_owned())
                }
            }
            Group::Rest(_, files) => {
                let count = files.iter().map(|(_, listed)| listed.len()).sum();
                let of_file = files.iter().map(|(path, listed)| Fact {
                    text: (*path).to_owned(),
                    note: declarations(listed.len()),
                    opens: leads(path, None),
                    link: None,
                });
                SheetCard {
                    meta: declarations(count),
                    facts: std::iter::once(Fact { text: said, ..Fact::default() }).chain(of_file).collect(),
                    ..SheetCard::named(stop, format!("{} more files", files.len()))
                }
            }
        }
    }

    /// The name of a declaration away from what holds it: that is named too.
    fn whole_title(&self, declared: &Declaration) -> String {
        let (before, last) = declared.name.rsplit_once("::").unwrap_or(("", &declared.name));
        match before.rsplit("::").next().filter(|owner| !owner.is_empty()) {
            Some(owner) => format!("{owner}::{last}"),
            None => last.to_owned(),
        }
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

/// What one card beside a text stands for.
enum Group<'a> {
    One(u32, &'a Declaration),
    /// Those of a file on the side with this name.
    File(&'static str, &'a str, Vec<u32>),
    Rest(&'static str, Vec<(&'a str, Vec<u32>)>),
}

impl Group<'_> {
    fn stop(&self) -> Stop {
        match self {
            Self::One(_, declared) => Stop::Symbol { path: declared.path.clone(), id: declared.id.clone() },
            Self::File(side, path, _) => Stop::Part { name: format!("{side} in {path}") },
            Self::Rest(name, _) => Stop::Part { name: (*name).to_owned() },
        }
    }
}

/// Makes the layers of declarations.
pub(super) struct Layering<'a> {
    pub(super) code: &'a Code,
    pub(super) made: &'a mut HashMap<String, Sheet>,
}

impl Layering<'_> {
    /// The layer `key` of a file, and those below it.
    pub(super) fn file(&mut self, key: &str, path: &str) {
        let code = self.code;
        let outer: Vec<u32> = code.of_file(path).iter().copied().filter(|at| code.parent(*at).is_none()).collect();
        let (cards, loose): (Vec<u32>, Vec<u32>) = outer.into_iter().partition(|at| code.has_card(*at));
        // What the picture shows, as the layer of a diagram says it of its own.
        let functions = code.counted(code.of_file(path)).filter(|kind| kind.callable()).count();
        let picture = if functions > 1 { "calls between functions" } else { "declarations" };
        let mut sheet = Sheet { title: file_name(path).to_owned(), note: format!("{picture} \u{b7} {}", code.kinds(path)), ..Sheet::default() };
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
        if !shown.is_empty() && parse(&below(key, &Stop::Files)).is_none() {
            sheet.left_out.push("This is the last layer: its cards do not open".to_owned());
        }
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
        if declared.kind.callable() {
            let (callers, calls) = (code.inward(at).filter(|relation| relation.call), code.outward(at).filter(|relation| relation.call));
            facts.push(Fact { text: "Possible callers".to_owned(), note: callers.count().to_string(), ..Fact::default() });
            facts.push(Fact { text: "Possible calls".to_owned(), note: calls.count().to_string(), ..Fact::default() });
        }
        facts.extend(code.unknown(code.whole(at).into_iter()).map(line));
        facts.extend(code.listed(code.inner(at)));
        SheetCard {
            meta: declared.lines(),
            tag: declared.kind.words().0.to_owned(),
            about: code.about(at),
            has_inside,
            has_text: !has_inside && parse(&below).is_some(),
            place: Some(Place { path: declared.path.clone(), line: Some(declared.first_line.into()), symbol: Some(declared.name.clone()) }),
            facts,
            ..SheetCard::named(stop, code.title(at))
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{Atlas, Lines, key};
    use super::*;
    use anyhow::{Context as _, Result};
    use std::sync::Arc;

    pub(in super::super) fn declared(kind: Kind, path: &str, name: &str, (first_line, last_line): (u32, u32)) -> Declaration {
        Declaration {
            id: format!("{path}::{name}#{first_line}"),
            name: name.to_owned(),
            kind,
            path: path.to_owned(),
            first_line,
            last_line,
            signature: format!("{name} {{"),
            block: None,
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
        Layering { code, made: &mut made }.file(&file(path), path);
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
            Spelling::default(),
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
        let code = Code::new(all, vec![call(0, 1), used, call(0, 1), call(2, 2), call(1, 3), call(0, 3), call(0, 9)], HashMap::new(), Spelling::default());
        let atlas = atlas(&code, "a.c");
        let sheet = atlas.sheet(&file("a.c")).context("the file")?;
        assert_eq!(joined(sheet), [("run", "stop", "1 possible call")]);
        assert_eq!(sheet.loops, [(2, "may call itself".to_owned())]);
        assert_eq!(sheet.left_out, ["2 possible calls to outside this layer"]);
        Ok(())
    }

    /// The saved file `path`, the atlas of its layers, and the key of the card
    /// of its declaration `name`.
    fn written(path: &str, mut all: Vec<Declaration>, relations: Vec<Relation>) -> (String, Atlas) {
        let file_text: String = (1..=600).map(|line| format!("{path} {line}\n")).collect();
        let lines: Vec<&str> = file_text.lines().collect();
        let headers = all.iter().filter(|of| of.path == path).filter_map(|of| of.header(&lines)).collect();
        let lines = Lines::new(lines, headers);
        all.iter_mut().filter(|of| of.path == path).for_each(|of| of.block = lines.block((of.first_line, of.last_line)));
        let code = Code::new(all, relations, HashMap::new(), Spelling::default());
        let mut sheets = HashMap::new();
        Layering { code: &code, made: &mut sheets }.file(&file(path), path);
        let layers = super::super::Layers { sheets, ..Default::default() };
        (file_text, Atlas::of(layers, Some(Arc::new(code))))
    }

    fn read(atlas: &Atlas, key: &str, file_text: &str) -> Result<Arc<Sheet>> {
        let found = atlas.extract(key).context("something to read")?.find(file_text.as_bytes());
        Ok(atlas.read(key, found.map(|excerpt| (excerpt, Vec::new()))).context("a layer")?.1)
    }

    fn inside(atlas: &Atlas, layer: &str, title: &str) -> Result<String> {
        let sheet = atlas.sheet(layer).context("the layer")?;
        Ok(below(layer, &sheet.cards.iter().find(|card| card.title == title).context("its card")?.stop))
    }

    #[test]
    fn the_text_of_a_function_stands_between_what_may_call_it_and_what_it_may_call() -> Result<()> {
        let of = |kind, path, name, lines| declared(kind, path, name, lines);
        let all = vec![
            of(Kind::Function, "a.c", "run", (11, 19)),
            of(Kind::Function, "a.c", "stop", (31, 39)),
            of(Kind::Struct, "b.rs", "Port", (1, 90)),
            of(Kind::Method, "b.rs", "Port::aim", (2, 9)),
            of(Kind::Function, "a.c", "again", (51, 59)),
            of(Kind::Function, "a.c", "inner", (33, 34)),
            of(Kind::Struct, "a.c", "Pins", (61, 62)),
        ];
        let uses = |from, to| Relation { from, to, call: false };
        let relations = vec![call(0, 1), call(3, 1), call(3, 1), call(1, 1), call(1, 3), call(1, 4), call(5, 6), uses(1, 6), uses(4, 1)];
        let (text, atlas) = written("a.c", all, relations);
        let stop = inside(&atlas, &file("a.c"), "stop")?;
        assert!(atlas.holds(&stop) && atlas.sheet(&stop).is_none());
        let sheet = read(&atlas, &stop, &text)?;
        let body = sheet.body.as_ref().context("the text")?;
        assert_eq!((body.first_line, body.last_line(), sheet.note.as_str()), (31, 39, "function \u{b7} lines 31 to 39 \u{b7} a.c"));
        assert_eq!(body.rows.first().map(|row| row.text.as_str()), Some("a.c 31"));
        assert_eq!(sheet.place.as_ref().map(|place| (place.path.as_str(), place.line)), Some(("a.c", Some(31))));
        let sides: Vec<(&str, bool, bool, bool)> = body
            .beside
            .iter()
            .filter_map(|beside| Some((sheet.cards.get(beside.card)?.title.as_str(), beside.right, beside.inward, beside.outward)))
            .collect();
        assert_eq!(
            sides,
            [("run", false, true, false), ("Port::aim", false, true, true), ("again", true, false, true), ("Pins", true, false, true)],
            "one that both calls it and is called stands on the left alone"
        );
        let said = ["May call itself", "1 use of it elsewhere", "1 use of other declarations"];
        assert_eq!(sheet.left_out, said);
        let aim = sheet.cards.get(1).context("the method")?;
        assert_eq!((aim.leads.is_some(), aim.meta.as_str()), (false, "b.rs, line 2"), "its file is no card of a module here");
        assert_eq!(aim.place.as_ref().and_then(|place| place.line), Some(2));
        let run = sheet.cards.first().context("the function")?;
        assert_eq!((run.home("beside"), aim.home("beside")), (inside(&atlas, &file("a.c"), "run")?.as_str(), "beside"));
        Ok(())
    }

    #[test]
    fn a_text_layer_follows_its_declaration_and_never_shows_other_lines() -> Result<()> {
        let all = vec![declared(Kind::Function, "a.c", "run", (11, 19)), declared(Kind::Function, "a.c", "stop", (31, 39))];
        let (text, atlas) = written("a.c", all, vec![call(0, 1)]);
        let stop = inside(&atlas, &file("a.c"), "stop")?;
        let moved = read(&atlas, &stop, &format!("one\ntwo\n{text}"))?;
        assert_eq!(moved.body.as_ref().map(|body| (body.first_line, body.rows.len())), Some((33, 9)));
        assert_eq!(moved.place.as_ref().and_then(|place| place.line), Some(33));
        assert!(moved.note.contains("lines 33 to 41"), "{}", moved.note);
        let changed = read(&atlas, &stop, &text.replace("a.c 35", "other"))?;
        let body = changed.body.as_ref().context("a word on it")?;
        assert!(body.rows.is_empty() && body.instead.contains("moved or changed"), "{}", body.instead);
        assert_eq!(changed.place.as_ref().map(|place| place.line), Some(None), "the editor opens the file, not a wrong line");
        assert_eq!(body.beside.len(), 1, "who may call it is still known from the index");
        Ok(())
    }

    #[test]
    fn the_editor_opens_where_a_declaration_is_now() {
        let file_text: String = (1..=60).map(|line| format!("int f{line}(void);\n")).collect();
        let lines = Lines::new(file_text.lines().collect(), Default::default());
        let of = |block| Declaration { block, ..declared(Kind::Function, "a.c", "f31", (31, 33)) };
        let (kept, unkept) = (of(lines.block((31, 33))), of(None));
        let line = |file: &str| [&kept, &unkept].map(|declared| declared.line_in(file.as_bytes()));
        assert_eq!(line(&file_text), [Some(31), Some(31)]);
        let moved = format!("one\ntwo\nthree\nfour\nfive\nsix\n{file_text}");
        assert_eq!(line(&moved), [Some(37), None], "no line rather than a wrong one");
        assert_eq!(line(&file_text.replace("f32", "g")), [None, Some(31)]);
    }

    #[test]
    fn a_file_on_both_sides_of_a_function_keeps_a_card_on_each() -> Result<()> {
        let mut all = vec![declared(Kind::Function, "a.c", "stop", (31, 39))];
        for (file, name) in [("b.c", "in"), ("b.c", "out"), ("c.c", "in"), ("d.c", "out")] {
            let first = if name == "in" { 1 } else { 101 };
            all.extend((0..5).map(|at| declared(Kind::Function, file, &format!("{name}{at}"), (at * 10 + first, at * 10 + first + 8))));
        }
        let calls = all.iter().zip(0..).skip(1).map(|(declared, at)| if declared.name.starts_with("in") { call(at, 0) } else { call(0, at) });
        let relations = calls.collect();
        let (text, atlas) = written("a.c", all, relations);
        let stop = inside(&atlas, &file("a.c"), "stop")?;
        let sheet = read(&atlas, &stop, &text)?;
        let of_side = |right: usize| -> Vec<(&str, &str)> {
            sheet.cards.iter().filter(|card| card.band == Some(right)).map(|card| (card.title.as_str(), card.meta.as_str())).collect()
        };
        assert_eq!(of_side(0), [("b.c", "5 declarations"), ("c.c", "5 declarations")]);
        assert_eq!(of_side(1), [("b.c", "5 declarations"), ("d.c", "5 declarations")]);
        let keys: BTreeSet<String> = sheet.cards.iter().map(|card| below(&stop, &card.stop)).collect();
        assert_eq!(keys.len(), 4, "each its own card");
        Ok(())
    }

    #[test]
    fn many_callers_stand_for_their_files() -> Result<()> {
        let mut all = vec![declared(Kind::Function, "a.c", "stop", (31, 39))];
        for file in 0..12 {
            all.extend((0..=file % 3).map(|at| declared(Kind::Function, &format!("f{file:02}.c"), &format!("g{at}"), (at * 10 + 1, at * 10 + 9))));
        }
        let relations = (1..u32::try_from(all.len())?).map(|from| call(from, 0)).collect();
        let (text, atlas) = written("a.c", all, relations);
        let sheet = read(&atlas, &inside(&atlas, &file("a.c"), "stop")?, &text)?;
        assert_eq!(sheet.cards.len(), MOST_BESIDE);
        assert_eq!(sheet.cards.first().map(|card| (card.title.as_str(), card.meta.as_str())), Some(("f02.c", "3 declarations")));
        let rest = sheet.cards.last().context("the rest")?;
        assert_eq!((rest.title.as_str(), rest.meta.as_str(), rest.facts.len()), ("5 more files", "6 declarations", 6));
        let counted = |card: &SheetCard| card.meta.split(' ').next().and_then(|count| count.parse::<usize>().ok()).unwrap_or_default();
        assert_eq!(sheet.cards.iter().map(counted).sum::<usize>(), 24, "nobody is dropped");
        Ok(())
    }

    #[test]
    fn texts_stay_until_they_are_read_again_and_go_with_their_card() -> Result<()> {
        let of = |name: &str, first| declared(Kind::Function, "a.c", name, (first, first + 8));
        let (text, atlas) = written("a.c", vec![of("run", 11), of("stop", 31)], Vec::new());
        let (run, stop) = (inside(&atlas, &file("a.c"), "run")?, inside(&atlas, &file("a.c"), "stop")?);
        let made = |atlas: &Atlas, key: &str| -> Result<(String, super::super::Stamped)> {
            let found = atlas.extract(key).context("a text")?.find(text.as_bytes()).map(|excerpt| (excerpt, Vec::new()));
            Ok((key.to_owned(), atlas.read(key, found).context("a layer")?))
        };
        assert_eq!(atlas.stamp(&run), 0, "not read yet");
        let both = atlas.with_texts([made(&atlas, &run)?, made(&atlas, &stop)?], |_| true);
        assert!(both.sheet(&run).is_some() && both.stamp(&run) != 0 && both.known().ptr_eq(&atlas.known()));
        let one = both.with_texts([], |key| key == run);
        assert!(one.sheet(&run).is_some() && one.sheet(&stop).is_none() && one.holds(&stop));
        let (_, without_run) = written("a.c", vec![of("stop", 31)], Vec::new());
        let next = without_run.after(&both);
        assert!(next.sheet(&run).is_none() && !next.holds(&run) && next.sheet(&stop).is_some());
        assert_eq!(next.stamp(&stop), both.stamp(&stop));
        for (atlas, open) in [(&atlas, 2), (&both, 2), (&next, 1)] {
            let mut stops = parse(&run).context("a key")?.1;
            atlas.trim("root/a", &mut stops);
            assert_eq!(stops.len(), open, "open until its card is gone, whether its text is read or not");
        }
        Ok(())
    }

    #[test]
    fn the_last_layer_says_that_its_cards_do_not_open() -> Result<()> {
        let deep = super::super::DEEPEST;
        let all = (0..deep).map(|at| {
            let name = (0..=at).map(|at| format!("n{at}")).collect::<Vec<_>>().join("::");
            let at = u32::try_from(at).unwrap_or_default();
            declared(Kind::Module, "a.rs", &name, (at + 1, 100 - at))
        });
        let code = Code::new(all.collect(), Vec::new(), HashMap::new(), Spelling::default());
        let atlas = atlas(&code, "a.rs");
        let mut layer = file("a.rs");
        for _ in 1..deep {
            let sheet = atlas.sheet(&layer).context("a layer")?;
            assert!(!sheet.left_out.iter().any(|line| line.contains("last layer")));
            layer = below(&layer, &sheet.cards.first().context("its card")?.stop);
        }
        let last = atlas.sheet(&layer).context("the last layer")?;
        assert!(last.cards.iter().all(|card| !card.has_inside && !card.has_text) && !last.cards.is_empty());
        assert_eq!(last.left_out, ["This is the last layer: its cards do not open"]);
        Ok(())
    }

    #[test]
    fn what_is_too_much_for_a_layer_is_shown_by_its_lines() -> Result<()> {
        let mut all: Vec<Declaration> =
            (0..200).map(|at| declared(Kind::Function, "a.c", &format!("f{at:03}"), (at * 10 + 1, at * 10 + 9))).collect();
        all.extend((0..9).map(|at| declared(Kind::Macro, "a.c", &format!("M{at}"), (3000 + at, 3000 + at))));
        let code = Code::new(all, vec![call(0, 199), call(1, 199), call(198, 199)], HashMap::new(), Spelling::default());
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
