// SPDX-License-Identifier: GPL-3.0-or-later
use super::declared::{self, End, EntryRef, Module, Point, Relation, Section};
use super::links_file::{LinksFile, SCHEMA, SCHEMA_V2};
use serde_json::Value;
use std::collections::HashSet;

const SECTIONS: [Section; 4] = [Section::Modules, Section::Contacts, Section::Relations, Section::Disputes];

/// A value and where it was in its list or map.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub index: usize,
    pub value: Value,
}

/// One hand edit as a transaction changed it: absent before for an
/// addition, absent after for a removal.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryChange {
    pub section: Section,
    pub id: String,
    pub before: Option<Placed>,
    pub after: Option<Placed>,
}

/// One evidence record as a transaction changed it.
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceChange {
    pub id: String,
    pub before: Option<Placed>,
    pub after: Option<Placed>,
}

/// One write of the declared section, with every entry and evidence record
/// it changed before and after, so it can be undone entry by entry without
/// putting an older copy of the whole file back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transaction {
    pub entries: Vec<EntryChange>,
    pub evidence: Vec<EvidenceChange>,
    /// The file's schema before and after, when the write changed it.
    pub schema: Option<(String, String)>,
    /// The design the file names, before and after, when the write set it.
    pub design: Option<(Option<String>, Option<String>)>,
}

fn entry_id(value: &Value) -> Option<&str> {
    value.get("id").and_then(Value::as_str)
}

/// Each entry of a list by its id, refusing a changed entry whose id
/// another entry shares or that has none.
fn by_id(list: &[Value]) -> Vec<(Option<&str>, usize, &Value)> {
    list.iter().enumerate().map(|(index, value)| (entry_id(value), index, value)).collect()
}

impl Transaction {
    /// The transaction that turns `before` into `after`. Refused when the
    /// write changed anything a transaction cannot undo by entry: links,
    /// firmware, functions or unknown content, or an entry it cannot name.
    pub fn between(before: &LinksFile, after: &LinksFile) -> Result<Self, String> {
        let outside = |file: &LinksFile| {
            serde_json::to_value((&file.links, &file.firmware, &file.functions, &file.rest, &file.declared.rest)).ok()
        };
        if outside(before) != outside(after) {
            return Err("This write changes more than the hand edits, so it cannot be one undoable transaction.".to_owned());
        }
        let mut transaction = Self::default();
        for section in SECTIONS {
            let old = by_id(before.declared.list(section));
            let new = by_id(after.declared.list(section));
            let mut ids: Vec<&str> = Vec::new();
            for (id, _, _) in old.iter().chain(new.iter()) {
                match id {
                    Some(id) if !ids.contains(id) => ids.push(id),
                    Some(_) => {}
                    None => {}
                }
            }
            let unnamed = |entries: &[(Option<&str>, usize, &Value)]| -> Vec<Value> {
                entries.iter().filter(|(id, _, _)| id.is_none()).map(|(_, _, value)| (*value).clone()).collect()
            };
            if unnamed(&old) != unnamed(&new) {
                return Err("A hand edit without an id changed, so the write cannot be undone entry by entry.".to_owned());
            }
            for id in ids {
                let find = |entries: &[(Option<&str>, usize, &Value)]| -> Result<Option<Placed>, String> {
                    let mut found = entries.iter().filter(|(other, _, _)| *other == Some(id));
                    match (found.next(), found.next()) {
                        (None, _) => Ok(None),
                        (Some((_, index, value)), None) => Ok(Some(Placed { index: *index, value: (*value).clone() })),
                        (Some(_), Some(_)) => Err(format!("Two hand edits have the id {id}, so the write cannot be undone entry by entry.")),
                    }
                };
                let (old_entry, new_entry) = (find(&old), find(&new));
                let changed = match (&old_entry, &new_entry) {
                    (Ok(first), Ok(second)) => first.as_ref().map(|placed| &placed.value) != second.as_ref().map(|placed| &placed.value),
                    _ => true,
                };
                if changed {
                    transaction.entries.push(EntryChange { section, id: id.to_owned(), before: old_entry?, after: new_entry? });
                }
            }
        }
        let place = |file: &LinksFile, id: &str| {
            file.evidence
                .iter()
                .enumerate()
                .find(|(_, (key, _))| key.as_str() == id)
                .map(|(index, (_, value))| Placed { index, value: value.clone() })
        };
        let mut records: Vec<&String> = before.evidence.keys().collect();
        records.extend(after.evidence.keys().filter(|id| !before.evidence.contains_key(*id)));
        for id in records {
            if before.evidence.get(id) != after.evidence.get(id) {
                transaction.evidence.push(EvidenceChange { id: id.clone(), before: place(before, id), after: place(after, id) });
            }
        }
        if before.schema != after.schema {
            transaction.schema = Some((before.schema.clone(), after.schema.clone()));
        }
        if before.design != after.design {
            transaction.design = Some((before.design.clone(), after.design.clone()));
        }
        Ok(transaction)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.evidence.is_empty() && self.schema.is_none() && self.design.is_none()
    }
}

/// What a hand edit removed by an undo leaves behind for a later entry to
/// depend on: a module's occurrence, or one point.
enum Removed {
    Occurrence(String),
    Point(End),
}

impl Removed {
    fn of(change: &EntryChange) -> Option<Self> {
        let value = &change.after.as_ref()?.value;
        match change.section {
            Section::Modules => declared::parsed::<Module>(value).map(|module| Self::Occurrence(declared::Declared::module_occurrence(&module))),
            Section::Contacts => declared::parsed::<Point>(value).map(|point| Self::Point(End { occurrence: point.occurrence, contact: point.contact })),
            Section::Relations | Section::Disputes => None,
        }
    }

    fn holds(&self, occurrence: &str, contact: Option<&str>) -> bool {
        match self {
            Self::Occurrence(removed) => declared::inside(occurrence, removed),
            Self::Point(point) => point.occurrence == occurrence && contact == Some(point.contact.as_str()),
        }
    }
}

/// Whether an entry the undo keeps needs something the undo removes.
fn depends(section: Section, value: &Value, removed: &[Removed]) -> bool {
    let on = |occurrence: &str, contact: Option<&str>| removed.iter().any(|gone| gone.holds(occurrence, contact));
    match section {
        Section::Modules => declared::parsed::<Module>(value).is_some_and(|module| on(&module.parent, None)),
        Section::Contacts => declared::parsed::<Point>(value).is_some_and(|point| on(&point.occurrence, None)),
        Section::Relations => declared::parsed::<Relation>(value)
            .is_some_and(|relation| on(&relation.from.occurrence, Some(&relation.from.contact)) || on(&relation.to.occurrence, Some(&relation.to.contact))),
        Section::Disputes => false,
    }
}

/// Undoes `transaction` on the links file as it is now. Each entry it
/// changed must still have the value it wrote; an addition is removed, a
/// removal restored where it was, and a modification set back to its exact
/// earlier value. Refused, naming what blocks it, when an entry changed
/// since or a later entry or link depends on something it would remove.
pub fn undo(current: &LinksFile, transaction: &Transaction, graph: &declared::Graph) -> Result<LinksFile, String> {
    if let Some(locked) = &current.locked {
        return Err(super::links_file::Refusal::Locked { file: locked.clone() }.to_string());
    }
    let mut next = current.clone();
    let mut touched: HashSet<(usize, String)> = HashSet::new();
    for change in &transaction.entries {
        let list = current.declared.list(change.section);
        let mut found = list.iter().filter(|value| entry_id(value) == Some(change.id.as_str()));
        let now = match (found.next(), found.next()) {
            (Some(_), Some(_)) => return Err(format!("Two hand edits now have the id {}, so this cannot be undone.", change.id)),
            (now, _) => now,
        };
        let text = || match &change.after.as_ref().or(change.before.as_ref()) {
            Some(placed) => declared::entry_text(current, &EntryRef { section: change.section, index: placed.index, content: placed.value.clone() }),
            None => change.id.clone(),
        };
        match (&change.after, now) {
            (Some(after), Some(now)) if after.value == *now => {}
            (None, None) => {}
            (Some(_), _) => return Err(format!("The {} changed since, so this cannot be undone.", text())),
            (None, Some(_)) => return Err(format!("The {} was added again since, so this cannot be undone.", text())),
        }
        touched.insert((change.section as usize, change.id.clone()));
    }
    for change in &transaction.evidence {
        let now = current.evidence.get(&change.id);
        if now != change.after.as_ref().map(|placed| &placed.value) {
            return Err(format!("The evidence {} changed since, so this cannot be undone.", change.id));
        }
    }
    let removed: Vec<Removed> = transaction
        .entries
        .iter()
        .filter(|change| change.before.is_none())
        .filter_map(Removed::of)
        .collect();
    if !removed.is_empty() {
        for at in current.declared.all() {
            if touched.contains(&(at.section as usize, at.id().to_owned())) {
                continue;
            }
            if depends(at.section, &at.content, &removed) {
                return Err(format!(
                    "The {} was added later and depends on what this would remove. Remove it first, then undo.",
                    declared::entry_text(current, &at)
                ));
            }
        }
        for link in current.known_links() {
            if let Some(occurrence) = &link.subject.occurrence
                && removed.iter().any(|gone| match gone {
                    Removed::Occurrence(_) => gone.holds(occurrence, None),
                    Removed::Point(_) => gone.holds(occurrence, link.subject.contact.as_deref()),
                })
            {
                return Err(format!(
                    "The link {} to {} was added later and names what this would remove. Remove it first, then undo.",
                    link.id, link.target.path
                ));
            }
        }
    }
    for section in SECTIONS {
        let list = next.declared.list_mut(section);
        let ours = |change: &&EntryChange| change.section == section;
        list.retain(|value| {
            !transaction
                .entries
                .iter()
                .filter(ours)
                .any(|change| change.before.is_none() && entry_id(value) == Some(change.id.as_str()))
        });
        for change in transaction.entries.iter().filter(ours) {
            if let (Some(before), Some(_)) = (&change.before, &change.after)
                && let Some(value) = list.iter_mut().find(|value| entry_id(value) == Some(change.id.as_str()))
            {
                *value = before.value.clone();
            }
        }
        let mut restored: Vec<&Placed> = transaction
            .entries
            .iter()
            .filter(ours)
            .filter(|change| change.after.is_none())
            .filter_map(|change| change.before.as_ref())
            .collect();
        restored.sort_by_key(|placed| placed.index);
        for placed in restored {
            let index = placed.index.min(list.len());
            list.insert(index, placed.value.clone());
        }
    }
    for change in &transaction.evidence {
        if change.after.is_some() {
            next.evidence.shift_remove(&change.id);
        }
    }
    let mut restored: Vec<(&String, &Placed)> = transaction
        .evidence
        .iter()
        .filter_map(|change| Some((&change.id, change.before.as_ref()?)))
        .collect();
    restored.sort_by_key(|(_, placed)| placed.index);
    for (id, placed) in restored {
        let index = placed.index.min(next.evidence.len());
        next.evidence.shift_insert(index, id.clone(), placed.value.clone());
    }
    if let Some((before, after)) = &transaction.schema
        && next.schema == *after
        && !(before == SCHEMA && after == SCHEMA_V2 && next.has_v2_fields())
    {
        next.schema = before.clone();
    }
    if let Some((before, after)) = &transaction.design
        && next.design == *after
    {
        next.design = before.clone();
    }
    restored_ends_exist(&next, transaction, graph, &removed)?;
    Ok(next)
}

/// Every entry an undo brings back must still have what it is attached to:
/// a module's parent, a point's occurrence, a relation's two points. Each
/// must be in the restored file's own hand edits, or in the graph and not
/// removed by this undo.
fn restored_ends_exist(next: &LinksFile, transaction: &Transaction, graph: &declared::Graph, removed: &[Removed]) -> Result<(), String> {
    let modules: Vec<Module> = next.declared.modules().collect();
    let points: Vec<Point> = next.declared.list(Section::Contacts).iter().filter_map(declared::parsed::<Point>).collect();
    let gone = |occurrence: &str, contact: Option<&str>| removed.iter().any(|removed| removed.holds(occurrence, contact));
    let occurrence_exists = |occurrence: &str| {
        modules.iter().any(|module| declared::Declared::module_occurrence(module) == occurrence)
            || (graph.has_occurrence(occurrence) && !gone(occurrence, None))
    };
    let point_exists = |end: &End| {
        modules
            .iter()
            .any(|module| declared::Declared::module_occurrence(module) == end.occurrence && module.contacts.iter().any(|point| point.id == end.contact))
            || points.iter().any(|point| point.occurrence == end.occurrence && point.contact == end.contact)
            || (graph.has_point(&end.occurrence, &end.contact) && !gone(&end.occurrence, Some(&end.contact)))
    };
    for change in transaction.entries.iter().filter(|change| change.before.is_some()) {
        let Some(placed) = &change.before else {
            continue;
        };
        let missing = match change.section {
            Section::Modules => declared::parsed::<Module>(&placed.value)
                .filter(|module| !occurrence_exists(&module.parent))
                .map(|module| module.parent),
            Section::Contacts => declared::parsed::<Point>(&placed.value)
                .filter(|point| !occurrence_exists(&point.occurrence))
                .map(|point| point.occurrence),
            Section::Relations => declared::parsed::<Relation>(&placed.value).and_then(|relation| {
                [relation.from, relation.to]
                    .into_iter()
                    .find(|end| !point_exists(end))
                    .map(|end| format!("{} {}", end.occurrence, end.contact))
            }),
            Section::Disputes => None,
        };
        if let Some(missing) = missing {
            let text = declared::entry_text(next, &EntryRef { section: change.section, index: placed.index, content: placed.value.clone() });
            return Err(format!("Undo would bring back the {text}, but {missing} is no longer in the graph, so this cannot be undone."));
        }
    }
    Ok(())
}

/// Writes a Keep or an undo into the links file beside `design`, inside the
/// project folder `root`, only while the file still has the digest
/// `expected` (`None`: there is none). Returns the digest written.
pub fn commit_beside(design: &std::path::Path, root: &std::path::Path, file: &LinksFile, expected: Option<&str>) -> anyhow::Result<String> {
    let path = super::links_file::links_path(design);
    super::sidecar::ensure_inside(root, design)?;
    super::sidecar::ensure_inside(root, &path)?;
    super::links_file::save_with(&path, file, expected, super::links_file::ENGINEER_CONFLICT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declared::{Author, EditOp, Graph, Kind, apply, tests::tankguard};
    use crate::links_file;
    use anyhow::Result;

    fn end(occurrence: &str, contact: &str) -> End {
        End { occurrence: occurrence.into(), contact: contact.into() }
    }

    fn applied(file: &LinksFile, op: EditOp, graph: &Graph) -> Result<LinksFile> {
        Ok(apply(file, op, &Author::Engineer, graph).map_err(anyhow::Error::msg)?.file)
    }

    #[test]
    fn an_undone_transaction_restores_the_exact_earlier_file() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let start = applied(
            &LinksFile::default(),
            EditOp::AddPoint { occurrence: "root/panel".into(), label: "Spare".into(), probe: false, planned: false, intent: None },
            &graph,
        )?;
        let before = links_file::to_bytes(&start)?;
        let module = applied(
            &start,
            EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()), planned: true, intent: Some("Sounds the alarm.".into()) },
            &graph,
        )?;
        graph.add_drawn("root/horn", Some("in"));
        let mut kept = applied(
            &module,
            EditOp::Connect { from: end("root/horn", "in"), to: end("root/panel", "a"), kind: Kind::Wire, planned: true, intent: None },
            &graph,
        )?;
        kept.design = Some("tankguard.system.json".into());
        assert_eq!(kept.schema, links_file::SCHEMA_V2);
        let transaction = Transaction::between(&start, &kept).map_err(anyhow::Error::msg)?;
        let undone = undo(&kept, &transaction, &graph).map_err(anyhow::Error::msg)?;
        assert_eq!(links_file::to_bytes(&undone)?, before, "the same bytes as before the write");
        Ok(())
    }

    #[test]
    fn undoing_a_removal_restores_every_entry_where_it_was() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let horn = apply(
            &LinksFile::default(),
            EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()), planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )
        .map_err(anyhow::Error::msg)?;
        graph.add_drawn("root/horn", Some("in"));
        let wired = applied(
            &horn.file,
            EditOp::Connect { from: end("root/horn", "in"), to: end("root/panel", "a"), kind: Kind::Wire, planned: false, intent: None },
            &graph,
        )?;
        let spare = applied(
            &wired,
            EditOp::AddPoint { occurrence: "root/panel".into(), label: "Spare".into(), probe: false, planned: false, intent: None },
            &graph,
        )?;
        let removed = applied(&spare, EditOp::Remove(declared::Which::Id(horn.id.clone())), &graph)?;
        let transaction = Transaction::between(&spare, &removed).map_err(anyhow::Error::msg)?;
        let undone = undo(&removed, &transaction, &graph).map_err(anyhow::Error::msg)?;
        assert_eq!(links_file::to_bytes(&undone)?, links_file::to_bytes(&spare)?);
        Ok(())
    }

    #[test]
    fn undo_is_refused_when_a_later_entry_depends_on_what_it_removes() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let start = LinksFile::default();
        let module = applied(
            &start,
            EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()), planned: true, intent: None },
            &graph,
        )?;
        let transaction = Transaction::between(&start, &module).map_err(anyhow::Error::msg)?;
        graph.add_drawn("root/horn", Some("in"));
        let later = applied(
            &module,
            EditOp::Connect { from: end("root/horn", "in"), to: end("root/panel", "a"), kind: Kind::Wire, planned: false, intent: None },
            &graph,
        )?;
        let refusal = undo(&later, &transaction, &graph).err().unwrap_or_default();
        assert!(refusal.contains("wire root/horn in to root/panel a") && refusal.contains("depends"), "{refusal}");
        Ok(())
    }

    #[test]
    fn undo_is_refused_when_what_a_restored_entry_is_attached_to_is_gone() -> Result<()> {
        let mut graph = Graph::of(&tankguard()?);
        let horn = apply(
            &LinksFile::default(),
            EditOp::AddModule { parent: "root".into(), label: "Horn".into(), point: Some("in".into()), planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )
        .map_err(anyhow::Error::msg)?;
        graph.add_drawn("root/horn", Some("in"));
        let wire = apply(
            &horn.file,
            EditOp::Connect { from: end("root/horn", "in"), to: end("root/panel", "a"), kind: Kind::Wire, planned: false, intent: None },
            &Author::Engineer,
            &graph,
        )
        .map_err(anyhow::Error::msg)?;
        let unwired = applied(&wire.file, EditOp::Remove(declared::Which::Id(wire.id.clone())), &graph)?;
        let transaction = Transaction::between(&wire.file, &unwired).map_err(anyhow::Error::msg)?;
        let without_horn = applied(&unwired, EditOp::Remove(declared::Which::Id(horn.id.clone())), &graph)?;
        let graph = Graph::of(&tankguard()?);
        let refusal = undo(&without_horn, &transaction, &graph).err().unwrap_or_default();
        assert!(refusal.contains("root/horn in is no longer in the graph"), "{refusal}");
        assert!(undo(&unwired, &transaction, &{
            let mut drawn = Graph::of(&tankguard()?);
            drawn.add_drawn("root/horn", Some("in"));
            drawn
        })
        .is_ok(), "with the horn still there the wire comes back");
        Ok(())
    }

    #[test]
    fn undo_is_refused_when_the_entry_changed_since() -> Result<()> {
        let graph = Graph::of(&tankguard()?);
        let start = LinksFile::default();
        let added = apply(
            &start,
            EditOp::AddPoint { occurrence: "root/panel".into(), label: "Spare".into(), probe: false, planned: true, intent: None },
            &Author::Engineer,
            &graph,
        )
        .map_err(anyhow::Error::msg)?;
        let transaction = Transaction::between(&start, &added.file).map_err(anyhow::Error::msg)?;
        let renamed = applied(&added.file, EditOp::Relabel(declared::Which::Id(added.id.clone()), "Reserve".into()), &graph)?;
        let refusal = undo(&renamed, &transaction, &graph).err().unwrap_or_default();
        assert!(refusal.contains("point Spare on root/panel changed since"), "{refusal}");
        Ok(())
    }
}
