// SPDX-License-Identifier: GPL-3.0-or-later
use super::declared::{self, Author, EditOp, Element, End, Graph, Kind, Section};
use super::diagram::{self, Diagram, Edge, Files, Node, SourceFile};
use super::inside::{Drawn, FileLink, Spelling, Standing};
use super::links_file::{self, LinksFile};
use super::model::{Assembly, DraftReport, DraftStatus};
use super::sidecar::is_digest;
use super::transaction::Transaction;
use super::view_file::{self, DiagramOp, ViewFile};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const DRAFT_SCHEMA: &str = "bkpt.system-draft.v1";
/// The most items one batch holds, counting each point a module item adds.
pub const MAX_ITEMS: usize = 64;
pub const MAX_BATCH_BYTES: usize = 256 * 1024;
pub const MAX_OPEN_BATCHES: usize = 4;

/// What a batch was planned against: the design it belongs to for its whole
/// life, and the digests of the design file and the links file then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Base {
    /// The identity of the design, as the caller names it.
    pub document: String,
    pub design_sha256: String,
    /// `None` when there was no links file.
    #[serde(default)]
    pub links_sha256: Option<String>,
}

/// A ghost batch: the agent's proposal of one transaction, kept in Studio's
/// memory only until the engineer keeps or discards it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub id: String,
    pub revision: u32,
    pub base: Base,
    pub conversation: String,
    pub summary: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    Module(ModuleItem),
    Point(PointItem),
    Connection(ConnectionItem),
    /// A new intent for an element that is already in the graph.
    Intent(IntentItem),
    /// A flow or state diagram of a module, read from its source.
    Diagram(DiagramItem),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleItem {
    #[serde(rename = "ref")]
    pub reference: String,
    pub why: String,
    pub parent: Place,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<NewPoint>,
}

/// A point a module item adds to its module. Its `ref` names it in other
/// items of the batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPoint {
    #[serde(rename = "ref")]
    pub reference: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// A lead can sit on it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub probe: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointItem {
    #[serde(rename = "ref")]
    pub reference: String,
    pub why: String,
    pub on: Place,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub probe: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionItem {
    #[serde(rename = "ref")]
    pub reference: String,
    pub why: String,
    pub from: PointRef,
    pub to: PointRef,
    #[serde(default)]
    pub meaning: Meaning,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentItem {
    #[serde(rename = "ref")]
    pub reference: String,
    pub why: String,
    pub subject: Subject,
    pub intent: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagramItem {
    #[serde(rename = "ref")]
    pub reference: String,
    pub why: String,
    /// The module it belongs to.
    pub subject: Subject,
    pub diagram_kind: diagram::Kind,
    pub label: String,
    pub nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<Edge>,
    /// The id of the kept diagram that this one takes the place of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// Its files as they were when the agent sent it. The agent neither sends
    /// them nor is told of them.
    #[serde(skip)]
    pub sources: Vec<SourceFile>,
}

/// An element already in the graph, as the projection names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub occurrence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
}

impl Subject {
    pub fn element(&self) -> Element {
        Element { occurrence: self.occurrence.clone(), contact: self.contact.clone(), relation: self.relation.clone() }
    }
}

/// A wire, or a signal that flows one way from `from` to `to`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Meaning {
    #[default]
    #[serde(alias = "continuity")]
    Wire,
    #[serde(alias = "functional_transfer")]
    Flow,
}

impl Meaning {
    fn kind(self) -> Kind {
        match self {
            Self::Wire => Kind::Wire,
            Self::Flow => Kind::Flow,
        }
    }
}

/// An occurrence: a module item of this batch by its `ref`, or one in the
/// graph by its path. JSON: `{"ref": "m1"}` or `{"occurrence": "root/a"}`.
/// A plain string is read as the path, which is what a model writes first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(into = "PlaceForm")]
pub enum Place {
    Item(String),
    Occurrence(String),
}

impl<'de> Deserialize<'de> for Place {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::String(occurrence) => Ok(Self::Occurrence(occurrence)),
            other => serde_json::from_value::<PlaceForm>(other)
                .map_err(serde::de::Error::custom)?
                .try_into()
                .map_err(serde::de::Error::custom),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceForm {
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    occurrence: Option<String>,
}

impl TryFrom<PlaceForm> for Place {
    type Error = String;

    fn try_from(form: PlaceForm) -> Result<Self, String> {
        match (form.reference, form.occurrence) {
            (Some(reference), None) => Ok(Self::Item(reference)),
            (None, Some(occurrence)) => Ok(Self::Occurrence(occurrence)),
            _ => Err("an occurrence is {\"ref\": <a module item of this batch>} or {\"occurrence\": <its path>}, one of the two".to_owned()),
        }
    }
}

impl From<Place> for PlaceForm {
    fn from(place: Place) -> Self {
        match place {
            Place::Item(reference) => Self { reference: Some(reference), occurrence: None },
            Place::Occurrence(occurrence) => Self { reference: None, occurrence: Some(occurrence) },
        }
    }
}

/// A point: one a point item or module item of this batch adds, by its
/// `ref`, or one in the graph. JSON: `{"ref": "p1"}` or
/// `{"occurrence": "root/a", "contact": "in"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PointForm", into = "PointForm")]
pub enum PointRef {
    Item(String),
    At(End),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PointForm {
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    occurrence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contact: Option<String>,
}

impl TryFrom<PointForm> for PointRef {
    type Error = String;

    fn try_from(form: PointForm) -> Result<Self, String> {
        match (form.reference, form.occurrence, form.contact) {
            (Some(reference), None, None) => Ok(Self::Item(reference)),
            (None, Some(occurrence), Some(contact)) => Ok(Self::At(End { occurrence, contact })),
            _ => Err("a point is {\"ref\": <a point of this batch>} or {\"occurrence\": <its path>, \"contact\": <its id>}".to_owned()),
        }
    }
}

impl From<PointRef> for PointForm {
    fn from(point: PointRef) -> Self {
        match point {
            PointRef::Item(reference) => Self { reference: Some(reference), occurrence: None, contact: None },
            PointRef::At(end) => Self { reference: None, occurrence: Some(end.occurrence), contact: Some(end.contact) },
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Item {
    pub fn reference(&self) -> &str {
        match self {
            Self::Module(item) => &item.reference,
            Self::Point(item) => &item.reference,
            Self::Connection(item) => &item.reference,
            Self::Intent(item) => &item.reference,
            Self::Diagram(item) => &item.reference,
        }
    }

    pub fn why(&self) -> &str {
        match self {
            Self::Module(item) => &item.why,
            Self::Point(item) => &item.why,
            Self::Connection(item) => &item.why,
            Self::Intent(item) => &item.why,
            Self::Diagram(item) => &item.why,
        }
    }

    /// The refs of the items this one needs, a module point named by the
    /// module item that adds it.
    fn needs(&self, owners: &HashMap<String, String>) -> Vec<String> {
        let place = |place: &Place| match place {
            Place::Item(reference) => Some(reference.clone()),
            Place::Occurrence(_) => None,
        };
        let point = |point: &PointRef| match point {
            PointRef::Item(reference) => Some(owners.get(reference).cloned().unwrap_or_else(|| reference.clone())),
            PointRef::At(_) => None,
        };
        let mut needs: Vec<String> = match self {
            Self::Module(item) => place(&item.parent).into_iter().collect(),
            Self::Point(item) => place(&item.on).into_iter().collect(),
            Self::Connection(item) => point(&item.from).into_iter().chain(point(&item.to)).collect(),
            Self::Intent(_) | Self::Diagram(_) => Vec::new(),
        };
        needs.dedup();
        needs
    }
}

impl Batch {
    /// A batch as the agent tool gives it, checked by `validate`.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_BATCH_BYTES {
            return Err(format!("A batch is at most {} KiB.", MAX_BATCH_BYTES / 1024));
        }
        let batch: Self = serde_json::from_slice(bytes).map_err(|error| format!("The batch is not valid: {error}"))?;
        batch.validate()?;
        batch.normalised()
    }

    pub fn from_value(value: Value) -> Result<Self, String> {
        let batch: Self = serde_json::from_value(value).map_err(|error| format!("The batch is not valid: {error}"))?;
        batch.validate()?;
        batch.normalised()
    }

    /// The batch with every intent and its summary as the links file stores
    /// them: line breaks as LF, which the engine requires.
    fn normalised(mut self) -> Result<Self, String> {
        let text = |text: &mut String| -> Result<(), String> {
            *text = links_file::checked_intent(text)?;
            Ok(())
        };
        let optional = |intent: &mut Option<String>| -> Result<(), String> {
            match intent {
                Some(intent) => text(intent),
                None => Ok(()),
            }
        };
        text(&mut self.summary)?;
        for item in &mut self.items {
            match item {
                Item::Module(module) => {
                    optional(&mut module.intent)?;
                    for point in &mut module.points {
                        optional(&mut point.intent)?;
                    }
                }
                Item::Point(point) => optional(&mut point.intent)?,
                Item::Connection(connection) => optional(&mut connection.intent)?,
                Item::Intent(change) => text(&mut change.intent)?,
                Item::Diagram(_) => {}
            }
        }
        Ok(self)
    }

    /// The files its diagrams name, for `drawn_from` and `with_diagrams`.
    pub fn diagram_files(&self) -> BTreeSet<&str> {
        let named = self.items.iter().flat_map(|item| match item {
            Item::Diagram(item) => diagram::files(&item.nodes, &item.edges),
            _ => BTreeSet::new(),
        });
        named.collect()
    }

    /// Notes the files of its diagrams as they were read when it came in. One
    /// that changes after that makes its diagrams need refresh.
    pub fn drawn_from(mut self, files: &Files) -> Self {
        for item in &mut self.items {
            let Item::Diagram(item) = item else { continue };
            let read = |path: &str| Some(SourceFile { path: path.to_owned(), sha256: files.get(path)?.as_ref().ok()?.sha256.clone() });
            item.sources = diagram::files(&item.nodes, &item.edges).into_iter().filter_map(read).collect();
        }
        self
    }

    /// A diagram that `before` has just the same was drawn from the files as
    /// they were then, however often it is sent.
    fn drawn_as_in(&mut self, before: &Self) {
        for item in &mut self.items {
            let Item::Diagram(item) = item else { continue };
            let Some(Item::Diagram(sent)) = before.item(&item.reference) else { continue };
            if (DiagramItem { sources: sent.sources.clone(), ..item.clone() }) == *sent {
                item.sources.retain(|source| !sent.sources.iter().any(|known| known.path == source.path));
                item.sources.extend(sent.sources.iter().cloned());
            }
        }
    }

    /// Whether the agent sent the same as `other`, whatever Studio read for
    /// the two since.
    fn sent_as(&self, other: &Self) -> bool {
        let sent = |batch: &Self| {
            let mut batch = batch.clone();
            for item in &mut batch.items {
                if let Item::Diagram(item) = item {
                    item.sources.clear();
                }
            }
            batch
        };
        sent(self) == sent(other)
    }

    /// The item a ref names, a module point by the module item that adds it.
    pub fn owner_of(&self, reference: &str) -> String {
        self.owners().get(reference).cloned().unwrap_or_else(|| reference.to_owned())
    }

    /// The chosen items and every item they need, in batch order, and those
    /// of them that were not chosen. Refused when a ref names no item.
    pub fn keep_closure(&self, references: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
        let owners = self.owners();
        let needs = |reference: &str| self.item(reference).map(|item| item.needs(&owners)).unwrap_or_default();
        let mut chosen: Vec<String> = Vec::new();
        for reference in references {
            let reference = self.owner_of(reference);
            if self.item(&reference).is_none() {
                return Err(format!("This batch has no item {reference}."));
            }
            if !chosen.contains(&reference) {
                chosen.push(reference);
            }
        }
        let mut closure: Vec<String> = chosen.clone();
        let mut index = 0;
        while let Some(reference) = closure.get(index).cloned() {
            for need in needs(&reference) {
                if !closure.contains(&need) {
                    closure.push(need);
                }
            }
            index += 1;
        }
        let kept: Vec<String> =
            self.items.iter().map(Item::reference).filter(|reference| closure.iter().any(|kept| kept == reference)).map(str::to_owned).collect();
        let also = kept.iter().filter(|reference| !chosen.contains(reference)).cloned().collect();
        Ok((kept, also))
    }

    /// The items discarding `references` removes, in batch order: the
    /// chosen ones and every item that needs one of them, however
    /// indirectly. Refused when a ref names no item.
    pub fn discarding(&self, references: &[String]) -> Result<Vec<String>, String> {
        let owners = self.owners();
        let mut removed: HashSet<String> = HashSet::new();
        for reference in references {
            let reference = self.owner_of(reference);
            if self.item(&reference).is_none() {
                return Err(format!("This batch has no item {reference}."));
            }
            removed.insert(reference);
        }
        loop {
            let before = removed.len();
            for item in &self.items {
                if item.needs(&owners).iter().any(|need| removed.contains(need)) {
                    removed.insert(item.reference().to_owned());
                }
            }
            if removed.len() == before {
                break;
            }
        }
        Ok(self.items.iter().map(Item::reference).filter(|reference| removed.contains(*reference)).map(str::to_owned).collect())
    }

    /// Each module point's ref and the module item that adds it.
    fn owners(&self) -> HashMap<String, String> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Module(module) => Some(module),
                _ => None,
            })
            .flat_map(|module| module.points.iter().map(|point| (point.reference.clone(), module.reference.clone())))
            .collect()
    }

    pub fn item(&self, reference: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.reference() == reference)
    }

    /// Everything about a batch that needs neither the graph nor the links
    /// file: its form, its limits, and that each ref names the right kind
    /// of item of the same batch.
    pub fn validate(&self) -> Result<(), String> {
        let plain = |id: &str, what: &str| {
            if declared::plain_id(id) {
                Ok(())
            } else {
                Err(format!("{what} must be 1 to 128 letters, digits, '.', '_' or '-': {id:?}"))
            }
        };
        plain(&self.id, "id")?;
        if self.base.document.trim().is_empty() {
            return Err("base.document must name the design the batch is for.".to_owned());
        }
        if !is_digest(&self.base.design_sha256) || self.base.links_sha256.as_deref().is_some_and(|digest| !is_digest(digest)) {
            return Err("base.design_sha256 and base.links_sha256 must be the SHA-256 digests bkpt_system reported, 64 hexadecimal digits.".to_owned());
        }
        if !links_file::plain_label(&self.conversation) {
            return Err("conversation must be plain text on one line, 1 to 512 bytes.".to_owned());
        }
        links_file::checked_intent(&self.summary).map_err(|_| {
            format!("summary must be text of 1 to {} bytes, not blank, with no control characters except line breaks.", links_file::MAX_INTENT_BYTES)
        })?;
        let count: usize = self
            .items
            .iter()
            .map(|item| match item {
                Item::Module(module) => 1 + module.points.len(),
                _ => 1,
            })
            .sum();
        if count == 0 {
            return Err("A batch needs at least one item.".to_owned());
        }
        if count > MAX_ITEMS {
            return Err(format!("A batch holds at most {MAX_ITEMS} items, counting each point of a module; this one has {count}."));
        }
        let mut modules: HashSet<&str> = HashSet::new();
        let mut points: HashSet<&str> = HashSet::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut replaced: HashSet<&str> = HashSet::new();
        for item in &self.items {
            let reference = item.reference();
            plain(reference, "ref")?;
            if !seen.insert(reference) {
                return Err(format!("Two items have the ref {reference}."));
            }
            if !links_file::plain_label(item.why()) {
                return Err(format!("{reference}: why must say why the item is suggested, on one line of 1 to 512 bytes."));
            }
            let label = |label: &str| {
                if links_file::plain_label(label) {
                    Ok(())
                } else {
                    Err(format!("{reference}: label must be plain text on one line, 1 to 512 bytes."))
                }
            };
            let intent = |intent: Option<&str>| match intent {
                Some(text) => links_file::checked_intent(text).map(|_| ()).map_err(|error| format!("{reference}: {error}")),
                None => Ok(()),
            };
            match item {
                Item::Module(module) => {
                    label(&module.label)?;
                    intent(module.intent.as_deref())?;
                    modules.insert(reference);
                    for point in &module.points {
                        plain(&point.reference, "ref")?;
                        if !seen.insert(point.reference.as_str()) {
                            return Err(format!("Two items have the ref {}.", point.reference));
                        }
                        label(&point.label)?;
                        intent(point.intent.as_deref())?;
                        points.insert(point.reference.as_str());
                    }
                }
                Item::Point(point) => {
                    label(&point.label)?;
                    intent(point.intent.as_deref())?;
                    points.insert(reference);
                }
                Item::Connection(connection) => {
                    intent(connection.intent.as_deref())?;
                    if connection.from == connection.to {
                        return Err(format!("{reference}: a connection needs two different points."));
                    }
                }
                Item::Intent(change) => {
                    intent(Some(&change.intent))?;
                    if change.subject.contact.is_some() && change.subject.relation.is_some() {
                        return Err(format!("{reference}: subject names one point or one relation, not both."));
                    }
                }
                // What is wrong inside a diagram is said of that item alone,
                // by `with_diagrams`.
                Item::Diagram(diagram) => {
                    label(&diagram.label)?;
                    if diagram.subject.contact.is_some() || diagram.subject.relation.is_some() {
                        return Err(format!("{reference}: a diagram belongs to a module, so its subject has an occurrence and nothing else."));
                    }
                    if let Some(id) = &diagram.replaces {
                        plain(id, "replaces")?;
                        if !replaced.insert(id) {
                            return Err(format!("Two items replace the diagram {id}."));
                        }
                    }
                }
            }
        }
        for item in &self.items {
            let reference = item.reference();
            // Paths are shown to the engineer, so they hold no line breaks
            // or direction controls that could forge what is shown.
            let path = |text: &str| {
                if text.trim().is_empty() || text.chars().any(|character| character.is_control() || links_file::is_direction_control(character)) {
                    Err(format!("{reference}: an occurrence path, contact or relation must be plain text on one line: {text:?}"))
                } else {
                    Ok(())
                }
            };
            match item {
                Item::Module(ModuleItem { parent: Place::Occurrence(occurrence), .. }) | Item::Point(PointItem { on: Place::Occurrence(occurrence), .. }) => {
                    path(occurrence)?
                }
                Item::Connection(connection) => {
                    for end in [&connection.from, &connection.to] {
                        if let PointRef::At(end) = end {
                            path(&end.occurrence)?;
                            path(&end.contact)?;
                        }
                    }
                }
                Item::Intent(change) => {
                    path(&change.subject.occurrence)?;
                    for named in change.subject.contact.iter().chain(change.subject.relation.iter()) {
                        path(named)?;
                    }
                }
                Item::Diagram(diagram) => path(&diagram.subject.occurrence)?,
                _ => {}
            }
            let place = |place: &Place| match place {
                Place::Item(target) if target == reference => Err(format!("{reference} names itself.")),
                Place::Item(target) if !modules.contains(target.as_str()) => {
                    Err(format!("{reference} names {target}, which is not a module item of this batch."))
                }
                _ => Ok(()),
            };
            let point = |point: &PointRef| match point {
                PointRef::Item(target) if !points.contains(target.as_str()) => {
                    Err(format!("{reference} names {target}, which is not a point of this batch."))
                }
                _ => Ok(()),
            };
            match item {
                Item::Module(module) => place(&module.parent)?,
                Item::Point(new) => place(&new.on)?,
                Item::Connection(connection) => {
                    point(&connection.from)?;
                    point(&connection.to)?;
                }
                Item::Intent(_) | Item::Diagram(_) => {}
            }
        }
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_BATCH_BYTES {
            return Err(format!("A batch is at most {} KiB.", MAX_BATCH_BYTES / 1024));
        }
        Ok(())
    }

    /// Whether the design or the links file changed since the batch was
    /// planned. A stale batch is converted again before any preview or Keep.
    pub fn is_stale(&self, design_sha256: &str, links_sha256: Option<&str>) -> bool {
        self.base.design_sha256 != design_sha256 || self.base.links_sha256.as_deref() != links_sha256
    }
}

/// Agent text for a line the engineer reads, such as an approval: line
/// breaks, other controls and direction controls become spaces, so it
/// cannot start a line of its own or reorder what is shown.
pub fn one_line(text: &str) -> String {
    text.chars()
        .map(|character| if character.is_control() || links_file::is_direction_control(character) { ' ' } else { character })
        .collect()
}

/// How `Store::put` took a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    New,
    Replaced,
    /// A retry of the stored revision with the same content.
    Unchanged,
}

/// The open batches of one graph, in Studio's memory only.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Store {
    document: String,
    batches: Vec<Batch>,
}

impl Store {
    pub fn new(document: impl Into<String>) -> Self {
        Self { document: document.into(), batches: Vec::new() }
    }

    pub fn document(&self) -> &str {
        &self.document
    }

    pub fn batches(&self) -> &[Batch] {
        &self.batches
    }

    pub fn get(&self, id: &str) -> Option<&Batch> {
        self.batches.iter().find(|batch| batch.id == id)
    }

    pub fn remove(&mut self, id: &str) -> Option<Batch> {
        let index = self.batches.iter().position(|batch| batch.id == id)?;
        Some(self.batches.remove(index))
    }

    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// Whether `conversation` may replace or clear batch `id`. A batch
    /// belongs to the conversation that opened it; another may read it.
    pub fn writable_by(&self, id: &str, conversation: &str) -> Result<(), String> {
        match self.get(id) {
            Some(open) if open.conversation != conversation => Err(format!(
                "Batch {id} belongs to another conversation. You can read it, but only that conversation can change or clear it; use another batch id for your own suggestions."
            )),
            _ => Ok(()),
        }
    }

    /// Opens or replaces a batch. A batch replaces the open one with its id
    /// only with a higher revision; the same revision with the same content
    /// is a retry and changes nothing. It must be for this graph's design
    /// and planned against the design and links file as they are now.
    pub fn put(&mut self, mut batch: Batch, design_sha256: &str, links_sha256: Option<&str>) -> Result<Stored, String> {
        batch.validate()?;
        if batch.base.document != self.document {
            return Err(format!(
                "This batch is for {}, but the graph open is {}. A batch belongs to one design.",
                batch.base.document, self.document
            ));
        }
        let position = self.batches.iter().position(|open| open.id == batch.id);
        if let Some(open) = position.and_then(|index| self.batches.get(index)) {
            if open.revision == batch.revision && open.sent_as(&batch) {
                return Ok(Stored::Unchanged);
            }
            if batch.revision <= open.revision {
                return Err(format!(
                    "Batch {} is open at revision {}. Send a higher revision to replace it; read it first if you lost it.",
                    batch.id, open.revision
                ));
            }
        }
        if batch.is_stale(design_sha256, links_sha256) {
            return Err("The design or the links file changed since this batch was planned. Read the graph again and plan the batch against it.".to_owned());
        }
        match position.and_then(|index| self.batches.get_mut(index)) {
            Some(open) => {
                batch.drawn_as_in(open);
                *open = batch;
                Ok(Stored::Replaced)
            }
            None => {
                if self.batches.len() >= MAX_OPEN_BATCHES {
                    return Err(format!(
                        "{MAX_OPEN_BATCHES} batches are open on this graph already. Replace one, or wait until the engineer keeps or discards one."
                    ));
                }
                self.batches.push(batch);
                Ok(Stored::New)
            }
        }
    }

    /// Puts back the batch an undone Keep took, as it was before that Keep.
    /// `left` is the revision of the rest that Keep left open, `None` when it
    /// left nothing. Refused when the batch open with that id is not that
    /// rest, so a newer revision the agent sent since is never replaced.
    pub fn restore(&mut self, batch: Batch, left: Option<u32>) -> Result<(), String> {
        if batch.base.document != self.document {
            return Err(format!("Batch {} is for {}, not for the graph open.", batch.id, batch.base.document));
        }
        match self.batches.iter().position(|open| open.id == batch.id) {
            Some(index) => {
                let open = self.batches.get_mut(index).ok_or_else(|| format!("Batch {} is not open.", batch.id))?;
                if Some(open.revision) != left {
                    return Err(format!(
                        "Batch {} is open at revision {}, which is not what the Keep left, so the batch is not put back.",
                        batch.id, open.revision
                    ));
                }
                *open = batch;
                Ok(())
            }
            None => {
                if self.batches.len() >= MAX_OPEN_BATCHES {
                    return Err(format!("{MAX_OPEN_BATCHES} batches are open on this graph, so batch {} is not put back.", batch.id));
                }
                self.batches.push(batch);
                Ok(())
            }
        }
    }

    /// Discards the items `references` names and every item that needs one
    /// of them. What is left stays open at the next revision with its base
    /// unchanged; a batch left empty is closed. Returns the refs discarded
    /// and the revision left open, if any.
    pub fn discard_items(&mut self, id: &str, references: &[String]) -> Result<(Vec<String>, Option<u32>), String> {
        let index = self.batches.iter().position(|open| open.id == id).ok_or_else(|| format!("No batch {id} is open."))?;
        let open = self.batches.get(index).ok_or_else(|| format!("No batch {id} is open."))?;
        let removed = open.discarding(references)?;
        let items: Vec<Item> = open.items.iter().filter(|item| !removed.iter().any(|gone| gone == item.reference())).cloned().collect();
        if items.is_empty() {
            self.batches.remove(index);
            return Ok((removed, None));
        }
        let revision = open.revision.checked_add(1).ok_or_else(|| "The batch revision cannot advance any further.".to_owned())?;
        let next = Batch { revision, items, ..open.clone() };
        if let Some(slot) = self.batches.get_mut(index) {
            *slot = next;
        }
        Ok((removed, Some(revision)))
    }
}

/// An entry a Keep writes, or the declared entry whose intent it changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    /// The batch ref: an item's, or a module point's.
    pub reference: String,
    pub section: Section,
    /// The entry id in the links file.
    pub entry: String,
    /// The module's occurrence, the point's occurrence, or the occurrence
    /// that owns the connection.
    pub occurrence: String,
    pub contact: Option<String>,
    pub relation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Keep adds these entries: a module item's module, then its points.
    Adds(Vec<Committed>),
    /// Keep changes the intent of this declared entry and nothing else.
    ChangesIntent(Committed),
    /// Drawn as a proposal, but Keep cannot apply it, for this reason.
    PreviewOnly(String),
    /// Neither drawn nor kept, for this reason.
    Failed(String),
    /// A diagram, before `with_diagrams` checked it.
    Unread,
    /// Keep writes this diagram in the view file, once each of its files is
    /// linked. `unlinked` has those that are not. `replaces` is the kept one
    /// that it takes the place of, as that was drawn then.
    Draws { diagram: Diagram, unlinked: Vec<String>, replaces: Option<Box<Diagram>> },
    /// Drawn as a diagram, but a file changed since it was read from it, for
    /// the reason said here.
    Changed { diagram: Diagram, reason: String },
}

impl Outcome {
    /// Why Keep cannot apply the item, `None` when it can.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Self::Adds(_) | Self::ChangesIntent(_) => None,
            Self::PreviewOnly(reason) | Self::Failed(reason) | Self::Changed { reason, .. } => Some(reason.clone()),
            Self::Unread => Some("its files were not read yet".to_owned()),
            Self::Draws { diagram, unlinked, .. } => {
                let named = match unlinked.as_slice() {
                    [] => return None,
                    [one] => format!("{one} is"),
                    [first, others @ ..] => format!("{first} and {} more of its files are", others.len()),
                };
                Some(format!("{named} not linked to {}, to a module in it or to one around it", diagram.subject))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemOutcome {
    pub reference: String,
    pub outcome: Outcome,
}

/// What the page reads a batch against: the links file and the graph as
/// drawn without the batch, their digests, and the design's file name for
/// a links file that does not name it yet.
pub struct Current<'a> {
    pub file: &'a LinksFile,
    pub graph: &'a Graph,
    pub design_sha256: &'a str,
    pub links_sha256: Option<&'a str>,
    pub design_name: &'a str,
}

/// One conversion of a batch: the draft document the engine draws and the
/// sidecar Keep writes, made together so they cannot differ.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversion {
    pub batch: String,
    pub revision: u32,
    /// The document of the batch and the digests it was converted against.
    pub base: Base,
    pub items: Vec<ItemOutcome>,
    /// The `bkpt.system-draft.v1` document for `project --draft`.
    pub draft: Value,
    original: LinksFile,
    everything: LinksFile,
    design_name: String,
}

impl Conversion {
    pub fn draft_bytes(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(&self.draft)
    }

    pub fn outcome(&self, reference: &str) -> Option<&Outcome> {
        self.items.iter().find(|item| item.reference == reference).map(|item| &item.outcome)
    }

    /// Whether it was made from the design and links file as they are now.
    pub fn is_current(&self, design_sha256: &str, links_sha256: Option<&str>) -> bool {
        self.base.design_sha256 == design_sha256 && self.base.links_sha256.as_deref() == links_sha256
    }

    /// Whether Keep can apply the item, and why not.
    pub fn keepable(&self, reference: &str) -> Result<(), String> {
        match self.outcome(reference).map(Outcome::refusal) {
            Some(None) => Ok(()),
            Some(Some(reason)) => Err(format!("{reference} cannot be kept: {reason}")),
            None => Err(format!("This batch has no item {reference}.")),
        }
    }

    /// The conversion with its diagrams checked. The engine draws none of
    /// them, so `convert` leaves them to this. It can be done again on the
    /// result, as a Keep does with the files read once more. No diagram gets
    /// an id of `taken`, where each one drawn adds its own.
    pub fn with_diagrams(mut self, batch: &Batch, current: &CurrentSources, taken: &mut HashSet<String>) -> Self {
        let instances = current.assembly.instances.iter();
        let parents: Parents = instances.filter_map(|instance| Some((instance.id.as_str(), instance.parent.as_deref()?))).collect();
        for converted in &mut self.items {
            if let Some(Item::Diagram(item)) = batch.item(&converted.reference) {
                converted.outcome = drawing(batch, item, current, &parents, taken).unwrap_or_else(Outcome::Failed);
                if let Outcome::Draws { diagram, .. } | Outcome::Changed { diagram, .. } = &converted.outcome {
                    taken.insert(diagram.id.clone());
                }
            }
        }
        self
    }

    /// The diagrams of the batch as the layers show them, by their refs. One that takes the
    /// place of a kept diagram stands beside it until then.
    pub fn drawn_diagrams(&self, batch: &Batch) -> Vec<(String, Drawn)> {
        let drawn = self.items.iter().filter_map(|item| {
            let (Outcome::Draws { diagram, .. } | Outcome::Changed { diagram, .. }) = &item.outcome else {
                return None;
            };
            let replaces = matches!(batch.item(&item.reference), Some(Item::Diagram(item)) if item.replaces.is_some());
            let id = if replaces { format!("{}/{}", batch.id, item.reference) } else { diagram.id.clone() };
            let drawn = Drawn { id, diagram: diagram.clone(), standing: Standing::Suggested(item.outcome.refusal()) };
            Some((item.reference.clone(), drawn))
        });
        drawn.collect()
    }

    /// Whether Keep of `selection` writes in the links file. What it keeps in
    /// the view file is `keep_diagrams`'s.
    pub fn keeps_structure(&self, batch: &Batch, selection: &Selection) -> bool {
        let mut structure = batch.items.iter().filter(|item| !matches!(item, Item::Diagram(_))).map(Item::reference);
        structure.any(|reference| match selection {
            Selection::All => self.keepable(reference).is_ok(),
            Selection::Items(chosen) => chosen.iter().any(|chosen| batch.owner_of(chosen) == reference),
        })
    }
}

/// What the diagrams of a batch are checked against.
pub struct CurrentSources<'a> {
    /// The files they name, as they are on disk now.
    pub files: &'a Files,
    /// What `inside::files` says of the links file.
    pub links: &'a [FileLink],
    pub spelling: Spelling,
    pub assembly: &'a Assembly,
    pub view: &'a ViewFile,
}

/// The module around each module that lies in one.
type Parents<'a> = HashMap<&'a str, &'a str>;

impl CurrentSources<'_> {
    /// Whether the file is linked to `subject`, to a module in it or to one
    /// around it.
    fn linked(&self, path: &str, subject: &str, parents: &Parents) -> bool {
        // No more steps than there are parents, whatever they say.
        let within = |inner: &str, outer: &str| {
            std::iter::successors(Some(inner), |id| parents.get(*id).copied()).take(parents.len() + 1).any(|id| id == outer)
        };
        let path = self.spelling.key(path);
        let links = self.links.iter().filter(|link| self.spelling.key(&link.path) == path);
        links.flat_map(|link| &link.modules).any(|module| within(subject, module) || within(module, subject))
    }
}

/// A diagram of a batch as Keep would write it.
fn drawing(batch: &Batch, item: &DiagramItem, current: &CurrentSources, parents: &Parents, taken: &HashSet<String>) -> Result<Outcome, String> {
    diagram::check_drawing(item.diagram_kind, &item.nodes, &item.edges)?;
    let subject = item.subject.occurrence.as_str();
    if !current.assembly.instances.iter().any(|instance| instance.id == subject && !instance.draft) {
        return Err(format!("{subject} is not a module of the graph"));
    }
    let replaces = match &item.replaces {
        Some(id) => {
            let kept = view_file::drawn_diagram(current.view, current.assembly, id).ok_or_else(|| format!("there is no kept diagram {id} to replace"))?;
            if kept.subject != subject {
                return Err(format!("the diagram {id} belongs to {}, so one of {subject} does not replace it", kept.subject));
            }
            Some(Box::new(kept.clone()))
        }
        None => None,
    };
    let id = replaces.as_ref().map_or_else(|| current.view.fresh_diagram_id(&item.label, taken), |kept| kept.id.clone());
    let mut lines: HashMap<&str, u32> = HashMap::new();
    let (mut sources, mut changed) = (Vec::new(), None);
    for path in diagram::files(&item.nodes, &item.edges) {
        let before = item.sources.iter().find(|source| source.path == path);
        let (reason, source) = match (current.files.get(path), before) {
            (None, _) => return Ok(Outcome::Unread),
            (Some(Err(reason)), None) => return Err(reason.clone()),
            (Some(Ok(_)), None) => return Err(format!("{path} could not be read when the diagram was sent, and now it can. Send the diagram again")),
            (Some(Err(reason)), Some(before)) => (Some(format!("{reason}. It could be read when the diagram was drawn")), before.clone()),
            (Some(Ok(now)), Some(before)) if !now.sha256.eq_ignore_ascii_case(&before.sha256) => {
                (Some(format!("{path} changed since the diagram was drawn from it")), before.clone())
            }
            (Some(Ok(now)), Some(_)) => {
                lines.insert(path, now.lines);
                (None, SourceFile { path: path.to_owned(), sha256: now.sha256.clone() })
            }
        };
        changed = changed.or(reason);
        sources.push(source);
    }
    // The lines of a file that changed were those of the file before.
    diagram::check_lines(item.diagram_kind, &item.nodes, &item.edges, |path| lines.get(path).copied())?;
    let unlinked =
        sources.iter().filter(|source| !current.linked(&source.path, subject, parents)).map(|source| source.path.clone()).collect();
    let diagram = Diagram {
        id,
        kind: item.diagram_kind,
        label: item.label.clone(),
        subject: subject.to_owned(),
        nodes: item.nodes.clone(),
        edges: item.edges.clone(),
        sources,
        by: batch.conversation.clone(),
        why: item.why.clone(),
    };
    diagram::check(&diagram)?;
    Ok(match changed {
        Some(reason) => Outcome::Changed { diagram, reason },
        None => Outcome::Draws { diagram, unlinked, replaces },
    })
}

/// Whether the graph records the element, so it exists but is not a hand edit.
fn recorded(graph: &Graph, element: &Element) -> bool {
    match (&element.contact, &element.relation) {
        (None, Some(relation)) => graph.has_recorded_relation(&element.occurrence, relation),
        (Some(contact), None) => graph.has_point(&element.occurrence, contact),
        _ => graph.has_occurrence(&element.occurrence),
    }
}

/// One hand edit of a converted item, refused when the links file says the
/// same already: a batch item adds something new or nothing.
fn step(file: &LinksFile, graph: &Graph, op: EditOp, why: &str) -> Result<(LinksFile, String), String> {
    let applied = declared::apply(file, op, &Author::Kept { basis: why.to_owned() }, graph)?;
    if let Ok(existing) = file.declared.by_id(&applied.id) {
        return Err(format!("the links file has this already: {}", declared::entry_text(file, &existing)));
    }
    if !applied.created {
        return Err("the links file has this already".to_owned());
    }
    Ok((applied.file, applied.id))
}

fn entry<'a>(file: &'a LinksFile, section: Section, id: &str) -> Option<&'a Value> {
    file.declared.list(section).iter().find(|value| value.get("id").and_then(Value::as_str) == Some(id))
}

/// The slot id `apply` chose for the new module `id`.
fn slot_of(file: &LinksFile, id: &str) -> Result<String, String> {
    entry(file, Section::Modules, id)
        .and_then(|value| value.get("slot"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("the new module {id} could not be read back"))
}

fn contact_of(file: &LinksFile, id: &str) -> Result<String, String> {
    entry(file, Section::Contacts, id)
        .and_then(|value| value.get("contact"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("the new point {id} could not be read back"))
}

struct Converter<'a> {
    file: LinksFile,
    graph: Graph,
    original: &'a LinksFile,
    committed: HashMap<String, Committed>,
}

impl Converter<'_> {
    fn occurrence(&self, place: &Place) -> Result<String, String> {
        match place {
            Place::Occurrence(occurrence) => Ok(occurrence.clone()),
            Place::Item(reference) => self
                .committed
                .get(reference)
                .map(|committed| committed.occurrence.clone())
                .ok_or_else(|| format!("{reference} is not added")),
        }
    }

    fn point(&self, point: &PointRef) -> Result<End, String> {
        match point {
            PointRef::At(end) => Ok(end.clone()),
            PointRef::Item(reference) => self
                .committed
                .get(reference)
                .and_then(|committed| Some(End { occurrence: committed.occurrence.clone(), contact: committed.contact.clone()? }))
                .ok_or_else(|| format!("{reference} is not added")),
        }
    }

    fn add_point(
        file: &LinksFile,
        graph: &mut Graph,
        reference: &str,
        occurrence: String,
        point: (&str, Option<&String>, bool),
        why: &str,
    ) -> Result<(LinksFile, Committed), String> {
        let (label, intent, probe) = point;
        let op = EditOp::AddPoint { occurrence: occurrence.clone(), label: label.to_owned(), probe, planned: true, intent: intent.cloned() };
        let (next, id) = step(file, graph, op, why)?;
        let contact = contact_of(&next, &id)?;
        graph.add_drawn(&occurrence, Some(&contact));
        let committed = Committed {
            reference: reference.to_owned(),
            section: Section::Contacts,
            entry: id,
            occurrence,
            contact: Some(contact),
            relation: None,
        };
        Ok((next, committed))
    }

    /// Converts one item whose items it names are converted, committing it
    /// only when every edit of it succeeds.
    fn convert(&mut self, item: &Item) -> Outcome {
        let mut file = self.file.clone();
        let mut graph = self.graph.clone();
        let why = item.why();
        let result: Result<Outcome, String> = (|| match item {
            Item::Module(module) => {
                let parent = self.occurrence(&module.parent)?;
                let op = EditOp::AddModule {
                    parent: parent.clone(),
                    label: module.label.clone(),
                    point: None,
                    planned: true,
                    intent: module.intent.clone(),
                };
                let (next, id) = step(&file, &graph, op, why)?;
                file = next;
                let occurrence = format!("{parent}/{}", slot_of(&file, &id)?);
                graph.add_drawn(&occurrence, None);
                let mut adds = vec![Committed {
                    reference: module.reference.clone(),
                    section: Section::Modules,
                    entry: id,
                    occurrence: occurrence.clone(),
                    contact: None,
                    relation: None,
                }];
                for point in &module.points {
                    let (next, committed) = Self::add_point(
                        &file,
                        &mut graph,
                        &point.reference,
                        occurrence.clone(),
                        (&point.label, point.intent.as_ref(), point.probe),
                        why,
                    )
                    .map_err(|reason| format!("point {}: {reason}", point.reference))?;
                    file = next;
                    adds.push(committed);
                }
                Ok(Outcome::Adds(adds))
            }
            Item::Point(point) => {
                let occurrence = self.occurrence(&point.on)?;
                let (next, committed) =
                    Self::add_point(&file, &mut graph, &point.reference, occurrence, (&point.label, point.intent.as_ref(), point.probe), why)?;
                file = next;
                Ok(Outcome::Adds(vec![committed]))
            }
            Item::Connection(connection) => {
                let (from, to) = (self.point(&connection.from)?, self.point(&connection.to)?);
                let owner = declared::relation_owner(&from.occurrence, &to.occurrence);
                let op = EditOp::Connect { from, to, kind: connection.meaning.kind(), planned: true, intent: connection.intent.clone() };
                let (next, id) = step(&file, &graph, op, why)?;
                file = next;
                Ok(Outcome::Adds(vec![Committed {
                    reference: connection.reference.clone(),
                    section: Section::Relations,
                    entry: id.clone(),
                    occurrence: owner,
                    contact: None,
                    relation: Some(id),
                }]))
            }
            Item::Intent(change) => {
                let element = change.subject.element();
                let target = match declared::intent_target(&file, &graph, &element) {
                    Ok(target) => target,
                    Err(reason) if recorded(&graph, &element) => return Ok(Outcome::PreviewOnly(reason)),
                    Err(reason) => return Err(reason),
                };
                if self.original.declared.by_id(target.at.id()).is_err() {
                    return Err(format!("{} is added by this batch; give the intent on the item that adds it", element.describe()));
                }
                // Keep writes the entry as this conversion left it, so a
                // second change of the same entry would come along with the
                // first even when only one is kept.
                if let Some(other) = self.committed.values().find(|done| done.section == target.at.section && done.entry == target.at.id()) {
                    return Err(format!("{} changes the same hand edit {} already", other.reference, target.at.id()));
                }
                let op = EditOp::SetIntent { element: element.clone(), intent: Some(change.intent.clone()) };
                let applied = declared::apply(&file, op, &Author::Kept { basis: why.to_owned() }, &graph)?;
                if !applied.created {
                    return Err(format!("{} has this intent already", element.describe()));
                }
                file = applied.file;
                Ok(Outcome::ChangesIntent(Committed {
                    reference: change.reference.clone(),
                    section: target.at.section,
                    entry: applied.id,
                    occurrence: element.occurrence,
                    contact: element.contact,
                    relation: element.relation,
                }))
            }
            Item::Diagram(_) => Ok(Outcome::Unread),
        })();
        match result {
            Ok(outcome) => {
                let done: Vec<Committed> = match &outcome {
                    Outcome::Adds(adds) => adds.clone(),
                    Outcome::ChangesIntent(changed) => vec![changed.clone()],
                    Outcome::PreviewOnly(_) | Outcome::Failed(_) | Outcome::Unread | Outcome::Draws { .. } | Outcome::Changed { .. } => return outcome,
                };
                for committed in done {
                    self.committed.insert(committed.reference.clone(), committed);
                }
                self.file = file;
                self.graph = graph;
                outcome
            }
            Err(reason) => Outcome::Failed(reason),
        }
    }
}

/// Converts a batch against the links file and graph as they are now, by
/// the hand-edit rules (`declared::apply`): every new entry accepted,
/// planned and attributed to the agent with the item's `why`. Returns, per
/// item, what Keep would write or why it cannot, and the draft document
/// that shows exactly those entries. Items that name a failed item fail
/// with a reason that names it.
pub fn convert(batch: &Batch, current: &Current) -> Result<Conversion, String> {
    batch.validate()?;
    if let Some(locked) = &current.file.locked {
        return Err(links_file::Refusal::Locked { file: locked.clone() }.to_string());
    }
    let owners = batch.owners();
    let mut converter = Converter { file: current.file.clone(), graph: current.graph.clone(), original: current.file, committed: HashMap::new() };
    let mut outcomes: HashMap<String, Outcome> = HashMap::new();
    loop {
        let mut progress = false;
        for item in &batch.items {
            let reference = item.reference();
            if outcomes.contains_key(reference) {
                continue;
            }
            let needs = item.needs(&owners);
            let blocked = needs.iter().find_map(|need| match outcomes.get(need) {
                Some(Outcome::Failed(reason) | Outcome::PreviewOnly(reason)) => {
                    Some(format!("it needs {need}, which cannot be added: {reason}"))
                }
                _ => None,
            });
            if let Some(reason) = blocked {
                outcomes.insert(reference.to_owned(), Outcome::Failed(reason));
                progress = true;
                continue;
            }
            if needs.iter().all(|need| outcomes.contains_key(need)) {
                let outcome = converter.convert(item);
                outcomes.insert(reference.to_owned(), outcome);
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    let items: Vec<ItemOutcome> = batch
        .items
        .iter()
        .map(|item| ItemOutcome {
            reference: item.reference().to_owned(),
            outcome: outcomes
                .remove(item.reference())
                .unwrap_or_else(|| Outcome::Failed(format!("{} names items that name it in turn", item.reference()))),
        })
        .collect();
    let mut everything = converter.file;
    if everything.design.is_none() {
        everything.design = Some(current.design_name.to_owned());
    }
    let draft = draft_document(batch, &items, &everything)?;
    Ok(Conversion {
        batch: batch.id.clone(),
        revision: batch.revision,
        base: Base {
            document: batch.base.document.clone(),
            design_sha256: current.design_sha256.to_owned(),
            links_sha256: current.links_sha256.map(str::to_owned),
        },
        items,
        draft,
        original: current.file.clone(),
        everything,
        design_name: current.design_name.to_owned(),
    })
}

/// A new entry as a draft carries it: its `ref` in place of its evidence.
fn draft_entry(file: &LinksFile, committed: &Committed) -> Result<Value, String> {
    let mut value = entry(file, committed.section, &committed.entry)
        .cloned()
        .ok_or_else(|| format!("the new entry {} could not be read back", committed.entry))?;
    let object = value.as_object_mut().ok_or_else(|| format!("the new entry {} is not an object", committed.entry))?;
    object.shift_remove("evidence");
    object.insert("ref".to_owned(), json!(committed.reference));
    Ok(value)
}

fn draft_document(batch: &Batch, items: &[ItemOutcome], everything: &LinksFile) -> Result<Value, String> {
    let mut lists: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let mut intents: Vec<Value> = Vec::new();
    for (item, converted) in batch.items.iter().zip(items) {
        match (&converted.outcome, item) {
            (Outcome::Adds(adds), _) => {
                for committed in adds {
                    let list = match committed.section {
                        Section::Modules => "modules",
                        Section::Contacts => "contacts",
                        _ => "relations",
                    };
                    lists.entry(list).or_default().push(draft_entry(everything, committed)?);
                }
            }
            (Outcome::ChangesIntent(_) | Outcome::PreviewOnly(_), Item::Intent(change)) => {
                let intent = links_file::checked_intent(&change.intent).map_err(|error| format!("{}: {error}", change.reference))?;
                intents.push(json!({"ref": change.reference, "subject": change.subject, "intent": intent}));
            }
            _ => {}
        }
    }
    let mut declared = Map::new();
    for name in ["modules", "contacts", "relations"] {
        declared.insert(name.to_owned(), Value::Array(lists.remove(name).unwrap_or_default()));
    }
    let document = json!({
        "schema": DRAFT_SCHEMA,
        "batch": batch.id,
        "revision": batch.revision,
        "declared": declared,
        "intents": intents,
    });
    let bytes = serde_json::to_vec(&document).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_BATCH_BYTES {
        return Err(format!("The draft of this batch exceeds {} KiB.", MAX_BATCH_BYTES / 1024));
    }
    Ok(document)
}

/// The entries a projection's `overlay.errors` reports as invalid or
/// malformed in `after` but not in `before`, compared by kind and entry id
/// (or index, for an entry without a readable id), never by message.
pub fn new_overlay_errors(before: &Value, after: &Value) -> Vec<String> {
    let identity = |error: &Value| {
        let kind = error.get("kind").and_then(Value::as_str).unwrap_or_default().to_owned();
        match (error.get("id").and_then(Value::as_str), error.get("index").and_then(Value::as_u64)) {
            (Some(id), _) => (kind, Some(id.to_owned()), None),
            (None, index) => (kind, None, index),
        }
    };
    let errors = |reply: &Value| reply.pointer("/overlay/errors").and_then(Value::as_array).cloned().unwrap_or_default();
    let known: HashSet<_> = errors(before).iter().map(identity).collect();
    errors(after)
        .iter()
        .filter(|error| !known.contains(&identity(error)))
        .map(|error| {
            let (kind, id, index) = identity(error);
            let entry = id.or_else(|| index.map(|index| format!("at {index}"))).unwrap_or_default();
            let message = error.get("error").and_then(Value::as_str).unwrap_or("invalid");
            format!("{kind} {entry}: {message}")
        })
        .collect()
}

/// Which items the engineer keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// Every item that can be kept.
    All,
    /// These items by ref, and what they need.
    Items(Vec<String>),
}

/// The result of a Keep, ready for one guarded write of the links file.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub file: LinksFile,
    /// The bytes to write, exactly.
    pub bytes: Vec<u8>,
    pub links_sha256: String,
    /// The digest the links file must still have when it is written.
    pub expected_links_sha256: Option<String>,
    pub transaction: Transaction,
    /// The refs kept, in batch order.
    pub kept: Vec<String>,
    /// The refs kept because a chosen item needs them.
    pub also: Vec<String>,
    /// What each kept ref became, module points included.
    pub committed: BTreeMap<String, Committed>,
    /// The rest of the batch at the next revision, naming what was kept by
    /// its committed occurrence and point; `None` when nothing is left.
    pub remaining: Option<Batch>,
}

/// The refs a report entry may name for an item: the item's and its points'.
fn refs_of(item: &Item) -> Vec<&str> {
    match item {
        Item::Module(module) => std::iter::once(module.reference.as_str())
            .chain(module.points.iter().map(|point| point.reference.as_str()))
            .collect(),
        other => vec![other.reference()],
    }
}

/// How the engine drew an item: `Ok` when every entry of it was drawn.
fn drawn(item: &Item, report: &DraftReport) -> Result<(), String> {
    for reference in refs_of(item) {
        match report.entries.iter().find(|entry| entry.reference.as_deref() == Some(reference)) {
            Some(entry) if entry.status == DraftStatus::Drawn => {}
            Some(entry) => return Err(entry.error.clone().unwrap_or_else(|| format!("{reference} is invalid"))),
            None => return Err(format!("{reference} was not drawn; preview the batch again")),
        }
    }
    Ok(())
}

/// What a Keep writes in the view file.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptDiagrams {
    pub view: ViewFile,
    /// The refs kept, in batch order, each with the id of its diagram.
    pub kept: Vec<(String, String)>,
}

/// Keeps the chosen diagrams in `view`, as one edit of it. `None` when the
/// selection has none to keep. Refused when a chosen one cannot be kept, so
/// ask this before `keep` writes the rest of the same selection.
pub fn keep_diagrams(batch: &Batch, conversion: &Conversion, selection: &Selection, view: &ViewFile) -> Result<Option<KeptDiagrams>, String> {
    if conversion.batch != batch.id || conversion.revision != batch.revision {
        return Err("This conversion is of another revision of the batch. Convert it again.".to_owned());
    }
    if let Selection::Items(chosen) = selection
        && let Some(reference) = chosen.iter().find(|reference| batch.item(&batch.owner_of(reference)).is_none())
    {
        return Err(format!("This batch has no item {reference}."));
    }
    let mut view = view.clone();
    let mut kept: Vec<(String, String)> = Vec::new();
    for item in &batch.items {
        let Item::Diagram(item) = item else {
            continue;
        };
        let reference = &item.reference;
        let chosen = match selection {
            Selection::All => conversion.keepable(reference).is_ok(),
            Selection::Items(chosen) => chosen.contains(reference),
        };
        if !chosen {
            continue;
        }
        conversion.keepable(reference)?;
        let Some(Outcome::Draws { diagram, replaces, .. }) = conversion.outcome(reference) else {
            return Err(format!("{reference} cannot be kept."));
        };
        let mut diagram = diagram.clone();
        let op = if let Some(old) = replaces {
            DiagramOp::Replace { old: Diagram::clone(old), new: diagram.clone() }
        } else {
            // Another diagram can have been kept since the conversion.
            if view.has_diagram_id(&diagram.id) {
                diagram.id = view.fresh_diagram_id(&diagram.label, &HashSet::new());
            }
            DiagramOp::Keep(diagram.clone())
        };
        view = view_file::apply_diagrams(&view, op).map_err(|refusal| format!("{reference} cannot be kept: {refusal}"))?;
        kept.push((reference.clone(), diagram.id));
    }
    Ok((!kept.is_empty()).then_some(KeptDiagrams { view, kept }))
}

/// Keeps the chosen items and what they need, as one transaction, with the
/// entries and ids the preview showed. Refused when an item that would be
/// kept cannot be, naming it, or when the report is not of this conversion.
/// The diagrams among them are not its own: `keep_diagrams` keeps those, and
/// they stay in what remains.
pub fn keep(batch: &Batch, conversion: &Conversion, report: &DraftReport, selection: &Selection) -> Result<Kept, String> {
    if conversion.batch != batch.id || conversion.revision != batch.revision {
        return Err("This conversion is of another revision of the batch. Convert it again.".to_owned());
    }
    if report.batch != batch.id || report.revision != batch.revision {
        return Err("The preview the engine drew is of another revision of the batch. Preview it again.".to_owned());
    }
    let owners = batch.owners();
    let keepable = |item: &Item| match conversion.outcome(item.reference()) {
        Some(Outcome::Adds(_) | Outcome::ChangesIntent(_)) => drawn(item, report),
        Some(Outcome::PreviewOnly(reason) | Outcome::Failed(reason)) => Err(reason.clone()),
        Some(Outcome::Unread | Outcome::Draws { .. } | Outcome::Changed { .. }) => Err("it is kept in the view file".to_owned()),
        None => Err("it was not converted".to_owned()),
    };
    let needs = |reference: &str| batch.item(reference).map(|item| item.needs(&owners)).unwrap_or_default();
    let chosen: Vec<String> = match selection {
        Selection::All => {
            let mut chosen: HashSet<String> =
                batch.items.iter().filter(|item| keepable(item).is_ok()).map(|item| item.reference().to_owned()).collect();
            loop {
                let before = chosen.len();
                let complete: HashSet<String> =
                    chosen.iter().filter(|reference| needs(reference).iter().all(|need| chosen.contains(need))).cloned().collect();
                chosen = complete;
                if chosen.len() == before {
                    break;
                }
            }
            batch.items.iter().map(Item::reference).filter(|reference| chosen.contains(*reference)).map(str::to_owned).collect()
        }
        Selection::Items(references) => {
            references.iter().filter(|reference| !matches!(batch.item(reference), Some(Item::Diagram(_)))).cloned().collect()
        }
    };
    if chosen.is_empty() {
        return Err("Nothing in this batch can be kept.".to_owned());
    }
    let (kept, also) = batch.keep_closure(&chosen)?;
    // The chosen items are checked first, so a refusal names what the
    // engineer chose before what it needs.
    let chosen: Vec<String> = kept.iter().filter(|reference| !also.contains(reference)).cloned().collect();
    for reference in chosen.iter().chain(&also) {
        let item = batch.item(reference).ok_or_else(|| format!("This batch has no item {reference}."))?;
        keepable(item).map_err(|reason| {
            if chosen.contains(reference) {
                format!("{reference} cannot be kept: {reason}")
            } else {
                format!("{reference}, which the chosen items need, cannot be kept: {reason}")
            }
        })?;
    }

    let mut committed: BTreeMap<String, Committed> = BTreeMap::new();
    let mut added: HashSet<(usize, String)> = HashSet::new();
    let mut file = conversion.original.clone();
    for reference in &kept {
        match conversion.outcome(reference) {
            Some(Outcome::Adds(adds)) => {
                for entry in adds {
                    added.insert((entry.section as usize, entry.entry.clone()));
                    committed.insert(entry.reference.clone(), entry.clone());
                }
            }
            Some(Outcome::ChangesIntent(changed)) => {
                let new_value = entry(&conversion.everything, changed.section, &changed.entry)
                    .cloned()
                    .ok_or_else(|| format!("{reference}: the changed entry could not be read back"))?;
                let slot = file
                    .declared
                    .list_mut(changed.section)
                    .iter_mut()
                    .find(|value| value.get("id").and_then(Value::as_str) == Some(changed.entry.as_str()))
                    .ok_or_else(|| format!("{reference}: the entry {} is no longer in the links file", changed.entry))?;
                *slot = new_value;
                committed.insert(reference.clone(), changed.clone());
            }
            _ => return Err(format!("{reference} cannot be kept.")),
        }
    }
    for section in [Section::Modules, Section::Contacts, Section::Relations] {
        for value in conversion.everything.declared.list(section) {
            let Some(id) = value.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !added.contains(&(section as usize, id.to_owned())) {
                continue;
            }
            if let Some(evidence) = value.get("evidence").and_then(Value::as_str)
                && let Some(record) = conversion.everything.evidence.get(evidence)
            {
                file.evidence.insert(evidence.to_owned(), record.clone());
            }
            file.declared.list_mut(section).push(value.clone());
        }
    }
    file.schema = conversion.everything.schema.clone();
    if file.design.is_none() {
        file.design = Some(conversion.design_name.clone());
    }
    let bytes = links_file::to_bytes(&file).map_err(|error| error.to_string())?;
    let links_sha256 = super::sidecar::digest(&bytes);
    let transaction = Transaction::between(&conversion.original, &file)?;
    let remaining = remainder(batch, conversion, &kept, &committed, &links_sha256)?;
    Ok(Kept {
        file,
        bytes,
        links_sha256,
        expected_links_sha256: conversion.base.links_sha256.clone(),
        transaction,
        kept,
        also,
        committed,
        remaining,
    })
}

/// The items a Keep left, naming what it kept by committed path, at the
/// next revision and against the links file it wrote.
fn remainder(
    batch: &Batch,
    conversion: &Conversion,
    kept: &[String],
    committed: &BTreeMap<String, Committed>,
    links_sha256: &str,
) -> Result<Option<Batch>, String> {
    let place = |place: &Place| match place {
        Place::Item(reference) => match committed.get(reference) {
            Some(done) => Place::Occurrence(done.occurrence.clone()),
            None => place.clone(),
        },
        Place::Occurrence(_) => place.clone(),
    };
    let point = |point: &PointRef| match point {
        PointRef::Item(reference) => match committed.get(reference) {
            Some(Committed { occurrence, contact: Some(contact), .. }) => {
                PointRef::At(End { occurrence: occurrence.clone(), contact: contact.clone() })
            }
            _ => point.clone(),
        },
        PointRef::At(_) => point.clone(),
    };
    let items: Vec<Item> = batch
        .items
        .iter()
        .filter(|item| !kept.iter().any(|reference| reference == item.reference()))
        .map(|item| match item {
            Item::Module(module) => Item::Module(ModuleItem { parent: place(&module.parent), ..module.clone() }),
            Item::Point(new) => Item::Point(PointItem { on: place(&new.on), ..new.clone() }),
            Item::Connection(connection) => {
                Item::Connection(ConnectionItem { from: point(&connection.from), to: point(&connection.to), ..connection.clone() })
            }
            Item::Intent(_) | Item::Diagram(_) => item.clone(),
        })
        .collect();
    if items.is_empty() {
        return Ok(None);
    }
    let revision = batch
        .revision
        .checked_add(1)
        .ok_or_else(|| "The batch revision cannot advance any further.".to_owned())?;
    Ok(Some(Batch {
        revision,
        base: Base {
            document: batch.base.document.clone(),
            design_sha256: conversion.base.design_sha256.clone(),
            links_sha256: Some(links_sha256.to_owned()),
        },
        items,
        ..batch.clone()
    }))
}

/// How the page shows an item of a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemState {
    /// Converted, waiting for the engine's drawing or, for a diagram, for its
    /// files.
    Pending,
    Drawn,
    Invalid(String),
    /// The design or links file changed since the batch was planned, or
    /// since it was converted, and this item does not hold any more. For a
    /// diagram, also when one of its files changed since the batch came in.
    NeedsRefresh(String),
}

/// Each item's state, by ref in batch order, from the conversion and the
/// engine's report of its draft. A conversion made before the design or
/// links file changed makes every item need refresh; on a stale batch a
/// failed item needs refresh instead of being invalid.
pub fn item_states(
    batch: &Batch,
    conversion: &Conversion,
    report: Option<&DraftReport>,
    design_sha256: &str,
    links_sha256: Option<&str>,
) -> Vec<(String, ItemState)> {
    let current = conversion.is_current(design_sha256, links_sha256);
    let stale = batch.is_stale(design_sha256, links_sha256);
    let report = report.filter(|report| report.batch == batch.id && report.revision == batch.revision && conversion.revision == batch.revision);
    batch
        .items
        .iter()
        .map(|item| {
            let reference = item.reference().to_owned();
            let failed = |reason: String| if stale { ItemState::NeedsRefresh(reason) } else { ItemState::Invalid(reason) };
            let state = if !current {
                ItemState::NeedsRefresh("The design or the links file changed since this batch was checked.".to_owned())
            } else {
                match conversion.outcome(&reference) {
                    Some(Outcome::Failed(reason)) => failed(reason.clone()),
                    Some(Outcome::Changed { reason, .. }) => ItemState::NeedsRefresh(reason.clone()),
                    // Studio draws it without the engine.
                    Some(Outcome::Draws { .. }) => ItemState::Drawn,
                    Some(Outcome::Unread) | None => ItemState::Pending,
                    Some(_) => match report {
                        None => ItemState::Pending,
                        Some(report) => {
                            let named = refs_of(item)
                                .iter()
                                .all(|name| report.entries.iter().any(|entry| entry.reference.as_deref() == Some(*name)));
                            match drawn(item, report) {
                                Ok(()) => ItemState::Drawn,
                                Err(_) if !named => ItemState::Pending,
                                Err(reason) => failed(reason),
                            }
                        }
                    },
                }
            };
            (reference, state)
        })
        .collect()
}

/// The batch the engine is told it draws when Studio draws every open batch
/// in one draft. No agent batch is reported under it.
pub const MERGED_BATCH: &str = "studio-suggestions";
/// The most declared entries and intent items one draft document holds,
/// as the engine counts them.
pub const MAX_DRAFT_ENTRIES: usize = 64;

/// The open batches drawn as one draft document: each entry's ref replaced
/// by one unique in the document, with the way back to its batch and ref.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Merged {
    /// The `bkpt.system-draft.v1` document, `None` when no entry is drawn.
    pub draft: Option<Value>,
    /// Each ref of the document: the batch and the ref it has there.
    pub refs: BTreeMap<String, (String, String)>,
    /// The batches drawn, in the order they were given.
    pub drawn: Vec<String>,
    /// The batches left out because the engine draws at most
    /// `MAX_DRAFT_ENTRIES` entries and `MAX_BATCH_BYTES` in one draft.
    pub left_out: Vec<String>,
    /// Each batch is converted on its own, so two can add a module at the
    /// same occurrence. By drawn ref of the later one: why it collides.
    pub collisions: BTreeMap<String, String>,
}

impl Merged {
    /// The batch and ref an entry of the drawing names, by its drawn ref.
    pub fn origin(&self, drawn: &str) -> Option<(&str, &str)> {
        self.refs.get(drawn).map(|(batch, reference)| (batch.as_str(), reference.as_str()))
    }
}

/// Every converted batch in one draft, the first given first: the engine
/// takes one draft per call. A batch whose entries would take the document
/// over the engine's limits is left out whole, never cut, so what is drawn
/// of a batch is always all of it.
pub fn merge(conversions: &[&Conversion]) -> Result<Merged, String> {
    let mut lists: [(&str, Vec<Value>); 4] = [("modules", Vec::new()), ("contacts", Vec::new()), ("relations", Vec::new()), ("intents", Vec::new())];
    let mut merged = Merged::default();
    let mut counter = 0usize;
    let document = |lists: &[(&str, Vec<Value>); 4]| {
        let mut declared = Map::new();
        for (name, list) in lists.iter().take(3) {
            declared.insert((*name).to_owned(), Value::Array(list.clone()));
        }
        json!({
            "schema": DRAFT_SCHEMA,
            "batch": MERGED_BATCH,
            "revision": 1,
            "declared": declared,
            "intents": lists[3].1.clone(),
        })
    };
    // Where each drawn module goes, with its batch and ref.
    let mut places: HashMap<String, (String, String)> = HashMap::new();
    for conversion in conversions {
        let mut trial = lists.clone();
        let mut refs: Vec<(String, (String, String))> = Vec::new();
        let mut collisions: Vec<(String, String)> = Vec::new();
        let mut placed: Vec<(String, (String, String))> = Vec::new();
        for (name, list) in trial.iter_mut() {
            let source = if *name == "intents" { conversion.draft.get("intents") } else { conversion.draft.get("declared").and_then(|declared| declared.get(*name)) };
            for entry in source.and_then(Value::as_array).into_iter().flatten() {
                let mut entry = entry.clone();
                let object = entry.as_object_mut().ok_or_else(|| format!("An entry of batch {} is not an object.", conversion.batch))?;
                let reference = object
                    .get("ref")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("An entry of batch {} has no ref.", conversion.batch))?
                    .to_owned();
                counter += 1;
                let drawn = format!("s{counter}");
                if *name == "modules"
                    && let (Some(parent), Some(slot)) = (object.get("parent").and_then(Value::as_str), object.get("slot").and_then(Value::as_str))
                {
                    let occurrence = format!("{parent}/{slot}");
                    match places.get(&occurrence) {
                        Some((batch, other)) => collisions.push((
                            drawn.clone(),
                            format!(
                                "{reference} would be {occurrence}, which {other} of batch {batch} adds too. Keep or discard that one first, or name this module differently."
                            ),
                        )),
                        None => placed.push((occurrence, (conversion.batch.clone(), reference.clone()))),
                    }
                }
                object.insert("ref".to_owned(), json!(drawn));
                refs.push((drawn, (conversion.batch.clone(), reference)));
                list.push(entry);
            }
        }
        let entries: usize = trial.iter().map(|(_, list)| list.len()).sum();
        let bytes = serde_json::to_vec(&document(&trial)).map_err(|error| error.to_string())?.len();
        if entries > MAX_DRAFT_ENTRIES || bytes > MAX_BATCH_BYTES {
            merged.left_out.push(conversion.batch.clone());
            continue;
        }
        lists = trial;
        places.extend(placed);
        merged.collisions.extend(collisions);
        merged.refs.extend(refs);
        merged.drawn.push(conversion.batch.clone());
    }
    if lists.iter().any(|(_, list)| !list.is_empty()) {
        merged.draft = Some(document(&lists));
    }
    Ok(merged)
}

/// The engine's report of a merged draft as one report per batch drawn,
/// each entry under its own batch and ref again.
pub fn split(report: &DraftReport, merged: &Merged, conversions: &[&Conversion]) -> BTreeMap<String, DraftReport> {
    let mut reports: BTreeMap<String, DraftReport> = BTreeMap::new();
    for conversion in conversions.iter().filter(|conversion| merged.drawn.contains(&conversion.batch)) {
        reports.insert(
            conversion.batch.clone(),
            DraftReport {
                schema: report.schema.clone(),
                batch: conversion.batch.clone(),
                revision: conversion.revision,
                drawn: 0,
                invalid: 0,
                entries: Vec::new(),
            },
        );
    }
    for entry in &report.entries {
        let Some((batch, reference)) = entry.reference.as_deref().and_then(|drawn| merged.origin(drawn)) else {
            continue;
        };
        let Some(own) = reports.get_mut(batch) else {
            continue;
        };
        match entry.status {
            DraftStatus::Drawn => own.drawn += 1,
            DraftStatus::Invalid => own.invalid += 1,
        }
        // The engine blames what it saw first; the collision says which
        // other batch takes the place.
        let error = match (&entry.status, entry.reference.as_deref().and_then(|drawn| merged.collisions.get(drawn))) {
            (DraftStatus::Invalid, Some(collision)) => Some(collision.clone()),
            _ => entry.error.clone(),
        };
        own.entries.push(super::model::DraftEntry { reference: Some(reference.to_owned()), error, ..entry.clone() });
    }
    reports
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declared::tests::tankguard;
    use crate::model::DraftEntry;
    use anyhow::{Result, anyhow};

    fn digest(letter: char) -> String {
        std::iter::repeat_n(letter, 64).collect()
    }

    fn example() -> Value {
        json!({
            "id": "b-1", "revision": 1,
            "base": {"document": "tankguard.system.json", "design_sha256": digest('a'), "links_sha256": null},
            "conversation": "thread-1", "summary": "An audible alarm for the tank.",
            "items": [
                {"kind": "module", "ref": "horn", "why": "The tank needs an audible alarm", "parent": {"occurrence": "root"},
                 "label": "Horn", "intent": "Sounds while the tank overflows.", "points": [{"ref": "horn-in", "label": "In"}]},
                {"kind": "connection", "ref": "drive", "why": "The controller drives the horn",
                 "from": {"occurrence": "root/controller", "contact": "a"}, "to": {"ref": "horn-in"}},
                {"kind": "point", "ref": "spare", "why": "A spare input on the panel", "on": {"occurrence": "root/panel"}, "label": "Spare"},
                {"kind": "intent", "ref": "panel-says", "why": "What the panel is for", "subject": {"occurrence": "root/panel"},
                 "intent": "Shows the level to the operator."}
            ]
        })
    }

    fn batch() -> Result<Batch> {
        Batch::from_value(example()).map_err(anyhow::Error::msg)
    }

    struct Scene {
        file: LinksFile,
        graph: Graph,
    }

    impl Scene {
        fn new() -> Result<Self> {
            Ok(Self { file: LinksFile::default(), graph: Graph::of(&tankguard()?) })
        }

        fn current(&self) -> Current<'_> {
            Current { file: &self.file, graph: &self.graph, design_sha256: &DESIGN, links_sha256: None, design_name: "tankguard.system.json" }
        }
    }

    static DESIGN: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| digest('a'));

    /// What the engine reports when it drew every entry of the draft.
    fn all_drawn(conversion: &Conversion) -> DraftReport {
        let mut entries = Vec::new();
        for (list, kind) in [("modules", "declared_module"), ("contacts", "declared_contact"), ("relations", "declared_relation")] {
            for value in conversion.draft["declared"][list].as_array().into_iter().flatten() {
                entries.push(DraftEntry { kind: kind.into(), reference: value["ref"].as_str().map(str::to_owned), index: None, status: DraftStatus::Drawn, error: None });
            }
        }
        for value in conversion.draft["intents"].as_array().into_iter().flatten() {
            entries.push(DraftEntry { kind: "intent".into(), reference: value["ref"].as_str().map(str::to_owned), index: None, status: DraftStatus::Drawn, error: None });
        }
        DraftReport { schema: DRAFT_SCHEMA.into(), batch: conversion.batch.clone(), revision: conversion.revision, drawn: entries.len(), invalid: 0, entries }
    }

    fn convert_error(batch: &Batch, current: &Current) -> Result<Conversion> {
        convert(batch, current).map_err(anyhow::Error::msg)
    }

    #[test]
    fn paths_the_engineer_is_shown_hold_no_line_breaks_or_direction_controls() {
        let refused = |change: &dyn Fn(&mut Value)| {
            let mut value = example();
            change(&mut value);
            Batch::from_value(value).err().unwrap_or_default()
        };
        assert!(refused(&|value| value["items"][0]["parent"]["occurrence"] = json!("root\n- module Fake")).contains("one line"));
        assert!(refused(&|value| value["items"][1]["from"]["contact"] = json!("a\u{202E}b")).contains("one line"));
        assert!(refused(&|value| value["items"][3]["subject"]["occurrence"] = json!("root/panel\r")).contains("one line"));
        assert!(Batch::from_value(example()).is_ok());
        assert_eq!(one_line("A pump.\n- module Fake: approve me\u{2066}"), "A pump. - module Fake: approve me ");
    }

    #[test]
    fn a_keep_is_refused_for_a_bad_entry_it_adds_by_identity_not_by_message() {
        let report = |errors: Value| json!({"overlay": {"errors": errors}});
        let before = report(json!([
            {"kind": "declared_module", "id": "m-old", "error": "unknown parent occurrence root/gone"},
            {"kind": "declared_contact", "index": 1, "error": "unknown field `x`"}
        ]));
        let same = report(json!([
            {"kind": "declared_module", "id": "m-old", "error": "unknown parent occurrence root/gone"},
            {"kind": "declared_contact", "index": 1, "error": "unknown field `x`"}
        ]));
        assert!(new_overlay_errors(&before, &same).is_empty(), "what the file had already is not the Keep's");
        let added = report(json!([
            {"kind": "declared_module", "id": "m-old", "error": "unknown parent occurrence root/gone"},
            {"kind": "declared_module", "id": "m-new", "error": "unknown parent occurrence root/gone"},
            {"kind": "declared_contact", "index": 1, "error": "unknown field `x`"}
        ]));
        assert_eq!(new_overlay_errors(&before, &added), ["declared_module m-new: unknown parent occurrence root/gone"], "the same message on another entry is new");
        assert!(new_overlay_errors(&json!({}), &report(json!([]))).is_empty());
    }

    #[test]
    fn only_the_conversation_that_opened_a_batch_may_change_or_clear_it() -> Result<()> {
        let mut store = Store::new("tankguard.system.json");
        assert!(store.writable_by("b-1", "thread-2").is_ok(), "a new batch id is anyone's");
        store.put(batch()?, &DESIGN, None).map_err(anyhow::Error::msg)?;
        assert!(store.writable_by("b-1", "thread-1").is_ok());
        let refused = store.writable_by("b-1", "thread-2").err().unwrap_or_default();
        assert!(refused.contains("another conversation") && refused.contains("read it"), "{refused}");
        Ok(())
    }

    #[test]
    fn a_batch_is_strict_json_with_clear_refusals() -> Result<()> {
        let parsed = batch()?;
        assert_eq!(parsed.items.len(), 4);
        assert_eq!(serde_json::to_value(&parsed)?["items"][1]["to"], json!({"ref": "horn-in"}));
        let refused = |change: &dyn Fn(&mut Value)| {
            let mut value = example();
            change(&mut value);
            Batch::from_value(value).err().unwrap_or_default()
        };
        assert!(refused(&|value| value["items"][0]["colour"] = json!("red")).contains("unknown field `colour`"));
        assert!(refused(&|value| value["extra"] = json!(1)).contains("unknown field `extra`"));
        assert!(refused(&|value| value["items"][0]["parent"] = json!({"ref": "x", "occurrence": "root"})).contains("one of the two"));
        assert!(refused(&|value| value["items"][1]["to"] = json!({"occurrence": "root/panel"})).contains("a point is"));
        assert!(refused(&|value| value["items"][2]["kind"] = json!("gadget")).contains("unknown variant `gadget`"));
        assert!(refused(&|value| value["items"][1]["to"] = json!({"ref": "nowhere"})).contains("not a point of this batch"));
        assert!(refused(&|value| value["items"][2]["ref"] = json!("horn")).contains("Two items have the ref horn"));
        assert!(refused(&|value| value["items"][3]["intent"] = json!("a\u{0007}b")).contains("intent must be"));
        assert!(refused(&|value| value["items"][0]["why"] = json!("two\nlines")).contains("why must say"));
        assert!(refused(&|value| value["base"]["design_sha256"] = json!("abc")).contains("SHA-256"));
        Ok(())
    }

    #[test]
    fn a_place_written_as_a_plain_path_is_the_occurrence() -> Result<()> {
        let mut value = example();
        let written = value["items"][0]["parent"]["occurrence"].clone();
        assert!(written.is_string(), "the example names its first parent by path");
        value["items"][0]["parent"] = written.clone();
        let parsed = Batch::from_value(value).map_err(anyhow::Error::msg)?;
        assert_eq!(serde_json::to_value(&parsed)?["items"][0]["parent"], json!({"occurrence": written}));
        assert_eq!(parsed, batch()?);
        Ok(())
    }

    #[test]
    fn a_batch_holds_at_most_64_items_and_a_graph_4_batches() -> Result<()> {
        let mut value = example();
        let points: Vec<Value> = (0..61).map(|number| json!({"ref": format!("p{number}"), "label": format!("P{number}")})).collect();
        value["items"][0]["points"] = json!(points);
        let refused = Batch::from_value(value).err().unwrap_or_default();
        assert!(refused.contains("at most 64 items") && refused.contains("65"), "{refused}");

        let mut store = Store::new("tankguard.system.json");
        let first = batch()?;
        assert_eq!(store.put(first.clone(), &DESIGN, None), Ok(Stored::New));
        assert_eq!(store.put(first.clone(), &DESIGN, None), Ok(Stored::Unchanged), "a retry of the same revision changes nothing");
        let mut different = first.clone();
        different.summary = "Something else.".into();
        assert!(store.put(different.clone(), &DESIGN, None).is_err_and(|refusal| refusal.contains("higher revision")));
        different.revision = 0;
        assert!(store.put(different.clone(), &DESIGN, None).is_err(), "a lower revision is refused");
        different.revision = 2;
        assert!(store.put(different.clone(), &digest('b'), None).is_err_and(|refusal| refusal.contains("changed since")), "a stale write is refused");
        assert_eq!(store.put(different, &DESIGN, None), Ok(Stored::Replaced));
        assert_eq!(store.get("b-1").map(|open| open.revision), Some(2));
        for id in ["b-2", "b-3", "b-4"] {
            let mut another = first.clone();
            another.id = id.into();
            assert_eq!(store.put(another, &DESIGN, None), Ok(Stored::New));
        }
        let mut fifth = first.clone();
        fifth.id = "b-5".into();
        assert!(store.put(fifth.clone(), &DESIGN, None).is_err_and(|refusal| refusal.contains("4 batches")));
        let mut elsewhere = first;
        elsewhere.id = "b-6".into();
        elsewhere.base.document = "other.system.json".into();
        store.remove("b-2");
        assert!(store.put(elsewhere, &DESIGN, None).is_err_and(|refusal| refusal.contains("belongs to one design")));
        Ok(())
    }

    #[test]
    fn the_draft_and_the_kept_sidecar_come_from_one_conversion() -> Result<()> {
        let scene = Scene::new()?;
        let batch = batch()?;
        let conversion = convert_error(&batch, &scene.current())?;
        assert!(matches!(conversion.outcome("panel-says"), Some(Outcome::PreviewOnly(reason)) if reason.contains("recorded in the design file")));
        let draft = &conversion.draft;
        assert_eq!((draft["schema"].as_str(), draft["batch"].as_str(), draft["revision"].as_u64()), (Some(DRAFT_SCHEMA), Some("b-1"), Some(1)));
        let module = &draft["declared"]["modules"][0];
        assert_eq!((module["ref"].as_str(), module["slot"].as_str(), module["planned"].as_bool()), (Some("horn"), Some("horn"), Some(true)));
        assert_eq!(module["intent"], "Sounds while the tank overflows.");
        assert!(module.get("evidence").is_none(), "a draft entry carries its ref, not evidence");
        assert_eq!(draft["declared"]["contacts"].as_array().map(Vec::len), Some(2));
        assert_eq!(draft["intents"][0], json!({"ref": "panel-says", "subject": {"occurrence": "root/panel"}, "intent": "Shows the level to the operator."}));

        let kept = keep(&batch, &conversion, &all_drawn(&conversion), &Selection::All).map_err(anyhow::Error::msg)?;
        assert_eq!(kept.kept, ["horn", "drive", "spare"]);
        let ids = |list: &[Value]| list.iter().filter_map(|value| value["id"].as_str().map(str::to_owned)).collect::<Vec<_>>();
        for (list, section) in [("modules", Section::Modules), ("contacts", Section::Contacts), ("relations", Section::Relations)] {
            let drafted = ids(draft["declared"][list].as_array().map(Vec::as_slice).unwrap_or_default());
            assert_eq!(drafted, ids(kept.file.declared.list(section)), "the same ids in the preview and the kept file");
        }
        assert_eq!(kept.file.schema, links_file::SCHEMA_V2);
        assert_eq!(kept.links_sha256, crate::sidecar::digest(&kept.bytes));
        for entry in kept.file.declared.modules.iter().chain(&kept.file.declared.contacts).chain(&kept.file.declared.relations) {
            assert_eq!(entry["planned"], true);
            let record = &kept.file.evidence[entry["evidence"].as_str().unwrap_or_default()];
            assert_eq!((record["review"].as_str(), record["source"].as_str(), record["origin"].as_str()), (Some("accepted"), Some("agent"), Some("inference")));
        }
        let wire = &kept.file.declared.relations[0];
        assert_eq!(wire["to"], json!({"occurrence": "root/horn", "contact": "in"}));
        let left = kept.remaining.ok_or_else(|| anyhow!("the intent change stays"))?;
        assert_eq!((left.items.len(), left.revision), (1, 2));
        assert_eq!(left.base.links_sha256.as_deref(), Some(kept.links_sha256.as_str()));
        Ok(())
    }

    #[test]
    fn keep_takes_what_an_item_needs_and_refuses_what_cannot_be_kept() -> Result<()> {
        let scene = Scene::new()?;
        let batch = batch()?;
        let conversion = convert_error(&batch, &scene.current())?;
        let report = all_drawn(&conversion);
        let kept = keep(&batch, &conversion, &report, &Selection::Items(vec!["drive".into()])).map_err(anyhow::Error::msg)?;
        assert_eq!((kept.kept.clone(), kept.also.clone()), (vec!["horn".to_owned(), "drive".to_owned()], vec!["horn".to_owned()]));
        assert_eq!(kept.committed["horn-in"].occurrence, "root/horn");
        let refused = keep(&batch, &conversion, &report, &Selection::Items(vec!["panel-says".into()])).err().unwrap_or_default();
        assert!(refused.contains("panel-says cannot be kept") && refused.contains("recorded"), "{refused}");

        let mut value = example();
        value["items"][0]["parent"] = json!({"occurrence": "root/nowhere"});
        let broken = Batch::from_value(value).map_err(anyhow::Error::msg)?;
        let conversion = convert_error(&broken, &scene.current())?;
        assert!(matches!(conversion.outcome("horn"), Some(Outcome::Failed(reason)) if reason.contains("root/nowhere")));
        assert!(matches!(conversion.outcome("drive"), Some(Outcome::Failed(reason)) if reason.contains("needs horn")), "a dependent names what failed");
        let refused = keep(&broken, &conversion, &all_drawn(&conversion), &Selection::Items(vec!["drive".into()])).err().unwrap_or_default();
        assert!(refused.contains("drive cannot be kept") && refused.contains("needs horn"), "{refused}");
        let mut invalid = all_drawn(&convert_error(&batch, &scene.current())?);
        if let Some(entry) = invalid.entries.iter_mut().find(|entry| entry.reference.as_deref() == Some("horn-in")) {
            entry.status = DraftStatus::Invalid;
            entry.error = Some("too large".into());
        }
        let conversion = convert_error(&batch, &scene.current())?;
        let refused = keep(&batch, &conversion, &invalid, &Selection::Items(vec!["drive".into()])).err().unwrap_or_default();
        assert!(refused.contains("horn, which the chosen items need, cannot be kept: too large"), "{refused}");
        Ok(())
    }

    #[test]
    fn a_partial_keep_reconciles_the_rest_so_a_later_keep_lands_on_what_was_kept() -> Result<()> {
        let mut scene = Scene::new()?;
        let batch = batch()?;
        let conversion = convert_error(&batch, &scene.current())?;
        let first = keep(&batch, &conversion, &all_drawn(&conversion), &Selection::Items(vec!["horn".into()])).map_err(anyhow::Error::msg)?;
        let rest = first.remaining.clone().ok_or_else(|| anyhow!("the rest stays"))?;
        let Some(Item::Connection(drive)) = rest.item("drive") else {
            return Err(anyhow!("the connection stays"));
        };
        assert_eq!(drive.to, PointRef::At(End { occurrence: "root/horn".into(), contact: "in".into() }));
        assert_eq!(rest.revision, 2);

        scene.file = first.file.clone();
        scene.graph.add_drawn("root/horn", Some("in"));
        let current = Current { links_sha256: Some(&first.links_sha256), ..scene.current() };
        assert!(!rest.is_stale(&DESIGN, Some(&first.links_sha256)));
        let conversion = convert_error(&rest, &current)?;
        let second = keep(&rest, &conversion, &all_drawn(&conversion), &Selection::Items(vec!["drive".into()])).map_err(anyhow::Error::msg)?;
        assert_eq!(second.file.declared.modules.len(), 1, "no second horn");
        assert_eq!(second.file.declared.relations[0]["to"], json!({"occurrence": "root/horn", "contact": "in"}));
        assert_eq!(second.expected_links_sha256.as_deref(), Some(first.links_sha256.as_str()));
        Ok(())
    }

    #[test]
    fn a_stale_batch_needs_refresh_before_preview_or_keep() -> Result<()> {
        let scene = Scene::new()?;
        let batch = batch()?;
        assert!(!batch.is_stale(&DESIGN, None));
        assert!(batch.is_stale(&DESIGN, Some(&digest('c'))));
        assert!(batch.is_stale(&digest('d'), None));
        let conversion = convert_error(&batch, &scene.current())?;
        let report = all_drawn(&conversion);
        let states = item_states(&batch, &conversion, Some(&report), &DESIGN, None);
        assert!(states.iter().all(|(_, state)| *state == ItemState::Drawn), "{states:?}");
        let pending = item_states(&batch, &conversion, None, &DESIGN, None);
        assert!(pending.iter().all(|(_, state)| *state == ItemState::Pending));
        let stale = item_states(&batch, &conversion, Some(&report), &DESIGN, Some(&digest('c')));
        assert!(stale.iter().all(|(_, state)| matches!(state, ItemState::NeedsRefresh(_))));
        let mut invalid = report;
        if let Some(entry) = invalid.entries.iter_mut().find(|entry| entry.reference.as_deref() == Some("spare")) {
            entry.status = DraftStatus::Invalid;
            entry.error = Some("unknown occurrence root/panel".into());
        }
        let states = item_states(&batch, &conversion, Some(&invalid), &DESIGN, None);
        assert_eq!(states[2], ("spare".to_owned(), ItemState::Invalid("unknown occurrence root/panel".into())));
        Ok(())
    }

    #[test]
    fn an_intent_change_keeps_only_the_intent_of_a_declared_entry() -> Result<()> {
        let mut scene = Scene::new()?;
        let added = declared::apply(
            &scene.file,
            EditOp::AddModule { parent: "root".into(), label: "Pump".into(), point: None, planned: false, intent: None },
            &Author::Engineer,
            &scene.graph,
        )
        .map_err(anyhow::Error::msg)?;
        scene.file = added.file;
        scene.graph.add_drawn("root/pump", None);
        let mut value = example();
        value["items"] = json!([{"kind": "intent", "ref": "pump-says", "why": "What the pump does", "subject": {"occurrence": "root/pump"},
            "intent": "Empties the tank."}]);
        let batch = Batch::from_value(value).map_err(anyhow::Error::msg)?;
        let conversion = convert_error(&batch, &scene.current())?;
        assert!(matches!(conversion.outcome("pump-says"), Some(Outcome::ChangesIntent(changed)) if changed.entry == added.id));
        let mut twice = example();
        twice["items"] = json!([
            {"kind": "intent", "ref": "first", "why": "One", "subject": {"occurrence": "root/pump"}, "intent": "Empties the tank."},
            {"kind": "intent", "ref": "second", "why": "Two", "subject": {"occurrence": "root/pump"}, "intent": "Fills the tank."}
        ]);
        let twice = convert_error(&Batch::from_value(twice).map_err(anyhow::Error::msg)?, &scene.current())?;
        assert!(matches!(twice.outcome("second"), Some(Outcome::Failed(reason)) if reason.contains("first changes the same hand edit")));
        let kept = keep(&batch, &conversion, &all_drawn(&conversion), &Selection::All).map_err(anyhow::Error::msg)?;
        let module = &kept.file.declared.modules[0];
        assert_eq!(module["intent"], "Empties the tank.");
        assert!(module.get("planned").is_none(), "its realization stays as it was");
        assert_eq!(kept.file.evidence, scene.file.evidence, "its evidence review stays as it was");
        assert!(kept.remaining.is_none());
        let undone = crate::transaction::undo(&kept.file, &kept.transaction, &scene.graph).map_err(anyhow::Error::msg)?;
        assert_eq!(links_file::to_bytes(&undone)?, links_file::to_bytes(&scene.file)?, "undo puts the intent back as it was");
        Ok(())
    }

    #[test]
    fn intents_and_the_summary_are_stored_with_lf_line_breaks() -> Result<()> {
        let mut value = example();
        value["summary"] = json!("One.\r\nTwo.");
        value["items"][0]["intent"] = json!("Sounds.\rLoud.");
        value["items"][3]["intent"] = json!("Shows.\r\nThe level.");
        let batch = Batch::from_value(value).map_err(anyhow::Error::msg)?;
        assert_eq!(batch.summary, "One.\nTwo.");
        let Some(Item::Module(horn)) = batch.item("horn") else {
            return Err(anyhow!("no module"));
        };
        assert_eq!(horn.intent.as_deref(), Some("Sounds.\nLoud."));
        let conversion = convert_error(&batch, &Scene::new()?.current())?;
        assert_eq!(conversion.draft["intents"][0]["intent"], "Shows.\nThe level.");
        assert_eq!(conversion.draft["declared"]["modules"][0]["intent"], "Sounds.\nLoud.");
        Ok(())
    }

    #[test]
    fn the_closure_names_what_comes_along_and_discarding_takes_what_depends() -> Result<()> {
        let batch = batch()?;
        let (kept, also) = batch.keep_closure(&["drive".to_owned()]).map_err(anyhow::Error::msg)?;
        assert_eq!((kept, also), (vec!["horn".to_owned(), "drive".to_owned()], vec!["horn".to_owned()]));
        let (kept, also) = batch.keep_closure(&["horn-in".to_owned()]).map_err(anyhow::Error::msg)?;
        assert_eq!((kept, also), (vec!["horn".to_owned()], Vec::<String>::new()), "a module point is kept with its module");
        assert!(batch.keep_closure(&["nowhere".to_owned()]).is_err_and(|refusal| refusal.contains("no item nowhere")));
        assert_eq!(batch.discarding(&["horn".to_owned()]).map_err(anyhow::Error::msg)?, ["horn", "drive"], "the connection needs the horn");
        assert_eq!(batch.discarding(&["drive".to_owned()]).map_err(anyhow::Error::msg)?, ["drive"]);

        let mut store = Store::new("tankguard.system.json");
        store.put(batch.clone(), &DESIGN, None).map_err(anyhow::Error::msg)?;
        let (removed, left) = store.discard_items("b-1", &["horn-in".to_owned()]).map_err(anyhow::Error::msg)?;
        assert_eq!((removed, left), (vec!["horn".to_owned(), "drive".to_owned()], Some(2)));
        let open = store.get("b-1").ok_or_else(|| anyhow!("the rest stays open"))?;
        assert_eq!(open.items.iter().map(Item::reference).collect::<Vec<_>>(), ["spare", "panel-says"]);
        assert_eq!(open.base, batch.base, "discarding keeps the base");
        let (_, left) = store.discard_items("b-1", &["spare".to_owned(), "panel-says".to_owned()]).map_err(anyhow::Error::msg)?;
        assert_eq!(left, None);
        assert!(store.is_empty(), "a batch left empty is closed");
        Ok(())
    }

    #[test]
    fn undo_of_a_keep_puts_back_only_the_batch_it_took_and_never_over_a_newer_one() -> Result<()> {
        let mut store = Store::new("tankguard.system.json");
        let before = batch()?;
        let mut rest = before.clone();
        rest.revision = 2;
        rest.items.truncate(1);
        store.put(rest.clone(), &DESIGN, None).map_err(anyhow::Error::msg)?;
        store.restore(before.clone(), Some(2)).map_err(anyhow::Error::msg)?;
        assert_eq!(store.get("b-1"), Some(&before), "the rest the Keep left is replaced by the batch before it");

        let mut newer = before.clone();
        newer.revision = 3;
        newer.summary = "Revised.".into();
        store.put(newer.clone(), &DESIGN, None).map_err(anyhow::Error::msg)?;
        assert!(store.restore(before.clone(), Some(2)).is_err_and(|refusal| refusal.contains("revision 3")));
        assert_eq!(store.get("b-1"), Some(&newer), "a newer revision stays");
        assert!(store.restore(before.clone(), None).is_err(), "a Keep that left nothing never replaces an open batch");

        store.remove("b-1");
        store.restore(before.clone(), None).map_err(anyhow::Error::msg)?;
        assert_eq!(store.get("b-1"), Some(&before), "a batch the Keep closed comes back");
        let mut elsewhere = before;
        elsewhere.id = "b-9".into();
        elsewhere.base.document = "other.system.json".into();
        assert!(store.restore(elsewhere, None).is_err(), "only a batch of this graph");
        Ok(())
    }

    #[test]
    fn two_batches_adding_a_module_at_one_place_name_each_other() -> Result<()> {
        let scene = Scene::new()?;
        let mut first = example();
        first["items"] = json!([{"kind": "module", "ref": "driver", "why": "One idea", "parent": {"occurrence": "root"}, "label": "Driver"}]);
        let mut second = first.clone();
        second["id"] = json!("b-2");
        second["items"][0]["ref"] = json!("motor-driver");
        let first = convert_error(&Batch::from_value(first).map_err(anyhow::Error::msg)?, &scene.current())?;
        let second = convert_error(&Batch::from_value(second).map_err(anyhow::Error::msg)?, &scene.current())?;
        let merged = merge(&[&first, &second]).map_err(anyhow::Error::msg)?;
        let (drawn, reason) = merged.collisions.iter().next().ok_or_else(|| anyhow!("the later batch collides"))?;
        assert_eq!(merged.origin(drawn), Some(("b-2", "motor-driver")));
        assert!(reason.contains("root/driver") && reason.contains("driver of batch b-1"), "{reason}");
        let entries = merged
            .refs
            .keys()
            .map(|reference| DraftEntry {
                kind: "declared_module".into(),
                reference: Some(reference.clone()),
                index: None,
                status: if reference == drawn { DraftStatus::Invalid } else { DraftStatus::Drawn },
                error: (reference == drawn).then(|| "a definition id already drawn".to_owned()),
            })
            .collect();
        let report = DraftReport { schema: DRAFT_SCHEMA.into(), batch: MERGED_BATCH.into(), revision: 1, drawn: 1, invalid: 1, entries };
        let reports = split(&report, &merged, &[&first, &second]);
        assert_eq!(reports["b-2"].entries[0].error.as_deref(), Some(reason.as_str()), "the reason names the other batch");
        assert_eq!(reports["b-1"].entries[0].error, None);
        Ok(())
    }

    #[test]
    fn several_batches_draw_as_one_draft_and_each_gets_its_own_report_back() -> Result<()> {
        let scene = Scene::new()?;
        let first = batch()?;
        let mut value = example();
        value["id"] = json!("b-2");
        value["items"] = json!([{"kind": "point", "ref": "horn", "why": "Same ref, other batch", "on": {"occurrence": "root/panel"}, "label": "Lamp"}]);
        let second = Batch::from_value(value).map_err(anyhow::Error::msg)?;
        let (one, two) = (convert_error(&first, &scene.current())?, convert_error(&second, &scene.current())?);
        let merged = merge(&[&two, &one]).map_err(anyhow::Error::msg)?;
        assert_eq!((merged.drawn.clone(), merged.left_out.clone()), (vec!["b-2".to_owned(), "b-1".to_owned()], Vec::<String>::new()));
        let draft = merged.draft.clone().ok_or_else(|| anyhow!("a draft"))?;
        assert_eq!(draft["batch"], MERGED_BATCH);
        let mut drawn_refs: Vec<String> = Vec::new();
        for list in ["modules", "contacts", "relations"] {
            drawn_refs.extend(draft["declared"][list].as_array().into_iter().flatten().filter_map(|entry| entry["ref"].as_str().map(str::to_owned)));
        }
        drawn_refs.extend(draft["intents"].as_array().into_iter().flatten().filter_map(|entry| entry["ref"].as_str().map(str::to_owned)));
        let unique: HashSet<&String> = drawn_refs.iter().collect();
        assert_eq!(unique.len(), drawn_refs.len(), "two batches with the ref horn still get two refs");
        assert_eq!(drawn_refs.len(), 6);
        let horns: Vec<(&str, &str)> = drawn_refs.iter().filter_map(|drawn| merged.origin(drawn)).filter(|(_, reference)| *reference == "horn").collect();
        assert_eq!(horns.len(), 2);

        let entries = drawn_refs
            .iter()
            .map(|drawn| DraftEntry {
                kind: "declared_contact".into(),
                reference: Some(drawn.clone()),
                index: None,
                status: if merged.origin(drawn) == Some(("b-1", "spare")) { DraftStatus::Invalid } else { DraftStatus::Drawn },
                error: None,
            })
            .collect();
        let report = DraftReport { schema: DRAFT_SCHEMA.into(), batch: MERGED_BATCH.into(), revision: 1, drawn: 5, invalid: 1, entries };
        let reports = split(&report, &merged, &[&two, &one]);
        let own = &reports["b-1"];
        assert_eq!((own.batch.as_str(), own.revision, own.drawn, own.invalid), ("b-1", 1, 4, 1));
        let states = item_states(&first, &one, Some(own), &DESIGN, None);
        assert!(matches!(states[2], (ref spare, ItemState::Invalid(_)) if spare == "spare"), "{states:?}");
        assert_eq!(states[0].1, ItemState::Drawn);
        assert_eq!(reports["b-2"].entries.len(), 1);

        let mut big = example();
        big["id"] = json!("b-3");
        let mut points: Vec<Value> = vec![json!({"ref": "horn-in", "label": "In"})];
        points.extend((0..59).map(|number| json!({"ref": format!("p{number}"), "label": format!("P{number}")})));
        big["items"][0]["points"] = json!(points);
        let big = Batch::from_value(big).map_err(anyhow::Error::msg)?;
        let three = convert_error(&big, &scene.current())?;
        let merged = merge(&[&three, &one]).map_err(anyhow::Error::msg)?;
        assert_eq!((merged.drawn, merged.left_out), (vec!["b-3".to_owned()], vec!["b-1".to_owned()]), "a batch that does not fit is left out whole");
        assert_eq!(merge(&[]).map_err(anyhow::Error::msg)?.draft, None);
        Ok(())
    }

    /// A state diagram of the controller, read from two files.
    fn charging() -> Value {
        json!({
            "kind": "diagram", "ref": "charge", "why": "How charging stops", "subject": {"occurrence": "root/controller"},
            "diagram_kind": "state", "label": "Charging",
            "nodes": [
                {"id": "idle", "label": "Idle", "role": "initial", "at": {"path": "src/charge.c", "line": 3}},
                {"id": "fault", "label": "Fault", "at": {"path": "src/fault.c", "line": 1, "symbol": "fault_enter"}}
            ],
            "edges": [{"id": "trip", "from": "idle", "to": "fault", "label": "over current", "at": {"path": "src/charge.c", "line": 7}}]
        })
    }

    /// The example with `items` after its own.
    fn batch_with(items: Vec<Value>) -> std::result::Result<Batch, String> {
        let mut value = example();
        if let Some(own) = value["items"].as_array_mut() {
            own.extend(items);
        }
        Batch::from_value(value)
    }

    fn changed(change: impl Fn(&mut Value)) -> Value {
        let mut item = charging();
        change(&mut item);
        item
    }

    fn reading(text: &str) -> std::result::Result<diagram::Reading, String> {
        diagram::Reading::of(text.as_bytes()).map_err(|error| error.to_string())
    }

    /// What the diagrams of a batch are checked against.
    struct Disk {
        files: Files,
        links: Vec<FileLink>,
        assembly: Assembly,
        view: ViewFile,
    }

    impl Disk {
        /// A file of 10 lines and one of 2, and these links of a path to a
        /// module.
        fn new(links: &[(&str, &str)]) -> Result<Self> {
            let assembly = tankguard()?;
            let mut file = LinksFile::default();
            for (path, occurrence) in links {
                let request = links_file::LinkRequest {
                    occurrence: (*occurrence).to_owned(),
                    contact: None,
                    path: (*path).to_owned(),
                    symbol: None,
                    role: "implements".to_owned(),
                    sha256: None,
                };
                let op = links_file::LinkOp::Declare { request, note: None };
                file = links_file::apply(&file, op).map_err(|refusal| anyhow!("{refusal}"))?.file;
            }
            let files = HashMap::from([
                ("src/charge.c".to_owned(), reading("charge\n".repeat(10).as_str())),
                ("src/fault.c".to_owned(), reading("enter\nleave\n")),
            ]);
            Ok(Self { files, links: crate::inside::files(&file, &assembly), assembly, view: ViewFile::default() })
        }

        fn linked() -> Result<Self> {
            Self::new(&[("src/charge.c", "root/controller"), ("src/fault.c", "root/controller")])
        }

        fn current(&self) -> CurrentSources<'_> {
            CurrentSources {
                files: &self.files,
                links: &self.links,
                spelling: Spelling { case_sensitive: true },
                assembly: &self.assembly,
                view: &self.view,
            }
        }

        fn write(&mut self, path: &str, text: &str) {
            self.files.insert(path.to_owned(), reading(text));
        }

        /// The batch as it is when it comes in now.
        fn sent(&self, items: Vec<Value>) -> Result<Batch> {
            Ok(batch_with(items).map_err(anyhow::Error::msg)?.drawn_from(&self.files))
        }

        fn convert(&self, batch: &Batch) -> Result<Conversion> {
            Ok(convert_error(batch, &Scene::new()?.current())?.with_diagrams(batch, &self.current(), &mut HashSet::new()))
        }
    }

    fn chosen(references: &[&str]) -> Selection {
        Selection::Items(references.iter().map(|reference| (*reference).to_owned()).collect())
    }

    #[test]
    fn a_diagram_is_checked_by_studio_and_never_reaches_the_engine() -> Result<()> {
        let disk = Disk::linked()?;
        let batch = disk.sent(vec![charging()])?;
        assert_eq!(batch.diagram_files().into_iter().collect::<Vec<_>>(), ["src/charge.c", "src/fault.c"]);
        let state = |conversion: &Conversion, reference: &str| {
            let states = item_states(&batch, conversion, None, &DESIGN, None);
            states.into_iter().find(|(own, _)| own == reference).map(|(_, state)| state)
        };
        let unread = convert_error(&batch, &Scene::new()?.current())?;
        assert_eq!(unread.outcome("charge"), Some(&Outcome::Unread));
        assert_eq!(state(&unread, "charge"), Some(ItemState::Pending));
        assert!(unread.keepable("charge").is_err_and(|reason| reason.contains("not read yet")));

        let conversion = unread.with_diagrams(&batch, &disk.current(), &mut HashSet::new());
        let Some(Outcome::Draws { diagram, unlinked, .. }) = conversion.outcome("charge") else {
            return Err(anyhow!("{:?}", conversion.outcome("charge")));
        };
        assert!(unlinked.is_empty() && conversion.keepable("charge").is_ok());
        assert_eq!((diagram.id.as_str(), diagram.subject.as_str(), diagram.kind), ("charging", "root/controller", diagram::Kind::State));
        assert_eq!((diagram.by.as_str(), diagram.why.as_str()), ("thread-1", "How charging stops"));
        let now = |path: &str| disk.files.get(path).and_then(|read| read.as_ref().ok()).map(|read| (path.to_owned(), read.sha256.clone()));
        let sources: Vec<_> = diagram.sources.iter().map(|source| Some((source.path.clone(), source.sha256.clone()))).collect();
        assert_eq!(sources, [now("src/charge.c"), now("src/fault.c")]);
        assert_eq!(state(&conversion, "charge"), Some(ItemState::Drawn), "without an answer of the engine");
        assert_eq!(state(&conversion, "horn"), Some(ItemState::Pending));
        assert!(!serde_json::to_string(&conversion.draft)?.contains("Charging"));

        let alone = Batch { items: batch.items.iter().filter(|item| item.reference() == "charge").cloned().collect(), ..batch.clone() };
        assert_eq!(merge(&[&disk.convert(&alone)?]).map_err(anyhow::Error::msg)?.draft, None, "nothing is asked of the engine for a diagram");
        Ok(())
    }

    #[test]
    fn the_batches_the_design_skill_shows_are_batches() -> Result<()> {
        let skill = include_str!("../../agent_skills/builtin/bkpt-system-design/SKILL.md");
        let shown: Vec<&str> = skill.split("```json").skip(1).filter_map(|rest| rest.split("```").next()).collect();
        assert_eq!(shown.len(), 2);
        for text in shown {
            let mut batch: Value = serde_json::from_str(text)?;
            batch["conversation"] = json!("thread-1");
            batch["base"] = json!({"document": "board.system.json", "design_sha256": "a".repeat(64), "links_sha256": null});
            Batch::from_value(batch).map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }

    #[test]
    fn the_form_of_a_diagram_item_is_refused_with_the_batch() {
        let refused = |change: &dyn Fn(&mut Value)| batch_with(vec![changed(change)]).err().unwrap_or_default();
        assert_eq!(refused(&|_| {}), "");
        assert!(refused(&|item| item["colour"] = json!("red")).contains("unknown field `colour`"));
        assert!(refused(&|item| item["sources"] = json!([])).contains("unknown field `sources`"), "Studio reads the files itself");
        assert!(refused(&|item| item["nodes"][0]["colour"] = json!("red")).contains("unknown field `colour`"));
        assert!(refused(&|item| item["diagram_kind"] = json!("sequence")).contains("unknown variant `sequence`"));
        assert!(refused(&|item| item["nodes"][0]["at"] = json!({"path": "src/charge.c"})).contains("missing field `line`"));
        assert!(refused(&|item| item["subject"]["contact"] = json!("a")).contains("a diagram belongs to a module"));
        assert!(refused(&|item| item["subject"]["occurrence"] = json!("root\nroot/a")).contains("one line"));
        assert!(refused(&|item| item["label"] = json!("two\nlines")).contains("charge: label must be"));
        assert!(refused(&|item| item["replaces"] = json!("a b")).contains("replaces must be"));
        let again = |reference: &str| {
            changed(|item| {
                item["ref"] = json!(reference);
                item["replaces"] = json!("charging");
            })
        };
        assert!(batch_with(vec![again("one"), again("two")]).is_err_and(|reason| reason.contains("Two items replace the diagram charging")));
    }

    #[test]
    fn what_is_wrong_with_a_diagram_is_said_of_that_item_alone() -> Result<()> {
        let disk = Disk::linked()?;
        let many: Vec<Value> = (0..65).map(|number| json!({"id": format!("s{number}"), "label": "S", "at": {"path": "src/charge.c", "line": 1}})).collect();
        let cases: [(&dyn Fn(&mut Value), &str); 9] = [
            (&|item| item["nodes"][1]["at"]["line"] = json!(3), "state fault is at line 3 of src/fault.c, and that file ends at line 2"),
            (&|item| item["edges"][0]["at"]["line"] = json!(11), "transition trip is at line 11 of src/charge.c, and that file ends at line 10"),
            (&|item| item["edges"][0]["to"] = json!("done"), "transition \"trip\": to names \"done\", which is no state of the diagram"),
            (&|item| item["nodes"][0]["at"]["path"] = json!("../charge.c"), "state \"idle\": path must not contain . or .. segments"),
            (&|item| item["nodes"][0]["at"]["line"] = json!(0), "state \"idle\": lines are counted from 1"),
            (
                &|item| {
                    item["nodes"] = json!(many);
                    item["edges"] = json!([]);
                },
                "a diagram holds at most 64 states, and this one has 65",
            ),
            (&|item| item["subject"]["occurrence"] = json!("root/nowhere"), "root/nowhere is not a module of the graph"),
            (&|item| item["subject"]["occurrence"] = json!("root/horn"), "root/horn is not a module of the graph"),
            (&|item| item["replaces"] = json!("gone"), "there is no kept diagram gone to replace"),
        ];
        for (change, expected) in cases {
            let batch = disk.sent(vec![changed(change)])?;
            let conversion = disk.convert(&batch)?;
            assert_eq!(conversion.outcome("charge"), Some(&Outcome::Failed(expected.to_owned())));
            assert!(matches!(conversion.outcome("horn"), Some(Outcome::Adds(_))), "the other items hold");
            let refused = keep_diagrams(&batch, &conversion, &chosen(&["charge"]), &disk.view).err();
            assert_eq!(refused, Some(format!("charge cannot be kept: {expected}")));
        }
        let mut disk = disk;
        disk.files.insert("src/fault.c".to_owned(), Err("src/fault.c is not a file in the project folder".to_owned()));
        let batch = disk.sent(vec![charging()])?;
        assert_eq!(disk.convert(&batch)?.outcome("charge"), Some(&Outcome::Failed("src/fault.c is not a file in the project folder".to_owned())));
        // Nobody knows whether the agent read this one.
        disk.write("src/fault.c", "enter\nleave\n");
        let reason = "src/fault.c could not be read when the diagram was sent, and now it can. Send the diagram again";
        assert_eq!(disk.convert(&batch)?.outcome("charge"), Some(&Outcome::Failed(reason.to_owned())));
        let mut store = Store::new("tankguard.system.json");
        store.put(batch.clone(), &DESIGN, None).map_err(anyhow::Error::msg)?;
        store.put(Batch { revision: batch.revision + 1, ..disk.sent(vec![charging()])? }, &DESIGN, None).map_err(anyhow::Error::msg)?;
        let again = store.get("b-1").ok_or_else(|| anyhow!("no batch"))?;
        assert!(disk.convert(again)?.keepable("charge").is_ok(), "sent again");
        Ok(())
    }

    #[test]
    fn a_diagram_is_kept_once_its_files_are_linked_to_its_module() -> Result<()> {
        let batch = Disk::linked()?.sent(vec![charging()])?;
        let refusal = |disk: &Disk| disk.convert(&batch).map(|conversion| conversion.keepable("charge").err());
        let one = |module: &str| Disk::new(&[("src/charge.c", module), ("src/fault.c", "root/controller")]);
        for module in ["root/controller", "root/controller/mcu", "root"] {
            assert_eq!(refusal(&one(module)?)?, None, "{module}");
        }
        let reason = |named: &str| Some(format!("charge cannot be kept: {named} not linked to root/controller, to a module in it or to one around it"));
        assert_eq!(refusal(&one("root/panel")?)?, reason("src/charge.c is"), "a module beside it is another one");
        assert_eq!(refusal(&Disk::new(&[])?)?, reason("src/charge.c and 1 more of its files are"));

        let conversion = Disk::new(&[])?.convert(&batch)?;
        assert!(matches!(conversion.outcome("charge"), Some(Outcome::Draws { unlinked, .. }) if unlinked.len() == 2), "it is drawn all the same");
        assert_eq!(keep_diagrams(&batch, &conversion, &Selection::All, &ViewFile::default()), Ok(None));

        let spelled = Disk::new(&[("SRC/Charge.c", "root/controller"), ("src/fault.c", "root/controller")])?;
        assert_eq!(refusal(&spelled)?, reason("src/charge.c is"));
        let either = CurrentSources { spelling: Spelling { case_sensitive: false }, ..spelled.current() };
        assert!(convert_error(&batch, &Scene::new()?.current())?.with_diagrams(&batch, &either, &mut HashSet::new()).keepable("charge").is_ok());
        Ok(())
    }

    #[test]
    fn a_keep_of_a_batch_with_a_diagram_writes_each_item_in_its_own_file() -> Result<()> {
        let disk = Disk::linked()?;
        let batch = disk.sent(vec![charging()])?;
        let conversion = disk.convert(&batch)?;
        let report = all_drawn(&conversion);
        let in_view = |selection: &Selection| keep_diagrams(&batch, &conversion, selection, &disk.view).map_err(anyhow::Error::msg);
        let in_links = |selection: &Selection| keep(&batch, &conversion, &report, selection);

        let only = chosen(&["charge"]);
        assert!(!conversion.keeps_structure(&batch, &only));
        assert!(in_links(&only).is_err_and(|reason| reason.contains("Nothing in this batch can be kept")));
        let kept = in_view(&only)?.ok_or_else(|| anyhow!("no diagram kept"))?;
        assert_eq!(kept.kept, [("charge".to_owned(), "charging".to_owned())]);
        assert!(matches!(conversion.outcome("charge"), Some(Outcome::Draws { diagram, .. }) if view_file::drawn_diagram(&kept.view, &disk.assembly, "charging") == Some(diagram)));

        let structure = chosen(&["horn-in"]);
        assert!(conversion.keeps_structure(&batch, &structure) && in_view(&structure)?.is_none());
        assert!(in_view(&chosen(&["nowhere"])).is_err_and(|reason| reason.to_string().contains("no item nowhere")));

        let mixed = chosen(&["charge", "drive"]);
        assert!(conversion.keeps_structure(&batch, &mixed));
        assert_eq!(in_view(&mixed)?.map(|kept| kept.kept.len()), Some(1));
        let kept = in_links(&mixed).map_err(anyhow::Error::msg)?;
        assert_eq!((kept.kept, kept.also), (vec!["horn".to_owned(), "drive".to_owned()], vec!["horn".to_owned()]));

        let kept = in_links(&Selection::All).map_err(anyhow::Error::msg)?;
        assert_eq!(kept.kept, ["horn", "drive", "spare"]);
        let rest = kept.remaining.ok_or_else(|| anyhow!("the rest stays"))?;
        assert_eq!(rest.items.iter().map(Item::reference).collect::<Vec<_>>(), ["panel-says", "charge"], "until the view file has it");

        // The second write takes the diagram out of the batch, and its Undo
        // puts it back.
        let mut store = Store::new("tankguard.system.json");
        store.put(rest.clone(), &DESIGN, Some(&kept.links_sha256)).map_err(anyhow::Error::msg)?;
        let (_, left) = store.discard_items("b-1", &["charge".to_owned()]).map_err(anyhow::Error::msg)?;
        assert_eq!(left, Some(3));
        store.restore(rest.clone(), left).map_err(anyhow::Error::msg)?;
        assert_eq!(store.get("b-1"), Some(&rest));
        Ok(())
    }

    #[test]
    fn a_diagram_whose_file_changed_since_the_batch_came_in_needs_refresh() -> Result<()> {
        let mut disk = Disk::linked()?;
        let mut store = Store::new("tankguard.system.json");
        store.put(disk.sent(vec![charging()])?, &DESIGN, None).map_err(anyhow::Error::msg)?;
        let open = |store: &Store| store.get("b-1").cloned().ok_or_else(|| anyhow!("no batch"));
        let batch = open(&store)?;
        assert!(!serde_json::to_string(&batch)?.contains("sources"), "the agent is not told of them");
        let first = disk.convert(&batch)?;
        let Some(Outcome::Draws { diagram, .. }) = first.outcome("charge") else {
            return Err(anyhow!("{:?}", first.outcome("charge")));
        };

        disk.write("src/charge.c", &"charge\n".repeat(2));
        let after = first.clone().with_diagrams(&batch, &disk.current(), &mut HashSet::new());
        let reason = "src/charge.c changed since the diagram was drawn from it";
        let expected = Outcome::Changed { diagram: diagram.clone(), reason: reason.to_owned() };
        assert_eq!(after.outcome("charge"), Some(&expected), "it stays drawn as it was, whatever lines the file has now");
        let states = item_states(&batch, &after, Some(&all_drawn(&after)), &DESIGN, None);
        assert!(states.contains(&("charge".to_owned(), ItemState::NeedsRefresh(reason.to_owned()))));
        assert!(states.contains(&("horn".to_owned(), ItemState::Drawn)), "the rest of the batch holds");
        assert_eq!(keep_diagrams(&batch, &after, &chosen(&["charge"]), &disk.view), Err(format!("charge cannot be kept: {reason}")));
        assert_eq!(keep_diagrams(&batch, &after, &Selection::All, &disk.view), Ok(None));

        // Neither a retry of the agent nor the same diagram in a later
        // revision makes it current.
        assert_eq!(store.put(disk.sent(vec![charging()])?, &DESIGN, None), Ok(Stored::Unchanged));
        assert_eq!(open(&store)?, batch);
        disk.write("src/charge.c", &"charge\n".repeat(11));
        let mut other = charging();
        other["ref"] = json!("other");
        let next = Batch { revision: batch.revision + 1, ..disk.sent(vec![charging(), other])? };
        store.put(next, &DESIGN, None).map_err(anyhow::Error::msg)?;
        let both = disk.convert(&open(&store)?)?;
        assert!(matches!(both.outcome("charge"), Some(Outcome::Changed { reason: said, .. }) if said == reason), "its lines are those of the file before");
        assert!(both.keepable("other").is_ok(), "the one that is new was drawn from the file as it is now");

        let read_again = changed(|item| item["why"] = json!("Read again, it still stops the same way"));
        let next = Batch { revision: batch.revision + 2, ..disk.sent(vec![read_again])? };
        store.put(next, &DESIGN, None).map_err(anyhow::Error::msg)?;
        let again = open(&store)?;
        assert!(disk.convert(&again)?.keepable("charge").is_ok());
        disk.files.insert("src/charge.c".to_owned(), Err("src/charge.c is not a file in the project folder".to_owned()));
        assert!(matches!(disk.convert(&again)?.outcome("charge"), Some(Outcome::Changed { reason, .. }) if reason.contains("not a file")));
        disk.write("src/charge.c", &"charge\n".repeat(10));
        assert!(after.with_diagrams(&batch, &disk.current(), &mut HashSet::new()).keepable("charge").is_ok(), "the file is as it was again");
        Ok(())
    }

    #[test]
    fn a_diagram_drawn_again_takes_the_place_of_the_kept_one() -> Result<()> {
        let mut disk = Disk::linked()?;
        let other = changed(|item| {
            item["ref"] = json!("other");
            item["label"] = json!("Charging!");
        });
        let both = disk.sent(vec![charging(), other])?;
        let kept = keep_diagrams(&both, &disk.convert(&both)?, &Selection::All, &disk.view).map_err(anyhow::Error::msg)?;
        let kept = kept.ok_or_else(|| anyhow!("two diagrams"))?;
        let ids: Vec<&str> = kept.kept.iter().map(|(_, id)| id.as_str()).collect();
        assert_eq!(ids, ["charging", "charging-2"], "each gets an id of its own in one Keep");
        let second = keep_diagrams(&both, &disk.convert(&both)?, &chosen(&["other"]), &disk.view).map_err(anyhow::Error::msg)?;
        assert_eq!(second.map(|kept| kept.kept), Some(vec![("other".to_owned(), "charging-2".to_owned())]), "the id it was drawn with");
        // One of another batch, converted before these were kept.
        let mut taken = HashSet::from(["charging".to_owned()]);
        let late = convert_error(&both, &Scene::new()?.current())?.with_diagrams(&both, &disk.current(), &mut taken);
        assert_eq!(taken.len(), 3);
        let late = keep_diagrams(&both, &late, &chosen(&["charge"]), &kept.view).map_err(anyhow::Error::msg)?;
        assert_eq!(late.map(|kept| kept.kept), Some(vec![("charge".to_owned(), "charging-3".to_owned())]));
        disk.view = kept.view;

        let files = disk.files.clone();
        let replacing = |id: &str, subject: &str| {
            let item = changed(|item| {
                item["label"] = json!("Charging, shorter");
                item["edges"] = json!([]);
                item["replaces"] = json!(id);
                item["subject"]["occurrence"] = json!(subject);
            });
            anyhow::Ok(batch_with(vec![item]).map_err(anyhow::Error::msg)?.drawn_from(&files))
        };
        let batch = replacing("charging", "root/controller")?;
        let checked = disk.convert(&batch)?;
        let old = view_file::drawn_diagram(&disk.view, &disk.assembly, "charging").cloned().ok_or_else(|| anyhow!("the kept one"))?;
        let mut sources = old.sources.clone();
        for source in &mut sources {
            source.sha256 = "0".repeat(64);
        }
        for since in [DiagramOp::Remove(old.clone()), DiagramOp::Checked { of: old, sources }] {
            let view = view_file::apply_diagrams(&disk.view, since).map_err(|refusal| anyhow!("{refusal}"))?;
            let refused = keep_diagrams(&batch, &checked, &chosen(&["charge"]), &view).err().unwrap_or_default();
            assert!(refused.contains("The kept diagram charging changed or was removed since"), "it was checked against another one: {refused}");
        }
        let kept = keep_diagrams(&batch, &checked, &Selection::All, &disk.view).map_err(anyhow::Error::msg)?;
        let kept = kept.ok_or_else(|| anyhow!("no diagram kept"))?;
        assert_eq!(kept.kept, [("charge".to_owned(), "charging".to_owned())]);
        let (shown, issues) = view_file::diagrams(&kept.view, &disk.assembly);
        assert_eq!(shown.iter().map(|diagram| (diagram.id.as_str(), diagram.label.as_str())).collect::<Vec<_>>(), [
            ("charging", "Charging, shorter"),
            ("charging-2", "Charging!")
        ]);
        assert!(issues.is_empty());

        let elsewhere = replacing("charging", "root/panel")?;
        assert_eq!(
            disk.convert(&elsewhere)?.outcome("charge"),
            Some(&Outcome::Failed("the diagram charging belongs to root/controller, so one of root/panel does not replace it".to_owned()))
        );
        Ok(())
    }
}
