// SPDX-License-Identifier: GPL-3.0-or-later
mod collect;
mod mapping;
mod menu;
mod notes;
mod outlines;

use super::{SystemGraphView, context_panel::Row, context_panel::Style, inside, links_file};
use bkpt_system_graph::sidecar;
use anyhow::{Context as _, Result, ensure};
use collect::collect;
use git::repository::{GitRepository, WorktreeChangeBase, WorktreeLineChanges};
use gpui::{prelude::*, *};
use mapping::mapped_changes;
use notes::annotations;
use project::git_store::{GitStoreEvent, Repository, RepositoryEvent, RepositoryState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::File,
    io::{Read, Write as _},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use util::ResultExt as _;
use workspace::Workspace;

const MAP_LIMIT: usize = 1024 * 1024;
const MAX_MEMBERSHIPS: usize = 65_536;

#[derive(Default, Deserialize)]
struct ReviewMap {
    #[serde(skip)]
    layout: std::sync::OnceLock<ReviewLayout>,
    schema: String,
    #[serde(default)]
    next_offset: Option<usize>,
    #[serde(default)]
    snapshot: String,
    #[serde(default)]
    links_snapshot: Option<String>,
    modules: BTreeMap<String, Module>,
    edges: Vec<Edge>,
    #[serde(default, deserialize_with = "disputed_relations")]
    disputed_relations: BTreeMap<(String, String), String>,
    links: Vec<Link>,
    invalid: usize,
}

fn disputed_relations<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<(String, String), String>, D::Error> {
    let rows = Vec::<[String; 3]>::deserialize(input)?;
    Ok(rows
        .into_iter()
        .map(|[owner, relation, revision]| ((owner, relation), revision))
        .collect())
}

#[derive(Default)]
struct ReviewLayout {
    order: Vec<String>,
    tangles: BTreeMap<String, (usize, usize)>,
}

#[derive(Deserialize, PartialEq)]
struct Module {
    label: String,
    parent: Option<String>,
    definition: [String; 2],
    #[serde(default)]
    display: serde_json::Value,
    #[serde(default)]
    declared: bool,
    #[serde(default)]
    contacts: String,
    #[serde(default)]
    extra_contacts: String,
    #[serde(default)]
    presentation: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct End {
    instance: String,
    contact: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Edge {
    owner: String,
    relation: String,
    kind: String,
    ends: [End; 2],
    #[serde(default)]
    declared: bool,
    #[serde(default)]
    metadata: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Link {
    occurrence: Option<String>,
    definition: Option<[String; 2]>,
    contact: Option<String>,
    relation: Option<String>,
    path: String,
    role: String,
    symbol: Option<String>,
    line: Option<u64>,
}

#[derive(Default)]
struct MapCache(Vec<(String, Arc<ReviewMap>)>, BTreeMap<PathBuf, CachedFile>);

struct CachedFile {
    symbols: Option<CachedSymbols>,
    modified: std::time::SystemTime,
    length: u64,
    digest: (String, Option<u64>),
}

struct CachedSymbols {
    key: String,
    anchors: BTreeSet<u64>,
    mentions: BTreeSet<String>,
    names: BTreeSet<String>,
    checked: bool,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Annotations {
    schema: String,
    #[serde(default)]
    modules: BTreeMap<String, Annotation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    branch_modules: BTreeMap<String, Annotation>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Annotation {
    base: String,
    fingerprint: String,
    note: Option<String>,
    reviewed: bool,
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        item => ensure!(
            item?.is_file(),
            "Expected a regular file at {}",
            path.display()
        ),
    }
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular file at {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take((MAP_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAP_LIMIT, "{} exceeds 1 MiB", path.display());
    Ok(Some(bytes))
}

#[derive(Serialize, Default)]
struct FileFact {
    /// Repository-relative path for opening the native diff.
    repo_path: String,
    stats: Option<(u64, u64)>,
    fingerprint: String,
    untracked: bool,
    symlink: bool,
    error: Option<String>,
    touched_anchors: BTreeSet<u64>,
    mentioned_symbols: BTreeSet<String>,
    changed_symbols: BTreeSet<String>,
    symbols_checked: bool,
}

#[derive(Serialize, Default)]
pub(super) struct ModuleChange {
    pub(super) files: BTreeMap<String, BTreeSet<String>>,
    pub(super) design: BTreeSet<String>,
    pub(super) fingerprint: String,
    pub(super) note: Option<String>,
    pub(super) reviewed: bool,
    pub(super) added: bool,
    linked_tests_changed: usize,
    pub(super) removed: BTreeSet<String>,
    #[serde(skip)]
    signatures: BTreeSet<String>,
    readable: bool,
}

#[derive(Serialize, Default)]
pub(super) struct Report {
    pub(super) order: Vec<String>,
    pub(super) base: String,
    reference: String,
    pub(super) modules: BTreeMap<String, ModuleChange>,
    files: BTreeMap<String, FileFact>,
    pub(super) unmapped: BTreeSet<String>,
    invalid_links: usize,
    outside_repository: usize,
    coverage_warning: Option<String>,
    reviewed: usize,
    notes_error: Option<String>,
    #[serde(skip)]
    annotations: BTreeMap<String, Annotation>,
    #[serde(skip)]
    wire_ends: std::collections::HashMap<super::model::Endpoint, bool>,
    #[serde(skip)]
    flow_hops: std::collections::HashMap<
        super::model::Endpoint,
        std::collections::HashMap<super::model::Endpoint, bool>,
    >,
    #[serde(skip)]
    pairs: BTreeMap<String, BTreeMap<String, [Option<bool>; 2]>>,
}

impl Report {
    /// Keep reviewed entries available for notes, diffs and clearing a review.
    /// Only pending work and independently stale diagrams light up the graph.
    fn pending_marks<'a>(
        &self,
        linked_at: impl Fn(&str) -> &'a [String],
        stale: &'a [String],
        parent: impl Fn(&str) -> Option<String>,
    ) -> HashSet<String> {
        let pending = self.modules.iter().filter_map(|(id, change)| {
            (!change.reviewed).then_some(id.as_str())
        });
        let mut marks = super::proposals::pending_marks(
            pending.chain(stale.iter().map(|card| inside::owner(card))),
            parent,
        );
        // The same file can also appear under other callers with no link to review.
        for path in self.files.keys() {
            for card in linked_at(path) {
                if self.modules.get(inside::owner(card)).is_some_and(|change| {
                    !change.reviewed && change.files.contains_key(path)
                }) {
                    marks.extend(inside::chain(card).map(str::to_owned));
                }
            }
        }
        marks.extend(stale.iter().flat_map(|card| inside::chain(card)).map(str::to_owned));
        marks
    }
}

fn unix(path: &Path) -> Result<String> {
    Ok(path
        .to_str()
        .context("Git review requires a UTF-8 path")?
        .replace(std::path::MAIN_SEPARATOR, "/"))
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    design: PathBuf,
    source: String,
    projected: Option<String>,
    root: PathBuf,
    repo: PathBuf,
    repo_id: EntityId,
    base: WorktreeChangeBase,
    nested_repos: Vec<PathBuf>,
}

impl Key {
    /// Reviews against HEAD and against a branch are kept apart in the notes file.
    fn branch_base(&self) -> bool {
        self.base != WorktreeChangeBase::Head
    }
}

fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/remotes/"))
        .unwrap_or(name)
}

#[derive(Default)]
pub(super) struct State {
    key: Option<Key>,
    repo: Option<Entity<Repository>>,
    cache: MapCache,
    pub(super) report: Arc<Report>,
    pub(super) marks: Rc<HashSet<String>>,
    topology: std::sync::Weak<super::topology::Topology>,
    atlas: std::sync::Weak<inside::Known>,
    rows: Option<(
        String,
        std::rc::Weak<[Row]>,
        std::sync::Weak<Report>,
        Rc<[Row]>,
    )>,
    dirty: bool,
    invalidated: BTreeSet<PathBuf>,
    task: Option<Task<()>>,
    branch_base: bool,
    /// The picked base and the default branch last resolved, per repository.
    /// Branch names do not carry over between repositories.
    base_branches: BTreeMap<EntityId, SharedString>,
    default_branches: BTreeMap<EntityId, SharedString>,
    pub(super) message: Option<String>,
    _watch: Vec<Subscription>,
}

impl State {
    fn comparison_base(&self, repository: EntityId) -> WorktreeChangeBase {
        if !self.branch_base {
            return WorktreeChangeBase::Head;
        }
        match self.base_branches.get(&repository) {
            Some(branch) => WorktreeChangeBase::Branch(branch.to_string()),
            None => WorktreeChangeBase::DefaultBranch,
        }
    }

    /// The base branch branch mode uses in `repository`, as the branch picker
    /// identifies it. None until the default branch has been resolved once.
    fn base_branch_in(&self, repository: EntityId) -> Option<&SharedString> {
        self.base_branches
            .get(&repository)
            .or_else(|| self.default_branches.get(&repository))
    }

    pub(super) fn watch(
        project: &Entity<project::Project>,
        cx: &mut Context<SystemGraphView>,
    ) -> Self {
        let git = project.read(cx).git_store().clone();
        let git_watch = cx.subscribe(&git, |view, _, event, cx| {
            let changed = match event {
                GitStoreEvent::RepositoryUpdated(
                    id,
                    RepositoryEvent::HeadChanged
                    | RepositoryEvent::StatusesChanged
                    | RepositoryEvent::BranchListChanged,
                    _,
                ) => view
                    .changes
                    .repo
                    .as_ref()
                    .is_some_and(|r| r.read(cx).id == *id),
                GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_) => true,
                _ => false,
            };
            if changed {
                view.changes.dirty = true;
                view.refresh_changes(cx);
                cx.notify();
            }
        });
        let files = cx.subscribe(project, |view, project, event, cx| {
            let project::Event::WorktreeUpdatedEntries(id, entries) = event else {
                return;
            };
            let Some(key) = &view.changes.key else { return };
            let Some(tree) = project.read(cx).worktree_for_id(*id, cx) else {
                return;
            };
            let folder = tree.read(cx).abs_path();
            let notes = key.design.with_extension("bkpt-changes.json");
            let links = links_file::links_path(&key.design);
            let mut dirty = false;
            for (path, _, _) in entries.iter() {
                let p = super::plain_path(&folder.join(path.as_unix_str()));
                if p == notes
                    || p == links
                    || p == key.design
                    || p.strip_prefix(&key.root)
                        .ok()
                        .and_then(|p| unix(p).ok())
                        .is_some_and(|p| view.changes.report.files.contains_key(&p))
                {
                    view.changes.invalidated.insert(p);
                    dirty = true;
                }
            }
            if dirty {
                view.changes.dirty = true;
                view.refresh_changes(cx);
                cx.notify();
            }
        });
        Self {
            message: Some("Reading Git changes".into()),
            _watch: vec![git_watch, files],
            ..Default::default()
        }
    }
}

impl SystemGraphView {
    fn change_key(&self, cx: &App) -> Option<(Key, Entity<Repository>)> {
        let (path, source) = self.design_identity()?;
        let root = super::plain_path(&self.design_root(cx)?);
        let design = super::plain_path(&path);
        let project = self.project.read(cx);
        let path = project.project_path_for_absolute_path(&design, cx)?;
        let (repo, _) = project
            .git_store()
            .read(cx)
            .repository_and_path_for_project_path(&path, cx)?;
        let repo_root = super::plain_path(&repo.read(cx).work_directory_abs_path);
        let mut nested_repos: Vec<_> = project
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .filter(|other| other.entity_id() != repo.entity_id())
            .map(|other| super::plain_path(&other.read(cx).work_directory_abs_path))
            .filter(|path| path.starts_with(&repo_root))
            .collect();
        nested_repos.sort();
        let key = Key {
            repo: repo_root,
            nested_repos,
            repo_id: repo.entity_id(),
            design,
            source,
            projected: self.projected_links(),
            root,
            base: self.changes.comparison_base(repo.entity_id()),
        };
        Some((key, repo))
    }

    pub(super) fn update_change_marks(&mut self) {
        let topology = self.topology.latest();
        let atlas = self.atlas().clone();
        if self.changes.topology.as_ptr() != Arc::as_ptr(topology) || !self.changes.atlas.ptr_eq(&atlas.known()) {
            let report = &self.changes.report;
            let marks = report.pending_marks(
                |path| atlas.linked_at(path),
                atlas.stale(),
                |id| topology.parent(id).map(str::to_owned),
            );
            self.changes.marks = Rc::new(marks);
            self.changes.topology = Arc::downgrade(topology);
            self.changes.atlas = atlas.known();
        }
    }

    pub(crate) fn refresh_changes(&mut self, cx: &mut Context<Self>) {
        let Some((key, repo)) = self.change_key(cx) else {
            self.changes.key = None;
            self.changes.task = None;
            self.changes.repo = None;
            self.changes.dirty = false;
            if !self.changes.report.modules.is_empty() || !self.changes.report.base.is_empty() {
                self.changes.report = Arc::default();
                self.changes.topology = Default::default();
            }
            // A diagram is stale outside of a repository too.
            self.update_change_marks();
            self.changes.message =
                Some("Git review requires a saved design in a local repository".into());
            return;
        };
        if self.changes.key.as_ref() != Some(&key) {
            self.changes.task = None;
            self.changes.key = Some(key.clone());
            self.changes.report = Arc::default();
            self.changes.topology = Default::default();
            self.changes.message = Some("Reading Git changes".into());
            self.changes.dirty = true;
        }
        self.changes.repo = Some(repo.clone());
        self.update_change_marks();
        if !self.changes.dirty || self.changes.task.is_some() {
            return;
        }
        let Some(source) = self.portable_source() else {
            return;
        };
        self.changes.dirty = false;
        for p in std::mem::take(&mut self.changes.invalidated) {
            self.changes.cache.1.remove(&p);
        }
        let cache = std::mem::take(&mut self.changes.cache);
        let (outlines, requests) = outlines::channel(self.project.read(cx).languages().clone());
        self.changes.task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let backend = repo
                .update(cx, |repo, _| {
                    repo.send_job("system graph review", None, |state, _| async move {
                        match state {
                            RepositoryState::Local(local) => Ok(local.backend),
                            _ => anyhow::bail!("Git review requires a local repository"),
                        }
                    })
                })
                .await;
            let result = match backend {
                Ok(Ok(backend)) => {
                    let facts =
                        cx.background_spawn(collect(key.clone(), source, backend, cache, outlines));
                    futures::join!(facts, outlines::serve(requests, cx)).0
                }
                Ok(Err(e)) => Err(e),
                Err(e) => Err(e.into()),
            };
            view.update(cx, |view, cx| {
                if view.changes.key.as_ref() != Some(&key) {
                    return;
                }
                view.changes.task = None;
                match result {
                    Ok((report, cache)) => {
                        if key.base == WorktreeChangeBase::DefaultBranch {
                            view.changes
                                .default_branches
                                .insert(key.repo_id, report.reference.clone().into());
                        }
                        view.changes.message = None;
                        view.changes.report = Arc::new(report);
                        view.changes.cache = cache;
                    }
                    Err(error) => {
                        view.changes.report = Arc::default();
                        view.changes.message = Some(format!("Git review unavailable: {error:#}"));
                    }
                }
                view.changes.topology = Default::default();
                view.refresh_changes(cx);
                cx.notify();
            })
            .log_err();
        }));
    }

    pub(super) fn change_description(&self) -> String {
        if let Some(message) = &self.changes.message {
            return message.clone();
        }
        let r = &self.changes.report;
        let commit = r.base.get(..10).unwrap_or(&r.base);
        let against = if self.changes.branch_base {
            format!("the merge base with {} ({commit})", short_ref(&r.reference))
        } else {
            format!("{} ({commit})", r.reference)
        };
        let mut text = format!(
            "Saved files against {against}. Highlights show pending reviews. Green lines have a changed file link. Faint green lines join changed modules. Blue dashed lines show changed connections in the design."
        );
        if let Some(warning) = &r.coverage_warning {
            text.push_str(&format!(" {warning}"));
        }
        if let Some(error) = &r.notes_error {
            text.push_str(&format!(" {error}"));
        }
        if r.outside_repository > 0 {
            text.push_str(&format!(
                " {} linked paths belong to other repositories and are outside this comparison.",
                r.outside_repository
            ));
        }
        if r.invalid_links > 0 {
            text.push_str(&format!(
                " {} invalid map entries excluded.",
                r.invalid_links
            ));
        }
        text
    }

    pub(super) fn change_summary(&self) -> String {
        if let Some(reason) = &self.changes.message {
            return reason.clone();
        }
        let report = &self.changes.report;
        let reviewed = report.reviewed;
        format!(
            "{reviewed}/{} reviewed · {} off map{}{}",
            report.modules.len(),
            report.unmapped.len(),
            if report.coverage_warning.is_some() || report.outside_repository > 0 {
                " · partial"
            } else {
                ""
            },
            if self.change_refresh_pending() {
                " · updating"
            } else {
                ""
            }
        )
    }

    pub(super) fn set_change_branch_mode(&mut self, branch_base: bool, cx: &mut Context<Self>) {
        if self.changes.branch_base == branch_base {
            return;
        }
        self.changes.branch_base = branch_base;
        self.refresh_changes(cx);
        cx.notify();
    }

    pub(super) fn set_change_base_branch(
        &mut self,
        repository: EntityId,
        branch: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.changes.base_branches.insert(repository, branch);
        self.changes.branch_base = true;
        self.refresh_changes(cx);
        cx.notify();
    }

    pub(super) fn change_base_branch(&self) -> Option<SharedString> {
        let repository = self.changes.repo.as_ref()?.entity_id();
        self.changes.base_branch_in(repository).cloned()
    }

    pub(super) fn change_base_name(&self) -> SharedString {
        let Some(branch) = self.change_base_branch() else {
            return "Default branch".into();
        };
        let name = short_ref(&branch);
        if name.chars().count() > 32 {
            format!("{}…", name.chars().take(31).collect::<String>()).into()
        } else {
            name.to_owned().into()
        }
    }

    pub(super) fn prepend_changes(&mut self, panel: &mut super::context_panel::Panel) {
        if !self.changes.marks.contains(&panel.instance)
            && !self.changes.report.modules.contains_key(&panel.instance)
        {
            return;
        }
        if let Some((id, old, report, rows)) = &self.changes.rows
            && id == &panel.instance
            && old.ptr_eq(&Rc::downgrade(&panel.rows))
            && report.as_ptr() == Arc::as_ptr(&self.changes.report)
        {
            panel.rows = rows.clone();
            return;
        }
        let mut rows = self.change_rows(&panel.instance);
        rows.extend(panel.rows.iter().cloned());
        let rows: Rc<[Row]> = rows.into();
        self.changes.rows = Some((
            panel.instance.clone(),
            Rc::downgrade(&panel.rows),
            Arc::downgrade(&self.changes.report),
            rows.clone(),
        ));
        panel.rows = rows;
    }

    pub(super) fn change_rows(&self, id: &str) -> Vec<Row> {
        let report = &self.changes.report;
        let Some(change) = report.modules.get(id) else {
            if !self.changes.marks.contains(id) {
                return Vec::new();
            }
            let mut rows = vec![Row::head("Changes inside this module")];
            let topology = self.topology.latest();
            for child in topology
                .children(id)
                .iter()
                .filter(|child| self.changes.marks.contains(child.as_str()))
            {
                rows.push(Row::new(
                    Style::Item,
                    topology.layer_label(child).to_owned(),
                    child.clone(),
                ));
            }
            return rows;
        };
        let mut rows = vec![Row::head("Changes")];
        rows.push(Row::quiet(match change.linked_tests_changed {
            0 => "No linked test file changed".to_owned(),
            1 => "1 linked test file changed".to_owned(),
            count => format!("{count} linked test files changed"),
        }));
        match &change.note {
            Some(note) => {
                rows.push(Row::head("Agent note"));
                rows.extend(super::context_panel::prose_rows(note));
            }
            None => rows.push(Row::quiet("No agent note for this change")),
        }
        rows.extend(
            change
                .design
                .iter()
                .map(|line| Row::new(Style::Item, line.clone(), "")),
        );
        for (path, descriptions) in &change.files {
            let file = &report.files[path];
            let count = file.stats.map_or_else(
                || {
                    file.error
                        .clone()
                        .unwrap_or_else(|| "binary or non-text change".into())
                },
                |(a, d)| format!("+{a} -{d}"),
            );
            let roles = descriptions.iter().cloned().collect::<Vec<_>>().join(", ");
            rows.push(Row::new(
                Style::Item,
                path.clone(),
                format!("{count} · {roles}"),
            ));
            if !file.changed_symbols.is_empty() {
                let names = file
                    .changed_symbols
                    .iter()
                    .take(12)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                let remaining = file.changed_symbols.len().saturating_sub(12);
                let shown = if remaining > 0 {
                    format!("{names} (+{remaining} more)")
                } else {
                    names
                };
                rows.push(Row::new(Style::Item, "Symbols touched", shown));
            }
        }
        rows
    }

    pub(super) fn open_change_diff(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let report = &self.changes.report;
        let Some(change) = report.modules.get(id) else {
            return;
        };
        let Some(repo) = self.changes.repo.clone() else {
            return;
        };
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let paths = change
            .files
            .keys()
            .filter(|p| {
                !report.files[*p].symlink
                    && report.files[*p].stats.is_some_and(|(a, d)| a > 0 || d > 0)
            })
            .map(|p| report.files[p].repo_path.clone())
            .collect();
        let opening = workspace.update(cx, |workspace, cx| {
            git_ui::multi_diff_view::MultiDiffView::open_git_files(
                report.base.clone(),
                paths,
                repo,
                workspace,
                window,
                cx,
            )
        });
        cx.spawn(async move |view, cx| {
            if let Err(e) = opening.await {
                view.update(cx, |v, cx| {
                    v.error = Some(format!("Cannot open module changes: {e:#}"));
                    cx.notify();
                })
                .log_err();
            }
        })
        .detach();
    }
}

/// Notes a save may drop because their change is gone. A commit moves HEAD, so a
/// HEAD note from another commit is stale. A branch note from another merge base
/// may belong to a comparison with a different base branch, so it is kept.
fn obsolete_annotations(branch_base: bool, report: &Report) -> BTreeMap<String, Annotation> {
    report
        .annotations
        .iter()
        .filter(|(id, entry)| {
            if entry.base != report.base {
                !branch_base
            } else {
                !report.modules.contains_key(*id)
            }
        })
        .map(|(id, entry)| (id.clone(), entry.clone()))
        .collect()
}

pub struct Write {
    key: Key,
    id: String,
    base: String,
    fingerprint: String,
    previous: Option<Annotation>,
    obsolete: BTreeMap<String, Annotation>,
    note: Option<String>,
    reviewed: Option<bool>,
}

impl SystemGraphView {
    pub(crate) fn change_refresh_pending(&self) -> bool {
        self.changes.dirty || self.changes.task.is_some()
    }

    pub(crate) fn change_query(
        &self,
        id: Option<&str>,
        section: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<serde_json::Value> {
        use serde_json::json;
        ensure!(
            self.changes.key.is_some()
                && !self.changes.report.base.is_empty()
                && self.changes.message.is_none(),
            "{}",
            self.change_summary()
        );
        ensure!(
            !self.changes.dirty && self.changes.task.is_none(),
            "Git review is refreshing"
        );
        let r = &self.changes.report;
        let limit = limit.clamp(1, 32);
        let (rows, total, token) = if section == Some("unmapped") {
            ensure!(id.is_none(), "The unmapped section is for the whole graph");
            (
                r.unmapped
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|p| json!({"path":p}))
                    .collect(),
                r.unmapped.len(),
                None,
            )
        } else if let Some(id) = id {
            let m = r.modules.get(id).context("This module has no changes")?;
            if section == Some("symbols") {
                let all = m.files.keys().flat_map(|path| {
                    r.files[path]
                        .changed_symbols
                        .iter()
                        .map(move |name| json!({"path":path,"symbol":name}))
                });
                let total = m
                    .files
                    .keys()
                    .map(|path| r.files[path].changed_symbols.len())
                    .sum();
                (
                    all.skip(offset).take(limit).collect(),
                    total,
                    Some(format!("{}/{}", r.base, m.fingerprint)),
                )
            } else {
                let design = m.design.iter().map(|fact| json!({"design": fact}));
                let files = m.files.iter().map(|(path, roles)| {
                    let file = &r.files[path];
                    json!({
                        "path": path,
                        "lines": file.stats,
                        "links": roles,
                        "symbols_touched": file.changed_symbols.iter().take(12).collect::<Vec<_>>(),
                        "symbol_count": file.symbols_checked.then_some(file.changed_symbols.len()),
                        "error": file.error,
                    })
                });
                let rows: Vec<_> = design.chain(files).skip(offset).take(limit).collect();
                (
                    rows,
                    m.design.len() + m.files.len(),
                    Some(format!("{}/{}", r.base, m.fingerprint)),
                )
            }
        } else {
            let rows = r
                .order
                .iter()
                .skip(offset)
                .take(limit)
                .filter_map(|id| {
                    let module = r.modules.get(id)?;
                    Some(json!({
                        "instance": id,
                        "files": module.files.len(),
                        "has_note": module.note.is_some(),
                        "reviewed": module.reviewed,
                    }))
                })
                .collect();
            (rows, r.modules.len(), None)
        };
        let next = offset.saturating_add(rows.len());
        let module = id.and_then(|id| r.modules.get(id));
        Ok(json!({
            "base": r.base,
            "reference": r.reference,
            "unmapped": r.unmapped.len(),
            "outside_repository": r.outside_repository,
            "coverage_warning": r.coverage_warning,
            "linked_tests_changed": module.map(|m| m.linked_tests_changed),
            "agent_note": module.and_then(|m| m.note.as_ref()),
            "reviewed": module.map(|m| m.reviewed),
            "rows": rows,
            "total": total,
            "next_offset": (next < total).then_some(next),
            "change_id": token,
        }))
    }

    pub(crate) fn plan_change_note(&self, id: &str, token: &str, note: &str) -> Result<Write> {
        let note = note.trim();
        ensure!(
            !note.is_empty()
                && note.len() <= 4096
                && !note
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "A change note needs 1 to 4096 bytes of text"
        );
        let mut write = self.plan_review(id)?;
        ensure!(
            format!("{}/{}", write.base, write.fingerprint) == token,
            "The module changed. Read changes again before writing its note."
        );
        write.note = Some(note.to_owned());
        Ok(write)
    }

    fn plan_review(&self, id: &str) -> Result<Write> {
        ensure!(
            !self.changes.dirty && self.changes.task.is_none(),
            "Git changes are refreshing. Try again when the graph is ready."
        );
        let key = self
            .changes
            .key
            .clone()
            .context("Git review is unavailable")?;
        let report = &self.changes.report;
        ensure!(
            report.notes_error.is_none(),
            "{}",
            report.notes_error.as_deref().unwrap_or_default()
        );
        let module = report
            .modules
            .get(id)
            .context("This module has no changes against the selected base")?;
        ensure!(
            module.readable,
            "A linked file could not be read. Refresh its facts before reviewing it."
        );
        Ok(Write {
            obsolete: obsolete_annotations(key.branch_base(), report),
            key,
            id: id.to_owned(),
            base: report.base.clone(),
            fingerprint: module.fingerprint.clone(),
            previous: report.annotations.get(id).cloned(),
            note: None,
            reviewed: None,
        })
    }

    pub(crate) fn write_change(
        &mut self,
        planned: Write,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<()>>> {
        let current = self.plan_review(&planned.id)?;
        ensure!(
            current.key == planned.key
                && current.fingerprint == planned.fingerprint
                && current.base == planned.base,
            "The design, comparison base or module changed while the note was being confirmed"
        );
        Ok(cx.spawn(async move |view, cx| {
            let result = cx.background_spawn(async move { planned.save() }).await;
            view.update(cx, |view, cx| {
                view.changes.dirty = true;
                view.refresh_changes(cx);
                cx.notify();
            })?;
            result
        }))
    }

    pub(super) fn change_controls(&self, id: &str, cx: &mut Context<Self>) -> Option<Div> {
        use gpui_component::button::Button;
        use gpui_component::{Disableable as _, Sizable as _};
        let change = self.changes.report.modules.get(id)?;
        let ready = !self.changes.dirty && self.changes.task.is_none();
        let file_id = id.to_owned();
        let review_id = id.to_owned();
        let checked = change.reviewed;
        let shown = self.changes.report.clone();
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap(va_gpui_kit::theme::sp(4.))
                .child(
                    Button::new("system-change-diff")
                        .xsmall()
                        .label("Open module diff")
                        .debug_selector(|| "system-change-diff".into())
                        .disabled(
                            !ready
                                || !change.files.keys().any(|path| {
                                    !self.changes.report.files[path].symlink
                                        && self.changes.report.files[path]
                                            .stats
                                            .is_some_and(|(a, d)| a > 0 || d > 0)
                                }),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_change_diff(&file_id, window, cx)
                        })),
                )
                .child(
                    Button::new("system-change-reviewed")
                        .xsmall()
                        .label(if checked {
                            "Clear reviewed"
                        } else {
                            "Mark reviewed"
                        })
                        .debug_selector(|| "system-change-reviewed".into())
                        .disabled(
                            !ready || !change.readable || self.changes.report.notes_error.is_some(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let save = this.plan_review(&review_id).and_then(|mut planned| {
                                ensure!(
                                    planned.base == shown.base
                                        && planned.fingerprint == shown.modules[&review_id].fingerprint
                                        && planned.previous.as_ref() == shown.annotations.get(&review_id),
                                    "This module changed before the click. Review the refreshed details."
                                );
                                planned.reviewed = Some(!checked);
                                this.write_change(planned, cx)
                            });
                            cx.spawn(async move |view, cx| {
                                let result = match save {
                                    Ok(task) => task.await,
                                    Err(e) => Err(e),
                                };
                                if let Err(e) = result {
                                    view.update(cx, |view, cx| {
                                        view.error = Some(e.to_string());
                                        cx.notify();
                                    })
                                    .log_err();
                                }
                            })
                            .detach();
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests;
