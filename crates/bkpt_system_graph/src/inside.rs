// SPDX-License-Identifier: GPL-3.0-or-later
//! The layers below a module that are not modules: its files, what a file
//! declares, the records of a chip, its diagrams. The design knows none of
//! them, so they never enter the topology. Each is described as a plain
//! `Sheet`, and the way down to it from its module as a list of `Stop`s.

mod files;

pub use files::{Digests, FileLink, Found, Layers, files, layers};

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

/// Between the module and each stop below it, in a key. No occurrence or
/// group id holds a control character.
const STEP: char = '\u{1f}';
/// Between the two parts of a stop that has two.
const PART: char = '\u{1e}';
/// How many stops lie below a module at most.
pub const DEEPEST: usize = 8;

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
            Self::Symbol { path, id } => format!("symbol:{path}:{id}"),
            Self::Chip { route, target } => format!("chip:{route}:{target}"),
            Self::Kind { group, .. } => format!("group:{group}"),
            Self::Record { id, .. } => format!("record:{id}"),
            Self::Diagram { id } => format!("diagram:{id}"),
            Self::Node { id } => format!("node:{id}"),
        }
    }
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
        [.., Stop::Symbol { path, id }] => format!("{path} {id}"),
        [.., Stop::Chip { target, .. }] => format!("capabilities of {target}"),
        [.., Stop::Kind { group, .. }] => group.clone(),
        [.., Stop::Record { id, .. }] => id.clone(),
        [.., Stop::Diagram { id }] => format!("diagram {id}"),
        [.., Stop::Node { id }] => id.clone(),
    }
}

/// Text a layer shows: source lines, or what a record says.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Text {
    /// The number of the first line in its file.
    pub first_line: u32,
    pub lines: Vec<String>,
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
}

/// One line the detail pane lists about a card.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fact {
    pub text: String,
    pub note: String,
    pub link: Option<FactLink>,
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
    /// A suggestion that is not kept yet.
    pub ghost: bool,
    /// There is a layer to open below it.
    pub has_inside: bool,
    pub place: Option<Place>,
    pub facts: Vec<Fact>,
}

impl SheetCard {
    /// The path of the file it shows.
    pub fn file(&self) -> Option<&str> {
        match &self.stop {
            Stop::File { path } => Some(path),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SheetLink {
    /// The cards it joins, by position.
    pub from: usize,
    pub to: usize,
    pub labels: Vec<String>,
    pub count: usize,
    pub dashed: bool,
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
    pub body: Option<Text>,
    /// What is not drawn, in words.
    pub left_out: Vec<String>,
}

fn comparable(path: &str) -> String {
    if cfg!(windows) { path.to_lowercase() } else { path.to_owned() }
}

/// Everything below the modules of a design that is known now. It is made
/// off the UI thread, as a whole and new for each change.
#[derive(Clone, Debug, Default)]
pub struct Atlas {
    /// What a module's own layer shows besides the modules in it.
    cards: HashMap<String, Vec<Arc<SheetCard>>>,
    /// The layers that can be opened, by key.
    sheets: HashMap<String, Arc<Sheet>>,
    /// What tells one content of a layer from another, by the layer's id.
    stamps: HashMap<String, u64>,
    /// The ids of the cards that show a file, by its path.
    files: HashMap<String, Vec<String>>,
    /// The id of each card by its module and what a chat calls it.
    called: HashMap<(String, String), String>,
}

impl Atlas {
    pub fn new(cards: HashMap<String, Vec<SheetCard>>, sheets: HashMap<String, Sheet>) -> Self {
        fn stamp(content: &impl Hash) -> u64 {
            let mut hasher = DefaultHasher::new();
            content.hash(&mut hasher);
            // 0 is for a layer nothing is known of.
            hasher.finish().max(1)
        }
        let of_modules = cards.iter().map(|(id, cards)| (id.clone(), stamp(cards)));
        let of_sheets = sheets.iter().map(|(id, sheet)| (id.clone(), stamp(sheet)));
        let mut files: HashMap<String, Vec<String>> = HashMap::new();
        let mut called = HashMap::new();
        let layers = cards.iter().chain(sheets.iter().map(|(id, sheet)| (id, &sheet.cards)));
        for (layer, card) in layers.flat_map(|(layer, cards)| cards.iter().map(move |card| (layer, card))) {
            let id = below(layer, &card.stop);
            if let Some((module, stops)) = parse(&id) {
                called.insert((module.to_owned(), words(&stops)), id.clone());
            }
            if let Some(path) = card.file() {
                files.entry(comparable(path)).or_default().push(id);
            }
        }
        Self {
            files,
            called,
            stamps: of_modules.chain(of_sheets).collect(),
            cards: cards.into_iter().map(|(id, cards)| (id, cards.into_iter().map(Arc::new).collect())).collect(),
            sheets: sheets.into_iter().map(|(id, sheet)| (id, Arc::new(sheet))).collect(),
        }
    }

    /// The cards the layer of `module` shows after the modules in it.
    pub fn cards(&self, module: &str) -> &[Arc<SheetCard>] {
        self.cards.get(module).map_or(&[], Vec::as_slice)
    }

    pub fn sheet(&self, key: &str) -> Option<&Arc<Sheet>> {
        self.sheets.get(key)
    }

    /// The cards that show the file `path`, one for each module it is linked
    /// to.
    pub fn file(&self, path: &str) -> &[String] {
        self.files.get(&comparable(path)).map_or(&[], Vec::as_slice)
    }

    /// The same for a path as an agent names it: from a folder of the
    /// editor, or absolute, in either separator.
    pub fn file_named(&self, name: &str) -> &[String] {
        let name = comparable(&name.replace('\\', "/"));
        let from_each_folder = std::iter::successors(Some(name.as_str()), |path| Some(path.split_once('/')?.1));
        from_each_folder.into_iter().find_map(|path| self.files.get(path)).map_or(&[], Vec::as_slice)
    }

    /// The card of `module` that a chat calls `item`, as `words` does.
    pub fn called(&self, module: &str, item: &str) -> Option<&str> {
        self.called.get(&(module.to_owned(), item.to_owned())).map(String::as_str)
    }

    /// Changes when what `layer` shows does. 0 where nothing is known.
    pub fn stamp(&self, layer: &str) -> u64 {
        self.stamps.get(layer).copied().unwrap_or_default()
    }

    /// Drops the end of `stops` that leads to no layer below `module`.
    pub fn trim(&self, module: &str, stops: &mut Vec<Stop>) {
        let mut layer = module.to_owned();
        let known = stops.iter().take(DEEPEST).take_while(|stop| {
            layer = below(&layer, stop);
            self.sheets.contains_key(&layer)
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
