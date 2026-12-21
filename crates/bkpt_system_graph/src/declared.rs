// SPDX-License-Identifier: GPL-3.0-or-later
use super::links_file::{self, Applied, LinksFile};
use super::model::Assembly;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const MAX_MODULES: usize = 256;
const MAX_CONTACTS: usize = 1024;
const MAX_RELATIONS: usize = 2048;
const MAX_DISPUTES: usize = 1024;
const MAX_ID_BYTES: usize = 128;
const CHANGED: &str = "The links file changed since this hand edit was shown. Review it again.";

/// The hand edits of the links file: modules, points and wires a person or
/// the agent added, and recorded wires disputed. The design engine applies
/// them on top of the design for every query and for the picture. Every
/// entry is kept as written, with its nested fields and key order, and only
/// the entry an edit names is rewritten.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Declared {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contacts: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disputes: Vec<Value>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// `planned` and `intent` are links v2 fields: absent means built and no
/// intent, so an entry without them is written exactly as links v1 has it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Module {
    pub id: String,
    pub parent: String,
    pub slot: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contacts: Vec<ModulePoint>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub planned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub evidence: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ModulePoint {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub planned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Point {
    pub id: String,
    pub occurrence: String,
    pub contact: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub planned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub evidence: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct End {
    pub occurrence: String,
    pub contact: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Relation {
    pub id: String,
    pub kind: String,
    pub from: End,
    pub to: End,
    #[serde(default, skip_serializing_if = "is_false")]
    pub planned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub evidence: String,
}

impl Relation {
    /// The occurrence that owns the relation: the lowest common ancestor of
    /// its two ends, as the engine places a declared relation.
    pub fn owner(&self) -> String {
        relation_owner(&self.from.occurrence, &self.to.occurrence)
    }
}

/// The lowest common ancestor of two occurrence paths.
pub fn relation_owner(first: &str, second: &str) -> String {
    first
        .split('/')
        .zip(second.split('/'))
        .take_while(|(left, right)| left == right)
        .map(|(segment, _)| segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// An element of the graph an intent is about, as the projection names it:
/// an occurrence, one point on it, or one relation it owns.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Element {
    pub occurrence: String,
    pub contact: Option<String>,
    pub relation: Option<String>,
}

impl Element {
    pub fn describe(&self) -> String {
        match (&self.contact, &self.relation) {
            (Some(contact), _) => format!("the point {contact} on {}", self.occurrence),
            (None, Some(relation)) => format!("the connection {relation} in {}", self.occurrence),
            (None, None) => format!("the module {}", self.occurrence),
        }
    }
}

/// The declared entry an intent edit changes, and for a point a module
/// lists itself, which of its points.
#[derive(Clone, Debug, PartialEq)]
pub struct IntentTarget {
    pub at: EntryRef,
    pub module_point: Option<String>,
}

/// The hand edit an intent edit of `element` changes. A recorded element is
/// refused: phase 1 edits intent only on what was added by hand, because a
/// recorded element's intent belongs in the design file.
pub fn intent_target(file: &LinksFile, graph: &Graph, element: &Element) -> Result<IntentTarget, String> {
    let entries = |section: Section| {
        file.declared
            .list(section)
            .iter()
            .enumerate()
            .map(move |(index, content)| EntryRef { section, index, content: content.clone() })
    };
    let mut found: Vec<IntentTarget> = Vec::new();
    match (&element.contact, &element.relation) {
        (Some(_), Some(_)) => return Err("An intent is about a module, one point or one connection, not a point and a connection at once.".to_owned()),
        (None, Some(relation)) => {
            found.extend(
                entries(Section::Relations)
                    .filter(|at| parsed::<Relation>(&at.content).is_some_and(|entry| entry.id == *relation && entry.owner() == element.occurrence))
                    .map(|at| IntentTarget { at, module_point: None }),
            );
        }
        (Some(contact), None) => {
            found.extend(
                entries(Section::Contacts)
                    .filter(|at| parsed::<Point>(&at.content).is_some_and(|point| point.occurrence == element.occurrence && point.contact == *contact))
                    .map(|at| IntentTarget { at, module_point: None }),
            );
            found.extend(
                entries(Section::Modules)
                    .filter(|at| {
                        parsed::<Module>(&at.content).is_some_and(|module| {
                            Declared::module_occurrence(&module) == element.occurrence && module.contacts.iter().any(|point| point.id == *contact)
                        })
                    })
                    .map(|at| IntentTarget { at, module_point: Some(contact.clone()) }),
            );
        }
        (None, None) => {
            found.extend(
                entries(Section::Modules)
                    .filter(|at| parsed::<Module>(&at.content).is_some_and(|module| Declared::module_occurrence(&module) == element.occurrence))
                    .map(|at| IntentTarget { at, module_point: None }),
            );
        }
    }
    let what = element.describe();
    match found.len() {
        1 => found.pop().ok_or_else(|| format!("There is no hand edit for {what}.")),
        0 => {
            let recorded = match (&element.contact, &element.relation) {
                (None, Some(relation)) => graph.recorded.contains(&(element.occurrence.clone(), relation.clone())),
                (Some(contact), None) => graph.has_point(&element.occurrence, contact),
                _ => graph.has_occurrence(&element.occurrence),
            };
            if recorded {
                Err(format!(
                    "{what} is recorded in the design file, not added by hand. Studio cannot change the intent of a recorded element yet: it belongs in the design file."
                ))
            } else {
                Err(format!("The open design has no {}.", what.trim_start_matches("the ")))
            }
        }
        _ => Err(format!("Two hand edits in the links file describe {what}. Remove the one you do not mean in the detail pane.")),
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct RelationRef {
    pub owner: String,
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Dispute {
    pub id: String,
    pub relation: RelationRef,
    pub reason: String,
    pub evidence: String,
}

/// The four lists of hand edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Modules,
    Contacts,
    Relations,
    Disputes,
}

const SECTIONS: [Section; 4] = [Section::Modules, Section::Contacts, Section::Relations, Section::Disputes];

/// The exact entry an engineer saw: where it was and what it said. An edit
/// of it is refused when the file no longer has that entry there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryRef {
    pub section: Section,
    pub index: usize,
    pub content: Value,
}

impl EntryRef {
    pub fn id(&self) -> &str {
        self.content.get("id").and_then(Value::as_str).unwrap_or_default()
    }
}

pub(crate) fn parsed<T: serde::de::DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

impl Declared {
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
            && self.contacts.is_empty()
            && self.relations.is_empty()
            && self.disputes.is_empty()
            && self.rest.is_empty()
    }

    pub fn list(&self, section: Section) -> &Vec<Value> {
        match section {
            Section::Modules => &self.modules,
            Section::Contacts => &self.contacts,
            Section::Relations => &self.relations,
            Section::Disputes => &self.disputes,
        }
    }

    pub fn list_mut(&mut self, section: Section) -> &mut Vec<Value> {
        match section {
            Section::Modules => &mut self.modules,
            Section::Contacts => &mut self.contacts,
            Section::Relations => &mut self.relations,
            Section::Disputes => &mut self.disputes,
        }
    }

    /// Every entry, readable or not, where it is.
    pub(crate) fn all(&self) -> impl Iterator<Item = EntryRef> + '_ {
        SECTIONS.into_iter().flat_map(move |section| {
            self.list(section).iter().enumerate().map(move |(index, content)| EntryRef {
                section,
                index,
                content: content.clone(),
            })
        })
    }

    pub fn modules(&self) -> impl Iterator<Item = Module> + '_ {
        self.modules.iter().filter_map(parsed)
    }

    fn points(&self) -> impl Iterator<Item = Point> + '_ {
        self.contacts.iter().filter_map(parsed)
    }

    /// How many entries cite `evidence`.
    pub fn citing(&self, evidence: &str) -> usize {
        SECTIONS
            .into_iter()
            .flat_map(|section| self.list(section))
            .filter(|entry| entry.get("evidence").and_then(Value::as_str) == Some(evidence))
            .count()
    }

    fn id_taken(&self, id: &str) -> bool {
        self.all().any(|entry| entry.id() == id)
    }

    /// The entry named only by its id, when exactly one has it.
    pub fn by_id(&self, id: &str) -> Result<EntryRef, String> {
        let mut found = self.all().filter(|entry| entry.id() == id);
        match (found.next(), found.next()) {
            (Some(entry), None) => Ok(entry),
            (None, _) => Err(format!("There is no hand edit {id} in the links file.")),
            (Some(_), Some(_)) => Err(format!(
                "Two hand edits in the links file have the id {id}. Remove the one you mean in the detail pane."
            )),
        }
    }

    /// The occurrence a declared module becomes.
    pub fn module_occurrence(module: &Module) -> String {
        format!("{}/{}", module.parent, module.slot)
    }
}

/// What the engineer is told when the engine could not apply every hand
/// edit: a short line and the engine's own text. `None` when it applied
/// them all, or there were none.
pub fn overlay_note(overlay: &Value) -> Option<(String, String)> {
    let count = |key: &str| overlay.get(key).and_then(Value::as_u64).unwrap_or(0);
    let omitted = count("omitted_total");
    let left_out = if omitted > 0 { format!(", {omitted} not drawn") } else { String::new() };
    match overlay.get("state").and_then(Value::as_str) {
        Some("invalid") => {
            let error = overlay.get("error").and_then(Value::as_str).unwrap_or("the links file could not be read");
            Some(("Hand edits not applied".to_owned(), error.to_owned()))
        }
        Some("partial") => {
            let errors: Vec<String> = overlay
                .get("errors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|error| {
                    let id = error.get("id").and_then(Value::as_str).unwrap_or("entry");
                    let text = error.get("error").and_then(Value::as_str).unwrap_or_default();
                    format!("{id}: {text}")
                })
                .collect();
            let failed = count("errors_total").max(count("invalid_total")).max(errors.len() as u64);
            // A partial report of only the size limit left edits out, and
            // none failed.
            if failed == 0 {
                let reason = overlay.get("reason").and_then(Value::as_str).unwrap_or_default().to_owned();
                return (omitted > 0).then(|| (format!("{omitted} hand edits not drawn"), reason));
            }
            let mut tip = errors.join("\n");
            if let Some(reason) = overlay.get("reason").and_then(Value::as_str) {
                tip.push_str(&format!("\n{reason}"));
            }
            Some((format!("{failed} hand edits not applied{left_out}"), tip.trim().to_owned()))
        }
        _ if omitted > 0 => Some((format!("{omitted} hand edits not drawn"), overlay.get("reason").and_then(Value::as_str).unwrap_or_default().to_owned())),
        _ => None,
    }
}

/// The engine's message for each hand edit it could not apply, by entry id.
pub fn overlay_errors(overlay: &Value) -> Vec<(String, String)> {
    overlay
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|error| {
            Some((
                error.get("id")?.as_str()?.to_owned(),
                error.get("error").and_then(Value::as_str).unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

/// Each dispute of a disputed recorded wire: its entry id, reason and badge.
pub fn disputes_of(disputed: &Value) -> Vec<(String, String, Option<Badge>)> {
    let one = |entry: &Value| {
        let id = entry
            .get("id")
            .or_else(|| entry.get("dispute"))
            .and_then(Value::as_str)?
            .to_owned();
        let reason = entry.get("reason").and_then(Value::as_str).unwrap_or_default().to_owned();
        let badge = badge(&json!({"declared": true, "review": entry.get("review").cloned().unwrap_or(json!("accepted")), "conflict": entry.get("conflict").or_else(|| disputed.get("conflict"))}));
        Some((id, reason, badge))
    };
    match disputed.get("disputes").and_then(Value::as_array) {
        Some(list) => list.iter().filter_map(one).collect(),
        None => one(disputed).into_iter().collect(),
    }
}

/// The entry id of a module added by hand, from the definition the engine
/// projects for it: `declared.<id>@<revision>`, with `#<occurrence>` when
/// points were added to it.
pub fn module_entry(definition: &str) -> Option<&str> {
    let rest = definition.strip_prefix("declared.")?;
    rest.split(['@', '#']).next().filter(|id| plain_id(id))
}

/// What the picture and the pane say about where a claim came from. A claim
/// taken from a source file has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Badge {
    /// Added by a person; there is no source to check it against.
    Declared,
    /// Design intent the engineer saved that does not exist yet.
    Planned,
    /// Added by the agent and waiting for a person.
    Proposed,
    /// A ghost of the agent's unsaved suggestion: nothing is written until
    /// the engineer keeps it.
    Suggested,
    /// A documented source flow shown under the exploratory projection policy.
    UnreviewedFlow,
    /// A hand edit that a source file contradicts, with the sources.
    Differs(String),
}

impl Badge {
    pub fn label(&self) -> String {
        match self {
            Self::Declared => "Declared".to_owned(),
            Self::Planned => "Planned".to_owned(),
            Self::Proposed => "Proposed".to_owned(),
            Self::Suggested => "Suggested".to_owned(),
            Self::UnreviewedFlow => "Unreviewed flow".to_owned(),
            Self::Differs(sources) if sources.is_empty() => "Differs from a source".to_owned(),
            Self::Differs(sources) => format!("Differs from {}", sources.split(", ").next().unwrap_or(sources)),
        }
    }

    /// The badge as one or two letters, when the name beside it needs the
    /// room.
    pub fn short(&self) -> &'static str {
        match self {
            Self::Declared => "D",
            Self::Planned => "Pl",
            Self::Proposed => "P",
            Self::Suggested => "S",
            Self::UnreviewedFlow => "U",
            Self::Differs(_) => "!",
        }
    }

    pub fn tip(&self) -> String {
        match self {
            Self::Declared => "Added by hand. No source file to check it against.".to_owned(),
            Self::Planned => "Planned: it does not exist yet. It takes no part in nets, traces, routes or test points.".to_owned(),
            Self::Proposed => "Proposed by the agent. Accept or Dismiss it in the detail pane.".to_owned(),
            Self::Suggested => "Suggested by the agent and not saved. Keep or Discard it in Graph proposals.".to_owned(),
            Self::UnreviewedFlow => "The design records this direction. Its supporting evidence or operating state still awaits review.".to_owned(),
            Self::Differs(sources) => format!(
                "Added by hand, and a source file says otherwise: {}",
                if sources.is_empty() { "an imported source" } else { sources }
            ),
        }
    }

    /// The badge that matters most when several claims share one mark.
    fn rank(&self) -> u8 {
        match self {
            Self::Suggested => 0,
            Self::Declared => 1,
            Self::Planned => 2,
            Self::UnreviewedFlow => 3,
            Self::Proposed => 4,
            Self::Differs(_) => 5,
        }
    }

    pub fn strongest(first: Option<Badge>, second: Option<Badge>) -> Option<Badge> {
        match (first, second) {
            (Some(first), Some(second)) => Some(if second.rank() > first.rank() { second } else { first }),
            (first, second) => first.or(second),
        }
    }
}

/// The sources a conflict names, as text.
fn sources(conflict: &Value) -> String {
    conflict
        .get("sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|source| {
            source
                .as_str()
                .map(str::to_owned)
                .or_else(|| source.get("source").and_then(Value::as_str).map(str::to_owned))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn unreviewed_source_flow(provenance: &Value) -> bool {
    provenance["source_preview"] == true
        && provenance["kind"] == "functional_transfer"
        && provenance["review"] == "unreviewed"
}

/// The badge of a claim from its provenance as the engine projects it.
pub fn badge(provenance: &Value) -> Option<Badge> {
    if let Some(conflict) = provenance.get("conflict").filter(|conflict| conflict.is_object()) {
        return Some(Badge::Differs(sources(conflict)));
    }
    if unreviewed_source_flow(provenance) {
        return Some(Badge::UnreviewedFlow);
    }
    if provenance.get("declared").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if provenance.get("draft").and_then(Value::as_bool) == Some(true) {
        return Some(Badge::Suggested);
    }
    let planned = provenance.get("planned").and_then(Value::as_bool) == Some(true);
    Some(match provenance.get("review").and_then(Value::as_str) {
        Some("accepted") | None if planned => Badge::Planned,
        Some("accepted") | None => Badge::Declared,
        Some(_) => Badge::Proposed,
    })
}

/// A wire, or a signal that flows one way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Wire,
    Flow,
}

impl Kind {
    fn relation(self) -> &'static str {
        match self {
            Self::Wire => "continuity",
            Self::Flow => "functional_transfer",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "continuity" | "wire" => Some(Self::Wire),
            "functional_transfer" | "flow" => Some(Self::Flow),
            _ => None,
        }
    }
}

/// Which hand edit a review, change or removal is for: the exact entry the
/// engineer saw, or, from the Diagram and automation, the one with this id.
#[derive(Clone, Debug, PartialEq)]
pub enum Which {
    At(EntryRef),
    Id(String),
}

/// One hand edit.
#[derive(Clone, Debug, PartialEq)]
pub enum EditOp {
    /// A module in `parent`, with an optional first point. `planned` when it
    /// does not exist yet; `intent` says what it should do.
    AddModule { parent: String, label: String, point: Option<String>, planned: bool, intent: Option<String> },
    /// A point on one occurrence; `probe` when a lead can sit on it.
    AddPoint { occurrence: String, label: String, probe: bool, planned: bool, intent: Option<String> },
    /// A wire, or a signal that flows from `from` to `to`.
    Connect { from: End, to: End, kind: Kind, planned: bool, intent: Option<String> },
    /// Sets the intent of a module, point or connection added by hand, or
    /// clears it with `None`.
    SetIntent { element: Element, intent: Option<String> },
    /// A recorded wire, named by its owner and id, is not there.
    Dispute { owner: String, relation: String, reason: String },
    Accept(Which),
    Dismiss(Which),
    Remove(Which),
    Relabel(Which, String),
}

impl EditOp {
    /// The edits the agent may propose. Everything else is the engineer's.
    pub fn proposable(&self) -> bool {
        matches!(self, Self::AddModule { .. } | Self::AddPoint { .. } | Self::Connect { .. } | Self::Dispute { .. })
    }
}

/// Who makes an edit.
#[derive(Clone, Debug, PartialEq)]
pub enum Author {
    /// Accepted at once.
    Engineer,
    /// Unreviewed until the engineer accepts it; `basis` is what it read.
    Agent { basis: String },
    /// The engineer keeps what the agent suggested: accepted at once, with
    /// the agent and its reason (`basis`) kept in the evidence.
    Kept { basis: String },
}

impl Author {
    /// Whether the engineer stands behind the edit when it is written.
    fn reviews(&self) -> bool {
        !matches!(self, Self::Agent { .. })
    }
}

/// What the edit must find on disk before it is written: anything, or the
/// links file with the digest the engineer's view was drawn from.
#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    Any,
    Digest(Option<String>),
}

/// What the open design has, for checking an edit before it is written by
/// the rules the engine applies.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    occurrences: HashSet<String>,
    contacts: HashMap<String, HashSet<String>>,
    /// Recorded relations, by owner and id, a dispute can name.
    recorded: HashSet<(String, String)>,
}

impl Graph {
    pub fn of(assembly: &Assembly) -> Self {
        let mut graph = Self::default();
        // A ghost of an unsaved batch is not in the design, so no edit and
        // no conversion of another batch may name it.
        for instance in assembly.instances.iter().filter(|instance| !instance.draft) {
            graph.occurrences.insert(instance.id.clone());
            let contacts = assembly
                .scene(&instance.id)
                .map(|scene| {
                    scene
                        .contacts
                        .iter()
                        .filter(|contact| contact.provenance.as_ref().and_then(|provenance| provenance.get("draft")).and_then(Value::as_bool) != Some(true))
                        .map(|contact| contact.id.clone())
                        .collect()
                })
                .unwrap_or_default();
            graph.contacts.insert(instance.id.clone(), contacts);
        }
        for connection in &assembly.connections {
            if let super::model::Connection::Documented(record) = connection {
                let provenance = &record.provenance;
                if provenance.get("declared").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let (Some(owner), Some(id)) = (
                    provenance.get("occurrence").and_then(Value::as_str),
                    provenance.get("relation").and_then(Value::as_str),
                ) {
                    graph.recorded.insert((owner.to_owned(), id.to_owned()));
                }
            }
        }
        for disputed in &assembly.disputed {
            if let (Some(owner), Some(id)) = (
                disputed.get("occurrence").and_then(Value::as_str),
                disputed.get("relation").and_then(Value::as_str),
            ) {
                graph.recorded.insert((owner.to_owned(), id.to_owned()));
            }
        }
        graph
    }

    fn has_contact(&self, end: &End) -> bool {
        self.has_point(&end.occurrence, &end.contact)
    }

    /// What the graph has once an edit made in memory is drawn: a new
    /// occurrence, or a new point on one, so later edits of the same batch
    /// can name it.
    pub(crate) fn add_drawn(&mut self, occurrence: &str, contact: Option<&str>) {
        self.occurrences.insert(occurrence.to_owned());
        let contacts = self.contacts.entry(occurrence.to_owned()).or_default();
        if let Some(contact) = contact {
            contacts.insert(contact.to_owned());
        }
    }

    /// Whether the design records a relation `id` owned by `owner`.
    pub fn has_recorded_relation(&self, owner: &str, id: &str) -> bool {
        self.recorded.contains(&(owner.to_owned(), id.to_owned()))
    }

    pub fn has_occurrence(&self, occurrence: &str) -> bool {
        self.occurrences.contains(occurrence)
    }

    pub fn has_point(&self, occurrence: &str, contact: &str) -> bool {
        self.contacts
            .get(occurrence)
            .is_some_and(|contacts| contacts.contains(contact))
    }

    /// The ids already used under `parent`, by recorded or declared modules.
    fn slots_under(&self, parent: &str) -> HashSet<String> {
        self.occurrences
            .iter()
            .filter_map(|occurrence| occurrence.strip_prefix(parent)?.strip_prefix('/'))
            .filter(|rest| !rest.contains('/'))
            .map(str::to_owned)
            .collect()
    }
}

/// An id the engine accepts: letters, digits, dot, dash and underscore.
pub fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
}

/// A readable id from a name, unique among `taken`: `Second buzzer` is
/// `second-buzzer`, then `second-buzzer-2`.
pub fn slug(name: &str, fallback: &str, taken: &HashSet<String>) -> String {
    let mut base = String::new();
    for character in name.trim().chars() {
        if character.is_ascii_alphanumeric() {
            base.push(character.to_ascii_lowercase());
        } else if !base.ends_with('-') && !base.is_empty() {
            base.push('-');
        }
    }
    let mut base = base.trim_end_matches('-').to_owned();
    base.truncate(48);
    if base.is_empty() {
        base = fallback.to_owned();
    }
    if !taken.contains(&base) {
        return base;
    }
    (2..)
        .map(|number| format!("{base}-{number}"))
        .find(|candidate| !taken.contains(candidate))
        .unwrap_or(base)
}

/// An entry id: the kind's letter and a short suffix, unique in the file.
fn fresh(prefix: &str, file: &LinksFile) -> String {
    loop {
        let id = format!("{prefix}-{:06x}", (uuid::Uuid::new_v4().as_u128() >> 104) as u32);
        if !file.declared.id_taken(&id) && !file.evidence.contains_key(&id) {
            return id;
        }
    }
}

fn evidence(author: &Author) -> Value {
    match author {
        Author::Engineer => json!({"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio, System Graph"}),
        Author::Agent { basis } => json!({"origin": "inference", "review": "unreviewed", "source": "agent", "locator": basis.trim()}),
        Author::Kept { basis } => json!({"origin": "inference", "review": "accepted", "source": "agent", "locator": basis.trim()}),
    }
}

fn checked_intent(intent: Option<String>) -> Result<Option<String>, String> {
    intent.map(|text| links_file::checked_intent(&text)).transpose()
}

/// A new entry stores links v2 fields only when it is planned or has an
/// intent, so a built element without intent leaves a v1 file v1.
fn upgrade_for(next: &mut LinksFile, planned: bool, intent: &Option<String>) {
    if planned || intent.is_some() {
        next.upgrade_to_v2();
    }
}

fn set_intent(next: &mut LinksFile, target: &IntentTarget, intent: Option<String>) -> Result<bool, String> {
    let entry = next
        .declared
        .list_mut(target.at.section)
        .get_mut(target.at.index)
        .ok_or_else(|| CHANGED.to_owned())?;
    let holder = match &target.module_point {
        None => entry,
        Some(point) => entry
            .get_mut("contacts")
            .and_then(Value::as_array_mut)
            .and_then(|contacts| contacts.iter_mut().find(|contact| contact.get("id").and_then(Value::as_str) == Some(point.as_str())))
            .ok_or_else(|| CHANGED.to_owned())?,
    };
    let object = holder.as_object_mut().ok_or_else(|| CHANGED.to_owned())?;
    let changed = match intent {
        Some(intent) => object.insert("intent".to_owned(), json!(intent.clone())) != Some(json!(intent)),
        None => object.shift_remove("intent").is_some(),
    };
    if changed {
        next.upgrade_to_v2();
    }
    Ok(changed)
}

fn checked_label(label: &str, what: &str) -> Result<String, String> {
    if links_file::plain_label(label) {
        Ok(label.trim().to_owned())
    } else {
        Err(format!("{what} must be plain text on one line, 1 to 512 bytes."))
    }
}

fn within_limits(file: &LinksFile) -> Result<(), String> {
    let declared = &file.declared;
    let fits = declared.modules.len() <= MAX_MODULES
        && declared.contacts.len() <= MAX_CONTACTS
        && declared.relations.len() <= MAX_RELATIONS
        && declared.disputes.len() <= MAX_DISPUTES
        && links_file::to_bytes(file).is_ok_and(|bytes| bytes.len() <= 1024 * 1024);
    if fits {
        Ok(())
    } else {
        Err("The links file would hold too many hand edits or exceed 1 MiB.".to_owned())
    }
}

/// The review an entry's evidence gives it, `unreviewed` when it says none.
pub fn review_of(file: &LinksFile, entry: &Value) -> String {
    entry
        .get("evidence")
        .and_then(Value::as_str)
        .and_then(|evidence| file.evidence.get(evidence))
        .and_then(|record| record.get("review"))
        .and_then(Value::as_str)
        .unwrap_or("unreviewed")
        .to_owned()
}

/// The entry `which` names, refused when the file no longer has it as the
/// engineer saw it.
pub fn resolve(file: &LinksFile, which: &Which) -> Result<EntryRef, String> {
    match which {
        Which::Id(id) => file.declared.by_id(id),
        Which::At(at) => match file.declared.list(at.section).get(at.index) {
            Some(content) if *content == at.content => Ok(at.clone()),
            _ => Err(CHANGED.to_owned()),
        },
    }
}

/// Gives the entry a new review, with its own copy of the evidence when
/// other entries cite the same record.
fn set_review(next: &mut LinksFile, at: &EntryRef, review: &str) -> Result<(), String> {
    let id = at.id().to_owned();
    let evidence = at
        .content
        .get("evidence")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("The hand edit {id} cites no evidence, so its review cannot change."))?;
    let mut record = next
        .evidence
        .get(&evidence)
        .cloned()
        .filter(Value::is_object)
        .ok_or_else(|| format!("The hand edit {id} cites evidence that is not in the links file."))?;
    record["review"] = json!(review);
    if next.evidence_users(&evidence) > 1 {
        let own = fresh("ev", next);
        next.evidence.insert(own.clone(), record);
        if let Some(entry) = next.declared.list_mut(at.section).get_mut(at.index) {
            entry["evidence"] = json!(own);
        }
    } else {
        next.evidence.insert(evidence, record);
    }
    Ok(())
}

pub(crate) fn inside(occurrence: &str, instance: &str) -> bool {
    occurrence == instance
        || occurrence
            .strip_prefix(instance)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Removes the entry and, for a module, every module, point and wire added
/// by hand inside it, however deep. Evidence nothing cites any more goes too.
fn remove(next: &mut LinksFile, at: &EntryRef) -> Result<(), String> {
    let before: Vec<EntryRef> = next.declared.all().collect();
    let mut gone: Vec<String> = Vec::new();
    // A duplicate of a module at the same place goes alone: what is inside
    // belongs to the entry that stays.
    let duplicate = |module: &Module| {
        let occurrence = Declared::module_occurrence(module);
        next.declared
            .modules
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != at.index)
            .filter_map(|(_, entry)| parsed::<Module>(entry))
            .any(|other| Declared::module_occurrence(&other) == occurrence)
    };
    if at.section == Section::Modules
        && let Some(module) = parsed::<Module>(&at.content)
        && !duplicate(&module)
    {
        gone.push(Declared::module_occurrence(&module));
        // Modules nested in a removed one go too, until none is left.
        loop {
            let more: Vec<String> = next
                .declared
                .modules()
                .filter(|module| gone.iter().any(|occurrence| inside(&module.parent, occurrence)))
                .map(|module| Declared::module_occurrence(&module))
                .filter(|occurrence| !gone.contains(occurrence))
                .collect();
            if more.is_empty() {
                break;
            }
            gone.extend(more);
        }
    }
    let under = |occurrence: &str| gone.iter().any(|removed| inside(occurrence, removed));
    let at_index = at.index;
    let mut index = 0;
    next.declared.list_mut(at.section).retain(|_| {
        let keep = index != at_index;
        index += 1;
        keep
    });
    next.declared
        .modules
        .retain(|entry| parsed::<Module>(entry).is_none_or(|module| !under(&Declared::module_occurrence(&module))));
    next.declared
        .contacts
        .retain(|entry| parsed::<Point>(entry).is_none_or(|point| !under(&point.occurrence)));
    next.declared.relations.retain(|entry| {
        parsed::<Relation>(entry).is_none_or(|relation| !under(&relation.from.occurrence) && !under(&relation.to.occurrence))
    });
    let left: Vec<Value> = next.declared.all().map(|entry| entry.content).collect();
    for entry in before {
        if left.contains(&entry.content) {
            continue;
        }
        if let Some(evidence) = entry.content.get("evidence").and_then(Value::as_str)
            && next.evidence_users(evidence) == 0
        {
            next.evidence.remove(evidence);
        }
    }
    Ok(())
}

/// A module or point the agent proposed and nobody accepted, that `end`
/// lies on.
fn proposed_under(file: &LinksFile, end: &End) -> Option<String> {
    for (entry, module) in file.declared.modules.iter().filter_map(|entry| Some((entry, parsed::<Module>(entry)?))) {
        if inside(&end.occurrence, &Declared::module_occurrence(&module)) && review_of(file, entry) != "accepted" {
            return Some(format!("the module {}", module.label));
        }
    }
    for (entry, point) in file.declared.contacts.iter().filter_map(|entry| Some((entry, parsed::<Point>(entry)?))) {
        if point.occurrence == end.occurrence && point.contact == end.contact && review_of(file, entry) != "accepted" {
            return Some(format!("the point {}", point.label));
        }
    }
    None
}

/// The entry that already says what `op` says, if any.
fn same_entry(file: &LinksFile, op: &EditOp) -> Option<EntryRef> {
    let same = |section: Section, matches: &dyn Fn(&Value) -> bool| {
        file.declared
            .list(section)
            .iter()
            .position(|entry| matches(entry))
            .and_then(|index| {
                Some(EntryRef {
                    section,
                    index,
                    content: file.declared.list(section).get(index)?.clone(),
                })
            })
    };
    match op {
        EditOp::AddModule { parent, label, .. } => same(Section::Modules, &|entry| {
            parsed::<Module>(entry).is_some_and(|module| module.parent == *parent && module.label.trim().eq_ignore_ascii_case(label.trim()))
        }),
        EditOp::AddPoint { occurrence, label, .. } => same(Section::Contacts, &|entry| {
            parsed::<Point>(entry).is_some_and(|point| point.occurrence == *occurrence && point.label.trim().eq_ignore_ascii_case(label.trim()))
        }),
        EditOp::Connect { from, to, kind, .. } => same(Section::Relations, &|entry| {
            parsed::<Relation>(entry).is_some_and(|relation| {
                relation.kind == kind.relation()
                    && ((relation.from == *from && relation.to == *to)
                        || (*kind == Kind::Wire && relation.from == *to && relation.to == *from))
            })
        }),
        EditOp::Dispute { owner, relation, .. } => same(Section::Disputes, &|entry| {
            parsed::<Dispute>(entry).is_some_and(|dispute| dispute.relation.owner == *owner && dispute.relation.id == *relation)
        }),
        _ => None,
    }
}

/// One hand edit of the links file, checked against the open design by the
/// rules the engine applies. Saying again what is already there writes
/// nothing; the engineer saying what the agent proposed accepts it.
pub fn apply(file: &LinksFile, op: EditOp, author: &Author, graph: &Graph) -> Result<Applied, String> {
    if let Some(locked) = &file.locked {
        return Err(links_file::Refusal::Locked { file: locked.clone() }.to_string());
    }
    if matches!(author, Author::Agent { .. }) && !op.proposable() {
        return Err("The agent can only propose hand edits; accepting, changing and removing them is the engineer's.".to_owned());
    }
    if let Author::Agent { basis } = author
        && !links_file::plain_label(basis)
    {
        return Err("basis must say what you read that supports the edit, on one line of 1 to 512 bytes.".to_owned());
    }
    let mut next = file.clone();
    let created = |next: LinksFile, id: String| -> Result<Applied, String> {
        within_limits(&next)?;
        Ok(Applied { file: next, id, created: true })
    };
    if op.proposable()
        && let Some(existing) = same_entry(file, &op)
    {
        let id = existing.id().to_owned();
        if author.reviews() && review_of(file, &existing.content) != "accepted" {
            set_review(&mut next, &existing, "accepted")?;
            return created(next, id);
        }
        return Ok(Applied { file: next, id, created: false });
    }
    match op {
        EditOp::AddModule { parent, label, point, planned, intent } => {
            let label = checked_label(&label, "The module name")?;
            let intent = checked_intent(intent)?;
            if !graph.occurrences.contains(&parent) {
                return Err(format!("{parent} is not an occurrence of the open design."));
            }
            let mut taken = graph.slots_under(&parent);
            taken.extend(file.declared.modules().filter(|module| module.parent == parent).map(|module| module.slot));
            let slot = slug(&label, "module", &taken);
            let contacts = match point {
                Some(point) => {
                    let point = checked_label(&point, "The point name")?;
                    vec![ModulePoint {
                        id: slug(&point, "point", &HashSet::new()),
                        label: point,
                        access: Some("exposed".to_owned()),
                        planned: false,
                        intent: None,
                    }]
                }
                None => Vec::new(),
            };
            let id = fresh("m", &next);
            let evidence_id = fresh("ev", &next);
            next.evidence.insert(evidence_id.clone(), evidence(author));
            upgrade_for(&mut next, planned, &intent);
            let module = Module { id: id.clone(), parent, slot, label, contacts, planned, intent, evidence: evidence_id };
            next.declared.modules.push(serde_json::to_value(module).map_err(|error| error.to_string())?);
            created(next, id)
        }
        EditOp::AddPoint { occurrence, label, probe, planned, intent } => {
            let label = checked_label(&label, "The point name")?;
            let intent = checked_intent(intent)?;
            let mut taken = graph
                .contacts
                .get(&occurrence)
                .cloned()
                .ok_or_else(|| format!("{occurrence} is not an occurrence of the open design."))?;
            taken.extend(file.declared.points().filter(|point| point.occurrence == occurrence).map(|point| point.contact));
            let contact = slug(&label, "point", &taken);
            let id = fresh("c", &next);
            let evidence_id = fresh("ev", &next);
            next.evidence.insert(evidence_id.clone(), evidence(author));
            upgrade_for(&mut next, planned, &intent);
            let point = Point {
                id: id.clone(),
                occurrence,
                contact,
                label,
                access: Some(if probe { "exposed" } else { "logical" }.to_owned()),
                planned,
                intent,
                evidence: evidence_id,
            };
            next.declared.contacts.push(serde_json::to_value(point).map_err(|error| error.to_string())?);
            created(next, id)
        }
        EditOp::Connect { from, to, kind, planned, intent } => {
            let intent = checked_intent(intent)?;
            for end in [&from, &to] {
                if !graph.has_contact(end) {
                    return Err(format!("{} has no point {} in the open design.", end.occurrence, end.contact));
                }
                if author.reviews()
                    && let Some(proposal) = proposed_under(file, end)
                {
                    return Err(format!("Accept this proposal first: {proposal} is only proposed by the agent."));
                }
            }
            if from == to {
                return Err("A wire needs two different points.".to_owned());
            }
            let id = fresh("r", &next);
            let evidence_id = fresh("ev", &next);
            next.evidence.insert(evidence_id.clone(), evidence(author));
            upgrade_for(&mut next, planned, &intent);
            let relation = Relation { id: id.clone(), kind: kind.relation().to_owned(), from, to, planned, intent, evidence: evidence_id };
            next.declared.relations.push(serde_json::to_value(relation).map_err(|error| error.to_string())?);
            created(next, id)
        }
        EditOp::Dispute { owner, relation, reason } => {
            let reason = checked_label(&reason, "The reason")?;
            if !graph.recorded.contains(&(owner.clone(), relation.clone())) {
                return Err(format!(
                    "There is no recorded wire {relation} in {owner}. A wire added by hand is removed, not disputed."
                ));
            }
            let id = fresh("d", &next);
            let evidence_id = fresh("ev", &next);
            next.evidence.insert(evidence_id.clone(), evidence(author));
            let dispute = Dispute { id: id.clone(), relation: RelationRef { owner, id: relation }, reason, evidence: evidence_id };
            next.declared.disputes.push(serde_json::to_value(dispute).map_err(|error| error.to_string())?);
            created(next, id)
        }
        EditOp::Accept(which) => {
            let at = resolve(file, &which)?;
            set_review(&mut next, &at, "accepted")?;
            created(next, at.id().to_owned())
        }
        EditOp::Dismiss(which) => {
            let at = resolve(file, &which)?;
            set_review(&mut next, &at, "disputed")?;
            created(next, at.id().to_owned())
        }
        EditOp::Remove(which) => {
            let at = resolve(file, &which)?;
            remove(&mut next, &at)?;
            created(next, at.id().to_owned())
        }
        EditOp::Relabel(which, label) => {
            let label = checked_label(&label, "The name")?;
            let at = resolve(file, &which)?;
            if !matches!(at.section, Section::Modules | Section::Contacts) {
                return Err(format!("{} is not a module or point added by hand.", at.id()));
            }
            if let Some(entry) = next.declared.list_mut(at.section).get_mut(at.index) {
                entry["label"] = json!(label);
            }
            created(next, at.id().to_owned())
        }
        EditOp::SetIntent { element, intent } => {
            let intent = checked_intent(intent)?;
            let target = intent_target(file, graph, &element)?;
            let id = target.at.id().to_owned();
            if set_intent(&mut next, &target, intent)? {
                created(next, id)
            } else {
                Ok(Applied { file: next, id, created: false })
            }
        }
    }
}

/// A hand edit as the pane lists it on a module.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub at: EntryRef,
    pub text: String,
    /// The name of a module or point, which the engineer can change.
    pub label: Option<String>,
    pub review: String,
    /// What the agent read, for a proposal.
    pub basis: Option<String>,
}

impl Listed {
    pub fn id(&self) -> &str {
        self.at.id()
    }
}

/// The hand edits on `instance` or inside it, modules and points first, and
/// every dispute (the pane lists those under the wires they name).
pub fn listed(file: &LinksFile, instance: &str) -> Vec<Listed> {
    file.declared.all().filter_map(|at| listing(file, at, Some(instance))).collect()
}

/// The occurrences a hand edit is about, the one to open first: a module
/// added by hand and the layer it is in, a point's module, both ends of a
/// wire, and the owner of a disputed wire.
pub fn occurrences(at: &EntryRef) -> Vec<String> {
    match at.section {
        Section::Modules => parsed::<Module>(&at.content)
            .map(|module| vec![Declared::module_occurrence(&module), module.parent])
            .unwrap_or_default(),
        Section::Contacts => parsed::<Point>(&at.content).map(|point| vec![point.occurrence]).unwrap_or_default(),
        Section::Relations => parsed::<Relation>(&at.content)
            .map(|relation| vec![relation.from.occurrence, relation.to.occurrence])
            .unwrap_or_default(),
        Section::Disputes => parsed::<Dispute>(&at.content).map(|dispute| vec![dispute.relation.owner]).unwrap_or_default(),
    }
}

/// A hand edit as a row says it, such as `module Pump in root`, or its id
/// when it cannot be read.
pub fn entry_text(file: &LinksFile, at: &EntryRef) -> String {
    listing(file, at.clone(), None).map_or_else(|| at.id().to_owned(), |listed| listed.text)
}

/// Every hand edit of the links file that waits for the engineer's review.
pub fn proposed(file: &LinksFile) -> Vec<Listed> {
    file.declared
        .all()
        .filter_map(|at| listing(file, at, None))
        .filter(|listed| listed.review == "unreviewed")
        .collect()
}

/// A hand edit as a row says it; `None` when it cannot be read, or when
/// `instance` is given and the entry is not on it or inside it.
fn listing(file: &LinksFile, at: EntryRef, instance: Option<&str>) -> Option<Listed> {
    let on = |occurrence: &str| instance.is_none_or(|instance| inside(occurrence, instance));
    let (text, label) = match at.section {
        Section::Modules => {
            let module = parsed::<Module>(&at.content)?;
            if !on(&Declared::module_occurrence(&module)) && instance.is_some_and(|instance| module.parent != instance) {
                return None;
            }
            (format!("module {} in {}", module.label, module.parent), Some(module.label))
        }
        Section::Contacts => {
            let point = parsed::<Point>(&at.content)?;
            if !on(&point.occurrence) {
                return None;
            }
            (format!("point {} on {}", point.label, point.occurrence), Some(point.label))
        }
        Section::Relations => {
            let relation = parsed::<Relation>(&at.content)?;
            if !on(&relation.from.occurrence) && !on(&relation.to.occurrence) {
                return None;
            }
            let what = if relation.kind == "continuity" { "wire" } else { "signal flow" };
            (
                format!(
                    "{what} {} {} to {} {}",
                    relation.from.occurrence, relation.from.contact, relation.to.occurrence, relation.to.contact
                ),
                None,
            )
        }
        Section::Disputes => {
            let dispute = parsed::<Dispute>(&at.content)?;
            (format!("dispute of {} in {}", dispute.relation.id, dispute.relation.owner), None)
        }
    };
    let record = at
        .content
        .get("evidence")
        .and_then(Value::as_str)
        .and_then(|evidence| file.evidence.get(evidence));
    let basis = record
        .filter(|record| record.get("origin").and_then(Value::as_str) == Some("inference"))
        .and_then(|record| record.get("locator"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(Listed { review: review_of(file, &at.content), at, text, label, basis })
}

/// Writes one hand edit into the links file beside `design`, off the UI
/// thread. `seen` is the links file the edit was decided on; the file is
/// written only if it did not change since it was read here, and only
/// inside the project folder `root`.
pub fn edit_beside(
    design: &Path,
    root: &Path,
    op: EditOp,
    author: &Author,
    graph: &Graph,
    seen: Seen,
) -> anyhow::Result<Applied> {
    Ok(edit_beside_written(design, root, op, author, graph, seen)?.applied)
}

/// One hand edit as `edit_beside` wrote it, with the file as it was read
/// before the edit, so the write can become one undoable transaction.
pub struct Written {
    pub applied: Applied,
    pub before: LinksFile,
}

/// `edit_beside`, also answering with the links file it read.
pub fn edit_beside_written(
    design: &Path,
    root: &Path,
    op: EditOp,
    author: &Author,
    graph: &Graph,
    seen: Seen,
) -> anyhow::Result<Written> {
    let path = links_file::links_path(design);
    super::sidecar::ensure_inside(root, design)?;
    super::sidecar::ensure_inside(root, &path)?;
    let loaded = links_file::load(&path);
    if let Some(warning) = loaded.warning {
        anyhow::bail!(warning);
    }
    if let Seen::Digest(seen) = &seen {
        links_file::unchanged_since_seen(loaded.hash.as_deref(), seen.as_deref()).map_err(|_| anyhow::anyhow!(CHANGED))?;
    }
    let mut applied = apply(&loaded.file, op, author, graph).map_err(anyhow::Error::msg)?;
    if applied.created {
        if applied.file.design.is_none() {
            applied.file.design = Some(super::view_file::file_name(design));
        }
        let conflict = match author {
            Author::Engineer | Author::Kept { .. } => links_file::ENGINEER_CONFLICT,
            Author::Agent { .. } => links_file::AGENT_CONFLICT,
        };
        links_file::save_with(&path, &applied.file, loaded.hash.as_deref(), conflict)?;
    }
    Ok(Written { applied, before: loaded.file })
}

/// Records a hand edit the agent proposes, unreviewed, when the design file
/// still has the digest it was planned against.
pub fn propose_beside(
    design: &Path,
    root: &Path,
    design_sha256: &str,
    op: EditOp,
    basis: String,
    graph: &Graph,
) -> anyhow::Result<Value> {
    links_file::design_unchanged(design, design_sha256)?;
    let applied = edit_beside(design, root, op, &Author::Agent { basis }, graph, Seen::Any)?;
    Ok(json!({
        "entry": applied.id,
        "created": applied.created,
        "review": "unreviewed",
        "links_file": super::view_file::file_name(&links_file::links_path(design)),
        "note": "This is a proposal until the engineer accepts it. The picture shows it marked Proposed; queries return it only with exploratory.",
    }))
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    use anyhow::Result;

    /// The projection of TankGuard's controller as the engine draws it.
    pub fn tankguard() -> Result<Assembly> {
        let scene = |id: &str, contacts: &[&str]| {
            let contacts: Vec<Value> = contacts
                .iter()
                .map(|id| json!({"id": id, "label": id, "signal": "", "at": [0, 0, 0]}))
                .collect();
            json!({"id": id, "name": id, "parts": [], "links": [], "contacts": contacts})
        };
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "TankGuard", "basis": "test", "root": "root",
            "instances": [
                {"id": "root", "definition": "tankguard"},
                {"id": "root/controller", "definition": "controller", "parent": "root"},
                {"id": "root/controller/mcu", "definition": "mcu", "parent": "root/controller"},
                {"id": "root/panel", "definition": "panel", "parent": "root"}
            ],
            "scenes": [scene("tankguard", &[]), scene("controller", &["a", "b", "ground"]),
                scene("mcu", &["PC13", "PD11"]), scene("panel", &["a", "b"])],
            "connections": [
                {"endpoints": [{"instance": "root/controller", "contact": "b"}, {"instance": "root/panel", "contact": "b"}],
                 "provenance": {"occurrence": "root", "relation": "panel_b", "evidence_id": "design"}}
            ]
        }))?)?)
    }

    #[cfg(test)]
    fn file() -> LinksFile {
        LinksFile::default()
    }

    #[cfg(test)]
    fn applied(file: &LinksFile, op: EditOp, author: &Author, graph: &Graph) -> Result<Applied> {
        apply(file, op, author, graph).map_err(anyhow::Error::msg)
    }

    #[cfg(test)]
    fn end(occurrence: &str, contact: &str) -> End {
        End { occurrence: occurrence.into(), contact: contact.into() }
    }

    /// The graph after the engine drew `occurrence` with `contacts`.
    #[cfg(test)]
    fn drawn(graph: &mut Graph, occurrence: &str, contacts: &[&str]) {
        graph.occurrences.insert(occurrence.into());
        graph.contacts.insert(occurrence.into(), contacts.iter().map(|contact| (*contact).to_owned()).collect());
    }

    #[cfg(test)]
    fn at(file: &LinksFile, id: &str) -> Result<Which> {
        Ok(Which::At(file.declared.by_id(id).map_err(anyhow::Error::msg)?))
    }

    #[test]
    fn a_module_point_and_wire_by_the_engineer_are_accepted_declarations() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let module = applied(
            &file(),
            EditOp::AddModule { parent: "root/controller".into(), label: "Second buzzer".into(), point: Some("in".into()), planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        let added = module.file.declared.modules().next().ok_or_else(|| anyhow::anyhow!("no module"))?;
        assert_eq!((added.slot.as_str(), added.label.as_str()), ("second-buzzer", "Second buzzer"));
        assert!(added.id.starts_with("m-") && plain_id(&added.id));
        assert_eq!(added.contacts[0].id, "in");
        let record = &module.file.evidence[&added.evidence];
        assert_eq!((record["origin"].as_str(), record["review"].as_str()), (Some("declaration"), Some("accepted")));
        let wire = applied(
            &module.file,
            EditOp::Connect { from: end("root/controller/mcu", "PC13"), to: end("root/controller", "ground"), kind: Kind::Wire, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        assert!(wire.id.starts_with("r-"));
        let again = applied(
            &wire.file,
            EditOp::Connect { from: end("root/controller", "ground"), to: end("root/controller/mcu", "PC13"), kind: Kind::Wire, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        assert_eq!((again.id.as_str(), again.created), (wire.id.as_str(), false), "a wire either way round is kept once");
        Ok(())
    }

    #[test]
    fn edits_are_checked_by_the_engines_rules_before_they_are_written() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let refused = |op: EditOp| apply(&file(), op, &Author::Engineer, &graph).err().unwrap_or_default();
        assert!(refused(EditOp::AddModule { parent: "root/nowhere".into(), label: "X".into(), point: None, planned: false, intent: None }).contains("not an occurrence"));
        assert!(refused(EditOp::AddModule { parent: "root".into(), label: " ".into(), point: None, planned: false, intent: None }).contains("plain text"));
        assert!(refused(EditOp::AddPoint { occurrence: "root/panel".into(), label: "a\nb".into(), probe: false, planned: false, intent: None }).contains("plain text"));
        assert!(refused(EditOp::Connect { from: end("root/panel", "zz"), to: end("root/panel", "a"), kind: Kind::Wire, planned: false, intent: None }).contains("no point zz"));
        assert!(refused(EditOp::Connect { from: end("root/panel", "a"), to: end("root/panel", "a"), kind: Kind::Wire, planned: false, intent: None }).contains("two different"));
        assert!(refused(EditOp::Dispute { owner: "root".into(), relation: "nope".into(), reason: "x".into() }).contains("no recorded wire"));
        assert!(refused(EditOp::Remove(Which::Id("m-000000".into()))).contains("no hand edit"));
        let named = applied(
            &file(),
            EditOp::AddModule { parent: "root".into(), label: "Panel".into(), point: None, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        assert_eq!(named.file.declared.modules().next().map(|m| m.slot), Some("panel-2".to_owned()), "ids stay unique");
        Ok(())
    }

    #[test]
    fn the_agent_only_proposes_and_a_proposal_is_reviewed_by_the_engineer() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let agent = Author::Agent { basis: "demo.md line 40".into() };
        let proposed = applied(
            &file(),
            EditOp::AddPoint { occurrence: "root/controller/mcu".into(), label: "PA5 spare".into(), probe: true, planned: false, intent: None },
            &agent,
            &graph,
        )?;
        let point = proposed.file.declared.points().next().ok_or_else(|| anyhow::anyhow!("no point"))?;
        assert_eq!((point.contact.as_str(), point.access.as_deref()), ("pa5-spare", Some("exposed")));
        let record = &proposed.file.evidence[&point.evidence];
        assert_eq!((record["origin"].as_str(), record["review"].as_str()), (Some("inference"), Some("unreviewed")));
        let which = at(&proposed.file, &proposed.id)?;
        for op in [EditOp::Accept(which.clone()), EditOp::Remove(which.clone()), EditOp::Relabel(which.clone(), "x".into())] {
            assert!(apply(&proposed.file, op, &agent, &graph).is_err(), "the agent cannot review or change entries");
        }
        assert!(apply(&file(), EditOp::AddPoint { occurrence: "root/panel".into(), label: "x".into(), probe: false, planned: false, intent: None }, &Author::Agent { basis: " ".into() }, &graph).is_err());
        let listed = listed(&proposed.file, "root/controller");
        assert_eq!((listed[0].review.as_str(), listed[0].basis.as_deref()), ("unreviewed", Some("demo.md line 40")));
        let accepted = applied(&proposed.file, EditOp::Accept(which.clone()), &Author::Engineer, &graph)?;
        assert_eq!(super::listed(&accepted.file, "root/controller")[0].review, "accepted");
        let dismissed = applied(&proposed.file, EditOp::Dismiss(which), &Author::Engineer, &graph)?;
        assert_eq!(super::listed(&dismissed.file, "root/controller")[0].review, "disputed");
        Ok(())
    }

    #[test]
    fn a_proposed_dispute_is_accepted_or_dismissed_and_a_dispute_is_restored_by_removing_it() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let proposed = applied(
            &file(),
            EditOp::Dispute { owner: "root".into(), relation: "panel_b".into(), reason: "Not fitted".into() },
            &Author::Agent { basis: "build notes".into() },
            &graph,
        )?;
        assert!(proposed.id.starts_with("d-"));
        let which = at(&proposed.file, &proposed.id)?;
        let accepted = applied(&proposed.file, EditOp::Accept(which.clone()), &Author::Engineer, &graph)?;
        assert_eq!(super::listed(&accepted.file, "root")[0].review, "accepted");
        let dismissed = applied(&proposed.file, EditOp::Dismiss(which), &Author::Engineer, &graph)?;
        assert_eq!(super::listed(&dismissed.file, "root")[0].review, "disputed");
        let restored = applied(&accepted.file, EditOp::Remove(at(&accepted.file, &proposed.id)?), &Author::Engineer, &graph)?;
        assert!(restored.file.declared.is_empty());
        assert!(restored.file.evidence.is_empty(), "the evidence nothing cites goes with it");
        Ok(())
    }

    #[test]
    fn removing_a_module_takes_everything_added_inside_it_however_deep() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let horn = applied(&file(), EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()), planned: false, intent: None }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn", &["in"]);
        let inner = applied(&horn.file, EditOp::AddModule { parent: "root/horn".into(), label: "Coil".into(), point: None, planned: false, intent: None }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn/coil", &[]);
        let deeper = applied(&inner.file, EditOp::AddModule { parent: "root/horn/coil".into(), label: "Wire".into(), point: None, planned: false, intent: None }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn/coil/wire", &[]);
        let point = applied(&deeper.file, EditOp::AddPoint { occurrence: "root/horn/coil/wire".into(), label: "tap".into(), probe: false, planned: false, intent: None }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn/coil/wire", &["tap"]);
        let wired = applied(
            &point.file,
            EditOp::Connect { from: end("root/horn/coil/wire", "tap"), to: end("root/panel", "a"), kind: Kind::Flow, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        let other = applied(&wired.file, EditOp::AddPoint { occurrence: "root/panel".into(), label: "spare".into(), probe: false, planned: false, intent: None }, &Author::Engineer, &graph)?;
        let removed = applied(&other.file, EditOp::Remove(at(&other.file, &horn.id)?), &Author::Engineer, &graph)?;
        assert!(removed.file.declared.modules.is_empty(), "the nested modules went too");
        assert_eq!(removed.file.declared.contacts.len(), 1, "only the point on another module is left");
        assert!(removed.file.declared.relations.is_empty());
        assert_eq!(removed.file.evidence.len(), 1);
        Ok(())
    }

    #[test]
    fn removing_a_duplicate_module_leaves_the_original_and_what_is_inside_it() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let file: LinksFile = serde_json::from_value(serde_json::json!({
            "schema": links_file::SCHEMA,
            "declared": {
                "modules": [
                    {"id": "m-1", "parent": "root", "slot": "horn", "label": "Horn", "evidence": "ev-1"},
                    {"id": "m-2", "parent": "root", "slot": "horn", "label": "Horn copy", "evidence": "ev-2"}
                ],
                "contacts": [{"id": "c-1", "occurrence": "root/horn", "contact": "in", "label": "in", "evidence": "ev-1"}]
            },
            "evidence": {
                "ev-1": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio"},
                "ev-2": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio"}
            }
        }))?;
        let duplicate = EntryRef { section: Section::Modules, index: 1, content: file.declared.modules[1].clone() };
        let removed = applied(&file, EditOp::Remove(Which::At(duplicate)), &Author::Engineer, &graph)?;
        assert_eq!(removed.file.declared.modules.len(), 1);
        assert_eq!(removed.file.declared.modules[0]["id"], "m-1");
        assert_eq!(removed.file.declared.contacts.len(), 1, "the point inside the original stays");
        assert!(removed.file.evidence.contains_key("ev-1") && !removed.file.evidence.contains_key("ev-2"));
        Ok(())
    }

    #[test]
    fn remove_acts_on_the_exact_entry_shown_never_on_another_with_the_same_id() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let valid = applied(&file(), EditOp::AddPoint { occurrence: "root/panel".into(), label: "spare".into(), probe: false, planned: false, intent: None }, &Author::Engineer, &graph)?;
        let mut twice = valid.file.clone();
        let mut invalid = twice.declared.contacts[0].clone();
        invalid["occurrence"] = json!("root/nowhere");
        twice.declared.contacts.push(invalid.clone());
        assert!(twice.declared.by_id(&valid.id).is_err(), "an id two entries share is refused");
        let shown = EntryRef { section: Section::Contacts, index: 1, content: invalid };
        let removed = applied(&twice, EditOp::Remove(Which::At(shown.clone())), &Author::Engineer, &graph)?;
        assert_eq!(removed.file.declared.contacts, valid.file.declared.contacts, "the valid original stays");
        // Shown before the file changed: refused, nothing removed.
        assert!(apply(&valid.file, EditOp::Remove(Which::At(shown)), &Author::Engineer, &graph).is_err_and(|refusal| refusal.contains("changed")));
        Ok(())
    }

    #[test]
    fn unknown_nested_fields_of_hand_edits_survive_an_unrelated_write() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let written = json!({
            "schema": "bkpt.system-links.v1",
            "declared": {
                "relations": [{"note": "first", "id": "r-keep", "kind": "continuity",
                    "from": {"occurrence": "root/controller", "contact": "a", "pin": "A1"},
                    "to": {"occurrence": "root/panel", "contact": "a", "future": {"x": 1}}, "evidence": "e1"}],
                "disputes": [{"id": "d-keep", "relation": {"owner": "root", "id": "panel_b", "rev": "2"}, "reason": "cut", "evidence": "e1"}],
                "notes": "kept"
            },
            "evidence": {"e1": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "x"}}
        });
        let parsed = links_file::parse(&serde_json::to_vec(&written)?).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let added = applied(&parsed, EditOp::AddPoint { occurrence: "root/panel".into(), label: "spare".into(), probe: false, planned: false, intent: None }, &Author::Engineer, &graph)?;
        let bytes = links_file::to_bytes(&added.file)?;
        let reread: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(reread["declared"]["relations"], written["declared"]["relations"]);
        assert_eq!(reread["declared"]["disputes"], written["declared"]["disputes"]);
        assert_eq!(reread["declared"]["notes"], "kept");
        let first = serde_json::to_string(&written["declared"]["relations"][0])?;
        assert_eq!(serde_json::to_string(&reread["declared"]["relations"][0])?, first, "the same bytes, key order included");
        Ok(())
    }

    #[test]
    fn a_wire_to_a_point_that_is_only_proposed_waits_for_its_acceptance() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let proposed = applied(&file(), EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()), planned: false, intent: None }, &Author::Agent { basis: "notes".into() }, &graph)?;
        drawn(&mut graph, "root/horn", &["in"]);
        let wire = EditOp::Connect { from: end("root/horn", "in"), to: end("root/panel", "a"), kind: Kind::Wire, planned: false, intent: None };
        let refused = apply(&proposed.file, wire.clone(), &Author::Engineer, &graph).err().unwrap_or_default();
        assert!(refused.contains("Accept this proposal first") && refused.contains("Horn"), "{refused}");
        let accepted = applied(&proposed.file, EditOp::Accept(at(&proposed.file, &proposed.id)?), &Author::Engineer, &graph)?;
        assert!(applied(&accepted.file, wire, &Author::Engineer, &graph)?.created);
        Ok(())
    }

    #[test]
    fn a_signal_flow_has_a_direction_and_declaring_a_proposal_accepts_it() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let flow = |from: End, to: End| EditOp::Connect { from, to, kind: Kind::Flow, planned: false, intent: None };
        let out = applied(&file(), flow(end("root/controller/mcu", "PC13"), end("root/panel", "a")), &Author::Engineer, &graph)?;
        let back = applied(&out.file, flow(end("root/panel", "a"), end("root/controller/mcu", "PC13")), &Author::Engineer, &graph)?;
        assert!(back.created && back.id != out.id, "B to A is another edit than A to B");
        let proposed = applied(&file(), flow(end("root/panel", "a"), end("root/panel", "b")), &Author::Agent { basis: "notes".into() }, &graph)?;
        let declared = applied(&proposed.file, flow(end("root/panel", "a"), end("root/panel", "b")), &Author::Engineer, &graph)?;
        assert_eq!((declared.id.as_str(), declared.created), (proposed.id.as_str(), true));
        assert_eq!(super::listed(&declared.file, "root/panel")[0].review, "accepted");
        assert_eq!(declared.file.declared.relations.len(), 1, "no duplicate");
        Ok(())
    }

    #[test]
    fn a_session_adds_a_module_its_point_and_a_wire_to_it() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let module = applied(
            &file(),
            EditOp::AddModule { parent: "root/controller".into(), label: "Second buzzer".into(), point: None, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        let occurrence = "root/controller/second-buzzer";
        drawn(&mut graph, occurrence, &[]);
        let point = applied(
            &module.file,
            EditOp::AddPoint { occurrence: occurrence.into(), label: "in".into(), probe: true, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        drawn(&mut graph, occurrence, &["in"]);
        let wire = applied(
            &point.file,
            EditOp::Connect { from: end("root/controller/mcu", "PC13"), to: end(occurrence, "in"), kind: Kind::Wire, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        let mut written = wire.file;
        written.design = Some("tankguard.system.json".into());
        let text = String::from_utf8(links_file::to_bytes(&written)?)?;
        let value: Value = serde_json::from_str(&text)?;
        let declared = &value["declared"];
        assert_eq!(declared["modules"][0]["slot"], "second-buzzer");
        assert_eq!(declared["modules"][0]["parent"], "root/controller");
        assert_eq!(declared["contacts"][0]["occurrence"], occurrence);
        assert_eq!(declared["contacts"][0]["contact"], "in");
        assert_eq!(declared["relations"][0]["from"], json!({"occurrence": "root/controller/mcu", "contact": "PC13"}));
        assert_eq!(declared["relations"][0]["to"], json!({"occurrence": occurrence, "contact": "in"}));
        assert_eq!(declared["relations"][0]["kind"], "continuity");
        let evidence = value["evidence"].as_object().ok_or_else(|| anyhow::anyhow!("no evidence"))?;
        assert_eq!(evidence.len(), 3, "one record per hand edit");
        assert!(evidence.values().all(|record| record["origin"] == "declaration" && record["review"] == "accepted"));
        Ok(())
    }

    #[test]
    fn badges_come_from_the_provenance_the_engine_projects() {
        assert_eq!(badge(&json!({"occurrence": "root", "relation": "panel_b"})), None);
        assert_eq!(badge(&json!({"declared": true, "origin": "declaration", "review": "accepted"})), Some(Badge::Declared));
        assert_eq!(badge(&json!({"declared": true, "origin": "inference", "review": "unreviewed"})), Some(Badge::Proposed));
        let differs = badge(&json!({"declared": true, "review": "accepted",
            "conflict": {"kind": "joins_separate_nets", "sources": ["board.kicad_sch", {"source": "net.csv"}]}}));
        assert_eq!(differs, Some(Badge::Differs("board.kicad_sch, net.csv".into())));
        assert_eq!(differs.map(|badge| badge.label()).as_deref(), Some("Differs from board.kicad_sch"));
        assert_eq!(Badge::strongest(Some(Badge::Declared), Some(Badge::Proposed)), Some(Badge::Proposed));
        assert_eq!(Badge::strongest(Some(Badge::Differs(String::new())), Some(Badge::Proposed)).map(|b| b.label()).as_deref(), Some("Differs from a source"));
    }

    #[test]
    fn a_ghost_is_suggested_and_not_part_of_the_graph_an_edit_is_checked_against() -> Result<()> {
        let ghost = json!({"declared": true, "draft": true, "planned": true, "review": "unreviewed", "ref": "m"});
        assert_eq!(badge(&ghost), Some(Badge::Suggested));
        assert_eq!(badge(&json!({"declared": true, "planned": true, "review": "accepted"})), Some(Badge::Planned));
        let assembly = crate::model::Assembly::parse(crate::model::tests::EDIT_MODE_PROJECTION.as_bytes())?;
        let graph = Graph::of(&assembly);
        assert!(graph.has_occurrence("root/a/b"), "a planned module is part of the design");
        assert!(!graph.has_occurrence("root/a/c"), "a ghost is not");
        assert!(graph.has_point("root/a", "y") && !graph.has_point("root/a/c", "z"));
        Ok(())
    }

    #[test]
    fn an_overlay_the_engine_could_not_fully_apply_is_said_with_its_text() {
        assert_eq!(overlay_note(&json!({"state": "applied", "modules": 1})), None);
        assert_eq!(overlay_note(&json!({"state": "none"})), None);
        assert_eq!(
            overlay_note(&json!({"state": "invalid", "error": "links: declared: invalid type"})),
            Some(("Hand edits not applied".into(), "links: declared: invalid type".into()))
        );
        let partial = json!({"state": "partial", "errors_total": 1, "omitted_total": 2,
            "errors": [{"id": "r-bad", "kind": "declared_relation", "error": "unknown endpoint root/controller/mcu NOPE"}]});
        assert_eq!(
            overlay_note(&partial),
            Some(("1 hand edits not applied, 2 not drawn".into(), "r-bad: unknown endpoint root/controller/mcu NOPE".into()))
        );
        assert_eq!(overlay_errors(&partial), [("r-bad".to_owned(), "unknown endpoint root/controller/mcu NOPE".to_owned())]);
        // A minimal report, from the size limit alone: nothing failed.
        let limited = json!({"state": "partial", "omitted_total": 3});
        assert_eq!(overlay_note(&limited), Some(("3 hand edits not drawn".into(), String::new())));
        assert!(overlay_errors(&limited).is_empty());
        assert_eq!(overlay_note(&json!({"state": "partial"})), None);
    }

    #[test]
    fn each_dispute_of_a_recorded_wire_has_its_own_restore() {
        let single = json!({"dispute": "d-panel", "reason": "Not fitted", "review": "accepted", "conflict": null});
        assert_eq!(disputes_of(&single), [("d-panel".to_owned(), "Not fitted".to_owned(), Some(Badge::Declared))]);
        let several = json!({"relation": "panel_b", "conflict": null, "disputes": [
            {"id": "d-1", "reason": "Not fitted", "review": "accepted"},
            {"id": "d-2", "reason": "Cut on rev B", "review": "unreviewed"}]});
        let found = disputes_of(&several);
        assert_eq!(found.len(), 2);
        assert_eq!((found[1].0.as_str(), found[1].2.clone()), ("d-2", Some(Badge::Proposed)));
    }

    #[test]
    fn a_module_added_by_hand_is_found_by_its_projected_definition() {
        assert_eq!(module_entry("declared.m-buzzer2@1"), Some("m-buzzer2"));
        assert_eq!(module_entry("declared.m-buzzer2@1#root/controller/buzzer2"), Some("m-buzzer2"));
        assert_eq!(module_entry("controller@1#root/controller"), None);
    }

    #[test]
    fn readable_unique_ids_from_names() {
        let taken = HashSet::from(["second-buzzer".to_owned()]);
        assert_eq!(slug("Second buzzer", "module", &taken), "second-buzzer-2");
        assert_eq!(slug("  RS-485 (A)!", "point", &HashSet::new()), "rs-485-a");
        assert_eq!(slug("µ", "point", &HashSet::new()), "point");
        assert!(plain_id("m-1a2b3c") && !plain_id("a b") && !plain_id(""));
    }

    #[test]
    fn a_links_file_stays_v1_until_an_edit_stores_planned_or_intent_and_then_stays_v2() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let built = applied(
            &file(),
            EditOp::AddPoint { occurrence: "root/panel".into(), label: "spare".into(), probe: false, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        assert_eq!(built.file.schema, links_file::SCHEMA, "a built element without intent is links v1");
        let planned = applied(
            &built.file,
            EditOp::AddModule {
                parent: "root".into(),
                label: "Horn".into(),
                point: None,
                planned: true,
                intent: Some("Sounds the alarm.\nLoud enough for the pump room.".into()),
            },
            &Author::Engineer,
            &graph,
        )?;
        assert_eq!(planned.file.schema, links_file::SCHEMA_V2);
        let module = planned.file.declared.modules().next().ok_or_else(|| anyhow::anyhow!("no module"))?;
        assert!(module.planned);
        assert_eq!(module.intent.as_deref(), Some("Sounds the alarm.\nLoud enough for the pump room."));
        let bytes = links_file::to_bytes(&planned.file)?;
        let reread = links_file::parse(&bytes).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!(reread.schema, links_file::SCHEMA_V2, "a v2 file is read as v2");
        let removed = applied(&reread, EditOp::Remove(Which::Id(planned.id.clone())), &Author::Engineer, &graph)?;
        assert_eq!(removed.file.schema, links_file::SCHEMA_V2, "never downgraded");
        let point: Value = serde_json::to_value(&built.file.declared.contacts[0])?;
        assert!(point.get("planned").is_none() && point.get("intent").is_none());
        Ok(())
    }

    #[test]
    fn intent_follows_the_engines_limits() {
        assert!(links_file::checked_intent("Drives the pump.\r\nTwice a second.").is_ok());
        assert!(links_file::checked_intent(&"x".repeat(4096)).is_ok());
        for refused in ["", "  \n ", "tab\there", "bell\u{7}", "\u{202E}reversed"] {
            assert!(links_file::checked_intent(refused).is_err_and(|refusal| refusal.contains("1 to 4096 bytes")), "{refused:?}");
        }
        assert!(links_file::checked_intent(&"x".repeat(4097)).is_err());
        let graph = Graph::default();
        let refused = apply(
            &file(),
            EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: None, planned: true, intent: Some(" ".into()) },
            &Author::Engineer,
            &graph,
        );
        assert!(refused.is_err_and(|refusal| refusal.contains("intent must be")));
    }

    #[test]
    fn intent_line_breaks_are_stored_as_line_feeds() {
        assert_eq!(links_file::checked_intent("One.\r\nTwo.\rThree.\nFour.").ok().as_deref(), Some("One.\nTwo.\nThree.\nFour."));
        assert!(links_file::checked_intent("\r\n\r").is_err(), "line breaks alone are blank");
    }

    #[test]
    fn intent_is_set_and_cleared_on_hand_edits_and_refused_on_recorded_elements() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let module = applied(
            &file(),
            EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()), planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        graph.add_drawn("root/horn", Some("in"));
        let wire = applied(
            &module.file,
            EditOp::Connect { from: end("root/horn", "in"), to: end("root/panel", "a"), kind: Kind::Wire, planned: true, intent: None },
            &Author::Engineer,
            &graph,
        )?;
        let element = |occurrence: &str, contact: Option<&str>, relation: Option<&str>| Element {
            occurrence: occurrence.into(),
            contact: contact.map(str::to_owned),
            relation: relation.map(str::to_owned),
        };
        let set = |file: &LinksFile, element: Element, intent: Option<&str>| {
            apply(file, EditOp::SetIntent { element, intent: intent.map(str::to_owned) }, &Author::Engineer, &graph)
        };
        let on_module = set(&wire.file, element("root/horn", None, None), Some("Sounds.")).map_err(anyhow::Error::msg)?;
        assert_eq!(on_module.file.declared.modules[0]["intent"], "Sounds.");
        assert_eq!(on_module.file.evidence, wire.file.evidence, "the review stays as it was");
        let on_point = set(&on_module.file, element("root/horn", Some("in"), None), Some("Logic level.")).map_err(anyhow::Error::msg)?;
        assert_eq!(on_point.file.declared.modules[0]["contacts"][0]["intent"], "Logic level.");
        let on_wire = set(&on_point.file, element("root", None, Some(&wire.id)), Some("Drives the horn.")).map_err(anyhow::Error::msg)?;
        assert_eq!(on_wire.file.declared.relations[0]["intent"], "Drives the horn.");
        assert!(!set(&on_wire.file, element("root", None, Some(&wire.id)), Some("Drives the horn.")).map_err(anyhow::Error::msg)?.created);
        let cleared = set(&on_wire.file, element("root/horn", None, None), None).map_err(anyhow::Error::msg)?;
        assert!(cleared.file.declared.modules[0].get("intent").is_none());
        for recorded in [element("root/panel", None, None), element("root/panel", Some("a"), None), element("root", None, Some("panel_b"))] {
            let refusal = set(&on_wire.file, recorded, Some("x")).err().unwrap_or_default();
            assert!(refusal.contains("recorded in the design file"), "{refusal}");
        }
        assert!(set(&on_wire.file, element("root/nowhere", None, None), Some("x")).is_err_and(|refusal| refusal.contains("has no module")));
        Ok(())
    }
}