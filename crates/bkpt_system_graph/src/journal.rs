// SPDX-License-Identifier: GPL-3.0-or-later
//! What a chat is told about the graph being edited: the edit-mode line, and
//! the engineer's edits since the chat was last told, from a small journal.
use super::declared::{EditOp, Section, Which};
use super::draft::{Committed, Kept};
use super::links_file::LinksFile;
use serde_json::Value;
use std::collections::VecDeque;

/// How the edit-mode line begins. The tool's description names it.
pub const EDIT_MODE_OPENING: &str = "System Graph edit mode: ";
/// How the engineer's edits line begins. The tool's description names it.
pub const EDITS_OPENING: &str = "Engineer's System Graph edits: ";
/// Events the journal holds; older ones are only counted.
pub const JOURNAL_LIMIT: usize = 32;
/// Events one line names; the earlier ones are counted.
pub const LINE_EVENTS: usize = 6;
/// Kept items one event names; the rest are counted.
const KEPT_NAMED: usize = 8;

/// One open suggestion batch as the edit-mode line names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBatch {
    pub id: String,
    pub revision: u32,
    pub conversation: String,
    pub items: usize,
    pub needs_refresh: bool,
}

/// What the edit-mode line says about the graph being edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditMode {
    /// The design file, relative to the project folder.
    pub document: String,
    /// The open layer: its occurrence and its name.
    pub layer: Option<(String, String)>,
    pub batches: Vec<OpenBatch>,
}

/// One plain line for a chat: words without control characters.
fn plain(text: &str) -> String {
    text.chars().map(|character| if character.is_control() { ' ' } else { character }).collect()
}

/// The edit-mode line for `conversation`: what is edited, the open layer,
/// and the open batches with which are this conversation's. `None` is
/// edit mode off.
pub fn edit_mode_line(mode: Option<&EditMode>, conversation: &str) -> String {
    let Some(mode) = mode else {
        return format!("{EDIT_MODE_OPENING}off.");
    };
    let mut line = format!("{EDIT_MODE_OPENING}on for {:?}", mode.document);
    if let Some((instance, name)) = &mode.layer {
        line.push_str(&format!(", open layer {name:?} (instance {instance:?})"));
    }
    if mode.batches.is_empty() {
        line.push_str("; no suggestion batch is open.");
        return plain(&line);
    }
    let batches: Vec<String> = mode
        .batches
        .iter()
        .map(|batch| {
            let owner = if batch.conversation == conversation { "yours" } else { "another chat's" };
            let items = if batch.items == 1 { "1 item".to_owned() } else { format!("{} items", batch.items) };
            let refresh = if batch.needs_refresh { ", needs refresh" } else { "" };
            format!("{:?} revision {} ({owner}, {items}{refresh})", batch.id, batch.revision)
        })
        .collect();
    line.push_str(&format!("; open suggestion batches: {}.", batches.join(", ")));
    plain(&line)
}

/// The edit-mode line a chat gets with its next message, given the line its
/// thread is known to hold (`None` when nothing is known, such as for a new
/// thread, an external agent or a message that waits behind another turn).
/// It goes only when it changed; "off" goes only to a chat told it was on.
pub fn edit_mode_to_send(mode: Option<&EditMode>, conversation: &str, held: Option<&str>) -> Option<String> {
    let line = edit_mode_line(mode, conversation);
    match (mode, held) {
        (None, Some(held)) if held != line => Some(line),
        (None, _) => None,
        (Some(_), Some(held)) if held == line => None,
        (Some(_), _) => Some(line),
    }
}

/// Something the engineer did on the graph, after its write succeeded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A hand edit, as a phrase.
    Edited(String),
    /// A Keep: each kept ref with what it became, and the revision of the
    /// rest left open.
    Kept { batch: String, revision: u32, kept: Vec<(String, String)>, left: Option<u32> },
    /// A Discard of a whole batch (`items` empty) or of some of its items.
    Discarded { batch: String, items: Vec<String>, left: Option<u32> },
    /// An Undo of a hand edit or a Keep, and the batch a Keep put back.
    Undone { what: String, restored: Option<(String, u32)> },
    /// Open batches planned against a links file that just changed.
    NeedsRefresh(Vec<String>),
}

fn listed(names: &[String], limit: usize) -> String {
    let mut shown: Vec<String> = names.iter().take(limit).cloned().collect();
    if names.len() > limit {
        shown.push(format!("{} more", names.len() - limit));
    }
    shown.join(", ")
}

impl Event {
    pub fn phrase(&self) -> String {
        plain(&match self {
            Self::Edited(phrase) => phrase.clone(),
            Self::Kept { batch, revision, kept, left } => {
                let named: Vec<String> = kept.iter().map(|(reference, place)| format!("{reference} as {place}")).collect();
                let rest = match left {
                    Some(revision) => format!("; the rest stays open at revision {revision}"),
                    None => String::new(),
                };
                format!("kept from batch {batch:?} revision {revision}: {}{rest}", listed(&named, KEPT_NAMED))
            }
            Self::Discarded { batch, items, .. } if items.is_empty() => format!("discarded batch {batch:?}"),
            Self::Discarded { batch, items, left } => {
                let rest = match left {
                    Some(revision) => format!("; the rest stays open at revision {revision}"),
                    None => "; nothing of it is left".to_owned(),
                };
                format!("discarded from batch {batch:?}: {}{rest}", listed(items, KEPT_NAMED))
            }
            Self::Undone { what, restored } => match restored {
                Some((batch, revision)) => format!("undid {what}; batch {batch:?} is open again at revision {revision}"),
                None => format!("undid {what}"),
            },
            Self::NeedsRefresh(batches) => {
                let names: Vec<String> = batches.iter().map(|batch| format!("{batch:?}")).collect();
                format!("batch {} now needs refresh", listed(&names, KEPT_NAMED))
            }
        })
    }
}

/// A recorded entry of the links file as a phrase, from its content.
fn entry_phrase(section: Section, content: &Value) -> String {
    let text = |key: &str| content.get(key).and_then(Value::as_str).unwrap_or_default();
    let end = |key: &str| {
        let end = content.get(key);
        let part = |name: &str| end.and_then(|end| end.get(name)).and_then(Value::as_str).unwrap_or_default();
        format!("{} {}", part("occurrence"), part("contact"))
    };
    match section {
        Section::Modules => format!("module {:?} at {}/{}", text("label"), text("parent"), text("slot")),
        Section::Contacts => format!("point {:?} at {} {}", text("label"), text("occurrence"), text("contact")),
        Section::Relations => {
            let what = if text("kind") == "functional_transfer" { "flow" } else { "wire" };
            format!("{what} from {} to {}", end("from"), end("to"))
        }
        Section::Disputes => {
            let relation = content.get("relation");
            let part = |name: &str| relation.and_then(|relation| relation.get(name)).and_then(Value::as_str).unwrap_or_default();
            format!("dispute of the recorded wire {} in {}", part("id"), part("owner"))
        }
    }
}

fn entry_of(file: &LinksFile, which: &Which) -> Option<(Section, Value)> {
    match which {
        Which::At(entry) => Some((entry.section, entry.content.clone())),
        Which::Id(id) => file.declared.by_id(id).ok().map(|entry| (entry.section, entry.content)),
    }
}

/// What a hand edit that changed the links file did, from the file before
/// and after it and the id of the entry it wrote. `None` when the entry it
/// names cannot be found, which a write that succeeded does not produce.
pub fn hand_edit(op: &EditOp, before: &LinksFile, after: &LinksFile, id: &str) -> Option<Event> {
    let written = || after.declared.by_id(id).ok().map(|entry| entry_phrase(entry.section, &entry.content));
    let phrase = match op {
        EditOp::AddModule { planned, intent, .. } | EditOp::AddPoint { planned, intent, .. } | EditOp::Connect { planned, intent, .. } => {
            let mut phrase = format!("added {}", written()?);
            if *planned {
                phrase.push_str(" as planned");
            }
            if intent.is_some() {
                phrase.push_str(" with an intent");
            }
            phrase
        }
        EditOp::SetIntent { element, intent: Some(_) } => format!("set the intent of {}", element.describe()),
        EditOp::SetIntent { element, intent: None } => format!("cleared the intent of {}", element.describe()),
        EditOp::Dispute { owner, relation, .. } => format!("disputed the recorded wire {relation} in {owner}"),
        EditOp::Accept(which) => format!("accepted the proposed {}", written().or_else(|| entry_of(after, which).map(|(section, content)| entry_phrase(section, &content)))?),
        EditOp::Dismiss(which) => format!("dismissed the proposed {}", entry_of(before, which).map(|(section, content)| entry_phrase(section, &content))?),
        EditOp::Remove(which) => format!("removed the {}", entry_of(before, which).map(|(section, content)| entry_phrase(section, &content))?),
        EditOp::Relabel(which, label) => format!(
            "renamed the {} to {label:?}",
            entry_of(before, which).map(|(section, content)| entry_phrase(section, &content))?
        ),
    };
    Some(Event::Edited(phrase))
}

/// Where a kept ref is now, as the agent names it in later calls.
pub fn committed_place(committed: &Committed) -> String {
    match (&committed.contact, &committed.relation) {
        (Some(contact), _) => format!("{} {contact}", committed.occurrence),
        (None, Some(relation)) => format!("relation {relation} in {}", committed.occurrence),
        (None, None) => committed.occurrence.clone(),
    }
}

/// A Keep of `batch` at `revision`: the kept refs in batch order, each with
/// its committed place, then the module points that came with them.
pub fn kept(batch: &str, revision: u32, kept: &Kept) -> Event {
    let mut named: Vec<(String, String)> = kept
        .kept
        .iter()
        .filter_map(|reference| kept.committed.get(reference).map(|committed| (reference.clone(), committed_place(committed))))
        .collect();
    for (reference, committed) in &kept.committed {
        if !kept.kept.contains(reference) {
            named.push((reference.clone(), committed_place(committed)));
        }
    }
    Event::Kept { batch: batch.to_owned(), revision, kept: named, left: kept.remaining.as_ref().map(|rest| rest.revision) }
}

/// The engineer's recent edits, each with a sequence number that only
/// grows. A chat remembers the number it was last told.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Journal {
    last: u64,
    events: VecDeque<(u64, Event)>,
}

impl Journal {
    pub fn record(&mut self, event: Event) -> u64 {
        self.last += 1;
        self.events.push_back((self.last, event));
        while self.events.len() > JOURNAL_LIMIT {
            self.events.pop_front();
        }
        self.last
    }

    /// The number of the newest event; 0 before the first.
    pub fn last(&self) -> u64 {
        self.last
    }

    /// Another design opened: its events are about the one before. The
    /// numbers go on, so no chat is told them as new.
    pub fn clear(&mut self) {
        self.events.clear();
    }

    /// The events after `told` that are still held, oldest first, and how
    /// many after it are no longer held.
    pub fn since(&self, told: u64) -> (Vec<&Event>, u64) {
        let held: Vec<&Event> = self.events.iter().filter(|(number, _)| *number > told).map(|(_, event)| event).collect();
        let missed = self.last.saturating_sub(told).saturating_sub(held.len() as u64);
        (held, missed)
    }

    /// The edits line for a chat last told at `told`. A chat never told has
    /// nothing to catch up on: the edit-mode line tells it where things stand.
    pub fn line(&self, told: Option<u64>) -> Option<String> {
        let (held, missed) = self.since(told?);
        if held.is_empty() && missed == 0 {
            return None;
        }
        let shown = held.len().min(LINE_EVENTS);
        let earlier = missed + (held.len() - shown) as u64;
        let mut phrases: Vec<String> = Vec::new();
        if earlier > 0 {
            phrases.push(format!("{earlier} earlier {} not listed", if earlier == 1 { "edit" } else { "edits" }));
        }
        phrases.extend(held[held.len() - shown..].iter().map(|event| event.phrase()));
        Some(format!("{EDITS_OPENING}{}.", phrases.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::{EDIT_MODE_OPENING, EDITS_OPENING, EditMode, Event, JOURNAL_LIMIT, Journal, LINE_EVENTS, OpenBatch, edit_mode_line, edit_mode_to_send, hand_edit};
    use crate::declared::{self, Author, EditOp, End, Graph, Kind, Which};
    use crate::links_file::LinksFile;
    use anyhow::Result;

    fn batch(id: &str, conversation: &str, needs_refresh: bool) -> OpenBatch {
        OpenBatch { id: id.into(), revision: 2, conversation: conversation.into(), items: 3, needs_refresh }
    }

    #[test]
    fn the_edit_mode_line_names_the_design_the_layer_and_whose_batches_are_open() {
        let mode = EditMode {
            document: "system-graph/pump.system.json".into(),
            layer: Some(("root".into(), "Pump".into())),
            batches: vec![batch("b-1", "thread-1", false), batch("b-2", "thread-2", true)],
        };
        assert_eq!(
            edit_mode_line(Some(&mode), "thread-1"),
            "System Graph edit mode: on for \"system-graph/pump.system.json\", open layer \"Pump\" (instance \"root\"); open suggestion batches: \"b-1\" revision 2 (yours, 3 items), \"b-2\" revision 2 (another chat's, 3 items, needs refresh)."
        );
        let empty = EditMode { batches: Vec::new(), layer: None, ..mode };
        assert_eq!(edit_mode_line(Some(&empty), "thread-1"), "System Graph edit mode: on for \"system-graph/pump.system.json\"; no suggestion batch is open.");
        assert_eq!(edit_mode_line(None, "thread-1"), "System Graph edit mode: off.");
        let named = EditMode { layer: Some(("root".into(), "Two\nlines".into())), ..empty };
        let line = edit_mode_line(Some(&named), "thread-1");
        assert!(line.starts_with(EDIT_MODE_OPENING) && !line.contains('\n'), "one line: {line}");
    }

    #[test]
    fn the_edit_mode_line_goes_only_when_it_changed_for_that_chat() {
        let mode = EditMode { document: "system-graph/pump.system.json".into(), layer: None, batches: Vec::new() };
        let line = edit_mode_line(Some(&mode), "thread-1");
        assert_eq!(edit_mode_to_send(Some(&mode), "thread-1", None).as_deref(), Some(line.as_str()), "nothing known: it goes");
        assert_eq!(edit_mode_to_send(Some(&mode), "thread-1", Some(&line)), None, "held already");
        let opened = EditMode { batches: vec![batch("b-1", "thread-1", false)], ..mode.clone() };
        assert!(edit_mode_to_send(Some(&opened), "thread-1", Some(&line)).is_some(), "a batch opened");
        assert_eq!(edit_mode_to_send(None, "thread-1", Some(&line)).as_deref(), Some("System Graph edit mode: off."), "told it is off");
        assert_eq!(edit_mode_to_send(None, "thread-1", None), None, "never told it was on");
        assert_eq!(edit_mode_to_send(None, "thread-1", Some("System Graph edit mode: off.")), None);
    }

    #[test]
    fn a_chat_is_told_what_happened_since_it_was_last_told_in_order_and_bounded() {
        let mut journal = Journal::default();
        assert_eq!(journal.line(Some(0)), None, "nothing happened");
        let first = journal.record(Event::Edited("added module \"Pump\" at root/pump as planned".into()));
        journal.record(Event::Discarded { batch: "b-3".into(), items: Vec::new(), left: None });
        assert_eq!(journal.line(None), None, "a chat never told catches up through the edit-mode line");
        assert_eq!(
            journal.line(Some(0)).as_deref(),
            Some("Engineer's System Graph edits: added module \"Pump\" at root/pump as planned; discarded batch \"b-3\".")
        );
        assert_eq!(
            journal.line(Some(first)).as_deref(),
            Some("Engineer's System Graph edits: discarded batch \"b-3\"."),
            "only what came after"
        );
        assert_eq!(journal.line(Some(journal.last())), None, "told everything");

        let told = journal.last();
        for number in 0..(JOURNAL_LIMIT + 5) {
            journal.record(Event::Edited(format!("edit {number}")));
        }
        let line = journal.line(Some(told)).unwrap_or_default();
        let count = JOURNAL_LIMIT + 5 - LINE_EVENTS;
        assert!(line.starts_with(&format!("{EDITS_OPENING}{count} earlier edits not listed; ")), "{line}");
        assert!(line.ends_with(&format!("edit {}.", JOURNAL_LIMIT + 4)), "newest last: {line}");
        assert_eq!(line.matches("; edit ").count(), LINE_EVENTS, "{line}");

        journal.clear();
        assert_eq!(journal.line(Some(journal.last())), None, "another design: nothing new");
        assert!(journal.line(Some(told)).is_some_and(|line| line.contains("earlier edits not listed")), "what was missed is counted, not lost silently");
    }

    #[test]
    fn keep_discard_undo_and_refresh_read_as_short_phrases() {
        let kept = Event::Kept {
            batch: "b-1".into(),
            revision: 2,
            kept: vec![("driver".into(), "root/motor-driver".into()), ("driver-in".into(), "root/motor-driver logic-in".into())],
            left: Some(3),
        };
        assert_eq!(kept.phrase(), "kept from batch \"b-1\" revision 2: driver as root/motor-driver, driver-in as root/motor-driver logic-in; the rest stays open at revision 3");
        assert_eq!(
            Event::Discarded { batch: "b-1".into(), items: vec!["sense".into()], left: None }.phrase(),
            "discarded from batch \"b-1\": sense; nothing of it is left"
        );
        assert_eq!(
            Event::Undone { what: "the Keep from batch \"b-1\" revision 2".into(), restored: Some(("b-1".into(), 2)) }.phrase(),
            "undid the Keep from batch \"b-1\" revision 2; batch \"b-1\" is open again at revision 2"
        );
        assert_eq!(Event::NeedsRefresh(vec!["b-2".into(), "b-4".into()]).phrase(), "batch \"b-2\", \"b-4\" now needs refresh");
    }

    #[test]
    fn a_hand_edit_is_told_by_what_it_wrote_with_its_occurrence_path() -> Result<()> {
        let graph = Graph::of(&declared::tests::tankguard()?);
        let before = LinksFile::default();
        let op = EditOp::AddModule { parent: "root".into(), label: "Pump".into(), point: None, planned: true, intent: Some("Moves water.".into()) };
        let module = declared::apply(&before, op.clone(), &Author::Engineer, &graph).map_err(anyhow::Error::msg)?;
        assert_eq!(
            hand_edit(&op, &before, &module.file, &module.id),
            Some(Event::Edited("added module \"Pump\" at root/pump as planned with an intent".into()))
        );
        let end = |occurrence: &str, contact: &str| End { occurrence: occurrence.into(), contact: contact.into() };
        let wire = EditOp::Connect { from: end("root/controller/mcu", "PC13"), to: end("root/panel", "a"), kind: Kind::Flow, planned: false, intent: None };
        let connected = declared::apply(&module.file, wire.clone(), &Author::Engineer, &graph).map_err(anyhow::Error::msg)?;
        assert_eq!(
            hand_edit(&wire, &module.file, &connected.file, &connected.id).map(|event| event.phrase()).as_deref(),
            Some("added flow from root/controller/mcu PC13 to root/panel a")
        );
        let remove = EditOp::Remove(Which::Id(module.id.clone()));
        let removed = declared::apply(&connected.file, remove.clone(), &Author::Engineer, &graph).map_err(anyhow::Error::msg)?;
        assert_eq!(
            hand_edit(&remove, &connected.file, &removed.file, &removed.id).map(|event| event.phrase()).as_deref(),
            Some("removed the module \"Pump\" at root/pump")
        );
        let intent = EditOp::SetIntent {
            element: declared::Element { occurrence: "root/pump".into(), contact: None, relation: None },
            intent: Some("Moves water.".into()),
        };
        assert_eq!(hand_edit(&intent, &before, &before, "").map(|event| event.phrase()).as_deref(), Some("set the intent of the module root/pump"));
        Ok(())
    }
}
