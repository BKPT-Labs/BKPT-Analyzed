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
pub(super) struct Declared {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) modules: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) contacts: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) relations: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) disputes: Vec<Value>,
    #[serde(flatten)]
    pub(super) rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Module {
    pub(super) id: String,
    pub(super) parent: String,
    pub(super) slot: String,
    pub(super) label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) contacts: Vec<ModulePoint>,
    pub(super) evidence: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct ModulePoint {
    pub(super) id: String,
    pub(super) label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) access: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Point {
    pub(super) id: String,
    pub(super) occurrence: String,
    pub(super) contact: String,
    pub(super) label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) access: Option<String>,
    pub(super) evidence: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub(crate) struct End {
    pub(super) occurrence: String,
    pub(super) contact: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Relation {
    pub(super) id: String,
    pub(super) kind: String,
    pub(super) from: End,
    pub(super) to: End,
    pub(super) evidence: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub(super) struct RelationRef {
    pub(super) owner: String,
    pub(super) id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Dispute {
    pub(super) id: String,
    pub(super) relation: RelationRef,
    pub(super) reason: String,
    pub(super) evidence: String,
}

/// The four lists of hand edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Modules,
    Contacts,
    Relations,
    Disputes,
}

const SECTIONS: [Section; 4] = [Section::Modules, Section::Contacts, Section::Relations, Section::Disputes];

/// The exact entry an engineer saw: where it was and what it said. An edit
/// of it is refused when the file no longer has that entry there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EntryRef {
    pub(super) section: Section,
    pub(super) index: usize,
    pub(super) content: Value,
}

impl EntryRef {
    pub(super) fn id(&self) -> &str {
        self.content.get("id").and_then(Value::as_str).unwrap_or_default()
    }
}

fn parsed<T: serde::de::DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

impl Declared {
    pub(super) fn is_empty(&self) -> bool {
        self.modules.is_empty()
            && self.contacts.is_empty()
            && self.relations.is_empty()
            && self.disputes.is_empty()
            && self.rest.is_empty()
    }

    pub(super) fn list(&self, section: Section) -> &Vec<Value> {
        match section {
            Section::Modules => &self.modules,
            Section::Contacts => &self.contacts,
            Section::Relations => &self.relations,
            Section::Disputes => &self.disputes,
        }
    }

    pub(super) fn list_mut(&mut self, section: Section) -> &mut Vec<Value> {
        match section {
            Section::Modules => &mut self.modules,
            Section::Contacts => &mut self.contacts,
            Section::Relations => &mut self.relations,
            Section::Disputes => &mut self.disputes,
        }
    }

    /// Every entry, readable or not, where it is.
    fn all(&self) -> impl Iterator<Item = EntryRef> + '_ {
        SECTIONS.into_iter().flat_map(move |section| {
            self.list(section).iter().enumerate().map(move |(index, content)| EntryRef {
                section,
                index,
                content: content.clone(),
            })
        })
    }

    pub(super) fn modules(&self) -> impl Iterator<Item = Module> + '_ {
        self.modules.iter().filter_map(parsed)
    }

    fn points(&self) -> impl Iterator<Item = Point> + '_ {
        self.contacts.iter().filter_map(parsed)
    }

    /// How many entries cite `evidence`.
    pub(super) fn citing(&self, evidence: &str) -> usize {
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
    pub(super) fn by_id(&self, id: &str) -> Result<EntryRef, String> {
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
    pub(super) fn module_occurrence(module: &Module) -> String {
        format!("{}/{}", module.parent, module.slot)
    }
}

/// What the engineer is told when the engine could not apply every hand
/// edit: a short line and the engine's own text. `None` when it applied
/// them all, or there were none.
pub(super) fn overlay_note(overlay: &Value) -> Option<(String, String)> {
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
pub(super) fn overlay_errors(overlay: &Value) -> Vec<(String, String)> {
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
pub(super) fn disputes_of(disputed: &Value) -> Vec<(String, String, Option<Badge>)> {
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
pub(super) fn module_entry(definition: &str) -> Option<&str> {
    let rest = definition.strip_prefix("declared.")?;
    rest.split(['@', '#']).next().filter(|id| plain_id(id))
}

/// What the picture and the pane say about where a claim came from. A claim
/// taken from a source file has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Badge {
    /// Added by a person; there is no source to check it against.
    Declared,
    /// Added by the agent and waiting for a person.
    Proposed,
    /// A documented source flow shown under the exploratory projection policy.
    UnreviewedFlow,
    /// A hand edit that a source file contradicts, with the sources.
    Differs(String),
}

impl Badge {
    pub(super) fn label(&self) -> String {
        match self {
            Self::Declared => "Declared".to_owned(),
            Self::Proposed => "Proposed".to_owned(),
            Self::UnreviewedFlow => "Unreviewed flow".to_owned(),
            Self::Differs(sources) if sources.is_empty() => "Differs from a source".to_owned(),
            Self::Differs(sources) => format!("Differs from {}", sources.split(", ").next().unwrap_or(sources)),
        }
    }

    /// The badge as one letter, when the name beside it needs the room.
    pub(super) fn short(&self) -> &'static str {
        match self {
            Self::Declared => "D",
            Self::Proposed => "P",
            Self::UnreviewedFlow => "U",
            Self::Differs(_) => "!",
        }
    }

    pub(super) fn tip(&self) -> String {
        match self {
            Self::Declared => "Added by hand. No source file to check it against.".to_owned(),
            Self::Proposed => "Proposed by the agent. Accept or Dismiss it in the detail pane.".to_owned(),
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
            Self::Declared => 1,
            Self::UnreviewedFlow => 2,
            Self::Proposed => 3,
            Self::Differs(_) => 4,
        }
    }

    pub(super) fn strongest(first: Option<Badge>, second: Option<Badge>) -> Option<Badge> {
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

pub(super) fn unreviewed_source_flow(provenance: &Value) -> bool {
    provenance["source_preview"] == true
        && provenance["kind"] == "functional_transfer"
        && provenance["review"] == "unreviewed"
}

/// The badge of a claim from its provenance as the engine projects it.
pub(super) fn badge(provenance: &Value) -> Option<Badge> {
    if let Some(conflict) = provenance.get("conflict").filter(|conflict| conflict.is_object()) {
        return Some(Badge::Differs(sources(conflict)));
    }
    if unreviewed_source_flow(provenance) {
        return Some(Badge::UnreviewedFlow);
    }
    if provenance.get("declared").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(match provenance.get("review").and_then(Value::as_str) {
        Some("accepted") | None => Badge::Declared,
        Some(_) => Badge::Proposed,
    })
}

/// A wire, or a signal that flows one way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Kind {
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

    pub(super) fn parse(text: &str) -> Option<Self> {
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
pub(crate) enum Which {
    At(EntryRef),
    Id(String),
}

/// One hand edit.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EditOp {
    /// A module in `parent`, with an optional first point.
    AddModule { parent: String, label: String, point: Option<String> },
    /// A point on one occurrence; `probe` when a lead can sit on it.
    AddPoint { occurrence: String, label: String, probe: bool },
    /// A wire, or a signal that flows from `from` to `to`.
    Connect { from: End, to: End, kind: Kind },
    /// A recorded wire, named by its owner and id, is not there.
    Dispute { owner: String, relation: String, reason: String },
    Accept(Which),
    Dismiss(Which),
    Remove(Which),
    Relabel(Which, String),
}

impl EditOp {
    /// The edits the agent may propose. Everything else is the engineer's.
    pub(super) fn proposable(&self) -> bool {
        matches!(self, Self::AddModule { .. } | Self::AddPoint { .. } | Self::Connect { .. } | Self::Dispute { .. })
    }
}

/// Who makes an edit.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Author {
    /// Accepted at once.
    Engineer,
    /// Unreviewed until the engineer accepts it; `basis` is what it read.
    Agent { basis: String },
}

/// What the edit must find on disk before it is written: anything, or the
/// links file with the digest the engineer's view was drawn from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Seen {
    Any,
    Digest(Option<String>),
}

/// What the open design has, for checking an edit before it is written by
/// the rules the engine applies.
#[derive(Clone, Debug, Default)]
pub(crate) struct Graph {
    occurrences: HashSet<String>,
    contacts: HashMap<String, HashSet<String>>,
    /// Recorded relations, by owner and id, a dispute can name.
    recorded: HashSet<(String, String)>,
}

impl Graph {
    pub(super) fn of(assembly: &Assembly) -> Self {
        let mut graph = Self::default();
        for instance in &assembly.instances {
            graph.occurrences.insert(instance.id.clone());
            let contacts = assembly
                .scene(&instance.id)
                .map(|scene| scene.contacts.iter().map(|contact| contact.id.clone()).collect())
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

    pub(super) fn has_occurrence(&self, occurrence: &str) -> bool {
        self.occurrences.contains(occurrence)
    }

    pub(super) fn has_point(&self, occurrence: &str, contact: &str) -> bool {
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
pub(super) fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
}

/// A readable id from a name, unique among `taken`: `Second buzzer` is
/// `second-buzzer`, then `second-buzzer-2`.
pub(super) fn slug(name: &str, fallback: &str, taken: &HashSet<String>) -> String {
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
    }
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
pub(super) fn review_of(file: &LinksFile, entry: &Value) -> String {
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
pub(super) fn resolve(file: &LinksFile, which: &Which) -> Result<EntryRef, String> {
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

fn inside(occurrence: &str, instance: &str) -> bool {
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
        EditOp::Connect { from, to, kind } => same(Section::Relations, &|entry| {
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
pub(super) fn apply(file: &LinksFile, op: EditOp, author: &Author, graph: &Graph) -> Result<Applied, String> {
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
        if *author == Author::Engineer && review_of(file, &existing.content) != "accepted" {
            set_review(&mut next, &existing, "accepted")?;
            return created(next, id);
        }
        return Ok(Applied { file: next, id, created: false });
    }
    match op {
        EditOp::AddModule { parent, label, point } => {
            let label = checked_label(&label, "The module name")?;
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
                    }]
                }
                None => Vec::new(),
            };
            let id = fresh("m", &next);
            let evidence_id = fresh("ev", &next);
            next.evidence.insert(evidence_id.clone(), evidence(author));
            let module = Module { id: id.clone(), parent, slot, label, contacts, evidence: evidence_id };
            next.declared.modules.push(serde_json::to_value(module).map_err(|error| error.to_string())?);
            created(next, id)
        }
        EditOp::AddPoint { occurrence, label, probe } => {
            let label = checked_label(&label, "The point name")?;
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
            let point = Point {
                id: id.clone(),
                occurrence,
                contact,
                label,
                access: Some(if probe { "exposed" } else { "logical" }.to_owned()),
                evidence: evidence_id,
            };
            next.declared.contacts.push(serde_json::to_value(point).map_err(|error| error.to_string())?);
            created(next, id)
        }
        EditOp::Connect { from, to, kind } => {
            for end in [&from, &to] {
                if !graph.has_contact(end) {
                    return Err(format!("{} has no point {} in the open design.", end.occurrence, end.contact));
                }
                if *author == Author::Engineer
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
            let relation = Relation { id: id.clone(), kind: kind.relation().to_owned(), from, to, evidence: evidence_id };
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
    }
}

/// A hand edit as the pane lists it on a module.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Listed {
    pub(super) at: EntryRef,
    pub(super) text: String,
    /// The name of a module or point, which the engineer can change.
    pub(super) label: Option<String>,
    pub(super) review: String,
    /// What the agent read, for a proposal.
    pub(super) basis: Option<String>,
}

impl Listed {
    pub(super) fn id(&self) -> &str {
        self.at.id()
    }
}

/// The hand edits on `instance` or inside it, modules and points first, and
/// every dispute (the pane lists those under the wires they name).
pub(super) fn listed(file: &LinksFile, instance: &str) -> Vec<Listed> {
    file.declared.all().filter_map(|at| listing(file, at, Some(instance))).collect()
}

/// The occurrences a hand edit is about, the one to open first: a module
/// added by hand and the layer it is in, a point's module, both ends of a
/// wire, and the owner of a disputed wire.
pub(super) fn occurrences(at: &EntryRef) -> Vec<String> {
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

/// Every hand edit of the links file that waits for the engineer's review.
pub(super) fn proposed(file: &LinksFile) -> Vec<Listed> {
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
pub(super) fn edit_beside(
    design: &Path,
    root: &Path,
    op: EditOp,
    author: &Author,
    graph: &Graph,
    seen: Seen,
) -> anyhow::Result<Applied> {
    let path = links_file::links_path(design);
    super::document::ensure_inside(root, design)?;
    super::document::ensure_inside(root, &path)?;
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
            Author::Engineer => links_file::ENGINEER_CONFLICT,
            Author::Agent { .. } => links_file::AGENT_CONFLICT,
        };
        links_file::save_with(&path, &applied.file, loaded.hash.as_deref(), conflict)?;
    }
    Ok(applied)
}

/// Records a hand edit the agent proposes, unreviewed, when the design file
/// still has the digest it was planned against.
pub(crate) fn propose_beside(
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

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use anyhow::Result;

    /// The projection of TankGuard's controller as the engine draws it.
    pub(in super::super) fn tankguard() -> Result<Assembly> {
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

    fn file() -> LinksFile {
        LinksFile::default()
    }

    fn applied(file: &LinksFile, op: EditOp, author: &Author, graph: &Graph) -> Result<Applied> {
        apply(file, op, author, graph).map_err(anyhow::Error::msg)
    }

    fn end(occurrence: &str, contact: &str) -> End {
        End { occurrence: occurrence.into(), contact: contact.into() }
    }

    /// The graph after the engine drew `occurrence` with `contacts`.
    fn drawn(graph: &mut Graph, occurrence: &str, contacts: &[&str]) {
        graph.occurrences.insert(occurrence.into());
        graph.contacts.insert(occurrence.into(), contacts.iter().map(|contact| (*contact).to_owned()).collect());
    }

    fn at(file: &LinksFile, id: &str) -> Result<Which> {
        Ok(Which::At(file.declared.by_id(id).map_err(anyhow::Error::msg)?))
    }

    #[test]
    fn a_module_point_and_wire_by_the_engineer_are_accepted_declarations() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let module = applied(
            &file(),
            EditOp::AddModule { parent: "root/controller".into(), label: "Second buzzer".into(), point: Some("in".into()) },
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
            EditOp::Connect { from: end("root/controller/mcu", "PC13"), to: end("root/controller", "ground"), kind: Kind::Wire },
            &Author::Engineer,
            &graph,
        )?;
        assert!(wire.id.starts_with("r-"));
        let again = applied(
            &wire.file,
            EditOp::Connect { from: end("root/controller", "ground"), to: end("root/controller/mcu", "PC13"), kind: Kind::Wire },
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
        assert!(refused(EditOp::AddModule { parent: "root/nowhere".into(), label: "X".into(), point: None }).contains("not an occurrence"));
        assert!(refused(EditOp::AddModule { parent: "root".into(), label: " ".into(), point: None }).contains("plain text"));
        assert!(refused(EditOp::AddPoint { occurrence: "root/panel".into(), label: "a\nb".into(), probe: false }).contains("plain text"));
        assert!(refused(EditOp::Connect { from: end("root/panel", "zz"), to: end("root/panel", "a"), kind: Kind::Wire }).contains("no point zz"));
        assert!(refused(EditOp::Connect { from: end("root/panel", "a"), to: end("root/panel", "a"), kind: Kind::Wire }).contains("two different"));
        assert!(refused(EditOp::Dispute { owner: "root".into(), relation: "nope".into(), reason: "x".into() }).contains("no recorded wire"));
        assert!(refused(EditOp::Remove(Which::Id("m-000000".into()))).contains("no hand edit"));
        let named = applied(
            &file(),
            EditOp::AddModule { parent: "root".into(), label: "Panel".into(), point: None },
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
            EditOp::AddPoint { occurrence: "root/controller/mcu".into(), label: "PA5 spare".into(), probe: true },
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
        assert!(apply(&file(), EditOp::AddPoint { occurrence: "root/panel".into(), label: "x".into(), probe: false }, &Author::Agent { basis: " ".into() }, &graph).is_err());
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
        let horn = applied(&file(), EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()) }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn", &["in"]);
        let inner = applied(&horn.file, EditOp::AddModule { parent: "root/horn".into(), label: "Coil".into(), point: None }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn/coil", &[]);
        let deeper = applied(&inner.file, EditOp::AddModule { parent: "root/horn/coil".into(), label: "Wire".into(), point: None }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn/coil/wire", &[]);
        let point = applied(&deeper.file, EditOp::AddPoint { occurrence: "root/horn/coil/wire".into(), label: "tap".into(), probe: false }, &Author::Engineer, &graph)?;
        drawn(&mut graph, "root/horn/coil/wire", &["tap"]);
        let wired = applied(
            &point.file,
            EditOp::Connect { from: end("root/horn/coil/wire", "tap"), to: end("root/panel", "a"), kind: Kind::Flow },
            &Author::Engineer,
            &graph,
        )?;
        let other = applied(&wired.file, EditOp::AddPoint { occurrence: "root/panel".into(), label: "spare".into(), probe: false }, &Author::Engineer, &graph)?;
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
        let valid = applied(&file(), EditOp::AddPoint { occurrence: "root/panel".into(), label: "spare".into(), probe: false }, &Author::Engineer, &graph)?;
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
        let added = applied(&parsed, EditOp::AddPoint { occurrence: "root/panel".into(), label: "spare".into(), probe: false }, &Author::Engineer, &graph)?;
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
        let proposed = applied(&file(), EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()) }, &Author::Agent { basis: "notes".into() }, &graph)?;
        drawn(&mut graph, "root/horn", &["in"]);
        let wire = EditOp::Connect { from: end("root/horn", "in"), to: end("root/panel", "a"), kind: Kind::Wire };
        let refused = apply(&proposed.file, wire.clone(), &Author::Engineer, &graph).err().unwrap_or_default();
        assert!(refused.contains("Accept this proposal first") && refused.contains("Horn"), "{refused}");
        let accepted = applied(&proposed.file, EditOp::Accept(at(&proposed.file, &proposed.id)?), &Author::Engineer, &graph)?;
        assert!(applied(&accepted.file, wire, &Author::Engineer, &graph)?.created);
        Ok(())
    }

    #[test]
    fn a_signal_flow_has_a_direction_and_declaring_a_proposal_accepts_it() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let flow = |from: End, to: End| EditOp::Connect { from, to, kind: Kind::Flow };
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
            EditOp::AddModule { parent: "root/controller".into(), label: "Second buzzer".into(), point: None },
            &Author::Engineer,
            &graph,
        )?;
        let occurrence = "root/controller/second-buzzer";
        drawn(&mut graph, occurrence, &[]);
        let point = applied(
            &module.file,
            EditOp::AddPoint { occurrence: occurrence.into(), label: "in".into(), probe: true },
            &Author::Engineer,
            &graph,
        )?;
        drawn(&mut graph, occurrence, &["in"]);
        let wire = applied(
            &point.file,
            EditOp::Connect { from: end("root/controller/mcu", "PC13"), to: end(occurrence, "in"), kind: Kind::Wire },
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
}
