// SPDX-License-Identifier: GPL-3.0-or-later

use gpui::{App, EntityId, Global, Window};
use std::{collections::BTreeMap, path::Path, rc::Rc, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Compiled,
    Excluded,
    Listed,
    Partial,
    Unknown,
}

#[derive(Clone)]
pub struct Entry {
    pub status: Status,
    pub description: String,
    pub relative: String,
    pub subtree: bool,
}

pub type Edit = Rc<dyn Fn(String, bool, &mut Window, &mut App)>;
pub type IncludeEdit = Rc<dyn Fn(std::path::PathBuf, &mut Window, &mut App)>;

#[derive(Default)]
struct Includes(BTreeMap<EntityId, (EntityId, Vec<(String, IncludeEdit)>)>);
impl Global for Includes {}

pub fn publish_includes(project: EntityId, owner: EntityId, actions: Vec<(String, IncludeEdit)>, cx: &mut App) {
    if cx.try_global::<Includes>().is_none() { cx.set_global(Includes::default()); }
    cx.global_mut::<Includes>().0.insert(project, (owner, actions));
}

pub fn include_actions(project: EntityId, cx: &App) -> Vec<(String, IncludeEdit)> {
    cx.try_global::<Includes>().and_then(|cache| cache.0.get(&project)).map(|(_, actions)| actions.clone()).unwrap_or_default()
}

pub struct View {
    pub owner: EntityId,
    pub label: String,
    pub entries: Arc<BTreeMap<String, Entry>>,
    pub edit: Option<Edit>,
    pub targets: Vec<(String, Edit)>,
}

#[derive(Default)]
pub struct Cache(BTreeMap<EntityId, View>);
impl Global for Cache {}

pub fn key(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    let path = path
        .strip_prefix("//?/UNC/")
        .map(|tail| format!("//{tail}"))
        .unwrap_or_else(|| path.strip_prefix("//?/").unwrap_or(&path).to_owned())
        .to_lowercase();
    let prefix = if path.starts_with("//") {
        "//"
    } else if path.starts_with('/') {
        "/"
    } else {
        ""
    };
    format!(
        "{prefix}{}",
        path.split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect::<Vec<_>>()
            .join("/")
    )
}

pub fn publish(project: EntityId, view: View, cx: &mut App) {
    if cx.try_global::<Cache>().is_none() {
        cx.set_global(Cache::default());
    }
    cx.global_mut::<Cache>().0.insert(project, view);
}

pub fn clear(project: EntityId, owner: EntityId, cx: &mut App) {
    if cx.try_global::<Cache>().is_some_and(|cache| {
        cache
            .0
            .get(&project)
            .is_some_and(|view| view.owner == owner)
    }) {
        cx.global_mut::<Cache>().0.remove(&project);
    }
}

pub fn clear_includes(project: EntityId, owner: EntityId, cx: &mut App) {
    if cx.try_global::<Includes>().is_some_and(|cache| cache.0.get(&project).is_some_and(|(id, _)| *id == owner)) {
        cx.global_mut::<Includes>().0.remove(&project);
    }
}

pub fn entry(project: EntityId, path: &Path, cx: &App) -> Option<Entry> {
    lookup(cx.try_global::<Cache>()?.0.get(&project)?, path)
}

pub fn action(project: EntityId, path: &Path, cx: &App) -> Option<(String, Entry, Option<Edit>)> {
    let view = cx.try_global::<Cache>()?.0.get(&project)?;
    let entry = lookup(view, path)?;
    let edit = selectable(path, &entry).then(|| view.edit.clone()).flatten();
    Some((view.label.clone(), entry, edit))
}

pub fn targets(project: EntityId, path: &Path, cx: &App) -> Vec<(String, String, Edit)> {
    let Some(view) = cx.try_global::<Cache>().and_then(|cache| cache.0.get(&project)) else { return Vec::new(); };
    let Some(entry) = lookup(view, path) else { return Vec::new(); };
    if !selectable(path, &entry) { return Vec::new(); }
    view.targets.iter().map(|(label, edit)| (label.clone(), entry.relative.clone(), edit.clone())).collect()
}

fn selectable(path: &Path, entry: &Entry) -> bool {
    entry.subtree || path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| ["c", "C", "cc", "cpp", "cxx", "s", "S", "asm"].contains(&extension))
}

fn lookup(view: &View, path: &Path) -> Option<Entry> {
    if let Some(entry) = view.entries.get(&key(path)) {
        return Some(entry.clone());
    }
    for parent in path.ancestors().skip(1) {
        if let Some(entry) = view
            .entries
            .get(&key(parent))
            .filter(|entry| entry.subtree && entry.status == Status::Excluded)
        {
            let mut entry = entry.clone();
            let suffix = path
                .strip_prefix(parent)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            entry.relative = if entry.relative == "." {
                suffix
            } else {
                format!("{}/{suffix}", entry.relative)
            };
            entry.subtree = false;
            return Some(entry);
        }
    }
    None
}
