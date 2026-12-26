// SPDX-License-Identifier: GPL-3.0-or-later
use super::declared::{self, Badge};
use super::{SystemGraphView, inside::Spelling, links_file, plain_path, view_file::ViewFile};
use anyhow::{Context as _, Result};
use editor::Editor;
use gpui::{prelude::*, *};
use gpui_component::input::{InputEvent, InputState};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Weak},
};
use util::ResultExt as _;
use workspace::Workspace;

/// The page size the agent's `bkpt_system` asks for by default, so the
/// size shown is what an agent gets for the same module.
const CONTEXT_LIMIT: usize = 16;
const MAX_PROPOSED: usize = 32;
const MAX_DOCUMENTS: usize = 8;
const MAX_WATCHED: usize = 256;
const MAX_READ_ANCHORS: usize = 32;
/// Layers whose per-module link counts are kept for the diagram.
const MAX_COUNTED_LAYERS: usize = 16;
/// Characters per description row. The default pane fits about this many
/// at the row's text size; a narrower pane truncates with the full text in
/// the tooltip.
const DESCRIPTION_COLUMNS: usize = 44;
pub(super) use links_file::DOCUMENT_ROLES;
/// The roles the engineer picks from, in the order the links file
/// recommends them.
pub(crate) const ROLES: [&str; 9] = [
    "implements",
    "drives",
    "reads",
    "configures",
    "tests",
    "schematic",
    "datasheet",
    "documents",
    "notes",
];
const PENDING_TEXT: &str = "Reading what is linked to this module";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Head,
    Item,
    /// A file or use site under the item above it.
    Use,
    Quiet,
    /// Two lines of a wrapped paragraph, read as running text.
    Prose,
    Pending,
    Error,
}

/// A project file a row opens, relative to the project folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileTarget {
    pub(crate) path: String,
    pub(crate) line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    /// A link the agent proposed: Accept or Dismiss.
    Review(String),
    /// An entry of the links file the engineer can see: Remove.
    Remove(String),
    /// A hand edit the agent proposed: Accept or Dismiss.
    ReviewEdit(declared::EntryRef),
    /// A hand edit, or one the engine reports invalid: Remove, and Rename
    /// for a module or point with its current name.
    RemoveEdit(declared::EntryRef, Option<String>),
    /// A dispute of a recorded wire: Restore the wire.
    Restore(declared::EntryRef),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edit {
    Accept,
    Dismiss,
    Remove,
}

/// One line of context in the detail pane.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) style: Style,
    pub(crate) name: SharedString,
    pub(crate) note: SharedString,
    pub(crate) open: Option<FileTarget>,
    pub(crate) control: Option<Control>,
    /// Where a hand edit came from, drawn beside its row.
    pub(crate) badge: Option<Badge>,
    /// The full text when the row shows a short one.
    pub(crate) tip: Option<SharedString>,
}

impl Row {
    pub(super) fn new(style: Style, name: impl Into<SharedString>, note: impl Into<SharedString>) -> Self {
        Self {
            style,
            name: name.into(),
            note: note.into(),
            open: None,
            control: None,
            badge: None,
            tip: None,
        }
    }

    pub(super) fn head(name: &str) -> Self {
        Self::new(Style::Head, name.to_owned(), SharedString::default())
    }

    pub(super) fn quiet(name: impl Into<SharedString>) -> Self {
        Self::new(Style::Quiet, name, SharedString::default())
    }

    pub(super) fn opens(mut self, path: &str, line: Option<u32>) -> Self {
        self.open = Some(FileTarget {
            path: path.to_owned(),
            line,
        });
        self
    }

    /// The row as the automation report gives it.
    #[cfg(any(test, feature = "automation"))]
    pub(crate) fn text(&self) -> String {
        let prefix = match self.style {
            Style::Head => "# ",
            Style::Use => "  ",
            Style::Error => "! ",
            Style::Item | Style::Quiet | Style::Prose | Style::Pending => "",
        };
        let mut text = format!("{prefix}{}", self.name);
        if !self.note.is_empty() {
            text.push_str(" | ");
            text.push_str(&self.note);
        }
        if let Some(badge) = &self.badge {
            text.push_str(&format!(" ({})", badge.label()));
        }
        match &self.control {
            Some(Control::Review(_) | Control::ReviewEdit(_)) => text.push_str(" [Accept] [Dismiss]"),
            Some(Control::RemoveEdit(_, Some(_))) => text.push_str(" [Rename] [Remove]"),
            Some(Control::Remove(_) | Control::RemoveEdit(_, None)) => text.push_str(" [Remove]"),
            Some(Control::Restore(_)) => text.push_str(" [Restore]"),
            None => {}
        }
        text
    }
}

/// A link the agent proposed that the engineer has not reviewed yet, read
/// from the links file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Proposed {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) symbol: Option<String>,
    pub(crate) role: String,
    pub(crate) basis: String,
}

/// A project file the module's evidence cites.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Document {
    pub(crate) path: String,
    pub(crate) locator: String,
}

/// What the rows add to the engine's reply.
#[derive(Default)]
pub(crate) struct Facts {
    pub(crate) proposed: Vec<Proposed>,
    /// Ids of the entries written in the links file, which the engineer may remove.
    pub(crate) declared: HashSet<String>,
    pub(crate) documents: Vec<Document>,
    pub(crate) links_warning: Option<String>,
    /// The size of the annotated reply, as an agent receives it.
    pub(crate) bytes: usize,
    /// The hand edits on the module or inside it.
    pub(crate) edits: Vec<declared::Listed>,
    /// Recorded wires of the module that a hand edit disputes, as the
    /// picture's projection lists them.
    pub(crate) disputed: Vec<Value>,
    /// Hand edits the engine could not apply when it drew the picture, by
    /// entry id, with its message.
    pub(crate) refused: Vec<(String, String)>,
}

/// The hand edits of the module, the ones the engine refused, and the
/// recorded wires disputed on it.
fn edit_rows(reply: &Value, facts: &Facts, rows: &mut Vec<Row>) {
    let invalid: Vec<(String, String)> = reply
        .pointer("/coverage_detail/invalid_links")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| text(entry, "kind").is_some_and(|kind| kind.starts_with("declared")))
        .filter_map(|entry| Some((text(entry, "id")?.to_owned(), text(entry, "error").unwrap_or_default().to_owned())))
        .chain(facts.refused.iter().cloned())
        .collect();
    let edits: Vec<&declared::Listed> = facts
        .edits
        .iter()
        .filter(|edit| edit.at.section != declared::Section::Disputes)
        .collect();
    if edits.is_empty() && facts.disputed.is_empty() {
        return;
    }
    rows.push(Row::head("Hand edits"));
    for edit in edits {
        if let Some((_, error)) = invalid.iter().find(|(id, _)| id == edit.id()) {
            let mut row = Row::new(Style::Error, edit.text.clone(), format!("not applied: {error}"));
            row.control = Some(Control::RemoveEdit(edit.at.clone(), None));
            rows.push(row);
            continue;
        }
        let (note, badge, control) = match edit.review.as_str() {
            "accepted" => {
                let planned = edit.at.content.get("planned").and_then(Value::as_bool) == Some(true);
                let badge = if planned { Badge::Planned } else { Badge::Declared };
                (String::new(), Some(badge), Control::RemoveEdit(edit.at.clone(), edit.label.clone()))
            }
            "disputed" => ("dismissed".to_owned(), None, Control::RemoveEdit(edit.at.clone(), None)),
            _ => (
                edit.basis.clone().map(|basis| format!("agent read: {basis}")).unwrap_or_default(),
                Some(Badge::Proposed),
                Control::ReviewEdit(edit.at.clone()),
            ),
        };
        let mut row = Row::new(Style::Item, edit.text.clone(), note);
        row.badge = badge;
        row.control = Some(control);
        rows.push(row);
    }
    if !facts.disputed.is_empty() {
        rows.push(Row::head("Disputed"));
    }
    for disputed in &facts.disputed {
        let ends: Vec<String> = items(disputed, "endpoints")
            .map(|end| format!("{} {}", text(end, "instance").unwrap_or_default(), text(end, "contact").unwrap_or_default()))
            .collect();
        for (id, reason, badge) in declared::disputes_of(disputed) {
            let mut row = Row::new(
                Style::Item,
                format!("wire {} ({})", text(disputed, "relation").unwrap_or_default(), ends.join(" to ")),
                reason,
            );
            let entry = facts
                .edits
                .iter()
                .find(|edit| edit.at.section == declared::Section::Disputes && edit.id() == id)
                .map(|edit| edit.at.clone());
            // A dispute the agent proposed is reviewed like any proposal;
            // an accepted one is undone by Restore.
            row.control = entry.map(|at| match badge {
                Some(Badge::Proposed) => Control::ReviewEdit(at),
                _ => Control::Restore(at),
            });
            row.badge = badge;
            rows.push(row);
        }
    }
}

pub(super) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

pub(super) fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value.get(key).and_then(Value::as_array).into_iter().flatten()
}

pub(super) fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

/// How many of a capped list the engine left out: `<name>_total` against
/// what it listed.
fn left_out(value: &Value, key: &str) -> u64 {
    let shown = items(value, key).count() as u64;
    number(value, &format!("{key}_total")).map_or(0, |total| total.saturating_sub(shown))
}

fn plural(count: u64, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

pub(super) fn state_mark(state: Option<&str>) -> &'static str {
    match state {
        Some("changed") => " (changed)",
        Some("missing") => " (missing)",
        _ => "",
    }
}

/// The worse of two file states: missing, then changed, then anything else.
fn worse<'a>(first: Option<&'a str>, second: Option<&'a str>) -> Option<&'a str> {
    let rank = |state: Option<&str>| match state {
        Some("missing") => 2,
        Some("changed") => 1,
        _ => 0,
    };
    if rank(second) > rank(first) { second } else { first }
}

pub(super) fn line_of(value: &Value) -> Option<u32> {
    value
        .get("line")
        .and_then(Value::as_u64)
        .and_then(|line| u32::try_from(line).ok())
}

/// Words of a long text as rows of at most `columns` characters.
fn wrapped(text: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > columns {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn more_row(count: u64, one: &str, many: &str) -> Option<Row> {
    let noun = if count == 1 { one } else { many };
    (count > 0).then(|| Row::new(Style::Use, format!("{count} more {noun}"), ""))
}

/// The files and use sites under a link or a group of links, each once.
fn sub_rows(links: &[&Value], rows: &mut Vec<Row>) {
    let mut seen_files = HashSet::new();
    let mut files_left = 0;
    for link in links {
        for file in items(link, "files") {
            if let Some(path) = text(file, "path")
                && seen_files.insert(path)
            {
                let state = text(file, "state");
                let row = Row::new(Style::Use, format!("{path}{}", state_mark(state)), "");
                rows.push(if state == Some("missing") { row } else { row.opens(path, None) });
            }
        }
        files_left = files_left.max(left_out(link, "files"));
    }
    rows.extend(more_row(files_left, "file", "files"));
    let mut also_left = 0;
    for link in links {
        for path in items(link, "also").filter_map(Value::as_str) {
            if seen_files.insert(path) {
                rows.push(Row::new(Style::Use, path.to_owned(), "also").opens(path, None));
            }
        }
        also_left = also_left.max(left_out(link, "also"));
    }
    rows.extend(more_row(also_left, "other file", "other files"));
    let mut seen_uses = HashSet::new();
    let mut uses_left = 0;
    for link in links {
        for site in items(link, "uses") {
            if let (Some(path), Some(line)) = (text(site, "path"), line_of(site))
                && seen_uses.insert((path, line))
            {
                rows.push(
                    Row::new(Style::Use, format!("{path}:{line}"), text(site, "text").unwrap_or_default().to_owned())
                        .opens(path, Some(line)),
                );
            }
        }
        uses_left = uses_left.max(left_out(link, "uses"));
    }
    rows.extend(more_row(uses_left, "use site", "use sites"));
}

pub(super) fn link_rows(link: &Value, facts: &Facts, rows: &mut Vec<Row>) {
    let target = link.get("target").unwrap_or(&Value::Null);
    let Some(path) = text(target, "path") else {
        return;
    };
    let state = text(link, "state");
    let name = match text(target, "symbol") {
        Some(symbol) => format!("{path} {symbol}{}", state_mark(state)),
        None => format!("{path}{}", state_mark(state)),
    };
    let note = text(link, "why")
        .or_else(|| text(link, "note"))
        .or_else(|| text(link, "role"))
        .unwrap_or_default()
        .to_owned();
    let mut row = Row::new(Style::Item, name, note);
    // A firmware link names its project folder and lists its files below.
    if link.get("files").is_none() && state != Some("missing") {
        row = row.opens(path, line_of(target));
    }
    if let Some(id) = text(link, "id").filter(|id| facts.declared.contains(*id)) {
        row.control = Some(Control::Remove(id.to_owned()));
    }
    rows.push(row);
    sub_rows(&[link], rows);
}

/// The derived links of one component: one row that names every pin it
/// binds, then its files and use sites once.
pub(super) fn component_rows(links: &[&Value], rows: &mut Vec<Row>) {
    let Some(first) = links.first() else {
        return;
    };
    let target = first.get("target").unwrap_or(&Value::Null);
    let Some(path) = text(target, "path") else {
        return;
    };
    let state = links.iter().fold(None, |state, link| worse(state, text(link, "state")));
    let pins: Vec<String> = links
        .iter()
        .map(|link| {
            let pin = link.pointer("/subject/contact").and_then(Value::as_str).unwrap_or("?");
            match text(link, "binding") {
                Some(binding) => format!("{binding} to {pin}"),
                None => pin.to_owned(),
            }
        })
        .collect();
    let subject = match (text(first, "requirement"), text(first, "implementation")) {
        (Some(requirement), Some(implementation)) => format!("Requirement {requirement} ({implementation})"),
        (Some(requirement), None) => format!("Requirement {requirement}"),
        _ => format!("Component {}", text(first, "component").unwrap_or_default()),
    };
    let mut row = Row::new(
        Style::Item,
        format!("{path}{}", state_mark(state)),
        format!("{subject} binds {}", pins.join(", ")),
    );
    if state != Some("missing") {
        row = row.opens(path, line_of(target));
    }
    rows.push(row);
    sub_rows(links, rows);
}

fn code_rows(code: &[&Value], facts: &Facts, rows: &mut Vec<Row>) {
    let mut done = HashSet::new();
    for (index, link) in code.iter().enumerate() {
        if done.contains(&index) {
            continue;
        }
        match text(link, "component") {
            Some(component) => {
                let group: Vec<usize> = (index..code.len())
                    .filter(|other| code.get(*other).is_some_and(|other| text(other, "component") == Some(component)))
                    .collect();
                let links: Vec<&Value> = group.iter().filter_map(|other| code.get(*other).copied()).collect();
                done.extend(group);
                component_rows(&links, rows);
            }
            None => link_rows(link, facts, rows),
        }
    }
}

fn names(value: &Value, key: &str) -> String {
    items(value, key).filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
}

/// What the reply says it does not cover: the links file, the project
/// folder, the build records and the links it withheld.
pub(super) fn coverage_rows(reply: &Value, facts: &Facts, rows: &mut Vec<Row>) {
    let detail = reply.get("coverage_detail").unwrap_or(&Value::Null);
    match text(detail, "links_file") {
        Some("invalid") => rows.push(Row::new(
            Style::Error,
            "Links file not read",
            text(detail, "links_error").unwrap_or_default().to_owned(),
        )),
        Some("partial") => {
            let total = number(detail, "invalid_links_total").unwrap_or(0);
            rows.push(Row::new(
                Style::Error,
                format!("{} in the links file not read", plural(total, "entry", "entries")),
                "",
            ));
            for invalid in items(detail, "invalid_links") {
                let id = text(invalid, "id").unwrap_or_default();
                let mut row = Row::new(
                    Style::Use,
                    id.to_owned(),
                    format!(
                        "{}: {}",
                        text(invalid, "kind").unwrap_or("entry"),
                        text(invalid, "error").unwrap_or_default()
                    ),
                );
                if facts.declared.contains(id) {
                    row.control = Some(Control::Remove(id.to_owned()));
                }
                rows.push(row);
            }
            rows.extend(more_row(left_out(detail, "invalid_links"), "entry", "entries"));
        }
        _ => {}
    }
    if text(detail, "root").is_some_and(|root| root != "given") {
        rows.push(Row::quiet("Project files not inspected: no project folder"));
    }
    for firmware in items(detail, "firmware") {
        for (key, label) in [
            ("changed_application_files", "Changed since the build record"),
            ("missing_application_files", "Missing since the build record"),
            ("refused_paths", "Paths the build record names outside the project"),
            ("unscanned_files", "Files not scanned for use sites"),
            ("skipped_components", "Components not read"),
        ] {
            let listed = names(firmware, key);
            if !listed.is_empty() {
                let more = left_out(firmware, key);
                let note = if more > 0 { format!("{listed} and {more} more") } else { listed };
                rows.push(Row::new(Style::Quiet, label, note));
            }
        }
        if let Some(state) = text(firmware, "state").filter(|state| *state != "read") {
            let record = text(firmware, "record").or_else(|| text(firmware, "project")).unwrap_or_default();
            let reason = text(firmware, "reason").map(|reason| reason.replace('_', " "));
            let state = state.replace('_', " ");
            rows.push(Row::new(
                Style::Quiet,
                format!("Build record {state}"),
                match reason {
                    Some(reason) => format!("{record}: {reason}"),
                    None => record.to_owned(),
                },
            ));
        }
    }
    let withheld = reply.get("withheld").unwrap_or(&Value::Null);
    let counts = [
        (number(withheld, "unreviewed_links").unwrap_or(0), "unreviewed"),
        (number(withheld, "disputed_links").unwrap_or(0), "disputed"),
    ];
    let said: Vec<String> = counts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    if !said.is_empty() {
        rows.push(Row::new(Style::Quiet, "Links withheld from the agent", said.join(", ")));
    }
    let firmware = withheld.get("firmware").unwrap_or(&Value::Null);
    let bindings = number(firmware, "unreviewed").unwrap_or(0) + number(firmware, "disputed").unwrap_or(0);
    if bindings > 0 {
        rows.push(Row::new(
            Style::Quiet,
            "Firmware bindings withheld",
            plural(bindings, "binding not accepted", "bindings not accepted"),
        ));
    }
}

pub(super) fn test_point_note(point: &Value) -> String {
    let place = point.get("place").unwrap_or(&Value::Null);
    let mut note = match (text(place, "occurrence"), text(place, "contact")) {
        (Some(occurrence), Some(contact)) => format!("{occurrence} {contact}"),
        (Some(occurrence), None) => occurrence.to_owned(),
        _ => "label only".to_owned(),
    };
    if point.get("resolved") == Some(&Value::Bool(false)) && point.get("place").is_some_and(|place| !place.is_null()) {
        note.push_str(" (unresolved)");
    }
    let channels: Vec<&str> = items(point, "assignments")
        .filter_map(|assignment| text(assignment, "channel"))
        .collect();
    if !channels.is_empty() {
        note.push_str(" · ");
        note.push_str(&channels.join(", "));
    }
    note
}

/// The context rows of the detail pane from an annotated `context` reply.
pub(crate) fn rows(reply: &Value, facts: &Facts) -> Vec<Row> {
    let mut rows = Vec::new();
    if let Some(description) = text(reply, "description").map(str::trim).filter(|d| !d.is_empty()) {
        rows.push(Row::head("Description"));
        rows.extend(prose_rows(description));
    }
    edit_rows(reply, facts, &mut rows);
    if nothing_linked(reply, facts) {
        // Most modules have nothing linked; they get one quiet line, plus
        // only what explains why links could be missing.
        rows.push(Row::quiet("No files linked to this module"));
        let detail = reply.get("coverage_detail").unwrap_or(&Value::Null);
        if matches!(text(detail, "links_file"), Some("invalid" | "partial")) {
            coverage_rows(&json_with_links_file_only(detail), facts, &mut rows);
        }
        if let Some(warning) = &facts.links_warning {
            rows.push(Row::new(Style::Error, warning.clone(), ""));
        }
        return rows;
    }
    let (documents, code): (Vec<&Value>, Vec<&Value>) = items(reply, "links")
        .partition(|link| text(link, "role").is_some_and(|role| DOCUMENT_ROLES.contains(&role)));

    rows.push(Row::head("Code"));
    let first = rows.len();
    code_rows(&code, facts, &mut rows);
    for proposal in facts.proposed.iter().take(MAX_PROPOSED) {
        rows.push(proposed_row(proposal));
    }
    if facts.proposed.len() > MAX_PROPOSED {
        rows.push(Row::quiet(format!(
            "{} more proposed by agent",
            facts.proposed.len() - MAX_PROPOSED
        )));
    }
    let sections = reply.get("sections").unwrap_or(&Value::Null);
    let links_total = sections.pointer("/links/total").and_then(Value::as_u64).unwrap_or(0);
    let links_shown = sections
        .pointer("/links/shown")
        .and_then(Value::as_u64)
        .unwrap_or(items(reply, "links").count() as u64);
    if links_total > links_shown {
        rows.push(Row::quiet(format!(
            "{} not shown",
            plural(links_total - links_shown, "more link", "more links")
        )));
    }
    if rows.len() == first && links_total == 0 {
        rows.push(Row::quiet("No files linked to this module"));
    }
    coverage_rows(reply, facts, &mut rows);
    if let Some(warning) = &facts.links_warning {
        rows.push(Row::new(Style::Error, warning.clone(), ""));
    }

    if !documents.is_empty() || !facts.documents.is_empty() {
        rows.push(Row::head("Documents"));
        for link in documents {
            link_rows(link, facts, &mut rows);
        }
        for document in &facts.documents {
            rows.push(
                Row::new(Style::Item, document.path.clone(), format!("evidence: {}", document.locator))
                    .opens(&document.path, None),
            );
        }
    }

    let points: Vec<&Value> = items(reply, "test_points").collect();
    if !points.is_empty() {
        rows.push(Row::head("Test points"));
        for point in &points {
            let name = text(point, "label").or_else(|| text(point, "id")).unwrap_or_default();
            rows.push(Row::new(Style::Item, name.to_owned(), test_point_note(point)));
        }
        let total = reply
            .pointer("/sections/test_points/total")
            .and_then(Value::as_u64)
            .unwrap_or(points.len() as u64);
        if total > points.len() as u64 {
            rows.push(Row::quiet(format!("{} more test points", total - points.len() as u64)));
        }
    }
    let mut size = Row::quiet(format!(
        "An agent gets {:.1} KB of context for this module",
        facts.bytes as f64 / 1024.
    ));
    size.tip = Some("Size of the full bkpt_system context query. Chat attaches a compact selection summary.".into());
    rows.push(size);
    rows
}

/// The rows are the module's context, not the line shown while it is read.
pub(crate) fn settled(rows: &[Row]) -> bool {
    !rows.iter().any(|row| row.style == Style::Pending)
}

/// Whether an action begun for the design `before` may finish with the
/// design `now` open: only the same file with the same digest.
pub(crate) fn same_design(before: Option<&(PathBuf, String)>, now: Option<&(PathBuf, String)>) -> bool {
    before.is_some() && before == now
}

/// What a jump to a proposal does with the rows shown now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewStep {
    /// The rows are being read, or are from before a change: keep the jump.
    Wait,
    Scroll(usize),
    /// Fresh rows without the entry: there is nothing to scroll to.
    Done,
}

pub(crate) fn review_step(rows: &[Row], fresh: bool, entry: &str) -> ReviewStep {
    if !fresh || !settled(rows) {
        return ReviewStep::Wait;
    }
    review_position(rows, entry).map_or(ReviewStep::Done, ReviewStep::Scroll)
}

/// The row of a proposal, by the id of its link or hand edit, with its
/// Accept and Dismiss.
pub(crate) fn review_position(rows: &[Row], entry: &str) -> Option<usize> {
    rows.iter().position(|row| match &row.control {
        Some(Control::Review(id)) => id == entry,
        Some(Control::ReviewEdit(at)) => at.id() == entry,
        _ => false,
    })
}

/// A wrapped paragraph, two lines to a row, so it reads as one paragraph
/// in a list whose rows are all one height.
pub(super) fn prose_rows(text: &str) -> Vec<Row> {
    wrapped(text, DESCRIPTION_COLUMNS)
        .chunks(2)
        .map(|lines| Row::new(Style::Prose, lines.join("\n"), ""))
        .collect()
}

/// A link the agent proposed: what it links and how, marked Proposed, with
/// what the agent read in the tooltip.
pub(super) fn proposed_row(proposal: &Proposed) -> Row {
    let target = match &proposal.symbol {
        Some(symbol) => format!("{} {symbol}", proposal.path),
        None => proposal.path.clone(),
    };
    let mut row = Row::new(Style::Item, format!("{target} · {}", proposal.role), "").opens(&proposal.path, None);
    row.badge = Some(Badge::Proposed);
    row.tip = Some(format!("{target} · {}\nProposed by the agent from: {}", proposal.role, proposal.basis).into());
    row.control = Some(Control::Review(proposal.id.clone()));
    row
}

/// Nothing is linked to the module, proposed for it, cited for it or placed
/// on it.
fn nothing_linked(reply: &Value, facts: &Facts) -> bool {
    let links_total = reply
        .pointer("/sections/links/total")
        .and_then(Value::as_u64)
        .unwrap_or(items(reply, "links").count() as u64);
    links_total == 0
        && items(reply, "links").next().is_none()
        && facts.proposed.is_empty()
        && facts.documents.is_empty()
        && items(reply, "test_points").next().is_none()
}

/// The reply reduced to its links file state, for the coverage rows of a
/// module with nothing linked.
fn json_with_links_file_only(detail: &Value) -> Value {
    let mut kept = serde_json::Map::new();
    for key in ["links_file", "links_error", "invalid_links", "invalid_links_total"] {
        if let Some(value) = detail.get(key) {
            kept.insert(key.into(), value.clone());
        }
    }
    serde_json::json!({ "coverage_detail": kept })
}

/// How many links each child of the module has, as the engine counted.
fn child_link_counts(reply: &Value) -> HashMap<String, u64> {
    items(reply, "children")
        .filter_map(|child| Some((text(child, "instance")?.to_owned(), number(child, "links")?)))
        .collect()
}

/// The unreviewed links of the links file on `instance` or inside it.
fn proposed_links(file: &links_file::LinksFile, instance: &str) -> Vec<Proposed> {
    let inside = |occurrence: &str| -> bool {
        occurrence == instance
            || occurrence
                .strip_prefix(instance)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    file.known_links()
        .filter(|link| file.review(link) == Some("unreviewed"))
        .filter(|link| link.subject.occurrence.as_deref().is_some_and(|occurrence| inside(occurrence)))
        .map(|link| Proposed {
            id: link.id.clone(),
            path: link.target.path.clone(),
            symbol: link.target.symbol.clone(),
            role: link.role.clone(),
            basis: file
                .evidence
                .get(&link.evidence)
                .and_then(|evidence| evidence.get("locator"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect()
}

/// The id of every link entry of the links file, readable or not.
fn entry_ids(file: &links_file::LinksFile) -> HashSet<String> {
    file.links
        .iter()
        .filter_map(|entry| match entry {
            super::view_file::Entry::Known(link) => Some(link.id.clone()),
            super::view_file::Entry::Opaque(value) => value.get("id").and_then(Value::as_str).map(str::to_owned),
        })
        .collect()
}

/// The evidence the module's definition cites, as `(source, locator)`: its
/// own record, then those of its contacts, slots and relations.
fn evidence_sources(design: &Value, definition: &Value) -> Vec<(String, String)> {
    let (Some(id), revision) = (text(definition, "id"), text(definition, "revision")) else {
        return Vec::new();
    };
    let Some(found) = items(design, "definitions")
        .find(|candidate| text(candidate, "id") == Some(id) && (revision.is_none() || text(candidate, "revision") == revision))
    else {
        return Vec::new();
    };
    let mut cited: Vec<&str> = text(found, "evidence").into_iter().collect();
    for key in ["contacts", "slots", "relations"] {
        cited.extend(items(found, key).filter_map(|entry| text(entry, "evidence")));
    }
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    for evidence in cited {
        let record = design.get("evidence").and_then(|map| map.get(evidence));
        if let Some(source) = record.and_then(|record| text(record, "source"))
            && seen.insert(source)
        {
            let locator = record.and_then(|record| text(record, "locator")).unwrap_or_default();
            sources.push((source.to_owned(), locator.to_owned()));
        }
    }
    sources
}

/// The project folder joined with a path the links file or the engine
/// names. Refused when the path could leave the folder.
pub(crate) fn confined(root: &Path, relative: &str) -> Result<PathBuf> {
    links_file::checked_path(relative).map_err(|refusal| anyhow::anyhow!("{relative}: {refusal}"))?;
    Ok(relative.split('/').fold(root.to_path_buf(), |path, segment| path.join(segment)))
}

/// A regular file inside the project folder, as found on disk, after any
/// links in its path are resolved. That resolved path is the one opened,
/// so nothing can swap the file for another between the check and the open.
pub(super) fn inside_on_disk(root: &Path, relative: &str) -> Result<PathBuf> {
    let joined = confined(root, relative)?;
    let root = std::fs::canonicalize(root).context("Cannot read the project folder")?;
    let resolved = std::fs::canonicalize(&joined).with_context(|| format!("{relative} is not in the project folder"))?;
    anyhow::ensure!(resolved.starts_with(&root), "{relative} resolves outside the project folder");
    anyhow::ensure!(resolved.is_file(), "{relative} is not a file");
    Ok(plain_path(&resolved))
}

fn evidence_documents(reply: &Value, design: &Value, root: &Path, design_folder: Option<&Path>) -> Vec<Document> {
    let definition = reply.get("definition").unwrap_or(&Value::Null);
    let mut documents = Vec::new();
    for (source, locator) in evidence_sources(design, definition) {
        if links_file::checked_path(&source).is_err() {
            continue;
        }
        let candidates = std::iter::once(root).chain(design_folder);
        let found = candidates.filter_map(|base| {
            let joined = confined(base, &source).ok()?;
            joined.is_file().then_some(joined)
        });
        if let Some(path) = found.into_iter().find_map(|path| links_file::relative_inside(root, &path).ok()) {
            documents.push(Document { path, locator });
        }
        if documents.len() == MAX_DOCUMENTS {
            break;
        }
    }
    documents
}

/// A path as a file change is matched against it. The same file can be
/// spelled with another drive letter case, separators or a verbatim
/// prefix; a mismatch would leave the pane stale until the next selection.
pub(crate) fn watch_key(path: &Path) -> String {
    path_key(path, Spelling::default())
}

/// The same where the file system was asked how it takes the case of letters.
/// That of a drive never counts.
pub(super) fn path_key(path: &Path, spelling: Spelling) -> String {
    let mut text = spelling.key(&plain_path(path).to_string_lossy().replace('\\', "/"));
    if cfg!(windows)
        && text.get(1..2) == Some(":")
        && let Some(drive) = text.get_mut(..1)
    {
        drive.make_ascii_lowercase();
    }
    text
}

/// The files a reply names, so a change to one of them refreshes it: link
/// targets, their files and use sites, documents and build records.
fn watched_files(reply: &Value, documents: &[Document], root: &Path) -> HashSet<String> {
    let mut paths: Vec<&str> = Vec::new();
    for link in items(reply, "links") {
        paths.extend(link.get("target").and_then(|target| text(target, "path")));
        paths.extend(items(link, "files").filter_map(|file| text(file, "path")));
        paths.extend(items(link, "also").filter_map(Value::as_str));
        paths.extend(items(link, "uses").filter_map(|site| text(site, "path")));
    }
    if let Some(detail) = reply.get("coverage_detail") {
        paths.extend(items(detail, "firmware").filter_map(|firmware| text(firmware, "record")));
    }
    paths.extend(documents.iter().map(|document| document.path.as_str()));
    paths
        .into_iter()
        .filter_map(|path| confined(root, path).ok())
        .map(|path| watch_key(&path))
        .take(MAX_WATCHED)
        .collect()
}

/// What a context reply was read for. A reply whose key no longer matches
/// what the pane shows is dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) design_path: PathBuf,
    /// The digest of the design file.
    pub(crate) design: String,
    /// The engineer's view file as the pane last saw it; a view edit
    /// changes names and test points.
    pub(crate) view: u64,
    pub(crate) instance: String,
}

struct Shown {
    /// The same reply as a map, laid out off the UI thread with the rows.
    map: Rc<super::context_map::MapLayout>,
    key: Key,
    /// The digest of the links file the reply was read with; `None`: none.
    /// A review carries it, so it acts only on what the engineer saw.
    links: Option<String>,
    rows: Rc<[Row]>,
    watched: HashSet<String>,
}

struct Pending {
    generation: u64,
    key: Key,
    _task: Task<()>,
}

struct Built {
    map: super::context_map::MapLayout,
    links: Option<String>,
    rows: Vec<Row>,
    watched: HashSet<String>,
    counts: HashMap<String, u64>,
}

/// What a chat's last message was about. Its queries default to that
/// module while the same design file (path and digest) is open: a redraw
/// after a hand edit, an Accept or a sidecar change keeps it. A message
/// sent with no context leaves no default.
pub(crate) struct ReadAnchor {
    pub(crate) conversation: String,
    pub(crate) instance: Option<String>,
    pub(crate) design: (PathBuf, String),
}

/// Keeps the newest anchors, one per conversation.
pub(crate) fn remember(anchors: &mut VecDeque<ReadAnchor>, anchor: ReadAnchor) {
    anchors.retain(|kept| kept.conversation != anchor.conversation);
    anchors.push_back(anchor);
    while anchors.len() > MAX_READ_ANCHORS {
        anchors.pop_front();
    }
}

/// The module a chat conversation is about, for the agent's queries that
/// name none; `None` when the conversation has no anchor or it is stale.
pub(crate) fn query_anchor<'a>(view: &'a SystemGraphView, conversation: Option<&str>) -> Option<&'a str> {
    read_anchor(&view.context.anchors, conversation?, view.design_identity().as_ref())
}

/// The module a conversation's last message was about, while the design it
/// was sent with is still the open one.
pub(crate) fn read_anchor<'a>(
    anchors: &'a VecDeque<ReadAnchor>,
    conversation: &str,
    current: Option<&(PathBuf, String)>,
) -> Option<&'a str> {
    let anchor = anchors.iter().rev().find(|anchor| anchor.conversation == conversation)?;
    (current == Some(&anchor.design)).then_some(anchor.instance.as_deref()).flatten()
}

/// The small form after a file was picked for "Link a file…".
pub(super) struct LinkForm {
    /// The design it was opened for; another design cancels it.
    design: Option<(PathBuf, String)>,
    pub(super) instance: String,
    contact: Option<String>,
    pub(super) path: SharedString,
    pub(super) role: SharedString,
    pub(super) symbol: Entity<InputState>,
    _events: Subscription,
}

/// The context state of the detail pane.
pub(super) struct State {
    /// The module the pane last asked about.
    subject: Option<String>,
    generation: u64,
    pending: Option<Pending>,
    shown: Option<Shown>,
    /// A write or a file change made the shown rows out of date.
    stale: bool,
    placeholder: Rc<[Row]>,
    /// One quiet row for a design that cannot be read with its files.
    blocked: Option<(&'static str, Rc<[Row]>)>,
    files: Option<Subscription>,
    /// The view file last seen, and how many times it changed.
    view_seen: (Weak<ViewFile>, u64),
    /// Per layer, how many links each of its modules has, from the last
    /// reply for that layer.
    counts: VecDeque<(Key, Rc<HashMap<String, u64>>)>,
    pub(super) link_form: Option<LinkForm>,
    pub(super) anchors: VecDeque<ReadAnchor>,
    /// The list positions drawn last, and how many of the first ones were
    /// context rows. The automation report says what the engineer sees.
    drawn: Option<(std::ops::Range<usize>, usize)>,
    /// The rows of the Map mode's side pane and the positions drawn last.
    map_pane: Option<(Rc<[Row]>, std::ops::Range<usize>)>,
    /// The entry id the last hand edit wrote.
    last_edit: Option<String>,
}

impl SystemGraphView {
    /// What a row of the pane acts on: the links file it was read from, as
    /// long as the design is still the one it was read for.
    pub(super) fn pane_seen(&self) -> Option<declared::Seen> {
        let shown = self.context.shown.as_ref()?;
        (self.design_identity() == Some((shown.key.design_path.clone(), shown.key.design.clone())))
            .then(|| declared::Seen::Digest(shown.links.clone()))
    }

    /// What the Diagram acts on: the links file its picture was drawn from.
    pub(super) fn picture_seen(&self) -> declared::Seen {
        declared::Seen::Digest(self.projected_links())
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            subject: None,
            generation: 0,
            pending: None,
            shown: None,
            stale: false,
            placeholder: Rc::from([Row::new(Style::Pending, PENDING_TEXT, "")]),
            blocked: None,
            files: None,
            view_seen: (Weak::new(), 0),
            counts: VecDeque::new(),
            link_form: None,
            anchors: VecDeque::new(),
            drawn: None,
            map_pane: None,
            last_edit: None,
        }
    }
}

/// What the detail pane shows of the context, with the module it is for.
#[derive(Clone)]
pub(crate) struct Panel {
    pub(crate) instance: String,
    /// The contact selected in that module, which a new link names.
    pub(crate) contact: Option<String>,
    pub(crate) rows: Rc<[Row]>,
    /// Why "Link a file…" cannot run here.
    pub(crate) link_blocker: Option<&'static str>,
    /// The form for the file just picked for this module.
    pub(crate) form: Option<FormShown>,
    /// The reply as a map, once it arrived.
    pub(crate) map: Option<Rc<super::context_map::MapLayout>>,
    /// The rows were read for this module after the last change, and no
    /// newer read is pending.
    pub(crate) fresh: bool,
}

/// The link form as the pane draws it.
#[derive(Clone)]
pub(crate) struct FormShown {
    pub(crate) path: SharedString,
    pub(crate) role: SharedString,
    pub(crate) symbol: Entity<InputState>,
}

impl SystemGraphView {
    /// Called while the detail list draws; nothing is redrawn for it.
    pub(super) fn note_drawn_rows(&mut self, range: std::ops::Range<usize>, context_rows: usize) {
        self.context.drawn = Some((range, context_rows));
    }

    /// Called while the Map mode's side pane draws; nothing is redrawn for it.
    pub(super) fn note_map_pane(&mut self, rows: &Rc<[Row]>, range: std::ops::Range<usize>) {
        let same = self.context.map_pane.as_ref().is_some_and(|(kept, _)| Rc::ptr_eq(kept, rows));
        if same {
            if let Some((_, drawn)) = &mut self.context.map_pane {
                *drawn = range;
            }
        } else {
            self.context.map_pane = Some((rows.clone(), range));
        }
    }

    fn view_revision(&mut self) -> u64 {
        let (seen, revision) = &mut self.context.view_seen;
        if seen.as_ptr() != Arc::as_ptr(&self.document.view) {
            *seen = Arc::downgrade(&self.document.view);
            *revision += 1;
        }
        *revision
    }

    /// The context rows for `instance`, asked for off the UI thread when
    /// the module, the design, its view file or its links changed. `None`
    /// when there is no module or no design is open.
    pub(super) fn context_panel(
        &mut self,
        instance: Option<String>,
        contact: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<Panel> {
        self.context.subject = instance.clone();
        if self
            .context
            .link_form
            .as_ref()
            .is_some_and(|form| form.design != self.design_identity())
        {
            self.context.link_form = None;
        }
        let instance = instance?;
        let source = self.portable_source()?;
        let link_blocker = self.links_blocker(cx);
        let form = self
            .context
            .link_form
            .as_ref()
            .filter(|form| form.instance == instance)
            .map(|form| FormShown {
                path: form.path.clone(),
                role: form.role.clone(),
                symbol: form.symbol.clone(),
            });
        let panel = |rows: Rc<[Row]>, map: Option<Rc<super::context_map::MapLayout>>, fresh: bool| Panel {
            instance: instance.clone(),
            contact: contact.clone(),
            rows,
            link_blocker,
            form: form.clone(),
            map,
            fresh,
        };
        // A design in a remote project is not read with its links and
        // files: say so once instead of guessing.
        let identity = self.design_identity().filter(|_| self.project.read(cx).is_local());
        let Some((design_path, design)) = identity else {
            let reason = link_blocker.unwrap_or(super::NO_OPEN_DESIGN);
            if self.context.blocked.as_ref().is_none_or(|(shown, _)| *shown != reason) {
                self.context.blocked = Some((reason, Rc::from([Row::quiet(reason)])));
            }
            let rows = self.context.blocked.as_ref().map(|(_, rows)| rows.clone())?;
            return Some(panel(rows, None, false));
        };
        let key = Key {
            design_path,
            design,
            view: self.view_revision(),
            instance: instance.clone(),
        };
        let current = self
            .context
            .shown
            .as_ref()
            .filter(|shown| shown.key == key)
            .map(|shown| (shown.rows.clone(), shown.map.clone()));
        let in_flight = self
            .context
            .pending
            .as_ref()
            .is_some_and(|pending| pending.key == key);
        if (current.is_none() || self.context.stale) && !in_flight {
            self.request_context(source, key, cx);
        }
        let fresh = !self.context.stale && self.context.pending.is_none();
        Some(match current {
            Some((rows, map)) => panel(rows, Some(map), fresh),
            None => panel(self.context.placeholder.clone(), None, false),
        })
    }

    /// How many links each module of `layer` has, once a reply for that
    /// layer arrived for the open design and view.
    pub(super) fn context_link_counts(&mut self, layer: &str) -> Option<Rc<HashMap<String, u64>>> {
        let (design_path, design) = self.design_identity()?;
        let view = self.view_revision();
        self.context
            .counts
            .iter()
            .rev()
            .find(|(key, _)| {
                key.instance == layer && key.design == design && key.design_path == design_path && key.view == view
            })
            .map(|(_, counts)| counts.clone())
    }

    fn request_context(&mut self, source: Arc<str>, key: Key, cx: &mut Context<Self>) {
        self.watch_context_files(cx);
        self.context.generation += 1;
        self.context.stale = false;
        let generation = self.context.generation;
        let query = self.engine_query(
            source.clone(),
            "context",
            Some(&key.instance),
            None,
            CONTEXT_LIMIT,
            crate::SystemQueryOptions::default(),
            cx,
        );
        // A planned module is in no operational answer: the pane asks with
        // planned elements included so it can show one at all, and in edit
        // mode so it lists what was planned.
        let planned = self.edit_mode() || self
            .assembly
            .as_ref()
            .and_then(|assembly| assembly.instances.iter().find(|instance| instance.id == key.instance))
            .is_some_and(|instance| instance.planned);
        let query = if planned { query.including_planned() } else { query };
        let links_path = links_file::links_path(&key.design_path);
        let root = self.design_root(cx);
        let design_folder = key.design_path.parent().map(Path::to_path_buf);
        let instance = key.instance.clone();
        let refused = self
            .assembly
            .as_ref()
            .and_then(|assembly| assembly.overlay.as_ref())
            .map(declared::overlay_errors)
            .unwrap_or_default();
        let disputed: Vec<Value> = self
            .assembly
            .as_ref()
            .map(|assembly| {
                assembly
                    .disputed
                    .iter()
                    .filter(|disputed| {
                        items(disputed, "endpoints").any(|end| {
                            text(end, "instance").is_some_and(|occurrence| {
                                occurrence == instance
                                    || occurrence.strip_prefix(instance.as_str()).is_some_and(|rest| rest.starts_with('/'))
                            })
                        })
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let built = cx
                    .background_spawn(async move {
                        let loaded = links_file::load(&links_path);
                        let reply = query.run().await;
                        build(reply, loaded, (disputed, refused), &source, &instance, root.as_deref(), design_folder.as_deref(), &links_path)
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if this
                        .context
                        .pending
                        .as_ref()
                        .is_none_or(|pending| pending.generation != generation)
                    {
                        return;
                    }
                    this.context.pending = None;
                    let counts = &mut this.context.counts;
                    counts.retain(|(kept, _)| kept.instance != key.instance);
                    counts.push_back((key.clone(), Rc::new(built.counts)));
                    while counts.len() > MAX_COUNTED_LAYERS {
                        counts.pop_front();
                    }
                    this.context.shown = Some(Shown {
                        map: Rc::new(built.map),
                        key,
                        links: built.links,
                        rows: built.rows.into(),
                        watched: built.watched,
                    });
                    cx.notify();
                })
                .log_err();
            }
        });
        self.context.pending = Some(Pending {
            generation,
            key,
            _task: task,
        });
    }

    /// Asks again for the shown module's context on the next render.
    pub(super) fn invalidate_context(&mut self) {
        self.context.pending = None;
        self.context.stale = true;
    }

    fn watch_context_files(&mut self, cx: &mut Context<Self>) {
        if self.context.files.is_some() {
            return;
        }
        self.context.files = Some(cx.subscribe(&self.project, |this, project, event: &project::Event, cx| {
            let project::Event::WorktreeUpdatedEntries(id, changes) = event else {
                return;
            };
            let Some(shown) = &this.context.shown else {
                return;
            };
            let Some(root) = project.read(cx).worktree_for_id(*id, cx).map(|tree| tree.read(cx).abs_path()) else {
                return;
            };
            let touched = changes.iter().any(|(path, _, _)| {
                let absolute = path
                    .as_unix_str()
                    .split('/')
                    .fold(root.to_path_buf(), |absolute, part| absolute.join(part));
                shown.watched.contains(&watch_key(&absolute))
            });
            if touched {
                this.invalidate_context();
                cx.notify();
            }
        }));
    }

    /// Accepts, dismisses or removes an entry of the links file, then reads
    /// the context again. It acts only on the links file the pane showed.
    pub(super) fn edit_context_link(&mut self, edit: Edit, id: String, cx: &mut Context<Self>) {
        let op = match edit {
            Edit::Accept => links_file::LinkOp::Accept { id },
            Edit::Dismiss => links_file::LinkOp::Dismiss { id },
            Edit::Remove => links_file::LinkOp::Remove { id },
        };
        let seen = self.context.shown.as_ref().and_then(|shown| shown.links.clone());
        self.write_links(op, seen, cx);
    }

    pub(super) fn write_links(&mut self, op: links_file::LinkOp, seen: Option<String>, cx: &mut Context<Self>) {
        self.write_to_links(move |design, root| links_file::edit_beside(design, root, op, seen.as_deref()), cx);
    }

    /// Changes the link `shown` as a card shows it, off the UI thread.
    pub(super) fn change_link(&mut self, op: links_file::LinkOp, shown: super::inside::FactLink, cx: &mut Context<Self>) {
        self.write_to_links(move |design, root| links_file::edit_shown_beside(design, root, op, (&shown.id, &shown.stated)), cx);
    }

    fn write_to_links(&mut self, write: impl FnOnce(&Path, &Path) -> anyhow::Result<String> + Send + 'static, cx: &mut Context<Self>) {
        if let Some(blocker) = self.links_blocker(cx) {
            self.error = Some(blocker.into());
            cx.notify();
            return;
        }
        let (Some((design, _)), Some(root)) = (self.design_identity(), self.design_root(cx)) else {
            return;
        };
        let write = cx.background_spawn(async move { write(&design, &root) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.error = Some(if bkpt_system_graph::sidecar::changed_on_disk(&error) {
                        links_file::ENGINEER_CONFLICT.to_owned()
                    } else {
                        format!("{error:#}")
                    });
                }
                this.invalidate_context();
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    /// One hand edit by the engineer, checked against the open design at
    /// once and written off the UI thread. A review, change or removal acts
    /// only on the links file the pane showed. Returns false, with the
    /// reason in the error row, when the edit is refused before writing.
    pub(super) fn write_declared(&mut self, op: declared::EditOp, seen: declared::Seen, cx: &mut Context<Self>) -> bool {
        if let Some(blocker) = self.links_blocker(cx) {
            self.error = Some(blocker.into());
            cx.notify();
            return false;
        }
        let (Some((design, _)), Some(assembly), Some(root)) = (self.design_identity(), self.assembly.clone(), self.design_root(cx))
        else {
            return false;
        };
        if let Some(blocker) = self.links_v2_blocker(&op) {
            self.error = Some(blocker);
            cx.notify();
            return false;
        }
        let graph = declared::Graph::of(&assembly);
        if op.proposable()
            && let Err(refusal) = declared::apply(&links_file::LinksFile::default(), op.clone(), &declared::Author::Engineer, &graph)
        {
            self.error = Some(refusal);
            cx.notify();
            return false;
        }
        let done = op.clone();
        let write = cx.background_spawn({
            let design = design.clone();
            async move { declared::edit_beside_written(&design, &root, op, &declared::Author::Engineer, &graph, seen) }
        });
        self.edit.write_started();
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                this.edit.write_finished();
                match result {
                    Ok(written) => {
                        this.error = None;
                        // Only a write that changed the file is a step to undo.
                        // Another design opened meanwhile has its own history
                        // and journal; this edit belongs to neither.
                        let still_open = this.document.source_path() == Some(design.as_path());
                        if written.applied.created && still_open {
                            let event = bkpt_system_graph::journal::hand_edit(&done, &written.before, &written.applied.file, &written.applied.id);
                            match bkpt_system_graph::transaction::Transaction::between(&written.before, &written.applied.file) {
                                Ok(transaction) if !transaction.is_empty() => {
                                    let step = this.document.record_structure_step(super::document::StructureStep { design, transaction });
                                    if let Some(event) = &event {
                                        this.edit.describe_step(&step, format!("the hand edit that {}", event.phrase()));
                                    }
                                }
                                Ok(_) => {}
                                Err(reason) => log::warn!("A hand edit was written but cannot be undone: {reason}"),
                            }
                            if let Some(event) = event {
                                this.journal_write(event);
                            }
                        }
                        this.context.last_edit = Some(written.applied.id);
                    }
                    Err(error) => {
                        this.error = Some(if bkpt_system_graph::sidecar::changed_on_disk(&error) {
                            links_file::ENGINEER_CONFLICT.to_owned()
                        } else {
                            format!("{error:#}")
                        })
                    }
                }
                this.reproject(cx);
                this.invalidate_context();
                cx.notify();
            })
            .log_err();
        })
        .detach();
        true
    }

    /// "Link a file…": the engineer picks a project file, then chooses its
    /// role and an optional symbol in a small form.
    pub(super) fn link_context_file(
        &mut self,
        instance: String,
        contact: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(blocker) = self.links_blocker(cx) {
            self.error = Some(blocker.into());
            cx.notify();
            return;
        }
        let Some(root) = self.design_root(cx) else {
            return;
        };
        // The file is linked to the design open when the picker opened; one
        // opened while it was up gets nothing.
        let design = self.design_identity();
        let queued = match self.take_link_file() {
            Ok(queued) => queued,
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let prompt = format!(
            "Link a file in {} to {}",
            root.display(),
            self.topology.latest().layer_label(&instance)
        );
        cx.spawn_in(window, async move |this, cx| {
            let picked = match queued {
                Some(picked) => picked,
                None => {
                    let paths = cx.update(|_, cx| {
                        cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some(prompt.into()),
                        })
                    })?;
                    paths.await??.and_then(|mut paths| paths.pop())
                }
            };
            let Some(picked) = picked else {
                return anyhow::Ok(());
            };
            let relative = cx
                .background_spawn(async move { links_file::relative_inside(&root, &picked) })
                .await;
            this.update_in(cx, |this, window, cx| {
                match relative {
                    Ok(_) if !same_design(design.as_ref(), this.design_identity().as_ref()) => {
                        this.error = Some("Another design was opened while the file was picked. Pick the file again.".into());
                    }
                    Ok(path) => this.open_link_form(design, instance, contact, path, window, cx),
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn open_link_form(
        &mut self,
        design: Option<(PathBuf, String)>,
        instance: String,
        contact: Option<String>,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let symbol = cx.new(|cx| InputState::new(window, cx).placeholder("Symbol (optional)"));
        let events = cx.subscribe(&symbol, |view, _, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                view.save_link_form(cx);
            }
        });
        let role = links_file::role_for(&path);
        self.context.link_form = Some(LinkForm {
            design,
            instance,
            contact,
            path: path.into(),
            role: role.into(),
            symbol,
            _events: events,
        });
    }

    pub(super) fn set_link_role(&mut self, role: &'static str, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.context.link_form {
            form.role = role.into();
            cx.notify();
        }
    }

    pub(super) fn cancel_link_form(&mut self, cx: &mut Context<Self>) {
        self.context.link_form = None;
        cx.notify();
    }

    /// Writes the link the form describes, accepted, from the engineer. A
    /// refusal keeps the form open with its message in the error row.
    pub(super) fn save_link_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.context.link_form else {
            return;
        };
        if form.design != self.design_identity() {
            self.context.link_form = None;
            self.error = Some("The design changed while the link was being made. Pick the file again.".into());
            cx.notify();
            return;
        }
        let symbol = form.symbol.read(cx).value().trim().to_owned();
        let request = links_file::LinkRequest {
            occurrence: form.instance.clone(),
            contact: form.contact.clone(),
            path: form.path.to_string(),
            symbol: (!symbol.is_empty()).then_some(symbol),
            role: form.role.to_string(),
            sha256: None,
        };
        if let Err(refusal) = links_file::checked_request(&request) {
            self.error = Some(refusal.to_string());
            cx.notify();
            return;
        }
        self.context.link_form = None;
        self.write_links(links_file::LinkOp::Declare { request, note: None }, None, cx);
    }

    /// Opens a linked project file in an editor, at its line when it has one.
    pub(super) fn open_context_file(&mut self, target: FileTarget, window: &mut Window, cx: &mut Context<Self>) {
        let refused = |this: &mut Self, message: String, cx: &mut Context<Self>| {
            this.error = Some(message);
            cx.notify();
        };
        let Some(root) = self.design_root(cx) else {
            return refused(
                self,
                self.links_blocker(cx).unwrap_or(super::OUTSIDE_PROJECT).into(),
                cx,
            );
        };
        if let Err(error) = confined(&root, &target.path) {
            return refused(self, format!("{error:#}"), cx);
        }
        let Some(workspace) = Workspace::for_window(window, cx).map(|workspace| workspace.downgrade()) else {
            return refused(self, "Open System Graph in a workspace window to open files.".into(), cx);
        };
        let FileTarget { path: relative, line } = target;
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let path = cx
                    .background_spawn(async move { inside_on_disk(&root, &relative) })
                    .await?;
                let opening = workspace.update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(path, Default::default(), window, cx)
                })?;
                let item = opening.await?;
                if let Some(line) = line
                    && let Some(editor) = item.downcast::<Editor>()
                {
                    editor.update_in(cx, |editor, window, cx| {
                        let point = editor.buffer().read(cx).snapshot(cx).clip_point(
                            language::Point::new(line.saturating_sub(1), 0),
                            language::Bias::Left,
                        );
                        editor.change_selections(
                            editor::SelectionEffects::scroll(editor::scroll::Autoscroll::center()),
                            window,
                            cx,
                            |selections| selections.select_ranges([point..point]),
                        );
                    })?;
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    this.error = Some(format!("{error:#}"));
                    cx.notify();
                })
                .log_err();
            }
        })
        .detach();
    }

    /// A chat sent a message about `instance` (`None`: about nothing):
    /// that conversation's queries default to it while this design is open.
    pub(crate) fn remember_chat_anchor(&mut self, conversation: &str, instance: Option<String>) {
        let Some(design) = self.design_identity() else {
            return;
        };
        remember(
            &mut self.context.anchors,
            ReadAnchor {
                conversation: conversation.to_owned(),
                instance,
                design,
            },
        );
    }

    /// The context the detail pane shows for its module, for the hidden
    /// automation hook only.
    #[cfg(feature = "automation")]
    pub(crate) fn context_report(&self) -> Value {
        let design = self.design_identity();
        let current = |key: &Key| {
            design.as_ref() == Some(&(key.design_path.clone(), key.design.clone()))
                && self.context.subject.as_ref() == Some(&key.instance)
                && key.view == self.context.view_seen.1
        };
        let shown = self.context.shown.as_ref().filter(|shown| current(&shown.key));
        let pending = self.context.pending.as_ref().is_some_and(|pending| current(&pending.key));
        let blocked = self.context.blocked.as_ref().map(|(_, rows)| rows);
        let (state, rows) = match (&self.context.subject, shown) {
            (None, _) => ("none", None),
            (Some(_), _) if self.portable_source().is_none() => ("none", None),
            (Some(_), _) if design.is_none() => ("blocked", blocked),
            // A reply the engine refused is one error row.
            (Some(_), Some(shown)) if shown.rows.first().is_some_and(|row| row.style == Style::Error) => {
                ("error", Some(&shown.rows))
            }
            (Some(_), Some(shown)) => ("loaded", Some(&shown.rows)),
            (Some(_), None) if pending => ("loading", Some(&self.context.placeholder)),
            (Some(_), None) => ("idle", None),
        };
        let change_rows = self.context.subject.as_deref().map(|id|self.change_rows(id)).unwrap_or_default();
        let rows = rows.map(|rows|change_rows.iter().chain(rows.iter()).collect::<Vec<_>>());
        serde_json::json!({
            "subject": self.context.subject,
            "state": state,
            "refreshing": shown.is_some() && pending,
            "key": shown.map(|shown| serde_json::json!({
                "design_path": shown.key.design_path,
                "design": shown.key.design,
                "links": shown.links,
                "view": shown.key.view,
                "instance": shown.key.instance,
            })),
            "rows": rows.as_ref().map(|rows| rows.iter().map(|row|row.text()).collect::<Vec<_>>()).unwrap_or_default(),
            // Context rows come first in the list, so row n is list position n.
            "drawn": rows.as_ref().map(|rows| {
                (0..rows.len())
                    .map(|position| {
                        self.context.drawn.as_ref().is_some_and(|(range, count)| {
                            *count == rows.len() && range.contains(&position)
                        })
                    })
                    .collect::<Vec<_>>()
            }).unwrap_or_default(),
            "drawn_range": self.context.drawn.as_ref().map(|(range, count)| serde_json::json!({
                "first": range.start, "end": range.end, "context_rows": count,
            })),
            "link_form": self.context.link_form.as_ref().map(|form| serde_json::json!({
                "instance": form.instance, "path": form.path.as_ref(), "role": form.role.as_ref(),
            })),
            "read_anchors": self.context.anchors.len(),
            "proposals": self.proposals_report(),
            "changes": self.changes.report.as_ref(),
            "change_status": self.change_summary(),
            "hand_edits": {
                "module_badge": self.context.subject.as_deref().and_then(|subject| {
                    let scene = self.assembly.as_ref()?.scene(subject)?;
                    let own = scene.provenance.as_ref().and_then(declared::badge);
                    let points = scene
                        .contacts
                        .iter()
                        .filter_map(|contact| contact.provenance.as_ref().and_then(declared::badge))
                        .fold(None, |strongest, next| Badge::strongest(strongest, Some(next)));
                    Badge::strongest(own, points).map(|badge| badge.label())
                }),
                "layer_counts": self.layer_canvas.badge_counts().map(|[declared, proposed, differs]| serde_json::json!({
                    "declared": declared, "proposed": proposed, "differs": differs,
                })),
                "last_edit": self.context.last_edit,
                "stale": self.document.projection_stale,
                "overlay": self.assembly.as_ref().and_then(|assembly| assembly.overlay.clone()),
                "disputed": self.assembly.as_ref().map_or(0, |assembly| assembly.disputed.len()),
                "connecting": self.connecting_report(),
            },
            "edit": self.edit_report(),
            "diagram": self.layer_canvas.layout_report(),
            "map_pane": self.context.map_pane.as_ref().map(|(rows, range)| serde_json::json!({
                "rows": rows.iter().map(Row::text).collect::<Vec<_>>(),
                "drawn": (0..rows.len()).map(|position| range.contains(&position)).collect::<Vec<_>>(),
            })),
            "map": shown.map(|shown| serde_json::json!({
                "capped": shown.map.capped,
                "nodes": shown.map.nodes.iter().enumerate().map(|(index, node)| serde_json::json!({
                    "n": index, "kind": node.kind.name(), "label": node.label, "ring": node.ring,
                    "parent": node.parent, "dashed": node.dashed,
                })).collect::<Vec<_>>(),
            })),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn build(
    reply: Result<Value>,
    loaded: links_file::Loaded,
    (disputed, refused): (Vec<Value>, Vec<(String, String)>),
    source: &str,
    instance: &str,
    root: Option<&Path>,
    design_folder: Option<&Path>,
    links_path: &Path,
) -> Built {
    let mut watched = HashSet::from([watch_key(links_path)]);
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) => {
            return Built {
                map: Default::default(),
                links: loaded.hash,
                rows: vec![Row::new(Style::Error, format!("{error:#}"), "")],
                watched,
                counts: HashMap::new(),
            };
        }
    };
    let documents = root
        .and_then(|root| serde_json::from_str(source).ok().map(|design| evidence_documents(&reply, &design, root, design_folder)))
        .unwrap_or_default();
    if let Some(root) = root {
        watched.extend(watched_files(&reply, &documents, root));
    }
    let bytes = serde_json::to_string(&reply).map_or(0, |text| text.len());
    let facts = Facts {
        proposed: proposed_links(&loaded.file, instance),
        declared: entry_ids(&loaded.file),
        documents,
        links_warning: loaded.warning,
        bytes,
        edits: declared::listed(&loaded.file, instance),
        disputed,
        refused,
    };
    Built {
        map: super::context_map::layout(&reply, &facts),
        links: loaded.hash,
        rows: rows(&reply, &facts),
        watched,
        counts: child_link_counts(&reply),
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in gpui's `test` attribute.
    use super::{
        Control, Document, Facts, Key, Proposed, ReadAnchor, Row, Style, child_link_counts, confined, entry_ids,
        evidence_sources, inside_on_disk, proposed_links, read_anchor, remember, rows, watch_key, wrapped,
    };
    use crate::system_graph::links_file;
    use anyhow::Result;
    use serde_json::{Value, json};
    use std::{
        collections::{HashSet, VecDeque},
        path::{Path, PathBuf},
    };

    /// `bkpt-system query context --instance root/controller` on the
    /// TankGuard demo with its links file and project root, as the release
    /// engine printed it on 2026-12-02 after its fix round.
    const TANKGUARD_CONTROLLER: &str = r#"{"ancestry":[{"instance":"root","label":"TankGuard"}],"ancestry_total":1,"children":[{"children":0,"contacts":2,"definition":"driver","instance":"root/controller/driver","label":"Sounder driver","links":0},{"children":0,"contacts":1,"definition":"hush","instance":"root/controller/hush","label":"Hush button","links":0},{"children":0,"contacts":0,"definition":"led","instance":"root/controller/led","label":"Status LED","links":0},{"children":0,"contacts":5,"definition":"mcu","instance":"root/controller/mcu","label":"Microcontroller","links":3},{"children":0,"contacts":2,"definition":"regulator","instance":"root/controller/regulator","label":"Regulator","links":0},{"children":0,"contacts":4,"definition":"transceiver","instance":"root/controller/transceiver","label":"Transceiver","links":0}],"context":"as_designed","coverage":"partial","coverage_detail":{"firmware":[{"changed_application_files":["firmware/main.c"],"changed_application_files_total":1,"id":"app","missing_application_files":[],"missing_application_files_total":0,"occurrence":"root/controller/mcu","omitted":{"application_files":0,"component_files":0,"components":0,"function_names":0},"part":"STM32G564RET3","project":"firmware","record":"firmware/bkpt-project.json","refused_paths":[],"refused_paths_total":0,"review":"accepted","skipped_components":[],"skipped_components_total":0,"state":"read","unscanned_files":[],"unscanned_files_total":0}],"firmware_total":1,"links_file":"present","root":"given","unlinked":["root/controller","root/controller/driver","root/controller/hush","root/controller/led","root/controller/regulator","root/controller/transceiver"],"unlinked_total":6},"definition":{"id":"controller","revision":"1"},"description":null,"functions":[],"instance":"root/controller","label":"Controller board","links":[{"evidence":{"locator":"application_files","sha256":"1b05c27cb8f5d40a4756949ae0c66450cf0166d2396e05da4c231919f371e90e","source":"firmware/bkpt-project.json"},"files":[{"path":"firmware/main.c","state":"changed"},{"path":"firmware/main.h","state":"current"}],"files_total":2,"id":"build:app","origin":"build_record","part":"STM32G564RET3","review":"accepted","role":"firmware","scope":"descendant","state":"changed","subject":{"instance":"root/controller/mcu"},"target":{"path":"firmware"},"why":"Firmware project firmware builds this occurrence for STM32G564RET3"},{"also":["firmware/bkpt_components/bkpt_216a660a728fe2e2.h"],"also_total":1,"binding":"pad_a","component":"bkpt_216a660a728fe2e2","evidence":{"locator":"architecture.components[instance=bkpt_216a660a728fe2e2]","sha256":"1b05c27cb8f5d40a4756949ae0c66450cf0166d2396e05da4c231919f371e90e","source":"firmware/bkpt-project.json"},"id":"build:app:bkpt_216a660a728fe2e2:pad_a","implementation":"hal2.play-software-gate","origin":"build_record","requirement":"sounder","review":"accepted","role":"configures","scope":"descendant","state":"current","subject":{"contact":"PC13","instance":"root/controller/mcu"},"target":{"path":"firmware/bkpt_components/bkpt_216a660a728fe2e2.c"},"uses":[{"line":85,"path":"firmware/main.c","text":"sounder_status = bkpt_216a660a728fe2e2_set_trigger(next_trigger);"},{"line":128,"path":"firmware/main.c","text":"if (bkpt_216a660a728fe2e2_init() != HAL_OK) { return -1; }"},{"line":129,"path":"firmware/main.c","text":"if (bkpt_216a660a728fe2e2_set_trigger(1U) != HAL_OK) { return -1; }"}],"uses_total":3,"why":"Requirement sounder (hal2.play-software-gate) binds pad_a to PC13"},{"also":["firmware/bkpt_components/bkpt_216a660a728fe2e2.h"],"also_total":1,"binding":"pad_out","component":"bkpt_216a660a728fe2e2","evidence":{"locator":"architecture.components[instance=bkpt_216a660a728fe2e2]","sha256":"1b05c27cb8f5d40a4756949ae0c66450cf0166d2396e05da4c231919f371e90e","source":"firmware/bkpt-project.json"},"id":"build:app:bkpt_216a660a728fe2e2:pad_out","implementation":"hal2.play-software-gate","origin":"build_record","requirement":"sounder","review":"accepted","role":"configures","scope":"descendant","state":"current","subject":{"contact":"PD11","instance":"root/controller/mcu"},"target":{"path":"firmware/bkpt_components/bkpt_216a660a728fe2e2.c"},"uses":[{"line":85,"path":"firmware/main.c","text":"sounder_status = bkpt_216a660a728fe2e2_set_trigger(next_trigger);"},{"line":128,"path":"firmware/main.c","text":"if (bkpt_216a660a728fe2e2_init() != HAL_OK) { return -1; }"},{"line":129,"path":"firmware/main.c","text":"if (bkpt_216a660a728fe2e2_set_trigger(1U) != HAL_OK) { return -1; }"}],"uses_total":3,"why":"Requirement sounder (hal2.play-software-gate) binds pad_out to PD11"}],"links_snapshot":"b1d8c0df1a95fe4e9eaf8036a6e5a9acb0988b267b37ae8d59e090d942efb258","next_cursor":null,"operation":"context","parent":"root","peers":[{"instance":"root/panel","label":"Panel link","via":[{"boundary":null,"contact":"a","contact_label":"RS485 A","inside":[{"contact":"a","instance":"root/controller/transceiver","label":"RS485 A"}],"inside_total":1,"kind":"continuity","owner":"root","peer_contact":"a","relation":"panel_a","review":"accepted"},{"boundary":null,"contact":"b","contact_label":"RS485 B","inside":[{"contact":"b","instance":"root/controller/transceiver","label":"RS485 B"}],"inside_total":1,"kind":"continuity","owner":"root","peer_contact":"b","relation":"panel_b","review":"accepted"}],"via_total":2},{"instance":"root/probe","label":"Level probe","via":[{"boundary":null,"contact":"level","contact_label":"Level input","inside":[{"contact":"level","instance":"root/controller/mcu","label":"Level input unspecified pad"}],"inside_total":1,"kind":"continuity","owner":"root","peer_contact":"output","relation":"level_wire","review":"accepted"}],"via_total":1},{"instance":"root/sounder","label":"Piezo sounder","via":[{"boundary":null,"contact":"sounder","contact_label":"Sounder output","inside":[{"contact":"output","instance":"root/controller/driver","label":"Piezo drive output"}],"inside_total":1,"kind":"continuity","owner":"root","peer_contact":"input","relation":"piezo_wire","review":"accepted"}],"via_total":1},{"instance":"root/supply","label":"Supply","via":[{"boundary":null,"contact":"vin","contact_label":"12 V input","inside":[{"contact":"vin","instance":"root/controller/regulator","label":"12 V input"}],"inside_total":1,"kind":"continuity","owner":"root","peer_contact":"output","relation":"supply_wire","review":"accepted"}],"via_total":1}],"policy":"accepted","protocol":1,"rows":[],"sections":{"children":{"shown":6,"total":6},"functions":{"shown":0,"total":0},"links":{"shown":3,"total":3},"peers":{"shown":4,"total":4}},"snapshot":"78ebcc8f79a2ecf53f0efc9010c6b957d39af458161fc5cf631b59a6c4dbc7af","total":0,"withheld":{"disputed_functions":0,"disputed_links":0,"firmware":{"disputed":0,"unreviewed":0},"unreviewed_functions":0,"unreviewed_links":0}}"#;

    /// What Studio adds for the demo's view file: its two test points, the
    /// first on PD11 with the scope's channel 1 on it.
    fn annotated() -> Result<Value> {
        let mut reply: Value = serde_json::from_str(TANKGUARD_CONTROLLER)?;
        reply["test_points"] = json!([
            {"id": "tp-0352a778", "label": "PD11 SOUNDER_DRV", "resolved": true,
             "place": {"occurrence": "root/controller/mcu", "contact": "PD11"}, "stated_to_agent": true,
             "assignments": [{"instrument": "scope/Siglent%20Technologies/SDS3034X%20HD/SDS3HA0Q800623",
                              "channel": "CH1", "reference": "tp-e04e6cbb", "stated_to_agent": true}]},
            {"id": "tp-e04e6cbb", "label": "Board ground", "resolved": true,
             "place": {"occurrence": "root/controller", "contact": "ground"}, "stated_to_agent": true,
             "assignments": []}
        ]);
        reply["sections"]["test_points"] = json!({"total": 2, "shown": 2});
        reply["view"] = json!({"groups": [], "hidden": []});
        Ok(reply)
    }

    fn texts(rows: &[Row]) -> Vec<String> {
        rows.iter().map(Row::text).collect()
    }

    fn tankguard_facts(reply: &Value) -> Result<Facts> {
        Ok(Facts {
            documents: vec![Document {
                path: "demo.md".into(),
                locator: "The product, What is really on the bench, and Step 1; lines 22 to 73".into(),
            }],
            bytes: serde_json::to_vec(reply)?.len(),
            ..Facts::default()
        })
    }

    #[test]
    fn the_controller_of_tankguard_shows_its_code_documents_and_test_points() -> Result<()> {
        let reply = annotated()?;
        let facts = tankguard_facts(&reply)?;
        let kilobytes = format!("{:.1}", facts.bytes as f64 / 1024.);
        let shown = rows(&reply, &facts);
        let expected = vec![
            "# Code".to_owned(),
            "firmware (changed) | Firmware project firmware builds this occurrence for STM32G564RET3".to_owned(),
            "  firmware/main.c (changed)".to_owned(),
            "  firmware/main.h".to_owned(),
            "firmware/bkpt_components/bkpt_216a660a728fe2e2.c | Requirement sounder (hal2.play-software-gate) binds pad_a to PC13, pad_out to PD11".to_owned(),
            "  firmware/bkpt_components/bkpt_216a660a728fe2e2.h | also".to_owned(),
            "  firmware/main.c:85 | sounder_status = bkpt_216a660a728fe2e2_set_trigger(next_trigger);".to_owned(),
            "  firmware/main.c:128 | if (bkpt_216a660a728fe2e2_init() != HAL_OK) { return -1; }".to_owned(),
            "  firmware/main.c:129 | if (bkpt_216a660a728fe2e2_set_trigger(1U) != HAL_OK) { return -1; }".to_owned(),
            "Changed since the build record | firmware/main.c".to_owned(),
            "# Documents".to_owned(),
            "demo.md | evidence: The product, What is really on the bench, and Step 1; lines 22 to 73".to_owned(),
            "# Test points".to_owned(),
            "PD11 SOUNDER_DRV | root/controller/mcu PD11 · CH1".to_owned(),
            "Board ground | root/controller ground".to_owned(),
            format!("An agent gets {kilobytes} KB of context for this module"),
        ];
        assert_eq!(texts(&shown), expected);
        for line in &expected {
            assert!(!line.contains('\u{2014}'), "{line}");
        }

        let opens = |name: &str| shown.iter().find(|row| row.name.as_ref() == name).and_then(|row| row.open.clone());
        assert_eq!(opens("firmware (changed)"), None, "a project folder does not open in an editor");
        assert_eq!(opens("firmware/main.c:85").map(|target| (target.path, target.line)), Some(("firmware/main.c".into(), Some(85))));
        assert_eq!(
            opens("firmware/bkpt_components/bkpt_216a660a728fe2e2.h").map(|target| target.path),
            Some("firmware/bkpt_components/bkpt_216a660a728fe2e2.h".into())
        );
        assert_eq!(opens("demo.md").map(|target| target.path), Some("demo.md".into()));
        assert!(shown.iter().all(|row| row.control.is_none()), "build record links are not removable");
        Ok(())
    }

    #[test]
    fn the_map_of_the_tankguard_controller() -> Result<()> {
        use crate::system_graph::context_map::{MapKind, layout};
        let reply = annotated()?;
        let map = layout(&reply, &tankguard_facts(&reply)?);
        let nodes: Vec<(MapKind, &str, usize, Option<usize>)> =
            map.nodes.iter().map(|node| (node.kind, node.label.as_str(), node.ring, node.parent)).collect();
        assert_eq!(
            nodes,
            [
                (MapKind::Module, "Controller board", 0, None),
                (MapKind::Part, "Sounder driver", 1, Some(0)),
                (MapKind::Part, "Hush button", 1, Some(0)),
                (MapKind::Part, "Status LED", 1, Some(0)),
                (MapKind::Part, "Microcontroller", 1, Some(0)),
                (MapKind::Part, "Regulator", 1, Some(0)),
                (MapKind::Part, "Transceiver", 1, Some(0)),
                (MapKind::Peer, "Panel link: RS485 A, RS485 B", 2, Some(0)),
                (MapKind::Inside, "transceiver a", 3, Some(7)),
                (MapKind::Inside, "transceiver b", 3, Some(7)),
                (MapKind::Peer, "Level probe: Level input", 2, Some(0)),
                (MapKind::Inside, "mcu level", 3, Some(10)),
                (MapKind::Peer, "Piezo sounder: Sounder output", 2, Some(0)),
                (MapKind::Inside, "driver output", 3, Some(12)),
                (MapKind::Peer, "Supply: 12 V input", 2, Some(0)),
                (MapKind::Inside, "regulator vin", 3, Some(14)),
                (MapKind::Firmware, "firmware (changed)", 2, Some(0)),
                (MapKind::Code, "main.c (changed)", 2, Some(0)),
                (MapKind::Code, "main.h", 2, Some(0)),
                (MapKind::Code, "bkpt_216a660a728fe2e2.c", 2, Some(0)),
                (MapKind::Use, "main.c:85", 3, Some(19)),
                (MapKind::Use, "main.c:128", 3, Some(19)),
                (MapKind::Use, "main.c:129", 3, Some(19)),
                (MapKind::Code, "bkpt_216a660a728fe2e2.h", 2, Some(0)),
                (MapKind::Document, "demo.md", 2, Some(0)),
                (MapKind::TestPoint, "PD11 SOUNDER_DRV", 2, Some(0)),
                (MapKind::Channel, "CH1", 3, Some(25)),
                (MapKind::TestPoint, "Board ground", 2, Some(0)),
            ]
        );
        assert!(!map.capped);
        // At the size the live run had, no label covers a node or another
        // label, and most labels are drawn.
        let placed = crate::system_graph::context_map::geometry(&map, 1070., 520., 1., (0., 0.));
        let mut drawn = 0;
        for (index, node) in placed.iter().enumerate() {
            let Some(label) = node.label else { continue };
            drawn += 1;
            for (other, dot) in placed.iter().enumerate() {
                assert!(other == index || !dot.dot().intersects(&label), "{} covers {}", node.text, dot.text);
            }
            for (other, them) in placed.iter().enumerate() {
                if let (true, Some(theirs)) = (other != index, them.label) {
                    assert!(!theirs.intersects(&label), "{} and {}", node.text, them.text);
                }
            }
        }
        assert!(drawn * 10 >= placed.len() * 8, "{drawn} of {} labels drawn", placed.len());
        Ok(())
    }

    #[test]
    fn proposed_links_have_review_controls_and_declared_links_can_be_removed() -> Result<()> {
        let mut reply = annotated()?;
        reply["links"] = json!([
            {"id": "link-1", "role": "implements", "origin": "declaration", "review": "accepted", "state": "missing",
             "subject": {"instance": "root/controller"}, "target": {"path": "firmware/alarm.c", "symbol": "alarm_update"},
             "why": "Engineer declaration"},
            {"id": "link-2", "role": "schematic", "origin": "declaration", "review": "accepted", "state": "current",
             "subject": {"instance": "root/controller"}, "target": {"path": "hardware/controller.pdf", "line": 4},
             "why": "Engineer declaration"}
        ]);
        reply["sections"]["links"] = json!({"total": 2, "shown": 2});
        reply["coverage_detail"]["firmware"] = json!([]);
        reply["description"] = json!("Not fitted on the bench.");
        let facts = Facts {
            proposed: vec![Proposed {
                id: "link-3".into(),
                path: "firmware/panel.c".into(),
                symbol: None,
                role: "drives".into(),
                basis: "panel.c:12 writes the RS485 frame".into(),
            }],
            declared: HashSet::from(["link-1".to_owned(), "link-2".to_owned()]),
            links_warning: None,
            ..tankguard_facts(&reply)?
        };
        let shown = rows(&reply, &facts);
        let lines = texts(&shown);
        assert_eq!(lines.get(0..2), Some(&["# Description".to_owned(), "Not fitted on the bench.".to_owned()][..]));
        assert!(lines.contains(&"firmware/alarm.c alarm_update (missing) | Engineer declaration [Remove]".to_owned()));
        assert!(lines.contains(&"firmware/panel.c · drives (Proposed) [Accept] [Dismiss]".to_owned()));
        let documents = lines.iter().position(|line| line == "# Documents").unwrap_or(usize::MAX);
        let schematic = lines.iter().position(|line| line.starts_with("hardware/controller.pdf")).unwrap_or(0);
        assert!(schematic > documents, "a schematic link is a document: {lines:#?}");
        let missing = shown.iter().find(|row| row.name.starts_with("firmware/alarm.c"));
        assert_eq!(missing.and_then(|row| row.open.clone()), None, "a missing file does not open");
        let proposal = shown.iter().find(|row| row.name.as_ref() == "firmware/panel.c · drives");
        assert_eq!(proposal.and_then(|row| row.control.clone()), Some(Control::Review("link-3".into())));
        let pdf = shown.iter().find(|row| row.name.starts_with("hardware/controller.pdf"));
        assert_eq!(pdf.and_then(|row| row.open.as_ref()).and_then(|target| target.line), Some(4));
        Ok(())
    }

    #[test]
    fn hand_edits_on_a_module_have_review_remove_and_restore_controls() {
        use super::declared::{EntryRef, Listed, Section};
        let reply = json!({"instance": "root/controller", "coverage_detail": {"invalid_links": [
            {"id": "r-bad", "kind": "declared_relation", "error": "unknown endpoint root/controller/mcu NOPE"}]}});
        let listed = |section: Section, id: &str, text: &str, label: Option<&str>, review: &str, basis: Option<&str>| Listed {
            at: EntryRef { section, index: 0, content: json!({"id": id}) },
            text: text.into(),
            label: label.map(str::to_owned),
            review: review.into(),
            basis: basis.map(str::to_owned),
        };
        let ends = json!([{"instance": "root/controller", "contact": "b"}, {"instance": "root/panel", "contact": "b"}]);
        let facts = Facts {
            edits: vec![
                listed(Section::Modules, "m-1", "module Second buzzer in root/controller", Some("Second buzzer"), "accepted", None),
                listed(Section::Contacts, "c-2", "point PA5 spare on root/controller/mcu", Some("PA5 spare"), "unreviewed", Some("demo.md line 40")),
                listed(Section::Relations, "r-bad", "wire root/controller/mcu NOPE to root/probe output", None, "accepted", None),
                listed(Section::Disputes, "d-1", "dispute of panel_b in root", None, "accepted", None),
                listed(Section::Disputes, "d-2", "dispute of panel_a in root", None, "unreviewed", Some("notes")),
            ],
            disputed: vec![
                json!({"dispute": "d-1", "relation": "panel_b", "reason": "Not fitted on this build",
                    "review": "accepted", "conflict": null, "endpoints": ends}),
                json!({"dispute": "d-2", "relation": "panel_a", "reason": "Cut on rev B",
                    "review": "unreviewed", "conflict": null, "endpoints": ends}),
            ],
            ..Facts::default()
        };
        let shown = texts(&rows(&reply, &facts));
        for expected in [
            "# Hand edits",
            "module Second buzzer in root/controller (Declared) [Rename] [Remove]",
            "point PA5 spare on root/controller/mcu | agent read: demo.md line 40 (Proposed) [Accept] [Dismiss]",
            "! wire root/controller/mcu NOPE to root/probe output | not applied: unknown endpoint root/controller/mcu NOPE [Remove]",
            "# Disputed",
            "wire panel_b (root/controller b to root/panel b) | Not fitted on this build (Declared) [Restore]",
            "wire panel_a (root/controller b to root/panel b) | Cut on rev B (Proposed) [Accept] [Dismiss]",
        ] {
            assert!(shown.iter().any(|line| line == expected), "{expected}
{shown:#?}");
        }
        let plain = texts(&rows(&json!({"instance": "root/controller"}), &Facts::default()));
        assert!(!plain.iter().any(|line| line == "# Hand edits"), "nothing to say without hand edits");
    }

    #[test]
    fn a_proposal_chosen_for_review_finds_its_row_once_the_context_arrived() {
        let mut proposed = Row::new(Style::Item, "firmware/main.c", "proposed by agent");
        proposed.control = Some(Control::Review("link-3".into()));
        let mut removable = Row::new(Style::Item, "notes.md", "");
        removable.control = Some(Control::Remove("link-3".into()));
        let rows = vec![Row::head("Code"), removable, proposed];
        assert_eq!(super::review_position(&rows, "link-3"), Some(2), "only a row with Accept and Dismiss");
        assert_eq!(super::review_position(&rows, "link-9"), None);
        assert!(super::settled(&rows));
        assert!(!super::settled(&[Row::new(Style::Pending, "Reading", "")]));
        use super::{ReviewStep, review_step, same_design};
        let board = (PathBuf::from("board.system.json"), "d1".to_owned());
        let edited = (PathBuf::from("board.system.json"), "d2".to_owned());
        assert!(same_design(Some(&board), Some(&board)));
        assert!(!same_design(Some(&board), Some(&edited)), "the design changed while the picker was up");
        assert!(!same_design(None, None), "nothing was open when it began");
        let before_the_import = vec![Row::head("Code")];
        assert_eq!(review_step(&before_the_import, false, "link-3"), ReviewStep::Wait, "stale rows keep the jump");
        assert_eq!(review_step(&rows, false, "link-3"), ReviewStep::Wait);
        assert_eq!(review_step(&rows, true, "link-3"), ReviewStep::Scroll(2));
        assert_eq!(review_step(&before_the_import, true, "link-3"), ReviewStep::Done);
    }

    #[test]
    fn a_module_with_nothing_linked_says_so() -> Result<()> {
        let reply = json!({"instance": "root/panel", "links": [], "coverage_detail": {"firmware": [], "root": "given"},
                           "withheld": {"unreviewed_links": 0}, "sections": {"links": {"total": 0, "shown": 0}}});
        let shown = rows(&reply, &Facts { bytes: 2048, links_warning: Some("The links file is locked".into()), ..Facts::default() });
        assert_eq!(texts(&shown), ["No files linked to this module", "! The links file is locked"]);
        assert!(shown.iter().any(|row| row.style == Style::Error));
        let quiet = rows(&reply, &Facts { bytes: 2048, ..Facts::default() });
        assert_eq!(texts(&quiet), ["No files linked to this module"], "nothing else for a module with nothing linked");
        Ok(())
    }

    #[test]
    fn links_left_out_are_counted_and_never_called_nothing_linked() {
        let reply = json!({
            "links": [
                {"id": "build:app", "role": "firmware", "state": "current", "target": {"path": "firmware"},
                 "why": "Firmware project", "files": [{"path": "firmware/main.c", "state": "current"}], "files_total": 40},
                {"id": "link-1", "role": "implements", "state": "current", "target": {"path": "a.c"}, "why": "Engineer",
                 "also": ["a.h"], "also_total": 3,
                 "uses": [{"path": "b.c", "line": 2, "text": "a();"}], "uses_total": 9}
            ],
            "sections": {"links": {"total": 30, "shown": 2}}
        });
        let lines = texts(&rows(&reply, &Facts::default()));
        for expected in [
            "  39 more files",
            "  a.h | also",
            "  2 more other files",
            "  b.c:2 | a();",
            "  8 more use sites",
            "28 more links not shown",
        ] {
            assert!(lines.contains(&expected.to_owned()), "{expected}: {lines:#?}");
        }
        let empty = json!({"links": [], "sections": {"links": {"total": 3, "shown": 0}}});
        let lines = texts(&rows(&empty, &Facts::default()));
        assert!(!lines.iter().any(|line| line.contains("No files linked")), "{lines:#?}");
        assert!(lines.contains(&"3 more links not shown".to_owned()));
    }

    #[test]
    fn derived_links_of_one_component_are_one_row_with_every_pin() -> Result<()> {
        let reply = annotated()?;
        let lines = texts(&rows(&reply, &Facts::default()));
        let component: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("firmware/bkpt_components/bkpt_216a660a728fe2e2.c"))
            .collect();
        assert_eq!(component.len(), 1);
        assert!(component[0].ends_with("binds pad_a to PC13, pad_out to PD11"));
        assert_eq!(lines.iter().filter(|line| line.starts_with("  firmware/main.c:85")).count(), 1, "use sites once");
        let mut changed = reply.clone();
        changed["links"][2]["state"] = json!("changed");
        let lines = texts(&rows(&changed, &Facts::default()));
        assert!(lines.iter().any(|line| line.starts_with("firmware/bkpt_components/bkpt_216a660a728fe2e2.c (changed) |")));
        Ok(())
    }

    #[test]
    fn coverage_rows_say_what_the_reply_does_not_cover() {
        let reply = json!({
            "links": [{"id": "link-1", "role": "implements", "state": "current", "target": {"path": "a.c"}, "why": "Engineer"}],
            "sections": {"links": {"total": 1, "shown": 1}},
            "withheld": {"unreviewed_links": 2, "disputed_links": 1, "firmware": {"unreviewed": 1, "disputed": 0}},
            "coverage_detail": {
                "links_file": "partial", "root": "absent",
                "invalid_links": [{"id": "old-1", "kind": "link", "error": "unknown occurrence root/gone"}],
                "invalid_links_total": 3,
                "firmware": [{"id": "app", "record": "firmware/bkpt-project.json", "state": "not_read",
                              "reason": "root_not_given", "refused_paths": ["../x.c"], "refused_paths_total": 1,
                              "unscanned_files": ["big.c"], "unscanned_files_total": 4}]
            }
        });
        let facts = Facts { declared: HashSet::from(["old-1".to_owned()]), ..Facts::default() };
        let lines = texts(&rows(&reply, &facts));
        for expected in [
            "! 3 entries in the links file not read",
            "  old-1 | link: unknown occurrence root/gone [Remove]",
            "  2 more entries",
            "Project files not inspected: no project folder",
            "Paths the build record names outside the project | ../x.c",
            "Files not scanned for use sites | big.c and 3 more",
            "Build record not read | firmware/bkpt-project.json: root not given",
            "Links withheld from the agent | 2 unreviewed, 1 disputed",
            "Firmware bindings withheld | 1 binding not accepted",
        ] {
            assert!(lines.contains(&expected.to_owned()), "{expected}: {lines:#?}");
        }
        let invalid = json!({"links": [], "coverage_detail": {"links_file": "invalid", "links_error": "board.system.links.json: expected value"}});
        let lines = texts(&rows(&invalid, &Facts::default()));
        assert!(lines.contains(&"! Links file not read | board.system.links.json: expected value".to_owned()));
    }

    #[test]
    fn a_test_point_the_design_no_longer_has_is_marked_unresolved() {
        let reply = json!({"links": [], "test_points": [
            {"id": "tp-1", "label": "Old pin", "resolved": false, "place": {"occurrence": "root/mcu", "contact": "PA0"}, "assignments": []},
            {"id": "tp-2", "label": "Loose wire", "resolved": false, "place": null, "assignments": []}
        ]});
        let lines = texts(&rows(&reply, &Facts::default()));
        assert!(lines.contains(&"Old pin | root/mcu PA0 (unresolved)".to_owned()), "{lines:#?}");
        assert!(lines.contains(&"Loose wire | label only".to_owned()), "{lines:#?}");
    }

    #[test]
    fn a_long_description_wraps_over_rows() {
        let reply = json!({"description": "TankGuard is an illustrative leak and overfill alarm. The accepted product design is distinct from the NUCLEO bench.",
                           "links": []});
        let lines = texts(&rows(&reply, &Facts::default()));
        let end = lines.iter().position(|line| line == "No files linked to this module").unwrap_or(0);
        let rows_shown = lines.get(1..end).unwrap_or_default();
        let description: Vec<&str> = rows_shown.iter().flat_map(|row| row.split('\n')).collect();
        assert!(description.len() > 1);
        assert!(rows_shown.len() < description.len(), "two lines of the paragraph to a row");
        assert!(description.iter().all(|line| line.chars().count() <= super::DESCRIPTION_COLUMNS));
        assert_eq!(description.join(" "), reply["description"].as_str().unwrap_or_default());
        assert_eq!(wrapped("a  b", 10), ["a b"]);
        assert_eq!(wrapped("averyveryverylongword x", 4), ["averyveryverylongword", "x"]);
    }

    #[test]
    fn the_layer_reply_counts_links_per_module() -> Result<()> {
        let counts = child_link_counts(&annotated()?);
        assert_eq!(counts.get("root/controller/mcu"), Some(&3));
        assert_eq!(counts.get("root/controller/driver"), Some(&0));
        assert_eq!(counts.len(), 6);
        Ok(())
    }

    #[test]
    fn a_reply_is_kept_only_for_the_same_design_view_and_module() {
        let key = Key {
            design_path: PathBuf::from("/p/board.system.json"),
            design: "d1".into(),
            view: 1,
            instance: "root/controller".into(),
        };
        assert_eq!(key, key.clone());
        for changed in [
            Key { design_path: PathBuf::from("/p/other.system.json"), ..key.clone() },
            Key { design: "d2".into(), ..key.clone() },
            Key { view: 2, ..key.clone() },
            Key { instance: "root/panel".into(), ..key.clone() },
        ] {
            assert_ne!(changed, key);
        }
    }

    #[test]
    fn a_file_change_matches_however_its_path_is_spelled() {
        let a = watch_key(Path::new(r"\\?\D:\Projects\demo\system-graph\board.system.links.json"));
        let b = watch_key(Path::new("D:/Projects/demo/system-graph/board.system.links.json"));
        if cfg!(windows) {
            assert_eq!(a, b);
            assert_eq!(watch_key(Path::new(r"d:\Projects\Demo\x.c")), watch_key(Path::new(r"D:\projects\demo\x.c")));
        }
        assert_eq!(watch_key(Path::new("/work/x.c")), "/work/x.c".to_owned());
    }

    #[test]
    fn only_unreviewed_links_on_the_module_or_inside_it_are_proposed() -> Result<()> {
        let mut file = links_file::LinksFile::default();
        for (occurrence, path) in [
            ("root/controller/mcu", "firmware/main.c"),
            ("root/controller", "docs/controller.md"),
            ("root/controller2", "elsewhere.c"),
            ("root/panel", "panel.c"),
        ] {
            let request = links_file::LinkRequest {
                occurrence: occurrence.into(),
                contact: None,
                path: path.into(),
                symbol: None,
                role: "implements".into(),
                sha256: None,
            };
            file = links_file::apply(&file, links_file::LinkOp::Propose { request, basis: format!("read {path}") })
                .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
                .file;
        }
        let accepted = file
            .known_links()
            .find(|link| link.target.path == "docs/controller.md")
            .map(|link| link.id.clone())
            .unwrap_or_default();
        file = links_file::apply(&file, links_file::LinkOp::Accept { id: accepted })
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
            .file;
        let proposed = proposed_links(&file, "root/controller");
        assert_eq!(proposed.len(), 1);
        assert_eq!(proposed[0].path, "firmware/main.c");
        assert_eq!(proposed[0].basis, "read firmware/main.c");
        assert_eq!(entry_ids(&file).len(), 4);
        Ok(())
    }

    #[test]
    fn the_evidence_a_definition_cites_names_its_documents() {
        let design = json!({
            "definitions": [
                {"id": "controller", "revision": "1", "contacts": [{"id": "a", "evidence": "sheet"}],
                 "relations": [{"id": "r", "evidence": "design"}, {"id": "s", "evidence": "design"}]},
                {"id": "controller", "revision": "2", "evidence": "other"}
            ],
            "evidence": {
                "design": {"source": "demo.md", "locator": "lines 22 to 73"},
                "sheet": {"source": "docs/sheet.pdf"},
                "other": {"source": "other.md"}
            }
        });
        assert_eq!(
            evidence_sources(&design, &json!({"id": "controller", "revision": "1"})),
            [("docs/sheet.pdf".to_owned(), String::new()), ("demo.md".to_owned(), "lines 22 to 73".to_owned())]
        );
        assert_eq!(evidence_sources(&design, &json!({"id": "controller", "revision": "2"})), [("other.md".to_owned(), String::new())]);
        assert!(evidence_sources(&design, &json!({"id": "missing"})).is_empty());
    }

    #[test]
    fn opening_a_linked_file_never_leaves_the_project_folder() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(root.join("firmware"))?;
        std::fs::write(root.join("firmware/main.c"), b"int main;")?;
        std::fs::write(directory.path().join("outside.c"), b"x")?;
        assert_eq!(confined(&root, "firmware/main.c")?, root.join("firmware").join("main.c"));
        for refused in ["../outside.c", "firmware/../../outside.c", "/etc/passwd", "C:/Windows/win.ini", "a\\b.c", ""] {
            assert!(confined(&root, refused).is_err(), "{refused}");
            assert!(inside_on_disk(&root, refused).is_err(), "{refused}");
        }
        let opened = inside_on_disk(&root, "firmware/main.c")?;
        let canonical = crate::system_graph::plain_path(&std::fs::canonicalize(root.join("firmware/main.c"))?);
        assert_eq!(opened, canonical, "the checked, resolved path is the one opened");
        assert!(!opened.to_string_lossy().starts_with(r"\\?\"));
        assert!(inside_on_disk(&root, "firmware").is_err(), "a folder is not opened");
        assert!(inside_on_disk(&root, "firmware/missing.c").is_err());
        assert!(inside_on_disk(Path::new("/no/such/project"), "main.c").is_err());
        Ok(())
    }

    fn anchor(conversation: &str, instance: Option<&str>, digest: &str) -> ReadAnchor {
        ReadAnchor {
            conversation: conversation.into(),
            instance: instance.map(str::to_owned),
            design: (PathBuf::from("/work/tank.system.json"), digest.into()),
        }
    }

    #[test]
    fn a_read_anchor_answers_only_its_conversation_while_its_design_is_open() {
        let open = (PathBuf::from("/work/tank.system.json"), "digest-1".to_owned());
        let mut anchors = VecDeque::new();
        remember(&mut anchors, anchor("one", Some("root/controller"), "digest-1"));
        assert_eq!(read_anchor(&anchors, "one", Some(&open)), Some("root/controller"));
        assert_eq!(
            read_anchor(&anchors, "one", Some(&open.clone())),
            Some("root/controller"),
            "a redraw of the same design after a hand edit keeps it"
        );
        assert_eq!(read_anchor(&anchors, "two", Some(&open)), None, "unrelated conversation");
        assert_eq!(read_anchor(&anchors, "one", None), None, "no design open");
        let edited = (open.0.clone(), "digest-2".to_owned());
        assert_eq!(read_anchor(&anchors, "one", Some(&edited)), None, "stale after the design file changed");

        remember(&mut anchors, anchor("one", Some("root/sounder"), "digest-1"));
        assert_eq!(read_anchor(&anchors, "one", Some(&open)), Some("root/sounder"), "the newest anchor wins");
        assert_eq!(anchors.len(), 1, "one per conversation");
        remember(&mut anchors, anchor("one", None, "digest-1"));
        assert_eq!(read_anchor(&anchors, "one", Some(&open)), None, "a message without context clears it");
    }

    #[test]
    fn read_anchors_are_bounded() {
        let open = (PathBuf::from("/work/tank.system.json"), "digest-1".to_owned());
        let mut anchors = VecDeque::new();
        remember(&mut anchors, anchor("kept", Some("root"), "digest-1"));
        for index in 0..40 {
            remember(&mut anchors, anchor(&format!("c{index}"), Some("root"), "digest-1"));
        }
        assert_eq!(anchors.len(), super::MAX_READ_ANCHORS);
        assert_eq!(read_anchor(&anchors, "kept", Some(&open)), None, "the oldest went first");
        assert_eq!(read_anchor(&anchors, "c39", Some(&open)), Some("root"));
    }

}
