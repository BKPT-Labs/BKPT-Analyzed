// SPDX-License-Identifier: GPL-3.0-or-later
//! The files linked to each module, as the layers below it show them.

use super::{
    OF_CALLS, Below, Contents, Fact, FactLink, Line, Place, STEP, Sheet, SheetCard, SheetLink, Spelling, State, Stop, below,
    code::{Code, Count, Layering, Stage, declarations},
    described, file_name, key, last, parent, parse, stamped, words,
};
use crate::{
    diagram::{Diagram, Files, Reading},
    links_file::{self, DOCUMENT_ROLES, LinksFile},
    model::Assembly,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::Metadata,
    io::{ErrorKind, Read as _},
    path::Path,
    sync::Arc,
    time::SystemTime,
};

/// A module that holds no other module shows this many files in its own
/// layer. With more it gets a card for all of them.
const ON_A_LEAF: usize = 12;
const MOST_BANDS: usize = 16;
/// A band with more files than this shows their folders instead.
const MOST_IN_A_BAND: usize = 24;
/// More folders of a band, or files of a folder, than this stand in parts.
const MOST_TOGETHER: usize = 64;
/// How many names of its links a file shows that the index does not have.
const MOST_NAMED: usize = 24;
/// How much of a folder's path a card shows, from its end.
const FOLDER_LENGTH: usize = 26;
/// How much of a file is read to tell whether it is text.
const BEGINNING: u64 = 8 * 1024;
/// How many other modules the calls out of one are shown to.
const MOST_MODULES: usize = 24;
const OTHER_ROLES: &str = "Other roles";
const OTHER_MODULES: &str = "Other modules";
/// The parts of a layer for calls to files of no module, and for the calls
/// to the modules past the most.
pub(super) const NOT_LINKED: &str = "files not in the graph";
const REST: &str = "rest";

/// One link of the links file to a project file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLink {
    pub id: String,
    pub path: String,
    pub symbol: Option<String>,
    pub line: Option<u64>,
    pub role: String,
    pub note: Option<String>,
    pub accepted: bool,
    /// The point of the module it is about.
    pub contact: Option<String>,
    /// The digest of the file when it was linked.
    pub sha256: Option<String>,
    /// The occurrences it is linked to, every copy of a linked definition
    /// included.
    pub modules: Vec<String>,
    /// What `LinksFile::stated` says of it.
    pub stated: String,
}

/// The links to files in the order of the links file. One the engineer
/// dismissed, or one to nothing `assembly` has, is left out.
pub fn files(file: &LinksFile, assembly: &Assembly) -> Vec<FileLink> {
    // A link to a definition is to every copy of that revision of it. Not
    // every design writes revisions.
    let mut copies: HashMap<&str, Vec<(Option<&str>, &str)>> = HashMap::new();
    for instance in &assembly.instances {
        let (definition, revision) = match instance.kind().split_once('@') {
            Some((definition, revision)) => (definition, Some(revision)),
            None => (instance.kind(), None),
        };
        copies.entry(definition).or_default().push((revision, &instance.id));
    }
    let copies_of = |(definition, wanted): (&str, Option<&str>)| -> Vec<&str> {
        let of = copies.get(definition).into_iter().flatten();
        of.filter(|(revision, _)| wanted.is_none() || revision.is_none() || *revision == wanted).map(|(_, id)| *id).collect()
    };
    let known: HashSet<&str> = assembly.instances.iter().map(|instance| instance.id.as_str()).collect();
    let linked = file.known_links().filter(|link| file.review(link) != Some("disputed"));
    linked
        .filter_map(|link| {
            let modules: Vec<&str> = match (&link.subject.occurrence, link.subject.definition()) {
                (Some(occurrence), _) => known.get(occurrence.as_str()).copied().into_iter().collect(),
                (None, Some(definition)) => copies_of(definition),
                (None, None) => Vec::new(),
            };
            (!modules.is_empty() && !link.target.path.is_empty()).then(|| FileLink {
                id: link.id.clone(),
                path: link.target.path.clone(),
                symbol: link.target.symbol.clone().filter(|symbol| !symbol.is_empty()),
                line: link.target.line,
                role: if link.role.trim().is_empty() { "no role".to_owned() } else { link.role.clone() },
                note: link.note.clone().filter(|note| !note.trim().is_empty()),
                accepted: file.review(link) == Some("accepted"),
                contact: link.subject.contact.clone(),
                sha256: link.target.sha256.clone(),
                modules: modules.into_iter().map(str::to_owned).collect(),
                stated: file.stated(link),
            })
        })
        .collect()
}

/// What the project folder says about the file of a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// It is there, and the link does not say what it was.
    NoDigest,
    /// It cannot be told: outside the project folder, or unreadable.
    Unread,
    /// It is there, and Studio makes no digest of so much.
    TooLarge,
    Same,
    Differs,
    Missing,
}

impl Found {
    pub(super) fn words(self) -> &'static str {
        match self {
            Self::NoDigest | Self::Unread | Self::TooLarge => "not checked",
            Self::Same => "unchanged",
            Self::Differs => "changed since",
            Self::Missing => "missing",
        }
    }

    /// Why nothing says whether the file is still what was linked.
    fn unchecked(self) -> Option<String> {
        match self {
            Self::NoDigest => Some("Not checked: the link has no digest".to_owned()),
            Self::Unread => Some("Not checked: the file cannot be read".to_owned()),
            Self::TooLarge => Some(format!("Not checked: Studio compares files of up to {} MiB", links_file::MAX_HASHED_BYTES >> 20)),
            Self::Same | Self::Differs | Self::Missing => None,
        }
    }
}

/// What was read of files by their path, each with the time and the length the
/// file had. It holds while the file on disk has them.
struct Kept<T>(HashMap<String, (Option<SystemTime>, u64, T)>);

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T> Kept<T> {
    fn get(&self, path: &str, now: &Metadata) -> Option<&T> {
        let (time, length, read) = self.0.get(path)?;
        (time.is_some() && *time == now.modified().ok() && *length == now.len()).then_some(read)
    }

    fn insert(&mut self, path: &str, now: &Metadata, read: T) {
        self.0.insert(path.to_owned(), (now.modified().ok(), now.len(), read));
    }
}

/// What was read of the files the design names.
#[derive(Default)]
pub struct Digests {
    readings: Kept<Option<Reading>>,
    /// Whether a linked file is text.
    texts: Kept<bool>,
}

/// What the project folder says about everything that names a file of it.
#[derive(Default)]
pub struct Checked {
    pub links: Vec<Found>,
    /// Of each diagram, each of its sources.
    pub diagrams: Vec<Vec<Found>>,
    /// The files suggested diagrams name.
    pub files: Files,
    /// The linked files that are text.
    pub texts: HashSet<String>,
}

impl Digests {
    pub fn forget(&mut self, path: &str) {
        self.readings.0.remove(path);
        self.texts.0.remove(path);
    }

    /// Compares each link with its file under `root`. Reads the disk.
    pub fn compare(&mut self, root: &Path, links: &[FileLink]) -> Vec<Found> {
        self.check(root, links, &[], &BTreeSet::new()).links
    }

    /// The same with the sources of kept diagrams, and reads the files at
    /// `paths`. Nothing else is remembered for the next time.
    pub fn check(&mut self, root: &Path, links: &[FileLink], diagrams: &[&Diagram], paths: &BTreeSet<&str>) -> Checked {
        let recorded = links.iter().map(|link| (link.path.as_str(), link.sha256.as_deref()));
        let sources = |diagram: &&Diagram| diagram.sources.iter().map(|source| (source.path.clone(), source.sha256.clone())).collect::<Vec<_>>();
        let sources: Vec<Vec<(String, String)>> = diagrams.iter().map(sources).collect();
        // A project folder that cannot be read says nothing about its files.
        let Ok(folder) = std::fs::canonicalize(root) else {
            return Checked {
                links: vec![Found::Unread; links.len()],
                diagrams: sources.iter().map(|sources| vec![Found::Unread; sources.len()]).collect(),
                files: paths.iter().map(|path| ((*path).to_owned(), Err("The project folder cannot be read".to_owned()))).collect(),
                texts: HashSet::new(),
            };
        };
        let linked: HashSet<&str> = links.iter().map(|link| link.path.as_str()).collect();
        let mut named: HashSet<&str> = linked.iter().chain(paths).copied().collect();
        named.extend(sources.iter().flatten().map(|(path, _)| path.as_str()));
        self.readings.0.retain(|path, _| named.contains(path.as_str()));
        self.texts.0.retain(|path, _| linked.contains(path.as_str()));
        let files = paths.iter().map(|path| {
            let read = self.read(&folder, path).map_err(|found| match found {
                Found::Missing => format!("{path} is not a file in the project folder"),
                Found::TooLarge => format!("{path} is larger than {} MiB", links_file::MAX_HASHED_BYTES >> 20),
                _ => format!("{path} cannot be read as a file of the project folder"),
            });
            ((*path).to_owned(), read)
        });
        let files = files.collect();
        Checked {
            files,
            texts: linked.into_iter().filter(|path| self.is_text(&folder, path)).map(str::to_owned).collect(),
            links: recorded.map(|(path, recorded)| self.found(&folder, path, recorded)).collect(),
            diagrams: sources.iter().map(|sources| sources.iter().map(|(path, recorded)| self.found(&folder, path, Some(recorded))).collect()).collect(),
        }
    }

    fn found(&mut self, folder: &Path, path: &str, recorded: Option<&str>) -> Found {
        let Some(recorded) = recorded else {
            return stat(folder, path).map_or_else(|found| found, |_| Found::NoDigest);
        };
        match self.read(folder, path) {
            Ok(read) if read.sha256.eq_ignore_ascii_case(recorded) => Found::Same,
            Ok(_) => Found::Differs,
            Err(found) => found,
        }
    }

    /// Reads the file `path` of `folder` unless that was done, or tells what
    /// was found instead.
    fn read(&mut self, folder: &Path, path: &str) -> Result<Reading, Found> {
        let now = stat(folder, path)?;
        if now.len() > links_file::MAX_HASHED_BYTES {
            return Err(Found::TooLarge);
        }
        let read = match self.readings.get(path, &now) {
            Some(read) => read.clone(),
            None => {
                let read = links_file::target_reading(folder, path).ok().flatten();
                self.readings.insert(path, &now, read.clone());
                read
            }
        };
        read.ok_or(Found::Unread)
    }

    /// Whether the file `path` of `folder` is there and is text.
    fn is_text(&mut self, folder: &Path, path: &str) -> bool {
        let Ok(now) = stat(folder, path) else { return false };
        if let Some(text) = self.texts.get(path, &now) {
            return *text;
        }
        let text = begins_as_text(&folder.join(path)).unwrap_or(false);
        self.texts.insert(path, &now, text);
        text
    }
}

fn begins_as_text(path: &Path) -> std::io::Result<bool> {
    let mut beginning = Vec::new();
    std::fs::File::open(path)?.take(BEGINNING).read_to_end(&mut beginning)?;
    Ok(!beginning.contains(&0))
}

/// The file `path` of `folder`, or what was found instead.
fn stat(folder: &Path, path: &str) -> Result<Metadata, Found> {
    links_file::checked_path(path).map_err(|_| Found::Unread)?;
    let resolved = match std::fs::canonicalize(folder.join(path)) {
        Ok(resolved) if resolved.starts_with(folder) => resolved,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(Found::Missing),
        _ => return Err(Found::Unread),
    };
    std::fs::metadata(&resolved).ok().filter(Metadata::is_file).ok_or(Found::Unread)
}

/// What else the layers are made from.
#[derive(Clone, Copy)]
pub struct OfCode<'a> {
    pub code: Option<&'a Code>,
    pub stage: &'a Stage,
    /// Whether the index reads files such as this one.
    pub indexes: &'a dyn Fn(&str) -> bool,
    /// What a module is called.
    pub name: &'a dyn Fn(&str) -> String,
    pub spelling: Spelling,
}

impl OfCode<'_> {
    /// How many declarations `files` have, or why nobody knows.
    fn declared(&self, files: &[&Linked]) -> Option<String> {
        match (self.code, self.stage) {
            _ if !files.iter().any(|file| (self.indexes)(file.path)) => None,
            (Some(code), _) => Some(declarations(files.iter().map(|file| code.declared(file.path)).sum())),
            (None, Stage::Idle) => None,
            (None, Stage::Failed(_)) => Some("declarations unavailable".to_owned()),
            (None, Stage::Indexing | Stage::Ready) => Some("indexing".to_owned()),
        }
    }
}

/// What the files add to the layers of the modules, and the layers below.
#[derive(Default)]
pub struct Layers {
    pub(super) cards: HashMap<String, Vec<SheetCard>>,
    pub(super) sheets: HashMap<String, Sheet>,
    /// The layers of each file card from its own down.
    pub(super) contents: HashMap<String, Contents>,
    /// The files the index reads or would read.
    pub(super) indexed: HashSet<String>,
    pub(super) spelling: Spelling,
    /// What to say of the modules that are a chip without a catalog.
    pub(super) without: HashMap<String, Vec<String>>,
    /// The part each card of a chip is about, by its key.
    pub(super) parts: HashMap<String, String>,
    /// How many files are linked to each module.
    pub(super) linked: HashMap<String, usize>,
}

impl Layers {
    /// Says of the cards of the files at `paths` that they are text.
    pub fn note_texts(&mut self, paths: &HashSet<String>) {
        let cards = self.cards.values_mut().chain(self.sheets.values_mut().map(|sheet| &mut sheet.cards));
        for card in cards.flatten() {
            card.is_text = card.file().is_some_and(|path| paths.contains(path));
        }
    }
}

/// The layers below file cards that are made already.
#[derive(Default)]
struct Made {
    /// What a file declares, by its path and how deep its card lies.
    shared: HashMap<(String, usize), Arc<Below>>,
    /// The same with what these links say in it, for a module that is only
    /// planned or not.
    own: HashMap<(usize, bool, Vec<*const FileLink>), Arc<Below>>,
    /// What the index says of a file.
    of_index: HashMap<String, Arc<[Fact]>>,
}

/// A file with its links of one module, in the order of the links file.
struct Linked<'a> {
    path: &'a str,
    links: Vec<(&'a FileLink, Found)>,
}

impl Linked<'_> {
    /// The role of its first link, which decides its band.
    fn role(&self) -> &str {
        self.links.first().map_or("", |(link, _)| link.role.as_str())
    }

    fn state(&self, planned: bool) -> State {
        let accepted = || self.links.iter().filter(|(link, _)| link.accepted).map(|(_, found)| *found);
        if self.links.iter().any(|(_, found)| *found == Found::Missing) {
            return if planned { State::Planned } else { State::Missing };
        }
        if accepted().next().is_none() {
            State::Proposed
        } else if accepted().any(|found| found == Found::Differs) {
            State::Changed
        } else if accepted().all(|found| found == Found::Same) {
            State::Plain
        } else {
            State::NotChecked
        }
    }
}

/// The cards and layers of the files in `links`. `found` says of each link
/// what `Digests::compare` found.
pub fn layers(links: &[FileLink], found: &[Found], assembly: &Assembly, known: OfCode) -> Layers {
    let parents: HashMap<&str, Option<&str>> =
        assembly.instances.iter().map(|instance| (instance.id.as_str(), instance.parent.as_deref())).collect();
    let not_built: HashSet<&str> =
        assembly.instances.iter().filter(|instance| !instance.operational()).map(|instance| instance.id.as_str()).collect();
    let holders: HashSet<&str> = parents.values().copied().flatten().collect();
    let around = |module| std::iter::successors(Some(module), |module: &&str| parents.get(*module).copied().flatten());

    let mut own: BTreeMap<&str, Vec<(&FileLink, Found)>> = BTreeMap::new();
    let mut within: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (link, found) in links.iter().zip(found) {
        for module in &link.modules {
            own.entry(module).or_default().push((link, *found));
            for holder in around(module).skip(1) {
                within.entry(holder).or_default().insert(&link.path);
            }
        }
    }
    let mut roles = vec!["implements"];
    for link in links {
        let role = link.role.as_str();
        if role != "tests" && !DOCUMENT_ROLES.contains(&role) && !roles.contains(&role) {
            roles.push(role);
        }
    }
    roles.push("tests");
    roles.extend(DOCUMENT_ROLES);

    // A function is a destination in its own right. Only an explicit file
    // link puts all its declarations and their calls on this module.
    let mut functions = BTreeMap::new();
    let mut whole_files = HashSet::new();
    let mut targets = HashMap::new();
    let own: BTreeMap<&str, Vec<Linked>> = own
        .into_iter()
        .map(|(module, links)| {
            let mut files: BTreeMap<String, Linked> = BTreeMap::new();
            for (link, found) in links {
                let file = files.entry(known.spelling.key(&link.path)).or_insert_with(|| Linked { path: &link.path, links: Vec::new() });
                file.links.push((link, found));
            }
            let mut direct = BTreeMap::new();
            for file in files.values_mut() {
                if (known.indexes)(file.path) && file.links.iter().all(|(link, _)| link.symbol.is_some()) {
                    let path = file.path;
                    file.links.retain(|&(link, found)| {
                        let Some(symbol) = link.symbol.as_deref() else { return true };
                        let code = known.code.filter(|_| found != Found::Missing);
                        let at = code.and_then(|code| code.named(path, symbol, link.line));
                        let declared = at.and_then(|at| code?.get(at));
                        if declared.is_some_and(|declared| !declared.kind.callable()) {
                            return true;
                        }
                        if let Some(at) = at {
                            targets.entry(at).or_insert(module);
                        }
                        let id = declared.map_or(symbol, |declared| declared.id.as_str());
                        let group = direct.entry((path, id, at)).or_insert_with(|| Linked { path, links: Vec::new() });
                        group.links.push((link, found));
                        false
                    });
                }
            }
            if !direct.is_empty() {
                functions.insert(module, direct);
            }
            files.retain(|_, file| !file.links.is_empty());
            whole_files.extend(files.keys().map(|path| (module, path.clone())));
            (module, files.into_values().collect())
        })
        .collect();
    let mut owners: HashMap<String, &str> = HashMap::new();
    for link in links {
        let path = known.spelling.key(&link.path);
        if let Some(module) = link.modules.iter().map(String::as_str).find(|module| whole_files.contains(&(*module, path.clone()))) {
            owners.entry(path).or_insert(module);
        }
    }
    let direct = |module: &str, files: &[Linked]| !holders.contains(module) && files.len() <= ON_A_LEAF;
    let layer_of: HashMap<&str, String> = own
        .iter()
        .map(|(module, files)| (*module, if direct(module, files) || functions.contains_key(module) { (*module).to_owned() } else { below(module, &Stop::Files) }))
        .collect();

    let there = links.iter().zip(found).filter(|(link, found)| **found != Found::Missing && (known.indexes)(&link.path));
    let indexed = there.map(|(link, _)| known.spelling.key(&link.path)).collect();
    let mut made = Layers { indexed, spelling: known.spelling, ..Layers::default() };
    let mut already = Made::default();
    for (module, files) in &own {
        made.linked.insert((*module).to_owned(), files.len());
        let planned = around(module).any(|module| not_built.contains(module));
        let mut maker = Maker { planned, known, targets: &targets, owners: &owners, layer_of: &layer_of, made: &mut made, already: &mut already };
        let module = *module;
        let mut cards = if files.is_empty() {
            Vec::new()
        } else if direct(module, files) {
            let cards = files.iter().map(|file| maker.file(module, file, true)).collect();
            maker.calls_of_a_leaf(module, files, cards)
        } else {
            vec![maker.all(module, files, &roles, within.get(module).map_or(0, HashSet::len))]
        };
        if let Some(direct) = functions.remove(module) {
            let group = direct.len() > ON_A_LEAF;
            let stop = Stop::Part { name: "functions".to_owned() };
            let layer = if group { below(module, &stop) } else { module.to_owned() };
            let functions = direct.into_iter().map(|((_, name, at), linked)| maker.function(&layer, &linked, name, at));
            if group {
                let functions = functions.collect();
                cards.push(maker.function_group(module, stop, "Functions".to_owned(), functions));
            } else {
                cards.extend(functions);
            }
        }
        made.cards.insert(module.to_owned(), cards);
    }
    made
}

fn counted(count: usize, one: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {one}s") }
}

pub(super) fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(folder, _)| folder)
}

/// The end of a folder's path, where the paths of one project differ.
fn folder_name(folder: &str) -> String {
    if folder == "." {
        return "Project folder".to_owned();
    }
    if folder.chars().count() <= FOLDER_LENGTH {
        return folder.to_owned();
    }
    let mut shown = file_name(folder);
    for (at, _) in folder.rmatch_indices('/').skip(1) {
        let longer = folder.get(at + 1..).unwrap_or(folder);
        if longer.chars().count() > FOLDER_LENGTH {
            break;
        }
        shown = longer;
    }
    format!("\u{2026}/{shown}")
}

/// What to know of many files at once: what needs a look, the worst first,
/// and whether any could not be compared.
fn overall(states: &[State]) -> (Vec<String>, State) {
    let of = |wanted: State| states.iter().filter(|state| **state == wanted).count();
    let shown = [
        (State::Missing, "missing"),
        (State::Changed, "changed"),
        (State::Proposed, "proposed"),
        (State::Planned, "planned"),
    ];
    let counts = shown.into_iter().filter(|(state, _)| of(*state) > 0);
    let counts = counts.map(|(state, word)| format!("{} {word}", of(state))).collect();
    (counts, if of(State::NotChecked) > 0 { State::NotChecked } else { State::Plain })
}

/// The first and the last of `names`.
pub(super) fn ends(names: impl Iterator<Item = String>) -> String {
    let names: Vec<String> = names.collect();
    match names.as_slice() {
        [first, .., last] => format!("{first} to {last}"),
        [only] => only.clone(),
        [] => String::new(),
    }
}

pub(super) fn line(text: impl Into<String>) -> Fact {
    Fact { text: text.into(), ..Fact::default() }
}

/// What the detail pane says of a link.
fn link_facts(link: &FileLink, found: Found) -> Vec<Fact> {
    let mut text = link.role.clone();
    for (join, part) in [(" · ", &link.symbol), (" at ", &link.contact)] {
        if let Some(part) = part {
            text = text + join + part;
        }
    }
    let note = format!("{}, {}", if link.accepted { "accepted" } else { "proposed" }, found.words());
    let of = FactLink { id: link.id.clone(), role: link.role.clone(), accepted: link.accepted, stated: link.stated.clone() };
    let mut facts = vec![Fact { text, note, link: Some(of), opens: None }];
    facts.extend(link.note.as_deref().map(line));
    if link.modules.len() > 1 {
        facts.push(line(format!("Linked to all {} modules of this kind", link.modules.len())));
    }
    facts
}

/// How many of `count` each card stands for, so that they fit together.
pub(super) fn share(count: usize) -> usize {
    std::iter::successors(Some(1), |share| Some(share * MOST_TOGETHER)).find(|share| count.div_ceil(*share) <= MOST_TOGETHER).unwrap_or(count.max(1))
}

/// The calls out of one module to another, or to files of none.
#[derive(Default)]
struct Leaving<'a> {
    calls: usize,
    /// How many of them each file makes.
    files: BTreeMap<&'a str, usize>,
    /// The files of none that they lead to, each with how many of them each
    /// file makes.
    called: BTreeMap<&'a str, BTreeMap<&'a str, usize>>,
}

/// What joins the cards of a layer of files.
#[derive(Default)]
struct Joined<'a> {
    /// Between two cards, by position.
    links: BTreeMap<(usize, usize), Count>,
    /// From a card to a module, or to none.
    leaving: BTreeMap<(usize, Option<&'a str>), Leaving<'a>>,
}

/// Makes the cards and layers of one module's files.
struct Maker<'a> {
    /// The module does not exist yet, so neither need its files.
    planned: bool,
    known: OfCode<'a>,
    /// Direct links own only calls to this exact declaration.
    targets: &'a HashMap<u32, &'a str>,
    /// The first module each file is linked to.
    owners: &'a HashMap<String, &'a str>,
    /// The layer that shows the files of a module.
    layer_of: &'a HashMap<&'a str, String>,
    made: &'a mut Layers,
    already: &'a mut Made,
}

impl<'a> Maker<'a> {
    /// What the declarations of the files in `cards` have to do with each
    /// other and with other files.
    fn joined<'f>(&self, cards: &[Vec<&'f str>]) -> Joined<'f>
    where
        'a: 'f,
    {
        let mut joined = Joined::default();
        let Some(code) = self.known.code else { return joined };
        let spelling = self.known.spelling;
        let paths = cards.iter().enumerate().flat_map(|(slot, paths)| paths.iter().map(move |path| (spelling.key(path), slot)));
        let slots: HashMap<String, usize> = paths.collect();
        for (slot, path) in cards.iter().enumerate().flat_map(|(slot, paths)| paths.iter().map(move |path| (slot, *path))) {
            for relation in code.of_file(path).iter().flat_map(|at| code.outward(*at)) {
                let Some(called) = code.get(relation.to).map(|target| target.path.as_str()) else { continue };
                let target = spelling.key(called);
                match slots.get(&target) {
                    Some(to) if *to != slot => joined.links.entry((slot, *to)).or_default().add(relation.call),
                    None if relation.call => {
                        let owner = self.targets.get(&relation.to).or_else(|| self.owners.get(&target)).copied();
                        let leaving = joined.leaving.entry((slot, owner)).or_default();
                        leaving.calls += 1;
                        *leaving.files.entry(path).or_default() += 1;
                        if owner.is_none() {
                            *leaving.called.entry(called).or_default().entry(path).or_default() += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        joined
    }

    /// The files on a leaf stand under its points without lines, so each
    /// card lists what joins it to the others. The cards for other modules
    /// stand after them.
    fn calls_of_a_leaf(&mut self, module: &str, files: &[Linked], mut cards: Vec<SheetCard>) -> Vec<SheetCard> {
        let groups: Vec<Vec<&str>> = files.iter().map(|file| vec![file.path]).collect();
        let Joined { links, leaving } = self.joined(&groups);
        let callers: HashSet<usize> = links.keys().map(|(from, _)| *from).chain(leaving.keys().map(|(from, _)| *from)).collect();
        for ((from, to), count) in links {
            let Some((name, stop)) = cards.get(to).map(|card| (card.title.clone(), card.stop.clone())) else { continue };
            if let Some(card) = cards.get_mut(from) {
                card.facts.push(Fact { text: format!("To {name}"), note: count.words(), opens: Some(below(module, &stop)), link: None });
            }
        }
        for ((from, to), leaving) in &leaving {
            if let Some(card) = cards.get_mut(*from) {
                card.facts.push(self.leaving_fact(*to, leaving.calls));
            }
        }
        let mut all = Sheet { cards, ..Sheet::default() };
        self.other_modules(module, leaving, None, &mut all);
        // They are on the layer of the module, which says nothing of calls.
        for (at, card) in all.cards.iter_mut().enumerate() {
            if at >= files.len() || callers.contains(&at) {
                card.facts.push(line(OF_CALLS));
            }
        }
        all.cards
    }

    fn leaving_fact(&self, to: Option<&str>, calls: usize) -> Fact {
        let text = to.map_or_else(|| "To files not in the graph".to_owned(), |to| format!("To {}", (self.known.name)(to)));
        let opens = to.and_then(|to| self.layer_of.get(to)).cloned();
        Fact { text, note: Count::of_calls(calls).words(), opens, link: None }
    }

    /// The cards on `layer` for the modules that calls from its other cards
    /// lead to, the most called first, with the lines to them.
    fn other_modules<'f>(
        &mut self,
        layer: &str,
        leaving: BTreeMap<(usize, Option<&'f str>), Leaving<'f>>,
        band: Option<usize>,
        sheet: &mut Sheet,
    ) {
        let mut modules: BTreeMap<Option<&str>, (Leaving, BTreeMap<usize, usize>)> = BTreeMap::new();
        for ((slot, module), leaving) in leaving {
            let (all, slots) = modules.entry(module).or_default();
            all.calls += leaving.calls;
            for (file, calls) in leaving.files {
                *all.files.entry(file).or_default() += calls;
            }
            for (called, from) in leaving.called {
                let all = all.called.entry(called).or_default();
                from.into_iter().for_each(|(file, calls)| *all.entry(file).or_default() += calls);
            }
            slots.insert(slot, leaving.calls);
        }
        if modules.is_empty() {
            return;
        }
        let mut modules: Vec<_> = modules.into_iter().collect();
        modules.sort_by_key(|(module, (leaving, _))| (module.is_none(), std::cmp::Reverse(leaving.calls)));
        let words = |calls: usize| Count::of_calls(calls).words();
        // The files no module links always have their card: only there can
        // they be opened.
        let unlinked = modules.pop_if(|(module, _)| module.is_none());
        let room = MOST_MODULES - usize::from(unlinked.is_some());
        let past = if modules.len() > room { modules.split_off(room - 1) } else { Vec::new() };
        for (module, (leaving, slots)) in modules.into_iter().chain(unlinked) {
            let mut files: Vec<(&str, usize)> = leaving.files.into_iter().collect();
            files.sort_by_key(|(_, calls)| std::cmp::Reverse(*calls));
            let from = files.iter().map(|(file, calls)| Fact { text: format!("From {}", file_name(file)), note: words(*calls), ..Fact::default() });
            let (stop, title) = match module {
                Some(module) => (Stop::Module { id: module.to_owned() }, format!("to {}", (self.known.name)(module))),
                None => (Stop::Part { name: NOT_LINKED.to_owned() }, "Not in the graph".to_owned()),
            };
            let called = counted(leaving.called.len(), "file");
            if module.is_none() {
                let mut left_out = vec!["Only the folders that hold linked files are read".to_owned()];
                left_out.extend(self.known.code.iter().flat_map(|code| code.notes().iter().cloned()));
                self.not_linked(below(layer, &stop), title.clone(), &left_out, leaving.called.into_iter().collect());
            }
            let card = sheet.cards.len();
            sheet.links.extend(slots.into_iter().map(|(slot, calls)| SheetLink { line: Line::Selected, ..Count::of_calls(calls).link(slot, card) }));
            sheet.cards.push(SheetCard {
                meta: match module {
                    Some(_) => words(leaving.calls),
                    None => format!("{called} \u{b7} {}", words(leaving.calls)),
                },
                band,
                has_inside: module.is_none(),
                about: match module {
                    Some(_) => format!("{} from {} of this module", words(leaving.calls), counted(files.len(), "file")),
                    None => format!("{called} that this module calls and no module of the graph links"),
                },
                leads: module.and_then(|module| self.layer_of.get(module)).cloned(),
                facts: from.collect(),
                ..SheetCard::named(stop, title)
            });
        }
        if !past.is_empty() {
            let calls = past.iter().map(|(_, (leaving, _))| leaving.calls).sum();
            sheet.cards.push(SheetCard {
                meta: words(calls),
                band,
                facts: past.iter().map(|(module, (leaving, _))| self.leaving_fact(*module, leaving.calls)).collect(),
                ..SheetCard::named(Stop::Part { name: REST.to_owned() }, format!("to {} more", counted(past.len(), "module")))
            });
        }
    }

    /// The layer `key` of the files that are called and that no module links,
    /// each with how many of the calls each file makes. More than fit stand in
    /// parts. `left_out` says which files are not looked for.
    fn not_linked(&mut self, key: String, title: String, left_out: &[String], mut files: Vec<(&str, BTreeMap<&str, usize>)>) {
        let share = share(files.len());
        let calls = |from: &BTreeMap<&str, usize>| from.values().sum::<usize>();
        let words = |calls: usize| Count::of_calls(calls).words();
        if share == 1 {
            files.sort_by_key(|(_, from)| std::cmp::Reverse(calls(from)));
        }
        let note = format!("{} no module links", counted(files.len(), "file"));
        let mut sheet = Sheet { title, note, calls: true, left_out: left_out.to_vec(), ..Sheet::default() };
        for (index, part) in files.chunks(share).enumerate() {
            sheet.cards.push(match part {
                [(path, from)] if share == 1 => {
                    let mut facts = vec![line(*path), line("No module of this graph links it")];
                    facts.extend(from.iter().map(|(file, calls)| Fact {
                        text: format!("From {}", file_name(file)),
                        note: words(*calls),
                        ..Fact::default()
                    }));
                    let place = Place { path: (*path).to_owned(), line: None, symbol: None };
                    let meta = [words(calls(from)), folder_name(folder(path))].join(" \u{b7} ");
                    SheetCard { meta, place: Some(place), facts, ..SheetCard::named(Stop::File { path: (*path).to_owned() }, file_name(path).to_owned()) }
                }
                _ => {
                    let title = ends(part.iter().map(|(path, _)| file_name(path).to_owned()));
                    let stop = Stop::Part { name: (index + 1).to_string() };
                    self.not_linked(below(&key, &stop), title.clone(), left_out, part.to_vec());
                    SheetCard { meta: counted(part.len(), "file"), has_inside: true, ..SheetCard::named(stop, title) }
                }
            });
        }
        self.made.sheets.insert(key, sheet);
    }

    /// Whether the index knows something of `files`, and with that their calls.
    fn reads(&self, files: &[&Linked]) -> bool {
        self.known.code.is_some_and(|code| files.iter().any(|file| !code.of_file(file.path).is_empty()))
    }

    /// What a layer of `files` leaves out.
    fn left_out(&self, files: &[&Linked]) -> Vec<String> {
        let mut left_out = Vec::new();
        if let Some(code) = self.known.code {
            left_out.extend(code.notes().iter().cloned());
            left_out.extend(code.unknown(files.iter().flat_map(|file| code.of_file(file.path)).copied()));
        }
        let other: Vec<&str> = files.iter().map(|file| file.path).filter(|path| !(self.known.indexes)(path)).collect();
        if !other.is_empty() && *self.known.stage != Stage::Idle {
            left_out.push(format!("Not indexed by bkpt-code: {}", counted(other.len(), "file")));
        }
        left_out
    }

    /// The layers of `file` from `inside`, that of its card, down. `code` is
    /// there where it declares something, `marked` are its links to what has
    /// a card, and `named` are cards for what else its links name.
    fn contents(&mut self, inside: &str, file: &Linked, code: Option<&Code>, marked: &BTreeMap<u32, Linked>, mut named: Vec<SheetCard>) -> Contents {
        let depth = inside.matches(STEP).count();
        let shared = code.map(|code| {
            let make = || {
                let mut made = HashMap::new();
                Layering { code, made: &mut made }.file(inside, file.path);
                Arc::new(Below::new(inside, made))
            };
            self.already.shared.entry((file.path.to_owned(), depth)).or_insert_with(make).clone()
        });
        let shared = shared.unwrap_or_default();
        if marked.is_empty() && named.is_empty() {
            return Contents { shared, own: Arc::default() };
        }
        let links = file.links.iter().map(|(link, _)| std::ptr::from_ref(*link)).collect();
        let planned = self.planned;
        let own = self.already.own.entry((depth, planned, links)).or_insert_with(|| {
            let mut sheets: HashMap<&str, Sheet> = HashMap::new();
            for (at, linked) in marked {
                let Some(declared) = code.and_then(|code| code.get(*at)) else { continue };
                let card = shared.called.get(&described(&declared.path, &declared.id));
                let Some((layer, stop)) = card.and_then(|card| parent(card).zip(last(card))) else { continue };
                let Some((_, sheet)) = shared.sheets.get(layer) else { continue };
                let sheet = sheets.entry(layer).or_insert_with(|| Sheet::clone(sheet));
                let Some(card) = sheet.cards.iter_mut().find(|card| card.stop == stop) else { continue };
                card.state = linked.state(planned);
                card.mark = "Linked".to_owned();
                // After how it is written and where.
                let at = card.facts.iter().position(|fact| fact.text == declared.path).map_or(0, |at| at + 1);
                card.facts.splice(at..at, linked.links.iter().flat_map(|(link, found)| link_facts(link, *found)));
            }
            let called = named.iter().map(|card| (words(std::slice::from_ref(&card.stop)), below("", &card.stop))).collect();
            if !named.is_empty() {
                let sheet = sheets.entry("").or_insert_with(|| match shared.sheets.get("") {
                    Some((_, sheet)) => Sheet::clone(sheet),
                    None => Sheet { title: file_name(file.path).to_owned(), note: folder(file.path).to_owned(), ..Sheet::default() },
                });
                let more = named.len().saturating_sub(MOST_NAMED);
                named.truncate(MOST_NAMED);
                sheet.links.iter_mut().flat_map(|link| [&mut link.from, &mut link.to]).for_each(|slot| *slot += named.len());
                sheet.loops.iter_mut().for_each(|(slot, _)| *slot += named.len());
                sheet.cards.splice(0..0, std::mem::take(&mut named));
                if more > 0 {
                    sheet.left_out.insert(0, format!("Named by its links: {more} more"));
                }
            }
            Arc::new(Below { sheets: sheets.into_iter().map(|(layer, sheet)| (layer.to_owned(), stamped(sheet))).collect(), called })
        });
        Contents { own: own.clone(), shared }
    }

    /// Keep large sets navigable using the same parts as folders.
    fn function_group(&mut self, layer: &str, stop: Stop, title: String, cards: Vec<SheetCard>) -> SheetCard {
        let key = below(layer, &stop);
        let meta = counted(cards.len(), "symbol");
        let share = share(cards.len());
        let cards = if share == 1 {
            cards
        } else {
            cards.chunks(share).enumerate().map(|(index, part)| {
                let title = ends(part.iter().map(|card| card.title.clone()));
                let stop = Stop::Part { name: (index + 1).to_string() };
                self.function_group(&key, stop, title, part.to_vec())
            }).collect()
        };
        self.made.sheets.insert(key, Sheet { title: title.clone(), cards, ..Sheet::default() });
        SheetCard { meta, has_inside: true, ..SheetCard::named(stop, title) }
    }

    /// Use the same declaration and text layer as a card inside a file.
    /// Keep the link visible even while the index is being built.
    fn function(&mut self, module: &str, linked: &Linked, name: &str, at: Option<u32>) -> SheetCard {
        let path = linked.path;
        let state = linked.state(self.planned);
        let mut card = if let Some((code, at)) = self.known.code.zip(at) {
            Layering { code, made: &mut self.made.sheets }.card(module, at)
        } else {
            let gone = matches!(state, State::Missing | State::Planned);
            let stop = Stop::Symbol { path: path.to_owned(), id: name.to_owned() };
            let line = linked.links.first().and_then(|(link, _)| link.line);
            SheetCard {
                tag: "symbol".to_owned(),
                mark: if !gone && matches!(self.known.stage, Stage::Ready) && self.known.code.is_some_and(|code| code.omitted(path).is_none()) { "Not found".to_owned() } else { String::new() },
                place: (!gone).then(|| Place { path: path.to_owned(), line, symbol: Some(name.to_owned()) }),
                more: if gone { Arc::default() } else { self.of_index(path) },
                ..SheetCard::named(stop, name.to_owned())
            }
        };
        card.state = state;
        card.meta = match card.place.as_ref().and_then(|place| place.line) {
            Some(line) => format!("{path}:{line}"),
            None => path.to_owned(),
        };
        for (link, found) in &linked.links {
            card.facts.extend(link_facts(link, *found));
            card.facts.extend(found.unchecked().map(line));
        }
        card
    }

    /// The card of one file in `layer`, and the layers below it.
    fn file(&mut self, layer: &str, file: &Linked, tagged: bool) -> SheetCard {
        let stop = Stop::File { path: file.path.to_owned() };
        let state = file.state(self.planned);
        let gone = matches!(state, State::Missing | State::Planned);
        let place = |line: Option<u64>, symbol: Option<&String>| {
            (!gone).then(|| Place { path: file.path.to_owned(), line, symbol: symbol.cloned() })
        };
        // The index can still have a file that is gone.
        let code = self.known.code.filter(|_| !gone);
        let declares = code.is_some_and(|code| !code.of_file(file.path).is_empty());

        // What a link names is marked on its own card where it has one.
        let mut marked: BTreeMap<u32, Linked> = BTreeMap::new();
        let mut named: Vec<SheetCard> = Vec::new();
        for (link, found) in &file.links {
            let Some(symbol) = &link.symbol else { continue };
            let at = code.and_then(|code| code.named(file.path, symbol, link.line));
            if let Some(at) = at.filter(|at| code.is_some_and(|code| code.has_card(*at))) {
                marked.entry(at).or_insert_with(|| Linked { path: file.path, links: Vec::new() }).links.push((*link, *found));
                continue;
            }
            let stop = Stop::Symbol { path: file.path.to_owned(), id: symbol.clone() };
            if named.iter().any(|known| known.stop == stop) {
                continue;
            }
            let alone = Linked { path: file.path, links: vec![(*link, *found)] };
            let known = at.and_then(|at| code?.get(at));
            let at_line = known.map(|declared| u64::from(declared.first_line)).or(link.line);
            let mut facts = link_facts(link, *found);
            if declares && known.is_none() {
                facts.push(line("bkpt-code found nothing of this name in the file"));
            }
            named.push(SheetCard {
                meta: at_line.map_or_else(String::new, |line| format!("line {line}")),
                tag: link.role.clone(),
                about: link.note.clone().unwrap_or_default(),
                state: alone.state(self.planned),
                mark: if declares && known.is_none() { "Not found".to_owned() } else { String::new() },
                place: place(at_line, Some(symbol)),
                facts,
                ..SheetCard::named(stop, symbol.clone())
            });
        }
        let inside = below(layer, &stop);
        // A few constants alone say less than the text they stand in.
        let pictured = code.is_some_and(|code| code.has_cards(file.path));
        let has_inside = pictured || !named.is_empty();
        // Whether it declares anything is not known before there is an index.
        let waits = self.known.code.is_none() && !matches!(self.known.stage, Stage::Failed(_)) && (self.known.indexes)(file.path);
        let has_text = !gone && !pictured && !waits && parse(&inside).is_some();
        let contents = self.contents(&inside, file, code.filter(|_| pictured), &marked, named);

        let mut facts = vec![line(file.path)];
        for (link, found) in &file.links {
            let mut of = link_facts(link, *found);
            let declared = marked.iter().find(|(_, linked)| linked.links.iter().any(|(own, _)| own.id == link.id));
            let declared = declared.and_then(|(at, _)| code?.get(*at));
            let card = declared.and_then(|declared| contents.called(&described(&declared.path, &declared.id)));
            if let Some((first, card)) = of.first_mut().zip(card) {
                first.opens = Some(format!("{inside}{card}"));
            }
            facts.extend(of);
        }
        let mut reasons: Vec<String> = file.links.iter().filter_map(|(_, found)| found.unchecked()).collect();
        reasons.dedup();
        facts.extend(reasons.into_iter().map(line));
        let kinds = code.map(|code| code.kinds(file.path)).unwrap_or_default();
        let more = if gone { Arc::default() } else { self.of_index(file.path) };
        if has_inside {
            self.made.contents.insert(inside, contents);
        }

        let mut notes: Vec<&str> = file.links.iter().filter_map(|(link, _)| link.note.as_deref()).collect();
        notes.dedup();
        let notes = notes.join(" ");
        let about: Vec<&str> = [notes.as_str(), &kinds].into_iter().filter(|part| !part.is_empty()).collect();
        let first = file.links.first().map(|(link, _)| *link);
        let first_line = marked.iter().find(|(_, linked)| linked.links.iter().any(|(own, _)| Some(&own.id) == first.map(|link| &link.id)));
        let first_line = first_line.and_then(|(at, _)| code?.get(*at)).map(|declared| u64::from(declared.first_line));
        SheetCard {
            meta: folder_name(folder(file.path)),
            tag: if tagged { file.role().to_owned() } else { String::new() },
            about: about.join(" \u{b7} "),
            state,
            has_inside,
            has_text,
            place: place(first_line.or(first.and_then(|link| link.line)), first.and_then(|link| link.symbol.as_ref())),
            facts,
            more,
            ..SheetCard::named(stop, file_name(file.path).to_owned())
        }
    }

    /// What the index says of the file, or why it says nothing.
    fn of_index(&mut self, path: &str) -> Arc<[Fact]> {
        if let Some(facts) = self.already.of_index.get(path) {
            return facts.clone();
        }
        let facts: Arc<[Fact]> = self.declared_facts(path).into();
        self.already.of_index.insert(path.to_owned(), facts.clone());
        facts
    }

    fn declared_facts(&self, path: &str) -> Vec<Fact> {
        if !(self.known.indexes)(path) {
            let ending = file_name(path).rsplit_once('.').map(|(_, ending)| format!("No declarations: bkpt-code does not index .{ending} files"));
            return vec![line(ending.unwrap_or_else(|| "No declarations: bkpt-code does not index this file".to_owned()))];
        }
        let mut facts = Vec::new();
        let Some(code) = self.known.code else { return facts };
        if let Some(reason) = code.omitted(path) {
            facts.push(line(format!("bkpt-code left this file out: {reason}")));
        } else if code.of_file(path).is_empty() {
            facts.push(line("bkpt-code found no declarations in it"));
        } else {
            facts.push(Fact { text: code.kinds(path), note: declarations(code.declared(path)), ..Fact::default() });
        }
        facts.extend(code.unknown(code.of_file(path).iter().copied()).map(line));
        facts.extend(code.loose(path));
        facts
    }

    /// A card for several files, with the layer that shows them. Its line has
    /// room for one thing that needs a look.
    fn group(&self, stop: Stop, title: String, files: &[&Linked]) -> SheetCard {
        let states: Vec<State> = files.iter().map(|file| file.state(self.planned)).collect();
        let (counts, state) = overall(&states);
        let meta = std::iter::once(counted(files.len(), "file")).chain(counts.first().cloned()).chain(self.known.declared(files));
        SheetCard {
            meta: meta.collect::<Vec<_>>().join(" · "),
            about: counts.join(", "),
            state,
            has_inside: true,
            ..SheetCard::named(stop, title)
        }
    }

    /// The cards in `layer` for the folders of one role, each with the paths
    /// of its files. More than fit stand in parts.
    fn folders<'f>(&mut self, layer: &str, role: &str, folders: &[(&'f str, Vec<&'f Linked<'f>>)], tagged: bool) -> Vec<(SheetCard, Vec<&'f str>)> {
        let share = share(folders.len());
        let mut cards = Vec::new();
        for (index, part) in folders.chunks(share).enumerate() {
            let files: Vec<&Linked> = part.iter().flat_map(|(_, files)| files.iter().copied()).collect();
            let card = match part {
                [(path, _)] if share == 1 => {
                    let stop = Stop::Folder { band: role.to_owned(), path: (*path).to_owned() };
                    self.of_a_folder(&below(layer, &stop), folder_name(path), role, &files, tagged);
                    let card = self.group(stop, folder_name(path), &files);
                    let about: Vec<&str> = [*path, &card.about].into_iter().filter(|part| !matches!(*part, "" | ".")).collect();
                    SheetCard { about: about.join(": "), ..card }
                }
                _ => {
                    let title = ends(part.iter().map(|(path, _)| folder_name(path)));
                    // The parts of all roles stand together.
                    let stop = Stop::Part { name: format!("{role} {}", index + 1) };
                    let inner = below(layer, &stop);
                    let cards = self.folders(&inner, role, part, tagged);
                    self.together(inner, title.clone(), role, cards, &files);
                    self.group(stop, title, &files)
                }
            };
            cards.push((card, files.iter().map(|file| file.path).collect()));
        }
        cards
    }

    /// The layer `key` of files that share a folder, and those below it. More
    /// than fit stand in parts.
    fn of_a_folder(&mut self, key: &str, title: String, role: &str, files: &[&Linked], tagged: bool) {
        let share = share(files.len());
        let mut cards = Vec::new();
        for (index, part) in files.chunks(share).enumerate() {
            let card = match part {
                [file] if share == 1 => self.file(key, file, tagged),
                _ => {
                    let title = ends(part.iter().map(|file| file_name(file.path).to_owned()));
                    let stop = Stop::Part { name: (index + 1).to_string() };
                    self.of_a_folder(&below(key, &stop), title.clone(), role, part, tagged);
                    self.group(stop, title, part)
                }
            };
            cards.push((card, part.iter().map(|file| file.path).collect()));
        }
        self.together(key.to_owned(), title, role, cards, files);
    }

    /// Makes the layer `key` of `cards`, each with the paths of its share of
    /// `files`, with what joins them.
    fn together(&mut self, key: String, title: String, role: &str, cards: Vec<(SheetCard, Vec<&str>)>, files: &[&Linked]) {
        let (cards, paths): (Vec<SheetCard>, Vec<Vec<&str>>) = cards.into_iter().unzip();
        let Joined { links, leaving } = self.joined(&paths);
        let calls = leaving.values().map(|leaving| leaving.calls).sum();
        let mut left_out = self.left_out(files);
        if calls > 0 {
            left_out.push(format!("{} to outside this layer", Count::of_calls(calls).words()));
        }
        let mut sheet = Sheet {
            title,
            note: format!("{}, {role}", counted(files.len(), "file")),
            cards,
            links: links.into_iter().map(|((from, to), count)| count.link(from, to)).collect(),
            left_out,
            calls: self.reads(files),
            ..Sheet::default()
        };
        sheet.thin();
        self.made.sheets.insert(key, sheet);
    }

    /// The card for all files of `module` and the layers below it. `within`
    /// files more are linked to the modules inside it.
    fn all(&mut self, module: &str, files: &[Linked], roles: &[&str], within: usize) -> SheetCard {
        let layer = below(module, &Stop::Files);
        let mut bands: Vec<(&str, Vec<&Linked>)> = Vec::new();
        for role in roles {
            let of_role: Vec<&Linked> = files.iter().filter(|file| file.role() == *role).collect();
            if !of_role.is_empty() {
                bands.push((role, of_role));
            }
        }
        if bands.len() > MOST_BANDS {
            let mut others: Vec<&Linked> = bands.drain(MOST_BANDS - 1..).flat_map(|(_, files)| files).collect();
            others.sort_by_key(|file| file.path);
            bands.push((OTHER_ROLES, others));
        }
        let (mut cards, mut in_folders, mut folders) = (Vec::new(), 0, 0);
        let mut paths: Vec<Vec<&str>> = Vec::new();
        for (band, (role, files)) in bands.iter().enumerate() {
            let tagged = *role == OTHER_ROLES;
            if files.len() <= MOST_IN_A_BAND {
                paths.extend(files.iter().map(|file| vec![file.path]));
                cards.extend(files.iter().map(|file| SheetCard { band: Some(band), ..self.file(&layer, file, tagged) }));
                continue;
            }
            let mut by_folder: BTreeMap<&str, Vec<&Linked>> = BTreeMap::new();
            for file in files {
                by_folder.entry(folder(file.path)).or_default().push(file);
            }
            in_folders += files.len();
            folders += by_folder.len();
            let by_folder: Vec<(&str, Vec<&Linked>)> = by_folder.into_iter().collect();
            for (card, of_card) in self.folders(&layer, role, &by_folder, tagged) {
                paths.push(of_card);
                cards.push(SheetCard { band: Some(band), ..card });
            }
        }
        let mut note = counted(files.len(), "file");
        if folders > 0 {
            note = format!("{note}, {in_folders} of them in {}", counted(folders, "folder"));
        }
        let every: Vec<&Linked> = files.iter().collect();
        let card = self.group(Stop::Files, "Files".to_owned(), &every);
        let mut about = format!("{} linked to this module", counted(files.len(), "file"));
        if !card.about.is_empty() {
            about = format!("{about} ({})", card.about);
        }
        if within > 0 {
            about = format!("{about}, and {within} in the modules inside");
            note = format!("{note}, and {within} in the modules inside");
        }
        if let Some(declared) = self.known.declared(&every) {
            about = format!("{about} · {declared}");
        }
        let of_roles = bands.iter().map(|(role, files)| Fact { text: (*role).to_owned(), note: counted(files.len(), "file"), ..Fact::default() });
        let card = SheetCard { about, facts: of_roles.collect(), ..card };
        let Joined { links, leaving } = self.joined(&paths);
        let mut sheet = Sheet {
            title: "Files".to_owned(),
            note,
            bands: bands.iter().map(|(role, _)| (*role).to_owned()).collect(),
            cards,
            links: links.into_iter().map(|((from, to), count)| count.link(from, to)).collect(),
            calls: self.reads(&every),
            left_out: self.left_out(&every),
            ..Sheet::default()
        };
        if !leaving.is_empty() {
            self.other_modules(&layer, leaving, Some(sheet.bands.len()), &mut sheet);
            sheet.bands.push(OTHER_MODULES.to_owned());
        }
        sheet.thin();
        self.made.sheets.insert(key(module, &[Stop::Files]), sheet);
        card
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Atlas, parse};
    use super::*;
    use crate::view_file::tests::assembly;
    use anyhow::{Context as _, Result};
    use serde_json::{Value, json};

    const MCU: &str = "root/CH569_MCU";
    const IO: &str = "root/Service_IO";

    fn link(id: &str, module: &str, role: &str, path: &str) -> Value {
        json!({"id": id, "subject": {"occurrence": module}, "role": role, "target": {"path": path}, "evidence": "read"})
    }

    fn links_file(links: Vec<Value>) -> Result<LinksFile> {
        let evidence = |review: &str| json!({"origin": "exact_import", "review": review, "source": "docs/index.md", "locator": "1", "sha256": "aa"});
        Ok(serde_json::from_value(json!({
            "schema": links_file::SCHEMA,
            "links": links,
            "evidence": {"read": evidence("accepted"), "new": evidence("unreviewed"), "not": evidence("disputed")}
        }))?)
    }

    #[test]
    fn a_linked_file_is_text_in_any_language_and_not_when_it_is_binary_or_gone() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let write = |path: &str, bytes: &[u8]| std::fs::write(folder.path().join(path), bytes);
        write("states.py", b"state = IDLE\n")?;
        write("states.md", "# \u{dc}bersicht\n".as_bytes())?;
        write("image.bin", b"\x7fELF\0\0")?;
        let paths = ["states.py", "states.md", "image.bin", "gone.c"];
        let linked = paths.iter().map(|path| link(path, MCU, "implements", path)).collect();
        let assembly = assembly()?;
        let links = files(&links_file(linked)?, &assembly);
        let mut digests = Digests::default();
        let mut offered = || -> Result<Vec<String>> {
            let checked = digests.check(folder.path(), &links, &[], &BTreeSet::new());
            let known = OfCode { code: None, stage: &Stage::Idle, indexes: &|_| false, name: &str::to_owned, spelling: Spelling::default() };
            let mut layers = layers(&links, &checked.links, &assembly, known);
            layers.note_texts(&checked.texts);
            let atlas = Atlas::of(layers, None);
            let mut texts: Vec<String> = atlas.cards(MCU).iter().filter(|card| card.is_text).map(|card| card.title.clone()).collect();
            texts.sort();
            Ok(texts)
        };
        assert_eq!(offered()?, ["states.md", "states.py"]);
        assert_eq!(offered()?, ["states.md", "states.py"], "what was read is kept");
        write("states.py", b"\0\0\0")?;
        write("gone.c", b"int state;\n")?;
        assert_eq!(offered()?, ["gone.c", "states.md"], "and read again when the file is another");
        Ok(())
    }

    fn atlas(links: Vec<Value>, assembly: &Assembly, found: impl Fn(&FileLink) -> Found) -> Result<Atlas> {
        let links = files(&links_file(links)?, assembly);
        let found: Vec<Found> = links.iter().map(found).collect();
        let known = OfCode { code: None, stage: &Stage::Idle, indexes: &|_| true, name: &str::to_owned, spelling: Spelling::default() };
        Ok(Atlas::of(layers(&links, &found, assembly, known), None))
    }

    fn titles(atlas: &Atlas, module: &str) -> Vec<String> {
        atlas.cards(module).iter().map(|card| card.title.clone()).collect()
    }

    fn all_files(module: &str) -> String {
        below(module, &Stop::Files)
    }

    #[test]
    fn each_copy_of_a_definition_shows_the_files_linked_to_it_and_a_dismissed_link_shows_none() -> Result<()> {
        let mut dismissed = link("no", MCU, "implements", "src/other.c");
        dismissed["evidence"] = json!("not");
        let mut shared = link("fid", MCU, "documents", "docs/fiducial.md");
        shared["subject"] = json!({"definition": {"id": "part.fid"}});
        let atlas = atlas(vec![dismissed, shared, link("gone", "root/nowhere", "tests", "a.c")], &assembly()?, |_| Found::Same)?;
        assert!(atlas.cards(MCU).is_empty());
        let copies = ["root/FID1", "root/Service_IO/FID2"];
        for copy in copies {
            assert_eq!(titles(&atlas, copy), ["fiducial.md"], "{copy}");
        }
        let file = Stop::File { path: "docs/fiducial.md".to_owned() };
        assert_eq!(atlas.file("docs/fiducial.md").len(), 2);
        assert!(copies.iter().all(|copy| atlas.file("docs/fiducial.md").contains(&below(copy, &file))));
        assert_eq!(atlas.called("root/FID1", "docs/fiducial.md"), Some(below("root/FID1", &file)), "as a chat calls it");
        assert_eq!(atlas.called(MCU, "docs/fiducial.md"), None);
        assert_eq!(atlas.file_named("C:\\work\\board\\docs\\fiducial.md").len(), 2, "as an agent names it");
        assert!(atlas.file_named("C:\\work\\board\\fiducial.md").is_empty());
        let card = atlas.cards("root/FID1").first().context("the file")?;
        assert!(card.facts.iter().any(|fact| fact.text.starts_with("Linked to all 2 modules")), "{:?}", card.facts);
        Ok(())
    }

    #[test]
    fn a_link_to_a_definition_is_to_the_copies_of_its_revision() -> Result<()> {
        let mut assembly = assembly()?;
        for (instance, revision) in assembly.instances.iter_mut().filter(|instance| instance.definition == "part.fid").zip(["1", "2"]) {
            instance.definition = format!("part.fid@{revision}#{}", instance.id);
        }
        let of = |definition: Value| -> Result<Vec<String>> {
            let mut link = link("fid", MCU, "documents", "docs/fiducial.md");
            link["subject"] = json!({"definition": definition});
            Ok(files(&links_file(vec![link])?, &assembly).into_iter().flat_map(|link| link.modules).collect())
        };
        let (first, second) = ("root/FID1", "root/Service_IO/FID2");
        assert_eq!(of(json!({"id": "part.fid", "revision": "1"}))?, [first]);
        assert_eq!(of(json!({"id": "part.fid", "revision": "2"}))?, [second]);
        assert_eq!(of(json!({"id": "part.fid"}))?, [first, second]);
        assert!(of(json!({"id": "part.fid", "revision": "3"}))?.is_empty());
        Ok(())
    }

    #[test]
    fn a_file_that_is_not_there_is_planned_only_for_a_module_that_is_not_built() -> Result<()> {
        let mut assembly = assembly()?;
        let links = || vec![link("a", MCU, "implements", "src/a.c"), link("b", "root/Service_IO/J6", "tests", "src/b.c")];
        let state = |assembly: &Assembly, module: &str, found: Found| -> Result<(State, bool)> {
            let atlas = atlas(links(), assembly, |_| found)?;
            let card = atlas.cards(module).first().context("the file")?;
            Ok((card.state, card.place.is_some()))
        };
        assert_eq!(state(&assembly, MCU, Found::Missing)?, (State::Missing, false));
        for instance in assembly.instances.iter_mut().filter(|instance| instance.id == MCU || instance.id == IO) {
            instance.planned = true;
        }
        assert_eq!(state(&assembly, MCU, Found::Missing)?, (State::Planned, false));
        assert_eq!(state(&assembly, "root/Service_IO/J6", Found::Missing)?, (State::Planned, false), "in a planned module");
        assert_eq!(state(&assembly, MCU, Found::Same)?, (State::Plain, true));
        for unknown in [Found::NoDigest, Found::Unread, Found::TooLarge] {
            assert_eq!(state(&assembly, MCU, unknown)?.0, State::NotChecked);
        }
        assert_eq!(state(&assembly, MCU, Found::Differs)?, (State::Changed, true));
        Ok(())
    }

    #[test]
    fn a_file_with_several_roles_is_one_card() -> Result<()> {
        let mut proposed = link("c", MCU, "tests", "src/a.c");
        proposed["evidence"] = json!("new");
        proposed["target"]["symbol"] = json!("check_a");
        let links = vec![link("a", MCU, "implements", "src/a.c"), link("b", MCU, "documents", "src/a.c"), proposed.clone()];
        let known = atlas(links, &assembly()?, |_| Found::Same)?;
        let [card] = known.cards(MCU) else {
            anyhow::bail!("not one card: {:?}", titles(&known, MCU));
        };
        assert_eq!((card.tag.as_str(), card.state, card.has_inside), ("implements", State::Plain, true));
        let of: Vec<(String, bool)> =
            card.facts.iter().filter_map(|fact| fact.link.as_ref()).map(|link| (link.id.clone(), link.accepted)).collect();
        assert_eq!(of, [("a".to_owned(), true), ("b".to_owned(), true), ("c".to_owned(), false)]);
        let named = known.sheet(&below(MCU, &card.stop)).context("what its links name")?;
        assert_eq!(named.cards.iter().map(|card| (card.title.as_str(), card.state)).collect::<Vec<_>>(), [("check_a", State::Proposed)]);
        let alone = atlas(vec![proposed], &assembly()?, |_| Found::Differs)?;
        assert_eq!(alone.cards(MCU).first().map(|card| card.state), Some(State::Proposed));
        Ok(())
    }

    #[test]
    fn a_leaf_shows_a_few_files_itself_and_any_other_module_one_card_for_all() -> Result<()> {
        let of = |module: &str, count: usize| -> Result<Atlas> {
            let links = (0..count).map(|at| link(&format!("l{at}"), module, "implements", &format!("src/f{at:02}.c")));
            atlas(links.collect(), &assembly()?, |_| Found::NoDigest)
        };
        let few = of(MCU, ON_A_LEAF)?;
        assert_eq!((few.cards(MCU).len(), few.sheet(&all_files(MCU)).is_none()), (ON_A_LEAF, true));
        let many = of(MCU, ON_A_LEAF + 1)?;
        assert_eq!(titles(&many, MCU), ["Files"]);
        assert_eq!(many.file("src/f03.c"), [below(&all_files(MCU), &Stop::File { path: "src/f03.c".to_owned() })]);
        assert_eq!(titles(&of(IO, 1)?, IO), ["Files"], "a module with modules inside");

        let mut links = vec![link("own", IO, "implements", "src/io.c")];
        links.extend(["a", "b"].map(|name| link(name, "root/Service_IO/J6", "implements", &format!("src/{name}.c"))));
        links.push(link("again", "root/Service_IO/SW2", "implements", "src/a.c"));
        let both = atlas(links, &assembly()?, |_| Found::NoDigest)?;
        let card = both.cards(IO).first().context("the files")?;
        assert_eq!((card.meta.as_str(), card.state), ("1 file", State::NotChecked));
        assert!(card.about.ends_with("and 2 in the modules inside"), "{}", card.about);
        assert!(both.cards("root").is_empty(), "nothing is linked to it");
        Ok(())
    }

    #[test]
    fn what_a_file_declares_is_shown_with_the_calls_to_other_modules() -> Result<()> {
        use super::super::code::{Declaration, Kind, tests::{call, declared}};
        let assembly = assembly()?;
        let mut links: Vec<Value> = (0..=ON_A_LEAF).map(|at| link(&format!("l{at}"), MCU, "implements", &format!("src/f{at:02}.c"))).collect();
        links[0]["target"]["symbol"] = json!("run");
        links[1]["target"]["symbol"] = json!("gone");
        links.push(link("file0", MCU, "implements", "src/f00.c"));
        links.push(link("file1", MCU, "implements", "src/f01.c"));
        links.extend([link("b", "root/Service_IO/J6", "implements", "src/pins.c"), link("p", MCU, "tests", "test.py")]);
        let links = files(&links_file(links)?, &assembly);
        let of = |path: &str, name: &str, at: u32| declared(Kind::Function, path, name, (at, at + 5));
        let all: Vec<Declaration> = vec![
            of("src/f00.c", "run", 1),
            of("src/f00.c", "stop", 11),
            of("src/f01.c", "send", 1),
            of("src/pins.c", "drive", 1),
            of("src/other.c", "far", 1),
        ];
        let calls = vec![call(0, 2), call(1, 2), call(0, 3), call(1, 3), call(0, 3), call(1, 4)];
        let code = Code::new(all, calls, HashMap::from([("src/f02.c".to_owned(), "Too large".to_owned())]), Spelling::default());
        let made_of = |code: Option<&Code>, stage: Stage, missing: &str| {
            let name = |module: &str| module.replace("root/", "");
            let known = OfCode { code, stage: &stage, indexes: &|path| path.ends_with(".c"), name: &name, spelling: Spelling::default() };
            let found: Vec<Found> = links.iter().map(|link| if link.path == missing { Found::Missing } else { Found::NoDigest }).collect();
            Atlas::of(layers(&links, &found, &assembly, known), None)
        };
        let made = |code: Option<&Code>, stage: Stage| made_of(code, stage, "");
        let ready = made(Some(&code), Stage::Ready);
        assert_eq!(ready.cards(MCU).first().context("the files")?.meta, "14 files · 3 declarations");
        let sheet = ready.sheet(&all_files(MCU)).context("the files")?;
        let titles: Vec<&str> = sheet.cards.iter().skip(14).map(|card| card.title.as_str()).collect();
        assert_eq!((titles, sheet.bands.last().map(String::as_str)), (vec!["to Service_IO/J6", "Not in the graph"], Some(OTHER_MODULES)));
        let joined: Vec<(usize, usize, &str)> =
            sheet.links.iter().map(|link| (link.from, link.to, link.labels.first().map_or("", String::as_str))).collect();
        assert_eq!(joined, [(0, 1, "2 calls"), (0, 14, "2 calls"), (0, 15, "1 call")]);
        let away = sheet.cards.get(14).context("the other module")?;
        assert_eq!((away.leads.as_deref(), away.has_inside), (Some("root/Service_IO/J6"), false), "its file is on its own layer");
        assert_eq!(sheet.left_out, ["Not indexed by bkpt-code: 1 file", "2 links drawn for a selected card only"]);
        let lines: Vec<Line> = sheet.links.iter().map(|link| link.line).collect();
        assert_eq!(lines, [Line::Labelled, Line::Selected, Line::Selected], "the way out of the module only for a selected file");

        let card = |at: usize| sheet.cards.get(at).context("a file");
        let inside = |at: usize| anyhow::Ok(ready.sheet(&below(&all_files(MCU), &card(at)?.stop)).context("the file's layer")?.clone());
        let marks = |sheet: &Sheet| -> Vec<(String, String)> { sheet.cards.iter().map(|card| (card.title.clone(), card.mark.clone())).collect() };
        let text = |text: &str| text.to_owned();
        assert_eq!(marks(&*inside(0)?), [(text("run"), text("Linked")), (text("stop"), text(""))]);
        assert_eq!(marks(&*inside(1)?), [(text("gone"), text("Not found")), (text("send"), text(""))]);
        let opens = card(0)?.facts.iter().find_map(|fact| fact.opens.clone()).context("a way to the declaration")?;
        assert_eq!(parse(&opens).and_then(|(_, stops)| stops.last().cloned()), Some(inside(0)?.cards.first().context("run")?.stop.clone()));
        let found = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code.clone())));
        let line_of = |card: &SheetCard| Some(found.declaration(&card.stop, card.place.as_ref()?)?.first_line);
        assert_eq!(line_of(card(0)?), Some(1), "the editor looks for what the link of a file names");
        assert_eq!(inside(0)?.cards.iter().map(line_of).collect::<Vec<_>>(), [Some(1), Some(11)]);
        assert_eq!((line_of(card(1)?), line_of(card(2)?)), (None, None));
        let says = |at: usize, words: &str| anyhow::Ok(card(at)?.listed().any(|fact| fact.text.contains(words)));
        assert!(says(2, "Too large")? && says(13, "does not index .py files")?);

        let opens = |atlas: &Atlas| atlas.cards("root/Service_IO/J6").first().map(|card| (card.has_inside, card.has_text));
        assert_eq!(opens(&ready), Some((true, false)));
        assert_eq!(opens(&made_of(Some(&code), Stage::Ready, "src/pins.c")), Some((false, false)), "the index still has a file that is gone");
        let texts = |atlas: &Atlas| -> Vec<bool> { [2, 13].iter().filter_map(|at| Some(atlas.sheet(&all_files(MCU))?.cards.get(*at)?.has_text)).collect() };
        assert_eq!(texts(&ready), [true, true], "a file without declarations shows its text");
        assert_eq!(texts(&made(None, Stage::Indexing)), [false, true], "it may declare something");
        assert_eq!(texts(&made(None, Stage::Failed(text("No bkpt-code")))), [true, true]);

        for (stage, words) in [(Stage::Indexing, "indexing"), (Stage::Failed(text("No bkpt-code")), "declarations unavailable")] {
            let without = made(None, stage);
            let files = without.cards(MCU).first().context("the files")?;
            assert!(files.meta.ends_with(words), "{}", files.meta);
            assert_eq!(without.sheet(&all_files(MCU)).context("the files")?.cards.len(), 14, "the links alone");
        }
        let ready = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(Code::default())));
        for (stage, words) in [(Stage::Failed(text("it stopped")), "Declarations can be out of date: it stopped"), (Stage::Indexing, "Updating the declarations")] {
            let stale = ready.marked(&stage, []);
            let first = below(&all_files(MCU), &card(0)?.stop);
            for of_index in [all_files(MCU), inside_of(&stale, &first)?, first] {
                assert_eq!(stale.notes(&of_index), [words], "{of_index:?}");
            }
            assert!(stale.notes(&below(&all_files(MCU), &card(13)?.stop)).is_empty(), "nothing is known of a file it does not read");
            assert!(stale.notes("root").is_empty() && stale.known().ptr_eq(&ready.known()));
        }
        Ok(())
    }

    fn made_layers(links: &[FileLink], assembly: &Assembly, code: &Code) -> Layers {
        let known = OfCode {
            code: Some(code),
            stage: &Stage::Ready,
            indexes: &|path| path.ends_with(".c") || path.ends_with(".h"),
            name: &str::to_owned,
            spelling: code.spelling(),
        };
        layers(links, &vec![Found::NoDigest; links.len()], assembly, known)
    }

    fn inside_of(atlas: &Atlas, layer: &str) -> Result<String> {
        Ok(below(layer, &atlas.sheet(layer).context("a layer")?.cards.first().context("its card")?.stop))
    }

    #[test]
    fn symbol_links_show_just_the_function_and_its_neighbors() -> Result<()> {
        use super::super::{Lines, code::{Kind, tests::{call, declared}}};
        let assembly = assembly()?;
        let path = "main.c";
        let target = |module, name| {
            let mut value = link(name, module, "implements", path);
            value["target"]["symbol"] = json!(name);
            value
        };
        let raw = vec![target(IO, "main"), target(MCU, "fault_ready"), target(IO, "poll")];
        let waiting = atlas(raw.clone(), &assembly, |_| Found::NoDigest)?;
        assert_eq!(titles(&waiting, MCU), ["fault_ready"]);
        assert!(!waiting.cards(MCU)[0].has_text);
        let links = files(&links_file(raw)?, &assembly);
        let source = "void main() { fault_ready(); }\nint fault_ready() {\n    return poll();\n}\nint poll() { return 1; }\nvoid unrelated() {}";
        let lines = Lines::new(source.lines().collect(), Arc::default());
        let all = [("main", (1, 1)), ("fault_ready", (2, 4)), ("poll", (5, 5)), ("unrelated", (6, 6))];
        let declarations = all.into_iter().map(|(name, range)| {
            let mut item = declared(Kind::Function, path, name, range);
            item.block = lines.block(range);
            item
        }).collect();
        let code = Code::new(declarations, vec![call(0, 1), call(1, 2)], HashMap::new(), Spelling::default());
        let ready = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code)));
        assert_eq!(titles(&ready, MCU), ["fault_ready"]);
        assert_eq!(titles(&ready, IO), ["main", "poll"]);
        assert!(ready.file(path).is_empty());
        assert_eq!(ready.linked_at(path).len(), 3);
        assert_eq!(ready.file_named("folder/main.c"), ready.linked_at(path));
        assert_eq!(ready.linked_files(MCU), 0);
        let card = ready.cards(MCU).first().context("function")?;
        let id = below(MCU, &card.stop);
        assert!(card.listed().any(|fact| fact.link.as_ref().is_some_and(|link| link.id == "fault_ready")));
        assert_eq!(ready.declared("fault_ready").len(), 1);
        assert_eq!(ready.linked_card(MCU, path, Some("fault_ready")), Some(&id));
        assert_eq!(ready.linked_card(IO, path, Some("fault_ready")), None);
        assert_ne!(ready.linked_card(IO, path, Some("poll")), ready.linked_card(IO, path, Some("main")));
        let excerpt = ready.extract(&id).context("function text")?.find(source.as_bytes()).map_err(anyhow::Error::msg)?;
        assert_eq!(excerpt.text.trim(), "int fault_ready() {\n    return poll();\n}");
        let sheet = ready.read(&id, Ok((excerpt, Vec::new()))).context("function layer")?.1;
        assert_eq!(sheet.bands, ["Callers", "Callees"]);
        assert_eq!(sheet.cards.len(), 2);
        for (neighbor, linked) in sheet.cards.iter().zip(ready.cards(IO)) {
            assert_eq!(neighbor.leads, Some(below(IO, &linked.stop)));
        }
        let marked = ready.marked(&Stage::Ready, [path]);
        assert_eq!(marked.card(&id).context("marked")?.mark, super::super::UNSAVED);
        Ok(())
    }

    #[test]
    fn whole_file_calls_follow_only_the_linked_function_across_path_aliases() -> Result<()> {
        use super::super::code::{Kind, tests::{call, declared}};
        let assembly = assembly()?;
        let mut link_a = link("ready", MCU, "implements", "Src/Main.c");
        link_a["target"]["symbol"] = json!("ready");
        let mut link_b = link("again", MCU, "tests", "src/main.c");
        link_b["target"]["symbol"] = json!("ready");
        let mut raw = vec![link_a, link_b, link("caller", IO, "implements", "input.c")];
        let declarations = vec![
            declared(Kind::Function, "input.c", "read", (1, 2)),
            declared(Kind::Function, "src/main.c", "ready", (4, 5)),
            declared(Kind::Function, "src/main.c", "other", (7, 8)),
        ];
        let code = Code::new(declarations, vec![call(0, 1), call(0, 2)], HashMap::new(), Spelling { case_sensitive: false });
        let build = |raw| -> Result<Atlas> {
            let links = files(&links_file(raw)?, &assembly);
            Ok(Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code.clone()))))
        };
        let ready = build(raw.clone())?;
        let [card] = ready.cards(MCU) else { anyhow::bail!("one function") };
        assert_eq!(card.title, "ready");
        assert_eq!(card.facts.iter().filter(|fact| fact.link.is_some()).count(), 2);
        let sheet = ready.sheet(&all_files(IO)).context("caller")?;
        assert!(sheet.cards.iter().any(|card| card.leads.as_deref() == Some(MCU) && card.meta == "1 call"));
        assert!(sheet.cards.iter().any(|card| card.title == "Not in the graph" && card.meta.contains("1 call")));
        raw.push(link("all", MCU, "implements", "src/MAIN.c"));
        let whole = build(raw)?;
        assert_eq!(whole.linked_files(MCU), 1);
        assert_eq!(whole.symbol_counts(MCU), (0, 0));
        Ok(())
    }

    #[test]
    fn large_sets_of_direct_links_keep_every_function_reachable() -> Result<()> {
        use super::super::code::{Kind, tests::declared};
        let assembly = assembly()?;
        let mut raw = Vec::new();
        let mut items = Vec::new();
        for n in 0..=MOST_TOGETHER {
            let name = format!("f{n}");
            let mut entry = link(&name, MCU, "implements", "main.c");
            entry["target"]["symbol"] = json!(name);
            raw.push(entry);
            let line = n as u32 + 1;
            items.push(declared(Kind::Function, "main.c", &name, (line, line)));
        }
        let links = files(&links_file(raw)?, &assembly);
        let code = Code::new(items, Vec::new(), HashMap::new(), Spelling::default());
        let atlas = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code)));
        assert_eq!(titles(&atlas, MCU), ["Functions"]);
        assert_eq!(atlas.symbol_counts(MCU), (MOST_TOGETHER + 1, 0));
        assert!(atlas.linked_at("main.c").iter().all(|id| atlas.extract(id).is_some()));
        Ok(())
    }

    #[test]
    fn copies_of_a_module_share_what_a_file_declares_and_each_has_its_way_there() -> Result<()> {
        use super::super::code::{Kind, tests::declared};
        let assembly = assembly()?;
        let mut shared = link("fid", MCU, "implements", "src/fid.c");
        shared["subject"] = json!({"definition": {"id": "part.fid"}});
        let mut whole = shared.clone();
        whole["id"] = json!("whole");
        shared["target"]["symbol"] = json!("aim");
        let direct = files(&links_file(vec![shared.clone()])?, &assembly);
        let links = files(&links_file(vec![shared, whole, link("own", MCU, "implements", "src/fid.c")])?, &assembly);
        let all = (0..30).map(|at| declared(Kind::Function, "src/fid.c", &if at == 7 { "aim".to_owned() } else { format!("f{at}") }, (at * 10 + 1, at * 10 + 9)));
        let code = Code::new(all.collect(), Vec::new(), HashMap::new(), Spelling::default());
        let functions = Atlas::of(made_layers(&direct, &assembly, &code), Some(Arc::new(code.clone())));
        let hits = functions.declared("aim");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].1.cards().len(), 2);
        for module in ["root/FID1", "root/Service_IO/FID2"] {
            assert_eq!(titles(&functions, module), ["aim"]);
            let card = functions.cards(module).first().context("the linked function")?;
            assert!(functions.extract(&below(module, &card.stop)).is_some());
        }
        let atlas = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code)));
        let file = Stop::File { path: "src/fid.c".to_owned() };
        let [first, second, alone] = ["root/FID1", "root/Service_IO/FID2", MCU].map(|module| below(module, &file));
        let sheet = |layer: &str| atlas.sheet(layer).context("the declarations").cloned();
        assert!(Arc::ptr_eq(&sheet(&first)?, &sheet(&second)?), "one for both copies");
        let marks = |layer: &str| anyhow::Ok(sheet(layer)?.cards.iter().filter(|card| card.mark == "Linked").count());
        assert_eq!((marks(&first)?, marks(&alone)?, sheet(&alone)?.cards.len()), (1, 0, 30), "a link says nothing about another module");
        assert_eq!(atlas.stamp(&first), atlas.stamp(&second));

        let found = atlas.declared("aim");
        let [(_, aim)] = found.as_slice() else { anyhow::bail!("{} declarations", found.len()) };
        let cards: Vec<String> = aim.cards().collect();
        assert_eq!(cards.len(), 3);
        assert!(cards.iter().all(|card| atlas.card(card).is_some_and(|card| card.title == "aim") && atlas.holds(card)));
        let of_first = cards.iter().find(|card| card.starts_with(&first)).context("in the first copy")?;
        let words = words(&parse(of_first).context("a key")?.1);
        assert_eq!(atlas.called("root/FID1", &words).as_ref(), Some(of_first), "{words}");
        assert_eq!(atlas.cards("root/FID1").first().and_then(|card| card.facts.iter().find_map(|fact| fact.opens.clone())).as_ref(), Some(of_first));
        Ok(())
    }

    #[test]
    fn a_header_with_only_a_few_constants_shows_its_source() -> Result<()> {
        use super::super::code::{Kind, tests::declared};
        let assembly = assembly()?;
        let shown = |macros: u32, symbol: Option<&str>| -> Result<(SheetCard, Option<usize>)> {
            let mut link = link("h", MCU, "implements", "src/pins.h");
            link["target"]["symbol"] = json!(symbol);
            let links = files(&links_file(vec![link])?, &assembly);
            let all = (1..=macros).map(|at| declared(Kind::Macro, "src/pins.h", &format!("PIN_{at}"), (at, at)));
            let code = Code::new(all.collect(), Vec::new(), HashMap::new(), Spelling::default());
            let atlas = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code)));
            let card = SheetCard::clone(atlas.cards(MCU).first().context("the header")?);
            let inside = atlas.sheet(&below(MCU, &card.stop)).map(|sheet| sheet.cards.len());
            Ok((card, inside))
        };
        for (macros, opens, cards) in [(0, (false, true), None), (1, (false, true), None), (8, (false, true), None), (9, (true, false), Some(1))] {
            let (card, inside) = shown(macros, None)?;
            assert_eq!(((card.has_inside, card.has_text), inside), (opens, cards), "{macros}");
        }
        let (card, inside) = shown(3, Some("PIN_2"))?;
        assert_eq!((card.has_inside, card.has_text, inside), (true, true, Some(1)), "with what its link names beside it");
        assert!(card.listed().any(|fact| fact.text == "PIN_1"), "the detail pane lists them");
        Ok(())
    }

    #[test]
    fn the_file_system_of_the_project_decides_whether_two_spellings_are_one_file() -> Result<()> {
        use super::super::code::{Kind, tests::declared};
        let assembly = assembly()?;
        let links = files(&links_file(vec![link("a", MCU, "implements", "Src/Main.c")])?, &assembly);
        for case_sensitive in [false, true] {
            let all = vec![declared(Kind::Function, "src/main.c", "run", (1, 9))];
            let code = Code::new(all, Vec::new(), HashMap::new(), Spelling { case_sensitive });
            let atlas = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code)));
            let card = atlas.cards(MCU).first().context("the file")?;
            assert_eq!(card.has_inside, !case_sensitive);
            assert_eq!((atlas.file("Src/Main.c").len(), atlas.file("SRC/main.c").len()), (1, usize::from(!case_sensitive)));
            assert_eq!(atlas.file_named("C:\\work\\SRC\\MAIN.C").len(), usize::from(!case_sensitive));
            let edited = atlas.marked(&Stage::Idle, ["src/main.c"]);
            assert_eq!(edited.cards(MCU).first().is_some_and(|card| card.mark == "Unsaved"), !case_sensitive);
        }
        Ok(())
    }

    #[test]
    fn edits_that_are_not_saved_change_only_the_layers_that_show_the_file() -> Result<()> {
        let mut links: Vec<Value> = (0..30).map(|at| link(&format!("l{at}"), MCU, "implements", &format!("src/f{at:02}.c"))).collect();
        links.push(link("j", "root/Service_IO/J6", "implements", "src/f03.c"));
        links.push(link("s", "root/Service_IO/SW2", "implements", "src/f04.c"));
        let atlas = atlas(links, &assembly()?, |_| Found::Same)?;
        let edited = atlas.marked(&Stage::Idle, ["src/f03.c"]);
        assert!(edited.known().ptr_eq(&atlas.known()), "Find need not look again");
        let marked = |id: &String| edited.card(id).is_some_and(|card| card.mark == "Unsaved") && edited.notes(id) == ["Unsaved edits are not shown"];
        assert_eq!(edited.file("src/f03.c").len(), 2);
        assert!(edited.file("src/f03.c").iter().all(marked) && !edited.file("src/f04.c").iter().any(marked));
        let moved = |layer: &str| edited.stamp(layer) != atlas.stamp(layer);
        assert_eq!([all_files(MCU).as_str(), "root/Service_IO/J6", "root/Service_IO/SW2"].map(moved), [false, true, false]);
        assert!(edited.file("src/f03.c").iter().filter_map(|id| parent(id)).all(moved));
        let saved = edited.marked(&Stage::Idle, []);
        assert!(saved.file("src/f03.c").iter().all(|id| saved.card(id).is_some_and(|card| card.mark.is_empty())));
        Ok(())
    }

    #[test]
    fn what_shares_a_folder_or_a_band_never_fills_one_layer_without_end() -> Result<()> {
        let of = |paths: Vec<String>| {
            let links = paths.iter().enumerate().map(|(at, path)| link(&format!("l{at}"), MCU, "implements", path));
            atlas(links.collect(), &assembly()?, |_| Found::Same)
        };
        let opened = |atlas: &Atlas, layer: &str, at: usize| -> Result<(String, Arc<Sheet>)> {
            let stop = &atlas.sheet(layer).context("the layer")?.cards.get(at).context("a card")?.stop;
            let layer = below(layer, stop);
            let sheet = atlas.sheet(&layer).context("what it opens")?.clone();
            Ok((layer, sheet))
        };
        let one = of((0..200).map(|at| format!("src/f{at:03}.c")).collect())?;
        let (folder, sheet) = opened(&one, &all_files(MCU), 0)?;
        let titles: Vec<&str> = sheet.cards.iter().map(|card| card.title.as_str()).collect();
        assert_eq!(titles, ["f000.c to f063.c", "f064.c to f127.c", "f128.c to f191.c", "f192.c to f199.c"]);
        assert_eq!(opened(&one, &folder, 3)?.1.cards.len(), 8);
        assert_eq!(one.file("src/f199.c").len(), 1);

        let many = of((0..MOST_TOGETHER * 2 + 1).map(|at| format!("part{at:03}/a.c")).collect())?;
        let (part, sheet) = opened(&many, &all_files(MCU), 1)?;
        assert_eq!(many.sheet(&all_files(MCU)).context("the files")?.cards.len(), 3);
        assert_eq!((sheet.cards.len(), sheet.title.as_str()), (MOST_TOGETHER, "part064 to part127"));
        assert_eq!(opened(&many, &part, 0)?.1.cards.len(), 1);
        Ok(())
    }

    #[test]
    fn the_files_no_module_links_are_listed_in_a_layer_of_their_own() -> Result<()> {
        use super::super::code::{Kind, tests::{call, declared}};
        let assembly = assembly()?;
        let of = |count: u32| -> Result<Atlas> {
            let links = files(&links_file(vec![link("a", MCU, "implements", "src/a.c")])?, &assembly);
            let mut all = vec![declared(Kind::Function, "src/a.c", "run", (1, 9)), declared(Kind::Function, "src/a.c", "stop", (11, 19))];
            all.extend((0..count).map(|at| declared(Kind::Function, &format!("lib/f{at:03}.c"), "far", (1, 9))));
            let mut calls: Vec<_> = (0..count).map(|at| call(0, at + 2)).collect();
            calls.push(call(1, 3));
            let code = Code::new(all, calls, HashMap::new(), Spelling::default());
            Ok(Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code))))
        };
        let atlas = of(2)?;
        let card = atlas.cards(MCU).last().context("a card for them")?.clone();
        assert_eq!((card.title.as_str(), card.meta.as_str(), card.has_inside), ("Not in the graph", "2 files \u{b7} 3 calls", true));
        let key = below(MCU, &card.stop);
        let sheet = atlas.sheet(&key).context("its layer")?;
        let shown: Vec<_> = sheet.cards.iter().map(|card| (card.title.as_str(), card.meta.as_str())).collect();
        assert_eq!(shown, [("f001.c", "2 calls \u{b7} lib"), ("f000.c", "1 call \u{b7} lib")], "the most called first");
        let opens = |card: &SheetCard| !card.has_inside && !card.has_text && card.place.as_ref().is_some_and(|place| place.path.starts_with("lib/"));
        assert!(sheet.calls && sheet.cards.iter().all(opens), "each opens in the editor");
        assert_eq!(sheet.left_out, ["Only the folders that hold linked files are read"]);

        let many = of(MOST_TOGETHER as u32 + 1)?;
        let parts = many.sheet(&key).context("the parts")?;
        let inner = parts.cards.iter().map(|part| many.sheet(&below(&key, &part.stop)).map_or(0, |sheet| sheet.cards.len()));
        assert_eq!((parts.cards.len(), inner.sum::<usize>()), (2, MOST_TOGETHER + 1), "nothing is dropped");
        Ok(())
    }

    #[test]
    fn the_files_no_module_links_keep_their_card_beside_any_number_of_modules() -> Result<()> {
        use super::super::code::{Kind, tests::{call, declared}};
        let assembly = assembly()?;
        let of = |modules: u32| -> Result<Sheet> {
            let names: Vec<String> = (0..modules).map(|at| format!("root/other{at:02}")).collect();
            let paths: Vec<String> = (0..modules).map(|at| format!("src/m{at:02}.c")).collect();
            let mut links = files(&links_file(vec![link("a", MCU, "implements", "src/a.c")])?, &assembly);
            let own = links.first().context("its own file")?.clone();
            links.extend(names.iter().zip(&paths).map(|(name, path)| FileLink { id: name.clone(), modules: vec![name.clone()], path: path.clone(), ..own.clone() }));
            let mut all = vec![declared(Kind::Function, "src/a.c", "run", (1, 9)), declared(Kind::Function, "lib/far.c", "far", (1, 9))];
            all.extend(paths.iter().map(|path| declared(Kind::Function, path, "near", (1, 9))));
            let calls = (0..=modules).map(|at| call(0, at + 1)).collect();
            let code = Code::new(all, calls, HashMap::new(), Spelling::default());
            let atlas = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code)));
            Ok(Sheet { cards: atlas.cards(MCU).iter().map(|card| card.as_ref().clone()).collect(), ..Sheet::default() })
        };
        for modules in [1, MOST_MODULES as u32 - 1, MOST_MODULES as u32, 40] {
            let sheet = of(modules)?;
            let beside = sheet.cards.get(1..).context("the cards beside the file")?;
            assert!(beside.len() <= MOST_MODULES, "{modules}: {} cards", beside.len());
            let unlinked = beside.iter().find(|card| card.title == "Not in the graph").context("their card")?;
            assert!(unlinked.has_inside, "{modules}");
            let named = beside.iter().filter(|card| matches!(card.stop, Stop::Module { .. })).count();
            let rest = beside.iter().filter(|card| matches!(&card.stop, Stop::Part { name } if name == REST));
            let past = rest.flat_map(|card| &card.facts).filter(|fact| fact.text.starts_with("To ")).count();
            assert_eq!(named + past, modules as usize, "every module is named");
        }
        Ok(())
    }

    #[test]
    fn a_leaf_shows_the_modules_its_files_call_after_them() -> Result<()> {
        use super::super::code::{Kind, tests::{call, declared}};
        let assembly = assembly()?;
        let links = vec![link("a", MCU, "implements", "src/a.c"), link("b", "root/Service_IO/J6", "implements", "src/pins.c")];
        let links = files(&links_file(links)?, &assembly);
        let all = ["src/a.c", "src/pins.c", "src/other.c"].map(|path| declared(Kind::Function, path, "run", (1, 9)));
        let code = Code::new(all.to_vec(), vec![call(0, 1), call(0, 2)], HashMap::new(), Spelling::default());
        let atlas = Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code)));
        assert_eq!(titles(&atlas, MCU), ["a.c", "to root/Service_IO/J6", "Not in the graph"]);
        let away = atlas.cards(MCU).get(1).context("the other module")?;
        assert_eq!((away.leads.as_deref(), away.meta.as_str()), (Some("root/Service_IO/J6"), "1 call"));
        assert!(atlas.cards(MCU).first().is_some_and(|card| card.facts.iter().any(|fact| fact.text == "To root/Service_IO/J6")));
        assert_eq!(titles(&atlas, "root/Service_IO/J6"), ["pins.c"]);
        Ok(())
    }

    #[test]
    fn a_layer_is_of_files_also_beside_the_modules_they_call_and_in_folders_or_parts() -> Result<()> {
        use super::super::code::{Kind, tests::{call, declared}};
        let assembly = assembly()?;
        let of = |paths: &[String], far: usize| -> Result<Atlas> {
            let links = paths.iter().enumerate().map(|(at, path)| link(&format!("l{at}"), MCU, "implements", path));
            let links = files(&links_file(links.collect())?, &assembly);
            let mut all: Vec<_> = paths.iter().map(|path| declared(Kind::Function, path, "run", (1, 9))).collect();
            let own = all.len() as u32;
            all.extend((0..far).map(|at| declared(Kind::Function, &format!("lib/f{at:03}.c"), "far", (1, 9))));
            let calls = (0..far as u32).map(|at| call(0, own + at)).collect();
            let code = Code::new(all, calls, HashMap::new(), Spelling::default());
            Ok(Atlas::of(made_layers(&links, &assembly, &code), Some(Arc::new(code))))
        };
        let paths = |count: usize| (0..count).map(|at| format!("src/d{}/f{at:03}.c", at % 3)).collect::<Vec<_>>();
        let few = of(&paths(3), 2)?;
        assert_eq!(titles(&few, MCU).last().map(String::as_str), Some("Not in the graph"));
        assert!(few.is_of_files(MCU));
        let first = below(MCU, &few.cards(MCU).first().context("a file")?.stop);
        assert!(!few.is_of_files(&first) && !few.is_of_files("root") && !Atlas::default().is_of_files(MCU));

        let many = of(&paths(200), MOST_TOGETHER + 1)?;
        let held = many.sheet(&all_files(MCU)).context("the files")?;
        assert!(held.cards.iter().any(|card| matches!(card.stop, Stop::Folder { .. })), "too many to stand there one by one");
        assert!(many.is_of_files(MCU) && many.is_of_files(&all_files(MCU)));
        let below_all = held.cards.iter().filter(|card| card.has_inside).map(|card| below(&all_files(MCU), &card.stop));
        for layer in below_all.collect::<Vec<_>>() {
            assert!(many.is_of_files(&layer), "{layer}");
        }
        Ok(())
    }

    #[test]
    fn a_band_with_more_files_than_fit_shows_their_folders() -> Result<()> {
        let many = |count: usize| -> Result<Atlas> {
            let mut links: Vec<Value> = (0..count)
                .map(|at| link(&format!("l{at}"), MCU, "implements", &format!("src/{}/f{at:02}.c", if at < 20 { "arm" } else { "core" })))
                .collect();
            links.push(link("t", MCU, "tests", "tests/all.c"));
            links.push(link("r", MCU, "rewritten-here", "top.c"));
            links.push(link("d", MCU, "documents", "docs/a.md"));
            atlas(links, &assembly()?, |link| if link.path == "src/core/f21.c" { Found::Missing } else { Found::Same })
        };
        let fits = many(MOST_IN_A_BAND)?;
        let sheet = fits.sheet(&all_files(MCU)).context("the files")?;
        assert_eq!(sheet.bands, ["implements", "rewritten-here", "tests", "documents"]);
        assert_eq!(sheet.cards.len(), MOST_IN_A_BAND + 3);

        let over = many(MOST_IN_A_BAND + 1)?;
        let sheet = over.sheet(&all_files(MCU)).context("the files")?;
        let shown: Vec<(&str, &str, Option<usize>)> =
            sheet.cards.iter().map(|card| (card.title.as_str(), card.meta.as_str(), card.band)).collect();
        assert_eq!(
            shown,
            [
                ("src/arm", "20 files", Some(0)),
                ("src/core", "5 files · 1 missing", Some(0)),
                ("top.c", "Project folder", Some(1)),
                ("all.c", "tests", Some(2)),
                ("a.md", "docs", Some(3)),
            ]
        );
        assert_eq!(sheet.note, "28 files, 25 of them in 2 folders");
        let folder = Stop::Folder { band: "implements".to_owned(), path: "src/core".to_owned() };
        let inner = below(&all_files(MCU), &folder);
        assert_eq!(over.sheet(&inner).context("the folder")?.cards.len(), 5);
        assert_eq!(over.file("src/core/f21.c"), [below(&inner, &Stop::File { path: "src/core/f21.c".to_owned() })]);
        Ok(())
    }

    #[test]
    fn roles_past_the_most_bands_share_the_last_one() -> Result<()> {
        let links = (0..20).map(|at| link(&format!("l{at}"), MCU, &format!("role{at:02}"), &format!("src/f{at:02}.c")));
        let atlas = atlas(links.collect(), &assembly()?, |_| Found::Same)?;
        let sheet = atlas.sheet(&all_files(MCU)).context("the files")?;
        assert_eq!((sheet.bands.len(), sheet.bands.last().map(String::as_str)), (MOST_BANDS, Some(OTHER_ROLES)));
        let tags: Vec<&str> = sheet.cards.iter().map(|card| card.tag.as_str()).filter(|tag| !tag.is_empty()).collect();
        assert_eq!((sheet.cards.len(), tags), (20, vec!["role15", "role16", "role17", "role18", "role19"]));
        Ok(())
    }

    #[test]
    fn a_link_is_compared_with_its_file_and_never_called_unchanged_without() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let outside = tempfile::NamedTempFile::new()?;
        std::fs::create_dir(folder.path().join("src"))?;
        std::fs::write(folder.path().join("src/a.c"), "int a;")?;
        let digest = links_file::target_file(folder.path(), "src/a.c")?.context("a digest")?;
        let of = |path: &str, sha256: Option<&str>| {
            let mut link = link(path, MCU, "implements", path);
            link["target"]["sha256"] = json!(sha256);
            link
        };
        let outside = outside.path().to_string_lossy().replace('\\', "/");
        let links = vec![
            of("src/a.c", Some(&digest.to_uppercase())),
            of("src/a.c", Some("00")),
            of("src/a.c", None),
            of("src/b.c", Some(&digest)),
            of("src", Some(&digest)),
            of(&outside, None),
            of("../src/a.c", Some(&digest)),
        ];
        let links = files(&links_file(links)?, &assembly()?);
        let mut digests = Digests::default();
        let expected = [Found::Same, Found::Differs, Found::NoDigest, Found::Missing, Found::Unread, Found::Unread, Found::Unread];
        assert_eq!(digests.compare(folder.path(), &links), expected);
        std::fs::write(folder.path().join("src/a.c"), "int other;")?;
        digests.forget("src/a.c");
        assert_eq!(digests.compare(folder.path(), &links).first(), Some(&Found::Differs));
        assert_eq!(digests.compare(&folder.path().join("none"), &links), vec![Found::Unread; links.len()]);
        std::fs::File::create(folder.path().join("src/a.c"))?.set_len(links_file::MAX_HASHED_BYTES + 1)?;
        assert_eq!(digests.compare(folder.path(), &links).get(..3), Some([Found::TooLarge, Found::TooLarge, Found::NoDigest].as_slice()));
        assert!(Found::TooLarge.unchecked().is_some_and(|reason| reason.ends_with("16 MiB")));
        Ok(())
    }
}
