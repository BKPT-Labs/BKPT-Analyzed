// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    declared,
    diagram::{self, Diagram, SourceFile},
    icon::{self, IconRef},
    model::Assembly,
    topology::Topology,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
};

pub const SCHEMA: &str = "bkpt.system-view.v1";
const SCHEMA_FAMILY: &str = "bkpt.system-view.v";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_GROUPS: usize = 256;
const MAX_MEMBERS: usize = 512;
const MAX_ALIASES: usize = 2048;
const MAX_HIDDEN: usize = 2048;
const MAX_ICONS: usize = 2048;
const MAX_TEST_POINTS: usize = 1024;
const MAX_ASSIGNMENTS: usize = 1024;
const MAX_REMEMBERED: usize = 64;
const MAX_ROW_NAMES: usize = 1024;
const MAX_DIAGRAMS: usize = 128;
const MAX_NAME_BYTES: usize = 128;

/// The engineer's own names, groups and hidden items for one graph, and the
/// flow and state diagrams kept for its modules. It never changes the
/// recorded graph; `resolve` matches it against the graph and the
/// writer serializes this model, so entries that no longer match stay in the
/// file.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ViewFile {
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
    #[serde(default)]
    pub aliases: Vec<Entry<Alias>>,
    #[serde(default)]
    pub groups: Vec<Entry<Group>>,
    #[serde(default)]
    pub hidden: Vec<Entry<Hidden>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub icons: Vec<Entry<IconChoice>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_points: Vec<Entry<TestPoint>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignments: Vec<Entry<Assignment>>,
    /// Instruments with a channel on a test point, kept so they show while
    /// they are not found on the bench.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bench_instruments: Vec<Entry<RememberedInstrument>>,
    /// The engineer's names for rows of a layer's Diagram, each known by
    /// the modules in it, since a row's number changes with the design.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub row_names: Vec<Entry<RowName>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagrams: Vec<Entry<Diagram>>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
    /// The file name of a sidecar Studio could not read or that a newer
    /// Studio wrote. Edits are refused so that file is never overwritten.
    #[serde(skip)]
    pub locked: Option<String>,
}

impl Default for ViewFile {
    fn default() -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            graph: None,
            aliases: Vec::new(),
            groups: Vec::new(),
            hidden: Vec::new(),
            icons: Vec::new(),
            test_points: Vec::new(),
            assignments: Vec::new(),
            bench_instruments: Vec::new(),
            row_names: Vec::new(),
            diagrams: Vec::new(),
            rest: Map::new(),
            locked: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Entry<T> {
    Known(T),
    /// An entry in a form this version does not know, re-emitted unchanged.
    Opaque(Value),
}

impl<T> Entry<T> {
    fn known(&self) -> Option<&T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Opaque(_) => None,
        }
    }

    fn known_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Opaque(_) => None,
        }
    }
}

/// Exactly one key. An extra or unknown key fails to parse, which turns the
/// whole entry opaque.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Occurrence(String),
    Group(String),
    Definition(String),
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Recorded {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub definition: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Alias {
    pub target: Target,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<Recorded>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Group {
    pub id: String,
    pub name: String,
    #[serde(rename = "in")]
    pub parent: Target,
    #[serde(default)]
    pub members: Vec<Entry<Member>>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Member {
    pub target: Target,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<Recorded>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RowName {
    pub name: String,
    #[serde(rename = "in")]
    pub parent: Target,
    #[serde(default)]
    pub members: Vec<Entry<Member>>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Hidden {
    pub target: Target,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<Recorded>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl ViewFile {
    pub fn locked(file: String) -> Self {
        Self {
            locked: Some(file),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.aliases.is_empty()
            && self.groups.is_empty()
            && self.hidden.is_empty()
            && self.icons.is_empty()
            && self.test_points.is_empty()
            && self.assignments.is_empty()
            && self.bench_instruments.is_empty()
            && self.row_names.is_empty()
            && self.diagrams.is_empty()
            && self.rest.is_empty()
    }
}

#[derive(Debug, PartialEq)]
pub enum Unreadable {
    Newer(String),
    Broken(String),
}

impl Unreadable {
    pub fn warning(&self, file: &str) -> String {
        match self {
            Self::Newer(schema) => format!(
                "This view file was written by a newer BKPT Studio ({schema}). It is left untouched and view edits are off for this graph."
            ),
            Self::Broken(error) => format!(
                "The view file {file} could not be read ({error}). The graph opens as recorded and view edits are off until that file is fixed or removed."
            ),
        }
    }
}

pub fn parse(bytes: &[u8]) -> Result<ViewFile, Unreadable> {
    let broken = |error: String| Unreadable::Broken(error);
    if bytes.len() > MAX_BYTES {
        return Err(broken("it exceeds 1 MiB".into()));
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|error| broken(error.to_string()))?;
    let schema = value
        .get("schema")
        .and_then(Value::as_str)
        .ok_or_else(|| broken("it has no schema".into()))?;
    if schema != SCHEMA {
        return Err(if schema.starts_with(SCHEMA_FAMILY) {
            Unreadable::Newer(schema.to_owned())
        } else {
            broken(format!("unknown schema {schema}"))
        });
    }
    let view: ViewFile = serde_json::from_value(value).map_err(|error| broken(error.to_string()))?;
    let members = view
        .groups
        .iter()
        .filter_map(Entry::known)
        .all(|group| group.members.len() <= MAX_MEMBERS);
    let row_members = view
        .row_names
        .iter()
        .filter_map(Entry::known)
        .all(|row| row.members.len() <= MAX_MEMBERS);
    if view.groups.len() > MAX_GROUPS
        || !members
        || !row_members
        || view.row_names.len() > MAX_ROW_NAMES
        || view.diagrams.len() > MAX_DIAGRAMS
        || view.aliases.len() > MAX_ALIASES
        || view.hidden.len() > MAX_HIDDEN
        || view.icons.len() > MAX_ICONS
        || view.test_points.len() > MAX_TEST_POINTS
        || view.assignments.len() > MAX_ASSIGNMENTS
        || view.bench_instruments.len() > MAX_REMEMBERED
    {
        return Err(broken(format!(
            "it holds more than {MAX_GROUPS} groups, {MAX_MEMBERS} members in a group, {MAX_ALIASES} names, {MAX_HIDDEN} hidden items or {MAX_DIAGRAMS} diagrams"
        )));
    }
    Ok(view)
}

/// The names alone. The Tree and layout tabs show the recorded
/// structure: a group or a hidden module never moves a wire there. Row
/// names only title the Diagram's rows, which those tabs do not draw.
pub fn names_only(view: &ViewFile) -> ViewFile {
    ViewFile {
        groups: Vec::new(),
        hidden: Vec::new(),
        row_names: Vec::new(),
        ..view.clone()
    }
}

pub fn to_bytes(view: &ViewFile) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(view)?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn view_path(graph: &Path) -> PathBuf {
    graph.with_extension("view.json")
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The view tree id of a group. `~` cannot occur in a generated occurrence
/// path, so it never collides with an occurrence id.
pub fn group_node(key: &str) -> String {
    format!("~{key}")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name.chars().any(|character| {
            character.is_control()
                || ('\u{202A}'..='\u{202E}').contains(&character)
                || ('\u{2066}'..='\u{2069}').contains(&character)
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Icon,
    Alias,
    Group,
    Hidden,
    RowName,
    Diagram,
}

/// One entry of the file, for the report's Forget button. `member` names a
/// member of a group or row name entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryRef {
    pub section: Section,
    pub index: usize,
    pub member: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    pub entry: EntryRef,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedGroup {
    pub key: String,
    pub name: String,
    pub parent: String,
    pub members: Vec<String>,
}

/// A row name as the view shows it: the view node of its layer and the view
/// nodes of its members still in the graph, in file order.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedRowName {
    pub parent: String,
    pub name: String,
    pub members: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Resolved {
    pub aliases: Vec<(String, String)>,
    pub groups: Vec<ResolvedGroup>,
    pub row_names: Vec<ResolvedRowName>,
    /// Occurrence ids and group nodes.
    pub hidden: HashSet<String>,
    /// The chosen picture of a view node, with its entry for the report.
    pub icons: Vec<(String, IconRef, usize)>,
    pub issues: Vec<Issue>,
}

fn hint(recorded: Option<&Recorded>, id: &str) -> String {
    match recorded.filter(|recorded| !recorded.name.is_empty()) {
        Some(recorded) => format!("{} [{id}]", recorded.name),
        None => format!("[{id}]"),
    }
}

const OPAQUE: &str = "uses a form this BKPT Studio does not know. It is kept unchanged in the view file and not applied.";

pub fn resolve(view: &ViewFile, assembly: &Assembly) -> Resolved {
    let mut resolved = Resolved::default();
    if view.locked.is_some() {
        return resolved;
    }
    let instances: HashMap<&str, &super::model::Instance> = assembly
        .instances
        .iter()
        .map(|instance| (instance.id.as_str(), instance))
        .collect();
    let issue = |section, index, member, text: String| Issue {
        entry: EntryRef {
            section,
            index,
            member,
        },
        text,
    };

    let mut aliased = HashSet::new();
    for (index, entry) in view.aliases.iter().enumerate() {
        let Entry::Known(alias) = entry else {
            resolved
                .issues
                .push(issue(Section::Alias, index, None, format!("A name {OPAQUE}")));
            continue;
        };
        let text = match &alias.target {
            Target::Occurrence(id) if instances.contains_key(id.as_str()) => {
                if !valid_name(alias.name.trim()) {
                    format!(
                        "The name for {} is not plain text of at most 128 bytes, so it is not used.",
                        hint(alias.recorded.as_ref(), id)
                    )
                } else if aliased.insert(id.as_str()) {
                    resolved
                        .aliases
                        .push((id.clone(), alias.name.trim().to_owned()));
                    continue;
                } else {
                    format!(
                        "\"{}\" is a second name for {}. The first name in the file is used.",
                        alias.name,
                        hint(alias.recorded.as_ref(), id)
                    )
                }
            }
            Target::Occurrence(id) => format!(
                "The name \"{}\" is for {}, which is no longer in the graph.",
                alias.name,
                hint(alias.recorded.as_ref(), id)
            ),
            Target::Group(_) | Target::Definition(_) => {
                format!("The name \"{}\" {OPAQUE}", alias.name)
            }
        };
        resolved
            .issues
            .push(issue(Section::Alias, index, None, text));
    }

    let mut keys = HashSet::new();
    let mut taken: HashMap<&str, &str> = HashMap::new();
    for (index, entry) in view.groups.iter().enumerate() {
        let Entry::Known(group) = entry else {
            resolved
                .issues
                .push(issue(Section::Group, index, None, format!("A group {OPAQUE}")));
            continue;
        };
        let refuse = |text: String| issue(Section::Group, index, None, text);
        let node = group_node(&group.id);
        if instances.contains_key(group.id.as_str()) || instances.contains_key(node.as_str()) {
            resolved.issues.push(refuse(format!(
                "The group \"{}\" has the id {}, which is also a part of the graph, so it is not shown.",
                group.name, group.id
            )));
            continue;
        }
        if !keys.insert(group.id.as_str()) {
            resolved.issues.push(refuse(format!(
                "The group \"{}\" repeats the id {} of an earlier group, so it is not shown.",
                group.name, group.id
            )));
            continue;
        }
        if !valid_name(group.name.trim()) {
            resolved.issues.push(refuse(format!(
                "The group {} has a name that is not plain text of at most 128 bytes, so it is not shown.",
                group.id
            )));
            continue;
        }
        let parent = match &group.parent {
            Target::Occurrence(id) if instances.contains_key(id.as_str()) => id.as_str(),
            Target::Occurrence(id) => {
                resolved.issues.push(refuse(format!(
                    "The group \"{}\" is in the layer [{id}], which is no longer in the graph, so it is not shown.",
                    group.name
                )));
                continue;
            }
            Target::Group(_) | Target::Definition(_) => {
                resolved
                    .issues
                    .push(refuse(format!("The group \"{}\" {OPAQUE}", group.name)));
                continue;
            }
        };
        let mut members = Vec::new();
        let mut member_issues = Vec::new();
        for (member_index, member) in group.members.iter().enumerate() {
            let member_issue =
                |text: String| issue(Section::Group, index, Some(member_index), text);
            let Entry::Known(member) = member else {
                member_issues.push(member_issue(format!(
                    "A member of the group \"{}\" {OPAQUE}",
                    group.name
                )));
                continue;
            };
            let Target::Occurrence(id) = &member.target else {
                member_issues.push(member_issue(format!(
                    "A member of the group \"{}\" {OPAQUE}",
                    group.name
                )));
                continue;
            };
            let named = hint(member.recorded.as_ref(), id);
            let Some(instance) = instances.get(id.as_str()) else {
                member_issues.push(member_issue(format!(
                    "{named} in the group \"{}\" is no longer in the graph.",
                    group.name
                )));
                continue;
            };
            if instance.parent.as_deref() != Some(parent) {
                member_issues.push(member_issue(format!(
                    "{named} is no longer in the layer of the group \"{}\", so it is left out.",
                    group.name
                )));
                continue;
            }
            if let Some(other) = taken.get(id.as_str()) {
                member_issues.push(member_issue(format!(
                    "{named} is already in the group \"{other}\" earlier in the file, so it is left out of \"{}\".",
                    group.name
                )));
                continue;
            }
            members.push(id.as_str());
        }
        if members.is_empty() {
            resolved.issues.push(refuse(format!(
                "The group \"{}\" has no members left in the graph, so it is not shown.",
                group.name
            )));
            continue;
        }
        resolved.issues.extend(member_issues);
        for member in &members {
            taken.insert(member, group.name.as_str());
        }
        resolved.groups.push(ResolvedGroup {
            key: group.id.clone(),
            name: group.name.trim().to_owned(),
            parent: parent.to_owned(),
            members: members.into_iter().map(str::to_owned).collect(),
        });
    }

    for (index, entry) in view.hidden.iter().enumerate() {
        let Entry::Known(hidden) = entry else {
            resolved
                .issues
                .push(issue(Section::Hidden, index, None, format!("A hidden item {OPAQUE}")));
            continue;
        };
        let text = match &hidden.target {
            Target::Occurrence(id) if *id == assembly.root => {
                "The top layer cannot be hidden, so that entry does nothing.".to_owned()
            }
            Target::Occurrence(id) if instances.contains_key(id.as_str()) => {
                resolved.hidden.insert(id.clone());
                continue;
            }
            Target::Occurrence(id) => format!(
                "The hidden item {} is no longer in the graph.",
                hint(hidden.recorded.as_ref(), id)
            ),
            Target::Group(key) if resolved.groups.iter().any(|group| group.key == *key) => {
                resolved.hidden.insert(group_node(key));
                continue;
            }
            Target::Group(key) => format!(
                "The hidden group {} is not shown any more.",
                hint(hidden.recorded.as_ref(), key)
            ),
            Target::Definition(definition) => {
                let mut matched = false;
                for instance in &assembly.instances {
                    if instance.kind() == definition.as_str() && instance.id != assembly.root {
                        matched = true;
                        resolved.hidden.insert(instance.id.clone());
                    }
                }
                if matched {
                    continue;
                }
                format!(
                    "No part of the graph uses {definition} any more, so the rule that hides all of them does nothing."
                )
            }
        };
        resolved
            .issues
            .push(issue(Section::Hidden, index, None, text));
    }

    let mut pictured = HashSet::new();
    for (index, entry) in view.icons.iter().enumerate() {
        let Entry::Known(choice) = entry else {
            resolved
                .issues
                .push(issue(Section::Icon, index, None, format!("An icon choice {OPAQUE}")));
            continue;
        };
        let node = match &choice.target {
            Target::Occurrence(id) if instances.contains_key(id.as_str()) => Some(id.clone()),
            Target::Group(key) if resolved.groups.iter().any(|group| group.key == *key) => {
                Some(group_node(key))
            }
            Target::Occurrence(_) | Target::Group(_) | Target::Definition(_) => None,
        };
        let text = match (node, icon::reference(&choice.icon)) {
            (None, _) => format!(
                "The icon \"{}\" is for something no longer in the graph, so it is not shown.",
                choice.icon
            ),
            (Some(_), None) => format!(
                "\"{}\" is not a built-in icon or a file in the icons folder, so the default picture is shown.",
                choice.icon
            ),
            (Some(node), Some(_)) if !pictured.insert(node.clone()) => format!(
                "A second icon for {node} is ignored; the first one in the file is used."
            ),
            (Some(node), Some(reference)) => {
                resolved.icons.push((node, reference, index));
                continue;
            }
        };
        resolved.issues.push(issue(Section::Icon, index, None, text));
    }

    let node_of = |target: &Target, groups: &[ResolvedGroup]| match target {
        Target::Occurrence(id) if instances.contains_key(id.as_str()) => Some(id.clone()),
        Target::Group(key) if groups.iter().any(|group| group.key == *key) => Some(group_node(key)),
        Target::Occurrence(_) | Target::Group(_) | Target::Definition(_) => None,
    };
    for (index, entry) in view.row_names.iter().enumerate() {
        let Entry::Known(row) = entry else {
            resolved
                .issues
                .push(issue(Section::RowName, index, None, format!("A row name {OPAQUE}")));
            continue;
        };
        let refuse = |text: String| issue(Section::RowName, index, None, text);
        if !valid_name(row.name.trim()) {
            resolved.issues.push(refuse(
                "A row name is not plain text of at most 128 bytes, so it is not shown.".to_owned(),
            ));
            continue;
        }
        let parent = match (&row.parent, node_of(&row.parent, &resolved.groups)) {
            (_, Some(parent)) => parent,
            (Target::Occurrence(id), None) => {
                resolved.issues.push(refuse(format!(
                    "The row name \"{}\" is in the layer [{id}], which is no longer in the graph, so it is not shown.",
                    row.name
                )));
                continue;
            }
            (Target::Group(key), None) => {
                resolved.issues.push(refuse(format!(
                    "The row name \"{}\" is in the group [{key}], which is not shown any more, so it is not shown.",
                    row.name
                )));
                continue;
            }
            (Target::Definition(_), None) => {
                resolved
                    .issues
                    .push(refuse(format!("The row name \"{}\" {OPAQUE}", row.name)));
                continue;
            }
        };
        let mut members: Vec<String> = Vec::new();
        for member in row.members.iter().filter_map(Entry::known) {
            if let Some(node) = node_of(&member.target, &resolved.groups)
                && !members.contains(&node)
            {
                members.push(node);
            }
        }
        if members.is_empty() {
            resolved.issues.push(refuse(format!(
                "The row name \"{}\" has no members left in the graph, so it is not shown.",
                row.name
            )));
            continue;
        }
        resolved.row_names.push(ResolvedRowName {
            parent,
            name: row.name.trim().to_owned(),
            members,
        });
    }
    resolved.issues.extend(diagrams(view, assembly).1);
    resolved
}

/// The diagrams that can be drawn, in file order, and why each other one is
/// not.
pub fn diagrams<'a>(view: &'a ViewFile, assembly: &Assembly) -> (Vec<&'a Diagram>, Vec<Issue>) {
    let mut drawn = Vec::new();
    let mut issues = Vec::new();
    if view.locked.is_some() || view.diagrams.is_empty() {
        return (drawn, issues);
    }
    let instances: HashSet<&str> = assembly.instances.iter().map(|instance| instance.id.as_str()).collect();
    let mut ids = HashSet::new();
    for (index, entry) in view.diagrams.iter().enumerate() {
        let text = match entry {
            Entry::Opaque(_) => format!("A diagram {OPAQUE}"),
            Entry::Known(diagram) => {
                if let Err(reason) = diagram::check(diagram) {
                    format!("The diagram {:?} is not shown: {reason}.", diagram.label)
                } else if !instances.contains(diagram.subject.as_str()) {
                    format!(
                        "The diagram \"{}\" is of [{}], which is no longer in the graph, so it is not shown.",
                        diagram.label, diagram.subject
                    )
                } else if !ids.insert(diagram.id.as_str()) {
                    format!(
                        "The diagram \"{}\" repeats the id {} of an earlier diagram, so it is not shown.",
                        diagram.label, diagram.id
                    )
                } else {
                    drawn.push(diagram);
                    continue;
                }
            }
        };
        issues.push(Issue { entry: EntryRef { section: Section::Diagram, index, member: None }, text });
    }
    (drawn, issues)
}

/// The kept diagram that is drawn with this id. Other entries can have the id
/// too, as after a merge of two versions of the file.
pub fn drawn_diagram<'a>(view: &'a ViewFile, assembly: &Assembly, id: &str) -> Option<&'a Diagram> {
    diagrams(view, assembly).0.into_iter().find(|diagram| diagram.id == id)
}

/// The picture chosen for a layer or group: a built-in icon by name, or a
/// file in the icons folder beside the view file.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct IconChoice {
    pub target: Target,
    pub icon: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

pub enum Op {
    Alias { occurrence: String, name: String },
    Unalias { occurrence: String },
    /// Occurrence ids of one layer.
    Group { members: Vec<String>, name: String },
    /// Groups are named by their view node (`~g-...`).
    RenameGroup { group: String, name: String },
    Ungroup { group: String },
    /// Several members at once are one edit and one undo step.
    RemoveMember { group: String, occurrences: Vec<String> },
    Hide(Vec<Target>),
    /// View node ids: occurrences and group nodes.
    Unhide(Vec<String>),
    /// Drops the rule that hides every occurrence of a definition.
    ShowKind(String),
    /// Drops every hidden entry this version applies.
    ShowAll,
    /// The picture of a view node: a built-in name, `icons/<file>.icon.json`,
    /// or `None` for the default picture.
    SetIcon { target: String, icon: Option<String> },
    /// The engineer's name for a row of the Diagram of the layer `parent`,
    /// whose modules are the view nodes `members`. It replaces any name of
    /// that layer sharing a member.
    NameRow { parent: String, members: Vec<String>, name: String },
    /// Drops every name of a row of `parent` sharing a member with `members`.
    UnnameRow { parent: String, members: Vec<String> },
    Forget(EntryRef),
}

impl Op {
    /// The view node ids the edit names: occurrences, and group nodes where
    /// it names a group.
    pub fn names(&self) -> Vec<&str> {
        match self {
            Self::Alias { occurrence, .. } | Self::Unalias { occurrence } => vec![occurrence.as_str()],
            Self::Group { members, .. } => members.iter().map(String::as_str).collect(),
            Self::RenameGroup { group, .. } | Self::Ungroup { group } => vec![group.as_str()],
            Self::RemoveMember { group, occurrences } => std::iter::once(group.as_str()).chain(occurrences.iter().map(String::as_str)).collect(),
            Self::Hide(targets) => targets
                .iter()
                .filter_map(|target| match target {
                    Target::Occurrence(id) | Target::Group(id) => Some(id.as_str()),
                    Target::Definition(_) => None,
                })
                .collect(),
            Self::Unhide(nodes) => nodes.iter().map(String::as_str).collect(),
            Self::SetIcon { target, .. } => vec![target.as_str()],
            Self::NameRow { parent, members, .. } | Self::UnnameRow { parent, members } => {
                std::iter::once(parent.as_str()).chain(members.iter().map(String::as_str)).collect()
            }
            Self::ShowKind(_) | Self::ShowAll | Self::Forget(_) => Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Refusal {
    TooFewMembers,
    AcrossLayers,
    AlreadyGrouped { member: String, group: String },
    ContainsGroup { group: String },
    EmptyGroupName,
    DuplicateName { name: String },
    EmptyAlias,
    SiblingShownAs { name: String },
    InvalidName,
    HideOpen,
    HideTop,
    Locked { file: String },
    TooLarge,
    UnknownIcon,
    Gone,
    EmptyLabel,
    Unassigned,
    Assigned,
    EmptyRowName,
    /// What `diagram::check` says is wrong with it.
    Diagram(String),
    DiagramKept { id: String },
    DiagramChanged { id: String },
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewMembers => formatter.write_str(
                "Select two or more modules of this layer (Ctrl+click), then choose Group as…",
            ),
            Self::AcrossLayers => formatter.write_str(
                "These modules are in different layers. A group holds modules of one layer.",
            ),
            Self::AlreadyGrouped { member, group } => write!(
                formatter,
                "\"{member}\" is already in the group \"{group}\". Ungroup it or remove it from that group first."
            ),
            Self::ContainsGroup { group } => write!(
                formatter,
                "A group cannot contain another group. Ungroup \"{group}\" first."
            ),
            Self::EmptyGroupName => formatter.write_str("Type a name for the group."),
            Self::DuplicateName { name } => write!(
                formatter,
                "\"{name}\" is already the name of something in this layer. Choose a different name."
            ),
            Self::EmptyAlias => formatter
                .write_str("Type a name, or choose Use recorded name to remove the alias."),
            Self::SiblingShownAs { name } => write!(
                formatter,
                "Another module in this layer is already shown as \"{name}\". Choose a different name."
            ),
            Self::InvalidName => formatter.write_str("A name is at most 128 bytes of plain text."),
            Self::HideOpen => formatter.write_str(
                "The open layer and the layers around it cannot be hidden. Open a different layer first.",
            ),
            Self::HideTop => formatter.write_str("The top layer cannot be hidden."),
            Self::Locked { file } => write!(
                formatter,
                "View edits are off because {file} could not be read. Fix or remove that file, then reopen the graph."
            ),
            Self::TooLarge => write!(
                formatter,
                "The view file would grow past its limits (1 MiB, {MAX_GROUPS} groups, {MAX_MEMBERS} modules in a group, {MAX_ALIASES} names, {MAX_HIDDEN} hidden items, {MAX_DIAGRAMS} diagrams). The edit was not made."
            ),
            Self::UnknownIcon => formatter.write_str(
                "Choose a built-in icon, or an .icon.json file directly inside the icons folder beside the graph.",
            ),
            Self::Gone => formatter.write_str(
                "That item is no longer in the graph or the view. Reopen the layer and try again.",
            ),
            Self::EmptyLabel => formatter.write_str("Type a label for the test point."),
            Self::Unassigned => formatter
                .write_str("Choose a test point for this channel before its reference."),
            Self::Assigned => formatter.write_str(
                "This channel is already on a test point. Only the engineer moves or removes a lead, in Instruments.",
            ),
            Self::EmptyRowName => formatter
                .write_str("Type a name for the row, or choose Remove row name to show its number."),
            Self::Diagram(reason) => write!(formatter, "This diagram cannot be saved: {reason}."),
            Self::DiagramKept { id } => write!(formatter, "There is a diagram with the id {id} already."),
            Self::DiagramChanged { id } => write!(formatter, "The kept diagram {id} changed or was removed since. Look at it again."),
        }
    }
}

fn recorded_hint(assembly: &Assembly, topology: &Topology, id: &str) -> Option<Recorded> {
    let instance = assembly.instances.iter().find(|i| i.id == id)?;
    Some(Recorded {
        name: topology.recorded_label(id).to_owned(),
        definition: instance.kind().to_owned(),
        rest: Map::new(),
    })
}

/// The entry of the group the view shows at `node`, and its id. Only the
/// view knows what is a group; a recorded id may also begin with `~`.
fn group_index(view: &ViewFile, topology: &Topology, node: &str) -> Result<(usize, String), Refusal> {
    let key = topology.group(node).ok_or(Refusal::Gone)?.key.clone();
    view.groups
        .iter()
        .position(|entry| entry.known().is_some_and(|group| group.id == key))
        .map(|index| (index, key))
        .ok_or(Refusal::Gone)
}

/// Drops the group entry at `index` and the entries that name it.
fn remove_group(next: &mut ViewFile, index: usize) {
    if index >= next.groups.len() {
        return;
    }
    let removed = next.groups.remove(index);
    if let Entry::Known(group) = removed {
        next.hidden.retain(|entry| {
            entry
                .known()
                .is_none_or(|hidden| hidden.target != Target::Group(group.id.clone()))
        });
        next.icons.retain(|entry| {
            entry
                .known()
                .is_none_or(|choice| choice.target != Target::Group(group.id.clone()))
        });
        next.row_names.retain(|entry| {
            entry
                .known()
                .is_none_or(|row| row.parent != Target::Group(group.id.clone()))
        });
    }
}

/// Whether the file stays within what `parse` accepts, so every accepted
/// edit reopens.
fn within_limits(view: &ViewFile) -> bool {
    view.groups.len() <= MAX_GROUPS
        && view.aliases.len() <= MAX_ALIASES
        && view.hidden.len() <= MAX_HIDDEN
        && view.icons.len() <= MAX_ICONS
        && view.test_points.len() <= MAX_TEST_POINTS
        && view.assignments.len() <= MAX_ASSIGNMENTS
        && view.bench_instruments.len() <= MAX_REMEMBERED
        && view.row_names.len() <= MAX_ROW_NAMES
        && view.diagrams.len() <= MAX_DIAGRAMS
        && view
            .groups
            .iter()
            .filter_map(Entry::known)
            .all(|group| group.members.len() <= MAX_MEMBERS)
        && view
            .row_names
            .iter()
            .filter_map(Entry::known)
            .all(|row| row.members.len() <= MAX_MEMBERS)
        && to_bytes(view).is_ok_and(|bytes| bytes.len() <= MAX_BYTES)
}

/// Whether `name` collides, ignoring case, with the shown name of a child of
/// `parent` other than those in `except`.
fn name_taken(topology: &Topology, parent: &str, name: &str, except: &[&str]) -> bool {
    let name = name.to_lowercase();
    topology
        .branches(parent)
        .iter()
        .filter(|child| !except.contains(&child.as_str()))
        .any(|child| topology.layer_label(child).to_lowercase() == name)
}

fn checked_name(name: &str, empty: Refusal) -> Result<&str, Refusal> {
    let name = name.trim();
    if name.is_empty() {
        return Err(empty);
    }
    if !valid_name(name) {
        return Err(Refusal::InvalidName);
    }
    Ok(name)
}

fn view_target(topology: &Topology, node: &str) -> Target {
    match topology.group(node) {
        Some(group) => Target::Group(group.key.clone()),
        None => Target::Occurrence(node.to_owned()),
    }
}

/// The layer and the members of a row as file targets. Every member must
/// be a module of that layer as the view shows it now. A group is saved as
/// the modules in it, so the name stays on them when they are grouped or
/// ungrouped later.
fn row_targets(
    topology: &Topology,
    parent: &str,
    members: &[String],
) -> Result<(Target, Vec<Target>), Refusal> {
    if topology.path(parent).is_none() {
        return Err(Refusal::Gone);
    }
    let mut targets: Vec<Target> = Vec::new();
    for member in members {
        if topology.parent(member) != Some(parent) {
            return Err(Refusal::Gone);
        }
        let occurrences = match topology.group(member) {
            Some(group) => group.members.clone(),
            None => vec![member.clone()],
        };
        for occurrence in occurrences {
            let target = Target::Occurrence(occurrence);
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
    if targets.is_empty() {
        return Err(Refusal::Gone);
    }
    Ok((view_target(topology, parent), targets))
}

fn names_row(entry: &Entry<RowName>, parent: &Target, members: &[Target]) -> bool {
    entry.known().is_some_and(|row| {
        row.parent == *parent
            && row
                .members
                .iter()
                .filter_map(Entry::known)
                .any(|member| members.contains(&member.target))
    })
}

/// Drops every row name of `parent` that shares a member with `members`.
fn unname_rows(next: &mut ViewFile, parent: &Target, members: &[Target]) {
    next.row_names.retain(|entry| !names_row(entry, parent, members));
}

fn fresh_group_key(view: &ViewFile, assembly: &Assembly) -> String {
    loop {
        let key = format!("g-{:08x}", (uuid::Uuid::new_v4().as_u128() >> 96) as u32);
        let used = view
            .groups
            .iter()
            .filter_map(Entry::known)
            .any(|group| group.id == key)
            || assembly
                .instances
                .iter()
                .any(|instance| instance.id == key || instance.id == group_node(&key));
        if !used {
            return key;
        }
    }
}

/// One view edit, checked against the topology the view shows now.
#[cfg(any(test, feature = "test-support"))]
pub fn apply(
    view: &ViewFile,
    assembly: &Assembly,
    open_route: &[String],
    op: Op,
) -> Result<ViewFile, Refusal> {
    apply_in(
        view,
        assembly,
        &Topology::viewed(assembly, view, true),
        open_route,
        op,
    )
}

/// One view edit. `topology` is the view of `view` over `assembly`, built
/// by the caller once. `open_route` is the view path of the open layer, so
/// the open layer and the layers around it are never hidden.
pub fn apply_in(
    view: &ViewFile,
    assembly: &Assembly,
    topology: &Topology,
    open_route: &[String],
    op: Op,
) -> Result<ViewFile, Refusal> {
    let next = applied(view, assembly, topology, open_route, op)?;
    if !within_limits(&next) {
        return Err(Refusal::TooLarge);
    }
    Ok(next)
}

fn applied(
    view: &ViewFile,
    assembly: &Assembly,
    topology: &Topology,
    open_route: &[String],
    op: Op,
) -> Result<ViewFile, Refusal> {
    if let Some(file) = &view.locked {
        return Err(Refusal::Locked { file: file.clone() });
    }
    let mut next = view.clone();
    match op {
        Op::Alias { occurrence, name } => {
            if topology.group(&occurrence).is_some() {
                return applied(
                    view,
                    assembly,
                    topology,
                    open_route,
                    Op::RenameGroup {
                        group: occurrence,
                        name,
                    },
                );
            }
            let name = checked_name(&name, Refusal::EmptyAlias)?;
            if !assembly.instances.iter().any(|i| i.id == occurrence) {
                return Err(Refusal::Gone);
            }
            let existing = next.aliases.iter().position(|entry| {
                entry.known().is_some_and(|alias| {
                    alias.target == Target::Occurrence(occurrence.clone())
                })
            });
            if name == topology.recorded_label(&occurrence) {
                if let Some(index) = existing {
                    next.aliases.remove(index);
                }
                return Ok(next);
            }
            if let Some(parent) = topology.parent(&occurrence)
                && name_taken(topology, parent, name, &[occurrence.as_str()])
            {
                return Err(Refusal::SiblingShownAs { name: name.to_owned() });
            }
            match existing.and_then(|index| next.aliases.get_mut(index)?.known_mut()) {
                Some(alias) => alias.name = name.to_owned(),
                None => next.aliases.push(Entry::Known(Alias {
                    target: Target::Occurrence(occurrence.clone()),
                    name: name.to_owned(),
                    recorded: recorded_hint(assembly, topology, &occurrence),
                    rest: Map::new(),
                })),
            }
        }
        Op::Unalias { occurrence } => {
            next.aliases.retain(|entry| {
                entry
                    .known()
                    .is_none_or(|alias| alias.target != Target::Occurrence(occurrence.clone()))
            });
        }
        Op::Group { members, name } => {
            let mut unique: Vec<String> = Vec::new();
            for member in members {
                if !unique.contains(&member) {
                    unique.push(member);
                }
            }
            if unique.len() < 2 {
                return Err(Refusal::TooFewMembers);
            }
            if let Some(group) = unique.iter().find_map(|id| topology.group(id)) {
                return Err(Refusal::ContainsGroup {
                    group: group.name.clone(),
                });
            }
            for member in &unique {
                if let Some(group) = topology
                    .parent(member)
                    .and_then(|parent| topology.group(parent))
                {
                    return Err(Refusal::AlreadyGrouped {
                        member: topology.layer_label(member).to_owned(),
                        group: group.name.clone(),
                    });
                }
            }
            let parents: Vec<Option<&String>> = unique
                .iter()
                .map(|id| {
                    assembly
                        .instances
                        .iter()
                        .find(|instance| instance.id == *id)
                        .and_then(|instance| instance.parent.as_ref())
                })
                .collect();
            let Some(Some(parent)) = parents.first().copied() else {
                return Err(Refusal::Gone);
            };
            if parents.iter().any(|other| *other != Some(parent)) {
                return Err(Refusal::AcrossLayers);
            }
            let name = checked_name(&name, Refusal::EmptyGroupName)?;
            let except: Vec<&str> = unique.iter().map(String::as_str).collect();
            if name_taken(topology, parent, name, &except) {
                return Err(Refusal::DuplicateName { name: name.to_owned() });
            }
            let key = fresh_group_key(view, assembly);
            next.groups.push(Entry::Known(Group {
                id: key,
                name: name.to_owned(),
                parent: Target::Occurrence(parent.clone()),
                members: unique
                    .iter()
                    .map(|id| {
                        Entry::Known(Member {
                            target: Target::Occurrence(id.clone()),
                            recorded: recorded_hint(assembly, topology, id),
                            rest: Map::new(),
                        })
                    })
                    .collect(),
                rest: Map::new(),
            }));
        }
        Op::RenameGroup { group, name } => {
            let (index, _) = group_index(view, topology, &group)?;
            let name = checked_name(&name, Refusal::EmptyGroupName)?;
            let node = group;
            if let Some(parent) = topology.parent(&node)
                && name_taken(topology, parent, name, &[node.as_str()])
            {
                return Err(Refusal::DuplicateName { name: name.to_owned() });
            }
            if let Some(entry) = next.groups.get_mut(index).and_then(Entry::known_mut) {
                entry.name = name.to_owned();
            }
        }
        Op::Ungroup { group } => {
            let (index, _) = group_index(view, topology, &group)?;
            remove_group(&mut next, index);
        }
        Op::RemoveMember { group, occurrences } => {
            let (index, _) = group_index(view, topology, &group)?;
            // A group of one is no group; it dissolves as Ungroup would.
            let dissolve = match next.groups.get_mut(index).and_then(Entry::known_mut) {
                Some(entry) => {
                    entry.members.retain(|member| {
                        member.known().is_none_or(|member| match &member.target {
                            Target::Occurrence(id) => !occurrences.contains(id),
                            Target::Group(_) | Target::Definition(_) => true,
                        })
                    });
                    entry.members.iter().filter(|member| member.known().is_some()).count() < 2
                }
                None => false,
            };
            if dissolve {
                remove_group(&mut next, index);
            }
        }
        Op::Hide(targets) => {
            for target in targets {
                let covered: Vec<String> = match &target {
                    Target::Occurrence(id) => vec![id.clone()],
                    Target::Group(key) => vec![group_node(key)],
                    Target::Definition(definition) => assembly
                        .instances
                        .iter()
                        .filter(|instance| instance.kind() == definition.as_str())
                        .map(|instance| instance.id.clone())
                        .collect(),
                };
                if covered.contains(&assembly.root) {
                    return Err(Refusal::HideTop);
                }
                if covered.iter().any(|id| open_route.contains(id)) {
                    return Err(Refusal::HideOpen);
                }
                if covered.is_empty()
                    || covered.iter().any(|id| topology.path(id).is_none())
                {
                    return Err(Refusal::Gone);
                }
                let present = next
                    .hidden
                    .iter()
                    .any(|entry| entry.known().is_some_and(|hidden| hidden.target == target));
                if present {
                    continue;
                }
                let recorded = match &target {
                    Target::Occurrence(id) => recorded_hint(assembly, topology, id),
                    Target::Group(key) => topology.group(&group_node(key)).map(|group| Recorded {
                        name: group.name.clone(),
                        ..Recorded::default()
                    }),
                    Target::Definition(_) => None,
                };
                next.hidden.push(Entry::Known(Hidden {
                    target,
                    recorded,
                    rest: Map::new(),
                }));
            }
        }
        Op::Unhide(nodes) => {
            let definitions: HashSet<&str> = assembly
                .instances
                .iter()
                .filter(|instance| nodes.contains(&instance.id))
                .map(|instance| instance.kind())
                .collect();
            let ruled: HashSet<String> = next
                .hidden
                .iter()
                .filter_map(Entry::known)
                .filter_map(|hidden| match &hidden.target {
                    Target::Definition(definition) if definitions.contains(definition.as_str()) => {
                        Some(definition.clone())
                    }
                    _ => None,
                })
                .collect();
            next.hidden.retain(|entry| {
                entry.known().is_none_or(|hidden| match &hidden.target {
                    Target::Occurrence(id) => !nodes.contains(id),
                    Target::Group(key) => topology
                        .group(&group_node(key))
                        .is_none_or(|_| !nodes.contains(&group_node(key))),
                    Target::Definition(definition) => !ruled.contains(definition),
                })
            });
            // Showing one copy of a part hidden by kind keeps the others hidden.
            let listed: HashSet<String> = next
                .hidden
                .iter()
                .filter_map(Entry::known)
                .filter_map(|hidden| match &hidden.target {
                    Target::Occurrence(id) => Some(id.clone()),
                    _ => None,
                })
                .collect();
            for instance in &assembly.instances {
                if ruled.contains(instance.kind())
                    && instance.id != assembly.root
                    && !nodes.contains(&instance.id)
                    && !listed.contains(&instance.id)
                {
                    next.hidden.push(Entry::Known(Hidden {
                        target: Target::Occurrence(instance.id.clone()),
                        recorded: recorded_hint(assembly, topology, &instance.id),
                        rest: Map::new(),
                    }));
                }
            }
        }
        Op::ShowKind(definition) => {
            next.hidden.retain(|entry| {
                entry
                    .known()
                    .is_none_or(|hidden| hidden.target != Target::Definition(definition.clone()))
            });
        }
        Op::ShowAll => {
            next.hidden.retain(|entry| entry.known().is_none());
        }
        Op::SetIcon { target, icon } => {
            if icon.as_deref().is_some_and(|icon| icon::reference(icon).is_none()) {
                return Err(Refusal::UnknownIcon);
            }
            if topology.path(&target).is_none() {
                return Err(Refusal::Gone);
            }
            let target = match topology.group(&target) {
                Some(group) => Target::Group(group.key.clone()),
                None => Target::Occurrence(target),
            };
            let mut slot = None;
            let mut index = 0;
            next.icons.retain(|entry| {
                let same = entry.known().is_some_and(|choice| choice.target == target);
                if same && slot.is_none() {
                    slot = Some(index);
                }
                index += 1;
                !same
            });
            if let Some(icon) = icon {
                let choice = Entry::Known(IconChoice {
                    target,
                    icon,
                    rest: Map::new(),
                });
                match slot {
                    Some(at) if at <= next.icons.len() => next.icons.insert(at, choice),
                    _ => next.icons.push(choice),
                }
            }
        }
        Op::NameRow { parent, members, name } => {
            let name = checked_name(&name, Refusal::EmptyRowName)?;
            let (parent, members) = row_targets(topology, &parent, &members)?;
            let listed = || -> Vec<Entry<Member>> {
                members
                    .iter()
                    .map(|target| {
                        Entry::Known(Member {
                            target: target.clone(),
                            recorded: match target {
                                Target::Occurrence(id) => recorded_hint(assembly, topology, id),
                                Target::Group(_) | Target::Definition(_) => None,
                            },
                            rest: Map::new(),
                        })
                    })
                    .collect()
            };
            let named: Vec<usize> = next
                .row_names
                .iter()
                .enumerate()
                .filter(|(_, entry)| names_row(entry, &parent, &members))
                .map(|(index, _)| index)
                .collect();
            // The one name of this row is edited where it stands: it keeps its
            // place among the names, and typing the same name again changes nothing.
            let existing = match named.as_slice() {
                [index] => next.row_names.get_mut(*index).and_then(Entry::known_mut),
                _ => None,
            };
            match existing {
                Some(row) => {
                    row.name = name.to_owned();
                    let same = row.members.len() == members.len()
                        && row
                            .members
                            .iter()
                            .all(|member| member.known().is_some_and(|member| members.contains(&member.target)));
                    if !same {
                        row.members = listed();
                    }
                }
                None => {
                    unname_rows(&mut next, &parent, &members);
                    next.row_names.push(Entry::Known(RowName {
                        name: name.to_owned(),
                        members: listed(),
                        parent,
                        rest: Map::new(),
                    }));
                }
            }
        }
        Op::UnnameRow { parent, members } => {
            let (parent, members) = row_targets(topology, &parent, &members)?;
            unname_rows(&mut next, &parent, &members);
        }
        Op::Forget(entry) => {
            let removed = match (entry.section, entry.member) {
                (Section::Alias, _) => remove(&mut next.aliases, entry.index),
                (Section::Hidden, _) => remove(&mut next.hidden, entry.index),
                (Section::Icon, _) => remove(&mut next.icons, entry.index),
                (Section::Group, None) if entry.index < next.groups.len() => {
                    remove_group(&mut next, entry.index);
                    true
                }
                (Section::Group, None) => false,
                (Section::Group, Some(member)) => next
                    .groups
                    .get_mut(entry.index)
                    .and_then(Entry::known_mut)
                    .is_some_and(|group| remove(&mut group.members, member)),
                (Section::RowName, _) => remove(&mut next.row_names, entry.index),
                (Section::Diagram, _) => remove(&mut next.diagrams, entry.index),
            };
            if !removed {
                return Err(Refusal::Gone);
            }
        }
    }
    Ok(next)
}

/// One thing the view hides, for the Hidden menu.
#[derive(Clone, Debug, PartialEq)]
pub struct HiddenRow {
    pub label: String,
    /// The layers it sits in, from the top, as shown.
    pub location: String,
    /// What shows it again.
    pub show: HiddenShow,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HiddenShow {
    Node(String),
    Kind(String),
}

impl HiddenShow {
    pub fn op(&self) -> Op {
        match self {
            Self::Node(node) => Op::Unhide(vec![node.clone()]),
            Self::Kind(definition) => Op::ShowKind(definition.clone()),
        }
    }
}

/// Everything the view hides anywhere in the graph, in file order: one row
/// per hidden occurrence or group with where it is, and one per by-kind rule
/// with how many occurrences it hides. Entries that apply to nothing are
/// left to the report.
pub fn hidden_rows(view: &ViewFile, assembly: &Assembly, topology: &Topology) -> Vec<HiddenRow> {
    let mut rows = Vec::new();
    let mut listed = HashSet::new();
    let location = |node: &str| {
        topology
            .path(node)
            .map(|path| {
                path.iter()
                    .take(path.len().saturating_sub(1))
                    .map(|id| topology.layer_label(id))
                    .collect::<Vec<_>>()
                    .join(" › ")
            })
            .unwrap_or_default()
    };
    for hidden in view.hidden.iter().filter_map(Entry::known) {
        let node = match &hidden.target {
            Target::Occurrence(id) => id.clone(),
            Target::Group(key) => group_node(key),
            Target::Definition(definition) => {
                let count = assembly
                    .instances
                    .iter()
                    .filter(|instance| instance.kind() == definition.as_str() && instance.id != assembly.root)
                    .count();
                if count == 0 || !listed.insert(format!("kind {definition}")) {
                    continue;
                }
                let part = assembly
                    .scenes
                    .iter()
                    .find(|scene| scene.id == *definition)
                    .map(|scene| scene.name.as_str())
                    .filter(|name| !name.is_empty())
                    .unwrap_or(definition);
                rows.push(HiddenRow {
                    label: format!("All {count} × {part}"),
                    location: definition.clone(),
                    show: HiddenShow::Kind(definition.clone()),
                });
                continue;
            }
        };
        if !topology.is_hidden(&node) || !listed.insert(node.clone()) {
            continue;
        }
        rows.push(HiddenRow {
            label: topology.layer_label(&node).to_owned(),
            location: location(&node),
            show: HiddenShow::Node(node),
        });
    }
    rows
}

/// A contact on one occurrence. `net` says the contact is a net rather than
/// a physical pin or pad.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct Place {
    pub occurrence: String,
    pub contact: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub net: bool,
}

/// A named point where a probe lead can touch. Without `at` it is a label
/// only, typed by the engineer for a point the graph does not hold.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct TestPoint {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Place>,
    /// The engineer's own words, when the agent recorded this point from them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated_to_agent: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// An instrument as discovery last named it, with its channels.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RememberedInstrument {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// One instrument channel on one test point, with the test point its
/// reference lead clips to.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Assignment {
    pub instrument: String,
    pub channel: String,
    pub test_point: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The engineer's own words, when the agent recorded this hookup from
    /// them. An edit by the engineer makes the hookup theirs and clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated_to_agent: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl ViewFile {
    pub fn test_point(&self, id: &str) -> Option<&TestPoint> {
        self.test_points
            .iter()
            .filter_map(Entry::known)
            .find(|point| point.id == id)
    }

    /// The point on exactly this place: a pin and a net on the same contact
    /// are different points.
    pub fn test_point_at(&self, place: &Place) -> Option<&TestPoint> {
        self.known_test_points()
            .find(|point| point.at.as_ref() == Some(place))
    }

    /// The first point on a contact, whether it is a pin or a net.
    pub fn test_point_on(&self, occurrence: &str, contact: &str) -> Option<&TestPoint> {
        self.known_test_points().find(|point| {
            point
                .at
                .as_ref()
                .is_some_and(|at| at.occurrence == occurrence && at.contact == contact)
        })
    }

    pub fn assignment(&self, instrument: &str, channel: &str) -> Option<&Assignment> {
        self.assignments
            .iter()
            .filter_map(Entry::known)
            .find(|assignment| assignment.instrument == instrument && assignment.channel == channel)
    }

    pub fn known_test_points(&self) -> impl Iterator<Item = &TestPoint> {
        self.test_points.iter().filter_map(Entry::known)
    }

    pub fn known_assignments(&self) -> impl Iterator<Item = &Assignment> {
        self.assignments.iter().filter_map(Entry::known)
    }

    pub fn remembered_instruments(&self) -> impl Iterator<Item = &RememberedInstrument> {
        self.bench_instruments.iter().filter_map(Entry::known)
    }
}

/// An edit of the test points and of which channel is on them. None needs
/// the graph, so a label-only point works with no graph open.
#[derive(Clone, Debug, PartialEq)]
pub enum TestPointOp {
    Add { label: String, at: Option<Place> },
    /// A typed label that a channel is put on at once: one edit, one undo step.
    AddAssigned {
        label: String,
        instrument: String,
        channel: String,
        remember: Option<RememberedInstrument>,
    },
    Remove { id: String },
    /// `None` takes the channel off whatever test point it was on.
    /// `remember` names the instrument, so it shows while it is not found.
    Assign {
        instrument: String,
        channel: String,
        test_point: Option<String>,
        remember: Option<RememberedInstrument>,
    },
    Reference {
        instrument: String,
        channel: String,
        reference: Option<String>,
    },
    /// A point the agent recorded from the engineer's statement. A point
    /// already on `at` is kept as it is.
    AddStated {
        label: String,
        at: Option<Place>,
        statement: String,
    },
    /// A channel the agent put on a point, with its reference, from the
    /// engineer's statement. It never moves a channel that is on a point.
    AssignStated {
        instrument: String,
        channel: String,
        test_point: String,
        reference: Option<String>,
        remember: Option<RememberedInstrument>,
        statement: String,
    },
}

fn fresh_test_point_id(view: &ViewFile) -> String {
    loop {
        let id = format!("tp-{:08x}", (uuid::Uuid::new_v4().as_u128() >> 96) as u32);
        if view.test_point(&id).is_none() {
            return id;
        }
    }
}

fn remember(next: &mut ViewFile, instrument: &str, remember: Option<RememberedInstrument>) {
    if let Some(remember) = remember.filter(|remember| remember.id == instrument) {
        next.bench_instruments
            .retain(|entry| entry.known().is_none_or(|kept| kept.id != remember.id));
        next.bench_instruments.push(Entry::Known(remember));
    }
}

fn assign(next: &mut ViewFile, instrument: &str, channel: &str, test_point: Option<String>) {
    let existing = next.assignments.iter().position(|entry| {
        entry
            .known()
            .is_some_and(|assignment| assignment.instrument == instrument && assignment.channel == channel)
    });
    match (existing, test_point) {
        (Some(index), None) => {
            next.assignments.remove(index);
        }
        (Some(index), Some(id)) => {
            if let Some(assignment) = next.assignments.get_mut(index).and_then(Entry::known_mut) {
                assignment.test_point = id;
                assignment.stated_to_agent = None;
            }
        }
        (None, Some(id)) => next.assignments.push(Entry::Known(Assignment {
            instrument: instrument.to_owned(),
            channel: channel.to_owned(),
            test_point: id,
            reference: None,
            stated_to_agent: None,
            rest: Map::new(),
        })),
        (None, None) => {}
    }
}

/// Applies one edit without the size check, so a batch checks once.
fn apply_unchecked(next: &mut ViewFile, op: TestPointOp) -> Result<Option<String>, Refusal> {
    match op {
        TestPointOp::Add { label, at } => {
            let label = checked_name(&label, Refusal::EmptyLabel)?.to_owned();
            if let Some(existing) = at.as_ref().and_then(|place| next.test_point_at(place)) {
                return Ok(Some(existing.id.clone()));
            }
            let id = fresh_test_point_id(next);
            next.test_points.push(Entry::Known(TestPoint {
                id: id.clone(),
                label,
                at,
                stated_to_agent: None,
                rest: Map::new(),
            }));
            Ok(Some(id))
        }
        TestPointOp::AddStated { label, at, statement } => {
            if let Some(existing) = at.as_ref().and_then(|place| next.test_point_at(place)) {
                return Ok(Some(existing.id.clone()));
            }
            let added = apply_unchecked(next, TestPointOp::Add { label, at })?;
            if let Some(point) = next
                .test_points
                .iter_mut()
                .filter_map(Entry::known_mut)
                .find(|point| Some(&point.id) == added.as_ref())
            {
                point.stated_to_agent = Some(statement);
            }
            Ok(added)
        }
        TestPointOp::AssignStated {
            instrument,
            channel,
            test_point,
            reference,
            remember: kept,
            statement,
        } => {
            let gone = |id: &String| next.test_point(id).is_none();
            if gone(&test_point) || reference.as_ref().is_some_and(gone) {
                return Err(Refusal::Gone);
            }
            if next.assignment(&instrument, &channel).is_some() {
                return Err(Refusal::Assigned);
            }
            remember(next, &instrument, kept);
            next.assignments.push(Entry::Known(Assignment {
                instrument,
                channel,
                test_point,
                reference,
                stated_to_agent: Some(statement),
                rest: Map::new(),
            }));
            Ok(None)
        }
        TestPointOp::AddAssigned {
            label,
            instrument,
            channel,
            remember: kept,
        } => {
            let id = apply_unchecked(next, TestPointOp::Add { label, at: None })?;
            remember(next, &instrument, kept);
            assign(next, &instrument, &channel, id.clone());
            Ok(id)
        }
        TestPointOp::Remove { id } => {
            let before = next.test_points.len();
            next.test_points
                .retain(|entry| entry.known().is_none_or(|point| point.id != id));
            if next.test_points.len() == before {
                return Err(Refusal::Gone);
            }
            next.assignments
                .retain(|entry| entry.known().is_none_or(|assignment| assignment.test_point != id));
            for assignment in next.assignments.iter_mut().filter_map(Entry::known_mut) {
                if assignment.reference.as_deref() == Some(id.as_str()) {
                    assignment.reference = None;
                }
            }
            Ok(None)
        }
        TestPointOp::Assign {
            instrument,
            channel,
            test_point,
            remember: kept,
        } => {
            if test_point.as_ref().is_some_and(|id| next.test_point(id).is_none()) {
                return Err(Refusal::Gone);
            }
            remember(next, &instrument, kept);
            assign(next, &instrument, &channel, test_point);
            Ok(None)
        }
        TestPointOp::Reference {
            instrument,
            channel,
            reference,
        } => {
            if reference.as_ref().is_some_and(|id| next.test_point(id).is_none()) {
                return Err(Refusal::Gone);
            }
            let assignment = next
                .assignments
                .iter_mut()
                .filter_map(Entry::known_mut)
                .find(|assignment| assignment.instrument == instrument && assignment.channel == channel)
                .ok_or(Refusal::Unassigned)?;
            if assignment.reference != reference {
                assignment.reference = reference;
                assignment.stated_to_agent = None;
            }
            Ok(None)
        }
    }
}

/// An instrument is remembered only while one of its channels is on a test point.
fn forget_unassigned(next: &mut ViewFile) {
    let assigned: HashSet<String> = next
        .known_assignments()
        .map(|assignment| assignment.instrument.clone())
        .collect();
    next.bench_instruments
        .retain(|entry| entry.known().is_none_or(|kept| assigned.contains(&kept.id)));
}

/// One test point edit, refused like a view edit when the file is locked or
/// would grow past its limits. Adding a point where one already is returns
/// the file unchanged.
pub fn apply_test_points(view: &ViewFile, op: TestPointOp) -> Result<ViewFile, Refusal> {
    if let Some(file) = &view.locked {
        return Err(Refusal::Locked { file: file.clone() });
    }
    let mut next = view.clone();
    apply_unchecked(&mut next, op)?;
    forget_unassigned(&mut next);
    if !within_limits(&next) {
        return Err(Refusal::TooLarge);
    }
    Ok(next)
}

/// The label-only points of a view no graph held, with the channels on them
/// and their instruments, carried into the view of a graph opened after
/// them. A channel the graph's view already puts somewhere keeps that.
pub fn carry_labels(from: &ViewFile, into: &ViewFile) -> Result<ViewFile, Refusal> {
    let mut next = into.clone();
    if let Some(file) = &next.locked {
        return Err(Refusal::Locked { file: file.clone() });
    }
    for point in from.known_test_points().filter(|point| point.at.is_none()) {
        if next.test_point(&point.id).is_none() {
            next.test_points.push(Entry::Known(point.clone()));
        }
        for assignment in from.known_assignments().filter(|assignment| assignment.test_point == point.id) {
            if next.assignment(&assignment.instrument, &assignment.channel).is_none() {
                next.assignments.push(Entry::Known(assignment.clone()));
                if let Some(kept) = from.remembered_instruments().find(|kept| kept.id == assignment.instrument) {
                    remember(&mut next, &assignment.instrument, Some(kept.clone()));
                }
            }
        }
    }
    // A view past its limits would not open again: the labels stay where they are.
    if !within_limits(&next) {
        return Err(Refusal::TooLarge);
    }
    Ok(next)
}

impl ViewFile {
    /// An id for a new diagram, read from its label. None of `taken` either.
    pub fn fresh_diagram_id(&self, label: &str, taken: &HashSet<String>) -> String {
        let mut ids = self.diagram_ids();
        ids.extend(taken.iter().cloned());
        declared::slug(label, "diagram", &ids)
    }

    pub fn has_diagram_id(&self, id: &str) -> bool {
        self.diagram_ids().contains(id)
    }

    fn diagram_ids(&self) -> HashSet<String> {
        let id = |entry: &Entry<Diagram>| match entry {
            Entry::Known(diagram) => Some(diagram.id.clone()),
            Entry::Opaque(value) => value.get("id").and_then(Value::as_str).map(str::to_owned),
        };
        self.diagrams.iter().filter_map(id).collect()
    }
}

/// An edit of the kept diagrams. One of a diagram that is there has it as it
/// was drawn: an entry that says something else is another one, also when it
/// has the same id.
#[derive(Clone, Debug, PartialEq)]
pub enum DiagramOp {
    /// A diagram the file does not have yet.
    Keep(Diagram),
    /// `old` drawn again as `new`.
    Replace { old: Diagram, new: Diagram },
    /// The engineer read the files again and the diagram still holds. Takes
    /// each of its files as it is now.
    Checked { of: Diagram, sources: Vec<SourceFile> },
    Remove(Diagram),
}

fn entry_of<'a>(entries: &'a mut [Entry<Diagram>], drawn: &Diagram) -> Result<&'a mut Entry<Diagram>, Refusal> {
    entries.iter_mut().find(|entry| entry.known() == Some(drawn)).ok_or_else(|| Refusal::DiagramChanged { id: drawn.id.clone() })
}

/// One edit of the kept diagrams, refused like a view edit when the file is
/// locked or would grow past its limits.
pub fn apply_diagrams(view: &ViewFile, op: DiagramOp) -> Result<ViewFile, Refusal> {
    if let Some(file) = &view.locked {
        return Err(Refusal::Locked { file: file.clone() });
    }
    let mut next = view.clone();
    match op {
        DiagramOp::Keep(diagram) => {
            diagram::check(&diagram).map_err(Refusal::Diagram)?;
            if view.has_diagram_id(&diagram.id) {
                return Err(Refusal::DiagramKept { id: diagram.id });
            }
            next.diagrams.push(Entry::Known(diagram));
        }
        DiagramOp::Replace { old, new } => {
            diagram::check(&new).map_err(Refusal::Diagram)?;
            *entry_of(&mut next.diagrams, &old)? = Entry::Known(new);
        }
        DiagramOp::Checked { of, mut sources } => {
            // In the order they were, so that nothing changed is no edit.
            sources.sort_by_key(|source| of.sources.iter().position(|old| old.path == source.path));
            let checked = Diagram { sources, ..of.clone() };
            diagram::check(&checked).map_err(Refusal::Diagram)?;
            *entry_of(&mut next.diagrams, &of)? = Entry::Known(checked);
        }
        DiagramOp::Remove(drawn) => {
            let at = next.diagrams.iter().position(|entry| entry.known() == Some(&drawn));
            remove(&mut next.diagrams, at.ok_or(Refusal::DiagramChanged { id: drawn.id })?);
        }
    }
    if !within_limits(&next) {
        return Err(Refusal::TooLarge);
    }
    Ok(next)
}

fn remove<T>(entries: &mut Vec<T>, index: usize) -> bool {
    if index < entries.len() {
        entries.remove(index);
        true
    } else {
        false
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::json;

    #[test]
    fn an_edit_names_every_view_node_it_would_write() {
        assert_eq!(Op::Alias { occurrence: "root/a".into(), name: "A".into() }.names(), ["root/a"]);
        assert_eq!(Op::Group { members: vec!["root/a".into(), "root/b".into()], name: "G".into() }.names(), ["root/a", "root/b"]);
        assert_eq!(
            Op::Hide(vec![Target::Occurrence("root/a".into()), Target::Definition("board@1".into()), Target::Group("~g-1".into())]).names(),
            ["root/a", "~g-1"]
        );
        assert_eq!(Op::NameRow { parent: "root".into(), members: vec!["root/a".into()], name: "Row".into() }.names(), ["root", "root/a"]);
        assert!(Op::ShowAll.names().is_empty());
    }

    /// root holds three modules and a nested layer; `Service_IO` holds a
    /// switch, a connector and a fiducial whose part also sits on root.
    pub fn assembly() -> Result<Assembly> {
        let contact = |id: &str| json!({"id": id, "label": id, "signal": id, "at": [0, 0, 0]});
        Ok(Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "Board", "basis": "test", "root": "root",
            "instances": [
                {"id": "root", "definition": "sheet.root"},
                {"id": "root/CH569_MCU", "definition": "sheet.mcu", "parent": "root"},
                {"id": "root/Service_IO", "definition": "sheet.io", "parent": "root"},
                {"id": "root/FID1", "definition": "part.fid", "parent": "root"},
                {"id": "root/Service_IO/SW2", "definition": "part.switch", "parent": "root/Service_IO"},
                {"id": "root/Service_IO/J6", "definition": "part.connector", "parent": "root/Service_IO"},
                {"id": "root/Service_IO/FID2", "definition": "part.fid", "parent": "root/Service_IO"}
            ],
            "scenes": [
                {"id": "sheet.root", "name": "BKPT1", "parts": [], "links": [], "contacts": [contact("GND")]},
                {"id": "sheet.mcu", "name": "CH569 MCU", "parts": [], "links": [], "contacts": [contact("PA1"), contact("PA2")]},
                {"id": "sheet.io", "name": "Service IO", "parts": [], "links": [], "contacts": [contact("BTN")]},
                {"id": "part.fid", "name": "Fiducial", "parts": [], "links": [], "contacts": []},
                {"id": "part.switch", "name": "SW2", "parts": [], "links": [], "contacts": [contact("1"), contact("2")]},
                {"id": "part.connector", "name": "J6", "parts": [], "links": [], "contacts": [contact("1"), contact("2")]}
            ],
            "connections": [
                [{"instance": "root/CH569_MCU", "contact": "PA1"}, {"instance": "root/Service_IO/SW2", "contact": "1"}],
                [{"instance": "root/CH569_MCU", "contact": "PA2"}, {"instance": "root/Service_IO/J6", "contact": "1"}],
                [{"instance": "root/Service_IO/SW2", "contact": "2"}, {"instance": "root/Service_IO/J6", "contact": "2"}],
                [{"instance": "root/Service_IO", "contact": "BTN"}, {"instance": "root/Service_IO/SW2", "contact": "2"}]
            ]
        }))?)?)
    }

    pub fn grouped(assembly: &Assembly) -> Result<ViewFile> {
        apply(
            &ViewFile::default(),
            assembly,
            &["root".into()],
            Op::Group {
                members: vec!["root/Service_IO/SW2".into(), "root/Service_IO/J6".into()],
                name: "User Controls".into(),
            },
        )
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))
    }

    #[test]
    fn round_trip_keeps_unknown_fields_and_opaque_entries_in_place() -> Result<()> {
        let a = assembly()?;
        let text = json!({
            "schema": SCHEMA,
            "graph": "board.system.json",
            "aliases": [
                {"target": {"occurrence": "root/FID1"}, "name": "Mark", "note": "kept"},
                {"target": {"occurrence": "root/Service_IO", "part": "SW2"}, "name": "Future"}
            ],
            "groups": [],
            "hidden": [],
            "declared": {"zeta": 1, "alpha": [2, 3]}
        });
        let view = parse(&serde_json::to_vec(&text)?).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert!(matches!(view.aliases.get(1), Some(Entry::Opaque(_))));
        let edited = apply(
            &view,
            &a,
            &["root".into()],
            Op::Alias {
                occurrence: "root/CH569_MCU".into(),
                name: "Probe MCU".into(),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let written: Value = serde_json::from_slice(&to_bytes(&edited)?)?;
        let mut expected = text.clone();
        if let Some(aliases) = expected["aliases"].as_array_mut() {
            aliases.push(json!({
                "target": {"occurrence": "root/CH569_MCU"}, "name": "Probe MCU",
                "recorded": {"name": "CH569 MCU", "definition": "sheet.mcu"}
            }));
        }
        assert_eq!(written, expected);
        let keys = |value: &Value| -> Vec<String> {
            value
                .as_object()
                .map(|object| object.keys().cloned().collect())
                .unwrap_or_default()
        };
        assert_eq!(keys(&written), keys(&expected));
        assert_eq!(keys(&written["declared"]), ["zeta", "alpha"]);
        assert_eq!(keys(&written["aliases"][0]), ["target", "name", "note"]);
        assert_eq!(written["aliases"][1], text["aliases"][1]);
        let resolved = resolve(&edited, &a);
        assert_eq!(resolved.aliases.len(), 2);
        assert_eq!(resolved.issues.len(), 1);
        assert_eq!(
            resolved.issues.first().map(|issue| issue.entry),
            Some(EntryRef {
                section: Section::Alias,
                index: 1,
                member: None
            })
        );
        Ok(())
    }

    #[test]
    fn a_newer_schema_is_neither_applied_nor_writable() {
        let newer = br#"{"schema": "bkpt.system-view.v2", "aliases": [{"target": {"occurrence": "root"}, "name": "X"}]}"#;
        assert_eq!(
            parse(newer),
            Err(Unreadable::Newer("bkpt.system-view.v2".into()))
        );
        assert!(matches!(parse(b"{not json"), Err(Unreadable::Broken(_))));
        assert!(matches!(parse(br#"{"schema": "other"}"#), Err(Unreadable::Broken(_))));
    }

    #[test]
    fn every_refusal_has_its_case() -> Result<()> {
        let a = assembly()?;
        let user_controls = grouped(&a)?;
        let open = ["root".to_owned(), "root/Service_IO".to_owned()];
        let group_node = {
            let topology = Topology::viewed(&a, &user_controls, true);
            topology
                .branches("root/Service_IO")
                .iter()
                .find(|id| id.starts_with('~'))
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("group missing"))?
        };
        let empty = ViewFile::default();
        let cases: Vec<(&ViewFile, Op, Refusal)> = vec![
            (
                &empty,
                Op::Group { members: vec!["root/FID1".into()], name: "One".into() },
                Refusal::TooFewMembers,
            ),
            (
                &empty,
                Op::Group {
                    members: vec!["root/FID1".into(), "root/Service_IO/J6".into()],
                    name: "Mixed".into(),
                },
                Refusal::AcrossLayers,
            ),
            (
                &user_controls,
                Op::Group {
                    members: vec!["root/Service_IO/SW2".into(), "root/Service_IO/FID2".into()],
                    name: "Again".into(),
                },
                Refusal::AlreadyGrouped { member: "SW2".into(), group: "User Controls".into() },
            ),
            (
                &user_controls,
                Op::Group {
                    members: vec![group_node.clone(), "root/Service_IO/FID2".into()],
                    name: "Outer".into(),
                },
                Refusal::ContainsGroup { group: "User Controls".into() },
            ),
            (
                &empty,
                Op::Group {
                    members: vec!["root/FID1".into(), "root/CH569_MCU".into()],
                    name: "  ".into(),
                },
                Refusal::EmptyGroupName,
            ),
            (
                &empty,
                Op::Group {
                    members: vec!["root/FID1".into(), "root/CH569_MCU".into()],
                    name: "service io".into(),
                },
                Refusal::DuplicateName { name: "service io".into() },
            ),
            (
                &empty,
                Op::Alias { occurrence: "root/FID1".into(), name: " ".into() },
                Refusal::EmptyAlias,
            ),
            (
                &empty,
                Op::Alias { occurrence: "root/FID1".into(), name: "ch569 mcu".into() },
                Refusal::SiblingShownAs { name: "ch569 mcu".into() },
            ),
            (
                &empty,
                Op::Alias { occurrence: "root/FID1".into(), name: "x".repeat(129) },
                Refusal::InvalidName,
            ),
            (
                &empty,
                Op::Alias { occurrence: "root/FID1".into(), name: "a\u{202E}b".into() },
                Refusal::InvalidName,
            ),
            (
                &empty,
                Op::Hide(vec![Target::Occurrence("root/Service_IO".into())]),
                Refusal::HideOpen,
            ),
            (
                &empty,
                Op::Hide(vec![Target::Occurrence("root".into())]),
                Refusal::HideTop,
            ),
        ];
        for (view, op, expected) in cases {
            let message = expected.to_string();
            assert_eq!(apply(view, &a, &open, op).err(), Some(expected), "{message}");
        }
        let locked = ViewFile::locked("board.system.view.json".into());
        let refusal = apply(&locked, &a, &open, Op::Unalias { occurrence: "root".into() }).err();
        assert_eq!(
            refusal.map(|refusal| refusal.to_string()),
            Some("View edits are off because board.system.view.json could not be read. Fix or remove that file, then reopen the graph.".into())
        );
        let renamed = apply(
            &user_controls,
            &a,
            &open,
            Op::RenameGroup { group: group_node, name: "fid2".into() },
        )
        .err();
        assert_eq!(renamed, None, "FID2's shown name is \"Fiducial\"; \"fid2\" is free");
        Ok(())
    }

    #[test]
    fn an_alias_equal_to_the_recorded_name_removes_the_entry() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned()];
        let alias = |view: &ViewFile, name: &str| {
            apply(
                view,
                &a,
                &open,
                Op::Alias { occurrence: "root/CH569_MCU".into(), name: name.into() },
            )
            .map_err(|e| anyhow::anyhow!("{e}"))
        };
        let named = alias(&ViewFile::default(), "Probe MCU")?;
        assert_eq!(named.aliases.len(), 1);
        let renamed = alias(&named, "Probe chip")?;
        assert_eq!(renamed.aliases.len(), 1);
        assert_eq!(alias(&renamed, " CH569 MCU ")?.aliases.len(), 0);
        Ok(())
    }

    #[test]
    fn view_paths_sit_beside_the_graph() {
        assert_eq!(
            view_path(Path::new("x/bkpt1-rev1.system.json")),
            Path::new("x/bkpt1-rev1.system.view.json")
        );
        assert_eq!(
            view_path(Path::new(".bkpt/system-assembly.json")),
            Path::new(".bkpt/system-assembly.view.json")
        );
        assert_eq!(view_path(Path::new("board")), Path::new("board.view.json"));
    }

    #[test]
    fn resolve_reports_what_regeneration_moved_or_removed() -> Result<()> {
        let a = assembly()?;
        let member = |id: &str, name: &str| {
            json!({"target": {"occurrence": id}, "recorded": {"name": name, "definition": "d"}})
        };
        let group = |id: &str, name: &str, parent: &str, members: Vec<Value>| {
            json!({"id": id, "name": name, "in": {"occurrence": parent}, "members": members})
        };
        let view: ViewFile = serde_json::from_value(json!({
            "schema": SCHEMA,
            "groups": [
                group("g-00000001", "One gone", "root/Service_IO", vec![
                    member("root/Service_IO/SW2", "SW2"), member("root/Service_IO/GONE", "Gone part")
                ]),
                group("g-00000002", "All gone", "root/Service_IO", vec![member("root/Service_IO/X", "X")]),
                group("g-00000003", "Layer gone", "root/Old", vec![member("root/Old/Y", "Y")]),
                group("g-00000004", "Moved", "root", vec![
                    member("root/Service_IO/J6", "J6"), member("root/FID1", "Fiducial")
                ]),
                group("g-00000005", "Second", "root/Service_IO", vec![
                    member("root/Service_IO/SW2", "SW2"), member("root/Service_IO/FID2", "Fiducial")
                ]),
                group("root/FID1", "Clash", "root", vec![member("root/CH569_MCU", "CH569 MCU")])
            ]
        }))?;
        let resolved = resolve(&view, &a);
        let shown: Vec<(&str, Vec<&str>)> = resolved
            .groups
            .iter()
            .map(|group| (group.key.as_str(), group.members.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(
            shown,
            [
                ("g-00000001", vec!["root/Service_IO/SW2"]),
                ("g-00000004", vec!["root/FID1"]),
                ("g-00000005", vec!["root/Service_IO/FID2"]),
            ]
        );
        let reported: Vec<(usize, Option<usize>)> = resolved
            .issues
            .iter()
            .map(|issue| (issue.entry.index, issue.entry.member))
            .collect();
        assert_eq!(
            reported,
            [(0, Some(1)), (1, None), (2, None), (3, Some(0)), (4, Some(0)), (5, None)]
        );
        assert!(resolved.issues.iter().any(|issue| issue.text.contains("Gone part [root/Service_IO/GONE]")));
        assert!(resolved.issues.iter().any(|issue| issue.text.contains("no longer in the layer")));
        assert!(resolved.issues.iter().any(|issue| issue.text.contains("already in the group \"One gone\"")));
        assert!(resolved.issues.iter().any(|issue| issue.text.contains("also a part of the graph")));
        let written: Value = serde_json::from_slice(&to_bytes(&view)?)?;
        assert_eq!(written["groups"].as_array().map(Vec::len), Some(6));
        Ok(())
    }

    #[test]
    fn an_edit_past_the_reopen_limits_is_refused_and_leaves_the_view() -> Result<()> {
        let a = assembly()?;
        let mut full = ViewFile::default();
        for index in 0..MAX_ALIASES {
            full.aliases.push(Entry::Opaque(json!({"target": {"occurrence": format!("gone/{index}")}, "name": "x"})));
        }
        let refusal = apply(
            &full,
            &a,
            &["root".into()],
            Op::Alias { occurrence: "root/FID1".into(), name: "Mark".into() },
        );
        assert_eq!(refusal.err(), Some(Refusal::TooLarge));
        let mut heavy = ViewFile::default();
        heavy.rest.insert("declared".into(), Value::String("y".repeat(MAX_BYTES - 200)));
        assert!(to_bytes(&heavy)?.len() <= MAX_BYTES);
        let refusal = apply(
            &heavy,
            &a,
            &["root".into()],
            Op::Alias { occurrence: "root/FID1".into(), name: "A much longer name than fits".into() },
        );
        assert_eq!(refusal.err(), Some(Refusal::TooLarge));
        assert!(parse(&to_bytes(&heavy)?).is_ok(), "what is kept still reopens");
        Ok(())
    }

    #[test]
    fn showing_one_copy_of_a_part_hidden_by_kind_keeps_the_others_hidden() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned()];
        let by_kind = apply(&ViewFile::default(), &a, &open, Op::Hide(vec![Target::Definition("part.fid".into())]))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let shown = apply(&by_kind, &a, &open, Op::Unhide(vec!["root/FID1".into()]))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resolved = resolve(&shown, &a);
        assert!(!resolved.hidden.contains("root/FID1"));
        assert!(resolved.hidden.contains("root/Service_IO/FID2"), "the other copy stays hidden");
        let reopened = parse(&to_bytes(&shown)?).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert!(resolve(&reopened, &a).hidden.contains("root/Service_IO/FID2"));
        Ok(())
    }

    #[test]
    fn removing_members_dissolves_a_group_of_one_with_its_hidden_entry() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned()];
        let mut view = grouped(&a)?;
        let node = {
            let topology = Topology::viewed(&a, &view, true);
            topology.branches("root/Service_IO").first().cloned().ok_or_else(|| anyhow::anyhow!("no group"))?
        };
        let key = Topology::viewed(&a, &view, true).group(&node).map(|g| g.key.clone()).ok_or_else(|| anyhow::anyhow!("no key"))?;
        view = apply(&view, &a, &open, Op::Hide(vec![Target::Group(key.clone())])).map_err(|e| anyhow::anyhow!("{e}"))?;
        let removed = apply(
            &view,
            &a,
            &open,
            Op::RemoveMember { group: node.clone(), occurrences: vec!["root/Service_IO/J6".into()] },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert!(removed.groups.is_empty(), "a group may not drop below two members");
        assert!(removed.hidden.is_empty(), "the hidden entry of the group goes with it");
        let forgotten = apply(
            &view,
            &a,
            &open,
            Op::Forget(EntryRef { section: Section::Group, index: 0, member: None }),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert!(forgotten.groups.is_empty() && forgotten.hidden.is_empty());
        let both = apply(
            &view,
            &a,
            &open,
            Op::RemoveMember {
                group: node,
                occurrences: vec!["root/Service_IO/J6".into(), "root/Service_IO/SW2".into()],
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert!(both.groups.is_empty(), "several members leave in one edit");
        Ok(())
    }

    #[test]
    fn a_recorded_id_beginning_with_a_tilde_is_not_a_group() -> Result<()> {
        let contact = json!({"id": "P", "label": "P", "signal": "P", "at": [0, 0, 0]});
        let a = Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "Hand", "basis": "test", "root": "root",
            "instances": [
                {"id": "root", "definition": "top"},
                {"id": "~sensor", "definition": "part", "parent": "root"}
            ],
            "scenes": [
                {"id": "top", "name": "Top", "parts": [], "links": [], "contacts": [contact.clone()]},
                {"id": "part", "name": "Sensor", "parts": [], "links": [], "contacts": [contact]}
            ]
        }))?)?;
        let topology = Topology::viewed(&a, &ViewFile::default(), false);
        assert!(topology.group("~sensor").is_none());
        assert_eq!(topology.recorded_occurrence("~sensor"), "~sensor");
        let renamed = apply(
            &ViewFile::default(),
            &a,
            &["root".into()],
            Op::Alias { occurrence: "~sensor".into(), name: "Probe".into() },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert_eq!(renamed.aliases.len(), 1, "a rename, not a group rename");
        let b = assembly()?;
        let grouped_view = grouped(&b)?;
        let topology = Topology::viewed(&b, &grouped_view, false);
        let node = topology.children("root/Service_IO").first().cloned().ok_or_else(|| anyhow::anyhow!("no group"))?;
        assert_eq!(topology.recorded_occurrence(&node), "root/Service_IO");
        Ok(())
    }

    #[test]
    fn the_hidden_menu_lists_every_hidden_thing_with_where_it_is() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned()];
        let mut view = grouped(&a)?;
        let key = view
            .groups
            .iter()
            .filter_map(Entry::known)
            .map(|group| group.id.clone())
            .next()
            .ok_or_else(|| anyhow::anyhow!("no group"))?;
        view = apply(
            &view,
            &a,
            &open,
            Op::Hide(vec![
                Target::Occurrence("root/CH569_MCU".into()),
                Target::Group(key.clone()),
                Target::Definition("part.fid".into()),
            ]),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let topology = Topology::viewed(&a, &view, false);
        let rows = hidden_rows(&view, &a, &topology);
        assert_eq!(
            rows,
            [
                HiddenRow {
                    label: "CH569 MCU".into(),
                    location: "BKPT1".into(),
                    show: HiddenShow::Node("root/CH569_MCU".into()),
                },
                HiddenRow {
                    label: "User Controls".into(),
                    location: "BKPT1 › Service IO".into(),
                    show: HiddenShow::Node(group_node(&key)),
                },
                HiddenRow {
                    label: "All 2 × Fiducial".into(),
                    location: "part.fid".into(),
                    show: HiddenShow::Kind("part.fid".into()),
                },
            ]
        );
        assert_eq!(topology.hidden_count(), 4);
        let kind_shown = apply(&view, &a, &open, HiddenShow::Kind("part.fid".into()).op())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert_eq!(kind_shown.hidden.len(), 2, "the whole rule goes in one edit");
        Ok(())
    }

    #[test]
    fn show_everything_empties_the_hidden_entries_and_keeps_names_and_groups() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned()];
        let mut view = grouped(&a)?;
        view = apply(&view, &a, &open, Op::Alias { occurrence: "root/FID1".into(), name: "Mark".into() })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        view = apply(
            &view,
            &a,
            &open,
            Op::Hide(vec![Target::Occurrence("root/CH569_MCU".into()), Target::Definition("part.fid".into())]),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let shown = apply(&view, &a, &open, Op::ShowAll).map_err(|e| anyhow::anyhow!("{e}"))?;
        assert!(shown.hidden.is_empty());
        assert_eq!(shown.aliases, view.aliases);
        assert_eq!(shown.groups, view.groups);
        assert_eq!(Topology::viewed(&a, &shown, false).hidden_count(), 0);
        Ok(())
    }

    #[test]
    fn an_icon_is_set_replaced_and_cleared_as_one_entry_per_target() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned()];
        let set = |view: &ViewFile, target: &str, icon: Option<&str>| {
            apply(view, &a, &open, Op::SetIcon { target: target.into(), icon: icon.map(str::to_owned) })
                .map_err(|e| anyhow::anyhow!("{e}"))
        };
        let powered = set(&ViewFile::default(), "root/Service_IO", Some("power"))?;
        assert_eq!(powered.icons.len(), 1);
        let replaced = set(&powered, "root/Service_IO", Some("icons/pump.icon.json"))?;
        assert_eq!(replaced.icons.len(), 1);
        let resolved = resolve(&replaced, &a);
        assert_eq!(
            resolved.icons,
            [("root/Service_IO".to_owned(), IconRef::File("pump.icon.json".into()), 0)]
        );
        assert!(set(&replaced, "root/Service_IO", None)?.icons.is_empty(), "Default removes the choice");
        assert_eq!(
            apply(&powered, &a, &open, Op::SetIcon { target: "root/FID1".into(), icon: Some("icons/../x.icon.json".into()) }).err(),
            Some(Refusal::UnknownIcon)
        );
        let grouped_view = grouped(&a)?;
        let node = Topology::viewed(&a, &grouped_view, true)
            .branches("root/Service_IO")
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no group"))?;
        let on_group = set(&grouped_view, &node, Some("controls"))?;
        assert!(matches!(on_group.icons.first(), Some(Entry::Known(IconChoice { target: Target::Group(_), .. }))));
        assert_eq!(resolve(&on_group, &a).icons.first().map(|(id, _, _)| id.clone()), Some(node));
        let locked = ViewFile::locked("board.system.view.json".into());
        assert!(matches!(
            apply(&locked, &a, &open, Op::SetIcon { target: "root/FID1".into(), icon: Some("led".into()) }),
            Err(Refusal::Locked { .. })
        ));
        Ok(())
    }

    #[test]
    fn icon_entries_round_trip_and_unresolved_ones_are_kept_and_reported() -> Result<()> {
        let a = assembly()?;
        let text = json!({
            "schema": SCHEMA,
            "aliases": [], "groups": [], "hidden": [],
            "icons": [
                {"target": {"occurrence": "root/CH569_MCU"}, "icon": "processor", "note": "kept"},
                {"target": {"occurrence": "root/Gone"}, "icon": "power"},
                {"target": {"occurrence": "root/FID1"}, "icon": "not-an-icon"},
                {"target": {"occurrence": "root/FID1", "part": "x"}, "icon": "led"}
            ]
        });
        let view = parse(&serde_json::to_vec(&text)?).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let written: Value = serde_json::from_slice(&to_bytes(&view)?)?;
        assert_eq!(written["icons"], text["icons"]);
        let resolved = resolve(&view, &a);
        assert_eq!(resolved.icons.len(), 1);
        let reported: Vec<usize> = resolved
            .issues
            .iter()
            .filter(|issue| issue.entry.section == Section::Icon)
            .map(|issue| issue.entry.index)
            .collect();
        assert_eq!(reported, [1, 2, 3]);
        let edited = apply(&view, &a, &["root".into()], Op::Alias { occurrence: "root/FID1".into(), name: "Mark".into() })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert_eq!(edited.icons, view.icons, "an unrelated edit keeps every icon entry");
        Ok(())
    }

    #[cfg(test)]
    fn refused(refusal: Refusal) -> anyhow::Error {
        anyhow::anyhow!("{refusal}")
    }

    #[cfg(test)]
    fn row_name(parent: &str, members: &[&str], name: &str) -> Op {
        Op::NameRow {
            parent: parent.into(),
            members: members.iter().map(|member| (*member).to_owned()).collect(),
            name: name.into(),
        }
    }

    #[cfg(test)]
    fn shown_rows(view: &ViewFile, a: &Assembly) -> Vec<(String, Vec<String>)> {
        resolve(view, a)
            .row_names
            .into_iter()
            .map(|row| (row.name, row.members))
            .collect()
    }

    #[test]
    fn row_names_round_trip_with_opaque_entries_and_unknown_keys() -> Result<()> {
        let a = assembly()?;
        let text = json!({
            "schema": SCHEMA,
            "aliases": [],
            "groups": [],
            "hidden": [],
            "row_names": [
                {
                    "name": "Inputs",
                    "in": {"occurrence": "root"},
                    "members": [
                        {"target": {"occurrence": "root/FID1"}, "recorded": {"name": "Fiducial", "definition": "part.fid"}},
                        {"target": {"occurrence": "root/FID1", "part": "x"}}
                    ],
                    "note": "kept"
                },
                {"name": "Future", "in": {"layer": "root"}, "members": []}
            ],
            "declared": {"zeta": 1}
        });
        let view = parse(&serde_json::to_vec(&text)?).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert!(matches!(view.row_names.get(1), Some(Entry::Opaque(_))));
        assert!(view.rest.contains_key("declared") && !view.rest.contains_key("row_names"));
        let written: Value = serde_json::from_slice(&to_bytes(&view)?)?;
        assert_eq!(written, text);
        // A Studio without the section keeps it as an unknown top-level key.
        let mut older = text.clone();
        if let Some(object) = older.as_object_mut() {
            let rows = object.remove("row_names").unwrap_or_default();
            object.insert("later_rows".into(), rows);
        }
        let kept = parse(&serde_json::to_vec(&older)?).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(serde_json::from_slice::<Value>(&to_bytes(&kept)?)?, older);
        let resolved = resolve(&view, &a);
        assert_eq!(
            resolved.row_names,
            [ResolvedRowName { parent: "root".into(), name: "Inputs".into(), members: vec!["root/FID1".into()] }]
        );
        let entries: Vec<EntryRef> = resolved.issues.iter().map(|issue| issue.entry).collect();
        assert_eq!(entries, [EntryRef { section: Section::RowName, index: 1, member: None }]);
        Ok(())
    }

    #[test]
    fn naming_a_row_replaces_every_name_sharing_a_member() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned()];
        let core = apply(&ViewFile::default(), &a, &open, row_name("root", &["root/CH569_MCU", "root/FID1"], "Core"))
            .map_err(refused)?;
        let io = apply(&core, &a, &open, row_name("root", &["root/Service_IO"], "  IO  ")).map_err(refused)?;
        let renamed = apply(&io, &a, &open, row_name("root", &["root/FID1"], "Marks")).map_err(refused)?;
        assert_eq!(
            shown_rows(&renamed, &a),
            [
                ("Marks".to_owned(), vec!["root/FID1".to_owned()]),
                ("IO".to_owned(), vec!["root/Service_IO".to_owned()]),
            ],
            "the one name of the row is replaced where it stood"
        );
        let again = apply(&renamed, &a, &open, row_name("root", &["root/FID1"], "Marks")).map_err(refused)?;
        assert_eq!(again, renamed, "the same name again changes nothing");
        let both = apply(&renamed, &a, &open, row_name("root", &["root/FID1", "root/Service_IO"], "All")).map_err(refused)?;
        assert_eq!(
            shown_rows(&both, &a),
            [("All".to_owned(), vec!["root/FID1".to_owned(), "root/Service_IO".to_owned()])],
            "a row that took in two named rows has one name"
        );
        let written: Value = serde_json::from_slice(&to_bytes(&renamed)?)?;
        assert_eq!(
            written["row_names"][0],
            json!({
                "name": "Marks",
                "in": {"occurrence": "root"},
                "members": [{"target": {"occurrence": "root/FID1"}, "recorded": {"name": "Fiducial", "definition": "part.fid"}}]
            })
        );
        let user_controls = grouped(&a)?;
        let inside = ["root".to_owned(), "root/Service_IO".to_owned()];
        let group = Topology::viewed(&a, &user_controls, true)
            .branches("root/Service_IO")
            .iter()
            .find(|id| id.starts_with('~'))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("group missing"))?;
        let with_group = apply(
            &user_controls,
            &a,
            &inside,
            row_name("root/Service_IO", &[group.as_str(), "root/Service_IO/FID2"], "Panel"),
        )
        .map_err(refused)?;
        let panel = [(
            "Panel".to_owned(),
            vec!["root/Service_IO/SW2".to_owned(), "root/Service_IO/J6".to_owned(), "root/Service_IO/FID2".to_owned()],
        )];
        assert_eq!(shown_rows(&with_group, &a), panel, "a group is saved as the modules in it");
        let regrouped = apply(&with_group, &a, &inside, row_name("root/Service_IO", &[group.as_str()], "Controls"))
            .map_err(refused)?;
        assert_eq!(
            shown_rows(&regrouped, &a).iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            ["Controls"],
            "the row is renamed through the group that now draws its modules"
        );
        let ungrouped = apply(&with_group, &a, &inside, Op::Ungroup { group: group.clone() }).map_err(refused)?;
        assert_eq!(shown_rows(&ungrouped, &a), panel, "ungrouping keeps the name on the modules");
        assert!(resolve(&ungrouped, &a).issues.is_empty());
        let cleared = apply(&with_group, &a, &inside, Op::UnnameRow { parent: "root/Service_IO".into(), members: vec![group.clone()] })
            .map_err(refused)?;
        assert!(cleared.row_names.is_empty());
        let within = apply(&user_controls, &a, &inside, row_name(&group, &["root/Service_IO/SW2"], "Switches")).map_err(refused)?;
        assert_eq!(shown_rows(&within, &a).len(), 1);
        let dissolved = apply(&within, &a, &inside, Op::Ungroup { group: group.clone() }).map_err(refused)?;
        assert!(dissolved.row_names.is_empty() && resolve(&dissolved, &a).issues.is_empty(), "a row inside a group goes with the group");
        let cases = [
            (row_name("root", &["root/FID1"], " "), Refusal::EmptyRowName),
            (row_name("root", &["root/FID1"], &"x".repeat(129)), Refusal::InvalidName),
            (row_name("root", &[], "Empty"), Refusal::Gone),
            (row_name("root", &["root/Service_IO/J6"], "Elsewhere"), Refusal::Gone),
            (row_name("root/Gone", &["root/FID1"], "Nowhere"), Refusal::Gone),
        ];
        for (op, refusal) in cases {
            assert_eq!(apply(&io, &a, &open, op).err(), Some(refusal));
        }
        Ok(())
    }

    #[test]
    fn unnaming_a_row_drops_only_names_of_that_layer_sharing_a_member() -> Result<()> {
        let a = assembly()?;
        let open = ["root".to_owned(), "root/Service_IO".to_owned()];
        let view = apply(&ViewFile::default(), &a, &open, row_name("root", &["root/FID1", "root/CH569_MCU"], "Core"))
            .map_err(refused)?;
        let view = apply(&view, &a, &open, row_name("root", &["root/Service_IO"], "IO")).map_err(refused)?;
        let view = apply(&view, &a, &open, row_name("root/Service_IO", &["root/Service_IO/J6"], "Plugs"))
            .map_err(refused)?;
        let unnamed = apply(
            &view,
            &a,
            &open,
            Op::UnnameRow { parent: "root".into(), members: vec!["root/FID1".into()] },
        )
        .map_err(refused)?;
        let names: Vec<String> = shown_rows(&unnamed, &a).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["IO", "Plugs"]);
        Ok(())
    }

    #[test]
    fn a_row_name_whose_layer_or_members_are_gone_is_an_issue_and_can_be_forgotten() -> Result<()> {
        let a = assembly()?;
        let text = json!({
            "schema": SCHEMA,
            "row_names": [
                {"name": "Lost layer", "in": {"occurrence": "root/Removed"}, "members": [{"target": {"occurrence": "root/FID1"}}]},
                {"name": "Lost group", "in": {"group": "g-gone"}, "members": [{"target": {"occurrence": "root/FID1"}}]},
                {"name": "Empty", "in": {"occurrence": "root"}, "members": [{"target": {"occurrence": "root/Removed"}}]},
                {"name": "Kept", "in": {"occurrence": "root"}, "members": [{"target": {"occurrence": "root/FID1"}}]}
            ]
        });
        let view = parse(&serde_json::to_vec(&text)?).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let resolved = resolve(&view, &a);
        assert_eq!(resolved.row_names.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), ["Kept"]);
        let issues: Vec<(usize, &str)> = resolved
            .issues
            .iter()
            .filter(|issue| issue.entry.section == Section::RowName)
            .map(|issue| (issue.entry.index, issue.text.as_str()))
            .collect();
        assert_eq!(issues.len(), 3);
        assert!(issues[0].0 == 0 && issues[0].1.contains("[root/Removed], which is no longer in the graph"), "{issues:?}");
        assert!(issues[1].0 == 1 && issues[1].1.contains("not shown any more"), "{issues:?}");
        assert!(issues[2].0 == 2 && issues[2].1.contains("has no members left in the graph"), "{issues:?}");
        let forgotten = apply(
            &view,
            &a,
            &["root".into()],
            Op::Forget(EntryRef { section: Section::RowName, index: 2, member: None }),
        )
        .map_err(refused)?;
        assert_eq!(forgotten.row_names.len(), 3);
        assert!(resolve(&forgotten, &a).issues.iter().all(|issue| issue.text.contains("Lost")));
        Ok(())
    }

    #[cfg(test)]
    fn charging(id: &str, label: &str) -> Result<Diagram> {
        let mut value = diagram::tests::charging();
        value["id"] = json!(id);
        value["label"] = json!(label);
        value["subject"] = json!("root/Service_IO");
        diagram::tests::diagram(value)
    }

    /// A view file with names, a diagram of a newer Studio and what else that
    /// one wrote.
    #[cfg(test)]
    fn with_a_later_diagram() -> Value {
        json!({
            "schema": SCHEMA,
            "aliases": [{"target": {"occurrence": "root/FID1"}, "name": "Mark"}],
            "groups": [],
            "hidden": [],
            "diagrams": [{"id": "boot", "kind": "sequence", "label": "Boot", "lanes": ["rom", "app"]}],
            "declared": {"zeta": 1}
        })
    }

    #[cfg(test)]
    fn read(value: &Value) -> Result<ViewFile> {
        parse(&serde_json::to_vec(value)?).map_err(|error| anyhow::anyhow!("{error:?}"))
    }

    #[test]
    fn each_edit_of_the_diagrams_reopens_and_its_undo_is_the_file_before_it() -> Result<()> {
        let first = read(&with_a_later_diagram())?;
        let changed = |sha256: &str| {
            let of = |path: &str| SourceFile { path: path.into(), sha256: sha256.repeat(64) };
            vec![of("src/fault.c"), of("src/charge.c")]
        };
        let mut again = charging("charging", "Charging, with a pause")?;
        again.kind = diagram::Kind::Flow;
        for node in &mut again.nodes {
            node.role = None;
        }
        let (one, two) = (charging("charging", "Charging")?, charging("charging-2", "Charging")?);
        let mut checked = one.clone();
        for source in &mut checked.sources {
            source.sha256 = "c".repeat(64);
        }
        let ops = [
            DiagramOp::Keep(one.clone()),
            DiagramOp::Keep(two.clone()),
            DiagramOp::Checked { of: one, sources: changed("c") },
            DiagramOp::Replace { old: checked, new: again.clone() },
            DiagramOp::Remove(two),
        ];
        // What `document::Step` holds: the view before each edit.
        let mut history = vec![first.clone()];
        for op in ops {
            let before = history.last().ok_or_else(|| anyhow::anyhow!("no view"))?;
            let next = apply_diagrams(before, op).map_err(refused)?;
            assert_ne!(next, *before);
            assert_eq!(read(&serde_json::from_slice(&to_bytes(&next)?)?)?, next, "it opens again as it was written");
            let written: Value = serde_json::from_slice(&to_bytes(&next)?)?;
            for section in ["aliases", "declared"] {
                assert_eq!(written[section], with_a_later_diagram()[section]);
            }
            assert_eq!(written["diagrams"][0], with_a_later_diagram()["diagrams"][0], "the diagram of a newer Studio stays as it was");
            history.push(next);
        }
        let ids = |view: &ViewFile| view.diagrams.iter().filter_map(Entry::known).map(|diagram| diagram.id.clone()).collect::<Vec<_>>();
        let shown: Vec<Vec<String>> = history.iter().map(ids).collect();
        assert_eq!(shown, [vec![], vec!["charging"], vec!["charging", "charging-2"], vec!["charging", "charging-2"], vec!["charging", "charging-2"], vec!["charging"]]);
        let a = assembly()?;
        let digests = |view: &ViewFile| drawn_diagram(view, &a, "charging").map(|diagram| diagram.sources.iter().map(|source| (source.path.clone(), source.sha256.clone())).collect::<Vec<_>>());
        assert_eq!(
            history.get(3).and_then(digests),
            Some(vec![("src/charge.c".to_owned(), "c".repeat(64)), ("src/fault.c".to_owned(), "c".repeat(64))]),
            "the digests change and the order of the files does not"
        );
        assert_eq!(history.get(4).and_then(|view| drawn_diagram(view, &a, "charging")), Some(&again));
        assert_eq!(serde_json::from_slice::<Value>(&to_bytes(&first)?)?, with_a_later_diagram(), "undone to the first, the file is what it was");
        Ok(())
    }

    #[test]
    fn a_check_that_finds_the_files_as_they_were_is_no_edit() -> Result<()> {
        let of = charging("charging", "Charging")?;
        let kept = apply_diagrams(&ViewFile::default(), DiagramOp::Keep(of.clone())).map_err(refused)?;
        let mut sources = of.sources.clone();
        sources.reverse();
        assert_eq!(apply_diagrams(&kept, DiagramOp::Checked { of, sources }).map_err(refused)?, kept);
        Ok(())
    }

    #[test]
    fn a_diagram_with_something_a_newer_studio_added_is_kept_as_it_is_and_not_drawn() -> Result<()> {
        let a = assembly()?;
        let mut noted = serde_json::to_value(charging("charging", "Charging")?)?;
        noted["regions"] = json!({"zeta": 1, "alpha": [2]});
        let mut value = with_a_later_diagram();
        value["diagrams"] = json!([noted]);
        let view = read(&value)?;
        let (drawn, issues) = diagrams(&view, &a);
        assert!(drawn.is_empty() && issues.iter().map(|issue| issue.text.as_str()).eq([format!("A diagram {OPAQUE}").as_str()]), "{issues:?}");
        assert_eq!(serde_json::to_string(&serde_json::from_slice::<Value>(&to_bytes(&view)?)?)?, serde_json::to_string(&value)?);
        let (old, new) = (charging("charging", "Charging")?, charging("charging", "Charging again")?);
        assert_eq!(apply_diagrams(&view, DiagramOp::Replace { old, new }).err(), Some(Refusal::DiagramChanged { id: "charging".into() }));
        let forgotten = apply(&view, &a, &["root".into()], Op::Forget(EntryRef { section: Section::Diagram, index: 0, member: None })).map_err(refused)?;
        assert!(forgotten.diagrams.is_empty());
        Ok(())
    }

    #[test]
    fn a_view_file_from_before_diagrams_is_written_without_the_section() -> Result<()> {
        let mut older = with_a_later_diagram();
        if let Some(object) = older.as_object_mut() {
            object.shift_remove("diagrams");
        }
        let view = read(&older)?;
        assert!(view.diagrams.is_empty());
        assert_eq!(serde_json::from_slice::<Value>(&to_bytes(&view)?)?, older);
        let kept = apply_diagrams(&view, DiagramOp::Keep(charging("charging", "Charging")?)).map_err(refused)?;
        assert!(!kept.is_empty());
        let emptied = apply_diagrams(&kept, DiagramOp::Remove(charging("charging", "Charging")?)).map_err(refused)?;
        assert_eq!(to_bytes(&emptied)?, to_bytes(&view)?);
        Ok(())
    }

    #[test]
    fn an_edit_of_a_diagram_that_cannot_be_written_is_refused() -> Result<()> {
        let kept = apply_diagrams(&read(&with_a_later_diagram())?, DiagramOp::Keep(charging("charging", "Charging")?)).map_err(refused)?;
        let refusal = |view: &ViewFile, op: DiagramOp| apply_diagrams(view, op).err();
        assert_eq!(refusal(&kept, DiagramOp::Keep(charging("charging", "Other")?)), Some(Refusal::DiagramKept { id: "charging".into() }));
        assert_eq!(
            refusal(&kept, DiagramOp::Keep(charging("boot", "Boot")?)),
            Some(Refusal::DiagramKept { id: "boot".into() }),
            "the id of a diagram this version cannot read is taken too"
        );
        let (boot, gone) = (charging("boot", "Boot")?, charging("gone", "Gone")?);
        for (id, op) in [
            ("boot", DiagramOp::Replace { old: boot.clone(), new: boot.clone() }),
            ("boot", DiagramOp::Remove(boot)),
            ("gone", DiagramOp::Checked { sources: gone.sources.clone(), of: gone }),
        ] {
            assert_eq!(refusal(&kept, op), Some(Refusal::DiagramChanged { id: id.into() }));
        }
        let of = charging("charging", "Charging")?;
        let mut other_files = of.sources.clone();
        other_files.truncate(1);
        assert_eq!(
            refusal(&kept, DiagramOp::Checked { of, sources: other_files }),
            Some(Refusal::Diagram("sources does not have src/fault.c".into())),
            "a diagram is checked as a whole or not"
        );
        let mut empty = charging("other", "Other")?;
        empty.nodes.clear();
        assert_eq!(refusal(&kept, DiagramOp::Keep(empty)), Some(Refusal::Diagram("a diagram needs at least one state".into())));
        let locked = ViewFile::locked("board.system.view.json".into());
        assert_eq!(refusal(&locked, DiagramOp::Remove(charging("charging", "Charging")?)), Some(Refusal::Locked { file: "board.system.view.json".into() }));
        Ok(())
    }

    #[test]
    fn of_entries_with_one_id_only_the_one_that_is_drawn_is_edited() -> Result<()> {
        let a = assembly()?;
        let mut elsewhere = charging("charging", "Of a removed module")?;
        elsewhere.subject = "root/Removed".into();
        let (shown, twice) = (charging("charging", "Charging")?, charging("charging", "Twice")?);
        let mut view = ViewFile::default();
        view.diagrams.extend([&elsewhere, &shown, &twice].map(|diagram| Entry::Known(diagram.clone())));
        let of = drawn_diagram(&view, &a, "charging").cloned().ok_or_else(|| anyhow::anyhow!("a diagram"))?;
        assert_eq!(of, shown);

        let mut sources = of.sources.clone();
        for source in &mut sources {
            source.sha256 = "c".repeat(64);
        }
        let checked = Diagram { sources: sources.clone(), ..of.clone() };
        let again = charging("charging", "Charging again")?;
        let after = |op: DiagramOp| -> Result<Vec<Diagram>> {
            Ok(apply_diagrams(&view, op).map_err(refused)?.diagrams.iter().filter_map(Entry::known).cloned().collect())
        };
        assert_eq!(after(DiagramOp::Checked { of: of.clone(), sources })?, [elsewhere.clone(), checked, twice.clone()]);
        assert_eq!(after(DiagramOp::Replace { old: of.clone(), new: again.clone() })?, [elsewhere.clone(), again, twice.clone()]);
        assert_eq!(after(DiagramOp::Remove(of))?, [elsewhere, twice]);
        Ok(())
    }

    #[test]
    fn a_view_file_holds_128_diagrams() -> Result<()> {
        let mut view = ViewFile::default();
        for number in 0..MAX_DIAGRAMS {
            view.diagrams.push(Entry::Known(charging(&format!("d{number}"), "Charging")?));
        }
        assert!(parse(&to_bytes(&view)?).is_ok());
        assert_eq!(apply_diagrams(&view, DiagramOp::Keep(charging("one-more", "Charging")?)).err(), Some(Refusal::TooLarge));
        view.diagrams.push(Entry::Known(charging("one-more", "Charging")?));
        assert!(matches!(parse(&to_bytes(&view)?), Err(Unreadable::Broken(reason)) if reason.contains("128 diagrams")));
        Ok(())
    }

    #[test]
    fn a_new_diagram_gets_an_id_no_other_has() -> Result<()> {
        let view = read(&with_a_later_diagram())?;
        assert_eq!(view.fresh_diagram_id("Boot", &HashSet::new()), "boot-2", "a diagram this version cannot read has its id too");
        assert_eq!((view.fresh_diagram_id("Motor: start, stop", &HashSet::new()), view.fresh_diagram_id("\u{2731}", &HashSet::from(["diagram-2".to_owned()]))), ("motor-start-stop".to_owned(), "diagram".to_owned()));
        Ok(())
    }

    #[test]
    fn a_diagram_that_is_not_shown_says_why_and_can_be_forgotten() -> Result<()> {
        let a = assembly()?;
        let mut view = read(&with_a_later_diagram())?;
        let mut gone = charging("gone", "Of a removed module")?;
        gone.subject = "root/Removed".into();
        let mut broken = charging("broken", "By hand")?;
        broken.edges[0].to = "nowhere".into();
        for diagram in [charging("charging", "Charging")?, gone, broken, charging("charging", "Twice")?, charging("last", "Last")?] {
            view.diagrams.push(Entry::Known(diagram));
        }
        let (drawn, issues) = diagrams(&view, &a);
        assert_eq!(drawn.iter().map(|diagram| diagram.label.as_str()).collect::<Vec<_>>(), ["Charging", "Last"]);
        let texts: Vec<(usize, &str)> = issues.iter().map(|issue| (issue.entry.index, issue.text.as_str())).collect();
        assert_eq!(texts.iter().map(|(index, _)| *index).collect::<Vec<_>>(), [0, 2, 3, 4]);
        for (text, expected) in texts.iter().map(|(_, text)| *text).zip([
            "kept unchanged in the view file",
            "[root/Removed], which is no longer in the graph",
            "\"nowhere\", which is no state",
            "repeats the id charging",
        ]) {
            assert!(text.contains(expected), "{text}");
        }
        assert_eq!(resolve(&view, &a).issues, issues);
        let forgotten = apply(&view, &a, &["root".into()], Op::Forget(EntryRef { section: Section::Diagram, index: 2, member: None })).map_err(refused)?;
        assert_eq!(forgotten.diagrams.len(), 5);
        assert!(diagrams(&forgotten, &a).1.iter().all(|issue| !issue.text.contains("root/Removed")));
        assert_eq!(diagrams(&ViewFile { locked: Some("x".into()), ..view.clone() }, &a), (Vec::new(), Vec::new()));
        Ok(())
    }
}