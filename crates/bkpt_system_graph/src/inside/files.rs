// SPDX-License-Identifier: GPL-3.0-or-later
//! The files linked to each module, as the layers below it show them.

use super::{Fact, FactLink, Place, Sheet, SheetCard, State, Stop, below, key};
use crate::{
    links_file::{self, DOCUMENT_ROLES, LinksFile},
    model::Assembly,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::ErrorKind,
    path::Path,
    time::SystemTime,
};

/// A module that holds no other module shows this many files in its own
/// layer. With more it gets a card for all of them.
const ON_A_LEAF: usize = 12;
const MOST_BANDS: usize = 16;
/// A band with more files than this shows their folders instead.
const MOST_IN_A_BAND: usize = 24;
/// How much of a folder's path a card shows, from its end.
const FOLDER_LENGTH: usize = 26;
const OTHER_ROLES: &str = "Other roles";
const NOT_SHOWN: &str = "What a file declares and its text are not shown yet";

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
            })
        })
        .collect()
}

/// What the project folder says about the file of a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// It is there, and the link does not say what it was.
    NoDigest,
    /// It cannot be told: outside the project folder, unreadable or too large.
    Unread,
    Same,
    Differs,
    Missing,
}

impl Found {
    fn words(self) -> &'static str {
        match self {
            Self::NoDigest | Self::Unread => "not checked",
            Self::Same => "unchanged",
            Self::Differs => "changed since",
            Self::Missing => "missing",
        }
    }

    /// Why nothing says whether the file is still what was linked.
    fn unchecked(self) -> Option<&'static str> {
        match self {
            Self::NoDigest => Some("Not checked: the link has no digest"),
            Self::Unread => Some("Not checked: the file cannot be read"),
            Self::Same | Self::Differs | Self::Missing => None,
        }
    }
}

/// The digests of linked files, each kept while the file on disk has the
/// time and the length it was read with.
#[derive(Default)]
pub struct Digests(HashMap<String, (Option<SystemTime>, u64, Option<String>)>);

impl Digests {
    pub fn forget(&mut self, path: &str) {
        self.0.remove(path);
    }

    /// Compares each link with its file under `root`. Reads the disk.
    pub fn compare(&mut self, root: &Path, links: &[FileLink]) -> Vec<Found> {
        // A project folder that cannot be read says nothing about its files.
        let Ok(folder) = std::fs::canonicalize(root) else {
            return vec![Found::Unread; links.len()];
        };
        let linked: HashSet<&str> = links.iter().map(|link| link.path.as_str()).collect();
        self.0.retain(|path, _| linked.contains(path.as_str()));
        links
            .iter()
            .map(|link| {
                if links_file::checked_path(&link.path).is_err() {
                    return Found::Unread;
                }
                let resolved = match std::fs::canonicalize(folder.join(&link.path)) {
                    Ok(resolved) if resolved.starts_with(&folder) => resolved,
                    Ok(_) => return Found::Unread,
                    Err(error) if error.kind() == ErrorKind::NotFound => return Found::Missing,
                    Err(_) => return Found::Unread,
                };
                let metadata = match std::fs::metadata(&resolved) {
                    Ok(metadata) if metadata.is_file() => metadata,
                    _ => return Found::Unread,
                };
                let Some(recorded) = &link.sha256 else {
                    return Found::NoDigest;
                };
                let (modified, length) = (metadata.modified().ok(), metadata.len());
                let kept = self.0.get(&link.path).filter(|(time, size, _)| time.is_some() && *time == modified && *size == length);
                let digest = match kept {
                    Some((_, _, digest)) => digest.clone(),
                    None => {
                        let digest = links_file::target_file(&folder, &link.path).ok().flatten();
                        self.0.insert(link.path.clone(), (modified, length, digest.clone()));
                        digest
                    }
                };
                match digest {
                    None => Found::Unread,
                    Some(digest) if digest.eq_ignore_ascii_case(recorded) => Found::Same,
                    Some(_) => Found::Differs,
                }
            })
            .collect()
    }
}

/// What the files add to the layers of the modules, and the layers below.
#[derive(Default)]
pub struct Layers {
    pub cards: HashMap<String, Vec<SheetCard>>,
    pub sheets: HashMap<String, Sheet>,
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
/// what `Digests::compare` found, and `unsaved` are the paths with edits in
/// an editor that are not on disk.
pub fn layers(links: &[FileLink], found: &[Found], unsaved: &HashSet<String>, assembly: &Assembly) -> Layers {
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

    let mut made = Layers::default();
    for (module, links) in own {
        let mut files: BTreeMap<&str, Linked> = BTreeMap::new();
        for (link, found) in links {
            let file = files.entry(&link.path).or_insert_with(|| Linked { path: &link.path, links: Vec::new() });
            file.links.push((link, found));
        }
        let files: Vec<Linked> = files.into_values().collect();
        let mut maker = Maker { planned: around(module).any(|module| not_built.contains(module)), unsaved, made: &mut made };
        if !holders.contains(module) && files.len() <= ON_A_LEAF {
            let cards = files.iter().map(|file| maker.file(module, file, true)).collect();
            made.cards.insert(module.to_owned(), cards);
        } else {
            let card = maker.all(module, &files, &roles, within.get(module).map_or(0, HashSet::len));
            made.cards.insert(module.to_owned(), vec![card]);
        }
    }
    made
}

fn counted(count: usize, one: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {one}s") }
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn folder(path: &str) -> &str {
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

/// Makes the cards and layers of one module's files.
struct Maker<'a> {
    /// The module does not exist yet, so neither need its files.
    planned: bool,
    unsaved: &'a HashSet<String>,
    made: &'a mut Layers,
}

impl Maker<'_> {
    /// The card of one file in `layer`, and the layer below it when its
    /// links name declarations.
    fn file(&mut self, layer: &str, file: &Linked, tagged: bool) -> SheetCard {
        let stop = Stop::File { path: file.path.to_owned() };
        let state = file.state(self.planned);
        let gone = matches!(state, State::Missing | State::Planned);
        let place = |line: Option<u64>, symbol: Option<&String>| {
            (!gone).then(|| Place { path: file.path.to_owned(), line, symbol: symbol.cloned() })
        };
        let unsaved = self.unsaved.contains(file.path);
        let line = |text: &str| Fact { text: text.to_owned(), note: String::new(), link: None };
        let mut facts = vec![line(file.path)];
        for (link, found) in &file.links {
            let mut text = link.role.clone();
            for (join, part) in [(" · ", &link.symbol), (" at ", &link.contact)] {
                if let Some(part) = part {
                    text = text + join + part;
                }
            }
            let note = format!("{}, {}", if link.accepted { "accepted" } else { "proposed" }, found.words());
            let of = FactLink { id: link.id.clone(), role: link.role.clone(), accepted: link.accepted };
            facts.push(Fact { text, note, link: Some(of) });
            facts.extend(link.note.as_deref().map(line));
            if link.modules.len() > 1 {
                facts.push(line(&format!("Linked to all {} modules of this kind", link.modules.len())));
            }
        }
        let mut reasons: Vec<&str> = file.links.iter().filter_map(|(_, found)| found.unchecked()).collect();
        reasons.dedup();
        facts.extend(reasons.into_iter().map(line));
        if unsaved {
            facts.push(line("Unsaved edits are not shown. This is the saved file"));
        }
        facts.push(line(NOT_SHOWN));

        let symbols: Vec<SheetCard> = file
            .links
            .iter()
            .filter_map(|(link, found)| {
                let symbol = link.symbol.as_ref()?;
                let alone = Linked { path: file.path, links: vec![(*link, *found)] };
                let state = alone.state(self.planned);
                Some(SheetCard {
                    stop: Stop::Symbol { path: file.path.to_owned(), id: symbol.clone() },
                    title: symbol.clone(),
                    meta: link.line.map_or_else(String::new, |line| format!("line {line}")),
                    tag: link.role.clone(),
                    band: None,
                    about: link.note.clone().unwrap_or_default(),
                    state,
                    mark: String::new(),
                    ghost: false,
                    has_inside: false,
                    place: place(link.line, Some(symbol)),
                    facts: Vec::new(),
                })
            })
            .fold(Vec::new(), |mut cards, card| {
                if !cards.iter().any(|known: &SheetCard| known.stop == card.stop) {
                    cards.push(card);
                }
                cards
            });
        let has_inside = !symbols.is_empty();
        if has_inside {
            let sheet = Sheet {
                title: file_name(file.path).to_owned(),
                note: folder(file.path).to_owned(),
                cards: symbols,
                left_out: vec![NOT_SHOWN.to_owned()],
                ..Sheet::default()
            };
            self.made.sheets.insert(below(layer, &stop), sheet);
        }
        let mut notes: Vec<&str> = file.links.iter().filter_map(|(link, _)| link.note.as_deref()).collect();
        notes.dedup();
        let first = file.links.first().map(|(link, _)| *link);
        SheetCard {
            stop,
            title: file_name(file.path).to_owned(),
            meta: folder_name(folder(file.path)),
            tag: if tagged { file.role().to_owned() } else { String::new() },
            band: None,
            about: notes.join(" "),
            state,
            mark: if unsaved { "Unsaved".to_owned() } else { String::new() },
            ghost: false,
            has_inside,
            place: place(first.and_then(|link| link.line), first.and_then(|link| link.symbol.as_ref())),
            facts,
        }
    }

    /// A card for several files, with the layer that shows them. Its line has
    /// room for one thing that needs a look.
    fn group(&self, stop: Stop, title: String, files: &[&Linked]) -> SheetCard {
        let states: Vec<State> = files.iter().map(|file| file.state(self.planned)).collect();
        let (counts, state) = overall(&states);
        let meta: Vec<String> = std::iter::once(counted(files.len(), "file")).chain(counts.first().cloned()).collect();
        SheetCard {
            stop,
            title,
            meta: meta.join(" · "),
            tag: String::new(),
            band: None,
            about: counts.join(", "),
            state,
            mark: String::new(),
            ghost: false,
            has_inside: true,
            place: None,
            facts: Vec::new(),
        }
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
        for (band, (role, files)) in bands.iter().enumerate() {
            let tagged = *role == OTHER_ROLES;
            if files.len() <= MOST_IN_A_BAND {
                cards.extend(files.iter().map(|file| SheetCard { band: Some(band), ..self.file(&layer, file, tagged) }));
                continue;
            }
            let mut by_folder: BTreeMap<&str, Vec<&Linked>> = BTreeMap::new();
            for file in files {
                by_folder.entry(folder(file.path)).or_default().push(file);
            }
            in_folders += files.len();
            folders += by_folder.len();
            for (path, files) in by_folder {
                let stop = Stop::Folder { band: (*role).to_owned(), path: path.to_owned() };
                let inner = below(&layer, &stop);
                let sheet = Sheet {
                    title: folder_name(path),
                    note: format!("{}, {role}", counted(files.len(), "file")),
                    cards: files.iter().map(|file| self.file(&inner, file, tagged)).collect(),
                    left_out: vec![NOT_SHOWN.to_owned()],
                    ..Sheet::default()
                };
                self.made.sheets.insert(inner, sheet);
                let card = self.group(stop, folder_name(path), &files);
                let about: Vec<&str> = [path, &card.about].into_iter().filter(|part| !matches!(*part, "" | ".")).collect();
                cards.push(SheetCard { band: Some(band), about: about.join(": "), ..card });
            }
        }
        let mut note = counted(files.len(), "file");
        if folders > 0 {
            note = format!("{note}, {in_folders} of them in {}", counted(folders, "folder"));
        }
        let card = self.group(Stop::Files, "Files".to_owned(), &files.iter().collect::<Vec<_>>());
        let mut about = format!("{} linked to this module", counted(files.len(), "file"));
        if !card.about.is_empty() {
            about = format!("{about} ({})", card.about);
        }
        if within > 0 {
            about = format!("{about}, and {within} in the modules inside");
            note = format!("{note}, and {within} in the modules inside");
        }
        let of_roles = bands.iter().map(|(role, files)| Fact { text: (*role).to_owned(), note: counted(files.len(), "file"), link: None });
        let card = SheetCard { about, facts: of_roles.collect(), ..card };
        let sheet = Sheet {
            title: "Files".to_owned(),
            note,
            bands: bands.iter().map(|(role, _)| (*role).to_owned()).collect(),
            cards,
            left_out: vec![NOT_SHOWN.to_owned()],
            ..Sheet::default()
        };
        self.made.sheets.insert(key(module, &[Stop::Files]), sheet);
        card
    }
}

#[cfg(test)]
mod tests {
    use super::super::Atlas;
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

    fn atlas(links: Vec<Value>, assembly: &Assembly, found: impl Fn(&FileLink) -> Found) -> Result<Atlas> {
        let links = files(&links_file(links)?, assembly);
        let found: Vec<Found> = links.iter().map(found).collect();
        let Layers { cards, sheets } = layers(&links, &found, &HashSet::new(), assembly);
        Ok(Atlas::new(cards, sheets))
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
        assert_eq!(atlas.called("root/FID1", "docs/fiducial.md"), Some(below("root/FID1", &file).as_str()), "as a chat calls it");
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
        for unknown in [Found::NoDigest, Found::Unread] {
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
        Ok(())
    }
}
