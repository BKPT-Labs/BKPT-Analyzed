// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use bkpt_toolkit_client::configuration::{self, SettingsEntry};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

pub(super) const SETTINGS_SECTION: &str = "system";
pub(super) const SETTINGS_KEY: &str = "graph";
const HEAD_BYTES: usize = 8 * 1024;
const MAX_GRAPH_BYTES: u64 = 1024 * 1024;
const MAX_VISITED: usize = 262_144;
const MAX_CANDIDATES: usize = 2048;
const MAX_DEPTH: usize = 16;
const MAX_LISTED: usize = 200;
const SKIPPED_DIRECTORIES: &[&str] = &[
    ".bkpt",
    ".git",
    ".hg",
    ".svn",
    ".va",
    ".cache",
    ".venv",
    "__pycache__",
    "node_modules",
    "target",
    "build",
    "out",
    "dist",
    "CMakeFiles",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GraphKind {
    Design,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Graph {
    pub(super) path: PathBuf,
    pub(super) label: String,
    /// `None` for the linked graph, which opening validates.
    pub(super) kind: Option<GraphKind>,
    pub(super) linked: bool,
    pub(super) missing: bool,
}

pub(super) type KindCache = HashMap<PathBuf, (u64, Option<SystemTime>, Option<GraphKind>)>;

#[derive(Default)]
pub(super) struct State {
    graphs: Arc<[Graph]>,
    listed: HashSet<String>,
    link_error: Option<SharedString>,
    write_error: Option<SharedString>,
    refresh: Option<Task<()>>,
    cancel: Arc<AtomicBool>,
    scan: Arc<Mutex<KindCache>>,
    link_task: Option<Task<()>>,
    subscription: Option<Subscription>,
}

impl State {
    /// The linked graph and the graph files found in the open folders.
    pub(super) fn found(&self) -> Arc<[Graph]> {
        self.graphs.clone()
    }

    /// A workspace graph link is being written.
    pub(super) fn link_busy(&self) -> bool {
        self.link_task.is_some()
    }
}

pub(super) const MAP_WORKSPACE_TOOLTIP: &str = "Open the agent with a request to map this workspace as a layered system graph. You can edit the request before sending it.";

/// Why the agent cannot be asked to map the workspace, if it cannot.
pub(super) fn map_blocker(is_local: bool, has_folder: bool) -> Option<&'static str> {
    if !is_local {
        Some("Mapping a workspace needs a project on this machine. Remote projects are not supported.")
    } else if !has_folder {
        Some("Open a project folder to map it with the agent.")
    } else {
        None
    }
}

/// Reads only far enough to find a top-level `schema` string, so a large or
/// unrelated JSON file costs one bounded read.
pub(super) fn classify(head: &[u8]) -> Option<GraphKind> {
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let mut index = skip_whitespace(text, 0);
    if text.get(index) != Some(&b'{') {
        return None;
    }
    index += 1;
    loop {
        index = skip_whitespace(text, index);
        let (key, next) = json_string(text, index)?;
        index = skip_whitespace(text, next);
        if text.get(index) != Some(&b':') {
            return None;
        }
        index = skip_whitespace(text, index + 1);
        if key == b"schema" {
            let (value, _) = json_string(text, index)?;
            return match value {
                b"bkpt.system-design.v1" | b"bkpt.system-design.v2" => Some(GraphKind::Design),
                _ => None,
            };
        }
        index = skip_whitespace(text, skip_value(text, index)?);
        match text.get(index) {
            Some(b',') => index += 1,
            _ => return None,
        }
    }
}

fn skip_whitespace(text: &[u8], mut index: usize) -> usize {
    while text.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

/// Returns the raw bytes between the quotes; escapes are skipped, not decoded.
fn json_string(text: &[u8], start: usize) -> Option<(&[u8], usize)> {
    if text.get(start) != Some(&b'"') {
        return None;
    }
    let mut index = start + 1;
    loop {
        match text.get(index)? {
            b'\\' => index += 2,
            b'"' => return Some((text.get(start + 1..index)?, index + 1)),
            _ => index += 1,
        }
    }
}

fn skip_value(text: &[u8], start: usize) -> Option<usize> {
    match text.get(start)? {
        b'"' => json_string(text, start).map(|(_, next)| next),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut index = start;
            loop {
                match text.get(index)? {
                    b'"' => {
                        index = json_string(text, index)?.1;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(index + 1);
                        }
                    }
                    _ => {}
                }
                index += 1;
            }
        }
        _ => {
            let mut index = start;
            while text.get(index).is_some_and(|byte| {
                !matches!(byte, b',' | b'}' | b']') && !byte.is_ascii_whitespace()
            }) {
                index += 1;
            }
            // Running out of bytes means the scalar may continue past the head.
            text.get(index).map(|_| index)
        }
    }
}

/// `relative` is a worktree path with forward slashes.
pub(super) fn is_candidate(relative: &str, size: u64) -> bool {
    let mut components = relative.split('/').peekable();
    let mut depth = 0;
    while let Some(component) = components.next() {
        depth += 1;
        if depth > MAX_DEPTH {
            return false;
        }
        if components.peek().is_none() {
            // A view sidecar is rewritten on every view edit; it is never a
            // graph, and listing it would rescan the catalog on each autosave.
            return (1..=MAX_GRAPH_BYTES).contains(&size)
                && !component.to_ascii_lowercase().ends_with(".view.json")
                && Path::new(component)
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
        }
        if SKIPPED_DIRECTORIES.contains(&component) {
            return false;
        }
    }
    false
}

/// A relative setting is relative to the workspace root, not to `.bkpt`.
pub(super) fn resolve_link(root: &Path, value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Some(path.to_owned());
    }
    Some(
        value
            .split(['/', '\\'])
            .filter(|component| !component.is_empty() && *component != ".")
            .fold(root.to_owned(), |path, component| path.join(component)),
    )
}

/// Prefer a workspace-relative graph link. External designs need an absolute path.
pub(super) fn link_entries(
    canonical_root: &Path,
    canonical_graph: &Path,
    graph: &Path,
) -> Vec<SettingsEntry<'static>> {
    let relative = canonical_graph
        .strip_prefix(canonical_root)
        .ok()
        .and_then(|relative| {
            let parts: Option<Vec<_>> = relative
                .components()
                .map(|component| match component {
                    Component::Normal(part) => part.to_str(),
                    _ => None,
                })
                .collect();
            parts
                .filter(|parts| !parts.is_empty())
                .map(|parts| parts.join("/"))
        });
    vec![SettingsEntry {
        section: SETTINGS_SECTION,
        key: SETTINGS_KEY,
        value: Some(serde_json::Value::String(relative.unwrap_or_else(|| graph.to_string_lossy().into_owned()))),
    }]
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => identity(a) == identity(b),
    }
}

/// Write or remove the link, then verify the persisted choice.
pub(super) fn store_link(root: &Path, graph: Option<&Path>) -> Result<()> {
    let canonical_root = root.canonicalize()?;
    let entries = match graph {
        Some(graph) => link_entries(&canonical_root, &graph.canonicalize()?, graph),
        None => vec![SettingsEntry { section: SETTINGS_SECTION, key: SETTINGS_KEY, value: None }],
    };
    configuration::save_entries(root, &entries)?;
    let effective = linked_graph(root)?;
    let took_effect = match (effective.as_deref(), graph) {
        (None, None) => true,
        (Some(effective), Some(graph)) => same_file(effective, graph),
        _ => false,
    };
    if took_effect {
        return Ok(());
    }
    anyhow::bail!("The workspace graph setting did not take effect")
}

pub(super) fn linked_graph(root: &Path) -> Result<Option<PathBuf>> {
    let settings = configuration::load_settings(root)?;
    let Some(section) = settings.get(SETTINGS_SECTION) else {
        return Ok(None);
    };
    let section = section
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("The {SETTINGS_SECTION} setting must contain an object"))?;
    match section.get(SETTINGS_KEY) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(resolve_link(root, value)),
        Some(_) => anyhow::bail!("{SETTINGS_SECTION}.{SETTINGS_KEY} must be a path string"),
    }
}

/// Settings and graph files are read from this machine's file system, so only a
/// local project has a workspace root to read them from.
pub(super) fn startup_root(is_local: bool, first_root: Option<PathBuf>) -> Option<PathBuf> {
    first_root.filter(|_| is_local)
}

pub(super) fn settings_root(project: &Entity<project::Project>, cx: &App) -> Option<PathBuf> {
    let project = project.read(cx);
    startup_root(
        project.is_local(),
        project
            .visible_worktrees(cx)
            .next()
            .map(|tree| tree.read(cx).abs_path().to_path_buf()),
    )
}

/// The design startup opens: the workspace's linked graph, if any.
pub(super) fn startup_file(link: Result<Option<PathBuf>>) -> (Option<PathBuf>, Option<String>) {
    match link {
        Ok(path) => (path, None),
        Err(error) => (None, Some(format!("Workspace system graph setting: {error:#}"))),
    }
}

fn identity(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn label(path: &Path, roots: &[PathBuf]) -> String {
    let named_roots = roots.len() > 1;
    roots
        .iter()
        .find_map(|root| {
            let relative = path.strip_prefix(root).ok()?;
            let relative = relative.to_string_lossy().replace('\\', "/");
            Some(match root.file_name().filter(|_| named_roots) {
                Some(name) => format!("{}/{relative}", name.to_string_lossy()),
                None => relative,
            })
        })
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// The linked graph (with whether its file exists) comes first, then the
/// discovered files by label. The same file found through two roots or as the
/// link is listed once.
pub(super) fn ordered(
    link: Option<(PathBuf, bool)>,
    found: Vec<(PathBuf, GraphKind)>,
    roots: &[PathBuf],
) -> Vec<Graph> {
    let mut seen = HashSet::new();
    let mut graphs = Vec::new();
    if let Some((path, exists)) = link {
        seen.insert(identity(&path));
        graphs.push(Graph {
            label: label(&path, roots),
            path,
            kind: None,
            linked: true,
            missing: !exists,
        });
    }
    let mut rest: Vec<Graph> = found
        .into_iter()
        .filter(|(path, _)| seen.insert(identity(path)))
        .map(|(path, kind)| Graph {
            label: label(&path, roots),
            path,
            kind: Some(kind),
            linked: false,
            missing: false,
        })
        .collect();
    rest.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.path.cmp(&b.path)));
    graphs.extend(rest);
    graphs.truncate(MAX_LISTED);
    graphs
}

/// File events that can change the list: a possible graph file, a settings
/// layer that can hold the link, or the removal of a listed file or its folder.
pub(super) fn affects_catalog(
    relative: &str,
    absolute: &Path,
    removed: bool,
    listed: &HashSet<String>,
) -> bool {
    if super::chips::is_settings_file(relative) {
        return true;
    }
    if removed {
        let removed = identity(absolute);
        let folder = format!("{removed}/");
        return listed
            .iter()
            .any(|path| *path == removed || path.starts_with(&folder));
    }
    is_candidate(relative, 1)
}

#[derive(Default)]
pub(super) struct Budget {
    visited: usize,
    candidates: usize,
}

/// One budget is shared by every worktree in a scan. `None` means a newer scan
/// superseded this one.
pub(super) fn select_candidates<'a>(
    entries: impl Iterator<Item = (&'a str, u64, bool)>,
    budget: &mut Budget,
    cancel: &AtomicBool,
) -> Option<Vec<String>> {
    let mut selected = Vec::new();
    for (relative, size, external) in entries {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if budget.visited >= MAX_VISITED || budget.candidates >= MAX_CANDIDATES {
            break;
        }
        budget.visited += 1;
        if !external && is_candidate(relative, size) {
            budget.candidates += 1;
            selected.push(relative.to_owned());
        }
    }
    Some(selected)
}

fn read_head_kind(path: &Path) -> Option<GraphKind> {
    let mut head = Vec::with_capacity(HEAD_BYTES);
    std::fs::File::open(path)
        .ok()?
        .take(HEAD_BYTES as u64)
        .read_to_end(&mut head)
        .ok()?;
    classify(&head)
}

/// An unchanged size and modification time reuses the previous classification
/// instead of reopening the file.
pub(super) fn cached_kind(
    path: &Path,
    previous: &KindCache,
    next: &mut KindCache,
) -> Option<GraphKind> {
    let metadata = path.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_GRAPH_BYTES {
        return None;
    }
    let stamp = (metadata.len(), metadata.modified().ok());
    let kind = match previous.get(path) {
        Some(&(size, modified, kind)) if (size, modified) == stamp => kind,
        _ => read_head_kind(path),
    };
    next.insert(path.to_owned(), (stamp.0, stamp.1, kind));
    kind
}

struct Discovery {
    graphs: Vec<Graph>,
    link_error: Option<String>,
}

fn discover(
    settings_root: Option<PathBuf>,
    roots: Vec<(PathBuf, Vec<String>)>,
    cancel: &AtomicBool,
    cache: &mut KindCache,
) -> Option<Discovery> {
    let mut link_error = None;
    let link = settings_root.and_then(|root| match linked_graph(&root) {
        Ok(link) => link,
        Err(error) => {
            link_error = Some(format!("Workspace graph setting: {error:#}"));
            None
        }
    });
    // Opening validates the linked file, so its entry only needs the file to exist.
    let link = link.map(|path| {
        let exists = path.is_file();
        (path, exists)
    });
    let mut next = KindCache::new();
    let mut found = Vec::new();
    for (root, relatives) in &roots {
        for path in relatives.iter().map(|relative| {
            relative
                .split('/')
                .fold(root.clone(), |path, component| path.join(component))
        }) {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(kind) = cached_kind(&path, cache, &mut next) {
                found.push((path, kind));
            }
        }
    }
    *cache = next;
    let roots: Vec<_> = roots.into_iter().map(|(root, _)| root).collect();
    Some(Discovery {
        graphs: ordered(link, found, &roots),
        link_error,
    })
}

impl SystemGraphView {
    pub(super) fn watch_graph_files(&mut self, cx: &mut Context<Self>) {
        self.catalog.subscription = Some(cx.subscribe(
            &self.project,
            |this, project, event: &project::Event, cx| {
                let relevant = match event {
                    project::Event::WorktreeAdded(_)
                    | project::Event::WorktreeRemoved(_)
                    | project::Event::WorktreeOrderChanged => true,
                    project::Event::WorktreeUpdatedEntries(id, changes) => {
                        let Some(root) = project
                            .read(cx)
                            .worktree_for_id(*id, cx)
                            .map(|tree| tree.read(cx).abs_path())
                        else {
                            return;
                        };
                        if changes
                            .iter()
                            .any(|(path, _, _)| super::chips::is_settings_file(path.as_unix_str()))
                        {
                            this.chips.settings_changed();
                            cx.notify();
                        }
                        changes.iter().any(|(path, _, change)| {
                            let relative = path.as_unix_str();
                            affects_catalog(
                                relative,
                                &relative
                                    .split('/')
                                    .fold(root.to_path_buf(), |path, part| path.join(part)),
                                matches!(change, project::PathChange::Removed),
                                &this.catalog.listed,
                            )
                        })
                    }
                    _ => false,
                };
                if relevant {
                    this.refresh_graph_files(cx);
                }
            },
        ));
        self.refresh_graph_files(cx);
    }

    /// Replacing the task debounces bursts of file events and the cancel flag
    /// stops a superseded scan inside its walk or between file reads. The scan
    /// lock means a new scan starts only after the old one has stopped. The
    /// menu keeps the previous list until the new scan finishes.
    pub(super) fn refresh_graph_files(&mut self, cx: &mut Context<Self>) {
        self.catalog.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.catalog.cancel = cancel.clone();
        let scan = self.catalog.scan.clone();
        self.catalog.refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let Ok((workspace_root, snapshots)) = this.update(cx, |this, cx| {
                let workspace_root = settings_root(&this.project, cx);
                let project = this.project.read(cx);
                if workspace_root.is_none() {
                    return (None, Vec::new());
                }
                let snapshots: Vec<_> = project
                    .visible_worktrees(cx)
                    .map(|tree| {
                        let tree = tree.read(cx);
                        (tree.abs_path().to_path_buf(), tree.snapshot())
                    })
                    .collect();
                (workspace_root, snapshots)
            }) else {
                return;
            };
            let discovery = cx
                .background_spawn(async move {
                    let mut cache = scan.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut budget = Budget::default();
                    let mut roots = Vec::with_capacity(snapshots.len());
                    for (root, snapshot) in snapshots {
                        let relatives = select_candidates(
                            snapshot.files(false, 0).map(|entry| {
                                (entry.path.as_unix_str(), entry.size, entry.is_external)
                            }),
                            &mut budget,
                            &cancel,
                        )?;
                        roots.push((root, relatives));
                    }
                    discover(workspace_root, roots, &cancel, &mut cache)
                })
                .await;
            let Some(discovery) = discovery else {
                return;
            };
            this.update(cx, |this, cx| {
                this.catalog.listed = discovery
                    .graphs
                    .iter()
                    .map(|graph| identity(&graph.path))
                    .collect();
                this.catalog.graphs = discovery.graphs.into();
                this.catalog.link_error = discovery.link_error.map(SharedString::from);
                this.catalog.refresh = None;
                cx.notify();
            })
            .log_err();
        }));
    }

    fn can_link(&self, cx: &App) -> bool {
        self.catalog.link_task.is_none()
            && settings_root(&self.project, cx).is_some()
            && self.document.source_path().is_some_and(|source| {
                let source = identity(source);
                !self
                    .catalog
                    .graphs
                    .iter()
                    .any(|graph| graph.linked && identity(&graph.path) == source)
            })
    }

    /// What "Use as this workspace's graph" does, for the graph open now.
    pub(crate) fn link_open_graph(&mut self, cx: &mut Context<Self>) {
        let graph = self.document.source_path().map(Path::to_owned);
        if graph.is_some() {
            self.write_link(graph, None, cx)
        }
    }

    /// `link_open_graph` that answers once the link to `graph` is written,
    /// or why it is not: another link write still running, no settings
    /// folder, or the write failed.
    pub(crate) fn link_graph_reporting(&mut self, graph: PathBuf, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if self.catalog.link_task.is_some() {
            return Task::ready(Err(
                "Another workspace graph link is still being written. Nothing was linked.".into(),
            ));
        }
        if settings_root(&self.project, cx).is_none() {
            return Task::ready(Err("This project has no folder to keep a workspace graph link in.".into()));
        }
        let (done, linked) = futures::channel::oneshot::channel();
        self.write_link(Some(graph), Some(done), cx);
        cx.background_spawn(async move {
            linked
                .await
                .map_err(|_| "System Graph closed before the link was written".to_owned())?
        })
    }

    /// `None` removes the link.
    fn write_link(
        &mut self,
        graph: Option<PathBuf>,
        done: Option<futures::channel::oneshot::Sender<Result<(), String>>>,
        cx: &mut Context<Self>,
    ) {
        if self.catalog.link_task.is_some() {
            return;
        }
        let Some(root) = settings_root(&self.project, cx) else {
            return;
        };
        self.catalog.link_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { store_link(&root, graph.as_deref()) })
                .await;
            let outcome = this.update(cx, |this, cx| {
                this.catalog.link_task = None;
                let outcome = match result {
                    Ok(()) => {
                        this.catalog.write_error = None;
                        Ok(())
                    }
                    Err(error) => {
                        let message = format!("Workspace graph link: {error:#}");
                        this.catalog.write_error = Some(message.clone().into());
                        this.error = Some(message.clone());
                        Err(message)
                    }
                };
                this.refresh_graph_files(cx);
                cx.notify();
                outcome
            });
            if let Some(done) = done {
                let outcome = outcome.unwrap_or_else(|error| Err(error.to_string()));
                if done.send(outcome).is_err() {
                    log::debug!("Nobody waits for this workspace graph link");
                }
            } else {
                outcome.log_err();
            }
        }));
    }

    pub(super) fn map_workspace_blocker(&self, cx: &App) -> Option<&'static str> {
        let project = self.project.read(cx);
        map_blocker(
            project.is_local(),
            project.visible_worktrees(cx).next().is_some(),
        )
    }

    pub(super) fn map_workspace_button(&self, primary: bool, cx: &Context<Self>) -> Button {
        let blocker = self.map_workspace_blocker(cx);
        let label = if self.assembly.is_some() { "Regenerate with agent…" } else { "Map this workspace with agent…" };
        let button = Button::new("system-map-workspace")
            .small()
            .label(label)
            .debug_selector(|| "system-map-workspace".into())
            .tooltip(blocker.unwrap_or(MAP_WORKSPACE_TOOLTIP))
            .disabled(blocker.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.map_workspace(window, cx)));
        if primary { super::look::amber(button, self.view_radius, cx) } else { super::look::quiet(button, self.view_radius, cx) }
    }

    pub(super) fn map_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project_folder) = settings_root(&self.project, cx) {
            window.dispatch_action(
                Box::new(zed_actions::agent::MapBkptWorkspace { project_folder, validator: None }),
                cx,
            );
        }
    }

    pub(super) fn graphs_menu(&self, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        Button::new("system-graphs")
            .small()
            .map(|button| super::look::quiet(button, self.view_radius, cx))
            .label("Graphs")
            .tooltip("Open the workspace graph or another graph file in the open folders")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                // Read when the menu opens so rendering the view never walks the list.
                let Some(view) = owner.upgrade() else {
                    return menu;
                };
                let view = view.read(cx);
                let graphs = view.catalog.graphs.clone();
                let errors: Vec<SharedString> = view
                    .catalog
                    .link_error
                    .iter()
                    .chain(view.catalog.write_error.iter())
                    .cloned()
                    .collect();
                let can_link = view.can_link(cx);
                let can_unlink =
                    view.catalog.link_task.is_none() && graphs.iter().any(|graph| graph.linked);
                let map_blocker = view.map_workspace_blocker(cx);
                menu = menu.max_h(px(420.)).scrollable(true);
                let entry = |id: SharedString,
                             label: SharedString,
                             detail: Option<&'static str>,
                             enabled: bool| {
                    PopupMenuItem::element(move |_, cx| {
                        let id = id.clone();
                        let dim = current_palette(cx).text_dim;
                        // A graph outside the workspace is listed by its whole
                        // path. The file name stays readable and the folder
                        // gives way when the menu is short of room.
                        let (folder, name) = match detail.and(label.rfind(['/', '\\'])) {
                            Some(at) => (label.get(..at), label.get(at + 1..).unwrap_or(&label)),
                            None => (None, label.as_ref()),
                        };
                        div()
                            .id(id.clone())
                            .debug_selector(move || id.to_string())
                            .max_w(sp(520.))
                            .flex()
                            .gap(sp(8.))
                            .child(div().flex_none().child(name.to_owned()))
                            .children(folder.map(|folder| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(dim)
                                    .child(folder.to_owned())
                            }))
                            .children(
                                detail
                                    .map(|detail| div().flex_none().text_color(dim).child(detail)),
                            )
                    })
                    .disabled(!enabled)
                };
                if graphs.is_empty() {
                    menu = menu.item(entry(
                        "system-graph-none".into(),
                        "No graph files in the open folders".into(),
                        None,
                        false,
                    ));
                }
                for (index, graph) in graphs.iter().enumerate() {
                    let detail = match (graph.linked, graph.missing, graph.kind) {
                        (true, true, _) => "workspace graph, not found",
                        (true, false, _) => "workspace graph",
                        (false, _, _) => "design",
                    };
                    let path = graph.path.clone();
                    let owner = owner.clone();
                    menu = menu.item(
                        entry(
                            format!("system-graph-{index}").into(),
                            graph.label.clone().into(),
                            Some(detail),
                            !graph.missing,
                        )
                        .checked(graph.linked)
                        .on_click(move |_, window, cx| {
                            let path = path.clone();
                            owner
                                .update(cx, |view, cx| view.open_file(path, window, cx))
                                .log_err();
                        }),
                    );
                }
                for error in errors {
                    menu = menu.item(entry(
                        "system-graph-setting-error".into(),
                        error,
                        None,
                        false,
                    ));
                }
                let browse = owner.clone();
                let link = owner.clone();
                let map = owner.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .id("system-graph-map")
                                .debug_selector(|| "system-graph-map".into())
                                .child("Map this workspace with agent…")
                                .tooltip(ui::Tooltip::text(
                                    map_blocker.unwrap_or(MAP_WORKSPACE_TOOLTIP),
                                ))
                        })
                        .disabled(map_blocker.is_some())
                        .on_click(move |_, window, cx| {
                            map.update(cx, |view, cx| view.map_workspace(window, cx))
                                .log_err();
                        }),
                    )
                    .item(
                        entry(
                            "system-graph-browse".into(),
                            "Browse for a graph…".into(),
                            None,
                            true,
                        )
                        .on_click(move |_, window, cx| {
                            browse
                                .update(cx, |view, cx| view.open(window, cx))
                                .log_err();
                        }),
                    )
                    .item(
                        entry(
                            "system-graph-link".into(),
                            "Use as this workspace's graph".into(),
                            None,
                            can_link,
                        )
                        .on_click(move |_, _, cx| {
                            link.update(cx, |view, cx| view.link_open_graph(cx)).log_err();
                        }),
                    );
                if can_unlink {
                    let unlink = owner.clone();
                    menu = menu.item(
                        entry(
                            "system-graph-unlink".into(),
                            "Unlink this workspace's graph".into(),
                            None,
                            true,
                        )
                        .on_click(move |_, _, cx| {
                            unlink
                                .update(cx, |view, cx| view.write_link(None, None, cx))
                                .log_err();
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Budget, GraphKind, HEAD_BYTES, KindCache, MAX_CANDIDATES, MAX_DEPTH, MAX_GRAPH_BYTES,
        MAX_VISITED, affects_catalog, cached_kind, classify, configuration, discover,
        identity, is_candidate, link_entries, linked_graph, map_blocker, ordered, resolve_link,
        select_candidates, startup_file, startup_root, store_link,
    };
    use anyhow::Result;
    use std::{
        collections::HashSet,
        path::PathBuf,
        sync::atomic::{AtomicBool, Ordering},
    };

    fn workspace() -> Result<(tempfile::TempDir, PathBuf, PathBuf)> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("firmware");
        let graph = root.join("hardware").join("board.json");
        std::fs::create_dir_all(graph.parent().ok_or_else(|| anyhow::anyhow!("parent"))?)?;
        std::fs::create_dir_all(root.join(".bkpt"))?;
        std::fs::write(&graph, br#"{"schema": "bkpt.system-design.v1", "root": {"id": "drone"}}"#)?;
        Ok((directory, root, graph))
    }

    #[test]
    fn classifies_only_a_top_level_graph_schema() {
        assert_eq!(classify(include_bytes!("drone.json")), None, "an assembly is not a design");
        assert_eq!(
            classify(b"\xEF\xBB\xBF {\"name\": \"x\", \"tags\": [1, {\"a\": \"}\"}], \"count\": 3, \"schema\" : \"bkpt.system-design.v1\"}"),
            Some(GraphKind::Design)
        );
        assert_eq!(
            classify(b"{\"nested\": {\"schema\": \"bkpt.system-assembly.v1\"}}"),
            None
        );
        assert_eq!(classify(b"{\"schema\": \"bkpt.system-assembly.v2\"}"), None);
        assert_eq!(
            classify(b"[{\"schema\": \"bkpt.system-assembly.v1\"}]"),
            None
        );
        assert_eq!(classify(b"{\"name\": \"cut off in the hea"), None);
        assert_eq!(classify(b"{\"count\": 12"), None);
        assert_eq!(classify(b""), None);
    }

    #[test]
    fn candidates_skip_build_output_and_large_or_deep_files() {
        assert!(is_candidate("hardware/board.json", 10));
        assert!(is_candidate("Board.JSON", 10));
        assert!(!is_candidate("target/debug/graph.json", 10));
        assert!(!is_candidate("web/node_modules/pkg/package.json", 10));
        assert!(!is_candidate("board.json", 0));
        assert!(!is_candidate("board.json", MAX_GRAPH_BYTES + 1));
        assert!(!is_candidate("board.yaml", 10));
        assert!(!is_candidate("board.system.view.json", 10));
        assert!(!is_candidate("hardware/Board.View.JSON", 10));
        assert!(is_candidate("hardware/preview.json", 10));
        let deep = format!("{}graph.json", "a/".repeat(MAX_DEPTH));
        assert!(!is_candidate(&deep, 10));
    }

    #[test]
    fn links_resolve_against_the_workspace_root() {
        let root = std::env::temp_dir().join("firmware");
        assert_eq!(
            resolve_link(&root, "hardware/board.json"),
            Some(root.join("hardware").join("board.json"))
        );
        assert_eq!(
            resolve_link(&root, "./hardware\\board.json"),
            Some(root.join("hardware").join("board.json"))
        );
        assert_eq!(resolve_link(&root, "  "), None);
        let outside = std::env::temp_dir().join("hardware").join("board.json");
        assert_eq!(
            resolve_link(&root, &outside.to_string_lossy()),
            Some(outside)
        );
    }

    #[test]
    fn inside_links_are_relative_and_outside_links_are_absolute() {
        let root = std::env::temp_dir().join("firmware");
        let inside = root.join("hardware").join("board.json");
        let entries = link_entries(&root, &inside, &inside);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].value,
            Some(serde_json::json!("hardware/board.json"))
        );
        let outside = std::env::temp_dir().join("hardware").join("board.json");
        let entries = link_entries(&root, &outside, &outside);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].value,
            Some(serde_json::json!(outside.to_string_lossy()))
        );
        assert_eq!(link_entries(&root, &root, &root)[0].value, Some(serde_json::json!(root)));
    }

    #[test]
    fn the_linked_graph_leads_and_duplicates_are_listed_once() {
        let root = std::env::temp_dir().join("firmware");
        let linked = root.join("hardware").join("board.json");
        let other = root.join("a.json");
        let graphs = ordered(
            Some((linked.clone(), true)),
            vec![
                (root.join("z.json"), GraphKind::Design),
                (linked.clone(), GraphKind::Design),
                (other.clone(), GraphKind::Design),
                (other.clone(), GraphKind::Design),
            ],
            std::slice::from_ref(&root),
        );
        let labels: Vec<_> = graphs.iter().map(|graph| graph.label.as_str()).collect();
        assert_eq!(labels, ["hardware/board.json", "a.json", "z.json"]);
        assert!(graphs[0].linked && !graphs[1].linked);
        assert!(!graphs[0].missing);
        let missing = std::env::temp_dir().join("hardware").join("gone.json");
        let graphs = ordered(Some((missing.clone(), false)), Vec::new(), &[root]);
        assert_eq!(graphs[0].label, missing.to_string_lossy());
        assert_eq!(graphs[0].kind, None);
        assert!(graphs[0].missing);
    }

    #[test]
    fn a_linked_graph_with_its_schema_past_the_header_stays_enabled() -> Result<()> {
        let (_directory, root, _) = workspace()?;
        let late = root.join("late.json");
        let mut text = format!("{{\"definitions\": [\"{}\"], ", "x".repeat(HEAD_BYTES));
        let drone = String::from_utf8_lossy(include_bytes!("drone.json"));
        text.push_str(
            drone
                .trim_start()
                .strip_prefix('{')
                .ok_or_else(|| anyhow::anyhow!("object"))?,
        );
        std::fs::write(&late, text)?;
        store_link(&root, Some(&late))?;
        let mut cache = KindCache::new();
        let discovery = discover(
            Some(root.clone()),
            vec![(root.clone(), vec!["late.json".into()])],
            &AtomicBool::new(false),
            &mut cache,
        )
        .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
        assert_eq!(
            discovery.graphs.len(),
            1,
            "The header check cannot list it, the link does"
        );
        assert!(discovery.graphs[0].linked && !discovery.graphs[0].missing);
        std::fs::remove_file(&late)?;
        let discovery = discover(
            Some(root.clone()),
            Vec::new(),
            &AtomicBool::new(false),
            &mut cache,
        )
        .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
        assert!(discovery.graphs[0].missing);
        Ok(())
    }

    #[test]
    fn obsolete_settings_cannot_override_the_project_link() -> Result<()> {
        let (_directory, root, graph) = workspace()?;
        for path in [".bkpt/settings.local.json", ".bkpt/settings.local.win.json", ".va/settings.json"] {
            let ignored = root.join(path);
            std::fs::create_dir_all(ignored.parent().unwrap())?;
            std::fs::write(&ignored, br#"{"system":{"graph":"stale.json"}}"#)?;
            store_link(&root, Some(&graph))?;
            assert_eq!(linked_graph(&root)?, Some(graph.clone()));
            assert_eq!(std::fs::read(&ignored)?, br#"{"system":{"graph":"stale.json"}}"#);
        }
        Ok(())
    }

    #[test]
    fn unlinking_removes_the_link_without_restoring_an_obsolete_link() -> Result<()> {
        let (_directory, root, graph) = workspace()?;
        let outside = root
            .parent()
            .ok_or_else(|| anyhow::anyhow!("parent"))?
            .join("board.json");
        std::fs::write(&outside, include_bytes!("drone.json"))?;
        store_link(&root, Some(&graph))?;
        store_link(&root, Some(&outside))?;
        store_link(&root, None)?;
        assert_eq!(linked_graph(&root)?, None);
        let legacy = root.join(".va").join("settings.json");
        std::fs::create_dir_all(root.join(".va"))?;
        std::fs::write(&legacy, br#"{"system": {"graph": "hardware/board.json"}}"#)?;
        store_link(&root, None)?;
        assert_eq!(linked_graph(&root)?, None);
        assert_eq!(std::fs::read(legacy)?, br#"{"system": {"graph": "hardware/board.json"}}"#);
        Ok(())
    }

    #[test]
    fn only_local_projects_read_the_workspace_link() {
        let root = std::env::temp_dir().join("firmware");
        assert_eq!(startup_root(true, Some(root.clone())), Some(root.clone()));
        assert_eq!(startup_root(false, Some(root)), None);
        assert_eq!(startup_root(true, None), None);
    }

    #[test]
    fn mapping_a_workspace_needs_a_local_folder() {
        assert_eq!(map_blocker(true, true), None);
        assert!(map_blocker(false, true).is_some_and(|reason| reason.contains("Remote")));
        assert!(map_blocker(true, false).is_some_and(|reason| reason.contains("folder")));
    }

    #[test]
    fn only_graph_candidates_settings_and_listed_removals_trigger_a_scan() {
        let root = std::env::temp_dir().join("firmware");
        let listed: HashSet<String> = [identity(&root.join("hardware").join("board.json"))].into();
        let at = |relative: &str| {
            relative
                .split('/')
                .fold(root.clone(), |path, part| path.join(part))
        };
        let check = |relative: &str, removed: bool| {
            affects_catalog(relative, &at(relative), removed, &listed)
        };
        assert!(check("hardware/new.json", false));
        assert!(check(".bkpt/bkpt.json", false));
        assert!(!check(".bkpt/settings.json", false));
        assert!(!check(".bkpt/settings.local.win.json", false));
        assert!(!check(".va/settings.local.json", false));
        assert!(!check(".bkpt/system-assembly.json", false), "no conventional graph file any more");
        assert!(!check("src/main.c", false));
        assert!(!check("target/debug/out.json", false));
        assert!(!check(".bkpt/ntrace/run.json", false));
        assert!(check("hardware/board.json", true));
        assert!(check("hardware", true));
        assert!(!check("hardware/other.json", true));
        assert!(!check("hard", true));
    }

    #[test]
    fn one_budget_spans_every_worktree_and_cancellation_stops_the_walk() {
        let files: Vec<String> = (0..MAX_CANDIDATES)
            .map(|index| format!("graph{index}.json"))
            .collect();
        let entries = || files.iter().map(|path| (path.as_str(), 10, false));
        let cancel = AtomicBool::new(false);
        let mut budget = Budget::default();
        let first = select_candidates(entries(), &mut budget, &cancel).unwrap_or_default();
        let second = select_candidates(entries(), &mut budget, &cancel).unwrap_or_default();
        assert_eq!(first.len(), MAX_CANDIDATES);
        assert!(
            second.is_empty(),
            "The second worktree shares the first one's budget"
        );
        let mut budget = Budget::default();
        let skipped: Vec<String> = (0..MAX_VISITED)
            .map(|index| format!("src/{index}.c"))
            .collect();
        select_candidates(
            skipped.iter().map(|path| (path.as_str(), 10, false)),
            &mut budget,
            &cancel,
        );
        assert_eq!(
            select_candidates(entries(), &mut budget, &cancel).map(|found| found.len()),
            Some(0)
        );
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            select_candidates(entries(), &mut Budget::default(), &cancel),
            None
        );
    }

    #[test]
    fn an_unchanged_file_reuses_its_classification() -> Result<()> {
        let (_directory, root, graph) = workspace()?;
        let metadata = graph.metadata()?;
        let stamp = (metadata.len(), metadata.modified().ok());
        let previous: KindCache =
            [(graph.clone(), (stamp.0, stamp.1, Some(GraphKind::Design)))].into();
        let mut next = KindCache::new();
        assert_eq!(
            cached_kind(&graph, &previous, &mut next),
            Some(GraphKind::Design),
            "Not reopened"
        );
        // A stale entry is read again: it said "not a graph", the file says design.
        let stale: KindCache = [(graph.clone(), (stamp.0 + 1, stamp.1, None))].into();
        assert_eq!(cached_kind(&graph, &stale, &mut next), Some(GraphKind::Design));
        assert_eq!(
            cached_kind(&root.join("gone.json"), &previous, &mut next),
            None
        );
        Ok(())
    }

    #[test]
    fn linking_a_workspace_graph_rebases_a_build_with_an_empty_system_section() -> Result<()> {
        let (_directory, root, graph) = workspace()?;
        let local = root.join(".bkpt/bkpt.json");
        let bytes = br#"{"system":{}}"#;
        std::fs::write(&local, bytes)?;
        let base = bkpt_build::storage::WorkspaceSettings::load(&root)?;
        store_link(&root, Some(&graph))?;
        base.refresh_debug_changes()?;
        assert_eq!(configuration::load_settings(&root)?["system"]["graph"], "hardware/board.json");
        assert_eq!(linked_graph(&root)?, Some(graph));
        Ok(())
    }

    #[test]
    fn recovery_opens_the_last_saved_graph() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("firmware");
        std::fs::create_dir_all(root.join(".bkpt"))?;
        let (path, warning) = startup_file(linked_graph(&root));
        assert!(path.is_none() && warning.is_none(), "without a link nothing opens");
        let shared = root.join("hardware").join("board.json");
        std::fs::create_dir_all(shared.parent().ok_or_else(|| anyhow::anyhow!("parent"))?)?;
        std::fs::write(&shared, include_bytes!("drone.json"))?;
        std::fs::write(
            root.join(".bkpt").join("bkpt.json"),
            b"{\"debug\": {\"keep\": true}}",
        )?;
        let canonical_root = root.canonicalize()?;
        configuration::save_entries(
            &root,
            &link_entries(&canonical_root, &shared.canonicalize()?, &shared),
        )?;
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join(".bkpt").join("bkpt.json"))?)?;
        assert_eq!(saved["debug"]["keep"], serde_json::json!(true));
        assert_eq!(
            saved["system"]["graph"],
            serde_json::json!("hardware/board.json")
        );
        assert_eq!(startup_file(linked_graph(&root)), (Some(shared.clone()), None));
        let outside = directory.path().join("hardware").join("board.json");
        configuration::save_entries(
            &root,
            &link_entries(&canonical_root, &outside, &outside),
        )?;
        assert_eq!(startup_file(linked_graph(&root)), (Some(outside.clone()), None));
        configuration::save_entries(
            &root,
            &link_entries(&canonical_root, &shared.canonicalize()?, &shared),
        )?;
        assert_eq!(configuration::load_settings(&root)?["system"]["graph"], "hardware/board.json");
        assert_eq!(configuration::load_settings(&root)?["debug"]["keep"], true);
        assert_eq!(startup_file(linked_graph(&root)).0, Some(shared.clone()));
        std::fs::write(
            root.join(".bkpt").join("bkpt.json"),
            b"{\"system\": {\"graph\": 7}}",
        )?;
        let (path, warning) = startup_file(linked_graph(&root));
        assert!(path.is_none() && warning.is_some());
        Ok(())
    }
}
