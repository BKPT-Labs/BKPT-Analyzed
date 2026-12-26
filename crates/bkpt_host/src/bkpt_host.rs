// SPDX-License-Identifier: GPL-3.0-or-later

use bkpt_debug_ui::{
    ConfigurationState, DebugEvent, DebugWorkspace, PanelKind, SourceRequest,
    native_source::Document,
};
use bkpt_toolkit_client::configuration::{load_workspace, save_setup_if_current};
use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{prelude::*, *};
use gpui_component::Root;
use std::{collections::HashMap, path::PathBuf};
use util::ResultExt;
use workspace::Workspace;

mod agent_bridge;
mod bench_engine;
mod bench_runtime;
mod bench_schedule;
mod instruments_view;
mod code_impact;
mod code_scope;
mod code_impact_graph;
mod capability_graph;
mod radial;
mod system_graph;
pub mod firmware;
mod firmware_agent;
#[cfg(debug_assertions)]
mod performance;
mod preferences;
mod new_project;
mod viewalyzer_capture;
mod viewalyzer_stream;
mod theme_bridge;
mod build_view;
mod setup_agent;
pub use setup_agent::{AgentSetupRequest, ApproveSetup, SetupApproval, agent_setup};
mod views_agent;
pub use bkpt_debug_ui::CorePresentation;
pub use views_agent::{
    AgentViewAlyzerAction, AgentViewsAction, CheckedFile, TraceQuery, LOG_TAIL_DEFAULT, LOG_TAIL_LIMIT, agent_recording_selection, agent_viewalyzer,
    agent_viewalyzer_file, agent_views,
};

/// Dispatch before GUI initialization; ordinary launches never enter worker mode.
pub fn run_build_worker_if_invoked() {
    bkpt_build::execution::dispatch_worker_mode();
}

pub fn bind_widget_keys(cx: &mut App) {
    gpui_component::bind_keys(cx);
}

#[cfg(feature = "automation")]
mod automation;
#[cfg(feature = "automation")]
pub use automation::start_automation_if_requested;

actions!(
    bkpt,
    [
        /// Opens the existing Studio Targets view.
        OpenSetup,
        /// Create a firmware project in a new folder with a local CLI or pack template.
        NewEmbeddedProject,
        /// Enlarge Studio's workbench without changing saved font sizes.
        ZoomIn,
        /// Shrink Studio's workbench without changing saved font sizes.
        ZoomOut,
        /// Restore the workbench scale, preserving independent font adjustments.
        ResetZoom,
        /// Opens the BKPT tiling debugger workspace.
        OpenDebugger,
        /// Starts the configured session, or continues the selected core.
        Continue,
        /// Attaches to existing firmware and leaves it running.
        Attach,
        /// Attaches without reset and pauses for inspection.
        AttachHalted,
        /// Pauses the selected core.
        Pause,
        StepOver,
        StepInto,
        StepOut,
        StepInstruction,
        /// Disconnects using the configured target cleanup policy.
        Stop,
        /// Shows source beside disassembly with animated function bands.
        ToggleDisassembly
    ]
);

#[cfg(debug_assertions)]
actions!(bkpt, [
    /// Shows frame, input, symbol and trace performance diagnostics.
    TogglePerformance, ResetPerformance, CopyPerformance
]);

#[derive(Default)]
struct Hosts(HashMap<EntityId, WeakEntity<BkptHost>>);
impl Global for Hosts {}

/// Runs the same saved-project operations used by Setup and the Build toolbar.
pub fn agent_setup_build(
    project: EntityId, root: &std::path::Path, configuration: &str,
    directories: &std::collections::BTreeMap<String, String>, build: Option<bool>, for_debug: bool, cx: &mut App,
) -> anyhow::Result<(Task<anyhow::Result<String>>, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>)> {
    let mut owners = cx.global::<Hosts>().0.values().filter_map(WeakEntity::upgrade)
        .filter(|host| host.read(cx).project.entity_id() == project && host.read(cx).project_root.as_deref()
            .is_some_and(|owner| build_view::same_setup_path(owner, root)));
    let host = owners.next().ok_or_else(|| anyhow::anyhow!("Open Setup for this project folder first"))?;
    anyhow::ensure!(owners.next().is_none(), "Several Studio windows own this project folder");
    let builds = host.read(cx).builds.clone();
    let window = host.read(cx).window;
    let debugger = host.read(cx).debugger.downgrade();
    let (work, cancel) = window.update(cx, |_, window, cx| builds.update(cx, |view, cx| {
        view.agent_operation(root, configuration, directories, build, window, cx)
    }))??;
    if !for_debug {
        return Ok((work, cancel));
    }
    // Setup shows the prepared build only once the build succeeded and was handed over.
    let work = cx.spawn(async move |cx| {
        let report = work.await?;
        if let Err(error) = debugger.update(cx, |view, cx| {
            view.agent_updated_views(&[PanelKind::Targets], "setup prepare", Some(PanelKind::Targets), cx)
        }) {
            log::debug!("Setup closed before the prepared build was shown: {error}");
        }
        Ok(report)
    });
    Ok((work, cancel))
}

/// Runs the toolbar's Flash for the agent through the same plan checks and
/// programmer worker. The owner chose to skip the human preview dialog here.
/// Refusals are plain messages; a programmer failure is a JSON report.
/// `permitted` sees the resolved plan immediately before the programmer
/// starts, so a rule matches the profile and probe that would really run.
pub fn agent_flash(
    project: EntityId, profile: Option<String>,
    permitted: Box<dyn Fn(&bkpt_debug_runtime::flash::FlashPlan, &App) -> Result<(), String>>,
    cx: &mut App,
) -> Result<Task<Result<String, String>>, String> {
    let mut owners = cx.global::<Hosts>().0.values().filter_map(WeakEntity::upgrade)
        .filter(|host| host.read(cx).project.entity_id() == project);
    let host = owners.next().ok_or("Open BKPT views for this project first")?;
    if owners.next().is_some() {
        return Err("Several Studio windows own this project; close the extra window before flashing".into());
    }
    let (debugger, builds, window, root) = {
        let host = host.read(cx);
        (host.debugger.clone(), host.builds.clone(), host.window, host.project_root.clone())
    };
    // Build's owner guard comes before the settings files or the probe are touched.
    if let Some(root) = &root {
        builds.update(cx, |view, cx| view.ensure_agent_owner(root, cx)).map_err(|error| format!("{error:#}"))?;
    }
    Ok(cx.spawn(async move |cx| {
        // Settings the agent wrote to disk reach the debugger through Setup's Reload.
        if let Some(root) = &root {
            setup_agent::sync_with_disk(&debugger.downgrade(), &builds.downgrade(), root, cx).await?;
        }
        let plan = cx.update(|cx| debugger.read(cx).agent_flash_plan(profile.as_deref()))
            .map_err(setup_agent::flash_refusal)?;
        let images = plan.images.clone();
        let missing = cx.background_spawn(async move {
            images.into_iter().find(|image| !image.path.is_file())
        }).await;
        if let Some(image) = missing {
            return Err(format!("The firmware file for {}/{} is missing: {}. Build it first",
                image.target.core_role.0, image.target.image_id.0, image.path.display()));
        }
        let (plan, outcome) = window.update(cx, |_, window, cx| -> Result<_, String> {
            let current = debugger.read(cx).agent_flash_plan(profile.as_deref())?;
            if current != plan {
                return Err("Firmware or probe selection changed. Run flash again".into());
            }
            permitted(&current, cx)?;
            debugger.update(cx, |view, cx| {
                view.agent_updated_views(&[PanelKind::Targets], "flash", Some(PanelKind::Targets), cx)
            });
            let outcome = builds.update(cx, |view, cx| view.flash(current.clone(), window, cx))
                .map_err(|error| format!("{error:#}"))?;
            debugger.update(cx, |view, cx| view.remember_flash(&current, None, cx));
            Ok((current, outcome))
        }).map_err(|error| format!("{error:#}"))??;
        let failure = outcome.await.map_err(|_| "Studio closed before the flash command finished")?;
        let mut report = flash_receipt(&plan, failure.is_none());
        let Some((error, output_tail)) = failure else {
            return Ok(report.to_string());
        };
        if let Some(fields) = report.as_object_mut() {
            fields.insert("error".into(), error.into());
            fields.insert("output_tail".into(), output_tail.into());
        }
        Err(report.to_string())
    }))
}

const RECEIPT_ARGUMENTS: usize = 32;
const RECEIPT_ARGUMENT_BYTES: usize = 4096;
const RECEIPT_IMAGES: usize = 16;

/// The flash reply, bounded however large the configured command is: at
/// most 32 arguments in 4 KiB and 16 images, with the totals and whether
/// each list was cut.
fn flash_receipt(plan: &bkpt_debug_runtime::flash::FlashPlan, flashed: bool) -> serde_json::Value {
    let mut bytes = 0;
    let arguments: Vec<&String> = plan
        .arguments
        .iter()
        .take(RECEIPT_ARGUMENTS)
        .take_while(|argument| {
            bytes += argument.len();
            bytes <= RECEIPT_ARGUMENT_BYTES
        })
        .collect();
    let images: Vec<serde_json::Value> = plan
        .images
        .iter()
        .take(RECEIPT_IMAGES)
        .map(|image| serde_json::to_value(image).unwrap_or(serde_json::Value::Null))
        .collect();
    serde_json::json!({
        "outcome": if flashed { "flashed" } else { "failed" },
        "profile": plan.profile.name, "executable": plan.executable,
        "arguments": arguments,
        "arguments_total": plan.arguments.len(),
        "arguments_truncated": arguments.len() < plan.arguments.len(),
        "probe": {"kind": plan.kind, "serial": plan.serial},
        "images": images,
        "images_total": plan.images.len(),
        "images_truncated": images.len() < plan.images.len(),
    })
}

/// The project-scoped owners a Studio workspace creates on first use: the
/// System Graph document and the bench, which lives without any panel open.
/// Every window on one project shares them, so one bench session holds the
/// project's instruments.
struct ProjectOwners {
    project: Entity<project::Project>,
    /// The workspaces of the project's windows. The bench charts and reveals
    /// in a live one; a closed window is skipped.
    debuggers: bench_runtime::Debuggers,
    /// The project folder the debugger selected, for the bench engine's Toolkit.
    root: std::cell::RefCell<Option<std::path::PathBuf>>,
    capture: std::cell::OnceCell<Entity<viewalyzer_capture::CaptureSources>>,
    system_graph: std::cell::OnceCell<Entity<system_graph::SystemGraphView>>,
    /// The System Graph page: the graph with its chat beside it.
    chat_panel: std::cell::OnceCell<Entity<system_graph::chat_panel::ChatPanel>>,
    bench: std::cell::OnceCell<Entity<bench_runtime::BenchRuntime>>,
    /// The Instruments file of the selected project folder. Its owner is
    /// shared by every window and project that resolves to the same file.
    instruments: std::cell::RefCell<Option<Entity<instruments_view::InstrumentsPreferences>>>,
    /// The Instruments panels of the project's windows, moved to another
    /// file when the project folder changes.
    instrument_views: std::cell::RefCell<Vec<WeakEntity<instruments_view::InstrumentsView>>>,
    /// The external agent badges, kept for a System Graph page created later.
    external_chats: std::cell::RefCell<Vec<ExternalAgentChat>>,
}

/// The key of the per-project settings files, from the project folder.
fn project_state_key(root: &Option<PathBuf>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hasher);
    hasher.finish()
}

/// The owners of each open project, by project identity.
#[derive(Default)]
struct ProjectOwnerRegistry(HashMap<EntityId, std::rc::Weak<ProjectOwners>>);
impl Global for ProjectOwnerRegistry {}

/// The owners kept for `key`, or new ones from `create`, which are then kept.
fn shared_owners<T>(
    registry: &mut HashMap<EntityId, std::rc::Weak<T>>,
    key: EntityId,
    create: impl FnOnce() -> T,
) -> std::rc::Rc<T> {
    registry.retain(|_, kept| kept.strong_count() > 0);
    if let Some(kept) = registry.get(&key).and_then(std::rc::Weak::upgrade) {
        return kept;
    }
    let owners = std::rc::Rc::new(create());
    registry.insert(key, std::rc::Rc::downgrade(&owners));
    owners
}

impl ProjectOwners {
    fn bench(&self, cx: &mut App) -> Entity<bench_runtime::BenchRuntime> {
        if let Some(bench) = self.bench.get() {
            return bench.clone();
        }
        // The bench engine uses the Toolkit the debugger would use for this
        // project: the folder it selected, else the first one.
        let root = self.root.borrow().clone().or_else(|| {
            self.project
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        });
        let bench = cx.new(|cx| {
            let mut bench = bench_runtime::BenchRuntime::new(self.debuggers.clone(), cx);
            bench.set_root(root);
            bench
        });
        let bench = self.bench.get_or_init(|| bench).clone();
        let instruments = self.instruments.borrow().clone();
        if let Some(preferences) = instruments {
            preferences.update(cx, |preferences, cx| preferences.attach(&bench, cx));
        }
        bench
    }

    fn system_graph(&self, cx: &mut App) -> Entity<system_graph::SystemGraphView> {
        if let Some(view) = self.system_graph.get() {
            return view.clone();
        }
        let bench = self.bench(cx);
        let view = cx.new(|cx| system_graph::SystemGraphView::new(self.project.clone(), bench.clone(), cx));
        // The bench asks the document where its leads are; it never owns it.
        let graph = view.downgrade();
        bench.update(cx, |bench, cx| {
            bench.attach_graph(Box::new(graph));
            bench.observe_graph(&view, cx);
        });
        let page = cx.new(|_| system_graph::chat_panel::ChatPanel::new(view.clone(), self.debuggers.clone()));
        let external = self.external_chats.borrow().clone();
        if !external.is_empty() {
            page.update(cx, |page, cx| page.set_external_chats(external, cx));
        }
        self.chat_panel.get_or_init(|| page);
        self.system_graph.get_or_init(|| view).clone()
    }

    /// The page the System Graph panel shows: the graph and its chat.
    fn system_graph_page(&self, cx: &mut App) -> Option<Entity<system_graph::chat_panel::ChatPanel>> {
        self.system_graph(cx);
        self.chat_panel.get().cloned()
    }

    /// The debugger selected another project folder. Its Instruments file
    /// is read now, before anything can edit it or start a watch.
    fn select_root(&self, root: Option<std::path::PathBuf>, settings: Option<&std::path::Path>, cx: &mut App) {
        *self.root.borrow_mut() = root.clone();
        if let Some(capture) = self.capture.get() { capture.update(cx, |c,cx| c.set_root(root.clone(),cx)); }
        let file = settings
            .and_then(std::path::Path::parent)
            .filter(|_| root.is_some())
            .map(|folder| folder.join(format!("instruments-{:016x}.json", project_state_key(&root))));
        if let Some(bench) = self.bench.get().cloned() {
            bench.update(cx, |bench, _| bench.set_root(root));
        }
        let preferences = match file {
            Some(file) => instruments_view::InstrumentsPreferences::for_file(file, cx),
            None => cx.new(|_| instruments_view::InstrumentsPreferences::unsaved()),
        };
        self.bind_instruments(preferences, cx);
    }

    fn bind_instruments(&self, preferences: Entity<instruments_view::InstrumentsPreferences>, cx: &mut App) {
        let previous = self.instruments.borrow().clone();
        if previous.as_ref() == Some(&preferences) {
            return;
        }
        if let Some(bench) = self.bench.get().cloned() {
            if let Some(previous) = previous {
                previous.update(cx, |previous, _| previous.detach(bench.entity_id()));
            }
            preferences.update(cx, |preferences, cx| preferences.attach(&bench, cx));
        }
        *self.instruments.borrow_mut() = Some(preferences.clone());
        let views: Vec<_> = self.instrument_views.borrow().iter().filter_map(WeakEntity::upgrade).collect();
        for view in views {
            view.update(cx, |view, cx| view.set_preferences(preferences.clone(), cx));
        }
    }

    fn instrument_preferences(&self, cx: &mut App) -> Entity<instruments_view::InstrumentsPreferences> {
        let bound = self.instruments.borrow().clone();
        if let Some(preferences) = bound {
            return preferences;
        }
        let preferences = cx.new(|_| instruments_view::InstrumentsPreferences::unsaved());
        self.bind_instruments(preferences.clone(), cx);
        preferences
    }

    fn instruments(
        &self,
        panel: &std::cell::OnceCell<Entity<instruments_view::InstrumentsView>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<instruments_view::InstrumentsView> {
        if let Some(view) = panel.get() {
            return view.clone();
        }
        let bench = self.bench(cx);
        let graph = self.system_graph(cx);
        let preferences = self.instrument_preferences(cx);
        let view = cx.new(|cx| instruments_view::InstrumentsView::new(bench, graph, preferences, window, cx));
        let mut views = self.instrument_views.borrow_mut();
        views.retain(|kept| kept.upgrade().is_some());
        views.push(view.downgrade());
        drop(views);
        panel.get_or_init(|| view).clone()
    }
}

/// A window of the project no longer shows Instruments or Traces, or was
/// closed. The watches stop unless another window of the project, apart
/// from `skip`, still shows one of them.
fn bench_views_gone(owners: &std::rc::Rc<ProjectOwners>, skip: Option<EntityId>, cx: &mut App) {
    if !any_window(owners, skip, DebugWorkspace::bench_views_shown, cx) && let Some(bench) = owners.bench.get().cloned() {
        bench.update(cx, |bench, cx| bench.views_closed(cx));
    }
}

/// A window of the project no longer has System Graph open, or was closed.
/// The code index ends unless another window, apart from `skip`, has it open.
fn graph_view_gone(owners: &std::rc::Rc<ProjectOwners>, skip: Option<EntityId>, cx: &mut App) {
    let open = |debugger: &DebugWorkspace| debugger.panel_is_open(PanelKind::CapabilityGraph);
    if !any_window(owners, skip, open, cx) && let Some(graph) = owners.system_graph.get().cloned() {
        graph.update(cx, |graph, _| graph.stop_code());
    }
}

/// Whether a window of the project, apart from `skip`, shows it.
fn any_window(owners: &std::rc::Rc<ProjectOwners>, skip: Option<EntityId>, shows: impl Fn(&DebugWorkspace) -> bool, cx: &App) -> bool {
    cx.global::<Hosts>()
        .0
        .values()
        .filter_map(WeakEntity::upgrade)
        .filter(|host| Some(host.entity_id()) != skip)
        .any(|host| {
            let host = host.read(cx);
            std::rc::Rc::ptr_eq(&host.owners, owners) && shows(host.debugger.read(cx))
        })
}

fn owners_for_project(project: EntityId, cx: &App) -> anyhow::Result<std::rc::Rc<ProjectOwners>> {
    cx.try_global::<ProjectOwnerRegistry>()
        .and_then(|registry| registry.0.get(&project))
        .and_then(std::rc::Weak::upgrade)
        .ok_or_else(|| anyhow::anyhow!("Open BKPT views for this project"))
}

fn system_graph_for_project(project: EntityId, cx: &mut App) -> anyhow::Result<Entity<system_graph::SystemGraphView>> {
    Ok(owners_for_project(project, cx)?.system_graph(cx))
}


/// One bench action an agent conversation asks for. Instruments, channels
/// and quantities are the ids discovery reported.
pub enum AgentBenchAction {
    Discover,
    Measure { instrument: String, channel: String, quantity: String },
    /// A watch, drawn in Traces as `chart` when one is given.
    WatchStart { instrument: String, channel: String, quantity: String, chart: Option<ChartType> },
    WatchStop { instrument: String, channel: String, quantity: String },
    Release { instrument: String },
    /// How Traces draws the series of a reading it holds already: its chart
    /// type, the Traces window in seconds, or both.
    Chart {
        instrument: String,
        channel: String,
        quantity: String,
        chart: Option<ChartType>,
        window_seconds: Option<i64>,
    },
    /// A test point the engineer stated in `statement`, recorded with it.
    TestPointAdd { place: StatedPlace, statement: String, consent: RecordingConsent },
    /// A channel the engineer stated in `statement` is on a test point,
    /// recorded with it. Test points are the ids status lists.
    Assign {
        instrument: String,
        channel: String,
        test_point: String,
        reference: Option<String>,
        statement: String,
        consent: RecordingConsent,
    },
}

pub use system_graph::test_points::{RecordingConsent, RecordingQuestion, ShownRecording, StatedPlace};
pub use bkpt_debug_ui::{ChartType, TRACE_WINDOW_SECONDS};

/// A chart type by the name its menu shows, in any case.
pub fn chart_type(name: &str) -> Result<ChartType, String> {
    ChartType::from_name(name.trim()).ok_or_else(|| {
        let names: Vec<String> = ChartType::ALL.into_iter().map(ChartType::name).collect();
        format!("chart must be one of {}", names.join(", "))
    })
}

/// One of the Traces view's window choices, in seconds.
pub fn trace_window(seconds: u64) -> Result<i64, String> {
    i64::try_from(seconds)
        .ok()
        .filter(|seconds| TRACE_WINDOW_SECONDS.contains(seconds))
        .ok_or_else(trace_window_refusal)
}

pub(crate) fn trace_window_refusal() -> String {
    let choices: Vec<String> = TRACE_WINDOW_SECONDS.iter().map(i64::to_string).collect();
    format!("window_seconds must be one of {}, the Traces view's windows", choices.join(", "))
}

/// The longest engineer statement a recording keeps.
pub const STATEMENT_LIMIT: usize = 500;
/// The longest test point label the view file keeps.
pub const LABEL_LIMIT: usize = 128;

/// The engineer's words as a recording keeps them: 1 to 500 bytes, no
/// control characters apart from line breaks.
pub fn check_statement(text: &str) -> Result<(), String> {
    if text.trim().is_empty()
        || text.len() > STATEMENT_LIMIT
        || text.chars().any(|character| character.is_control() && character != '\n')
    {
        return Err(format!("engineer_statement must be 1 to {STATEMENT_LIMIT} bytes of the engineer's own words"));
    }
    Ok(())
}

/// A typed test point label: 1 to 128 bytes of plain text.
pub fn check_label(text: &str) -> Result<(), String> {
    if text.trim().is_empty() || text.len() > LABEL_LIMIT || text.chars().any(char::is_control) {
        return Err(format!("label must be 1 to {LABEL_LIMIT} bytes of plain text"));
    }
    Ok(())
}

/// Every entry that records a hookup, the tool and the automation hook,
/// passes this one check.
fn check_recording(action: &AgentBenchAction) -> Result<(), String> {
    match action {
        AgentBenchAction::TestPointAdd { place, statement, .. } => {
            check_statement(statement)?;
            if let StatedPlace::Label(label) = place {
                check_label(label)?;
            }
            Ok(())
        }
        AgentBenchAction::Assign { statement, .. } => check_statement(statement),
        _ => Ok(()),
    }
}

/// What the engineer is asked before a bench action records a hookup they
/// stated, with the document and edit it shows. A hookup recorded already
/// asks nothing but is bound to the document it was found in; `None` for
/// an action that records nothing. Refuses what the action would refuse.
pub fn agent_bench_question(project: EntityId, action: &AgentBenchAction, cx: &mut App) -> Result<Option<RecordingQuestion>, String> {
    let owners = owners_for_project(project, cx).map_err(|error| error.to_string())?;
    bench_question_of(&owners, action, cx)
}

fn bench_question_of(owners: &ProjectOwners, action: &AgentBenchAction, cx: &mut App) -> Result<Option<RecordingQuestion>, String> {
    check_recording(action)?;
    let statement = match action {
        AgentBenchAction::TestPointAdd { statement, .. } | AgentBenchAction::Assign { statement, .. } => statement,
        _ => return Ok(None),
    };
    match stated_edit_of(owners, action, cx)? {
        Some(system_graph::test_points::StatedEdit::Ask { subject, op }) => {
            let document = owners.system_graph(cx).read(cx).document_session();
            Ok(Some(RecordingQuestion {
                text: Some(format!("Record {subject}? You said: \"{statement}\"")),
                shown: ShownRecording::of(document, op),
            }))
        }
        // Nothing to ask, but the answer may come only from this document.
        Some(system_graph::test_points::StatedEdit::Recorded(_)) => {
            let document = owners.system_graph(cx).read(cx).document_session();
            Ok(Some(RecordingQuestion { text: None, shown: ShownRecording::recorded_in(document) }))
        }
        None => Ok(None),
    }
}

/// A recording action checked against the project's graph and bench, the
/// same instruments and test points Instruments lists.
fn stated_edit_of(
    owners: &ProjectOwners,
    action: &AgentBenchAction,
    cx: &mut App,
) -> Result<Option<system_graph::test_points::StatedEdit>, String> {
    match action {
        AgentBenchAction::TestPointAdd { place, statement, .. } => owners
            .system_graph(cx)
            .read(cx)
            .plan_stated_test_point(place.clone(), statement.clone())
            .map(Some),
        AgentBenchAction::Assign { instrument, channel, test_point, reference, statement, .. } => {
            let graph = owners.system_graph(cx);
            let bench = owners.bench(cx);
            let remembered = graph.read(cx).remembered_instruments();
            let listed = instruments_view::listed_instrument(bench.read(cx).state().devices(), &remembered, instrument)
                .ok_or_else(|| {
                    format!("No instrument {instrument} is on the bench or remembered with this graph. Run discover and use the instrument ids bkpt_bench status reports.")
                })?;
            graph
                .read(cx)
                .plan_stated_assignment(listed, channel.clone(), test_point.clone(), reference.clone(), statement.clone())
                .map(Some)
        }
        _ => Ok(None),
    }
}

/// The bench as an agent reads it: a page of instruments with their channels,
/// which test point each channel is on, the watches and who started them,
/// the newest values and the last readings.
pub fn agent_bench_status(
    project: EntityId,
    conversation: &str,
    offset: usize,
    limit: usize,
    cx: &mut App,
) -> Result<serde_json::Value, String> {
    let owners = owners_for_project(project, cx).map_err(|error| error.to_string())?;
    bench_status_of(&owners, conversation, offset, limit, cx)
}

fn bench_status_of(
    owners: &ProjectOwners,
    conversation: &str,
    offset: usize,
    limit: usize,
    cx: &mut App,
) -> Result<serde_json::Value, String> {
    let bench = owners.bench(cx);
    let graph = owners.system_graph(cx);
    let (mut rows, total, overview) = bench.read(cx).agent_status(conversation, offset, limit);
    let devices = bench.read(cx).state().devices();
    let online = |id: &str| devices.iter().any(|device| device.id == id);
    let overlay = graph.read(cx).bench_overlay_status(&online, offset, limit);
    let graph = graph.read(cx);
    let points = graph.test_point_rows();
    for row in &mut rows {
        let instrument = row["id"].as_str().unwrap_or_default().to_owned();
        if let Some(channels) = row["channels"].as_array_mut() {
            for channel in channels {
                let id = channel["id"].as_str().unwrap_or_default().to_owned();
                let describe = |assigned: Option<(String, String)>| {
                    assigned.map(|(point, label)| {
                        let location = points
                            .iter()
                            .find(|row| row.id == point)
                            .map(|row| row.location.clone());
                        serde_json::json!({"id": point, "label": label, "location": location})
                    })
                };
                channel["test_point"] = serde_json::json!(describe(graph.assigned_test_point(&instrument, &id)));
                channel["reference"] = serde_json::json!(describe(graph.assigned_reference(&instrument, &id)));
            }
        }
    }
    let mut result = overview;
    for key in ["loading", "test_points", "assignments", "remembered_instruments"] {
        result[key] = overlay[key].clone();
    }
    result["traces"] = bench.read(cx).traces_status(offset, limit, cx);
    let mut result = system_graph::query::page(result, rows, total, offset).map_err(|error| format!("{error:#}"))?;
    result["next_offset"] = serde_json::json!(bench_next_offset(&result, offset, limit));
    Ok(result)
}

/// Every collection of a status page shares one offset, so the next page
/// is needed while any of them, not only the instruments, has more.
fn bench_next_offset(page: &serde_json::Value, offset: usize, limit: usize) -> Option<usize> {
    let largest = ["test_points", "assignments", "remembered_instruments", "traces"]
        .iter()
        .filter_map(|key| page[*key]["total"].as_u64())
        .chain(page["total"].as_u64())
        .max()
        .unwrap_or(0);
    offset.checked_add(limit).filter(|end| (*end as u64) < largest)
}

/// Runs one bench action for an agent conversation, the same serial-pinned
/// reads and watches as the Instruments panel, published to the views.
pub fn agent_bench(
    project: EntityId,
    conversation: &str,
    action: AgentBenchAction,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cx: &mut App,
) -> Result<Task<Result<String, String>>, String> {
    let owners = owners_for_project(project, cx).map_err(|error| error.to_string())?;
    bench_action_of(&owners, conversation, action, cancelled, cx)
}

/// Shows Instruments for a hookup the agent recorded, in the project's first
/// open window. Deferred like the bench's own updates, because the bench and
/// graph views render inside that window's debug workspace.
fn show_agent_instruments(debuggers: &bench_runtime::Debuggers, operation: &'static str, cx: &mut App) {
    let Some(debugger) = debuggers.borrow().iter().find_map(WeakEntity::upgrade) else {
        return;
    };
    views_agent::mark_agent_views(debugger, &[PanelKind::Instruments], operation, Some(PanelKind::Instruments), cx);
}

fn bench_action_of(
    owners: &ProjectOwners,
    conversation: &str,
    action: AgentBenchAction,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cx: &mut App,
) -> Result<Task<Result<String, String>>, String> {
    check_recording(&action)?;
    // Checked again here: the document may have changed while the engineer was asked.
    if let Some(planned) = stated_edit_of(owners, &action, cx)? {
        let consent = match &action {
            AgentBenchAction::TestPointAdd { consent, .. } | AgentBenchAction::Assign { consent, .. } => consent.clone(),
            _ => RecordingConsent::default(),
        };
        let graph = owners.system_graph(cx);
        let document = graph.read(cx).document_session();
        return match system_graph::test_points::approved_edit(&consent.shown, &document, planned)? {
            system_graph::test_points::StatedEdit::Recorded(value) => Ok(Task::ready(Ok(value.to_string()))),
            system_graph::test_points::StatedEdit::Ask { op, .. } => {
                let recorded = graph.update(cx, |graph, cx| graph.record_stated(op, consent.engineer_answered, cx))?;
                let operation = if matches!(action, AgentBenchAction::Assign { .. }) { "bench assign" } else { "bench test point" };
                show_agent_instruments(&owners.debuggers, operation, cx);
                Ok(recorded)
            }
        };
    }
    let bench = owners.bench(cx);
    if matches!(action, AgentBenchAction::Measure { .. } | AgentBenchAction::WatchStart { .. }) {
        // A reading records where its channel is, so the document is
        // opened first; the bench refuses a reading while it opens.
        owners.system_graph(cx);
    }
    bench.update(cx, |bench, cx| match action {
        AgentBenchAction::Discover => bench.agent_request(
            conversation,
            vec!["bench".into(), "discover".into()],
            cancelled,
            cx,
        ),
        AgentBenchAction::Measure { instrument, channel, quantity } => {
            let resource = bench.state().offered(&instrument, &channel, &quantity)?;
            bench.agent_request(
                conversation,
                bench_schedule::measure_args(&instrument, &resource, &channel, &quantity),
                cancelled,
                cx,
            )
        }
        AgentBenchAction::WatchStart { instrument, channel, quantity, chart } => {
            let mut value = bench.agent_watch_start(conversation, &instrument, &channel, &quantity, cx)?;
            // The agent hears "watching" only once the engine took the watch.
            let accepted = bench.watch_accepted(&bench_schedule::watch_key(&instrument, &channel, &quantity), cx);
            let charted =
                chart.map(|kind| bench.agent_chart(&instrument, &channel, &quantity, Some(kind), None, true, cx));
            Ok(cx.spawn(async move |bench, cx| {
                accepted.await?;
                if let Err(error) = bench.update(cx, |bench, cx| bench.reveal_agent_watch(cx)) {
                    log::debug!("The bench closed after the watch started: {error}");
                }
                // The watch runs either way; a chart type that did not apply is reported beside it.
                if let Some(charted) = charted {
                    match charted.await {
                        Ok(set) => value["chart"] = set["chart"].clone(),
                        Err(message) => value["chart_not_set"] = serde_json::json!(message),
                    }
                }
                Ok(value.to_string())
            }))
        }
        AgentBenchAction::Chart { instrument, channel, quantity, chart, window_seconds } => {
            let charted = bench.agent_chart(&instrument, &channel, &quantity, chart, window_seconds, false, cx);
            Ok(cx.background_spawn(async move { charted.await.map(|value| value.to_string()) }))
        }
        AgentBenchAction::WatchStop { instrument, channel, quantity } => bench
            .agent_watch_stop(conversation, &instrument, &channel, &quantity, cx)
            .map(|value| Task::ready(Ok(value.to_string()))),
        AgentBenchAction::Release { instrument } => bench
            .agent_release(conversation, &instrument, cx)
            .map(|value| Task::ready(Ok(value.to_string()))),
        AgentBenchAction::TestPointAdd { .. } | AgentBenchAction::Assign { .. } => {
            Err("A recording was not checked against the graph.".into())
        }
    })
}

/// A conversation ended or its turn was cancelled: the watches it started
/// stop. The bench is not created for this.
pub fn agent_bench_conversation_ended(project: EntityId, conversation: &str, cx: &mut App) {
    let Ok(owners) = owners_for_project(project, cx) else {
        return;
    };
    bench_conversation_ended_of(&owners, conversation, cx);
}

/// An external agent session (Claude Code, Codex, any ACP agent) that used
/// the BKPT tools, as its badge in the debugger's activity strip needs it.
#[derive(Clone)]
pub struct ExternalAgentChat {
    /// The session's conversation id, which its BKPT tools also carry.
    pub key: String,
    /// The agent's display name.
    pub label: String,
    pub title: Option<SharedString>,
    pub state: ExternalAgentState,
    /// BKPT calls the session started; a closed badge returns with the next.
    pub calls_started: u64,
    pub thread: WeakEntity<acp_thread::AcpThread>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalAgentState {
    Idle,
    Generating,
    /// One of the session's Studio approvals is open.
    Waiting,
}

/// Replaces the project's external agent badges. A System Graph page that
/// does not exist yet is not created for them; it takes them when it opens.
/// False when the project has no BKPT views.
pub fn agent_external_chats(project: EntityId, chats: Vec<ExternalAgentChat>, cx: &mut App) -> bool {
    let Ok(owners) = owners_for_project(project, cx) else {
        return false;
    };
    *owners.external_chats.borrow_mut() = chats.clone();
    if let Some(page) = owners.chat_panel.get().cloned() {
        cx.defer(move |cx| page.update(cx, |page, cx| page.set_external_chats(chats, cx)));
    }
    true
}

/// Conversation ids the BKPT bridge gave agent threads that are not Zed
/// agent threads, by thread.
#[derive(Default)]
struct ExternalConversations(HashMap<EntityId, String>);

impl Global for ExternalConversations {}

/// The conversation id of an agent thread that is not a Zed agent thread,
/// before any rule that keeps live sessions apart: its agent and session.
pub fn external_conversation_base(agent: &str, session: &str) -> String {
    format!("{agent}:{session}")
}

/// The conversation id of an external agent's thread: the one the BKPT
/// bridge gave it, or its agent and session.
pub fn external_conversation(thread: &Entity<acp_thread::AcpThread>, cx: &App) -> String {
    if let Some(conversation) = cx
        .try_global::<ExternalConversations>()
        .and_then(|known| known.0.get(&thread.entity_id()))
    {
        return conversation.clone();
    }
    let thread = thread.read(cx);
    external_conversation_base(&thread.connection().agent_id().0, &thread.session_id().to_string())
}

/// The BKPT bridge named (or, with `None`, stopped naming) a thread's conversation.
pub fn register_external_conversation(thread: EntityId, conversation: Option<String>, cx: &mut App) {
    let known = &mut cx.default_global::<ExternalConversations>().0;
    match conversation {
        Some(conversation) => {
            known.insert(thread, conversation);
        }
        None => {
            known.remove(&thread);
        }
    }
}

fn bench_conversation_ended_of(owners: &ProjectOwners, conversation: &str, cx: &mut App) {
    if let Some(bench) = owners.bench.get().cloned() {
        bench.update(cx, |bench, cx| bench.conversation_ended(conversation, cx));
    }
}
/// The view sidecar report, for the hidden automation hook only.
#[cfg(feature = "automation")]
pub(crate) fn system_view_report(project: EntityId, cx: &mut App) -> anyhow::Result<serde_json::Value> {
    let document = system_graph_for_project(project, cx)?;
    document.read(cx).view_overlay_report()
}

/// What the System Graph detail pane shows is linked to its module, for the
/// hidden automation hook only.
#[cfg(feature = "automation")]
pub(crate) fn system_context_report(project: EntityId, cx: &mut App) -> anyhow::Result<serde_json::Value> {
    let document = system_graph_for_project(project, cx)?;
    Ok(document.read(cx).context_report())
}

/// The same semantic query is available in a terminal via bkpt-system query.
#[derive(Default)]
pub struct SystemQueryOptions {
    pub name: Option<String>,
    pub meaning: Option<String>,
    pub cursor: Option<String>,
    pub exploratory: bool,
    /// context only: the second module of a question about two.
    pub peer: Option<String>,
    /// context only: one section as pages (children, peers, links, functions or contacts).
    pub section: Option<String>,
    /// context only: a function of the links file, instead of an instance.
    pub function: Option<String>,
    /// Include planned elements, flagged. Suggestions are never included.
    pub planned: bool,
}
pub use system_graph::changes::Write as PlannedChangeNote;

fn agent_graph_changes(
    project: EntityId,
    instance: Option<String>,
    section: Option<String>,
    offset: usize,
    limit: usize,
    cx: &mut App,
) -> Task<anyhow::Result<serde_json::Value>> {
    cx.spawn(async move |cx| {
        wait_for_graph(project, cx).await?;
        let graph = cx.update(|cx| system_graph_for_project(project, cx))?;
        graph.update(cx, |view, cx| view.refresh_changes(cx));
        let start = std::time::Instant::now();
        loop {
            if let Some(result) = graph.read_with(cx, |view, _| {
                (!view.change_refresh_pending()
                    || start.elapsed() >= system_graph::query::OPENING_WAIT)
                    .then(|| {
                        view.change_query(instance.as_deref(), section.as_deref(), offset, limit)
                    })
            }) {
                return result;
            }
            cx.background_executor()
                .timer(std::time::Duration::from_millis(80))
                .await;
        }
    })
}

pub fn agent_plan_change_note(
    project: EntityId,
    instance: &str,
    token: &str,
    note: &str,
    cx: &mut App,
) -> anyhow::Result<PlannedChangeNote> {
    system_graph_for_project(project, cx)?
        .read(cx)
        .plan_change_note(instance, token, note)
}

pub fn agent_write_change_note(
    project: EntityId,
    write: PlannedChangeNote,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<()>>> {
    system_graph_for_project(project, cx)?.update(cx, |view, cx| view.write_change(write, cx))
}

pub fn agent_system_query(
    project: EntityId,
    conversation: &str,
    operation: &str,
    instance: Option<&str>,
    contact: Option<&str>,
    offset: usize,
    limit: usize,
    options: SystemQueryOptions,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    if operation == "changes" {
        return Ok(agent_graph_changes(project,instance.map(str::to_owned),options.section,offset,limit,cx));
    }
    let document = system_graph_for_project(project, cx)?;
    if graph_opening(&document, cx) {
        // The workspace graph is opening (also right
        // after this call created the view): answer once it is there.
        let conversation = conversation.to_owned();
        let operation = operation.to_owned();
        let instance = instance.map(str::to_owned);
        let contact = contact.map(str::to_owned);
        return Ok(cx.spawn(async move |cx| {
            wait_for_graph(project, cx).await?;
            cx.update(|cx| {
                agent_system_query(
                    project,
                    &conversation,
                    &operation,
                    instance.as_deref(),
                    contact.as_deref(),
                    offset,
                    limit,
                    options,
                    cx,
                )
            })?
            .await
        }));
    }
    let touch = {
        let view = document.read(cx);
        let anchor = system_graph::query_anchor(view, Some(conversation)).map(str::to_owned);
        let resolve = |given: &str| {
            view.named_occurrence(given)
                .map(|found| found.instance.clone())
                .unwrap_or_else(|| view.recorded_instance(given).to_owned())
        };
        system_graph::chat_panel::AgentTouch {
            conversation: conversation.to_owned(),
            instance: instance
                .map(resolve)
                .or(anchor)
                .or_else(|| view.current_instance().map(str::to_owned)),
            peer: options.peer.as_deref().map(resolve),
            contact: contact.map(str::to_owned),
            operation: operation.to_owned(),
            at: std::time::Instant::now(),
        }
    };
    record_agent_touch(project, touch, cx);
    let view = document.read(cx);
    let anchor = system_graph::query_anchor(view, Some(conversation));
    // An engineer's name or a group name is matched here, where the view
    // file is; anything else goes to the engine, which resolves labels.
    let named = |given: Option<&str>| {
        given
            .filter(|_| operation == "context")
            .and_then(|given| Some((given.to_owned(), view.named_occurrence(given)?)))
    };
    let named_instance = named(instance);
    let named_peer = named(options.peer.as_deref());
    let mut options = options;
    if let Some((_, peer)) = &named_peer {
        options.peer = Some(peer.instance.clone());
    }
    // A group exists only in the engineer's view file; the design engine and
    // the recorded graph know the occurrence it sits in.
    let instance = match &named_instance {
        Some((_, found)) => Some(found.instance.as_str()),
        None => instance.map(|id| view.recorded_instance(id)),
    }
    .or(anchor)
    .or_else(|| view.current_instance());
    anyhow::ensure!(
        operation == "context"
            || (options.peer.is_none() && options.section.is_none() && options.function.is_none()),
        "peer, section and function are for operation context"
    );
    // The bench and the view are Studio's own; the structure is the engine's.
    if system_graph::query::BENCH_OPERATIONS.contains(&operation) {
        anyhow::ensure!(
            options.name.is_none()
                && options.meaning.is_none()
                && options.cursor.is_none()
                && !options.exploratory
                && !options.planned,
            "name, meaning, cursor, exploratory and planned are for design queries"
        );
        return Ok(Task::ready(view.query(operation, offset, limit, cx)));
    }
    let source = view
        .portable_source()
        .ok_or_else(|| anyhow::anyhow!(system_graph::query::NO_DESIGN))?;
    anyhow::ensure!(
        matches!(
            operation,
            "overview"
                | "layers"
                | "resolve"
                | "peers"
                | "trace"
                | "contacts"
                | "capabilities"
                | "relations"
                | "evidence"
                | "context"
        ),
        "Unknown system query. Use overview, layers, resolve, peers, trace, contacts, capabilities, relations, evidence or context for the design, and instruments, bindings, test_points or observations for the bench."
    );
    anyhow::ensure!(
        offset == 0,
        "Use the engine's next_cursor to continue this query"
    );
    let planned = options.planned;
    // What the picture knows of the occurrences asked about, to explain an
    // engine that does not know them.
    let not_built: Vec<(String, system_graph::query::NotBuilt)> = [instance, options.peer.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(|id| Some((id.to_owned(), view.not_built(id)?)))
        .collect();
    let mut query = view.engine_query(source, operation, instance, contact, limit, options, cx);
    for (field, named) in [("instance", &named_instance), ("peer", &named_peer)] {
        if let Some((given, found)) = named {
            query.resolved_by_name(field, given, found);
        }
    }
    Ok(cx.background_spawn(async move {
        query.run().await.map_err(|error| {
            match system_graph::query::unknown_explained(&format!("{error:#}"), &not_built, planned) {
                Some(explained) => anyhow::anyhow!(explained),
                None => error,
            }
        })
    }))
}

/// Tells the System Graph chat what an agent conversation touched, for
/// its marks over the graph and its badges. Only a conversation with an
/// id is recorded; an automation query without one is not an agent.
fn record_agent_touch(project: EntityId, touch: system_graph::chat_panel::AgentTouch, cx: &mut App) {
    if touch.conversation.is_empty() {
        return;
    }
    let Ok(owners) = owners_for_project(project, cx) else {
        return;
    };
    let Some(page) = owners.chat_panel.get().cloned() else {
        return;
    };
    cx.defer(move |cx| page.update(cx, |page, cx| page.record_touch(touch, cx)));
}

/// Marks the diagrams an agent just drew as what its conversation works on.
fn touch_drawn_diagrams(project: EntityId, document: &Entity<system_graph::SystemGraphView>, batch: &str, cx: &mut App) {
    let Some((conversation, cards)) = document.read(cx).diagram_cards_of(batch) else {
        return;
    };
    for card in cards {
        let touch = system_graph::chat_panel::AgentTouch {
            conversation: conversation.clone(),
            instance: Some(card),
            peer: None,
            contact: None,
            operation: "draft_put".to_owned(),
            at: std::time::Instant::now(),
        };
        record_agent_touch(project, touch, cx);
    }
}

fn graph_opening(document: &Entity<system_graph::SystemGraphView>, cx: &App) -> bool {
    let (opening_workspace, busy) = document.read(cx).graph_opening();
    opening_workspace || busy
}

/// Waits, a bounded time, for System Graph to finish opening
/// the workspace graph, so a portable design is never reported missing
/// while it is still being read.
async fn wait_for_graph(project: EntityId, cx: &mut AsyncApp) -> anyhow::Result<()> {
    use system_graph::query::{OPENING_WAIT, Readiness, STILL_OPENING, readiness};
    let started = std::time::Instant::now();
    loop {
        let (opening_workspace, busy) = cx.update(|cx| {
            system_graph_for_project(project, cx).map(|document| document.read(cx).graph_opening())
        })?;
        match readiness(opening_workspace, busy, started.elapsed() >= OPENING_WAIT) {
            Readiness::Ready => return Ok(()),
            Readiness::StillOpening => anyhow::bail!(STILL_OPENING),
            Readiness::Wait => {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await
            }
        }
    }
}

/// A link the agent proposes between an occurrence of the open portable
/// design and a project file it read.
pub struct SystemLinkRequest {
    pub instance: String,
    pub contact: Option<String>,
    /// Relative to the project folder, with forward slashes.
    pub path: String,
    pub symbol: Option<String>,
    pub role: String,
    /// What the agent read that supports the link.
    pub basis: String,
}

/// A proposed link checked against the open design and its target file,
/// and what the engineer is asked before it is written.
pub struct PlannedSystemLink(system_graph::query::PlannedLink);

impl PlannedSystemLink {
    /// The approval title. It holds no text the agent wrote.
    pub fn question(&self) -> &str {
        &self.0.question
    }

    /// The stored strings as literal lines, for the approval body.
    pub fn details(&self) -> &str {
        &self.0.details
    }
}

/// Checks a proposed link against the open design, then its target file
/// off the UI thread (inside the project folder, its digest), so a link
/// that cannot be written is refused before the engineer is asked.
pub fn agent_plan_system_link(
    project: EntityId,
    conversation: &str,
    request: SystemLinkRequest,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<PlannedSystemLink>>> {
    let document = system_graph_for_project(project, cx)?;
    if graph_opening(&document, cx) {
        let conversation = conversation.to_owned();
        return Ok(cx.spawn(async move |cx| {
            wait_for_graph(project, cx).await?;
            cx.update(|cx| agent_plan_system_link(project, &conversation, request, cx))?.await
        }));
    }
    record_agent_touch(
        project,
        system_graph::chat_panel::AgentTouch {
            conversation: conversation.to_owned(),
            instance: Some(request.instance.clone()),
            peer: None,
            contact: request.contact.clone(),
            operation: "link_add".to_owned(),
            at: std::time::Instant::now(),
        },
        cx,
    );
    let view = document.read(cx);
    let mut planned = view.plan_link(
        &request.instance,
        request.contact,
        request.path,
        request.symbol,
        request.role,
        request.basis,
        cx,
    )?;
    Ok(cx.background_spawn(async move {
        planned.request = system_graph::links_file::planned_target(&planned.root, planned.request)?;
        Ok(PlannedSystemLink(planned))
    }))
}

/// Writes a planned link into the links file beside the design, unreviewed.
/// Refused when another design was opened, or the design file changed on
/// disk, since the link was planned.
pub fn agent_add_system_link(
    project: EntityId,
    planned: PlannedSystemLink,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    let document = system_graph_for_project(project, cx)?;
    let view = document.read(cx);
    let planned = planned.0;
    anyhow::ensure!(
        view.design_identity() == Some((planned.design.clone(), planned.design_sha256.clone())),
        "The open design changed while this was being confirmed. Nothing was recorded."
    );
    anyhow::ensure!(
        view.design_root(cx).as_ref() == Some(&planned.root),
        "The project folders changed while this was being confirmed. Nothing was recorded."
    );
    Ok(cx.background_spawn(async move {
        system_graph::links_file::write_proposal(
            &planned.design,
            &planned.root,
            Some(&planned.design_sha256),
            planned.request,
            planned.basis,
        )
    }))
}

/// One link of an import: an occurrence of the open portable design and a
/// project file, and where the source states that link.
pub struct SystemImportEntry {
    pub instance: String,
    pub contact: Option<String>,
    /// Relative to the project folder, with forward slashes.
    pub path: String,
    pub symbol: Option<String>,
    pub role: String,
    /// Where in the source the link is stated.
    pub locator: String,
}

/// Links the agent read in one project file, such as an architecture
/// document or an index, to be recorded together.
pub struct SystemLinksImport {
    /// The project file the links were read in, relative to the project folder.
    pub source: String,
    pub links: Vec<SystemImportEntry>,
}

/// An import checked against the open design and the disk, and what the
/// engineer is asked before it is written.
pub struct PlannedSystemImport(system_graph::query::PlannedImport);

impl PlannedSystemImport {
    /// The approval title. It holds no text the agent wrote.
    pub fn question(&self) -> &str {
        &self.0.question
    }

    /// The source, its digest, the counts, the first links and what was
    /// dropped, as literal lines for the approval body.
    pub fn details(&self) -> &str {
        &self.0.details
    }

    /// The source and every linked file as the disk resolves them, relative
    /// to the project folder, so a permission rule sees through a link.
    pub fn resolved_paths(&self) -> &[String] {
        &self.0.plan.resolved
    }
}

/// Checks every link of an import against the open design, then the
/// source, the linked files and the links file off the UI thread, so the
/// engineer is asked once about what can be written.
pub fn agent_plan_system_import(
    project: EntityId,
    conversation: &str,
    request: SystemLinksImport,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<PlannedSystemImport>>> {
    let document = system_graph_for_project(project, cx)?;
    if graph_opening(&document, cx) {
        let conversation = conversation.to_owned();
        return Ok(cx.spawn(async move |cx| {
            wait_for_graph(project, cx).await?;
            cx.update(|cx| agent_plan_system_import(project, &conversation, request, cx))?.await
        }));
    }
    record_agent_touch(
        project,
        system_graph::chat_panel::AgentTouch {
            conversation: conversation.to_owned(),
            instance: None,
            peer: None,
            contact: None,
            operation: "links_import".to_owned(),
            at: std::time::Instant::now(),
        },
        cx,
    );
    let entries = request
        .links
        .into_iter()
        .map(|entry| system_graph::query::ImportEntry {
            instance: entry.instance,
            contact: entry.contact,
            path: entry.path,
            symbol: entry.symbol,
            role: entry.role,
            locator: entry.locator,
        })
        .collect();
    let screened = document.read(cx).screen_import(request.source, entries, cx)?;
    Ok(cx.background_spawn(async move { screened.plan().map(PlannedSystemImport) }))
}

/// Writes an approved import into the links file beside the design in one
/// write, unreviewed. Refused when another design was opened, the project
/// folders changed, or the design, the source or the links file changed
/// since the import was planned.
pub fn agent_add_system_import(
    project: EntityId,
    planned: PlannedSystemImport,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    let document = system_graph_for_project(project, cx)?;
    let view = document.read(cx);
    let planned = planned.0;
    anyhow::ensure!(
        view.design_identity() == Some((planned.design.clone(), planned.design_sha256.clone())),
        "The open design changed while this was being confirmed. Nothing was recorded."
    );
    anyhow::ensure!(
        view.design_root(cx).as_ref() == Some(&planned.root),
        "The project folders changed while this was being confirmed. Nothing was recorded."
    );
    Ok(cx.background_spawn(async move {
        system_graph::links_file::write_import(&planned.design, &planned.root, &planned.design_sha256, planned.plan)
    }))
}

/// A hand edit the agent proposes: a module, a point, a wire, or a dispute
/// of a recorded wire.
#[derive(Default)]
pub struct SystemEditRequest {
    /// module, point, connect or dispute.
    pub kind: String,
    pub instance: Option<String>,
    pub contact: Option<String>,
    pub label: Option<String>,
    pub point: Option<String>,
    pub probe: Option<bool>,
    pub peer: Option<String>,
    pub peer_contact: Option<String>,
    pub meaning: Option<String>,
    pub relation: Option<String>,
    pub reason: Option<String>,
    /// What the agent read that supports the edit.
    pub basis: String,
}

/// A proposed hand edit checked against the open design, and what the
/// engineer is asked before it is written.
pub struct PlannedSystemEdit(system_graph::query::PlannedEdit);

impl PlannedSystemEdit {
    /// The approval title. It holds no text the agent wrote.
    pub fn question(&self) -> &str {
        &self.0.question
    }

    /// The stored strings as literal lines, for the approval body.
    pub fn details(&self) -> &str {
        &self.0.details
    }
}

/// Checks a hand edit the agent proposes against the open design, so one
/// that cannot be written is refused before the engineer is asked.
pub fn agent_plan_system_edit(
    project: EntityId,
    conversation: &str,
    request: SystemEditRequest,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<PlannedSystemEdit>>> {
    let document = system_graph_for_project(project, cx)?;
    if graph_opening(&document, cx) {
        let conversation = conversation.to_owned();
        return Ok(cx.spawn(async move |cx| {
            wait_for_graph(project, cx).await?;
            cx.update(|cx| agent_plan_system_edit(project, &conversation, request, cx))?.await
        }));
    }
    record_agent_touch(
        project,
        system_graph::chat_panel::AgentTouch {
            conversation: conversation.to_owned(),
            instance: request.instance.clone(),
            peer: request.peer.clone(),
            contact: request.contact.clone(),
            operation: "edit_propose".to_owned(),
            at: std::time::Instant::now(),
        },
        cx,
    );
    let planned = document.read(cx).plan_edit(
        system_graph::query::EditRequest {
            kind: request.kind,
            instance: request.instance,
            contact: request.contact,
            label: request.label,
            point: request.point,
            probe: request.probe,
            peer: request.peer,
            peer_contact: request.peer_contact,
            meaning: request.meaning,
            relation: request.relation,
            reason: request.reason,
            basis: request.basis,
        },
        cx,
    )?;
    Ok(Task::ready(Ok(PlannedSystemEdit(planned))))
}

/// Writes a planned hand edit into the links file beside the design, as an
/// unreviewed proposal. Refused when another design was opened, or the
/// design file changed on disk, since it was planned.
pub fn agent_add_system_edit(
    project: EntityId,
    planned: PlannedSystemEdit,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    let document = system_graph_for_project(project, cx)?;
    let view = document.read(cx);
    let planned = planned.0;
    anyhow::ensure!(
        view.design_identity() == Some((planned.design.clone(), planned.design_sha256.clone())),
        "The open design changed while this was being confirmed. Nothing was recorded."
    );
    anyhow::ensure!(
        view.design_root(cx).as_ref() == Some(&planned.root),
        "The project folders changed while this was being confirmed. Nothing was recorded."
    );
    Ok(cx.background_spawn(async move {
        system_graph::declared::propose_beside(
            &planned.design,
            &planned.root,
            &planned.design_sha256,
            planned.op,
            planned.basis,
            &planned.graph,
        )
    }))
}

/// A suggestion write of the agent: `draft_put` with the batch, or
/// `draft_clear` with a batch id and optionally some of its item refs.
pub struct SystemDraftRequest {
    pub operation: String,
    pub draft: Option<serde_json::Value>,
    pub batch: Option<String>,
    pub items: Option<Vec<String>>,
}

/// A suggestion write checked against the open graph, and what the
/// engineer is asked before it is shown.
pub struct PlannedSystemDraft(system_graph::edit_mode::AgentDraft);

impl PlannedSystemDraft {
    /// The approval title. It holds no text the agent wrote.
    pub fn question(&self) -> &str {
        &self.0.question
    }

    /// The batch as literal lines, for the approval body.
    pub fn details(&self) -> &str {
        &self.0.details
    }

    /// The design, relative to the project folder, that a permission rule
    /// matches besides the operation.
    pub fn document(&self) -> &str {
        &self.0.document
    }
}

/// Checks an agent's suggestion write against the open graph, so one that
/// cannot be taken is refused before the engineer is asked.
pub fn agent_plan_system_draft(
    project: EntityId,
    conversation: &str,
    request: SystemDraftRequest,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<PlannedSystemDraft>>> {
    let document = system_graph_for_project(project, cx)?;
    if graph_opening(&document, cx) {
        let conversation = conversation.to_owned();
        return Ok(cx.spawn(async move |cx| {
            wait_for_graph(project, cx).await?;
            cx.update(|cx| agent_plan_system_draft(project, &conversation, request, cx))?.await
        }));
    }
    use system_graph::edit_mode::DraftWrite;
    let write = match request.operation.as_str() {
        "draft_put" => DraftWrite::Put(
            request
                .draft
                .ok_or_else(|| anyhow::anyhow!("draft_put needs draft: the batch object, with id, revision, summary and items"))?,
        ),
        "draft_clear" => DraftWrite::Clear {
            id: request.batch.ok_or_else(|| anyhow::anyhow!("draft_clear needs batch: the id of your batch"))?,
            items: request.items,
        },
        other => anyhow::bail!("{other} is not a suggestion write"),
    };
    record_agent_touch(
        project,
        system_graph::chat_panel::AgentTouch {
            conversation: conversation.to_owned(),
            instance: None,
            peer: None,
            contact: None,
            operation: request.operation.clone(),
            at: std::time::Instant::now(),
        },
        cx,
    );
    let planned = document.read(cx).plan_agent_draft(conversation, write, cx).map_err(anyhow::Error::msg)?;
    Ok(cx.spawn(async move |_| Ok(PlannedSystemDraft(planned.await))))
}

/// Shows or clears the agent's suggestions the engineer allowed. Nothing is
/// written in the project. A batch that was put is answered with its item
/// states once the picture has drawn it, or with a note that it is still
/// being drawn.
pub fn agent_apply_system_draft(
    project: EntityId,
    planned: PlannedSystemDraft,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    let document = system_graph_for_project(project, cx)?;
    let mut reply = document
        .update(cx, |view, cx| view.apply_agent_draft(planned.0, cx))
        .map_err(anyhow::Error::msg)?;
    let put = reply.get("stored").map(|_| {
        (
            reply["batch"].as_str().unwrap_or_default().to_owned(),
            reply["revision"].as_u64().and_then(|revision| u32::try_from(revision).ok()).unwrap_or_default(),
        )
    });
    let Some((id, revision)) = put else {
        return Ok(Task::ready(Ok(reply)));
    };
    Ok(cx.spawn(async move |cx| {
        let started = std::time::Instant::now();
        loop {
            let states = document.read_with(cx, |view, _| view.drawn_states(&id, revision));
            if let Some(states) = states {
                reply["states"] = states;
                cx.update(|cx| touch_drawn_diagrams(project, &document, &id, cx));
                return Ok(reply);
            }
            if started.elapsed() >= system_graph::edit_mode::PREVIEW_WAIT {
                reply["preview"] = serde_json::json!("Studio is still drawing this batch. Read it with draft_read to see each item's state.");
                return Ok(reply);
            }
            cx.background_executor().timer(std::time::Duration::from_millis(80)).await;
        }
    }))
}

/// The agent's view of the open suggestions: one batch with its item
/// states (`draft_read`), or every open batch (`draft_list`).
pub fn agent_system_draft_read(
    project: EntityId,
    conversation: &str,
    batch: Option<&str>,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    let document = system_graph_for_project(project, cx)?;
    if graph_opening(&document, cx) {
        let conversation = conversation.to_owned();
        let batch = batch.map(str::to_owned);
        return Ok(cx.spawn(async move |cx| {
            wait_for_graph(project, cx).await?;
            cx.update(|cx| agent_system_draft_read(project, &conversation, batch.as_deref(), cx))?.await
        }));
    }
    let answer = document.read(cx).agent_draft_read(conversation, batch, cx).map_err(anyhow::Error::msg);
    Ok(Task::ready(answer))
}

/// Why the agent may not open another design now, if it may not: test
/// point edits not yet saved, or suggestions only Studio's memory holds.
pub fn agent_open_refusal(project: EntityId, cx: &mut App) -> anyhow::Result<()> {
    let graph = system_graph_for_project(project, cx)?;
    open_refusal(graph.read(cx))
}

/// The design engine's schema, or its verdict on a design file inside the
/// project, so an agent writing a design needs neither a terminal nor the
/// engine's path.
pub fn agent_system_design(
    project: EntityId,
    operation: &str,
    path: Option<&str>,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    use anyhow::Context as _;
    match operation {
        "schema" => {
            anyhow::ensure!(path.is_none(), "schema takes no path");
            Ok(cx.background_spawn(async move {
                let bytes = system_graph::system_engine_schema().await?;
                serde_json::from_slice(&bytes).context("Read the graph engine's design schema")
            }))
        }
        "validate" => {
            let relative = path.context("validate needs path: the design file, relative to the project folder")?;
            let (root, file) = design_path(project, relative, cx)?;
            Ok(cx.background_spawn(async move {
                let (_, _, verdict) = validated_design(&root, &file).await?;
                Ok(verdict)
            }))
        }
        _ => anyhow::bail!("Unknown system design operation"),
    }
}

/// The project folder and the design file `relative` names in it.
fn design_path(project: EntityId, relative: &str, cx: &mut App) -> anyhow::Result<(PathBuf, PathBuf)> {
    use anyhow::Context as _;
    let root = system_graph_for_project(project, cx)?
        .read(cx)
        .project_folder(cx)
        .context("Open a local project folder first")?;
    let file = design_file_in(&root, relative)?;
    Ok((root, file))
}

/// The most the design engine reads.
const DESIGN_LIMIT: u64 = 1024 * 1024;

/// Reads and validates a design file inside the project, off the UI
/// thread: its canonical path, the text the engine judged and its verdict.
async fn validated_design(
    root: &std::path::Path,
    file: &std::path::Path,
) -> anyhow::Result<(PathBuf, String, serde_json::Value)> {
    let (resolved, design) = read_design_in(root, file)?;
    // The engine reads the design from stdin, so the links file beside it
    // is passed by name: the agent and the command line then agree.
    let mut args = vec!["validate".to_owned()];
    let links = system_graph::links_file::links_path(&resolved);
    if links.is_file() {
        args.push(format!("--links={}", links.display()));
    }
    let bytes = system_graph::system_engine(&args, &design).await?;
    let verdict = serde_json::from_slice(&bytes)?;
    Ok((resolved, design, verdict))
}

/// Refuses linking `resolved` as the workspace graph unless it still holds
/// exactly the design that was validated and opened, inside the project:
/// a file replaced, or a link retargeted, since then is never linked.
fn still_the_validated_design(root: &std::path::Path, resolved: &std::path::Path, validated: &str) -> anyhow::Result<()> {
    let (now, design) = read_design_in(root, resolved)?;
    anyhow::ensure!(
        now == resolved && design == validated,
        "{} changed on disk after it was validated",
        resolved.display()
    );
    Ok(())
}

fn design_digest(design: &str) -> String {
    use sha2::Digest as _;
    format!("{:x}", sha2::Sha256::digest(design.as_bytes()))
}

/// Opens `file` once and reads at most 1 MiB of it, refused unless what was
/// opened is a regular file whose canonical path is inside the canonical
/// project folder, before and after opening.
fn read_design_in(root: &std::path::Path, file: &std::path::Path) -> anyhow::Result<(PathBuf, String)> {
    use anyhow::Context as _;
    use std::io::Read as _;
    let root = std::fs::canonicalize(root).context("Cannot read the project folder")?;
    let inside = |path: &std::path::Path| -> anyhow::Result<PathBuf> {
        let resolved = std::fs::canonicalize(path).with_context(|| format!("Cannot read {}", file.display()))?;
        anyhow::ensure!(resolved.starts_with(&root), "The design file must be inside the project folder");
        Ok(resolved)
    };
    let resolved = inside(file)?;
    let opened = std::fs::File::open(&resolved).with_context(|| format!("Cannot read {}", file.display()))?;
    let metadata = opened.metadata()?;
    anyhow::ensure!(metadata.is_file(), "The design file must be a regular file");
    // A link swapped in while the file was opened would resolve elsewhere now,
    // or name a different file than the one held open.
    let again = inside(&resolved)?;
    anyhow::ensure!(
        again == resolved && same_file(&metadata, &std::fs::metadata(&again)?),
        "The design file changed while it was opened. Try again."
    );
    let mut bytes = Vec::new();
    opened.take(DESIGN_LIMIT + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= DESIGN_LIMIT,
        "The design file is larger than 1 MiB, the most the design engine reads"
    );
    let design = String::from_utf8(bytes).context("The design file is not UTF-8 text")?;
    Ok((resolved, design))
}

fn same_file(opened: &std::fs::Metadata, named: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        opened.dev() == named.dev() && opened.ino() == named.ino()
    }
    #[cfg(not(unix))]
    {
        named.is_file()
            && opened.len() == named.len()
            && opened.modified().ok() == named.modified().ok()
            && opened.created().ok() == named.created().ok()
    }
}

/// Opens a design file of the project in System Graph for the agent, the way
/// the engineer's Open design does, and makes it the workspace's graph the
/// way "Use as this workspace's graph" does. Refused while test point edits
/// are not yet in its view file, for a path
/// outside the project and for a design the engine does not accept; nothing
/// is discarded. What opens is the text that was validated, and it is linked
/// only while the file still holds that text.
pub fn agent_open_system_design(
    project: EntityId,
    relative: &str,
    cx: &mut App,
) -> anyhow::Result<Task<anyhow::Result<serde_json::Value>>> {
    let graph = system_graph_for_project(project, cx)?;
    open_refusal(graph.read(cx))?;
    let (root, file) = design_path(project, relative, cx)?;
    let (window, debugger) = cx
        .global::<Hosts>()
        .0
        .values()
        .filter_map(WeakEntity::upgrade)
        .find(|host| host.read(cx).project.entity_id() == project)
        .map(|host| (host.read(cx).window, host.read(cx).debugger.downgrade()))
        .ok_or_else(|| anyhow::anyhow!("Open BKPT views for this project first"))?;
    let relative = relative.to_owned();
    Ok(cx.spawn(async move |cx| {
        let (resolved, design, verdict) = cx
            .background_spawn({
                let root = root.clone();
                async move { validated_design(&root, &file).await }
            })
            .await?;
        let validated = design_digest(&design);
        let opened = window.update(cx, |_, window, cx| {
            graph.update(cx, |graph, cx| {
                open_refusal(graph)?;
                anyhow::Ok(graph.open_file_reporting(resolved.clone(), design.clone().into_bytes(), window, cx))
            })
        })??;
        opened
            .await
            .map_err(|_| anyhow::anyhow!("System Graph closed before {relative} opened"))?
            .map_err(anyhow::Error::msg)?;
        let this_graph = |graph: &system_graph::SystemGraphView| {
            graph.open_graph_file() == Some(resolved.as_path())
                && graph.opened_document()["source_sha256"].as_str() == Some(validated.as_str())
        };
        let mut reply = cx.update(|cx| {
            let graph = graph.read(cx);
            anyhow::ensure!(this_graph(graph), "Another graph was opened at the same time. Open {relative} again.");
            let mut reply = graph.opened_document();
            reply["opened"] = serde_json::json!(relative);
            reply["validation"] = verdict;
            reply["projection"] = serde_json::json!(graph.projected_counts());
            Ok(reply)
        })?;
        let unchanged = cx
            .background_spawn({
                let resolved = resolved.clone();
                let root = root.clone();
                async move { still_the_validated_design(&root, &resolved, &design) }
            })
            .await;
        let linked = match unchanged {
            Err(error) => Err(format!("{error:#}. It is open, but was not made the workspace graph. Open it again.")),
            Ok(()) => {
                let link = cx.update(|cx| {
                    graph.update(cx, |graph, cx| {
                        if graph.project_folder(cx).as_ref() != Some(&root) {
                            Err("The active project folder changed before the design could be linked.".to_owned())
                        } else if this_graph(graph) {
                            Ok(graph.link_graph_reporting(resolved.clone(), cx))
                        } else {
                            Err("Another graph was opened before it could be linked. Nothing was linked.".to_owned())
                        }
                    })
                });
                match link {
                    Ok(link) => link.await,
                    Err(refusal) => Err(refusal),
                }
            }
        };
        reply["workspace_graph"] = serde_json::json!(linked.is_ok());
        if let Err(why) = linked {
            reply["workspace_graph_error"] = serde_json::json!(why);
        }
        if let Err(error) = debugger.update(cx, |debugger, cx| {
            debugger.agent_updated_views(&[PanelKind::CapabilityGraph], "system open",
                Some(PanelKind::CapabilityGraph), cx)
        }) {
            log::debug!("Studio window closed after the design opened: {error}");
        }
        Ok(reply)
    }))
}

/// Why another graph may not replace the open one: test point and
/// assignment edits whose only copy is held in memory.
fn open_refusal(graph: &system_graph::SystemGraphView) -> anyhow::Result<()> {
    match graph.unsaved_view_edits().or_else(|| graph.open_suggestions()) {
        Some(why) => Err(anyhow::anyhow!(why)),
        None => Ok(()),
    }
}

/// `relative` joined to the project folder, refused when it could name
/// anything outside it. A `:` is refused on every OS: it names a drive or a
/// stream on Windows and is never part of a path relative to the project.
fn design_file_in(root: &std::path::Path, relative: &str) -> anyhow::Result<PathBuf> {
    let path = std::path::Path::new(relative);
    anyhow::ensure!(
        !relative.is_empty()
            && !relative.contains(':')
            && path
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_))),
        "path must be relative to the project folder, with no .. or drive"
    );
    Ok(root.join(path))
}

/// Resolve the debugger belonging to the agent's actual Project entity.
pub fn debug_runtime_for_project(project: EntityId, cx: &App)
    -> Result<std::sync::Arc<bkpt_debug_runtime::Runtime>, String>
{
    debugger_for_project(project, cx)?.read(cx).debug_runtime()
        .ok_or("Open BKPT views to initialize the debug runtime; command discovery does not require attaching a target".into())
}

pub fn configured_agent_launch(project: EntityId, cx: &App) -> Result<bkpt_debug_runtime::config::Setup, String> {
    debugger_for_project(project, cx)?.read(cx).configured_launch()
}

pub fn prepare_agent_breakpoint_edit(
    project: EntityId,
    runtime: &std::sync::Arc<bkpt_debug_runtime::Runtime>,
    conversation: &str,
    role: &bkpt_debug_model::config::CoreRole,
    edit: &bkpt_debug_runtime::AgentBreakpointEdit,
    expected: &bkpt_debug_runtime::Snapshot,
    cx: &mut App,
) -> Result<Task<Result<(), String>>, String> {
    debugger_for_project(project, cx)?.update(cx, |view, cx|
        view.prepare_agent_breakpoint_edit(runtime, conversation, role, edit, expected, cx))
}

fn debugger_for_project(project: EntityId, cx: &App) -> Result<Entity<DebugWorkspace>, String> {
    let mut matches = cx.global::<Hosts>().0.values().filter_map(WeakEntity::upgrade)
        .filter_map(|host| {
            let host = host.read(cx);
            (host.project.entity_id() == project && host.debugger.read(cx).debug_runtime().is_some())
                .then(|| host.debugger.clone())
        });
    let debugger = matches.next().ok_or("Open BKPT views and attach to the target first")?;
    if matches.next().is_some() { return Err("More than one debugger belongs to this project; close the extra debug workspace first".into()); }
    Ok(debugger)
}

pub fn disassembly_visible(workspace: &WeakEntity<Workspace>, cx: &App) -> bool {
    workspace.upgrade()
        .and_then(|workspace| cx.try_global::<Hosts>()?.0.get(&workspace.entity_id())?.upgrade())
        .is_some_and(|host| host.read(cx).debugger.read(cx).disassembly_visible())
}

fn notify_graph_composer(workspace: &WeakEntity<Workspace>, cx: &mut App) {
    let Some(workspace) = workspace.upgrade() else { return };
    let Some(panel) = workspace.read(cx).panel::<agent_ui::AgentPanel>(cx) else { return };
    for conversation in panel.read(cx).conversation_views() {
        if let Some(thread) = conversation.read(cx).root_thread_view() {
            cx.notify(thread.entity_id());
        }
    }
}

fn notify_graph_composers(project: EntityId, cx: &mut App) {
    let Some(hosts) = cx.try_global::<Hosts>() else { return };
    let windows: Vec<_> = hosts.0.values().filter_map(WeakEntity::upgrade)
        .filter_map(|host| {
            let host = host.read(cx);
            (host.project.entity_id() == project && host.debugger.read(cx).panel_is_active(PanelKind::CapabilityGraph)).then(|| host.workspace.clone())
        }).collect();
    for workspace in windows {
        notify_graph_composer(&workspace, cx);
    }
}

pub fn init(cx: &mut App) {
    // Project overrides can point anywhere. Only the application's own
    // installation belongs on the search path of every local terminal.
    cx.set_global(terminal::LocalTerminalPath(|| {
        let app = std::env::current_exe().log_err()?;
        bkpt_debug_runtime::config::ToolkitLocation::in_installation(&app)
            .map_err(anyhow::Error::msg)
            .log_err()?
            .filter(|location| location.bundled)?
            .path.parent()
            .map(std::path::Path::to_owned)
    }));
    cx.set_global(agent_ui::graph_context::GraphContextProvider {
        selection: system_graph::chat_panel::composer_selection,
        resolve: system_graph::chat_panel::composer_context,
    });
    gpui_component::init(cx);
    theme_bridge::init(cx);
    let installed = option_env!("BKPT_STUDIO_VERSION").map(str::to_owned);
    #[cfg(feature = "automation")]
    let installed = installed.or_else(|| {
        std::env::var_os("BKPT_ZED_AUTOMATION_DIR")?;
        std::env::var("BKPT_ZED_TEST_STUDIO_VERSION").ok()
    });
    auto_update::studio::init(installed, cx);
    cx.on_action(|_: &ZoomIn, cx| theme_settings::WorkbenchZoom::step(cx, 1));
    cx.on_action(|_: &ZoomOut, cx| theme_settings::WorkbenchZoom::step(cx, -1));
    cx.on_action(|_: &ResetZoom, cx| theme_settings::WorkbenchZoom::step(cx, 0));
    code_impact::init(cx);
    cx.set_global(Hosts::default());
    cx.observe_new(
        |workspace: &mut Workspace, window, cx: &mut Context<Workspace>| {
            workspace.register_action(|workspace, _: &OpenSetup, window, cx| open_debugger(workspace, true, window, cx));
            workspace.register_action(|workspace, _: &OpenDebugger, window, cx| open_debugger(workspace, false, window, cx));
            workspace.register_action(new_project::open);
            firmware_agent::register(workspace);
            workspace.register_action(|_, _: &ToggleDisassembly, _, cx| {
                if let Some(host) = cx.global::<Hosts>().0.get(&cx.entity_id()).and_then(WeakEntity::upgrade) {
                    host.read(cx).debugger.clone().update(cx, |view, cx| {
                        let mode = if view.disassembly_visible() { bkpt_debug_ui::CodeMode::Source } else { bkpt_debug_ui::CodeMode::Mixed };
                        view.set_code_mode(mode, cx);
                    });
                }
            });
            #[cfg(debug_assertions)]
            {
                macro_rules! performance_action {
                    ($action:ty, $method:ident) => {
                        workspace.register_action(|_, _: &$action, window, cx| {
                            if let Some(host) = cx
                                .global::<Hosts>()
                                .0
                                .get(&cx.entity_id())
                                .and_then(WeakEntity::upgrade)
                            {
                                let overlay = host.read(cx).performance.clone();
                                overlay.update(cx, |overlay, cx| overlay.$method(window, cx));
                            }
                        });
                    };
                }
                performance_action!(TogglePerformance, toggle);
                performance_action!(ResetPerformance, reset);
                workspace.register_action(|_, _: &CopyPerformance, _, cx| {
                    if let Some(host) = cx
                        .global::<Hosts>()
                        .0
                        .get(&cx.entity_id())
                        .and_then(WeakEntity::upgrade)
                    {
                        let overlay = host.read(cx).performance.clone();
                        overlay.update(cx, |overlay, cx| overlay.copy(cx));
                    }
                });
            }
            macro_rules! control {
                ($action:ty, $command:literal) => {
                    workspace.register_action(|_, _: &$action, _, cx| {
                        let host = cx
                            .global::<Hosts>()
                            .0
                            .get(&cx.entity_id())
                            .and_then(WeakEntity::upgrade);
                        if let Some(host) = host {
                            host.read(cx).debugger.clone().update(cx, |view, cx| {
                                if let Err(error) = view.debug_control($command, cx) {
                                    view.show_debug_error(error, cx);
                                }
                            });
                        }
                    });
                };
            }
            control!(Continue, "continue");
            control!(Attach, "attach");
            control!(AttachHalted, "attach-halted");
            control!(Pause, "pause");
            control!(StepOver, "over");
            control!(StepInto, "into");
            control!(StepOut, "out");
            control!(StepInstruction, "instruction");
            control!(Stop, "disconnect");
            if let Some(window) = window {
                mount(workspace, window, cx);
            }
        },
    )
    .detach();
}

fn open_debugger(
    workspace: &mut Workspace,
    project_setup: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let host = cx
        .global::<Hosts>()
        .0
        .get(&cx.entity_id())
        .and_then(WeakEntity::upgrade);
    let host = host.unwrap_or_else(|| mount(workspace, window, cx));
    host.read(cx)
        .debugger
        .clone()
        .update(cx, |view, cx| {
            if project_setup { view.open_project_setup(cx); } else { view.open_setup(cx); }
        });
}

fn mount(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<BkptHost> {
    let source = workspace.editor_surface(cx);
    let project = workspace.project().clone();
    let owner = cx.entity();
    let host = cx.new(|cx| BkptHost::new(owner.clone(), project, source.into(), window, cx));
    cx.global_mut::<Hosts>()
        .0
        .insert(owner.entity_id(), host.downgrade());
    let owner_id = owner.entity_id();
    let owners = host.read(cx).owners.clone();
    cx.on_release(move |_, cx| {
        cx.global_mut::<Hosts>().0.remove(&owner_id);
        // A closed window shows nothing: the project's other windows decide.
        bench_views_gone(&owners, None, cx);
        graph_view_gone(&owners, None, cx);
    })
    .detach();
    let debugger = host.read(cx).debugger.clone();
    workspace.set_dock_frame(move |panel, cx| debugger.read(cx).frame_dock_panel(panel, cx), cx);
    workspace.set_center_surface(Some(host.clone().into()), cx);
    host
}

struct BkptHost {
    owners: std::rc::Rc<ProjectOwners>,
    window: AnyWindowHandle,
    builds: Entity<build_view::BuildView>,
    debugger: Entity<DebugWorkspace>,
    root: Entity<Root>,
    #[cfg(debug_assertions)]
    performance: Entity<performance::PerformanceOverlay>,
    workspace: WeakEntity<Workspace>,
    project: Entity<project::Project>,
    project_root: Option<PathBuf>,
    owner_missing: bool,
    documents: HashMap<PathBuf, (EntityId, Entity<Document>)>,
    generation: u64,
    settings_path: Option<PathBuf>,
    #[cfg(feature = "automation")]
    automation_motion: automation::Motion,
    _subscriptions: Vec<Subscription>,
    /// Instruments or Traces was on screen when the workspace last changed.
    bench_views_shown: bool,
    graph_shown: bool,
    /// Also behind another tab.
    graph_open: bool,
}
impl BkptHost {
    /// A badge of the activity strip, or its "+N", was clicked: System
    /// Graph is shown with that chat open, or with the list of chats.
    fn reveal_agent_chat(&mut self, key: Option<&SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.owners.system_graph_page(cx) else {
            return;
        };
        // An external agent's badge shows its own thread in the agent panel.
        if let Some(thread) = key.and_then(|key| page.read(cx).external_thread(key)) {
            if let Some(workspace) = self.workspace.upgrade()
                && let Err(error) = agent_bridge::reveal_thread(&workspace, &thread, window, cx)
            {
                log::debug!("Agent badge: {error}");
            }
            return;
        }
        self.debugger.update(cx, |view, cx| view.reveal_panel(PanelKind::CapabilityGraph, cx));
        let graph = self.owners.system_graph(cx);
        match key {
            Some(key) => {
                let key = key.to_string();
                let (instance, revealed) = page.update(cx, |page, cx| page.reveal_chat(&key, window, cx));
                revealed.log_err();
                if let Some(instance) = instance {
                    graph.update(cx, |graph, cx| graph.show_module(&instance, cx));
                }
            }
            None => {
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.focus_panel::<agent_ui::AgentPanel>(window, cx);
                        if let Some(multi) = workspace.multi_workspace().and_then(WeakEntity::upgrade) {
                            multi.update(cx, |multi, cx| multi.open_sidebar(cx));
                        }
                    });
                }
            }
        }
    }
}

impl BkptHost {
    /// Neither Instruments nor Traces is on screen in this window. The
    /// watches stop unless another window on the project still shows one.
    fn bench_views_closed(&self, cx: &mut Context<Self>) {
        let this = cx.entity_id();
        let owners = self.owners.clone();
        bench_views_gone(&owners, Some(this), cx);
    }
    fn new(
        workspace: Entity<Workspace>,
        project: Entity<project::Project>,
        source: AnyView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_path = preferences::path();
        let debugger = cx.new(|_| DebugWorkspace::new());
        let builds = cx.new(|cx| build_view::BuildView::new(project.clone(), debugger.downgrade(), cx));
        let owners = shared_owners(
            &mut cx.default_global::<ProjectOwnerRegistry>().0,
            project.entity_id(),
            || ProjectOwners {
                project: project.clone(),
                debuggers: Default::default(),
                root: Default::default(),
                capture: Default::default(),
                system_graph: std::cell::OnceCell::new(),
                chat_panel: std::cell::OnceCell::new(),
                bench: std::cell::OnceCell::new(),
                instruments: Default::default(),
                instrument_views: Default::default(),
                external_chats: Default::default(),
            },
        );
        let capture = owners.capture.get_or_init(|| cx.new(viewalyzer_capture::CaptureSources::new)).clone();
        capture.update(cx, |c,cx| c.set_root(owners.root.borrow().clone(),cx));
        owners.debuggers.borrow_mut().push(debugger.downgrade());
        let log_sources = capture.clone();
        let log_project = std::rc::Rc::downgrade(&owners);
        let instruments_panel = std::rc::Rc::new(std::cell::OnceCell::new());
        let impact_project = project.clone();
        let impact_workspace = workspace.downgrade();
        let impact_dock = debugger.downgrade();
        let capture_toolbar = cx.new(|cx| viewalyzer_capture::SourceToolbar::new(capture.clone(), &debugger, window.window_handle(), cx));
        debugger.update(cx, |view, cx| {
            view.set_transport_tools(capture_toolbar.into(), cx);
            use auto_update::studio::AvailableUpdate;
            view.set_update_badge(AvailableUpdate::get(cx), cx);
            cx.observe_global::<AvailableUpdate>(|view, cx| {
                view.set_update_badge(AvailableUpdate::get(cx), cx);
            }).detach();
            view.configure_app_settings(settings_path.clone(), cx);
            view.set_source(source, cx);
            let build_menu = builds.downgrade();
            let build_workspace = workspace.downgrade();
            view.set_build_view(builds.clone().into(), move || {
                build_view::BuildView::toolbar(build_menu.clone(), build_workspace.clone())
            }, cx);
            view.set_code_impact_factory(move |window, cx| {
                cx.new(|cx| code_impact::CodeImpact::new(
                    impact_project.clone(), impact_workspace.clone(), impact_dock.clone(), window, cx,
                )).into()
            }, cx);
            let graph_owners = owners.clone();
            view.set_host_view_factory(PanelKind::CapabilityGraph, move |_, cx| {
                match graph_owners.system_graph_page(cx) {
                    Some(page) => page.into(),
                    None => graph_owners.system_graph(cx).into(),
                }
            }, cx);
            let traces_dock = cx.weak_entity();
            let chart_dock = cx.weak_entity();
            let chart = capture.clone();
            let traces = capture.clone();
            view.set_host_view_factory(PanelKind::ViewAlyzerTraces, move |_, cx| {
                cx.new(|cx| viewalyzer_capture::SourceView::new("traces", PanelKind::ViewAlyzerTraces, traces_dock.clone(), traces.clone(), |capture, cx| {
                    let session = capture.read(cx).session.clone();
                    cx.new(|cx| va_view_session::HostedTraces::new(session, cx)).into()
                }, cx)).into()
            }, cx);
            view.set_host_view_factory(PanelKind::ViewAlyzerTimeline, move |_, cx| cx.new(|cx|
                viewalyzer_capture::SourceView::new("timeline", PanelKind::ViewAlyzerTimeline, chart_dock.clone(), chart.clone(), |capture, cx| {
                    let session = capture.read(cx).session.clone();
                    cx.new(|cx| va_view_session::HostedTimeline::new(session, |cx| {
                        let theme = gpui_component::theme::Theme::global(cx);
                        (theme.font_family.clone(), theme.font_size)
                    }, cx)).into()
                }, cx)).into(), cx);
            let log_owner = cx.weak_entity();
            view.set_host_view_factory(PanelKind::ViewAlyzerLog, move |_, cx| {
                let project = log_project.clone();
                let dock = log_owner.clone();
                cx.new(|cx| viewalyzer_capture::SourceView::new("log", PanelKind::ViewAlyzerLog, dock.clone(), log_sources.clone(), move |capture, cx| {
                    let store = capture.read(cx).log.clone();
                    let project = project.clone();
                    let dock = dock.clone();
                    cx.new(|cx| va_view_session::HostedLog::new(store,
                        move || project.upgrade().and_then(|o| o.root.borrow().clone()),
                        move |cx| { let _ = dock.update(cx, |view, cx| view.close_panel(PanelKind::ViewAlyzerLog.primary(), cx)); },
                        cx)).into()
                }, cx)).into()
            }, cx);
            let instrument_owners = owners.clone();
            view.set_host_view_factory(PanelKind::Instruments, move |window, cx| {
                instrument_owners.instruments(&instruments_panel, window, cx).into()
            }, cx);
            view.reveal_panel(PanelKind::Targets, cx);
        });
        let root = cx.new(|cx| Root::embedded(debugger.clone(), window, cx));
        #[cfg(debug_assertions)]
        let performance = cx.new(|cx| performance::PerformanceOverlay::new(&debugger, cx));
        let subscriptions = vec![
            cx.subscribe(&capture, |this, _, event: &viewalyzer_capture::ShowTimeline, cx| {
                if this.window==event.0{this.debugger.update(cx,|dock,cx|dock.reveal_panel(PanelKind::ViewAlyzerTimeline,cx));}
            }),
            cx.subscribe(&capture, |this, _, event: &viewalyzer_capture::ShowLog, cx| {
                if this.window == event.0 {
                    this.debugger.update(cx, |view, cx| view.reveal_panel(PanelKind::ViewAlyzerLog, cx));
                }
            }),
            cx.subscribe(&capture, |this, _, event: &viewalyzer_capture::ShowTraces, cx| {
                if this.window == event.0 {
                    this.debugger.update(cx, |dock, cx| dock.reveal_panel(PanelKind::ViewAlyzerTraces, cx));
                }
            }),
            cx.observe(&debugger, |this, debugger, cx| {
                // Chips and badges of System Graph follow the Styling radius.
                let radius = debugger.read(cx).view_radius();
                if let Some(graph) = this.owners.system_graph.get().cloned() {
                    graph.update(cx, |graph, cx| graph.set_view_radius(radius, cx));
                }
                let shown = debugger.read(cx).bench_views_shown();
                let graph_shown = debugger.read(cx).panel_is_active(PanelKind::CapabilityGraph);
                if std::mem::replace(&mut this.graph_shown, graph_shown) != graph_shown {
                    let workspace = this.workspace.clone();
                    // The working border stops while no window shows the graph and moves again once one does.
                    let page = graph_shown.then(|| this.owners.chat_panel.get().cloned()).flatten();
                    cx.defer(move |cx| {
                        notify_graph_composer(&workspace, cx);
                        if let Some(page) = page {
                            page.update(cx, |page, cx| page.resume_border(cx));
                        }
                    });
                }
                if std::mem::replace(&mut this.bench_views_shown, shown) && !shown {
                    this.bench_views_closed(cx);
                }
                let graph_open = debugger.read(cx).panel_is_open(PanelKind::CapabilityGraph);
                if std::mem::replace(&mut this.graph_open, graph_open) && !graph_open {
                    graph_view_gone(&this.owners.clone(), Some(cx.entity_id()), cx);
                }
            }),
            cx.observe_in(&builds, window, |_, builds, window, cx| {
                builds.update(cx, |build, cx| build.check_settings_changes(window, cx));
            }),
            cx.subscribe_in(&builds, window, |this, _, event: &build_view::BuildOwner, window, cx| {
                this.project_root = Some(event.0.clone());
                this.owner_missing = true;
                this.load_project(window, cx);
            }),
            cx.subscribe_in(&builds, window, |this, _, event: &build_view::BuildTerminal, window, cx| {
                if let Some(workspace) = this.workspace.upgrade() {
                    if let Some(panel) = workspace.read(cx).panel::<terminal_view::terminal_panel::TerminalPanel>(cx) {
                        panel.update(cx, |panel, cx| panel.show_output_terminal(event.0.clone(), "Build", window, cx));
                    }
                    workspace.update(cx, |workspace, cx| {
                        workspace.open_panel::<terminal_view::terminal_panel::TerminalPanel>(window, cx);
                    });
                }
            }),
            cx.subscribe(&builds, |this, _, event: &build_view::FlashActivity, cx| {
                this.debugger.update(cx, |view, cx| view.set_flash_cancel(event.0.clone(), cx));
            }),
            cx.subscribe_in(&builds, window, |this, _, event: &build_view::PreparedDebug, window, cx| {
                this.debugger.update(cx, |view, cx| {
                    view.offer_build_images(event.0.clone(), cx);
                    match &event.1 {
                        Some(build_view::AfterBuild::Flash(profile)) => view.run_flash_command(profile, true, window, cx),
                        Some(build_view::AfterBuild::Follow(setup, target)) => view.finish_follow_build(setup, target.clone(), cx),
                        None => {}
                    }
                });
            }),
            cx.observe_global::<theme_settings::WorkbenchZoom>(|this, cx| {
                this.debugger.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
            theme_settings::observe_buffer_font_size_adjustment(cx, |this, cx| {
                this.debugger.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
            #[cfg(debug_assertions)]
            cx.subscribe(&performance, |this, _, _: &performance::Changed, cx| {
                this.debugger.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
            cx.subscribe_in(
                &debugger,
                window,
                |this, _, event, window, cx| match event {
                    #[cfg(not(debug_assertions))]
                    DebugEvent::TogglePerformance => {}
                    #[cfg(debug_assertions)]
                    DebugEvent::TogglePerformance => this
                        .performance
                        .update(cx, |overlay, cx| overlay.toggle(window, cx)),
                    DebugEvent::SetupWithAgent => this.builds.update(cx, |view, cx| view.open_setup_agent(window, cx)),
                    DebugEvent::ResetProjectSetup => this.builds.update(cx, |view, cx| view.request_reset(cx)),
                    DebugEvent::ReloadSetup => {
                        this.project_root = None;
                        this.load_project(window, cx);
                    }
                    DebugEvent::OpenLocation(request) => {
                        this.open_source(request.clone(), window, cx)
                    }
                    DebugEvent::OpenFile(path) => {
                        if let Some(workspace) = this.workspace.upgrade() {
                            workspace
                                .update(cx, |workspace, cx| {
                                    workspace.open_abs_path(
                                        path.clone(),
                                        workspace::OpenOptions::default(),
                                        window,
                                        cx,
                                    )
                                })
                                .detach_and_log_err(cx);
                        }
                    }
                    DebugEvent::BuildForImage(setup, target) => {
                        let result = this.builds.update(cx, |view, cx| view.prepare_from_toolbar(&setup.root, build_view::AfterBuild::Follow(setup.clone(), target.clone()), window, cx));
                        if let Err(error) = result { this.debugger.update(cx, |view, cx| view.show_debug_error(format!("{error:#}"), cx)); }
                    }
                    DebugEvent::BuildForFlash(root, profile) => {
                        let result = this.builds.update(cx, |view, cx| view.prepare_from_toolbar(root, build_view::AfterBuild::Flash(profile.clone()), window, cx));
                        if let Err(error) = result { this.debugger.update(cx, |view, cx| view.show_debug_error(format!("{error:#}"), cx)); }
                    }
                    DebugEvent::Flash { plan, skip_confirmation } => {
                        let result = this.builds.update(cx, |view, cx| view.flash(plan.clone(), window, cx));
                        this.debugger.update(cx, |view, cx| match result {
                            Ok(_) => view.remember_flash(plan, *skip_confirmation, cx),
                            Err(error) => view.show_debug_error(format!("{error:#}"), cx),
                        });
                    }
                    DebugEvent::SaveSetup(setup) => {
                        let previous = this.debugger.read(cx).setup_save_base().cloned();
                        let setup = *setup.clone();
                        let generation = this.generation;
                        cx.spawn(async move |this, cx| {
                            let result =
                                cx.background_spawn(async move { save_setup_if_current(setup, previous.as_ref()) }).await;
                            this.update(cx, |this, cx| {
                                if this.generation == generation {
                                    this.debugger.update(cx, |view, cx| view.saved(result, cx));
                                }
                            })
                            .log_err();
                        })
                        .detach();
                    }
                    DebugEvent::PanelClosed(_) => {}
                    DebugEvent::OpenAgentChat(key) => this.reveal_agent_chat(Some(key), window, cx),
                    DebugEvent::ShowAgentChats => this.reveal_agent_chat(None, window, cx),
                    DebugEvent::ArchiveAgentChat(key) => {
                        if let Some(page) = this.owners.system_graph_page(cx) {
                            let key = key.to_string();
                            if let Err(error) = page.update(cx, |page, cx| page.archive_by_key(&key, cx)) {
                                log::debug!("Chat badge: {error}");
                            }
                        }
                    }
                },
            ),
            cx.subscribe_in(&project, window, |this, _, event, window, cx| {
                if matches!(
                    event,
                    project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_)
                ) {
                    this.load_project(window, cx);
                }
            }),
            cx.subscribe_in(
                &workspace,
                window,
                |this, workspace, event, window, cx| match event {
                    workspace::Event::ProjectFileOpened => {
                        let editor = workspace.read(cx).active_item(cx).and_then(|item| item.downcast::<Editor>());
                        this.debugger.update(cx, |view, cx| {
                            view.set_active_source_editor(editor, cx);
                            view.reveal_project_file(cx);
                        });
                    }
                    workspace::Event::ItemAdded { item } => {
                        if let Some(editor) = item.downcast::<Editor>() {
                            this.register_editor(editor, window, cx);
                        }
                    }
                    workspace::Event::ActiveItemChanged => {
                        let editor = this
                            .workspace
                            .upgrade()
                            .and_then(|workspace| workspace.read(cx).active_item(cx))
                            .and_then(|item| item.downcast::<Editor>());
                        this.debugger.update(cx, |view, cx| view.set_active_source_editor(editor.clone(), cx));
                        if let Some(editor) = editor {
                            this.register_editor(editor, window, cx);
                        }
                    }
                    workspace::Event::ItemRemoved { item_id } => {
                        let paths: Vec<_> = this
                            .documents
                            .iter()
                            .filter(|(_, (id, _))| id == item_id)
                            .map(|(path, _)| path.clone())
                            .collect();
                        for path in paths {
                            this.documents.remove(&path);
                            this.debugger
                                .update(cx, |view, cx| view.forget_document(&path, cx));
                        }
                    }
                    _ => {}
                },
            ),
        ];
        let mut host = Self {
            owners,
            builds,
            debugger,
            root,
            #[cfg(debug_assertions)]
            performance,
            workspace: workspace.downgrade(),
            project,
            window: window.window_handle(),
            project_root: None,
            owner_missing: false,
            documents: HashMap::new(),
            generation: 0,
            settings_path: Some(settings_path),
            #[cfg(feature = "automation")]
            automation_motion: Default::default(),
            _subscriptions: subscriptions,
            bench_views_shown: false,
            graph_open: false,
            graph_shown: false,
        };
        cx.defer_in(window, |this, window, cx| this.load_project(window, cx));
        #[cfg(feature = "automation")]
        if let Some(directory) = std::env::var_os("BKPT_ZED_AUTOMATION_DIR") {
            host.watch_automation(PathBuf::from(directory), window, cx);
        }
        host
    }
    fn load_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner_key = self.workspace.upgrade().and_then(|workspace| workspace.read(cx).database_id()).map(|id| format!("bkpt.build_owner.{id:?}"));
        let saved = owner_key.as_ref().and_then(|key| KeyValueStore::global(cx).read_kvp(key).log_err().flatten()).map(PathBuf::from);
        let previous = self.project_root.clone();
        let root = previous.clone().or(saved.clone()).or_else(|| self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|tree| tree.read(cx).abs_path().to_path_buf()));
        if previous.is_some() && root != saved && let (Some(key), Some(root)) = (owner_key, root.as_ref()) {
            let store = KeyValueStore::global(cx);
            let path = root.display().to_string();
            cx.background_spawn(async move { store.write_kvp(key, path).await }).detach_and_log_err(cx);
        }
        let missing = root.as_ref().is_some_and(|root| !self.project.read(cx).visible_worktrees(cx).any(|tree| build_view::normalized_path(tree.read(cx).abs_path().as_ref()) == build_view::normalized_path(root)));
        if missing {
            if let Some(capture)=self.owners.capture.get(){capture.update(cx,|c,cx| c.set_root(None,cx));}
            self.project_root = root.clone();
            self.builds.update(cx, |view, cx| view.set_root(root, window, cx));
            self.owner_missing = true;
            self.debugger.update(cx, |view, cx| view.set_configuration(ConfigurationState::Invalid("The build project folder was removed. Add it back to the workspace before starting another debug session.".into()), cx));
            return;
        }
        let restored = std::mem::take(&mut self.owner_missing);
        if root == self.project_root && !restored {
            return;
        }
        self.project_root = root.clone();
        self.owners.select_root(root.clone(), self.settings_path.as_deref(), cx);
        self.builds.update(cx, |view, cx| view.set_root(root.clone(), window, cx));
        self.generation += 1;
        let generation = self.generation;
        self.documents.clear();
        self.debugger.update(cx, |view, cx| {
            view.set_setup(None, cx);
            view.set_configuration(
                if root.is_some() {
                    ConfigurationState::Loading
                } else {
                    ConfigurationState::NotConfigured
                },
                cx,
            );
        });
        let Some(root) = root else {
            return;
        };
        let settings_path = self.settings_path.clone();
        let previous_toolkit = KeyValueStore::global(cx)
            .read_kvp("bkpt.toolkit_executable")
            .log_err()
            .flatten();
        cx.spawn_in(window, async move |this, cx| {
            let (loaded, result) = cx
                .background_spawn(async move {
                    let loaded = if let Some(path) = &settings_path {
                        preferences::load(path, previous_toolkit.clone()).map(|settings| settings.load_project_tools(Some(&root)))
                    } else {
                        Ok(Default::default())
                    };
                    let result = loaded.clone().and_then(|settings| {
                        let toolkit = if settings_path.is_some() {
                            settings.apply_project_tools(Some(&root)).toolkit_path
                        } else {
                            previous_toolkit.map(PathBuf::from)
                        };
                        load_workspace(&root, toolkit).map_err(|e| e.to_string())
                    });
                    (loaded, result)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                let project_key = project_state_key(&this.project_root);
                this.debugger.update(cx, |view, cx| {
                    if let Some(path) = &this.settings_path {
                        if let Some(parent) = path.parent() {
                            view.persist_layout_at(
                                parent.join(format!("layout-{project_key:016x}.json")),
                            );
                        }
                        view.configure_project_settings(path.clone(), this.project_root.clone(), loaded, cx);
                    }
                    match result {
                        Ok(setup) => view.set_setup(Some(setup), cx),
                        Err(error) => {
                            view.set_configuration(ConfigurationState::Invalid(error), cx)
                        }
                    }
                });
                // Build settings and the debugger load independently. The second
                // completion can safely restore the saved firmware selection.
                this.builds.update(cx, |view, cx| view.restore_build(cx));
                // Restored/open editors may predate the worktree or setup load.
                // Register all of them, including files no debugger navigation has visited.
                let editors = this
                    .workspace
                    .upgrade()
                    .map(|workspace| {
                        workspace
                            .read(cx)
                            .items_of_type::<Editor>(cx)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                for editor in editors {
                    this.register_editor(editor, window, cx);
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }
    fn register_editor(
        &mut self,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.upgrade().and_then(|workspace| workspace.read(cx).active_item(cx))
            .is_some_and(|item| item.item_id() == editor.entity_id()) {
            self.debugger.update(cx, |view, cx| view.set_active_source_editor(Some(editor.clone()), cx));
        }
        let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
            return;
        };
        let Some(path) = buffer
            .read(cx)
            .file()
            .and_then(|file| file.as_local())
            .map(|file| file.abs_path(cx))
        else {
            return;
        };
        let document = if let Some((id, document)) = self
            .documents
            .get(&path)
            .filter(|(id, _)| *id == editor.entity_id())
        {
            let _ = id;
            document.clone()
        } else {
            let document = cx.new(|cx| Document::new(editor.clone(), window, cx));
            self.documents
                .insert(path.clone(), (editor.entity_id(), document.clone()));
            document
        };
        if self.debugger.read(cx).document_registered(&path, &document) {
            return;
        }
        self.debugger
            .update(cx, |view, cx| view.register_document(path, document, cx));
    }
    fn open_source(&mut self, request: SourceRequest, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        // A source edited since the build still opens; the code panel strip
        // says its lines may differ from the built ones.
        let recorded_path = request.recorded.then(|| request.path.clone());
        let available = cx.background_spawn(async move {
            if let Some(path) = recorded_path {
                if !path.is_file() {
                    anyhow::bail!("Recorded source path not found: {}", path.display());
                }
            }
            Ok::<_, anyhow::Error>(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                available.await?;
                let path = this.update(cx, |this, cx| {
                    Workspace::project_path_for_path(this.project.clone(), &request.path, false, cx)
                })?;
                // Invisible worktrees are weakly held by Project until a buffer
                // opens. Keep SDK/Zephyr files outside the project alive here.
                let (worktree, path) = path.await?;
                let open = this.update_in(cx, |this, window, cx| {
                    this.debugger
                        .read(cx)
                        .source_request_current(&request)
                        .then(|| {
                            workspace.update(cx, |workspace, cx| {
                                workspace
                                    .open_path_preview(path, None, false, false, false, window, cx)
                            })
                        })
                })?;
                let result = match open {
                    Some(open) => open.await.map(Some),
                    None => Ok(None),
                };
                drop(worktree);
                result
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                if !this.debugger.read(cx).source_request_current(&request) {
                    return;
                }
                match result {
                    Ok(Some(item)) => {
                        if let Some(editor) = item.downcast::<Editor>() {
                            this.register_editor(editor.clone(), window, cx);
                            if this.debugger.read(cx).source_follows(&request.role) {
                                // A late reply or another core must not switch the user's source tab.
                                workspace.update(cx, |workspace, cx| {
                                    workspace.activate_item(item.as_ref(), true, false, window, cx)
                                });
                                // The cursor names a saved line; unsaved edits can move it.
                                let saved_row = request.cursor.source.line.saturating_sub(1);
                                let row = this
                                    .documents
                                    .values()
                                    .find(|(id, _)| *id == editor.entity_id())
                                    .map_or(saved_row, |(_, document)| {
                                        document.read(cx).current_lines(cx).shown_row(saved_row)
                                    });
                                editor.update(cx, |editor, cx| {
                                    let point = editor.buffer().read(cx).snapshot(cx).clip_point(
                                        language::Point::new(row, 0),
                                        language::Bias::Left,
                                    );
                                    editor.change_selections(
                                        editor::SelectionEffects::scroll(
                                            editor::scroll::Autoscroll::center(),
                                        ),
                                        window,
                                        cx,
                                        |selection| selection.select_ranges([point..point]),
                                    );
                                });
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => this.debugger.update(cx, |view, cx| {
                        view.source_failed(&request, format!("{error:#}"), cx)
                    }),
                }
            })
            .log_err();
        })
        .detach();
    }
}
impl Render for BkptHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme_bridge::sync_scale(window, cx);
        Root::activate(&self.root, window, cx);
        let host = div()
            .id("bkpt-workbench")
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex().flex_col()
            .debug_selector(|| "bkpt-workbench".into())
            .child(div().relative().flex_1().min_h_0().w_full().child(
                div().absolute().inset_0().debug_selector(|| "bkpt-debug-area".into()).child(self.root.clone())
            ));
        #[cfg(debug_assertions)]
        let host = host.when(self.performance.read(cx).enabled, |host| {
            let size = self.performance.read(cx).size(window);
            host.child(
                div()
                    .absolute()
                    .right(va_gpui_kit::theme::sp(12.))
                    .bottom(va_gpui_kit::theme::sp(12.))
                    .w(size.width)
                    .h(size.height)
                    .child(
                        self.performance
                            .clone()
                            .cached(StyleRefinement::default().size_full()),
                    ),
            )
        });
        host.children(Root::render_sheet_layer(window, cx))
            .children(Root::render_dialog_layer(window, cx))
            .children(Root::render_notification_layer(window, cx))
    }
}

#[cfg(test)]
mod tests {
    #[gpui::test]
    fn studio_update_checks_follow_settings_and_the_published_feed(cx: &mut gpui::TestAppContext) {
        use auto_update::studio::{self, AvailableUpdate};
        use gpui::http_client::{FakeHttpClient, Response};
        use serde_json::json;
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        use std::time::Duration;

        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let client = FakeHttpClient::create(move |request| {
            let index = count.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(request.uri().scheme_str(), Some("https"));
                assert_eq!(request.uri().host(), Some("dl.bkptlabs.com"));
                assert_eq!(request.uri().path(), "/analyzed/latest.json");
                let version = match index {
                    0 => "0.1.9",
                    1 => "0.1.8",
                    _ => "0.1.10",
                };
                let mut feed = json!({"product":"analyzed", "version":version, "files":{"future-platform":{}}});
                for (platform, suffix) in [("win", ".exe"), ("mac", ".dmg"), ("linux", ".AppImage")] {
                    let artifact = |ending: &str| json!({
                        "url": format!("https://dl.bkptlabs.com/analyzed/{version}/{platform}/Studio{ending}"),
                        "sha256": "a".repeat(64)
                    });
                    let mut file = artifact(suffix);
                    file["source"] = artifact("-source.tar.gz");
                    file["additional"] = artifact("-additional-sources.zip");
                    feed["files"][platform] = file;
                }
                match index {
                    2 => feed["product"] = json!("viewalyzer"),
                    3 => feed["files"]["linux"]["source"]["sha256"] = json!("bad"),
                    4 => feed["files"]["mac"]["url"] = json!("https://example.org/Studio.dmg"),
                    5 => {
                        feed["pending"] = json!(["mac"]);
                        feed["files"].as_object_mut().expect("files").remove("mac");
                    }
                    7 => return Ok(Response::builder().status(503).body("".into())?),
                    _ => {}
                }
                Ok(Response::new(feed.to_string().into()))
            }
        });
        cx.update(|cx| {
            settings::init(cx);
            cx.set_http_client(client);
            studio::init(Some("0.1.9".into()), cx);
            assert!(auto_update::AutoUpdater::get(cx).is_none());
        });
        let day = Duration::from_secs(86_400);
        for index in 0..8 {
            if index > 0 {
                cx.background_executor.advance_clock(day);
            }
            cx.run_until_parked();
            assert_eq!(requests.load(Ordering::SeqCst), index + 1);
            let update = cx.update(|cx| AvailableUpdate::get(cx));
            let available = match (std::env::consts::OS, std::env::consts::ARCH) {
                ("windows" | "linux", "x86_64") => index >= 5,
                ("macos", "aarch64") => index >= 6,
                _ => false,
            };
            assert_eq!(update, available.then(|| ("0.1.10".into(), "https://bkptlabs.com/analyzed#download")));
        }
        for enabled in [false, true] {
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store.set_user_settings(&json!({"auto_update": enabled}).to_string(), cx).expect("valid setting");
            });
            cx.run_until_parked();
            cx.background_executor.advance_clock(day);
            cx.run_until_parked();
            assert_eq!(requests.load(Ordering::SeqCst), if enabled { 10 } else { 8 });
        }
    }

    #[test]
    fn a_design_file_path_stays_inside_the_project() {
        let root = std::path::Path::new("project");
        assert_eq!(
            super::design_file_in(root, "system-graph/tankguard.system.json").ok(),
            Some(root.join("system-graph").join("tankguard.system.json"))
        );
        for outside in ["", "../other.json", "system-graph/../../other.json", "/etc/passwd", "C:\\other.json", "C:other.json", "board.json:stream", "./x.json"] {
            assert!(super::design_file_in(root, outside).is_err(), "{outside}");
        }
    }

    #[test]
    fn status_paging_reaches_every_test_point_with_one_instrument() {
        let page = |offset: usize| {
            serde_json::json!({
                "total": 1,
                "test_points": {"total": 9, "offset": offset},
                "assignments": {"total": 2, "offset": offset},
                "remembered_instruments": {"total": 1, "offset": offset},
            })
        };
        assert_eq!(super::bench_next_offset(&page(0), 0, 8), Some(8), "the ninth point is on the next page");
        assert_eq!(super::bench_next_offset(&page(8), 8, 8), None);
        let assignments = serde_json::json!({"total": 0, "test_points": {"total": 1}, "assignments": {"total": 3}});
        assert_eq!(super::bench_next_offset(&assignments, 0, 2), Some(2));
        // 32 series with long labels are reached one page at a time.
        let traces = |offset: usize| serde_json::json!({"total": 1, "traces": {"total": 32, "offset": offset}});
        let mut offset = 0;
        let mut pages = 1;
        while let Some(next) = super::bench_next_offset(&traces(offset), offset, 1) {
            offset = next;
            pages += 1;
        }
        assert_eq!(pages, 32);
    }

    #[test]
    fn a_flash_receipt_is_bounded_and_says_what_it_cut() {
        let plan = bkpt_debug_runtime::flash::FlashPlan {
            target_key: [0; 32],
            profile: bkpt_debug_runtime::flash::FlashProfile { name: "Both cores".into(), ..Default::default() },
            root: "project".into(),
            executable: "programmer".into(),
            arguments: (0..200).map(|index| format!("--argument-{index}-{}", "x".repeat(100))).collect(),
            images: vec![],
            kind: "stlink".into(),
            serial: "0671FF".into(),
            build: None,
        };
        let receipt = super::flash_receipt(&plan, true);
        assert_eq!(receipt["arguments_total"], 200);
        assert_eq!(receipt["arguments_truncated"], true);
        let kept = receipt["arguments"].as_array().map(Vec::len).unwrap_or_default();
        assert!(kept > 0 && kept <= super::RECEIPT_ARGUMENTS, "{kept}");
        assert!(receipt.to_string().len() < 8 * 1024);
        assert_eq!(receipt["images_truncated"], false);
        let small = bkpt_debug_runtime::flash::FlashPlan { arguments: vec!["-c".into()], ..plan };
        assert_eq!(super::flash_receipt(&small, false)["arguments_truncated"], false);
    }

    #[test]
    fn a_design_is_read_only_inside_the_project_and_only_up_to_one_mebibyte() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(root.join("system-graph"))?;
        let design = root.join("system-graph").join("board.system.json");
        std::fs::write(&design, "{}")?;
        let (resolved, text) = super::read_design_in(&root, &design)?;
        assert_eq!(text, "{}");
        assert!(resolved.ends_with("board.system.json"));

        let large = root.join("system-graph").join("large.system.json");
        std::fs::write(&large, vec![b' '; 1024 * 1024 + 1])?;
        let refused = super::read_design_in(&root, &large).err().map(|error| error.to_string()).unwrap_or_default();
        assert!(refused.contains("larger than 1 MiB"), "{refused}");

        let folder = root.join("system-graph");
        // Windows refuses to open a folder as a file; Unix opens it and the check refuses it.
        assert!(super::read_design_in(&root, &folder).is_err());

        let outside = directory.path().join("outside.system.json");
        std::fs::write(&outside, "{}")?;
        let link = root.join("system-graph").join("link.system.json");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &link).is_ok();
        // Creating a link can need Developer Mode on Windows; without it the case is skipped.
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&outside, &link).is_ok();
        if linked {
            let refused = super::read_design_in(&root, &link).err().map(|error| error.to_string()).unwrap_or_default();
            assert!(refused.contains("inside the project folder"), "{refused}");
        }
        Ok(())
    }

    #[test]
    fn a_design_swapped_after_validation_is_never_linked() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        std::fs::create_dir_all(&root)?;
        let design = root.join("board.system.json");
        std::fs::write(&design, r#"{"name":"validated"}"#)?;
        let (resolved, validated) = super::read_design_in(&root, &design)?;
        assert!(super::still_the_validated_design(&root, &resolved, &validated).is_ok());
        assert_eq!(super::design_digest(&validated), super::design_digest(r#"{"name":"validated"}"#));

        // Replaced between validation and linking: the graph opened from the
        // validated text, and the link is refused.
        std::fs::write(&design, r#"{"name":"swapped"}"#)?;
        let refused = super::still_the_validated_design(&root, &resolved, &validated)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(refused.contains("changed on disk after it was validated"), "{refused}");

        // Retargeted out of the project: refused as outside, not followed.
        std::fs::remove_file(&design)?;
        let outside = directory.path().join("outside.system.json");
        std::fs::write(&outside, &validated)?;
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &design).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&outside, &design).is_ok();
        let refused = super::still_the_validated_design(&root, &resolved, &validated);
        assert!(refused.is_err(), "a missing or retargeted file is never linked (link created: {linked})");
        Ok(())
    }

    #[test]
    fn performance_actions_follow_build_mode() {
        let names = gpui::generate_list_of_all_registered_actions()
            .map(|action| action.name).collect::<Vec<_>>();
        assert!(names.contains(&"bkpt::OpenSetup"));
        for name in ["bkpt::TogglePerformance", "bkpt::ResetPerformance", "bkpt::CopyPerformance"] {
            assert_eq!(names.contains(&name), cfg!(debug_assertions), "{name}");
        }
    }

    #[test]
    fn two_windows_on_one_project_share_its_owners_and_another_project_gets_its_own() {
        use std::{collections::HashMap, rc::Rc};
        let mut registry = HashMap::new();
        let project = gpui::EntityId::from(1u64);
        let other = gpui::EntityId::from(2u64);
        let first = super::shared_owners(&mut registry, project, || "first window");
        let second = super::shared_owners(&mut registry, project, || "second window");
        assert!(Rc::ptr_eq(&first, &second));
        assert_eq!(*second, "first window");
        let separate = super::shared_owners(&mut registry, other, || "other project");
        assert!(!Rc::ptr_eq(&first, &separate));
        // Cleanup finds the owners directly by the project while any window keeps them.
        drop(first);
        assert!(registry.get(&project).and_then(std::rc::Weak::upgrade).is_some());
        drop(second);
        let reopened = super::shared_owners(&mut registry, project, || "reopened");
        assert_eq!(*reopened, "reopened");
        assert_eq!(registry.len(), 2);
    }
}
