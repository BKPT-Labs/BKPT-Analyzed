// SPDX-License-Identifier: GPL-3.0-or-later
use super::view_file::Entry;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fmt,
    io::Read as _,
    path::{Path, PathBuf},
};

pub const SCHEMA: &str = "bkpt.system-links.v1";
/// The version a links file takes when a hand edit first stores `planned`
/// or `intent`. A file never goes back to v1 once written as v2.
pub const SCHEMA_V2: &str = "bkpt.system-links.v2";
const SCHEMA_FAMILY: &str = "bkpt.system-links.v";
pub const MAX_INTENT_BYTES: usize = 4096;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_LINKS: usize = 2048;
const MAX_PATH_BYTES: usize = 1024;
const MAX_ROLE_BYTES: usize = 64;
const MAX_SYMBOL_BYTES: usize = 256;
const MAX_LOCATOR_BYTES: usize = 512;

/// What the engineer and the agent linked to the design's modules: files,
/// symbols and documents, each with evidence in the design's own trust
/// model. The design engine reads it beside the design. Entries this
/// version does not know are kept unchanged when it is written.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct LinksFile {
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<String>,
    /// Firmware bindings and functions are not edited by this version, so
    /// they are carried as written.
    #[serde(default)]
    pub firmware: Vec<Value>,
    #[serde(default)]
    pub links: Vec<Entry<Link>>,
    #[serde(default)]
    pub functions: Vec<Value>,
    #[serde(default)]
    pub evidence: Map<String, Value>,
    /// Hand edits: modules, points and wires added, recorded wires disputed.
    #[serde(default, skip_serializing_if = "super::declared::Declared::is_empty")]
    pub declared: super::declared::Declared,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
    /// The file name of a links file Studio could not read or that a newer
    /// Studio wrote. Edits are refused so that file is never overwritten.
    #[serde(skip)]
    pub locked: Option<String>,
}

impl Default for LinksFile {
    fn default() -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            design: None,
            firmware: Vec::new(),
            links: Vec::new(),
            functions: Vec::new(),
            evidence: Map::new(),
            declared: Default::default(),
            rest: Map::new(),
            locked: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Link {
    pub id: String,
    pub subject: Subject,
    pub role: String,
    pub target: LinkTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub evidence: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Subject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct LinkTarget {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl Subject {
    /// The id of the definition it names, and the revision if it says one.
    pub fn definition(&self) -> Option<(&str, Option<&str>)> {
        let definition = self.definition.as_ref()?;
        let id = definition.get("id").unwrap_or(definition).as_str()?;
        Some((id, definition.get("revision").and_then(Value::as_str)))
    }
}

impl LinksFile {
    pub fn locked(file: String) -> Self {
        Self {
            locked: Some(file),
            ..Self::default()
        }
    }

    pub fn link(&self, id: &str) -> Option<&Link> {
        self.known_links().find(|link| link.id == id)
    }

    pub fn known_links(&self) -> impl Iterator<Item = &Link> {
        self.links.iter().filter_map(|entry| match entry {
            Entry::Known(link) => Some(link),
            Entry::Opaque(_) => None,
        })
    }

    /// The review of a link's evidence, as written.
    pub fn review(&self, link: &Link) -> Option<&str> {
        self.evidence.get(&link.evidence)?.get("review")?.as_str()
    }

    /// What tells a link as it is now from the same id with something else
    /// in it.
    pub fn stated(&self, link: &Link) -> String {
        let of = (&link.subject, &link.target, &link.role, &link.note, self.review(link));
        digest(&serde_json::to_vec(&of).unwrap_or_default())
    }

    /// Every entry of the file that cites `evidence`, known or not.
    pub fn evidence_users(&self, evidence: &str) -> usize {
        let cites = |value: &Value| value.get("evidence").and_then(Value::as_str) == Some(evidence);
        self.links
            .iter()
            .filter(|entry| match entry {
                Entry::Known(link) => link.evidence == evidence,
                Entry::Opaque(value) => cites(value),
            })
            .count()
            + self.firmware.iter().filter(|value| cites(value)).count()
            + self.functions.iter().filter(|value| cites(value)).count()
            + self.declared.citing(evidence)
    }

    fn link_id_taken(&self, id: &str) -> bool {
        self.links.iter().any(|entry| match entry {
            Entry::Known(link) => link.id == id,
            Entry::Opaque(value) => value.get("id").and_then(Value::as_str) == Some(id),
        })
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
                "The links file {file} was written by a newer BKPT Studio ({schema}). It is left untouched and links cannot be added."
            ),
            Self::Broken(error) => format!(
                "The links file {file} could not be read ({error}). It is left untouched and links cannot be added until that file is fixed or removed."
            ),
        }
    }
}

/// Reads any JSON value and fails on the first object that repeats a key.
/// A JSON value would keep only one of the two, so a write would drop the
/// other silently and could bring back an edit the engine had refused.
struct NoRepeatedKeys;

impl<'de> Deserialize<'de> for NoRepeatedKeys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NoRepeatedKeysVisitor)
    }
}

struct NoRepeatedKeysVisitor;

impl<'de> serde::de::Visitor<'de> for NoRepeatedKeysVisitor {
    type Value = NoRepeatedKeys;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("JSON")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(NoRepeatedKeys)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(NoRepeatedKeys)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(NoRepeatedKeys)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(NoRepeatedKeys)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(NoRepeatedKeys)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(NoRepeatedKeys)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<NoRepeatedKeys>()?.is_some() {}
        Ok(NoRepeatedKeys)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut keys = std::collections::HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key.clone()) {
                return Err(serde::de::Error::custom(format!("{REPEATED_KEY}\"{key}\"")));
            }
            map.next_value::<NoRepeatedKeys>()?;
        }
        Ok(NoRepeatedKeys)
    }
}

const REPEATED_KEY: &str = "it repeats the key ";

/// The key an object of `bytes` repeats, if any.
pub fn repeated_key(bytes: &[u8]) -> Option<String> {
    let error = serde_json::from_slice::<NoRepeatedKeys>(bytes).err()?;
    let text = error.to_string();
    let start = text.find(REPEATED_KEY)?;
    let rest = text.get(start..)?;
    Some(rest.split(" at line").next().unwrap_or(rest).to_owned())
}

/// Whether the graph engine Studio uses reads links v2 files. Set once the
/// engine says what it can do; an older engine cannot read a v2 file, so
/// Studio then leaves one untouched as it did before v2 existed.
static ENGINE_READS_V2: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_engine_reads_v2(reads: bool) {
    ENGINE_READS_V2.store(reads, std::sync::atomic::Ordering::Relaxed);
}

pub fn parse(bytes: &[u8]) -> Result<LinksFile, Unreadable> {
    parse_for(bytes, ENGINE_READS_V2.load(std::sync::atomic::Ordering::Relaxed))
}

/// `parse` for an engine that reads links v2 files or not.
pub fn parse_for(bytes: &[u8], engine_reads_v2: bool) -> Result<LinksFile, Unreadable> {
    let broken = |error: String| Unreadable::Broken(error);
    if bytes.len() > MAX_BYTES {
        return Err(broken("it exceeds 1 MiB".into()));
    }
    if let Some(repeated) = repeated_key(bytes) {
        return Err(broken(repeated));
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|error| broken(error.to_string()))?;
    let schema = value
        .get("schema")
        .and_then(Value::as_str)
        .ok_or_else(|| broken("it has no schema".into()))?;
    if schema == SCHEMA_V2 && !engine_reads_v2 {
        return Err(Unreadable::Newer(schema.to_owned()));
    }
    if schema != SCHEMA && schema != SCHEMA_V2 {
        return Err(if schema.starts_with(SCHEMA_FAMILY) {
            Unreadable::Newer(schema.to_owned())
        } else {
            broken(format!("unknown schema {schema}"))
        });
    }
    let file: LinksFile = serde_json::from_value(value).map_err(|error| broken(error.to_string()))?;
    if file.links.len() > MAX_LINKS {
        return Err(broken(format!("it holds more than {MAX_LINKS} links")));
    }
    Ok(file)
}

pub fn to_bytes(file: &LinksFile) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(file)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The links file of a design: `board.system.json` has `board.system.links.json`.
pub fn links_path(design: &Path) -> PathBuf {
    design.with_extension("links.json")
}

/// What a new link says, checked by `apply`.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkRequest {
    pub occurrence: String,
    pub contact: Option<String>,
    /// Relative to the project folder, with forward slashes.
    pub path: String,
    pub symbol: Option<String>,
    pub role: String,
    /// The digest of the linked file when the link was made.
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LinkOp {
    /// The engineer states a link: accepted at once.
    Declare { request: LinkRequest, note: Option<String> },
    /// The agent proposes a link from what it read: unreviewed until the
    /// engineer accepts it.
    Propose { request: LinkRequest, basis: String },
    Accept { id: String },
    /// The engineer states what the file is to the module: that accepts it.
    SetRole { id: String, role: String },
    /// The engineer disputes a link: the engine never returns it again.
    Dismiss { id: String },
    Remove { id: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    Locked { file: String },
    TooLarge,
    Gone { id: String },
    NoEvidence { id: String },
    Path(&'static str),
    Role,
    /// Another link says it already.
    SameRole,
    Symbol,
    Basis,
    Subject,
    /// The links file is not the one the engineer reviewed.
    Changed,
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked { file } => write!(
                formatter,
                "The links file {file} could not be read or was written by a newer BKPT Studio, so it is left untouched."
            ),
            Self::TooLarge => write!(
                formatter,
                "The links file would hold more than {MAX_LINKS} links or exceed 1 MiB."
            ),
            Self::Gone { id } => write!(formatter, "There is no link {id} in the links file."),
            Self::NoEvidence { id } => write!(
                formatter,
                "The link {id} cites evidence that is not in the links file, so its review cannot change."
            ),
            Self::Path(why) => write!(formatter, "path {why}"),
            Self::Role => write!(
                formatter,
                "role must be a short id such as implements, drives, reads, configures, tests, schematic, datasheet, documents or notes"
            ),
            Self::SameRole => write!(formatter, "The file is linked with that role already."),
            Self::Symbol => write!(
                formatter,
                "symbol must be one identifier (letters, digits and _, not starting with a digit)"
            ),
            Self::Basis => write!(
                formatter,
                "basis must say what you read that supports the link, on one line of 1 to {MAX_LOCATOR_BYTES} bytes, with no control or text direction characters"
            ),
            Self::Subject => write!(formatter, "instance and contact must be ids bkpt_system reports"),
            Self::Changed => write!(formatter, "{ENGINEER_CONFLICT}"),
        }
    }
}

/// The label rule of the design engine, which the engineer sees text by:
/// one line of at most 512 bytes, not blank, with no control characters
/// and no characters that change the direction text is shown in.
pub fn plain_label(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_LOCATOR_BYTES
        && !text
            .chars()
            .any(|character| character.is_control() || is_direction_control(character))
}

pub fn is_direction_control(character: char) -> bool {
    matches!(
        character,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// The intent rule of the design engine: 1 to 4096 bytes, not blank, line
/// breaks allowed, no other control characters and no characters that
/// change the direction text is shown in. Line breaks are stored as LF
/// (the engine refuses CR); the text is otherwise kept as written.
pub fn checked_intent(text: &str) -> Result<String, String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.as_str();
    let line_break = |character: char| character == '\n';
    if text.trim().is_empty()
        || text.len() > MAX_INTENT_BYTES
        || text
            .chars()
            .any(|character| (character.is_control() && !line_break(character)) || is_direction_control(character))
    {
        return Err(format!(
            "The intent must be text of 1 to {MAX_INTENT_BYTES} bytes, not blank. Line breaks are allowed; other control characters and text direction characters are not."
        ));
    }
    Ok(text.to_owned())
}

impl LinksFile {
    /// Marks the file as links v2 because an entry now stores `planned` or
    /// `intent`. A v2 file stays v2.
    pub fn upgrade_to_v2(&mut self) {
        if self.schema == SCHEMA {
            self.schema = SCHEMA_V2.to_owned();
        }
    }

    /// Whether any hand edit stores a field only links v2 has.
    pub fn has_v2_fields(&self) -> bool {
        let v2 = |entry: &Value| entry.get("planned").is_some() || entry.get("intent").is_some();
        let declared = &self.declared;
        declared.modules.iter().any(|module| {
            v2(module)
                || module
                    .get("contacts")
                    .and_then(Value::as_array)
                    .is_some_and(|contacts| contacts.iter().any(v2))
        }) || declared.contacts.iter().any(v2)
            || declared.relations.iter().any(v2)
    }
}

/// A target path as the links file stores it: relative to the project
/// folder, forward slashes, nothing that could leave the folder.
pub fn checked_path(path: &str) -> Result<(), Refusal> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err(Refusal::Path("must name a file, in at most 1024 bytes"));
    }
    if !plain_label(path) {
        return Err(Refusal::Path("must be plain text on one line, at most 512 bytes"));
    }
    if path.contains('\\') {
        return Err(Refusal::Path("must use forward slashes"));
    }
    if path.starts_with('/') || path.contains(':') {
        return Err(Refusal::Path("must be relative to the project folder, not absolute"));
    }
    if path.chars().any(char::is_control) {
        return Err(Refusal::Path("must be plain text"));
    }
    for segment in path.split('/') {
        match segment {
            "" => return Err(Refusal::Path("must not have an empty segment")),
            "." | ".." => return Err(Refusal::Path("must not contain . or .. segments")),
            _ => {}
        }
    }
    Ok(())
}

fn checked_role(role: &str) -> Result<(), Refusal> {
    let mut characters = role.chars();
    let starts = characters.next().is_some_and(|first| first.is_ascii_alphabetic());
    if starts
        && role.len() <= MAX_ROLE_BYTES
        && plain_label(role)
        && characters.all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.'))
    {
        Ok(())
    } else {
        Err(Refusal::Role)
    }
}

fn checked_symbol(symbol: &str) -> Result<(), Refusal> {
    let mut characters = symbol.chars();
    let starts = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_');
    if starts
        && symbol.len() <= MAX_SYMBOL_BYTES
        && plain_label(symbol)
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        Ok(())
    } else {
        Err(Refusal::Symbol)
    }
}

fn checked_basis(basis: &str) -> Result<&str, Refusal> {
    if !plain_label(basis) {
        return Err(Refusal::Basis);
    }
    Ok(basis.trim())
}

/// Everything about a request that needs neither the graph nor the disk.
pub fn checked_request(request: &LinkRequest) -> Result<(), Refusal> {
    if !plain_label(&request.occurrence) || request.contact.as_deref().is_some_and(|contact| !plain_label(contact)) {
        return Err(Refusal::Subject);
    }
    checked_path(&request.path)?;
    checked_role(&request.role)?;
    if let Some(symbol) = &request.symbol {
        checked_symbol(symbol)?;
    }
    Ok(())
}

pub fn checked_proposal(request: &LinkRequest, basis: &str) -> Result<(), Refusal> {
    checked_request(request)?;
    checked_basis(basis)?;
    Ok(())
}

pub fn fresh_id(prefix: &str, taken: impl Fn(&str) -> bool) -> String {
    loop {
        let id = format!("{prefix}-{:08x}", (uuid::Uuid::new_v4().as_u128() >> 96) as u32);
        if !taken(&id) {
            return id;
        }
    }
}

fn same_link(link: &Link, request: &LinkRequest) -> bool {
    link.subject.occurrence.as_deref() == Some(request.occurrence.as_str())
        && link.subject.definition.is_none()
        && link.subject.relation.is_none()
        && link.subject.contact == request.contact
        && link.role == request.role
        && link.target.path == request.path
        && link.target.symbol == request.symbol
}

/// The result of one edit: the file to write and the link it concerns.
#[derive(Debug, PartialEq)]
pub struct Applied {
    pub file: LinksFile,
    pub id: String,
    /// False when the same link was in the file already and nothing changed.
    pub created: bool,
}

fn add(next: &mut LinksFile, request: LinkRequest, note: Option<String>, evidence: Value) -> String {
    let evidence_id = fresh_id("ev", |id| next.evidence.contains_key(id));
    next.evidence.insert(evidence_id.clone(), evidence);
    push_link(next, request, note, evidence_id)
}

fn push_link(next: &mut LinksFile, request: LinkRequest, note: Option<String>, evidence_id: String) -> String {
    let id = fresh_id("link", |id| next.link_id_taken(id));
    next.links.push(Entry::Known(Link {
        id: id.clone(),
        subject: Subject {
            occurrence: Some(request.occurrence),
            definition: None,
            contact: request.contact,
            relation: None,
            rest: Map::new(),
        },
        role: request.role,
        target: LinkTarget {
            path: request.path,
            symbol: request.symbol,
            line: None,
            page: None,
            locator: None,
            sha256: request.sha256,
            rest: Map::new(),
        },
        note,
        evidence: evidence_id,
        rest: Map::new(),
    }));
    id
}

/// Gives the link its own copy of its evidence when other entries cite the
/// same record, so a review of one link never changes another.
fn set_review(next: &mut LinksFile, id: &str, review: &str) -> Result<(), Refusal> {
    let evidence = next
        .link(id)
        .ok_or_else(|| Refusal::Gone { id: id.to_owned() })?
        .evidence
        .clone();
    let mut record = next
        .evidence
        .get(&evidence)
        .cloned()
        .filter(Value::is_object)
        .ok_or_else(|| Refusal::NoEvidence { id: id.to_owned() })?;
    record["review"] = json!(review);
    if next.evidence_users(&evidence) > 1 {
        let own = fresh_id("ev", |taken| next.evidence.contains_key(taken));
        next.evidence.insert(own.clone(), record);
        if let Some(link) = next.links.iter_mut().find_map(|entry| match entry {
            Entry::Known(link) if link.id == id => Some(link),
            _ => None,
        }) {
            link.evidence = own;
        }
    } else {
        next.evidence.insert(evidence, record);
    }
    Ok(())
}

pub fn within_limits(file: &LinksFile) -> bool {
    file.links.len() <= MAX_LINKS && to_bytes(file).is_ok_and(|bytes| bytes.len() <= MAX_BYTES)
}

/// One edit of the links file, refused when the file is locked or would
/// grow past its limits. A link already in the file is not added again.
pub fn apply(file: &LinksFile, op: LinkOp) -> Result<Applied, Refusal> {
    if let Some(locked) = &file.locked {
        return Err(Refusal::Locked { file: locked.clone() });
    }
    let mut next = file.clone();
    let id = match op {
        LinkOp::Declare { request, note } => {
            checked_request(&request)?;
            if let Some(existing) = file.known_links().find(|link| same_link(link, &request)) {
                let id = existing.id.clone();
                if file.review(existing) == Some("accepted") {
                    return Ok(Applied { file: next, id, created: false });
                }
                // The engineer states a link the agent proposed or one
                // dismissed before: stating it is accepting it.
                set_review(&mut next, &id, "accepted")?;
                if !within_limits(&next) {
                    return Err(Refusal::TooLarge);
                }
                return Ok(Applied { file: next, id, created: true });
            }
            let evidence = json!({"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio, System Graph"});
            add(&mut next, request, note, evidence)
        }
        LinkOp::Propose { request, basis } => {
            checked_request(&request)?;
            let basis = checked_basis(&basis)?;
            if let Some(existing) = file.known_links().find(|link| same_link(link, &request)) {
                return Ok(Applied { file: next, id: existing.id.clone(), created: false });
            }
            let evidence = json!({"origin": "inference", "review": "unreviewed", "source": "agent", "locator": basis});
            add(&mut next, request, None, evidence)
        }
        LinkOp::Accept { id } => {
            set_review(&mut next, &id, "accepted")?;
            id
        }
        LinkOp::SetRole { id, role } => {
            checked_role(&role)?;
            let link = file.link(&id).ok_or_else(|| Refusal::Gone { id: id.clone() })?;
            // A dismissed link says nothing, and what the file was when it was
            // linked makes no other link of it.
            let again = |other: &Link| {
                let (of, to) = (&other.target, &link.target);
                other.id != id
                    && other.role == role
                    && other.subject == link.subject
                    && (&of.path, &of.symbol) == (&to.path, &to.symbol)
                    && file.review(other) != Some("disputed")
            };
            if file.known_links().any(again) {
                return Err(Refusal::SameRole);
            }
            set_review(&mut next, &id, "accepted")?;
            for entry in &mut next.links {
                if let Entry::Known(link) = entry
                    && link.id == id
                {
                    link.role = role.clone();
                }
            }
            id
        }
        LinkOp::Dismiss { id } => {
            set_review(&mut next, &id, "disputed")?;
            id
        }
        LinkOp::Remove { id } => {
            // An entry the engine reports invalid may be one this version
            // cannot read; the engineer removes it by its id all the same.
            let entry_id = |entry: &Entry<Link>| match entry {
                Entry::Known(link) => Some(link.id.clone()),
                Entry::Opaque(value) => value.get("id").and_then(Value::as_str).map(str::to_owned),
            };
            // When entries share an id, the engine flags the later ones:
            // the last is the one removed, and the first stays with its
            // evidence.
            let position = file
                .links
                .iter()
                .rposition(|entry| entry_id(entry).as_deref() == Some(id.as_str()))
                .ok_or_else(|| Refusal::Gone { id: id.clone() })?;
            let evidence = file.links.get(position).and_then(|entry| match entry {
                Entry::Known(link) => Some(link.evidence.clone()),
                Entry::Opaque(value) => value.get("evidence").and_then(Value::as_str).map(str::to_owned),
            });
            next.links.remove(position);
            if let Some(evidence) = evidence
                && next.evidence_users(&evidence) == 0
            {
                next.evidence.remove(&evidence);
            }
            id
        }
    };
    if !within_limits(&next) {
        return Err(Refusal::TooLarge);
    }
    Ok(Applied { file: next, id, created: true })
}

/// A links file as read beside a design. A file that cannot be read is
/// locked, never replaced.
#[derive(Debug)]
pub struct Loaded {
    pub file: LinksFile,
    /// The digest of the bytes read; `None` when there is no file.
    pub hash: Option<String>,
    pub warning: Option<String>,
}

fn file_name(path: &Path) -> String {
    super::view_file::file_name(path)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read_capped(path: &Path) -> anyhow::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "it is not a regular file");
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= MAX_BYTES, "it exceeds 1 MiB");
    Ok(bytes)
}

pub fn load(path: &Path) -> Loaded {
    let name = file_name(path);
    let refused = |hash: Option<String>, reason: Unreadable| Loaded {
        file: LinksFile::locked(name.clone()),
        hash,
        warning: Some(reason.warning(&name)),
    };
    match path.try_exists() {
        Ok(false) => {
            return Loaded {
                file: LinksFile::default(),
                hash: None,
                warning: None,
            };
        }
        Ok(true) => {}
        Err(error) => return refused(None, Unreadable::Broken(error.to_string())),
    }
    let bytes = match read_capped(path) {
        Ok(bytes) => bytes,
        Err(error) => return refused(None, Unreadable::Broken(format!("{error:#}"))),
    };
    let hash = Some(digest(&bytes));
    match parse(&bytes) {
        Ok(file) => Loaded { file, hash, warning: None },
        Err(reason) => refused(hash, reason),
    }
}

/// Writes `file` only while the file on disk still has the digest it was
/// read with (`None`: there was none). A change in between is a conflict
/// and nothing is written. Returns the digest written.
pub fn save(path: &Path, file: &LinksFile, expected: Option<&str>) -> anyhow::Result<String> {
    save_with(path, file, expected, AGENT_CONFLICT)
}

/// What the agent is told when the links file changed while it wrote.
pub const AGENT_CONFLICT: &str =
    "The links file changed while the link was being recorded. Nothing was written. Propose the link again.";
/// What the engineer is told when the links file changed under the pane.
pub const ENGINEER_CONFLICT: &str = "The links file changed. Review the link again.";

pub fn save_with(path: &Path, file: &LinksFile, expected: Option<&str>, conflict: &str) -> anyhow::Result<String> {
    if let Some(locked) = &file.locked {
        anyhow::bail!(Refusal::Locked { file: locked.clone() }.to_string());
    }
    let bytes = to_bytes(file)?;
    anyhow::ensure!(bytes.len() <= MAX_BYTES, Refusal::TooLarge.to_string());
    super::sidecar::replace_sidecar(path, &bytes, expected, conflict)?;
    Ok(digest(&bytes))
}

/// A linked file larger than this keeps no digest: hashing it would hold
/// the write for too long, and the digest is a hint, not a requirement.
pub(crate) const MAX_HASHED_BYTES: u64 = 16 * 1024 * 1024;

/// The digest of a project file a link names, refused unless it is a
/// regular file inside the project folder. `None` for a file too large to
/// hash.
pub fn target_file(root: &Path, relative: &str) -> anyhow::Result<Option<String>> {
    use anyhow::Context as _;
    checked_path(relative).map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    let root = std::fs::canonicalize(root).context("Cannot read the project folder")?;
    let resolved = std::fs::canonicalize(root.join(relative))
        .with_context(|| format!("{relative} is not a file in the project folder"))?;
    anyhow::ensure!(
        resolved.starts_with(&root),
        "{relative} resolves outside the project folder"
    );
    let opened = std::fs::File::open(&resolved).with_context(|| format!("Cannot read {relative}"))?;
    let metadata = opened.metadata()?;
    anyhow::ensure!(metadata.is_file(), "{relative} is not a regular file");
    if metadata.len() > MAX_HASHED_BYTES {
        return Ok(None);
    }
    let hash = hash_reader(opened.take(MAX_HASHED_BYTES + 1)).with_context(|| format!("Cannot read {relative}"))?;
    Ok(Some(hash))
}

fn hash_reader(mut reader: impl std::io::Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(buffer.get(..read).unwrap_or_default());
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// The design file still has the digest a link was planned against.
pub fn design_unchanged(design: &Path, planned: &str) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let opened = std::fs::File::open(design).context("Cannot read the design file")?;
    let current = hash_reader(opened).context("Cannot read the design file")?;
    anyhow::ensure!(
        current == planned,
        "The design file changed after the link was planned. Nothing was recorded. Query the design again."
    );
    Ok(())
}

/// Checks the file a link names and records its digest in the request:
/// it must be a regular file inside the project folder. Run it off the UI
/// thread, before the engineer is asked.
pub fn planned_target(root: &Path, mut request: LinkRequest) -> anyhow::Result<LinkRequest> {
    request.sha256 = target_file(root, &request.path)?;
    Ok(request)
}

/// Records the proposed link of the agent in the links file beside
/// `design`, off the UI thread: the linked file must be in the project
/// folder, and the links file is written only if it did not change since
/// it was read. The agent path plans and writes in two steps, with the
/// engineer asked in between; this is both at once.
#[cfg(any(test, feature = "test-support"))]
pub fn propose_beside(design: &Path, root: &Path, request: LinkRequest, basis: String) -> anyhow::Result<Value> {
    let request = planned_target(root, request)?;
    write_proposal(design, root, None, request, basis)
}

/// Writes a proposal whose target was checked by `planned_target`. With
/// `design_sha256` the design file must still have that digest.
pub fn write_proposal(
    design: &Path,
    root: &Path,
    design_sha256: Option<&str>,
    request: LinkRequest,
    basis: String,
) -> anyhow::Result<Value> {
    if let Some(planned) = design_sha256 {
        design_unchanged(design, planned)?;
    }
    let path = links_path(design);
    super::sidecar::ensure_inside(root, design)?;
    super::sidecar::ensure_inside(root, &path)?;
    let loaded = load(&path);
    if let Some(warning) = loaded.warning {
        anyhow::bail!(warning);
    }
    let applied = apply(&loaded.file, LinkOp::Propose { request, basis })
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    let mut written = applied.file;
    if applied.created {
        if written.design.is_none() {
            written.design = Some(file_name(design));
        }
        save(&path, &written, loaded.hash.as_deref())?;
    }
    let review = written
        .link(&applied.id)
        .and_then(|link| written.review(link))
        .unwrap_or("unreviewed")
        .to_owned();
    let note = match review.as_str() {
        "accepted" => "This link was in the links file already and the engineer accepted it. context returns it.",
        "disputed" => "This link was in the links file already and the engineer dismissed it. context never returns it.",
        _ => "The link is unreviewed. context does not return it until the engineer accepts it; context with exploratory lists it as unreviewed.",
    };
    Ok(json!({
        "link": applied.id,
        "created": applied.created,
        "review": review,
        "links_file": file_name(&path),
        "note": note,
    }))
}

/// A file the engineer picked, as the links file names it: relative to the
/// project folder with forward slashes. Refused outside the folder.
pub fn relative_inside(root: &Path, picked: &Path) -> anyhow::Result<String> {
    use anyhow::Context as _;
    let root = std::fs::canonicalize(root).context("Cannot read the project folder")?;
    let resolved = std::fs::canonicalize(picked)
        .with_context(|| format!("Cannot read {}", picked.display()))?;
    let relative = resolved
        .strip_prefix(&root)
        .map_err(|_| anyhow::anyhow!("Choose a file inside the project folder {}", root.display()))?;
    let segments: Vec<String> = relative
        .components()
        .map(|component| match component {
            std::path::Component::Normal(segment) => segment
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("The file name is not valid text")),
            _ => Err(anyhow::anyhow!("Choose a file inside the project folder")),
        })
        .collect::<anyhow::Result<_>>()?;
    let relative = segments.join("/");
    checked_path(&relative).map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    Ok(relative)
}

/// The roles of a file that describes a module and is no part of it.
pub const DOCUMENT_ROLES: [&str; 4] = ["schematic", "datasheet", "documents", "notes"];

/// The role a link from the engineer gets from the kind of file: source
/// code implements the module, a schematic or drawing is its schematic,
/// anything else documents it.
pub fn role_for(path: &str) -> &'static str {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "s" | "asm" | "rs" | "py" | "ld" | "zig" => "implements",
        "kicad_sch" | "sch" | "schdoc" | "kicad_pcb" | "brd" | "pcbdoc" => "schematic",
        _ => "documents",
    }
}

/// Writes one edit of the links file beside `design`, off the UI thread. A
/// declaration records the digest of its file, which must be inside the
/// project folder. A review or removal carries `seen`, the digest of the
/// links file the engineer looked at, and is refused when the file changed
/// since. The file is written only if it did not change since it was read
/// here.
pub fn edit_beside(design: &Path, root: &Path, op: LinkOp, seen: Option<&str>) -> anyhow::Result<String> {
    let reviews = !matches!(op, LinkOp::Declare { .. });
    edit(design, root, op, |loaded| if reviews { unchanged_since_seen(loaded.hash.as_deref(), seen) } else { Ok(()) })
}

/// The same for the link `id` as a card shows it: `stated` is what
/// `LinksFile::stated` said of it. Other links may have changed since, but a
/// link that took its id is never the one the engineer meant.
pub fn edit_shown_beside(design: &Path, root: &Path, op: LinkOp, (id, stated): (&str, &str)) -> anyhow::Result<String> {
    edit(design, root, op, |loaded| match loaded.file.link(id) {
        Some(link) if loaded.file.stated(link) == stated => Ok(()),
        Some(_) => Err(Refusal::Changed),
        None => Err(Refusal::Gone { id: id.to_owned() }),
    })
}

fn edit(design: &Path, root: &Path, op: LinkOp, expected: impl FnOnce(&Loaded) -> Result<(), Refusal>) -> anyhow::Result<String> {
    let op = match op {
        LinkOp::Declare { request, note } => LinkOp::Declare {
            request: planned_target(root, request)?,
            note,
        },
        op => op,
    };
    let path = links_path(design);
    super::sidecar::ensure_inside(root, design)?;
    super::sidecar::ensure_inside(root, &path)?;
    let loaded = load(&path);
    if let Some(warning) = loaded.warning {
        anyhow::bail!(warning);
    }
    expected(&loaded).map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    let applied = apply(&loaded.file, op).map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    if applied.created {
        let mut written = applied.file;
        if written.design.is_none() {
            written.design = Some(file_name(design));
        }
        save_with(&path, &written, loaded.hash.as_deref(), ENGINEER_CONFLICT)?;
    }
    Ok(applied.id)
}

/// A review acts on what the engineer saw: the links file must still be
/// the one the pane was built from.
pub fn unchanged_since_seen(current: Option<&str>, seen: Option<&str>) -> Result<(), Refusal> {
    match (current, seen) {
        (Some(current), Some(seen)) if current == seen => Ok(()),
        _ => Err(Refusal::Changed),
    }
}

/// The most links one import carries.
pub const MAX_IMPORT: usize = 512;

/// What the agent is told when the links file changed between the
/// engineer's approval of an import and its write.
pub const IMPORT_CONFLICT: &str =
    "The links file changed while the import was being confirmed. Nothing was written. Import the links again.";

/// One link of an import and where its source states it.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportItem {
    pub request: LinkRequest,
    pub locator: String,
}

/// Why an entry of an import is left out.
#[derive(Clone, Debug, PartialEq)]
pub enum DropReason {
    Form(Refusal),
    Locator,
    Instance,
    AmbiguousInstance,
    Contact,
    Missing(String),
    /// The links file has this link already, with this id.
    Linked(String),
    /// The same link as this earlier entry of the import.
    Repeated(usize),
}

impl fmt::Display for DropReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Form(refusal) => write!(formatter, "{refusal}"),
            Self::Locator => write!(
                formatter,
                "locator must say where in the source the link is stated, on one line of 1 to {MAX_LOCATOR_BYTES} bytes"
            ),
            Self::Instance => write!(formatter, "instance is not an occurrence of the open design"),
            Self::AmbiguousInstance => write!(formatter, "instance matches multiple occurrences. Use the exact occurrence path"),
            Self::Contact => write!(formatter, "contact is not a contact of that instance in the open design"),
            Self::Missing(why) => write!(formatter, "path is not a file in the project folder ({why})"),
            Self::Linked(id) => write!(formatter, "the links file has this link already ({id})"),
            Self::Repeated(entry) => write!(formatter, "the same link as entry {entry}"),
        }
    }
}

/// An entry left out of an import, by its position in the agent's list
/// counted from 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Dropped {
    pub entry: usize,
    pub reason: DropReason,
}

/// Entries of an import with their positions in the agent's list.
pub type Numbered = Vec<(usize, ImportItem)>;

/// Checks every entry of an import by what needs neither the disk nor the
/// links file: its form, its locator, and that its occurrence and contact
/// are in the open design.
pub fn screen_import(items: Vec<ImportItem>, graph: &super::declared::Graph) -> (Numbered, Vec<Dropped>) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
        let entry = index + 1;
        let request = &item.request;
        let reason = if let Err(refusal) = checked_request(request) {
            Some(DropReason::Form(refusal))
        } else if !plain_label(&item.locator) {
            Some(DropReason::Locator)
        } else if !graph.has_occurrence(&request.occurrence) {
            Some(DropReason::Instance)
        } else if let Some(contact) = &request.contact
            && !graph.has_point(&request.occurrence, contact)
        {
            Some(DropReason::Contact)
        } else {
            None
        };
        match reason {
            Some(reason) => dropped.push(Dropped { entry, reason }),
            None => {
                let locator = item.locator.trim().to_owned();
                kept.push((entry, ImportItem { locator, ..item }));
            }
        }
    }
    (kept, dropped)
}

/// Records the digest of the file each entry names, leaving out an entry
/// whose file is not a regular file inside the project folder. Reads the
/// disk.
fn checked_targets(root: &Path, items: Numbered, dropped: &mut Vec<Dropped>) -> Numbered {
    items
        .into_iter()
        .filter_map(|(entry, mut item)| match target_file(root, &item.request.path) {
            Ok(sha256) => {
                item.request.sha256 = sha256;
                Some((entry, item))
            }
            Err(error) => {
                dropped.push(Dropped { entry, reason: DropReason::Missing(format!("{error:#}")) });
                None
            }
        })
        .collect()
}

fn same_request(first: &LinkRequest, second: &LinkRequest) -> bool {
    first.occurrence == second.occurrence
        && first.contact == second.contact
        && first.role == second.role
        && first.path == second.path
        && first.symbol == second.symbol
}

/// Leaves out the entries the links file has already and those that repeat
/// an earlier entry of the import.
pub fn deduplicated(file: &LinksFile, items: Numbered, dropped: &mut Vec<Dropped>) -> Numbered {
    let mut kept: Numbered = Vec::new();
    for (entry, item) in items {
        if let Some(existing) = file.known_links().find(|link| same_link(link, &item.request)) {
            dropped.push(Dropped { entry, reason: DropReason::Linked(existing.id.clone()) });
        } else if let Some((earlier, _)) = kept.iter().find(|(_, other)| same_request(&other.request, &item.request)) {
            dropped.push(Dropped { entry, reason: DropReason::Repeated(*earlier) });
        } else {
            kept.push((entry, item));
        }
    }
    kept
}

/// An import checked against the disk, as the engineer is asked about it.
#[derive(Clone, Debug)]
pub struct ImportPlan {
    pub source: String,
    pub source_sha256: String,
    pub items: Numbered,
    pub dropped: Vec<Dropped>,
    /// The digest of the links file it was checked against; `None`: none.
    pub links: Option<String>,
    /// The source and every linked file as the disk resolves them, relative
    /// to the project folder: what a permission rule is matched against.
    pub resolved: Vec<String>,
}

fn source_digest(root: &Path, source: &str) -> anyhow::Result<String> {
    target_file(root, source)
        .map_err(|error| anyhow::anyhow!("source: {error:#}"))?
        .ok_or_else(|| {
            anyhow::anyhow!("The source {source} is larger than 16 MiB, so its digest cannot be recorded. Import from a smaller document or index.")
        })
}

/// Checks an import against the disk, off the UI thread: the source and
/// every linked file must be regular files inside the project folder, the
/// links file must be readable, and entries it has already are left out.
pub fn plan_import(
    design: &Path,
    root: &Path,
    source: String,
    items: Numbered,
    mut dropped: Vec<Dropped>,
) -> anyhow::Result<ImportPlan> {
    let source_sha256 = source_digest(root, &source)?;
    let path = links_path(design);
    super::sidecar::ensure_inside(root, design)?;
    let loaded = load(&path);
    if let Some(warning) = loaded.warning {
        anyhow::bail!(warning);
    }
    let items = checked_targets(root, items, &mut dropped);
    let items = deduplicated(&loaded.file, items, &mut dropped);
    dropped.sort_by_key(|dropped| dropped.entry);
    let resolved = std::iter::once(source.as_str())
        .chain(items.iter().map(|(_, item)| item.request.path.as_str()))
        .map(|path| relative_inside(root, &root.join(path)))
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(ImportPlan { source, source_sha256, items, dropped, links: loaded.hash, resolved })
}

/// The links file after an import, with the ids it added.
#[derive(Debug, PartialEq)]
pub struct Imported {
    pub file: LinksFile,
    pub links: Vec<String>,
    pub evidence: Vec<String>,
}

/// Adds every link of an import, unreviewed, in one edit of the links file.
/// Links the source states at the same place cite one evidence record; a
/// review of one of them gives it its own copy (`set_review`).
pub fn apply_import(file: &LinksFile, source: &str, source_sha256: &str, items: &Numbered) -> Result<Imported, Refusal> {
    if let Some(locked) = &file.locked {
        return Err(Refusal::Locked { file: locked.clone() });
    }
    let mut next = file.clone();
    let mut records: Vec<(&str, String)> = Vec::new();
    let mut links = Vec::with_capacity(items.len());
    for (_, item) in items {
        let evidence = match records.iter().find(|(locator, _)| *locator == item.locator) {
            Some((_, id)) => id.clone(),
            None => {
                let id = fresh_id("ev", |taken| next.evidence.contains_key(taken));
                next.evidence.insert(
                    id.clone(),
                    json!({"origin": "exact_import", "review": "unreviewed", "source": source, "locator": item.locator, "sha256": source_sha256}),
                );
                records.push((&item.locator, id.clone()));
                id
            }
        };
        links.push(push_link(&mut next, item.request.clone(), None, evidence));
    }
    if !within_limits(&next) {
        return Err(Refusal::TooLarge);
    }
    Ok(Imported {
        file: next,
        links,
        evidence: records.into_iter().map(|(_, id)| id).collect(),
    })
}

/// Writes an approved import beside `design` in one write, off the UI
/// thread. Refused when the design, the source or the links file changed
/// since the import was planned.
pub fn write_import(design: &Path, root: &Path, design_sha256: &str, plan: ImportPlan) -> anyhow::Result<Value> {
    design_unchanged(design, design_sha256)?;
    let path = links_path(design);
    super::sidecar::ensure_inside(root, design)?;
    super::sidecar::ensure_inside(root, &path)?;
    anyhow::ensure!(
        source_digest(root, &plan.source)? == plan.source_sha256,
        "The source {} changed while the import was being confirmed. Nothing was written. Read it again and import the links again.",
        plan.source
    );
    let loaded = load(&path);
    if let Some(warning) = loaded.warning {
        anyhow::bail!(warning);
    }
    anyhow::ensure!(loaded.hash == plan.links, IMPORT_CONFLICT);
    let mut imported = apply_import(&loaded.file, &plan.source, &plan.source_sha256, &plan.items)
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
    if imported.file.design.is_none() {
        imported.file.design = Some(file_name(design));
    }
    // Checked again after the new file was built, right before it is
    // written; the sidecar's digest is checked under its lock at the rename.
    design_unchanged(design, design_sha256)?;
    anyhow::ensure!(
        source_digest(root, &plan.source)? == plan.source_sha256,
        "The source {} changed while the import was being written. Nothing was written. Read it again and import the links again.",
        plan.source
    );
    save_with(&path, &imported.file, loaded.hash.as_deref(), IMPORT_CONFLICT)?;
    Ok(json!({
        "written": imported.links.len(),
        "links": imported.links,
        "evidence": imported.evidence,
        "review": "unreviewed",
        "dropped": plan.dropped.iter().map(|dropped| json!({"entry": dropped.entry, "reason": dropped.reason.to_string()})).collect::<Vec<_>>(),
        "links_file": file_name(&path),
        "note": "These links are proposals until the engineer accepts them: context does not return them until then, and context with exploratory lists them as unreviewed. The engineer reviews them in System Graph with Review proposals, all from this source at once or one by one. You cannot accept, edit or remove them.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn request(path: &str) -> LinkRequest {
        LinkRequest {
            occurrence: "root/controller/mcu".into(),
            contact: Some("PD11".into()),
            path: path.into(),
            symbol: Some("sounder_update".into()),
            role: "implements".into(),
            sha256: None,
        }
    }

    fn refused(file: &LinksFile, op: LinkOp) -> Refusal {
        match apply(file, op) {
            Err(refusal) => refusal,
            Ok(applied) => panic!("expected a refusal, got {applied:?}"),
        }
    }

    fn applied(file: &LinksFile, op: LinkOp) -> Result<Applied> {
        apply(file, op).map_err(|refusal| anyhow::anyhow!("{refusal}"))
    }

    fn sample() -> Value {
        json!({
            "schema": SCHEMA,
            "design": "tankguard.system.json",
            "firmware": [
                {"id": "app", "occurrence": "root/controller/mcu", "project": "firmware",
                 "pins": {"sounder_drv": "PD11"}, "evidence": "eng-1"}
            ],
            "links": [
                {"id": "alarm-loop",
                 "subject": {"occurrence": "root/controller/mcu", "contact": "PD11"},
                 "role": "implements",
                 "target": {"path": "firmware/main.c", "symbol": "sounder_update", "sha256": "ab"},
                 "note": "Tone state machine", "evidence": "eng-1", "later": {"kept": true}},
                {"id": "future", "subject": {"occurrence": "root/panel"}, "role": "documents",
                 "target": {"path": "docs/panel.pdf", "line": "not a number"}, "evidence": "eng-2"}
            ],
            "functions": [
                {"id": "alarm", "label": "Alarm tone", "members": [{"occurrence": "root/sounder"}], "evidence": "eng-1"}
            ],
            "evidence": {
                "eng-1": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio, System Graph"},
                "eng-2": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "notes"}
            },
            "variants": {"zeta": 1, "alpha": 2}
        })
    }

    fn parsed(value: &Value) -> Result<LinksFile> {
        parse(&serde_json::to_vec(value)?).map_err(|error| anyhow::anyhow!("{error:?}"))
    }

    #[test]
    fn round_trip_keeps_unknown_keys_and_entries_it_does_not_know() -> Result<()> {
        let text = sample();
        let file = parsed(&text)?;
        assert!(matches!(file.links.get(1), Some(Entry::Opaque(_))));
        let written: Value = serde_json::from_slice(&to_bytes(&file)?)?;
        assert_eq!(written, text);
        let keys = |value: &Value| -> Vec<String> {
            value.as_object().map(|object| object.keys().cloned().collect()).unwrap_or_default()
        };
        assert_eq!(keys(&written["variants"]), ["zeta", "alpha"]);

        let added = applied(&file, LinkOp::Propose { request: request("firmware/alarm.c"), basis: "alarm.c:40 drives PD11".into() })?;
        let written: Value = serde_json::from_slice(&to_bytes(&added.file)?)?;
        assert_eq!(written["links"][0], text["links"][0]);
        assert_eq!(written["links"][1], text["links"][1]);
        assert_eq!(written["firmware"], text["firmware"]);
        assert_eq!(written["functions"], text["functions"]);
        assert_eq!(written["variants"], text["variants"]);
        assert_eq!(written["links"].as_array().map(Vec::len), Some(3));
        Ok(())
    }

    #[test]
    fn a_proposal_is_an_unreviewed_inference_by_the_agent_citing_its_basis() -> Result<()> {
        let added = applied(
            &LinksFile::default(),
            LinkOp::Propose { request: request("firmware/main.c"), basis: "  main.c:85 calls sounder_update  ".into() },
        )?;
        assert!(added.created);
        let link = added.file.link(&added.id).ok_or_else(|| anyhow::anyhow!("link"))?;
        assert!(link.id.starts_with("link-"));
        assert_eq!(link.subject.occurrence.as_deref(), Some("root/controller/mcu"));
        assert_eq!(link.subject.contact.as_deref(), Some("PD11"));
        assert_eq!(link.target.path, "firmware/main.c");
        assert_eq!(link.target.symbol.as_deref(), Some("sounder_update"));
        assert_eq!(
            added.file.evidence.get(&link.evidence),
            Some(&json!({"origin": "inference", "review": "unreviewed", "source": "agent", "locator": "main.c:85 calls sounder_update"}))
        );
        Ok(())
    }

    #[test]
    fn a_declaration_is_accepted_and_from_the_engineer() -> Result<()> {
        let added = applied(&LinksFile::default(), LinkOp::Declare { request: request("firmware/main.c"), note: Some("Tone".into()) })?;
        let link = added.file.link(&added.id).ok_or_else(|| anyhow::anyhow!("link"))?;
        assert_eq!(link.note.as_deref(), Some("Tone"));
        assert_eq!(added.file.review(link), Some("accepted"));
        assert_eq!(added.file.evidence[&link.evidence]["origin"], "declaration");
        assert_eq!(added.file.evidence[&link.evidence]["source"], "engineer");
        Ok(())
    }

    #[test]
    fn the_same_link_twice_is_kept_once_and_ids_are_unique() -> Result<()> {
        let first = applied(&LinksFile::default(), LinkOp::Propose { request: request("a.c"), basis: "read a.c".into() })?;
        let again = applied(&first.file, LinkOp::Propose { request: request("a.c"), basis: "read it again".into() })?;
        assert!(!again.created);
        assert_eq!(again.id, first.id);
        assert_eq!(again.file, first.file);
        let mut file = first.file;
        for index in 0..40 {
            file = applied(&file, LinkOp::Propose { request: request(&format!("f{index}.c")), basis: "read".into() })?.file;
        }
        let ids: std::collections::HashSet<&str> = file.known_links().map(|link| link.id.as_str()).collect();
        let evidence: std::collections::HashSet<&str> = file.known_links().map(|link| link.evidence.as_str()).collect();
        assert_eq!(ids.len(), 41);
        assert_eq!(evidence.len(), 41);
        assert_eq!(file.evidence.len(), 41);
        Ok(())
    }

    #[test]
    fn accept_and_dismiss_change_only_that_links_review() -> Result<()> {
        let file = parsed(&sample())?;
        let proposed = applied(&file, LinkOp::Propose { request: request("firmware/alarm.c"), basis: "read".into() })?;
        let accepted = applied(&proposed.file, LinkOp::Accept { id: proposed.id.clone() })?;
        let link = accepted.file.link(&proposed.id).ok_or_else(|| anyhow::anyhow!("link"))?;
        assert_eq!(accepted.file.review(link), Some("accepted"));
        assert_eq!(accepted.file.evidence[&link.evidence]["source"], "agent");

        // eng-1 is cited by the firmware binding and the function as well.
        let dismissed = applied(&accepted.file, LinkOp::Dismiss { id: "alarm-loop".into() })?;
        let link = dismissed.file.link("alarm-loop").ok_or_else(|| anyhow::anyhow!("link"))?;
        assert_ne!(link.evidence, "eng-1");
        assert_eq!(dismissed.file.review(link), Some("disputed"));
        assert_eq!(dismissed.file.evidence["eng-1"]["review"], "accepted");
        assert_eq!(dismissed.file.evidence[&link.evidence]["locator"], "Studio, System Graph");

        assert_eq!(refused(&file, LinkOp::Accept { id: "nothing".into() }), Refusal::Gone { id: "nothing".into() });
        assert_eq!(refused(&file, LinkOp::Accept { id: "future".into() }), Refusal::Gone { id: "future".into() });
        Ok(())
    }

    #[test]
    fn remove_drops_the_link_and_evidence_nothing_else_cites() -> Result<()> {
        let file = parsed(&sample())?;
        let proposed = applied(&file, LinkOp::Propose { request: request("firmware/alarm.c"), basis: "read".into() })?;
        let evidence = proposed.file.link(&proposed.id).map(|link| link.evidence.clone()).unwrap_or_default();
        let removed = applied(&proposed.file, LinkOp::Remove { id: proposed.id.clone() })?;
        assert!(removed.file.link(&proposed.id).is_none());
        assert!(!removed.file.evidence.contains_key(&evidence));
        assert_eq!(removed.file, file);

        let removed = applied(&file, LinkOp::Remove { id: "alarm-loop".into() })?;
        assert!(removed.file.evidence.contains_key("eng-1"), "the firmware binding still cites it");
        assert_eq!(removed.file.links.len(), 1);
        assert_eq!(refused(&file, LinkOp::Remove { id: "alarm-loop-2".into() }), Refusal::Gone { id: "alarm-loop-2".into() });
        Ok(())
    }

    #[test]
    fn paths_roles_symbols_and_basis_are_checked() {
        for path in ["", "/etc/passwd", "C:/x.c", "a\\b.c", "../x.c", "a/../b.c", "a//b.c", "./a.c", "a/"] {
            assert!(checked_path(path).is_err(), "{path}");
        }
        for path in ["firmware/main.c", "docs/Board Schematic.pdf", "a.c"] {
            assert_eq!(checked_path(path), Ok(()), "{path}");
        }
        let propose = |request: LinkRequest, basis: &str| apply(&LinksFile::default(), LinkOp::Propose { request, basis: basis.into() });
        assert_eq!(propose(request("../x.c"), "read").err(), Some(Refusal::Path("must not contain . or .. segments")));
        let mut bad = request("a.c");
        bad.role = "implements things".into();
        assert_eq!(propose(bad, "read").err(), Some(Refusal::Role));
        let mut bad = request("a.c");
        bad.symbol = Some("sounder_update()".into());
        assert_eq!(propose(bad, "read").err(), Some(Refusal::Symbol));
        let mut bad = request("a.c");
        bad.contact = Some(" ".into());
        assert_eq!(propose(bad, "read").err(), Some(Refusal::Subject));
        assert_eq!(propose(request("a.c"), "   ").err(), Some(Refusal::Basis));
        assert_eq!(propose(request("a.c"), &"x".repeat(513)).err(), Some(Refusal::Basis));
    }

    #[test]
    fn a_v2_file_is_left_untouched_for_an_engine_that_cannot_read_it() {
        let v2 = br#"{"schema": "bkpt.system-links.v2", "links": []}"#;
        assert!(matches!(parse_for(v2, false), Err(Unreadable::Newer(schema)) if schema == SCHEMA_V2));
        assert!(parse_for(v2, true).is_ok(), "an engine with links v2 reads it");
        assert!(parse_for(br#"{"schema": "bkpt.system-links.v1", "links": []}"#, false).is_ok(), "v1 stays editable");
    }

    #[test]
    fn a_newer_or_broken_file_is_locked_and_never_written() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let design = directory.path().join("board.system.json");
        let path = links_path(&design);
        assert_eq!(path, directory.path().join("board.system.links.json"));

        std::fs::write(&path, br#"{"schema": "bkpt.system-links.v3", "links": []}"#)?;
        let loaded = load(&path);
        assert!(loaded.file.locked.is_some());
        assert!(loaded.warning.as_deref().is_some_and(|warning| warning.contains("newer")));
        assert!(matches!(
            apply(&loaded.file, LinkOp::Propose { request: request("a.c"), basis: "read".into() }),
            Err(Refusal::Locked { .. })
        ));
        assert!(save(&path, &loaded.file, loaded.hash.as_deref()).is_err());

        std::fs::write(&path, b"{ not json")?;
        let loaded = load(&path);
        assert!(loaded.file.locked.is_some());
        std::fs::write(directory.path().join("a.c"), b"int main;")?;
        assert!(propose_beside(&design, directory.path(), request("a.c"), "read".into()).is_err());
        assert_eq!(std::fs::read(&path)?, b"{ not json");
        Ok(())
    }

    #[test]
    fn a_file_changed_since_it_was_read_is_a_conflict() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("board.system.links.json");
        let first = applied(&LinksFile::default(), LinkOp::Propose { request: request("a.c"), basis: "read".into() })?;
        let written = save(&path, &first.file, None)?;
        let loaded = load(&path);
        assert_eq!(loaded.hash.as_deref(), Some(written.as_str()));
        assert_eq!(loaded.file, first.file);

        std::fs::write(&path, to_bytes(&LinksFile::default())?)?;
        let second = applied(&loaded.file, LinkOp::Propose { request: request("b.c"), basis: "read".into() })?;
        let error = save(&path, &second.file, loaded.hash.as_deref()).err().ok_or_else(|| anyhow::anyhow!("conflict"))?;
        assert!(super::super::sidecar::changed_on_disk(&error));
        assert_eq!(load(&path).file, LinksFile::default());

        let created_meanwhile = directory.path().join("other.system.links.json");
        std::fs::write(&created_meanwhile, b"{}")?;
        let error = save(&created_meanwhile, &second.file, None).err().ok_or_else(|| anyhow::anyhow!("conflict"))?;
        assert!(super::super::sidecar::changed_on_disk(&error));
        assert_eq!(std::fs::read(&created_meanwhile)?, b"{}");
        Ok(())
    }

    #[test]
    fn a_proposal_beside_the_design_needs_a_file_inside_the_project() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(root.join("firmware"))?;
        std::fs::write(root.join("firmware/main.c"), b"void sounder_update(void) {}\n")?;
        std::fs::write(directory.path().join("outside.c"), b"x")?;
        let design = root.join("board.system.json");

        assert!(propose_beside(&design, &root, request("firmware/missing.c"), "read".into()).is_err());
        assert!(propose_beside(&design, &root, request("../outside.c"), "read".into()).is_err());
        assert!(!links_path(&design).exists());

        let reply = propose_beside(&design, &root, request("firmware/main.c"), "main.c:1 defines sounder_update".into())?;
        assert_eq!(reply["created"], true);
        assert_eq!(reply["review"], "unreviewed");
        assert_eq!(reply["links_file"], "board.system.links.json");
        let loaded = load(&links_path(&design));
        assert_eq!(loaded.file.design.as_deref(), Some("board.system.json"));
        let id = reply["link"].as_str().unwrap_or_default();
        let link = loaded.file.link(id).ok_or_else(|| anyhow::anyhow!("link"))?;
        assert_eq!(link.target.sha256.as_deref(), Some(digest(b"void sounder_update(void) {}\n").as_str()));

        let again = propose_beside(&design, &root, request("firmware/main.c"), "again".into())?;
        assert_eq!(again["created"], false);
        assert_eq!(again["link"], reply["link"]);
        Ok(())
    }

    #[test]
    fn a_picked_file_is_named_relative_to_the_project_and_nothing_outside_is_taken() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(root.join("docs"))?;
        std::fs::write(root.join("docs/Board Schematic.pdf"), b"%PDF")?;
        std::fs::write(directory.path().join("outside.c"), b"x")?;
        assert_eq!(relative_inside(&root, &root.join("docs/Board Schematic.pdf"))?, "docs/Board Schematic.pdf");
        assert!(relative_inside(&root, &directory.path().join("outside.c")).is_err());
        assert!(relative_inside(&root, &root.join("docs/../../outside.c")).is_err());
        assert!(relative_inside(&root, &root.join("docs/missing.c")).is_err());
        Ok(())
    }

    #[test]
    fn the_role_of_an_engineers_link_follows_the_kind_of_file() {
        assert_eq!(role_for("firmware/main.c"), "implements");
        assert_eq!(role_for("firmware/Startup.S"), "implements");
        assert_eq!(role_for("hardware/board.kicad_sch"), "schematic");
        assert_eq!(role_for("docs/Board Schematic.pdf"), "documents");
        assert_eq!(role_for("README"), "documents");
    }

    #[test]
    fn edits_beside_the_design_declare_review_and_remove() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(root.join("firmware"))?;
        std::fs::write(root.join("firmware/main.c"), b"int main;\n")?;
        let design = root.join("board.system.json");
        let seen = |design: &Path| load(&links_path(design)).hash;

        let mut declared = request("firmware/main.c");
        declared.symbol = None;
        let id = edit_beside(&design, &root, LinkOp::Declare { request: declared.clone(), note: None }, None)?;
        let file = load(&links_path(&design)).file;
        let link = file.link(&id).ok_or_else(|| anyhow::anyhow!("link"))?;
        assert_eq!(file.review(link), Some("accepted"));
        assert_eq!(link.target.sha256.as_deref(), Some(digest(b"int main;\n").as_str()));
        assert_eq!(file.design.as_deref(), Some("board.system.json"));
        assert_eq!(edit_beside(&design, &root, LinkOp::Declare { request: declared, note: None }, None)?, id);
        assert_eq!(load(&links_path(&design)).file.links.len(), 1);

        let proposed = propose_beside(&design, &root, request("firmware/main.c"), "read".into())?;
        let proposed = proposed["link"].as_str().unwrap_or_default().to_owned();
        edit_beside(&design, &root, LinkOp::Accept { id: proposed.clone() }, seen(&design).as_deref())?;
        let file = load(&links_path(&design)).file;
        assert_eq!(file.link(&proposed).and_then(|link| file.review(link)), Some("accepted"));
        edit_beside(&design, &root, LinkOp::Dismiss { id: proposed.clone() }, seen(&design).as_deref())?;
        let file = load(&links_path(&design)).file;
        assert_eq!(file.link(&proposed).and_then(|link| file.review(link)), Some("disputed"));
        edit_beside(&design, &root, LinkOp::Remove { id: id.clone() }, seen(&design).as_deref())?;
        let file = load(&links_path(&design)).file;
        assert!(file.link(&id).is_none());
        assert!(edit_beside(&design, &root, LinkOp::Remove { id }, seen(&design).as_deref()).is_err());

        let outside = LinkRequest { path: "../outside.c".into(), ..request("a.c") };
        assert!(edit_beside(&design, &root, LinkOp::Declare { request: outside, note: None }, None).is_err());
        Ok(())
    }

    #[test]
    fn a_review_of_a_links_file_that_changed_since_it_was_shown_is_refused() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("a.c"), b"a")?;
        std::fs::write(root.join("b.c"), b"b")?;
        let design = root.join("board.system.json");
        let first = propose_beside(&design, &root, request("a.c"), "read a.c".into())?;
        let first = first["link"].as_str().unwrap_or_default().to_owned();
        let shown = load(&links_path(&design)).hash;
        propose_beside(&design, &root, request("b.c"), "read b.c".into())?;
        let before = std::fs::read(links_path(&design))?;
        for op in [
            LinkOp::Accept { id: first.clone() },
            LinkOp::Dismiss { id: first.clone() },
            LinkOp::Remove { id: first.clone() },
        ] {
            let error = edit_beside(&design, &root, op, shown.as_deref()).err().ok_or_else(|| anyhow::anyhow!("conflict"))?;
            assert_eq!(error.to_string(), ENGINEER_CONFLICT);
        }
        assert!(edit_beside(&design, &root, LinkOp::Accept { id: first.clone() }, None).is_err());
        assert_eq!(std::fs::read(links_path(&design))?, before, "nothing was written");
        assert_eq!(unchanged_since_seen(Some("a"), Some("a")), Ok(()));
        assert_eq!(unchanged_since_seen(Some("a"), Some("b")), Err(Refusal::Changed));
        assert_eq!(unchanged_since_seen(None, Some("a")), Err(Refusal::Changed));
        Ok(())
    }

    #[test]
    fn a_new_role_accepts_the_link_and_is_refused_when_another_link_says_it() -> Result<()> {
        use anyhow::Context as _;
        let file = parsed(&sample())?;
        let role = |id: &str, role: &str| LinkOp::SetRole { id: id.into(), role: role.into() };
        let proposed = applied(&file, LinkOp::Propose { request: request("firmware/extra.c"), basis: "read".into() })?;
        let changed = applied(&proposed.file, role(&proposed.id, "tests"))?;
        let link = changed.file.link(&proposed.id).context("the link")?;
        assert_eq!((link.role.as_str(), changed.file.review(link)), ("tests", Some("accepted")));
        assert_eq!(changed.file.links.len(), proposed.file.links.len());
        assert_eq!(changed.file.link("alarm-loop"), file.link("alarm-loop"), "the other link stays as it was");

        assert_eq!(refused(&file, role("nothing", "tests")), Refusal::Gone { id: "nothing".into() });
        assert_eq!(refused(&file, role("alarm-loop", "not a role")), Refusal::Role);
        let mut twice = sample();
        let again = json!({"id": "again", "subject": twice["links"][0]["subject"], "role": "tests",
            "target": twice["links"][0]["target"], "evidence": "eng-1"});
        twice["links"].as_array_mut().context("links")?.push(again);
        assert_eq!(refused(&parsed(&twice)?, role("alarm-loop", "tests")), Refusal::SameRole);
        Ok(())
    }

    #[test]
    fn another_role_counts_as_said_only_by_a_link_that_is_not_dismissed() -> Result<()> {
        use anyhow::Context as _;
        let role = LinkOp::SetRole { id: "alarm-loop".into(), role: "tests".into() };
        let with = |sha256: Option<&str>, review: &str| -> Result<LinksFile> {
            let mut twice = sample();
            let mut again = json!({"id": "again", "subject": twice["links"][0]["subject"], "role": "tests",
                "target": twice["links"][0]["target"], "evidence": "again"});
            if let Some(sha256) = sha256 {
                again["target"]["sha256"] = json!(sha256);
            }
            let mut evidence = twice["evidence"]["eng-1"].clone();
            evidence["review"] = json!(review);
            twice["evidence"]["again"] = evidence;
            twice["links"].as_array_mut().context("links")?.push(again);
            parsed(&twice)
        };
        assert_eq!(refused(&with(None, "accepted")?, role.clone()), Refusal::SameRole);
        assert_eq!(refused(&with(Some("another"), "accepted")?, role.clone()), Refusal::SameRole, "the file changed between the two");
        let changed = applied(&with(None, "disputed")?, role)?;
        assert_eq!(changed.file.link("alarm-loop").context("the link")?.role, "tests");
        Ok(())
    }

    #[test]
    fn a_link_that_took_the_id_of_the_one_shown_is_left_alone() -> Result<()> {
        use anyhow::Context as _;
        let folder = tempfile::tempdir()?;
        let design = folder.path().join("board.system.json");
        std::fs::write(&design, "{}")?;
        let path = links_path(&design);
        let write = |value: &Value| std::fs::write(&path, serde_json::to_vec(value)?).map_err(anyhow::Error::from);
        write(&sample())?;
        let file = load(&path).file;
        let shown = file.stated(file.link("alarm-loop").context("the link")?);
        let id = || "alarm-loop".to_owned();
        let edit = |op: LinkOp| edit_shown_beside(&design, folder.path(), op, ("alarm-loop", &shown));

        let mut other = sample();
        other["links"][0]["target"]["path"] = json!("firmware/other.c");
        write(&other)?;
        let before = std::fs::read(&path)?;
        for op in [LinkOp::Accept { id: id() }, LinkOp::Dismiss { id: id() }, LinkOp::SetRole { id: id(), role: "tests".into() }] {
            let error = edit(op).err().context("refused")?;
            assert_eq!(error.to_string(), ENGINEER_CONFLICT);
        }
        assert_eq!(std::fs::read(&path)?, before, "nothing was written");

        let mut more = sample();
        more["links"].as_array_mut().context("links")?.push(json!({"id": "new", "subject": {"occurrence": "root/x"},
            "role": "tests", "target": {"path": "a.c"}, "evidence": "eng-1"}));
        write(&more)?;
        edit(LinkOp::SetRole { id: id(), role: "tests".into() })?;
        assert_eq!(load(&path).file.link("alarm-loop").context("the link")?.role, "tests", "another link says nothing about this one");
        Ok(())
    }

    #[test]
    fn stating_a_link_the_agent_proposed_or_one_dismissed_accepts_it() -> Result<()> {
        let proposed = applied(&LinksFile::default(), LinkOp::Propose { request: request("a.c"), basis: "read".into() })?;
        let declared = applied(&proposed.file, LinkOp::Declare { request: request("a.c"), note: None })?;
        assert!(declared.created);
        assert_eq!(declared.id, proposed.id);
        let link = declared.file.link(&declared.id).ok_or_else(|| anyhow::anyhow!("link"))?;
        assert_eq!(declared.file.review(link), Some("accepted"));
        assert_eq!(declared.file.links.len(), 1);

        let dismissed = applied(&declared.file, LinkOp::Dismiss { id: declared.id.clone() })?;
        let again = applied(&dismissed.file, LinkOp::Declare { request: request("a.c"), note: None })?;
        assert!(again.created);
        let link = again.file.link(&again.id).ok_or_else(|| anyhow::anyhow!("link"))?;
        assert_eq!(again.file.review(link), Some("accepted"));

        let unchanged = applied(&again.file, LinkOp::Declare { request: request("a.c"), note: None })?;
        assert!(!unchanged.created);
        assert_eq!(unchanged.file, again.file);
        Ok(())
    }

    #[test]
    fn text_shown_to_the_engineer_follows_the_label_rule() {
        for (basis, plain) in [
            ("main.c:85 calls sounder_update", true),
            ("  padded  ", true),
            ("", false),
            ("   ", false),
            ("two\nlines", false),
            ("tab\there", false),
            ("right \u{202E}to left", false),
            ("isolate \u{2066}x\u{2069}", false),
            ("mark \u{200F}", false),
        ] {
            assert_eq!(plain_label(basis), plain, "{basis:?}");
        }
        assert!(plain_label(&"x".repeat(512)));
        assert!(!plain_label(&"x".repeat(513)));
        let propose = |request: LinkRequest, basis: &str| apply(&LinksFile::default(), LinkOp::Propose { request, basis: basis.into() });
        assert_eq!(propose(request("a.c"), "read\nthen wrote").err(), Some(Refusal::Basis));
        assert!(matches!(propose(request("docs/\u{202E}fdp.c"), "read").err(), Some(Refusal::Path(_))));
        let mut bad = request("a.c");
        bad.contact = Some("PD11\n".into());
        assert_eq!(propose(bad, "read").err(), Some(Refusal::Subject));
        let mut bad = request("a.c");
        bad.occurrence = "root/\u{2066}mcu".into();
        assert_eq!(propose(bad, "read").err(), Some(Refusal::Subject));
    }

    #[test]
    fn a_large_target_keeps_no_digest_and_a_changed_design_refuses_the_proposal() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root)?;
        let large = std::fs::File::create(root.join("large.bin"))?;
        large.set_len(MAX_HASHED_BYTES + 1)?;
        std::fs::write(root.join("small.c"), b"x")?;
        assert_eq!(target_file(&root, "large.bin")?, None);
        assert_eq!(target_file(&root, "small.c")?, Some(digest(b"x")));

        let design = root.join("board.system.json");
        std::fs::write(&design, b"{\"v\":1}")?;
        let planned = planned_target(&root, request("small.c"))?;
        let stale = digest(b"{\"v\":0}");
        assert!(write_proposal(&design, &root, Some(&stale), planned.clone(), "read".into()).is_err());
        assert!(!links_path(&design).exists());
        let reply = write_proposal(&design, &root, Some(&digest(b"{\"v\":1}")), planned, "read".into())?;
        assert_eq!(reply["created"], true);
        Ok(())
    }

    fn imported(occurrence: &str, contact: Option<&str>, path: &str, locator: &str) -> ImportItem {
        ImportItem {
            request: LinkRequest {
                occurrence: occurrence.into(),
                contact: contact.map(str::to_owned),
                path: path.into(),
                symbol: None,
                role: "implements".into(),
                sha256: None,
            },
            locator: locator.into(),
        }
    }

    fn graph() -> Result<super::super::declared::Graph> {
        Ok(super::super::declared::Graph::of(&super::super::declared::tests::tankguard()?))
    }

    /// A project with a design, an architecture document and the files it names.
    fn import_project() -> Result<(tempfile::TempDir, PathBuf, PathBuf)> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        for (path, bytes) in [
            ("board.system.json", &b"{\"design\": 1}"[..]),
            ("docs/architecture.md", b"# Architecture\n\n## 3.2 Sounder\n"),
            ("docs/panel.md", b"# Panel\n"),
            ("firmware/main.c", b"int main(void) { return 0; }\n"),
            ("firmware/sounder.c", b"void sounder_update(void) {}\n"),
        ] {
            let file = root.join(path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(file, bytes)?;
        }
        let design = root.join("board.system.json");
        Ok((directory, root, design))
    }

    fn three_links() -> Vec<ImportItem> {
        let mut first = imported("root/controller/mcu", Some("PD11"), "firmware/sounder.c", "Section 3.2");
        first.request.symbol = Some("sounder_update".into());
        let mut third = imported("root/panel", None, "docs/panel.md", "Table 1, row 4");
        third.request.role = "documents".into();
        vec![first, imported("root/controller/mcu", None, "firmware/main.c", "Section 3.2"), third]
    }

    #[test]
    fn an_import_drops_every_entry_it_cannot_record_and_says_why() -> Result<()> {
        let mut role = imported("root/controller/mcu", None, "firmware/a.c", "Section 1");
        role.request.role = "implements things".into();
        let mut symbol = imported("root/controller/mcu", None, "firmware/a.c", "Section 1");
        symbol.request.symbol = Some("sounder_update()".into());
        let items = vec![
            imported("root/controller/mcu", Some("PD11"), "firmware/main.c", "  Section 3.2  "),
            imported("root/controller/mcu", None, "../outside.c", "Section 1"),
            role,
            symbol,
            imported("root/controller/mcu", None, "firmware/main.c", "two\nlines"),
            imported("root/nowhere", None, "firmware/main.c", "Section 1"),
            imported("root/controller/mcu", Some("PZ9"), "firmware/main.c", "Section 1"),
            imported("root/panel", None, "docs/missing.md", "Table 1"),
            imported("root/controller/mcu", None, "firmware/main.c", "Section 4"),
            imported("root/controller/mcu", Some("PD11"), "firmware/main.c", "Section 5"),
            imported("root/panel", None, "docs/panel.md", "Table 1"),
        ];
        let (kept, mut dropped) = screen_import(items, &graph()?);
        assert_eq!(kept.first().map(|(_, item)| item.locator.as_str()), Some("Section 3.2"));
        let (_directory, root, _) = import_project()?;
        let kept = checked_targets(&root, kept, &mut dropped);
        let existing = applied(
            &LinksFile::default(),
            LinkOp::Propose { request: imported("root/controller/mcu", None, "firmware/main.c", "").request, basis: "read".into() },
        )?;
        let kept = deduplicated(&existing.file, kept, &mut dropped);
        assert_eq!(kept.iter().map(|(entry, _)| *entry).collect::<Vec<_>>(), [1, 11]);
        dropped.sort_by_key(|dropped| dropped.entry);
        let reasons: Vec<(usize, DropReason)> = dropped
            .iter()
            .map(|dropped| (dropped.entry, dropped.reason.clone()))
            .filter(|(_, reason)| !matches!(reason, DropReason::Missing(_)))
            .collect();
        assert_eq!(
            reasons,
            [
                (2, DropReason::Form(Refusal::Path("must not contain . or .. segments"))),
                (3, DropReason::Form(Refusal::Role)),
                (4, DropReason::Form(Refusal::Symbol)),
                (5, DropReason::Locator),
                (6, DropReason::Instance),
                (7, DropReason::Contact),
                (9, DropReason::Linked(existing.id.clone())),
                (10, DropReason::Repeated(1)),
            ]
        );
        let missing = dropped.iter().find(|dropped| dropped.entry == 8).map(|dropped| dropped.reason.to_string());
        assert!(missing.is_some_and(|reason| reason.starts_with("path is not a file in the project folder")));
        assert_eq!(DropReason::Repeated(1).to_string(), "the same link as entry 1");
        assert_eq!(DropReason::Contact.to_string(), "contact is not a contact of that instance in the open design");
        Ok(())
    }

    #[test]
    fn an_import_is_one_write_of_unreviewed_links_citing_the_source_and_its_digest() -> Result<()> {
        let (_directory, root, design) = import_project()?;
        let (kept, dropped) = screen_import(three_links(), &graph()?);
        let plan = plan_import(&design, &root, "docs/architecture.md".into(), kept, dropped)?;
        assert_eq!((plan.items.len(), plan.dropped.len(), plan.links.clone()), (3, 0, None));
        assert_eq!(
            plan.resolved,
            ["docs/architecture.md", "firmware/sounder.c", "firmware/main.c", "docs/panel.md"],
            "the paths a permission rule is matched against, as the disk resolves them"
        );
        let source = digest(b"# Architecture\n\n## 3.2 Sounder\n");
        assert_eq!(plan.source_sha256, source);
        let reply = write_import(&design, &root, &digest(b"{\"design\": 1}"), plan)?;
        assert_eq!(reply["written"], 3);
        assert_eq!(reply["review"], "unreviewed");
        assert_eq!(reply["dropped"], json!([]));
        assert_eq!(reply["links"].as_array().map(Vec::len), Some(3));
        assert_eq!(reply["evidence"].as_array().map(Vec::len), Some(2));

        let text = std::fs::read_to_string(links_path(&design))?;
        if std::env::var_os("BKPT_PRINT_IMPORT").is_some() {
            println!("{text}");
        }
        let file = load(&links_path(&design)).file;
        assert_eq!(file.design.as_deref(), Some("board.system.json"));
        let links: Vec<&Link> = file.known_links().collect();
        assert_eq!(links.len(), 3);
        for (link, locator) in links.iter().zip(["Section 3.2", "Section 3.2", "Table 1, row 4"]) {
            assert_eq!(
                file.evidence.get(&link.evidence),
                Some(&json!({"origin": "exact_import", "review": "unreviewed", "source": "docs/architecture.md",
                             "locator": locator, "sha256": source}))
            );
            assert_eq!(link.target.locator, None, "the target keeps its own fields");
        }
        assert_eq!(links[0].evidence, links[1].evidence, "one record per place in the source");
        assert_ne!(links[0].evidence, links[2].evidence);
        assert_eq!(links[0].target.sha256.as_deref(), Some(digest(b"void sounder_update(void) {}\n").as_str()));
        assert_eq!(links[0].target.symbol.as_deref(), Some("sounder_update"));

        let first = links[0].id.clone();
        let second = links[1].id.clone();
        let dismissed = applied(&file, LinkOp::Dismiss { id: first.clone() })?;
        assert_eq!(dismissed.file.link(&first).and_then(|link| dismissed.file.review(link)), Some("disputed"));
        assert_eq!(dismissed.file.link(&second).and_then(|link| dismissed.file.review(link)), Some("unreviewed"));
        Ok(())
    }

    #[test]
    fn an_import_is_refused_when_the_links_file_the_source_or_the_design_changed_since_it_was_planned() -> Result<()> {
        let (_directory, root, design) = import_project()?;
        let design_sha256 = digest(b"{\"design\": 1}");
        let plan = || -> Result<ImportPlan> {
            let (kept, dropped) = screen_import(three_links(), &graph()?);
            plan_import(&design, &root, "docs/architecture.md".into(), kept, dropped)
        };

        let planned = plan()?;
        propose_beside(&design, &root, request("firmware/main.c"), "read main.c".into())?;
        let before = std::fs::read(links_path(&design))?;
        let error = write_import(&design, &root, &design_sha256, planned).err().ok_or_else(|| anyhow::anyhow!("refused"))?;
        assert_eq!(error.to_string(), IMPORT_CONFLICT);
        assert_eq!(std::fs::read(links_path(&design))?, before, "nothing was written");

        let planned = plan()?;
        std::fs::write(root.join("docs/architecture.md"), b"# Architecture, revised\n")?;
        let error = write_import(&design, &root, &design_sha256, planned).err().ok_or_else(|| anyhow::anyhow!("refused"))?;
        assert!(error.to_string().contains("changed while the import was being confirmed"), "{error}");

        let planned = plan()?;
        std::fs::write(&design, b"{\"design\": 2}")?;
        assert!(write_import(&design, &root, &design_sha256, planned).is_err());
        assert_eq!(std::fs::read(links_path(&design))?, before, "nothing was written");

        let outside = plan_import(&design, &root, "../outside.md".into(), Vec::new(), Vec::new());
        assert!(outside.is_err(), "the source must be inside the project folder");
        let locked = LinksFile::locked("board.system.links.json".into());
        assert!(matches!(apply_import(&locked, "a.md", "ab", &Vec::new()), Err(Refusal::Locked { .. })));
        Ok(())
    }

    #[test]
    fn a_links_file_that_repeats_a_key_is_never_written() -> Result<()> {
        let text = br#"{"schema": "bkpt.system-links.v1", "links": [], "evidence": {
            "ev-1": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "a"},
            "ev-1": {"origin": "inference", "review": "disputed", "source": "agent", "locator": "b"}}}"#;
        let refused = parse(text).err().ok_or_else(|| anyhow::anyhow!("refused"))?;
        assert!(matches!(&refused, Unreadable::Broken(why) if why.contains("\"ev-1\"")), "{refused:?}");
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("board.system.links.json");
        std::fs::write(&path, text)?;
        let loaded = load(&path);
        assert!(loaded.file.locked.is_some());
        assert!(loaded.warning.as_deref().is_some_and(|warning| warning.contains("\"ev-1\"")));
        assert!(apply(&loaded.file, LinkOp::Propose { request: request("a.c"), basis: "read".into() }).is_err());
        assert!(parse(br#"{"schema": "bkpt.system-links.v1", "links": [{"id": "a"}, {"id": "a"}]}"#).is_ok(), "the same key in two objects is fine");
        Ok(())
    }

    #[test]
    fn removing_a_duplicate_id_removes_one_entry_and_keeps_the_first() -> Result<()> {
        let mut value = sample();
        let duplicate = json!({"id": "alarm-loop", "subject": {"occurrence": "root/panel"}, "role": "notes",
                               "target": {"path": "notes.md"}, "evidence": "eng-2"});
        value["links"].as_array_mut().ok_or_else(|| anyhow::anyhow!("links"))?.push(duplicate);
        let file = parsed(&value)?;
        let removed = applied(&file, LinkOp::Remove { id: "alarm-loop".into() })?;
        assert_eq!(removed.file.links.len(), 2);
        let kept = removed.file.link("alarm-loop").ok_or_else(|| anyhow::anyhow!("the first stays"))?;
        assert_eq!(kept.target.path, "firmware/main.c");
        assert!(removed.file.evidence.contains_key("eng-1"));
        assert!(removed.file.evidence.contains_key("eng-2"), "the opaque entry still cites eng-2");
        Ok(())
    }

    #[test]
    fn an_entry_this_version_cannot_read_is_removed_by_its_id() -> Result<()> {
        let file = parsed(&sample())?;
        let removed = applied(&file, LinkOp::Remove { id: "future".into() })?;
        assert_eq!(removed.file.links.len(), 1);
        assert!(!removed.file.evidence.contains_key("eng-2"), "its evidence went with it");
        assert!(removed.file.evidence.contains_key("eng-1"));
        Ok(())
    }
}
