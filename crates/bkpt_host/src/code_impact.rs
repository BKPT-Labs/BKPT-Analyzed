// SPDX-License-Identifier: GPL-3.0-or-later
//! Native projection of Toolkit's code service. This module contains no analysis.
use super::code_impact_graph::{GraphView, Presentation, Scene};
use bkpt_debug_ui::{DebugWorkspace, PanelKind};
use bkpt_protocol::code::{
    AgentData, AgentQuery, AgentReport, Command, Coverage, Direction, FocusTarget, IndexConfig,
    MAX_DISK_SOURCE_BYTES, Output, QueryBounds, ReviewPriority, Symbol, SymbolKind, SymbolSelector,
};
use bkpt_toolkit_client::code::CodeClient;
use editor::Editor;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
};
use language::{BufferSnapshot, ToPoint as _};
use project::Project;
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use util::ResultExt as _;
use va_gpui_kit::theme::{current_palette, sp};
use workspace::Workspace;

actions!(bkpt, [OpenCodeImpact]);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _: &mut Context<Workspace>| {
        workspace.register_action(|workspace, _: &OpenCodeImpact, window, cx| {
            open(workspace, window, cx);
        });
    })
    .detach();
}

fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let host = cx
        .global::<super::Hosts>()
        .0
        .get(&cx.entity_id())
        .and_then(WeakEntity::upgrade);
    let host = host.unwrap_or_else(|| super::mount(workspace, window, cx));
    let debugger = host.read(cx).debugger.clone();
    if let Some(view) = show(&debugger, window, cx) {
        view.read(cx).focus.clone().focus(window, cx);
    }
}

fn show(
    debugger: &Entity<DebugWorkspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<CodeImpact>> {
    debugger
        .update(cx, |debugger, cx| {
            debugger.reveal_panel(PanelKind::CodeImpact, cx);
            debugger.code_impact_view(window, cx)
        })
        .and_then(|view| view.downcast().ok())
}

#[cfg(feature = "automation")]
pub(super) fn automate(
    debugger: &Entity<DebugWorkspace>,
    request: serde_json::Value,
    window: &mut Window,
    cx: &mut App,
) -> Result<serde_json::Value, String> {
    let operation = request["operation"].as_str().unwrap_or("status");
    let view = if operation == "open" || operation == "index" {
        show(debugger, window, cx).ok_or("Code Impact is unavailable")?
    } else {
        debugger
            .read(cx)
            .code_impact()
            .and_then(|view| view.downcast::<CodeImpact>().ok())
            .ok_or("Code Impact is not open")?
    };
    view.update(cx, |view, cx| {
        if operation == "index" {
            let path = PathBuf::from(request["executable"].as_str().ok_or("Missing executable")?);
            if !path.is_absolute() {
                return Err("Executable must be absolute".into());
            }
            view.executable = Some(path.clone());
            view.scope_panel.update(cx, |scope, cx| scope.refresh(Some(path), cx));
            view.index(cx);
        } else if operation == "select" {
            view.select(request["symbol"].as_str().map(String::from), cx);
        } else if operation == "follow" {
            view.follow(if request["mode"].as_str() == Some("edits") {Follow::Edits} else {Follow::Editor}, cx);
        } else if operation == "display" {
            let linear = match request["mode"].as_str() {
                Some("map") => false,
                Some("linear") => true,
                _ => return Err("Choose map or linear".into()),
            };
            view.graph.update(cx, |graph, cx| graph.set_linear(linear, cx));
        } else if operation == "motion" {
            view.graph.update(cx, |graph, cx| graph.automate_motion(&request, cx));
        } else if operation == "edit-buffer" {
            let path = PathBuf::from(request["path"].as_str().ok_or("Missing path")?);
            let text = request["text"].as_str().ok_or("Missing text")?;
            if text.len() > MAX_DISK_SOURCE_BYTES
                || !view
                    .root
                    .as_ref()
                    .is_some_and(|root| path.starts_with(root))
            {
                return Err("Test edit must fit an open document in this workspace".into());
            }
            let buffer = view
                .project
                .read(cx)
                .opened_buffers(cx)
                .into_iter()
                .find(|buffer| {
                    buffer
                        .read(cx)
                        .file()
                        .and_then(|f| f.as_local())
                        .is_some_and(|f| f.abs_path(cx) == path)
                })
                .ok_or("Open the native document before editing")?;
            let _edit_revision = buffer
                .update(cx, |buffer, cx| {
                    let length = buffer.snapshot().len();
                    buffer.edit([(0..length, text)], None, cx)
                })
                .ok_or("Test edit did not modify the document")?;
        }
        let priority = view.priority_card();
        Ok(
            serde_json::json!({"status":view.status,"running":view.running,"busy":view.busy,
            "priority":{"caption":priority.caption,"headline":priority.headline,"detail":priority.detail,"caveat":priority.caveat,"explanation":priority.explanation},
            "animation":view.graph.read(cx).animation_status(),"root":view.root,"symbols":view.symbols,"coverage":view.coverage, "focus":view.graph.read(cx).presentation.focus, "nodes":view.graph.read(cx).presentation.scene.nodes, "edges":view.graph.read(cx).presentation.scene.edges}),
        )
    })
}

struct Document {
    path: String,
    snapshot: BufferSnapshot,
    dirty: bool,
}
enum Source {
    Buffer(Box<BufferSnapshot>),
    Disk,
}
struct Job {
    generation: u64,
    restart: bool,
    scope_token: Option<String>,
    executable: Option<PathBuf>,
    root: PathBuf,
    updates: Vec<(String, Source)>,
    version: u64,
    search: String,
    offset: usize,
    target: FocusTarget,
}
struct Projection {
    symbols: Vec<Symbol>,
    total: usize,
    presentation: Arc<Presentation>,
    coverage: Coverage,
    ignored_edits: usize,
    edit_errors: Vec<String>,
    report: Box<AgentReport>,
    report_json: SharedString,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Follow {
    Editor,
    Edits,
    Pinned,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnalysisState {
    NotIndexed,
    Indexing,
    Current,
    Refreshing,
    Stale,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
enum PriorityTone {
    Neutral,
    Muted,
    Warning,
    Danger,
}

struct PriorityCard {
    caption: &'static str,
    headline: String,
    detail: String,
    caveat: String,
    explanation: String,
    tone: PriorityTone,
}

fn report_matches_target(report: &AgentReport, target: &FocusTarget) -> bool {
    let AgentData::Impact { summary, seeds, .. } = &report.data else {
        return false;
    };
    if summary.seeds != 1 || seeds.len() != 1 {
        return false;
    }
    seeds.iter().any(|seed| match target {
        FocusTarget::Symbol { id } => seed.symbol.id == *id,
        FocusTarget::Location { path, line } => {
            seed.symbol.path == *path
                && seed.symbol.start_line <= *line
                && *line <= seed.symbol.end_line
        }
        FocusTarget::None | FocusTarget::Edits => false,
    })
}

fn priority_card(
    report: Option<&AgentReport>,
    state: AnalysisState,
    target: &FocusTarget,
) -> PriorityCard {
    let mut card = PriorityCard {
        caption: "Review priority",
        headline: String::new(),
        detail: String::new(),
        caveat: String::new(),
        explanation: "Known static dependents in the indexed scope. The tier follows project review thresholds; Critical comes from a configured critical_paths rule. This is not a runtime trace or safety rating. Open Coverage for project-wide analysis gaps.".into(),
        tone: PriorityTone::Muted,
    };
    let message = match state {
        AnalysisState::NotIndexed => Some(("Not indexed", "Choose Index to analyze connections")),
        AnalysisState::Indexing => Some(("Indexing…", "Building the symbol graph")),
        AnalysisState::Stale => Some((
            "Stale result",
            "Some changes are not analyzed · retry Index",
        )),
        AnalysisState::Failed => Some(("Analysis failed", "Choose Index to retry")),
        AnalysisState::Refreshing
            if !report.is_some_and(|report| report_matches_target(report, target)) =>
        {
            Some(("Refreshing…", "Checking the current selection"))
        }
        _ => None,
    };
    if let Some((headline, detail)) = message {
        card.headline = headline.into();
        card.detail = detail.into();
        return card;
    }
    let Some(report) = report else {
        card.headline = "No result yet".into();
        return card;
    };
    let AgentData::Impact {
        summary,
        risk,
        seeds,
        seeds_next_offset,
        frontier,
        ..
    } = &report.data
    else {
        card.headline = "No symbol selected".into();
        card.detail = "Place the cursor inside an indexed symbol".into();
        return card;
    };
    if summary.seeds == 0 {
        (card.headline, card.detail) = if matches!(target, FocusTarget::Edits) {
            (
                "No edited symbols".into(),
                "Edit indexed code to see its dependents".into(),
            )
        } else {
            (
                "No symbol selected".into(),
                "Place the cursor inside an indexed symbol".into(),
            )
        };
        return card;
    }
    // Summary counts merge both snapshots by symbol; evidence rows can repeat and are paginated.
    let dependents = summary.direct + summary.transitive;
    let tier = match risk.observed_priority {
        ReviewPriority::Low => "Low",
        ReviewPriority::Medium => "Medium",
        ReviewPriority::High => "High",
        ReviewPriority::Critical => "Critical",
        ReviewPriority::Unknown => "Not rated",
    };
    card.tone = match risk.observed_priority {
        ReviewPriority::Medium => PriorityTone::Warning,
        ReviewPriority::High | ReviewPriority::Critical => PriorityTone::Danger,
        _ => PriorityTone::Neutral,
    };
    card.headline = if matches!(risk.observed_priority, ReviewPriority::Critical) {
        "Critical · project rule".into()
    } else if dependents == 0 {
        card.tone = PriorityTone::Neutral;
        "No dependents found".into()
    } else {
        format!(
            "{tier} · {dependents}{} dependent{}",
            if *frontier > 0 { "+" } else { "" },
            if dependents == 1 && *frontier == 0 {
                ""
            } else {
                "s"
            }
        )
    };
    card.detail = format!(
        "{} direct · {} indirect · {} folder{}",
        summary.direct,
        summary.transitive,
        summary.modules,
        if summary.modules == 1 { "" } else { "s" }
    );
    card.caveat = "Within indexed scope".into();
    let mut gaps = Vec::new();
    if *frontier > 0 {
        card.caveat = "Depth limit reached · details".into();
        gaps.push("The dependency walk reached its depth limit. The count and priority describe only the dependents reached.".into());
    }
    if let Some(seed) = seeds.iter().find(|seed| seed.source_incomplete) {
        let coverages = [&report.coverage, &report.baseline_coverage];
        let source_gap = if let Some(file) = coverages
            .iter()
            .flat_map(|coverage| &coverage.omitted_files)
            .find(|file| file.path == seed.symbol.path)
        {
            format!("Source not fully indexed: {} · {}", file.path, file.reason)
        } else if coverages
            .iter()
            .any(|coverage| coverage.syntax_errors.contains(&seed.symbol.path))
        {
            format!(
                "Parse warnings in {} · some connections may be missing or retained from an earlier parse",
                seed.symbol.path
            )
        } else {
            format!(
                "{} is partially indexed · some connections may be missing or retained from an earlier parse",
                seed.symbol.path
            )
        };
        if *frontier == 0 {
            card.caveat = if coverages
                .iter()
                .any(|coverage| coverage.syntax_errors.contains(&seed.symbol.path))
            {
                "Source parse warnings · details".into()
            } else {
                "Source partially indexed · details".into()
            };
        }
        gaps.push(source_gap);
    }
    if seeds_next_offset.is_some() || seeds.len() < summary.seeds {
        gaps.push("Source-specific details cover only part of this selection. Dependent counts still include the whole walk; additional source gaps may be present.".into());
        if gaps.len() == 1 {
            card.caveat = "Some source details unavailable".into();
        }
    }
    if dependents == 0 && !matches!(risk.observed_priority, ReviewPriority::Critical) {
        gaps.push("No dependents found does not establish low risk. Callers in excluded, unparsed or macro code may be absent.".into());
        if *frontier == 0 && !seeds.iter().any(|seed| seed.source_incomplete) {
            card.caveat = "Check scope · callers may be missing".into();
        }
    }
    if !gaps.is_empty() {
        card.explanation.push(' ');
        card.explanation.push_str(&gaps.join(" "));
    }
    if state == AnalysisState::Refreshing {
        card.caption = "Previous review priority";
        card.caveat = "Refreshing… · showing the last result".into();
        card.tone = PriorityTone::Muted;
    }
    card
}

pub(super) struct CodeImpact {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    dock: WeakEntity<DebugWorkspace>,
    project: Entity<Project>,
    root: Option<PathBuf>,
    executable: Option<PathBuf>,
    focus: FocusHandle,
    discovering: bool,
    search: Entity<Editor>,
    symbols: Vec<Symbol>,
    symbol_kind: Option<SymbolKind>,
    graph: Entity<GraphView>,
    follow: Follow,
    location: FocusTarget,
    disk_changes: BTreeSet<String>,
    show_functions: bool,
    show_scope: bool,
    scope_panel: Entity<super::code_scope::CodeScope>,
    show_coverage: bool,
    coverage: Option<Coverage>,
    report: Option<Box<AgentReport>>,
    report_json: Option<SharedString>,
    total: usize,
    offset: usize,
    selected: Option<String>,
    status: String,
    running: bool,
    analysis_state: AnalysisState,
    busy: bool,
    pending: bool,
    restart: bool,
    generation: u64,
    version: u64,
    seen: HashMap<EntityId, Document>,
    _task: Task<()>,
    _subscriptions: Vec<Subscription>,
}
impl CodeImpact {
    fn priority_card(&self) -> PriorityCard {
        let state = if self.analysis_state == AnalysisState::Current && (self.busy || self.pending)
        {
            AnalysisState::Refreshing
        } else {
            self.analysis_state
        };
        let target = match self.follow {
            Follow::Editor => self.location.clone(),
            Follow::Edits => FocusTarget::Edits,
            Follow::Pinned => {
                self.selected
                    .as_ref()
                    .map_or(FocusTarget::None, |id| FocusTarget::Symbol {
                        id: id.clone(),
                    })
            }
        };
        priority_card(self.report.as_deref(), state, &target)
    }

    pub(super) fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        dock: WeakEntity<DebugWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let root = project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|w| w.read(cx).abs_path().to_path_buf());
        let search = cx.new(|cx| {
            let mut input = Editor::single_line(window, cx);
            input.set_placeholder_text("Find symbol or file…", window, cx);
            input
        });
        let graph = cx.new(|_| GraphView::new());
        let scope_panel = cx.new(|_| super::code_scope::CodeScope::new(root.clone()));
        scope_panel.update(cx, |scope, cx| scope.refresh(None, cx));
        let subscriptions = vec![
            cx.observe(&scope_panel, |_, _, cx| cx.notify()),
            cx.subscribe(&graph, |this, graph, event: &super::code_impact_graph::Selected, cx| {
                let symbol = graph.read(cx).presentation.scene.nodes.get(event.node).map(|n| n.symbol.clone());
                if let Some(symbol) = symbol {
                    this.select(Some(symbol.id.clone()), cx);
                    if event.open {
                        if let Some(path) = this.root.as_ref().map(|root| root.join(&symbol.path)) {
                            let handle = this.window;
                            cx.spawn(async move |this, cx| {
                                handle.update(cx, |_, window, cx| this.update(cx, |this, cx| this.navigate(path, symbol.start_line, window, cx))).log_err();
                            }).detach();
                        }
                    }
                }
            }),
            cx.subscribe(&search, |this, _, event, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    this.offset = 0;
                    this.pending = true;
                    this.generation += 1;
                    cx.notify();
                }
            }),
            cx.subscribe(&project, |this, project, event, cx| {
                match event {
                    project::Event::BufferEdited { .. } => { this.pending = true; this.generation += 1; }
                    project::Event::WorktreeUpdatedEntries(id, changes) if this.running => {
                        let matching = project.read(cx).worktree_for_id(*id, cx).is_some_and(|tree| this.root.as_deref() == Some(tree.read(cx).abs_path().as_ref()));
                        if matching {
                            for (path, _, _) in changes.iter() {
                                let path = path.as_unix_str();
                                if supports_code(std::path::Path::new(path)) { this.disk_changes.insert(path.to_owned()); }
                            }
                            if this.disk_changes.len() > 64 {
                                this.running = false;
                                this.analysis_state = AnalysisState::Stale;
                                this.generation += 1;
                                this.status = "More than 64 files changed together. Choose Index to index the selected folders in parallel.".into();
                                cx.notify();
                            } else if !this.disk_changes.is_empty() { this.pending = true; this.generation += 1; }
                        }
                    }
                    _ => {}
                }
            }),
        ];
        let tool_root = root.clone();
        let task = cx.spawn(async move |this, cx| {
            let preference = super::preferences::path();
            let executable = cx
                .background_spawn(async move {
                    match tool_root {
                        Some(root) => super::preferences::code_executable(&preference, &root),
                        None => Err("Open a local project folder first.".into()),
                    }
                })
                .await;
            if this
                .update(cx, |this, cx| {
                    if this.discovering {
                        this.discovering = false;
                        this.status = match executable {
                            Ok(_) => "Ready to index. Review Index scope, then choose Index.".into(),
                            Err(error) => error,
                        };
                    }
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let mut client: Option<CodeClient> = None;
            let mut edit_errors = std::collections::BTreeMap::<String, String>::new();
            let mut scene: Option<(u64, Arc<Scene>)> = None;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let job = match this.update(cx, |this, cx| this.job(cx)) {
                    Ok(job) => job,
                    Err(_) => break,
                };
                let Some(job) = job else {
                    continue;
                };
                let generation = job.generation;
                let (returned, returned_scene, returned_errors, result) = cx
                    .background_spawn(async move {
                        let result = async {
                        if job.restart {
                            let executable = match &job.executable {
                                Some(executable) => executable.clone(),
                                None => super::preferences::code_executable(&super::preferences::path(), &job.root).map_err(anyhow::Error::msg)?,
                            };
                            let command = Command::Index { root: job.root.clone(), config: IndexConfig { expected_scope_token: job.scope_token, ..IndexConfig::default() } };
                            let response = if client.as_ref().is_some_and(|service| service.healthy() && service.uses(&executable)) {
                                client.as_mut().ok_or_else(|| anyhow::anyhow!("Missing code service"))?.request(command).await?
                            } else {
                                // Explicitly changing executables ends the old publisher; its
                                // rendered graph remains until a new index succeeds.
                                if let Some(previous) = client.take() { previous.stop().await?; }
                                let mut replacement = CodeClient::start(&executable).await?;
                                let response = replacement.request(command).await?;
                                if response.error.is_none() { client = Some(replacement); }
                                response
                            };
                            if let Some(error) = response.error { anyhow::bail!(error); }
                            scene = None;
                            edit_errors.clear();
                        }
                        let service = client.as_mut().ok_or_else(|| anyhow::anyhow!("Choose bkpt-code and index a project first"))?;
                        let mut ignored_edits = 0;
                        for (path, source) in job.updates {
                            let response = match source {
                                Source::Buffer(snapshot) if snapshot.len() > MAX_DISK_SOURCE_BYTES => {
                                    edit_errors.insert(path, "Unsaved document exceeds 8 MiB; displaying its last indexed version".into());
                                    continue;
                                }
                                Source::Buffer(snapshot) => service.update(path.clone(), job.version, snapshot.text()).await?,
                                Source::Disk => service.request(Command::Reload { path: path.clone(), version: job.version }).await?,
                            };
                            if let Some(error) = response.error {
                                if error.starts_with("Document is outside") || error.starts_with("Document is ignored") {
                                    ignored_edits += 1;
                                    edit_errors.remove(&path);
                                } else { edit_errors.insert(path, error); }
                            } else { edit_errors.remove(&path); }
                        }
                        let response = service
                            .request(Command::Query {
                                search: job.search,
                                offset: job.offset,
                            })
                            .await?;
                        let Some(Output::Symbols { symbols, total, .. }) = response.result else {
                            anyhow::bail!(
                                response
                                    .error
                                    .unwrap_or_else(|| "Invalid symbol response".into())
                            );
                        };
                        let revision = response.revision;
                        if scene.as_ref().is_none_or(|(current, _)| *current != revision) {
                            let mut nodes = Vec::new();
                            let mut edges = Vec::new();
                            loop {
                                let page = service.request(Command::Graph {node_offset: nodes.len(), edge_offset: edges.len(), revision: Some(revision)}).await?;
                                let Some(Output::Graph {nodes: page_nodes, edges: page_edges, node_total, edge_total}) = page.result else { anyhow::bail!(page.error.unwrap_or_else(|| "Invalid graph page".into())); };
                                anyhow::ensure!(node_total <= 840_000 && edge_total <= 800_000, "Graph exceeds client capacity");
                                anyhow::ensure!(nodes.len() + page_nodes.len() <= node_total && edges.len() + page_edges.len() <= edge_total, "Invalid graph page lengths");
                                let complete = nodes.len() + page_nodes.len() == node_total && edges.len() + page_edges.len() == edge_total;
                                anyhow::ensure!(complete || !page_nodes.is_empty() || !page_edges.is_empty(), "Graph pagination made no progress");
                                nodes.extend(page_nodes); edges.extend(page_edges);
                                if complete { break; }
                            }
                            anyhow::ensure!(edges.iter().all(|e| (e.caller as usize) < nodes.len() && (e.callee as usize) < nodes.len()), "Graph contains invalid node references");
                            scene = Some((revision, Arc::new(Scene::build(nodes, edges, scene.as_ref().map(|(_, scene)| scene.as_ref())))));
                        }
                        let response = service.request(Command::Focus {target: job.target.clone(), revision}).await?;
                        let Some(Output::Focus {focus, coverage}) = response.result else { anyhow::bail!(response.error.unwrap_or_else(|| "Invalid focus response".into())); };
                        let graph = scene.as_ref().ok_or_else(|| anyhow::anyhow!("Missing graph"))?.1.clone();
                        let bounds = QueryBounds { depth: 64, ..QueryBounds::default() };
                        let query = if matches!(job.target, FocusTarget::Edits) { AgentQuery::Changes { bounds } } else if let Some(symbol) = focus.seeds.first().and_then(|index| graph.nodes.get(*index as usize)) {
                            AgentQuery::Impact { symbol: SymbolSelector { id: Some(symbol.symbol.id.clone()), ..SymbolSelector::default() }, direction: Direction::Upstream, bounds }
                        } else { AgentQuery::Status };
                        let response = service.request(Command::Analyze {query, expected_snapshot: None}).await?;
                        anyhow::ensure!(response.revision == revision, "Code report changed revision; refresh the graph");
                        let Some(Output::Analysis {report}) = response.result else { anyhow::bail!(response.error.unwrap_or_else(|| "Update bkpt-code to a build with agent reports".into())); };
                        let report_json: SharedString = serde_json::to_string_pretty(&report)?.into();
                        let presentation = Arc::new(Presentation::new(graph, focus));
                        anyhow::Ok(Projection {symbols, total, presentation, coverage, ignored_edits, edit_errors: edit_errors.iter().map(|(path, error)| format!("{path}: {error}")).collect(), report, report_json})
                        }.await;
                        (client, scene, edit_errors, result)
                    })
                    .await;
                client = returned;
                scene = returned_scene;
                edit_errors = returned_errors;
                match result {
                    Ok(projection) => {
                        if this
                            .update(cx, |this, cx| {
                                this.busy = false;
                                if generation != this.generation {
                                    this.pending = true;
                                    return;
                                }
                                this.status = format!(
                                    "Live · {} symbols · {} changed · {} candidate calls{}",
                                    projection.coverage.symbols,
                                    projection.coverage.changed_symbols,
                                    projection.coverage.candidate_calls,
                                    if projection.ignored_edits > 0 {
                                        " · excluded edits ignored"
                                    } else {
                                        ""
                                    }
                                );
                                if !projection.edit_errors.is_empty() {
                                    this.status = format!("{} document updates not applied · {}", projection.edit_errors.len(), projection.edit_errors.join(" · "));
                                }
                                this.analysis_state = if projection.edit_errors.is_empty() { AnalysisState::Current } else { AnalysisState::Stale };
                                this.symbols = projection.symbols;
                                this.selected = projection.presentation.focus.seeds.first().and_then(|&i| projection.presentation.scene.nodes.get(i as usize)).map(|n| n.symbol.id.clone());
                                this.graph.update(cx, |graph, cx| graph.set(projection.presentation, false, cx));
                                this.total = projection.total;
                                this.coverage = Some(projection.coverage);
                                this.report = Some(projection.report);
                                this.report_json = Some(projection.report_json);

                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(error) => {

                        if this
                            .update(cx, |this, cx| {
                                this.running = false;
                                this.analysis_state = AnalysisState::Failed;
                                this.busy = false;
                                this.status = format!("Analysis request failed · {error:#}. Last successful graph retained; retry to continue.");
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            window: window.window_handle(),
            workspace,
            dock,
            project,
            root,
            executable: None,
            discovering: true,
            focus: cx.focus_handle(),
            search,
            symbols: Vec::new(),
            symbol_kind: None,
            graph,
            follow: Follow::Editor,
            location: FocusTarget::None,
            disk_changes: BTreeSet::new(),
            show_functions: false,
            show_scope: true,
            scope_panel,
            show_coverage: false,
            coverage: None,
            report: None,
            report_json: None,
            total: 0,
            offset: 0,
            selected: None,
            status: "Discovering the BKPT code service…".into(),
            running: false,
            analysis_state: AnalysisState::NotIndexed,
            busy: false,
            pending: false,
            restart: false,
            generation: 0,
            version: 0,
            seen: HashMap::new(),
            _task: task,
            _subscriptions: subscriptions,
        }
    }

    fn job(&mut self, cx: &mut Context<Self>) -> Option<Job> {
        if !self.running {
            return None;
        }
        let root = self.root.clone()?;
        let executable = self.executable.clone();
        if self.follow == Follow::Editor {
            let location = self.editor_location(cx);
            if location != self.location {
                self.location = location;
                self.pending = true;
                self.generation += 1;
            }
        }
        if self.restart {
            self.seen.clear();
            self.disk_changes.clear();
        }
        let mut updates = Vec::new();
        let buffers = self.project.read(cx).opened_buffers(cx);
        if buffers.len() > 128 {
            self.status =
                "Live updates support up to 128 open buffers; close buffers or reindex.".into();
            self.running = false;
            self.analysis_state = AnalysisState::Stale;
            cx.notify();
            return None;
        }
        let mut present = std::collections::HashSet::new();
        for buffer in buffers {
            let id = buffer.entity_id();
            let buffer = buffer.read(cx);
            let Some(file) = buffer.file().and_then(|f| f.as_local()) else {
                continue;
            };
            let absolute = file.abs_path(cx);
            let Ok(path) = absolute.strip_prefix(&root) else {
                continue;
            };
            if !supports_code(path) {
                continue;
            }
            let path = path.to_string_lossy().replace('\\', "/");
            present.insert(id);
            self.disk_changes.remove(&path);
            let snapshot = buffer.snapshot();
            let dirty = buffer.is_dirty();
            if self.seen.get(&id).is_some_and(|d| {
                d.path == path && d.snapshot.version() == snapshot.version() && d.dirty == dirty
            }) {
                continue;
            }
            if let Some(old) = self.seen.insert(
                id,
                Document {
                    path: path.clone(),
                    snapshot: snapshot.clone(),
                    dirty,
                },
            ) {
                if old.path != path {
                    updates.push((old.path.clone(), Source::Disk));
                }
            }
            updates.push((
                path,
                if dirty {
                    Source::Buffer(Box::new(snapshot))
                } else {
                    Source::Disk
                },
            ));
        }
        self.seen.retain(|id, document| {
            if present.contains(id) {
                true
            } else {
                updates.push((document.path.clone(), Source::Disk));
                false
            }
        });
        for path in std::mem::take(&mut self.disk_changes) {
            if !updates.iter().any(|(updated, _)| updated == &path) {
                updates.push((path.clone(), Source::Disk));
            }
        }
        if !self.pending && !self.restart && updates.is_empty() {
            return None;
        }
        let restart = std::mem::take(&mut self.restart);
        self.pending = false;
        self.busy = true;
        self.version += 1;
        cx.notify();
        Some(Job {
            generation: self.generation,
            restart,
            scope_token: self.scope_panel.read(cx).token(),
            executable,
            root,
            updates,
            version: self.version,
            search: self.symbol_kind.map_or_else(
                || self.search.read(cx).text(cx),
                |kind| format!("kind:{} {}", kind.label(), self.search.read(cx).text(cx)),
            ),
            offset: self.offset,
            target: match self.follow {
                Follow::Editor => self.location.clone(),
                Follow::Edits => FocusTarget::Edits,
                Follow::Pinned => self
                    .selected
                    .clone()
                    .map(|id| FocusTarget::Symbol { id })
                    .unwrap_or(FocusTarget::None),
            },
        })
    }
    fn editor_location(&self, cx: &App) -> FocusTarget {
        let location = || -> Option<FocusTarget> {
            let workspace = self.workspace.upgrade()?;
            let editor = workspace.read(cx).active_item(cx)?.downcast::<Editor>()?;
            let editor = editor.read(cx);
            let buffer = editor.active_buffer(cx)?;
            let absolute = buffer.read(cx).file()?.as_local()?.abs_path(cx);
            let path = absolute
                .strip_prefix(self.root.as_ref()?)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let (anchor, buffer) =
                snapshot.anchor_to_buffer_anchor(editor.selections.newest_anchor().head())?;
            Some(FocusTarget::Location {
                path,
                line: anchor.to_point(buffer).row + 1,
            })
        };
        location().unwrap_or(FocusTarget::None)
    }
    fn follow(&mut self, follow: Follow, cx: &mut Context<Self>) {
        self.follow = follow;
        self.pending = true;
        self.generation += 1;
        cx.notify();
    }
    fn index(&mut self, cx: &mut Context<Self>) {
        self.discovering = false;
        if !self.scope_panel.read(cx).can_index() {
            self.show_scope = true;
            self.status = "Review and save the folder selection before indexing.".into();
            cx.notify();
            return;
        }
        if !self.project.read(cx).is_local() {
            self.status = "Code Impact currently requires a local project.".into();
            cx.notify();
            return;
        }
        if self.root.is_none() {
            self.root = self
                .project
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        }
        if self.root.is_none() {
            self.status = "Open a local project folder first.".into();
        } else {
            self.running = true;
            self.analysis_state = AnalysisState::Indexing;
            self.restart = true;
            self.pending = true;
            self.offset = 0;
            self.generation += 1;
            self.status = "Indexing selected folders…".into();
        }
        cx.notify();
    }
    fn choose_service(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose bkpt-code".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(paths) = prompt.await?? else {
                    return anyhow::Ok(());
                };
                let Some(path) = paths.into_iter().next() else {
                    return Ok(());
                };
                let saved = path.clone();
                let preference = super::preferences::path().with_file_name("bkpt-code.json");
                cx.background_spawn(async move {
                    if let Some(parent) = preference.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(preference, serde_json::to_vec(&saved)?)?;
                    anyhow::Ok(())
                })
                .await?;
                this.update(cx, |this, cx| {
                    this.service_selected(Some(path), cx);
                })?;
                Ok(())
            }
            .await;
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    this.status = error.to_string();
                    cx.notify();
                })
                .log_err();
            }
        })
        .detach();
    }
    fn reset_service(&mut self, cx: &mut Context<Self>) {
        let preference = super::preferences::path().with_file_name("bkpt-code.json");
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match std::fs::remove_file(preference) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(error),
                    }
                })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(()) => this.service_selected(None, cx),
                Err(error) => {
                    this.status = format!("Cannot reset the code-service override: {error}");
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
    }
    fn service_selected(&mut self, executable: Option<PathBuf>, cx: &mut Context<Self>) {
        self.discovering = false;
        self.executable = executable.clone();
        self.scope_panel
            .update(cx, |scope, cx| scope.refresh(executable, cx));
        self.running = false;
        self.analysis_state = AnalysisState::NotIndexed;
        self.generation += 1;
        self.status = "Ready to index. Review Index scope, then choose Index.".into();
        cx.notify();
    }
    fn navigate(&mut self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let dock = self.dock.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let task = workspace.update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(path, Default::default(), window, cx)
                })?;
                let item = task.await?;
                dock.update(cx, |dock, cx| dock.reveal_source(cx))?;
                if let Some(editor) = item.downcast::<Editor>() {
                    editor.update_in(cx, |editor, window, cx| {
                        let point = editor.buffer().read(cx).snapshot(cx).clip_point(
                            language::Point::new(line.saturating_sub(1), 0),
                            language::Bias::Left,
                        );
                        editor.change_selections(
                            editor::SelectionEffects::scroll(editor::scroll::Autoscroll::center()),
                            window,
                            cx,
                            |s| s.select_ranges([point..point]),
                        );
                    })?;
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    this.status = error.to_string();
                    cx.notify();
                })
                .log_err();
            }
        })
        .detach();
    }
    fn scope(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.show_scope = !self.show_scope;
        cx.notify();
    }
    fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.follow = if id.is_some() {
            Follow::Pinned
        } else {
            Follow::Edits
        };
        self.selected = id;
        self.pending = true;
        self.generation += 1;
        cx.notify();
    }
    fn function_row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let symbol = self.symbols[index].clone();
        let palette = current_palette(cx);
        let selected = self.selected.as_ref() == Some(&symbol.id);
        div()
            .id(("code-function", index))
            .h(sp(56.))
            .px(sp(12.))
            .py(sp(8.))
            .cursor_pointer()
            .bg(if selected {
                palette.accent_soft
            } else {
                palette.surface
            })
            .border_b_1()
            .border_color(palette.border_faint)
            .on_click(cx.listener(move |this, _, _, cx| this.select(Some(symbol.id.clone()), cx)))
            .child(div().child(format!(
                "{}{}",
                if self.symbols[index].changed {
                    "● "
                } else {
                    ""
                },
                self.symbols[index].name
            )))
            .child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_dim)
                    .truncate()
                    .child(format!(
                        "{} · {}:{} · {} dependents",
                        self.symbols[index].kind.label(),
                        self.symbols[index].path,
                        self.symbols[index].start_line,
                        self.symbols[index].direct_dependents
                    )),
            )
            .into_any_element()
    }
}
impl EventEmitter<()> for CodeImpact {}
impl Focusable for CodeImpact {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for CodeImpact {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = current_palette(cx);
        let functions = cx.weak_entity();
        let presentation = &self.graph.read(cx).presentation;
        let selected = if self.follow == Follow::Edits {
            format!(
                "Blast radius · {} edited symbols",
                presentation.focus.seeds.len()
            )
        } else {
            presentation
                .focus
                .seeds
                .first()
                .and_then(|&i| presentation.scene.nodes.get(i as usize))
                .map(|node| {
                    format!(
                        "{} · {}:{}",
                        node.symbol.name, node.symbol.path, node.symbol.start_line
                    )
                })
                .unwrap_or_else(|| {
                    "Place the cursor inside a symbol to follow its connections".into()
                })
        };
        let counts = format!(
            "{} symbols · {} connections · {} files omitted",
            presentation.scene.nodes.len(),
            presentation.scene.edges.len(),
            self.coverage
                .as_ref()
                .map_or(0, |coverage| coverage.omitted_file_count),
        );
        let coverage = self.coverage.as_ref().map(|c| format!("Partial C/C++/Rust graph · {} unresolved · {} indirect · {} unexpanded macros · {} syntax errors · {} unsupported file changes", c.unresolved_calls, c.indirect_calls, c.unexpanded_macros, c.syntax_error_count, c.unsupported_change_count)).unwrap_or_else(|| "Local C/C++/Rust symbols and dependencies · configure roots and exclusions in Index scope".into());
        let review = self.report.as_ref().and_then(|report| match &report.data {
            AgentData::Impact { risk, .. } => Some(risk),
            _ => None,
        });
        let card = self.priority_card();
        let priority_color = match card.tone {
            PriorityTone::Neutral => palette.text,
            PriorityTone::Muted => palette.text_dim,
            PriorityTone::Warning => palette.warn,
            PriorityTone::Danger => palette.danger,
        };
        div().track_focus(&self.focus).flex().flex_col().size_full().bg(palette.well).text_color(palette.text).text_size(sp(12.))
            .child(div().flex().flex_wrap().items_center().gap(sp(4.)).p(sp(6.)).bg(palette.surface_2).border_b_1().border_color(palette.border)
                .child(control("code-follow-editor", "Follow editor").selected(self.follow == Follow::Editor).on_click(cx.listener(|this, _, _, cx| this.follow(Follow::Editor, cx))))
                .child(control("code-edits", "All edits").selected(self.follow == Follow::Edits).on_click(cx.listener(|this, _, _, cx| this.follow(Follow::Edits, cx))))
                .when(self.follow == Follow::Pinned, |row| row.child(div().text_color(palette.info).child("Pinned")))
                .child(div().flex_1())
                .child(control("code-functions-toggle", "Browse symbols").selected(self.show_functions).on_click(cx.listener(|this, _, _, cx| {this.show_functions = !this.show_functions; cx.notify();})))
                .child(control("code-agent-report", "Copy agent report").disabled(self.analysis_state != AnalysisState::Current || self.busy || self.pending || self.report_json.is_none()).on_click(cx.listener(|this, _, _, cx| { if let Some(report) = &this.report_json { cx.write_to_clipboard(ClipboardItem::new_string(report.to_string())); } })))
                .child(control("code-coverage", "Coverage and evidence gaps").selected(self.show_coverage).on_click(cx.listener(|this, _, _, cx| {this.show_coverage = !this.show_coverage; cx.notify();})))
                .child({
                    let view = cx.entity().downgrade();
                    control("code-service", "Indexer").disabled(self.busy).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                        let choose = view.clone();
                        let reset = view.clone();
                        menu.item(PopupMenuItem::new("Choose code service…").on_click(move |_, _, cx| {
                            choose.update(cx, |view, cx| view.choose_service(cx)).log_err();
                        })).item(PopupMenuItem::new("Use Toolkit automatically").on_click(move |_, _, cx| {
                            reset.update(cx, |view, cx| view.reset_service(cx)).log_err();
                        }))
                    })
                })
                .child(control("code-scope", "Choose folders to index").selected(self.show_scope).on_click(cx.listener(|this, _, window, cx| this.scope(window, cx))))
                .child(control("code-index", "Index").disabled(self.busy || !self.scope_panel.read(cx).can_index()).on_click(cx.listener(|this, _, _, cx| this.index(cx)))))
            .child(div().flex().flex_wrap().items_center().gap(sp(12.)).px(sp(12.)).py(sp(7.)).border_b_1().border_color(palette.border_faint)
                .child(div().flex_1().min_w_0()
                    .child(div().truncate().child(if self.analysis_state != AnalysisState::Current || !self.status.starts_with("Live") { self.status.clone() } else { selected }))
                    .child(div().text_size(sp(10.)).text_color(palette.text_dim).child(if self.busy { "Updating connections…".into() } else { counts })))
                .child(div().id("code-review-priority").debug_selector(|| "code-review-priority".into()).flex_shrink_0().border_l_2().border_color(priority_color).bg(palette.surface).px(sp(10.)).py(sp(4.))
                    .tooltip(ui::Tooltip::text(card.explanation.clone()))
                    .child(div().text_size(sp(10.)).text_color(palette.text_dim).child(card.caption))
                    .child(div().debug_selector(|| "code-priority-headline".into()).text_size(sp(17.)).font_weight(FontWeight::SEMIBOLD).text_color(priority_color).child(card.headline))
                    .child(div().debug_selector(|| "code-priority-detail".into()).text_size(sp(10.)).text_color(palette.text_dim).child(card.detail))
                    .when(!card.caveat.is_empty(), |card_view| card_view.child(
                        Button::new("code-priority-caveat").ghost().xsmall().text_size(sp(10.)).text_color(palette.text_dim).label(card.caveat).tooltip(card.explanation)
                            .on_click(cx.listener(|this, _, _, cx| {this.show_coverage = !this.show_coverage; cx.notify();}))))))
            .child(div().flex().flex_1().min_h_0()
                .when(self.show_functions, |body| body.child(div().flex().flex_col().w(sp(230.)).flex_shrink_0().bg(palette.surface).border_r_1().border_color(palette.border)
                    .child(div().flex().items_center().gap(sp(4.)).p(sp(8.)).child(div().flex_1().min_w_0().child(self.search.clone()))
                        .child({
                            let view = cx.entity().downgrade();
                            Button::new("code-symbol-kind").ghost().small().icon(IconName::SortAscending)
                                .label(self.symbol_kind.map_or("All", SymbolKind::label)).tooltip("Filter the symbol list by kind; connected graph paths remain visible")
                                .dropdown_menu(move |mut menu, _, _| {
                                    for kind in [None, Some(SymbolKind::Function), Some(SymbolKind::Method), Some(SymbolKind::Struct), Some(SymbolKind::Class), Some(SymbolKind::Union), Some(SymbolKind::Enum), Some(SymbolKind::EnumVariant), Some(SymbolKind::Typedef), Some(SymbolKind::TypeAlias), Some(SymbolKind::Trait), Some(SymbolKind::Module), Some(SymbolKind::Namespace), Some(SymbolKind::Constant), Some(SymbolKind::Static), Some(SymbolKind::Variable), Some(SymbolKind::Field), Some(SymbolKind::Macro)] {
                                        let view = view.clone();
                                        menu = menu.item(PopupMenuItem::new(kind.map_or("All symbols", SymbolKind::label)).on_click(move |_, _, cx| {
                                            view.update(cx, |this, cx| { this.symbol_kind = kind; this.offset = 0; this.pending = true; this.generation += 1; cx.notify(); }).log_err();
                                        }));
                                    }
                                    menu
                                })
                        }))
                    .child(uniform_list("code-functions", self.symbols.len(), move |range, _, cx| functions.update(cx, |this, cx| range.map(|index| this.function_row(index, cx)).collect::<Vec<_>>()).unwrap_or_default()).flex_1())
                    .child(div().flex().justify_between().p(sp(6.)).child(control("code-prev", "Previous").disabled(self.offset == 0).on_click(cx.listener(|this, _, _, cx| {this.offset = this.offset.saturating_sub(200); this.pending = true; this.generation += 1; cx.notify();})))
                        .child(div().child(format!("{} / {}", self.symbols.len(), self.total)))
                        .child(control("code-next", "Next").disabled(self.offset + self.symbols.len() >= self.total).on_click(cx.listener(|this, _, _, cx| {this.offset += 200; this.pending = true; this.generation += 1; cx.notify();}))))))
                .child(div().flex_1().min_w_0().child(
                    h_resizable("code-scope-split")
                        .child(resizable_panel().size_range(sp(180.)..Pixels::MAX).child(self.graph.clone()))
                        .child(resizable_panel().size(sp(330.)).size_range(sp(240.)..Pixels::MAX).visible(self.show_scope).child(self.scope_panel.clone())))))
            .child(div().flex().flex_wrap().gap(sp(12.)).px(sp(10.)).py(sp(6.)).border_t_1().border_color(palette.border).text_size(sp(10.))
                .child(div().text_color(palette.info).child("● Focus / edits"))
                .child(div().text_color(palette.warn).child("● Direct dependents"))
                .child(div().text_color(palette.syn_kw).child("● Upstream dependents"))
                .child(div().text_color(palette.ok).child("● Dependencies"))
                .child(div().text_color(palette.warn).child("⚠ Incomplete evidence")))
            .child(div().px(sp(10.)).pb(sp(6.)).text_size(sp(10.)).text_color(palette.text_dim)
                .child("Scoped C/C++/Rust graph · excluded code is not analyzed · impact beyond unresolved targets is unknown.")
                .when(self.show_coverage, |details| details.child(coverage)
                    .child("Review priority shows known dependent breadth. The agent report separately keeps a conservative overall priority, which may be UNKNOWN when coverage is incomplete.")
                    .child(self.priority_card().explanation)
                    .children(self.coverage.iter().map(|c| div().child(format!("{} call edges · {} reference edges · {} unresolved references · {} declarations omitted", c.candidate_calls, c.candidate_references, c.unresolved_references, c.omitted_symbols))))
                    .children(self.coverage.iter().flat_map(|coverage| coverage.omitted_files.iter()).take(20).map(|file| div().child(format!("Not indexed: {} · {}", file.path, file.reason))))
                    .when_some(review, |details, risk| details.child(risk.reasons.join(" · ")))
                    .child("Agents: bkpt-code mcp --root <project> --live reads this published editor snapshot, including unsaved code.")
                    .child("Excluded code may contain additional callers. Review Index scope to include it.")
                    .child("Static connections, not a runtime trace or safety rating.")))
    }
}

fn control(id: &'static str, label: impl Into<SharedString>) -> Button {
    let icon = match id {
        "code-follow-editor" => IconName::Eye,
        "code-edits" => IconName::Asterisk,
        "code-functions-toggle" => IconName::PanelLeft,
        "code-agent-report" => IconName::Copy,
        "code-coverage" => IconName::Info,
        "code-service" => IconName::Settings2,
        "code-scope" => IconName::FolderOpen,
        "code-index" => IconName::Redo,
        "code-prev" => IconName::ChevronLeft,
        _ => IconName::ChevronRight,
    };
    Button::new(id)
        .ghost()
        .small()
        .icon(icon)
        .tooltip(label.into())
        .when(id == "code-index", |button| button.label("Index"))
}

/// Whether bkpt-code reads files such as this one.
pub(crate) fn supports_code(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension,
                "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hxx" | "hh" | "C" | "H" | "rs"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{AnalysisState, PriorityTone, priority_card};
    use bkpt_protocol::code::{
        AgentData, AgentReport, AnalysisIdentity, CallBoundary, Coverage, Direction, FocusTarget,
        ImpactSummary, ReviewPriority, RiskAssessment, Symbol, SymbolDetails, SymbolKind,
    };

    fn report(priority: ReviewPriority, direct: usize, transitive: usize) -> AgentReport {
        AgentReport {
            identity: AnalysisIdentity {
                report_version: 3,
                workspace: String::new(),
                scope_id: String::new(),
                snapshot_id: String::new(),
                baseline_id: String::new(),
                revision: 1,
                source: String::new(),
                languages: Default::default(),
            },
            coverage: Coverage::default(),
            baseline_coverage: Coverage::default(),
            partial: true,
            truncated: false,
            warnings: vec![],
            data: AgentData::Impact {
                summary: ImpactSummary {
                    relations: Default::default(),
                    seeds: 1,
                    direct,
                    transitive,
                    modules: 1,
                    changed_functions: 0,
                    unsupported_files: 0,
                },
                risk: RiskAssessment {
                    priority: ReviewPriority::Unknown,
                    observed_priority: priority,
                    policy: String::new(),
                    reasons: vec![],
                    confidence: "partial_syntax_evidence".into(),
                    safety_claim: false,
                },
                direction: Direction::Upstream,
                seeds: vec![SymbolDetails {
                    symbol: Symbol {
                        id: "envelope_track".into(),
                        name: "envelope_track".into(),
                        kind: SymbolKind::Function,
                        path: "Core/Src/main.c".into(),
                        start_line: 85,
                        end_line: 94,
                        direct_callers: direct,
                        direct_dependents: direct,
                        changed: false,
                    },
                    source_incomplete: false,
                    language: "c".into(),
                    source_hash: String::new(),
                    snapshot: "current".into(),
                    boundary: CallBoundary::default(),
                    unexpanded_macros: 0,
                }],
                seeds_next_offset: None,
                affected: vec![],
                affected_total: (direct + transitive) * 2,
                affected_unique_total: direct + transitive,
                next_offset: None,
                modules: vec![],
                modules_next_offset: None,
                paths: vec![],
                paths_truncated: false,
                frontier: 0,
            },
        }
    }

    fn target() -> FocusTarget {
        FocusTarget::Location {
            path: "Core/Src/main.c".into(),
            line: 88,
        }
    }

    #[test]
    fn known_dependents_stay_prominent_despite_global_and_seed_gaps() {
        let mut report = report(ReviewPriority::Low, 1, 1);
        report.coverage.syntax_errors.push("Core/Src/main.c".into());
        report.coverage.syntax_error_count = 132;
        report.coverage.unresolved_references = 26_224;
        report.coverage.omitted_file_count = 1;
        if let AgentData::Impact {
            seeds,
            affected_unique_total,
            summary,
            ..
        } = &mut report.data
        {
            seeds[0].source_incomplete = true;
            assert_eq!(*affected_unique_total, summary.direct + summary.transitive);
        }
        let card = priority_card(Some(&report), AnalysisState::Current, &target());
        assert_eq!(card.headline, "Low · 2 dependents");
        assert_eq!(card.detail, "1 direct · 1 indirect · 1 folder");
        assert_eq!(card.tone, PriorityTone::Neutral);
        assert!(card.caveat.contains("parse warnings"));
        assert!(card.explanation.contains("Core/Src/main.c"));
        assert!(!card.headline.contains("Unknown"));
        if let AgentData::Impact { risk, .. } = &report.data {
            assert!(matches!(risk.priority, ReviewPriority::Unknown));
        }
    }

    #[test]
    fn global_gaps_and_pagination_do_not_masquerade_as_local_failures() {
        let mut report = report(ReviewPriority::High, 20, 100);
        report.truncated = true;
        report.coverage.syntax_error_count = 40;
        report.baseline_coverage.unresolved_calls = 500;
        let card = priority_card(Some(&report), AnalysisState::Current, &target());
        assert_eq!(card.headline, "High · 120 dependents");
        assert_eq!(card.tone, PriorityTone::Danger);
        assert_eq!(card.caveat, "Within indexed scope");
        if let AgentData::Impact { frontier, .. } = &mut report.data {
            *frontier = 3;
        }
        let card = priority_card(Some(&report), AnalysisState::Current, &target());
        assert_eq!(card.headline, "High · 120+ dependents");
        assert!(card.caveat.contains("Depth limit"));
    }

    #[test]
    fn zero_is_not_a_low_risk_claim_and_project_rule_is_preserved() {
        let zero = report(ReviewPriority::Low, 0, 0);
        let card = priority_card(Some(&zero), AnalysisState::Current, &target());
        assert_eq!(card.headline, "No dependents found");
        assert!(card.caveat.contains("callers may be missing"));
        let critical = report(ReviewPriority::Critical, 0, 0);
        let card = priority_card(Some(&critical), AnalysisState::Current, &target());
        assert_eq!(card.headline, "Critical · project rule");
        assert_eq!(card.tone, PriorityTone::Danger);
        assert!(!card.explanation.contains("does not establish low risk"));
    }

    #[test]
    fn stopped_indexing_and_failed_states_do_not_present_retained_scores_as_current() {
        let report = report(ReviewPriority::High, 30, 120);
        for (state, expected) in [
            (AnalysisState::NotIndexed, "Not indexed"),
            (AnalysisState::Indexing, "Indexing…"),
            (AnalysisState::Stale, "Stale result"),
            (AnalysisState::Failed, "Analysis failed"),
        ] {
            let card = priority_card(Some(&report), state, &target());
            assert_eq!(card.headline, expected);
            assert_eq!(card.tone, PriorityTone::Muted);
            assert!(!card.detail.contains("dependents"));
        }
    }

    #[test]
    fn refreshing_keeps_same_target_dimmed_but_never_reuses_another_selections_score() {
        let report = report(ReviewPriority::Low, 1, 1);
        let card = priority_card(Some(&report), AnalysisState::Refreshing, &target());
        assert_eq!(card.headline, "Low · 2 dependents");
        assert_eq!(card.caption, "Previous review priority");
        assert_eq!(card.tone, PriorityTone::Muted);
        assert!(card.caveat.contains("Refreshing"));
        for target in [
            FocusTarget::None,
            FocusTarget::Edits,
            FocusTarget::Symbol {
                id: "different".into(),
            },
            FocusTarget::Location {
                path: "Core/Src/main.c".into(),
                line: 136,
            },
        ] {
            let card = priority_card(Some(&report), AnalysisState::Refreshing, &target);
            assert_eq!(card.headline, "Refreshing…");
        }
    }

    #[test]
    fn empty_selection_and_paginated_source_diagnostics_remain_honest() {
        let mut report = report(ReviewPriority::Low, 1, 0);
        if let AgentData::Impact { seeds, .. } = &mut report.data {
            seeds[0].source_incomplete = true;
        }
        let card = priority_card(Some(&report), AnalysisState::Current, &target());
        assert_eq!(card.headline, "Low · 1 dependent");
        assert!(card.caveat.contains("partially indexed"));
        if let AgentData::Impact { summary, seeds, .. } = &mut report.data {
            summary.seeds = 0;
            seeds.clear();
        }
        assert_eq!(
            priority_card(Some(&report), AnalysisState::Current, &FocusTarget::Edits).headline,
            "No edited symbols"
        );
        assert_eq!(
            priority_card(Some(&report), AnalysisState::Current, &FocusTarget::None).headline,
            "No symbol selected"
        );
    }

    #[test]
    fn changing_from_all_edits_does_not_relabel_an_aggregate_as_one_symbols_score() {
        let mut report = report(ReviewPriority::High, 20, 100);
        if let AgentData::Impact {
            summary,
            seeds_next_offset,
            ..
        } = &mut report.data
        {
            summary.seeds = 60;
            *seeds_next_offset = Some(50);
        }
        let card = priority_card(Some(&report), AnalysisState::Refreshing, &target());
        assert_eq!(card.headline, "Refreshing…");
        let card = priority_card(Some(&report), AnalysisState::Current, &FocusTarget::Edits);
        assert_eq!(card.headline, "High · 120 dependents");
        assert_eq!(card.caveat, "Some source details unavailable");
    }
}
