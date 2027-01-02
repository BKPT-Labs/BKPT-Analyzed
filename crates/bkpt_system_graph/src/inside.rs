// SPDX-License-Identifier: GPL-3.0-or-later
//! The layers below a module that are not modules: its files, what a file
//! declares, the records of a chip, its diagrams. The design knows none of
//! them, so they never enter the topology. Each is described as a plain
//! `Sheet`, and the way down to it from its module as a list of `Stop`s.

mod chips;
mod code;
mod diagrams;
mod files;
mod text;

pub use chips::{Catalog, Chip, Reading, Record, RecordLink, Shaped};
pub use code::{Code, Declaration, Kind, Relation, Stage, roots};
pub use diagrams::{Drawn, Standing};
pub use files::{Checked, Digests, FileLink, Found, Layers, OfCode, files, layers};
pub use text::{Beside, Block, Excerpt, Extract, Header, Lines, MOST_BYTES, Row, Text, columns};

use crate::topology::rank_terms;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    sync::{Arc, Weak},
};

/// Between the module and each stop below it, in a key. No occurrence or
/// group id holds a control character.
const STEP: char = '\u{1f}';
/// Between the two parts of a stop that has two.
const PART: char = '\u{1e}';
/// How many stops lie below a module at most.
pub const DEEPEST: usize = 8;

/// A layer with more lines between its cards than this draws none.
const MOST_LINES: usize = 40;

/// The kinds of record a chip's catalog holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecordKind {
    Capability,
    Implementation,
    Resource,
}

impl RecordKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Capability => "c",
            Self::Implementation => "i",
            Self::Resource => "r",
        }
    }

    fn of(tag: &str) -> Option<Self> {
        [Self::Capability, Self::Implementation, Self::Resource].into_iter().find(|kind| kind.tag() == tag)
    }
}

/// One step from a layer into the next below its module.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Stop {
    /// The files linked to the module.
    Files,
    /// The files of one band that lie in one folder.
    Folder { band: String, path: String },
    /// A file, by its path as the links file writes it.
    File { path: String },
    /// A declaration of a file, by its id in the code index.
    Symbol { path: String, id: String },
    /// A share of what is too much for the layer above.
    Part { name: String },
    /// Another module, which something of this one leads to.
    Module { id: String },
    /// A chip of the catalog.
    Chip { route: String, target: String },
    /// The records of one kind and group of the chip above.
    Kind { kind: RecordKind, group: String },
    Record { kind: RecordKind, id: String },
    Diagram { id: String },
    /// A state or a step of the diagram above.
    Node { id: String },
}

impl Stop {
    fn parts(&self) -> (char, &str, Option<&str>) {
        match self {
            Self::Files => ('F', "", None),
            Self::Folder { band, path } => ('d', band, Some(path)),
            Self::File { path } => ('f', path, None),
            Self::Symbol { path, id } => ('s', path, Some(id)),
            Self::Part { name } => ('p', name, None),
            Self::Module { id } => ('m', id, None),
            Self::Chip { route, target } => ('c', route, Some(target)),
            Self::Kind { kind, group } => ('k', kind.tag(), Some(group)),
            Self::Record { kind, id } => ('r', kind.tag(), Some(id)),
            Self::Diagram { id } => ('g', id, None),
            Self::Node { id } => ('n', id, None),
        }
    }

    /// Whether the stop can be opened. Ids and paths come from other tools,
    /// and one with a control character could be read as another stop.
    pub fn checked(&self) -> bool {
        let plain = |part: &str| !part.is_empty() && !part.contains(char::is_control);
        let (_, first, second) = self.parts();
        *self == Self::Files || (plain(first) && second.is_none_or(plain))
    }

    fn spell(&self, key: &mut String) {
        let (tag, first, second) = self.parts();
        let plain = |character: char| if character.is_control() { char::REPLACEMENT_CHARACTER } else { character };
        key.push(STEP);
        key.push(tag);
        key.extend(first.chars().map(plain));
        if let Some(second) = second {
            key.push(PART);
            key.extend(second.chars().map(plain));
        }
    }

    fn read(spelled: &str) -> Option<Self> {
        let tag = spelled.chars().next()?;
        let payload = spelled.get(tag.len_utf8()..)?;
        let one = || payload.to_owned();
        let two = || payload.split_once(PART).map(|(first, second)| (first.to_owned(), second.to_owned()));
        let stop = match tag {
            'F' if payload.is_empty() => Self::Files,
            'd' => two().map(|(band, path)| Self::Folder { band, path })?,
            'f' => Self::File { path: one() },
            's' => two().map(|(path, id)| Self::Symbol { path, id })?,
            'p' => Self::Part { name: one() },
            'm' => Self::Module { id: one() },
            'c' => two().map(|(route, target)| Self::Chip { route, target })?,
            'k' => two().and_then(|(kind, group)| Some(Self::Kind { kind: RecordKind::of(&kind)?, group }))?,
            'r' => two().and_then(|(kind, id)| Some(Self::Record { kind: RecordKind::of(&kind)?, id }))?,
            'g' => Self::Diagram { id: one() },
            'n' => Self::Node { id: one() },
            _ => return None,
        };
        stop.checked().then_some(stop)
    }

    fn shown(&self) -> String {
        match self {
            Self::Files => "files".to_owned(),
            Self::Folder { band, path } => format!("folder:{band}:{path}"),
            Self::File { path } => format!("file:{path}"),
            Self::Symbol { path, id } => format!("symbol:{}", described(path, id)),
            Self::Part { name } => format!("part:{name}"),
            Self::Module { id } => format!("module:{id}"),
            Self::Chip { route, target } => format!("chip:{route}:{target}"),
            Self::Kind { group, .. } => format!("group:{group}"),
            Self::Record { id, .. } => format!("record:{id}"),
            Self::Diagram { id } => format!("diagram:{id}"),
            Self::Node { id } => format!("node:{id}"),
        }
    }
}

/// A declaration by its file and its id. The index starts most ids with the
/// file's path, which is not said twice.
fn described(path: &str, id: &str) -> String {
    let id = id.strip_prefix(path).map_or(id, |id| id.trim_start_matches(':'));
    format!("{path} {id}")
}

/// One id for the layer `stops` below the module `owner`, or for the card
/// that opens it. Without stops it is the module's own id.
pub fn key(owner: &str, stops: &[Stop]) -> String {
    let mut key = owner.to_owned();
    for stop in stops {
        stop.spell(&mut key);
    }
    key
}

/// The id of the card or layer one stop below `layer`, a module or a key.
pub fn below(layer: &str, stop: &Stop) -> String {
    key(layer, std::slice::from_ref(stop))
}

/// Whether an id is of something inside a module and not of a module.
pub fn is_inside(id: &str) -> bool {
    id.contains(STEP)
}

/// The mark of a file with edits that are not on disk.
const UNSAVED: &str = "Unsaved";

/// The module and the stops of a key. None for the id of a module, and for
/// a key that `key` would not write.
pub fn parse(key: &str) -> Option<(&str, Vec<Stop>)> {
    let (owner, below) = key.split_once(STEP)?;
    let stops: Vec<Stop> = below.split(STEP).map(Stop::read).collect::<Option<_>>()?;
    (!owner.is_empty() && stops.len() <= DEEPEST).then_some((owner, stops))
}

/// The layer that holds a key's card: a key itself, or the module.
pub fn parent(key: &str) -> Option<&str> {
    key.rsplit_once(STEP).map(|(parent, _)| parent)
}

/// A key and every layer of its module that holds it, innermost first.
/// Nothing for the id of a module.
pub fn chain(id: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(is_inside(id).then_some(id), |id| parent(id)).filter(|id| is_inside(id))
}

/// The stop a key ends in.
fn last(key: &str) -> Option<Stop> {
    key.rsplit_once(STEP).and_then(|(_, stop)| Stop::read(stop))
}

/// The layer `key`, and those around it as far as the file it shows a part
/// of. What happens to the file happens to all of them.
pub fn within_file(key: &str) -> Vec<&str> {
    let mut around: Vec<&str> = chain(key).collect();
    let file = around.iter().position(|key| matches!(last(key), Some(Stop::File { .. })));
    around.truncate(file.map_or(1, |file| file + 1));
    around
}

/// The module an id lies in: itself for a module.
pub fn owner(id: &str) -> &str {
    id.split_once(STEP).map_or(id, |(owner, _)| owner)
}

/// An id as a report or a selector writes it.
pub fn shown(id: &str) -> String {
    match parse(id) {
        Some((owner, stops)) => stops.iter().fold(owner.to_owned(), |shown, stop| shown + ">" + &stop.shown()),
        None => id.replace(char::is_control, ">"),
    }
}

/// What `stops` lead to, as a message names it beside its module.
pub fn words(stops: &[Stop]) -> String {
    match stops {
        [] => String::new(),
        [.., Stop::Files] => "linked files".to_owned(),
        [.., Stop::Folder { path, .. }] => format!("linked files in {path}"),
        [.., Stop::File { path }] => path.clone(),
        [.., Stop::Symbol { path, id }] => described(path, id),
        [Stop::Part { name }] => format!("part {name}"),
        [above @ .., Stop::Part { name }] => format!("{}, part {name}", words(above)),
        [.., Stop::Module { id }] => format!("calls to {id}"),
        [.., Stop::Chip { route, target }] => format!("capabilities of target {target} in catalog {route}"),
        [above @ .., Stop::Kind { kind, group }] => format!("{} of group {group}{}", kind.words().1, of_chip(above)),
        [above @ .., Stop::Record { kind, id }] => format!("{} {id}{}", kind.words().0, of_chip(above)),
        [.., Stop::Diagram { id }] => format!("diagram {id}"),
        [Stop::Node { id }] => id.clone(),
        [above @ .., Stop::Node { id }] => format!("{id} in {}", words(above)),
    }
}

/// Where the records of the chip that `stops` lead through are found.
fn of_chip(stops: &[Stop]) -> String {
    let chip = stops.iter().rev().find_map(|stop| match stop {
        Stop::Chip { route, target } => Some(format!(" of target {target} in catalog {route}")),
        _ => None,
    });
    chip.unwrap_or_default()
}

/// The chip whose catalog the layer or the card `key` shows something of.
pub fn chip(key: &str) -> Option<Stop> {
    chain(key).filter_map(last).find(|stop| matches!(stop, Stop::Chip { .. }))
}

/// The id that `leads`, of a card or a fact on `layer`, stands for. The layers
/// below a chip are the same for every module that has it, so that they name
/// each other from the card of the chip on.
pub fn led(layer: &str, leads: &str) -> Option<String> {
    if !leads.starts_with(STEP) {
        return Some(leads.to_owned());
    }
    let chip = chain(layer).find(|key| matches!(last(key), Some(Stop::Chip { .. })))?;
    Some(format!("{chip}{leads}"))
}

/// What a card has to say about itself, beside its title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum State {
    #[default]
    Plain,
    /// Nothing says whether it is still what was reviewed.
    NotChecked,
    Changed,
    Proposed,
    Planned,
    Missing,
    /// A diagram of files that are not what it was drawn from any more.
    Stale,
}

impl State {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::NotChecked => Some("Not checked"),
            Self::Changed => Some("Changed"),
            Self::Proposed => Some("Proposed"),
            Self::Planned => Some("Planned"),
            Self::Missing => Some("Missing"),
            Self::Stale => Some("Stale"),
        }
    }
}

/// Where the editor opens for a card.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub path: String,
    pub line: Option<u64>,
    pub symbol: Option<String>,
}

/// The link of the links file a line is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FactLink {
    pub id: String,
    pub role: String,
    pub accepted: bool,
    /// What `LinksFile::stated` said of it: another link can take its id.
    pub stated: String,
}

/// One line the detail pane lists about a card.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Fact {
    pub text: String,
    pub note: String,
    pub link: Option<FactLink>,
    /// The id of the card or the layer it is about, as `led` reads it.
    pub opens: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SheetCard {
    pub stop: Stop,
    pub title: String,
    pub meta: String,
    /// What kind of thing it is, in a word.
    pub tag: String,
    /// The band of its sheet, by position.
    pub band: Option<usize>,
    /// What it is, in a few words more than its line.
    pub about: String,
    pub state: State,
    /// What else to know about it at a glance, in a few words.
    pub mark: String,
    /// The same of what was drawn from it.
    pub drawings: String,
    /// A suggestion that is not kept yet.
    pub ghost: bool,
    /// There is a layer to open below it.
    pub has_inside: bool,
    /// That layer shows text, which is read when it is wanted. Without
    /// `has_inside` it shows nothing else.
    pub has_text: bool,
    /// It is a file that an agent can read, in whatever language.
    pub is_text: bool,
    /// The layer it opens instead where that lies somewhere else, as `led`
    /// reads it.
    pub leads: Option<String>,
    pub place: Option<Place>,
    pub facts: Vec<Fact>,
    /// What the index says of its file, which is the same on every card of it.
    pub more: Arc<[Fact]>,
    /// The words over the row it stands in, apart from what else its module
    /// shows.
    pub apart: String,
}

impl SheetCard {
    fn named(stop: Stop, title: String) -> Self {
        Self {
            stop,
            title,
            meta: String::new(),
            tag: String::new(),
            band: None,
            about: String::new(),
            state: State::Plain,
            mark: String::new(),
            drawings: String::new(),
            ghost: false,
            has_inside: false,
            has_text: false,
            is_text: false,
            leads: None,
            place: None,
            facts: Vec::new(),
            more: Arc::default(),
            apart: String::new(),
        }
    }

    /// Everything the detail pane lists of it.
    pub fn listed(&self) -> impl Iterator<Item = &Fact> {
        self.facts.iter().chain(&*self.more)
    }

    /// The path of the file it shows something of.
    pub fn of_file(&self) -> Option<&str> {
        match &self.stop {
            Stop::File { path } | Stop::Symbol { path, .. } => Some(path),
            // Some declarations of a file, beside a text.
            Stop::Part { .. } if self.leads.is_some() => self.place.as_ref().map(|place| place.path.as_str()),
            Stop::Node { .. } => self.place.as_ref().map(|place| place.path.as_str()),
            _ => None,
        }
    }

    /// The path of the file it shows.
    pub fn file(&self) -> Option<&str> {
        match &self.stop {
            Stop::File { path } => Some(path),
            _ => None,
        }
    }

    /// The card of the same file, declaration, record or diagram where that
    /// lies, for the one called `id`: itself unless it stands beside a text or
    /// in the layer of a file. A chat is about that card, and an agent's work is
    /// marked by it.
    pub fn home<'a>(&'a self, id: &'a str) -> &'a str {
        let same = self.of_file().is_some() || matches!(self.stop, Stop::Record { .. } | Stop::Diagram { .. });
        self.leads.as_deref().filter(|_| same).unwrap_or(id)
    }
}

/// How much of a link the picture shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Line {
    /// Nothing, until one of the cards it joins is selected.
    #[default]
    Selected,
    /// A line. Its label would say no more than the layer does.
    Plain,
    Labelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SheetLink {
    /// The cards it joins, by position.
    pub from: usize,
    pub to: usize,
    pub labels: Vec<String>,
    pub count: usize,
    pub dashed: bool,
    pub line: Line,
}

/// One of what a link of a diagram stands for, with its own line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Arrow {
    /// The cards it joins, by position. Both can be one.
    pub from: usize,
    pub to: usize,
    pub label: String,
    pub place: Place,
}

/// One layer below a module, as values: what the picture is made from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sheet {
    pub title: String,
    pub note: String,
    /// Top to bottom.
    pub bands: Vec<String>,
    pub cards: Vec<SheetCard>,
    pub links: Vec<SheetLink>,
    /// Links from a card to itself, with their label.
    pub loops: Vec<(usize, String)>,
    /// What the links and the loops of a diagram are, one by one, and what
    /// they are called.
    pub arrows: Vec<Arrow>,
    pub arrow_words: &'static str,
    pub body: Option<Arc<Text>>,
    /// Where the editor opens for the text.
    pub place: Option<Place>,
    /// What is not drawn, in words.
    pub left_out: Vec<String>,
    /// It shows calls the code index found.
    pub calls: bool,
}

/// What to know of the calls the code index found.
pub const OF_CALLS: &str =
    "Calls are read from the source text: one through a pointer or a macro can be missing, and one found by its name alone can be wrong";

impl Sheet {
    /// More lines than anybody can follow are left to the selected card, and
    /// the layer says so.
    fn thin(&mut self) {
        if self.links.iter().filter(|link| link.line > Line::Selected).count() > MOST_LINES {
            self.links.iter_mut().for_each(|link| link.line = Line::Selected);
        }
        let hidden = self.links.iter().filter(|link| link.line == Line::Selected).count();
        if hidden > 0 {
            let links = if hidden == 1 { "1 link".to_owned() } else { format!("{hidden} links") };
            self.left_out.push(format!("{links} drawn for a selected card only"));
        }
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// Whether two paths that differ only in the case of their letters name two
/// files, which the file system of the project decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spelling {
    pub case_sensitive: bool,
}

/// As file systems mostly are on this platform, where none can be asked.
impl Default for Spelling {
    fn default() -> Self {
        Self { case_sensitive: !cfg!(any(windows, target_os = "macos")) }
    }
}

impl Spelling {
    /// `path` as it is compared with another spelling of it.
    pub fn key(self, path: &str) -> String {
        if self.case_sensitive { path.to_owned() } else { path.to_lowercase() }
    }
}

/// A sheet with what tells it from another, as `Atlas::stamp` does.
pub type Stamped = (u64, Arc<Sheet>);
/// The same for the cards of a module's own layer.
type Cards = (u64, Vec<Arc<SheetCard>>);

fn stamp(content: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    // 0 is for a layer nothing is known of.
    hasher.finish().max(1)
}

fn stamped(sheet: Sheet) -> Stamped {
    (stamp(&sheet), Arc::new(sheet))
}

/// Everything below the modules of a design that can be shown now.
#[derive(Clone, Debug, Default)]
pub struct Atlas {
    known: Arc<Known>,
    marks: Arc<Marks>,
    /// The layers whose text is read, by key.
    texts: HashMap<String, Stamped>,
}

/// What is known without the texts. It is made off the UI thread, as a whole
/// and new for each change.
#[derive(Debug, Default)]
pub struct Known {
    /// What a module's own layer shows besides the modules in it.
    cards: HashMap<String, Cards>,
    /// The layers that can be opened, by key, down to the files.
    sheets: HashMap<String, Stamped>,
    /// The layers of each card of a file or a chip from its own down, by the
    /// key of that one.
    contents: HashMap<String, Contents>,
    /// The ids of the cards that show a file, by its path.
    files: HashMap<String, Vec<String>>,
    /// Where a path has direct symbols, all its cards, including whole files.
    by_path: HashMap<String, Vec<String>>,
    /// Resolved and unresolved symbol counts for the module badges.
    symbol_counts: HashMap<String, (usize, usize)>,
    /// The first direct destination of each indexed declaration.
    destinations: HashMap<String, String>,
    /// The id of each card by its module and what a chat calls it.
    called: HashMap<String, HashMap<String, String>>,
    declared: Vec<Declared>,
    /// The files that would have declarations.
    indexed: HashSet<String>,
    code: Option<Arc<Code>>,
    spelling: Spelling,
    without: HashMap<String, Vec<String>>,
    parts: HashMap<String, String>,
    linked: HashMap<String, usize>,
    /// The ids of the diagrams whose files are not what they were.
    stale: Vec<String>,
    /// The ids of all diagrams, the suggested ones first and then by name.
    diagrams: Vec<String>,
}

/// What is said on top of what is known. It changes more often than that, and
/// only the layers it is said in are made again for it.
#[derive(Debug, Default)]
struct Marks {
    /// What is wrong with the index, in words.
    trouble: Option<String>,
    /// The files with edits that are not on disk.
    unsaved: HashSet<String>,
    cards: HashMap<String, Cards>,
    sheets: HashMap<String, Stamped>,
}

/// Layers from that of a file or a chip down, each by its key after the key of
/// that one.
#[derive(Debug, Default)]
struct Below {
    sheets: HashMap<String, Stamped>,
    /// The rest of the key of each card in them, by what a chat calls it. For
    /// layers in place of others, only of the cards the others have not.
    called: HashMap<String, String>,
}

impl Below {
    /// `sheets` are the layers from `layer` down, by their whole keys.
    fn new(layer: &str, sheets: HashMap<String, Sheet>) -> Self {
        let mut all = Self::default();
        for (key, sheet) in sheets {
            let Some(rest) = key.get(layer.len()..) else { continue };
            // Beside another a record stands for the card it leads to.
            let own = |card: &&SheetCard| !matches!(card.stop, Stop::Record { .. }) || card.leads.is_none();
            for card in sheet.cards.iter().filter(own) {
                if let Some((_, stops)) = parse(&below(&key, &card.stop)) {
                    all.called.insert(words(&stops), below(rest, &card.stop));
                }
            }
            all.sheets.insert(rest.to_owned(), stamped(sheet));
        }
        all
    }
}

/// What the layers below the card of a file or a chip show. Many modules can
/// show one, so it is there once for all of them.
#[derive(Clone, Debug, Default)]
struct Contents {
    shared: Arc<Below>,
    /// The layers in which the links of the module say something, in place of
    /// the shared ones.
    own: Arc<Below>,
}

impl Contents {
    fn sheet(&self, rest: &str) -> Option<&Stamped> {
        self.own.sheets.get(rest).or_else(|| self.shared.sheets.get(rest))
    }

    fn called(&self, item: &str) -> Option<&str> {
        self.shared.called.get(item).or_else(|| self.own.called.get(item)).map(String::as_str)
    }
}

/// A declaration or a record as Find knows it, however many cards it has.
#[derive(Clone, Debug)]
pub struct Declared {
    pub title: String,
    pub tag: String,
    terms: Vec<String>,
    /// The layers it is somewhere below of, and the rest of its cards' keys.
    layers: Arc<Vec<String>>,
    rest: String,
}

impl Declared {
    fn new(card: &SheetCard, layers: Arc<Vec<String>>, rest: String) -> Self {
        let title = card.title.to_lowercase();
        let last = title.rsplit("::").next().filter(|last| *last != title).map(str::to_owned);
        let (id, kind) = match &card.stop {
            Stop::Record { id, kind } => (Some(id.to_lowercase()), kind.words().0),
            Stop::Diagram { id } | Stop::Node { id } => (Some(id.to_lowercase()), ""),
            _ => (None, ""),
        };
        let kinds = card.diagram().into_iter().flat_map(|kind| [kind.tag().to_owned(), kind.name().to_lowercase()]);
        let terms = last.into_iter().chain([title]).chain(id).chain(kinds).collect();
        let tag = if card.tag.is_empty() { kind.to_owned() } else { card.tag.clone() };
        Self { title: card.title.clone(), tag, terms, layers, rest }
    }

    /// The ids of its cards.
    pub fn cards(&self) -> impl ExactSizeIterator<Item = String> + '_ {
        self.layers.iter().map(|layer| format!("{layer}{}", self.rest))
    }
}

/// Whether Find knows it by its name: a file is found by its path.
fn is_named(card: &SheetCard) -> bool {
    matches!(card.stop, Stop::Symbol { .. } | Stop::Record { .. } | Stop::Diagram { .. } | Stop::Node { .. })
}

impl Known {
    fn new(Layers { cards, sheets, contents, indexed, spelling, without, parts, linked }: Layers, code: Option<Arc<Code>>) -> Self {
        let mut files: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_path: HashMap<String, Vec<String>> = HashMap::new();
        let mut symbol_counts = HashMap::new();
        let mut copies: HashMap<String, (&SheetCard, Vec<String>)> = HashMap::new();
        let mut called: HashMap<String, HashMap<String, String>> = HashMap::new();
        let (mut declared, mut stale, mut diagrams) = (Vec::new(), Vec::new(), Vec::new());
        let layers = cards.iter().chain(sheets.iter().map(|(id, sheet)| (id, &sheet.cards)));
        for (layer, card) in layers.flat_map(|(layer, cards)| cards.iter().map(move |card| (layer, card))) {
            let id = below(layer, &card.stop);
            if let Some((module, stops)) = parse(&id) {
                called.entry(module.to_owned()).or_default().insert(words(&stops), id.clone());
            }
            if is_named(card) && !matches!(card.stop, Stop::Symbol { .. }) {
                declared.push(Declared::new(card, Arc::new(vec![id.clone()]), String::new()));
            }
            if let Some(path) = card.file() {
                files.entry(spelling.key(path)).or_default().push(id);
            } else if let Stop::Symbol { path, id: symbol } = &card.stop {
                let (resolved, unknown) = symbol_counts.entry(owner(&id).to_owned()).or_insert((0, 0));
                if card.has_text {
                    *resolved += 1;
                } else {
                    *unknown += 1;
                }
                copies.entry(described(path, symbol)).or_insert_with(|| (card, Vec::new())).1.push(id.clone());
                by_path.entry(spelling.key(path)).or_default().push(id);
            } else if card.diagram().is_some() {
                if card.state == State::Stale {
                    stale.push(id.clone());
                }
                diagrams.push((!card.ghost, card.title.to_lowercase(), id));
            }
        }
        let mut destinations = HashMap::new();
        for (item, (card, mut ids)) in copies {
            ids.sort();
            if let Some(first) = ids.first().filter(|_| card.has_text) {
                destinations.insert(item, first.clone());
            }
            declared.push(Declared::new(card, Arc::new(ids), String::new()));
        }
        for (path, cards) in &mut by_path {
            cards.extend(files.get(path).into_iter().flatten().cloned());
            cards.sort();
        }
        stale.sort();
        diagrams.sort();
        let mut shown: HashMap<*const Below, (&Below, Vec<String>)> = HashMap::new();
        for (layer, Contents { shared, own }) in &contents {
            for all in [shared, own] {
                shown.entry(Arc::as_ptr(all)).or_insert_with(|| (all, Vec::new())).1.push(layer.clone());
            }
        }
        for (all, mut layers) in shown.into_values() {
            layers.sort();
            let layers = Arc::new(layers);
            for rest in all.called.values() {
                let card = parent(rest).zip(last(rest)).and_then(|(layer, stop)| {
                    all.sheets.get(layer)?.1.cards.iter().find(|card| card.stop == stop)
                });
                if let Some(card) = card.filter(|card| is_named(card)) {
                    declared.push(Declared::new(card, layers.clone(), rest.clone()));
                }
            }
        }
        declared.sort_by(|first, second| (&first.title, &first.layers, &first.rest).cmp(&(&second.title, &second.layers, &second.rest)));
        files.values_mut().for_each(|cards| cards.sort());
        Self {
            files,
            by_path,
            destinations,
            symbol_counts,
            called,
            declared,
            code,
            contents,
            indexed,
            spelling,
            without,
            parts,
            linked,
            stale,
            diagrams: diagrams.into_iter().map(|(_, _, id)| id).collect(),
            cards: cards.into_iter().map(|(id, cards)| (id, (stamp(&cards), cards.into_iter().map(Arc::new).collect()))).collect(),
            sheets: sheets.into_iter().map(|(id, sheet)| (id, stamped(sheet))).collect(),
        }
    }

    fn sheet(&self, key: &str) -> Option<&Stamped> {
        self.sheets.get(key).or_else(|| {
            let (card, contents) = chain(key).find_map(|card| Some((card, self.contents.get(card)?)))?;
            contents.sheet(key.get(card.len()..)?)
        })
    }
}

/// What to know of the index wherever it says something, or would.
fn trouble(stage: &Stage, known: bool) -> Option<String> {
    match (stage, known) {
        (Stage::Indexing, false) => Some("Indexing the linked files".to_owned()),
        (Stage::Indexing, true) => Some("Updating the declarations".to_owned()),
        (Stage::Failed(reason), false) => Some(format!("Declarations unavailable: {reason}")),
        (Stage::Failed(reason), true) => Some(format!("Declarations can be out of date: {reason}")),
        (Stage::Idle | Stage::Ready, _) => None,
    }
}

impl Atlas {
    pub fn new(cards: HashMap<String, Vec<SheetCard>>, sheets: HashMap<String, Sheet>) -> Self {
        Self::of(Layers { cards, sheets, ..Layers::default() }, None)
    }

    /// `code` is what the layers of declarations were made from.
    pub fn of(layers: Layers, code: Option<Arc<Code>>) -> Self {
        Self { known: Arc::new(Known::new(layers, code)), ..Self::default() }
    }

    /// The same while the index is at `stage` and the files at the paths
    /// `unsaved` have edits that are not on disk.
    pub fn marked<'a>(&self, stage: &Stage, unsaved: impl IntoIterator<Item = &'a str>) -> Self {
        let mut marks = Marks { trouble: trouble(stage, self.known.code.is_some()), ..Marks::default() };
        let mark = |card: &mut SheetCard| card.mark = UNSAVED.to_owned();
        for path in unsaved.into_iter().map(|path| self.known.spelling.key(path)) {
            for id in self.linked_at(&path) {
                let Some((layer, stop)) = parent(id).zip(last(id)) else { continue };
                if let Some((_, sheet)) = marks.sheets.get(layer).or_else(|| self.known.sheets.get(layer)) {
                    let mut sheet = Sheet::clone(sheet);
                    sheet.cards.iter_mut().filter(|card| card.stop == stop).for_each(mark);
                    marks.sheets.insert(layer.to_owned(), stamped(sheet));
                } else if let Some((_, cards)) = marks.cards.get(layer).or_else(|| self.known.cards.get(layer)) {
                    let mut cards = cards.clone();
                    cards.iter_mut().filter(|card| card.stop == stop).for_each(|card| mark(Arc::make_mut(card)));
                    marks.cards.insert(layer.to_owned(), (stamp(&cards), cards));
                }
            }
            marks.unsaved.insert(path);
        }
        Self { marks: Arc::new(marks), ..self.clone() }
    }

    /// What to know of the layer or the card `id` besides what it lists: how
    /// the index is doing, and edits it does not show.
    pub fn notes(&self, id: &str) -> Vec<String> {
        let path = chain(id).find_map(|key| match last(key)? {
            Stop::File { path } | Stop::Symbol { path, .. } => Some(self.known.spelling.key(&path)),
            _ => None,
        });
        let of_index = match &path {
            Some(path) => self.known.indexed.contains(path),
            None => !self.known.indexed.is_empty() && self.shows_files(id),
        };
        let of_state = || self.card(id).filter(|card| matches!(card.stop, Stop::Node { .. }))?.of_file();
        let shown = path.or_else(|| of_state().map(|path| self.known.spelling.key(path)));
        let unsaved = shown.is_some_and(|path| self.marks.unsaved.contains(&path));
        let trouble = self.marks.trouble.clone().filter(|_| of_index);
        trouble.into_iter().chain(unsaved.then(|| "Unsaved edits are not shown".to_owned())).collect()
    }

    /// What tells what is known now from what was, whatever texts are read.
    pub fn known(&self) -> Weak<Known> {
        Arc::downgrade(&self.known)
    }

    /// The cards the layer of `module` shows after the modules in it.
    pub fn cards(&self, module: &str) -> &[Arc<SheetCard>] {
        self.own_cards(module).map_or(&[], |(_, cards)| cards)
    }

    fn own_cards(&self, module: &str) -> Option<&Cards> {
        self.marks.cards.get(module).or_else(|| self.known.cards.get(module))
    }

    fn stamped(&self, key: &str) -> Option<&Stamped> {
        self.texts.get(key).or_else(|| self.marks.sheets.get(key)).or_else(|| self.known.sheet(key))
    }

    /// The layer `key`, as far as it is known without its text.
    pub fn sheet(&self, key: &str) -> Option<&Arc<Sheet>> {
        self.stamped(key).map(|(_, sheet)| sheet)
    }

    /// The card `key` in the layer that holds it.
    pub fn card(&self, key: &str) -> Option<&SheetCard> {
        let layer = parent(key)?;
        let stop = Stop::read(key.get(layer.len() + STEP.len_utf8()..)?)?;
        let of_sheet = self.sheet(layer).into_iter().flat_map(|sheet| &sheet.cards);
        of_sheet.chain(self.cards(layer).iter().map(Arc::as_ref)).find(|card| card.stop == stop)
    }

    /// Whether the layer `key` can be opened.
    pub fn holds(&self, key: &str) -> bool {
        self.sheet(key).is_some() || self.has_text(key)
    }

    pub fn has_text(&self, key: &str) -> bool {
        self.card(key).is_some_and(|card| card.has_text)
    }

    /// Whether the text of the layer `key` is still to be read. What is known
    /// besides lies elsewhere once the text is there, so none of it is drawn
    /// before that.
    pub fn awaits_text(&self, key: &str) -> bool {
        !self.texts.contains_key(key) && self.extract(key).is_some()
    }

    /// What to read for the text of the layer `key`.
    pub fn extract(&self, key: &str) -> Option<Extract> {
        let card = self.card(key).filter(|card| card.has_text)?;
        let lines_of = |declared: &Declaration| ((declared.first_line, declared.last_line), declared.block.clone());
        let (lines, around) = match &card.stop {
            Stop::Symbol { path, id } => {
                let code = self.known.code.as_ref()?;
                (Some(lines_of(code.get(code.find(path, id)?)?)), None)
            }
            Stop::Node { .. } => {
                let place = card.place.as_ref()?;
                let line = u32::try_from(place.line?).ok()?;
                let declared = self.known.code.as_ref().and_then(|code| code.around(&place.path, line));
                (declared.map(lines_of), Some(line))
            }
            _ => (None, None),
        };
        Some(Extract { path: card.of_file()?.to_owned(), lines, around })
    }

    /// The declaration that `place` has the line of, as the index read it.
    /// The place is that of the card at `stop`, or of a file whose link names
    /// a declaration.
    pub fn declaration(&self, stop: &Stop, place: &Place) -> Option<&Declaration> {
        let code = self.known.code.as_ref()?;
        let own = match stop {
            Stop::Symbol { path, id } => code.find(path, id),
            _ => None,
        };
        code.get(own.or_else(|| code.named(&place.path, place.symbol.as_deref()?, place.line))?)
    }

    /// The layer `key` while its text is being read.
    pub fn unread(&self, key: &str) -> Option<Sheet> {
        let card = self.card(key).filter(|card| card.has_text)?;
        Some(Sheet {
            title: card.title.clone(),
            body: Some(Arc::new(Text::missing("Reading the file"))),
            place: card.place.clone(),
            ..Sheet::default()
        })
    }

    /// The layer `key` with its text: `read` is what `extract` found, with
    /// the styles of its parts, or why there is no text to show.
    pub fn read(&self, key: &str, read: Result<(Excerpt, Vec<(Range<usize>, usize)>), String>) -> Option<Stamped> {
        let card = self.card(key).filter(|card| card.has_text)?;
        let mut sheet = match self.known.sheet(key) {
            Some((_, sheet)) => Sheet::clone(sheet),
            None => Sheet { title: card.title.clone(), ..Sheet::default() },
        };
        sheet.place = card.place.clone();
        let mut text = match read {
            Ok((excerpt, styles)) => {
                let (mut text, left_out) = excerpt.drawn(&styles);
                let (first, lines) = (excerpt.first_line, u32::try_from(excerpt.count).unwrap_or(u32::MAX));
                sheet.note = match &card.stop {
                    Stop::Symbol { path, .. } => {
                        let last = first.saturating_add(lines).saturating_sub(1);
                        format!("{} \u{b7} {} \u{b7} {path}", card.tag, code::lines(first, last))
                    }
                    Stop::Node { .. } => {
                        text.marked = card.place.as_ref().and_then(|place| u32::try_from(place.line?).ok());
                        if card.state == State::Stale {
                            sheet.left_out.push("The file changed since the diagram was drawn from it".to_owned());
                        }
                        let line = text.marked.unwrap_or_default();
                        format!("{} \u{b7} {}", code::lines(line, line), card.of_file().unwrap_or_default())
                    }
                    _ => format!("{} \u{b7} {}", text::lines(excerpt.count), card.of_file().unwrap_or_default()),
                };
                if let Some(place) = &mut sheet.place
                    && matches!(card.stop, Stop::Symbol { .. })
                {
                    place.line = Some(first.into());
                }
                sheet.left_out.extend(left_out);
                text
            }
            Err(reason) => {
                // Where it was says nothing about where it is.
                if let Some(place) = &mut sheet.place {
                    place.line = None;
                }
                sheet.note = card.of_file().unwrap_or_default().to_owned();
                Text::missing(reason)
            }
        };
        match (&card.stop, &self.known.code) {
            (Stop::Symbol { path, id }, Some(code)) => {
                if let Some(at) = code.find(path, id) {
                    let (module, room) = (owner(key), parse(&below(key, &Stop::Files)).is_some());
                    code.beside(at, room, &|path, id| self.leads(module, path, id), &mut sheet, &mut text);
                }
            }
            // What its links name lies in it somewhere, and what was drawn from
            // it stands on the other side.
            _ if !sheet.cards.is_empty() => {
                sheet.bands = vec!["Named by its links".to_owned(), diagrams::DIAGRAMS.to_owned()];
                for (at, card) in sheet.cards.iter_mut().enumerate() {
                    let right = matches!(card.stop, Stop::Diagram { .. });
                    card.band = Some(usize::from(right));
                    card.apart.clear();
                    text.beside.push(Beside { card: at, right, ..Beside::default() });
                }
            }
            _ => {}
        }
        sheet.body = Some(Arc::new(text));
        Some(stamped(sheet))
    }

    /// The card of a declaration, or of the file `path` without an `id`, in
    /// `module`, or else in the first other module that has one.
    fn leads(&self, module: &str, path: &str, id: Option<&str>) -> Option<String> {
        let item = id.map_or_else(|| path.to_owned(), |id| described(path, id));
        let direct = || id.and_then(|_| self.known.destinations.get(&item).cloned());
        let others = || self.file(path).iter().find_map(|file| self.called(owner(file), &item));
        self.called(module, &item).or_else(direct).or_else(others)
    }

    /// The same with the texts of `texts` in place of those read before,
    /// without the ones `kept` does not want and the ones of cards that show
    /// no text any more.
    pub fn with_texts(&self, texts: impl IntoIterator<Item = (String, Stamped)>, kept: impl Fn(&str) -> bool) -> Self {
        let mut all = self.texts.clone();
        all.extend(texts);
        let mut atlas = Self { known: self.known.clone(), marks: self.marks.clone(), texts: HashMap::new() };
        all.retain(|key, _| kept(key) && atlas.has_text(key));
        atlas.texts = all;
        atlas
    }

    /// The same with the texts that were read for `before`, until they are
    /// read again.
    pub fn after(self, before: &Self) -> Self {
        self.with_texts(before.texts.iter().map(|(key, text)| (key.clone(), text.clone())), |_| true)
    }

    /// The cards that show the file `path`, one for each module it is linked
    /// to.
    pub fn file(&self, path: &str) -> &[String] {
        self.known.files.get(&self.known.spelling.key(path)).map_or(&[], Vec::as_slice)
    }

    /// File and function cards for edit markers, search, and review.
    pub fn linked_at(&self, path: &str) -> &[String] {
        let path = self.known.spelling.key(path);
        self.known.by_path.get(&path).or_else(|| self.known.files.get(&path)).map_or(&[], Vec::as_slice)
    }

    /// Find a specific link without also selecting other functions in the file.
    pub fn linked_card(&self, module: &str, path: &str, symbol: Option<&str>) -> Option<&String> {
        let direct = || {
            let name = symbol?;
            self.linked_at(path).iter().find(|id| {
                owner(id) == module && self.card(id).is_some_and(|card| {
                    matches!(card.stop, Stop::Symbol { .. }) && (card.title == name
                        || card.place.as_ref().and_then(|place| place.symbol.as_deref()) == Some(name))
                })
            })
        };
        direct().or_else(|| self.file(path).iter().find(|card| owner(card) == module))
    }

    pub fn symbol_counts(&self, module: &str) -> (usize, usize) {
        self.known.symbol_counts.get(module).copied().unwrap_or_default()
    }

    /// The same for a path as an agent names it: from a folder of the
    /// editor, or absolute, in either separator.
    pub fn file_named(&self, name: &str) -> &[String] {
        let name = self.known.spelling.key(&name.replace('\\', "/"));
        let from_each_folder = std::iter::successors(Some(name.as_str()), |path| Some(path.split_once('/')?.1));
        from_each_folder.into_iter().find_map(|path| self.known.by_path.get(path).or_else(|| self.known.files.get(path))).map_or(&[], Vec::as_slice)
    }

    /// The declarations a lowercased query matches, the best first, each with
    /// how well it does.
    pub fn declared(&self, query: &str) -> Vec<(u8, &Declared)> {
        let mut ranked: Vec<(u8, &Declared)> =
            self.known.declared.iter().filter_map(|declared| Some((rank_terms(&declared.terms, query)?, declared))).collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        ranked
    }

    /// Whether `layer` shows files, or something inside one.
    pub fn shows_files(&self, layer: &str) -> bool {
        match parse(layer) {
            Some((_, stops)) => match stops.first() {
                Some(Stop::Files | Stop::File { .. }) => true,
                Some(Stop::Part { name }) => name == files::NOT_LINKED || name == "functions",
                _ => false,
            },
            None => self.cards(layer).iter().any(|card| card.of_file().is_some()),
        }
    }

    /// Whether `layer` is a layer of files: they are what it holds, beside
    /// what was drawn from them and the modules their calls lead to.
    pub fn is_of_files(&self, layer: &str) -> bool {
        let sheet = self.sheet(layer).into_iter().flat_map(|sheet| &sheet.cards);
        let mut files = false;
        for card in sheet.chain(self.cards(layer).iter().map(Arc::as_ref)) {
            match &card.stop {
                Stop::Files | Stop::Folder { .. } | Stop::File { .. } => files = true,
                Stop::Part { .. } => files |= self.is_of_files(&below(layer, &card.stop)),
                Stop::Module { .. } | Stop::Diagram { .. } => {}
                Stop::Symbol { .. } if !is_inside(layer) => {}
                Stop::Symbol { .. } | Stop::Chip { .. } | Stop::Kind { .. } | Stop::Record { .. } | Stop::Node { .. } => return false,
            }
        }
        files
    }

    /// The card of `module` that a chat calls `item`, as `words` does.
    pub fn called(&self, module: &str, item: &str) -> Option<String> {
        let cards = self.known.called.get(module)?;
        // What a file declares is called by the path of the file first.
        let in_file = || {
            item.match_indices([' ', ',']).find_map(|(end, _)| {
                let file = cards.get(item.get(..end)?)?;
                Some(file.to_owned() + self.known.contents.get(file)?.called(item)?)
            })
        };
        // Every chip of the module says which one it is.
        let in_chip = || {
            let chips = self.cards(module).iter().filter(|card| matches!(card.stop, Stop::Chip { .. }));
            chips.map(|card| below(module, &card.stop)).find_map(|chip| {
                let rest = self.known.contents.get(&chip)?.called(item)?;
                Some(format!("{chip}{rest}"))
            })
        };
        cards.get(item).cloned().or_else(in_file).or_else(in_chip)
    }

    /// The part of the chip whose catalog the layer or the card `key` shows
    /// something of.
    pub fn part(&self, key: &str) -> Option<&str> {
        chain(key).find_map(|key| self.known.parts.get(key)).map(String::as_str)
    }

    /// What to say of `module` where it is a chip that no catalog has.
    pub fn without_catalog(&self, module: &str) -> &[String] {
        self.known.without.get(module).map_or(&[], Vec::as_slice)
    }

    /// Whether the layer of `module` says of a chip that no catalog has it.
    pub fn lacks_catalog(&self, module: &str) -> bool {
        let unbound = |card: &Arc<SheetCard>| matches!(card.stop, Stop::Part { .. }) && !card.apart.is_empty();
        !self.without_catalog(module).is_empty() || self.cards(module).iter().any(unbound)
    }

    /// How many files are linked to `module` itself.
    pub fn linked_files(&self, module: &str) -> usize {
        self.known.linked.get(module).copied().unwrap_or_default()
    }

    /// Whether `module` is a chip, whose points are its pins: a catalog of one
    /// is bound to it, or it is said that none is.
    pub fn is_chip(&self, module: &str) -> bool {
        self.lacks_catalog(module) || self.cards(module).iter().any(|card| matches!(card.stop, Stop::Chip { .. }))
    }

    /// The cards of the diagrams that are stale.
    pub fn stale(&self) -> &[String] {
        &self.known.stale
    }

    /// The cards of all diagrams on their modules, the suggested ones first and
    /// then by name.
    pub fn diagrams(&self) -> &[String] {
        &self.known.diagrams
    }

    /// The lines and files that the card `key` of a diagram, or of something
    /// in one, was drawn from.
    pub fn drawn_from(&self, key: &str) -> Option<String> {
        match last(key)? {
            Stop::Node { .. } => {
                let Place { path, line, .. } = self.card(key)?.place.as_ref()?;
                Some(line.map_or_else(|| path.clone(), |line| format!("{path} line {line}")))
            }
            Stop::Diagram { .. } => {
                let sheet = self.sheet(key)?;
                let places = sheet.cards.iter().filter_map(|card| card.place.as_ref()).chain(sheet.arrows.iter().map(|arrow| &arrow.place));
                let paths: BTreeSet<&str> = places.map(|place| place.path.as_str()).collect();
                Some(paths.into_iter().collect::<Vec<_>>().join(", "))
            }
            _ => None,
        }
    }

    /// Changes when what `layer` shows does. 0 where nothing is known.
    pub fn stamp(&self, layer: &str) -> u64 {
        let of_cards = || self.own_cards(layer).map(|(stamp, _)| *stamp);
        self.stamped(layer).map(|(stamp, _)| *stamp).or_else(of_cards).unwrap_or_default()
    }

    /// Drops the end of `stops` that leads to no layer below `module`. A
    /// declaration that moved to another place in its file is found there, and
    /// a record in another group.
    pub fn trim(&self, module: &str, stops: &mut Vec<Stop>) {
        if matches!(stops.last(), Some(Stop::Symbol { .. } | Stop::Record { .. })) && !self.holds(&key(module, stops)) {
            let moved = self.called(module, &words(stops)).filter(|card| self.holds(card));
            if let Some((_, there)) = moved.as_deref().and_then(parse) {
                *stops = there;
            }
        }
        let mut layer = module.to_owned();
        let known = stops.iter().take(DEEPEST).take_while(|stop| {
            layer = below(&layer, stop);
            self.holds(&layer)
        });
        let known = known.count();
        stops.truncate(known);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_stop() -> Vec<Stop> {
        let text = |text: &str| text.to_owned();
        vec![
            Stop::Files,
            Stop::Folder { band: text("rewritten-here"), path: text("crates/one/src") },
            Stop::File { path: text("src/motor control.c") },
            Stop::Symbol { path: text("src/main.c"), id: text("src/main.c#loop#0") },
            Stop::Part { name: text("2") },
            Stop::Module { id: text("root/board~2") },
            Stop::Chip { route: text("family/part"), target: text("part:rev-b") },
            Stop::Kind { kind: RecordKind::Resource, group: text("timer") },
            Stop::Record { kind: RecordKind::Capability, id: text("hal.uart.tx") },
            Stop::Record { kind: RecordKind::Implementation, id: text("driver>uart") },
            Stop::Diagram { id: text("charge") },
            Stop::Node { id: text("Fault ✱") },
        ]
    }

    #[test]
    fn every_stop_is_read_back_as_it_was_written() {
        let owner = "root/board~2/chip.cpu";
        for stop in every_stop() {
            assert!(stop.checked(), "{stop:?}");
            let key = below(owner, &stop);
            assert_eq!(parse(&key), Some((owner, vec![stop])), "{key:?}");
        }
        let stops: Vec<Stop> = every_stop().into_iter().take(DEEPEST).collect();
        let deep = key(owner, &stops);
        assert_eq!(parse(&deep), Some((owner, stops)));
        assert_eq!(parse(&below(&deep, &Stop::Files)), None, "deeper than a trail may be");
    }

    #[test]
    fn two_stops_never_share_a_key() {
        let mut keys: Vec<String> = every_stop().iter().map(|stop| below("root", stop)).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), every_stop().len());
    }

    #[test]
    fn the_way_up_leads_through_every_layer_to_the_module() {
        let file = Stop::File { path: "src/main.c".to_owned() };
        let key = key("root/controller", &[Stop::Files, file]);
        let files = parent(&key).map(str::to_owned);
        assert_eq!(files.as_deref(), Some(below("root/controller", &Stop::Files).as_str()));
        assert_eq!(files.as_deref().and_then(parent), Some("root/controller"));
        assert_eq!(parent("root/controller"), None, "a module's own layer is the topology's to find");
        assert_eq!(owner(&key), "root/controller");
        assert_eq!(owner("root/controller"), "root/controller");
        assert_eq!(shown(&key), "root/controller>files>file:src/main.c");

        let part = below(&key, &Stop::Part { name: "1".to_owned() });
        assert_eq!(within_file(&part), [part.as_str(), key.as_str()]);
        assert_eq!(within_file(&below("root", &Stop::Files)), [below("root", &Stop::Files)], "not the layers outside a file");
        assert!(within_file("root").is_empty());
    }

    #[test]
    fn a_module_is_never_read_as_something_inside_one() {
        for id in ["root", "root/a.b-c_d", "~g-12ab", "root/files", "Ff", ""] {
            assert!(!is_inside(id), "{id}");
            assert_eq!(parse(id), None, "{id}");
            assert_eq!(shown(id), id);
        }
    }

    #[test]
    fn a_name_with_a_control_character_opens_nothing() {
        for stop in [
            Stop::File { path: "a\u{1f}F".to_owned() },
            Stop::File { path: "a\nb".to_owned() },
            Stop::File { path: String::new() },
            Stop::Symbol { path: "a".to_owned(), id: "b\u{1e}c".to_owned() },
            Stop::Symbol { path: "a".to_owned(), id: String::new() },
        ] {
            assert!(!stop.checked(), "{stop:?}");
            let key = below("root", &stop);
            assert_eq!(parent(&key), Some("root"), "its card still belongs to its layer");
            assert!(parse(&key).is_none_or(|(_, stops)| stops != vec![stop]), "{key:?}");
        }
        for key in ["root\u{1f}", "root\u{1f}x", "root\u{1f}s only", "root\u{1f}F\u{1f}", "root\u{1f}rz\u{1e}id", "\u{1f}F"] {
            assert!(is_inside(key));
            assert_eq!(parse(key), None, "{key:?}");
        }
    }

    #[test]
    fn a_way_down_ends_where_the_layers_known_now_end() {
        let file = |path: &str| Stop::File { path: path.to_owned() };
        let files = below("root", &Stop::Files);
        let sheets = HashMap::from([
            (files.clone(), Sheet::default()),
            (below(&files, &file("a.c")), Sheet { title: "a.c".to_owned(), ..Sheet::default() }),
        ]);
        let atlas = Atlas::new(HashMap::new(), sheets);
        let trimmed = |module: &str, stops: &[Stop]| {
            let mut stops = stops.to_vec();
            atlas.trim(module, &mut stops);
            stops
        };
        assert_eq!(trimmed("root", &[Stop::Files, file("a.c")]), [Stop::Files, file("a.c")]);
        assert_eq!(trimmed("root", &[Stop::Files, file("b.c")]), [Stop::Files]);
        assert_eq!(trimmed("root", &[file("a.c")]), []);
        assert_eq!(trimmed("root/other", &[Stop::Files]), [], "another module has files of its own");
        assert_ne!(atlas.stamp(&files), atlas.stamp(&below(&files, &file("a.c"))));
        assert_eq!((atlas.stamp("root"), Atlas::default().stamp(&files)), (0, 0));
        assert!(atlas.cards("root").is_empty());
    }
}
