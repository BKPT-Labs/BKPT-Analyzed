// SPDX-License-Identifier: GPL-3.0-or-later
use crate::capability_graph::CapabilityGraphView;
use anyhow::{Result, ensure};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
};
use serde::Deserialize;
use std::{io::Read, rc::Rc, sync::Arc};
use util::ResultExt as _;
use va_gpui_kit::theme::{current_palette, sp};

pub(crate) mod chat_panel;
pub(crate) use context_panel::query_anchor;
mod context_map;
pub(crate) mod changes;
mod context_panel;
mod diagram_list;
pub(crate) use bkpt_system_graph::declared;
pub(super) mod bench;
mod catalog;
mod catalog_packs;
mod document;
pub(crate) mod edit_mode;

pub(super) async fn system_engine(args: &[String], design: &str) -> Result<Vec<u8>> {
    let engine = system_engine_path().await?;
    bkpt_toolkit_client::system::run(&engine, args, design).await
}

pub(super) async fn system_engine_schema() -> Result<Vec<u8>> {
    let engine = system_engine_path().await?;
    bkpt_toolkit_client::system::schema(&engine).await
}

/// The engine Studio runs and what it says it can do, resolved as every
/// other engine call resolves it. Reads the settings, so call it off the
/// UI thread.
pub(super) async fn system_engine_capabilities() -> Result<(std::path::PathBuf, bkpt_toolkit_client::system::Capabilities)> {
    let engine = system_engine_path().await?;
    let known = bkpt_toolkit_client::system::capabilities(&engine).await?;
    Ok((engine, known))
}

/// Reads the application settings, so call it off the UI thread.
async fn system_engine_path() -> Result<std::path::PathBuf> {
    use bkpt_toolkit_client::system::supports_studio_graph;
    // This is an operator-selected installation. Opening third-party JSON must never
    // give its directory or a workspace-local debug configuration executable discovery privileges.
    let path = crate::preferences::path();
    let mut setup = bkpt_debug_runtime::config::Setup::draft(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("Missing application settings directory"))?
            .to_owned(),
    );
    let beside = |toolkit: std::path::PathBuf| {
        toolkit.with_file_name(format!("bkpt-system{}", std::env::consts::EXE_SUFFIX))
    };
    let selected = bkpt_debug_runtime::app_settings::AppSettings::load(&path)
        .map_err(anyhow::Error::msg)?
        .toolkit_path;
    let overridden = selected.is_some();
    setup.app_toolkit = selected;
    let selected = setup.engine().map(beside).map_err(anyhow::Error::msg);
    let mut problem = None;
    if let Ok(engine) = &selected && engine.is_file() {
        match supports_studio_graph(engine).await {
            Ok(true) => return design_engine(engine.clone(), true, overridden, None),
            Ok(false) => problem = Some(anyhow::anyhow!(
                "{} lacks Studio's project --exploratory or paged review-map commands",
                plain_path(engine).display()
            )),
            Err(error) => problem = Some(error.context(format!("Check graph engine {}", plain_path(engine).display()))),
        }
    }

    let bundled = bkpt_debug_runtime::config::bundled_toolkit(&std::env::current_exe()?)
        .map_err(anyhow::Error::msg)?
        .map(beside)
        .filter(|own| Some(own) != selected.as_ref().ok() && own.is_file());
    if let Some(own) = bundled {
        let failure = || {
            if let Some(error) = &problem {
                format!("{error:#}")
            } else {
                match &selected {
                    Ok(path) => format!("Graph engine missing at {}", plain_path(path).display()),
                    Err(error) => error.to_string(),
                }
            }
        };
        match supports_studio_graph(&own).await {
            Ok(true) => return match selected {
                Ok(engine) => design_engine(engine, false, true, Some(own)),
                Err(_) => Ok(own),
            },
            Ok(false) => anyhow::bail!("{}. Bundled graph engine {} also lacks the commands required by Studio.", failure(), plain_path(&own).display()),
            Err(error) => return Err(error.context(format!("{}. Could not check bundled graph engine {}", failure(), plain_path(&own).display()))),
        }
    }
    if let Some(error) = problem {
        return Err(error.context("Update the Toolkit for this Studio build"));
    }
    design_engine(selected?, false, overridden, None)
}

/// Which design engine to run. A Toolkit selected under Setup > Tools > BKPT Tools can
/// predate the design engine. The copy installed with Studio is the
/// application's own, so falling back to it gives the opened JSON and the
/// workspace no say in what runs.
fn design_engine(
    engine: std::path::PathBuf,
    compatible: bool,
    overridden: bool,
    own: Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf> {
    if compatible || !overridden {
        return Ok(engine);
    }
    own.ok_or_else(|| {
        let folder = engine.parent().unwrap_or(&engine).to_string_lossy();
        anyhow::anyhow!(
            "The BKPT Toolkit selected under Setup > Tools > BKPT Tools ({}) has no system design engine (bkpt-system). Update that Toolkit, or clear the BKPT override so Studio uses its own.",
            folder.trim_start_matches(r"\\?\")
        )
    })
}

pub(crate) mod query;

mod drawing;
mod explorer;
mod inside;
mod layers;
pub(crate) use bkpt_system_graph::links_file;
mod chips;
mod look;
pub(crate) use look::segmented;
use bkpt_system_graph::model;
mod node_chat;
mod proposals;
pub(crate) mod test_points;
use bkpt_system_graph::topology;
pub(crate) use bkpt_system_graph::view_file;
use bkpt_system_graph::icon;
use model::*;

const REMOTE_PROJECT: &str = "This project is remote. Files are linked only in a local project.";
const NO_OPEN_DESIGN: &str = "Open a system design first.";
const OUTSIDE_PROJECT: &str =
    "The design file is outside the open project folders, so no links file is written for it.";

pub(super) use bkpt_system_graph::sidecar::plain_path;

/// What a typed name is for.
pub(super) enum Purpose {
    /// A module, a layer or a group of the view, by its view node.
    Rename(String),
    /// Occurrences of the open layer.
    Group(Vec<String>),
    /// A module added by hand inside this occurrence.
    AddModule(String),
    /// A point added by hand on this occurrence.
    AddPoint(String),
    /// Why a recorded wire, by its owner and id, is not there; asked from
    /// the picture drawn with the links file `seen`.
    Dispute { owner: String, relation: String, seen: declared::Seen },
    /// A new name for the module or point added by hand that a pane row
    /// showed, as it was in the links file `seen`.
    Relabel { at: declared::EntryRef, current: String, seen: declared::Seen },
    /// The engineer's name for a row of the Diagram of the layer `parent`
    /// holding the modules `members`, and its name now if it has one.
    NameRow { parent: String, members: Vec<String>, current: Option<String> },
}

/// The inline name field in the tools row.
struct Naming {
    purpose: Purpose,
    label: String,
    input: Entity<InputState>,
    /// The first point of a module added by hand.
    second: Option<Entity<InputState>>,
    /// A probe lead can sit on the point being added.
    probe: bool,
    /// The module or point being added does not exist yet. Edit mode
    /// starts it planned; outside edit mode it exists.
    planned: bool,
    /// What the module or point being added should do, in edit mode.
    intent: Option<Entity<InputState>>,
    _events: Subscription,
}

/// Connecting two points by hand: the point it starts from, then the module
/// picked in the Diagram, whose points are offered next.
struct Connecting {
    /// The design the connection began in; opening another ends it.
    design: Option<(std::path::PathBuf, String)>,
    from: Option<declared::End>,
    /// The module the connection starts in, whose points are offered first.
    start: String,
    to: Option<String>,
    kind: declared::Kind,
    /// Narrows the points offered in the detail pane.
    filter: Entity<InputState>,
    /// The connection does not exist yet: the default in edit mode.
    planned: bool,
    /// What the connection should carry or do, in edit mode.
    intent: Option<Entity<InputState>>,
    _filtering: Subscription,
}

/// The connection by hand as the detail pane offers it.
#[derive(Clone)]
pub(super) struct ConnectShown {
    pub(super) prompt: SharedString,
    /// `(contact, label)` of the points that match the filter, every one.
    pub(super) points: Rc<[(String, String)]>,
    pub(super) filter: Entity<InputState>,
    pub(super) flow: bool,
    /// No module to choose points from yet: pick one in the Diagram.
    pub(super) waiting: bool,
    /// In edit mode: whether it is planned, and its intent field.
    pub(super) planned: Option<bool>,
    pub(super) intent: Option<Entity<InputState>>,
}

pub struct SystemGraphView {
    document: document::State,
    catalog: catalog::State,
    catalog_packs: catalog_packs::State,
    /// The project's bench. This view shows it and places its leads.
    bench: Entity<crate::bench_runtime::BenchRuntime>,
    _bench_changes: Subscription,
    test_points: test_points::Cache,
    /// The hookups the engineer confirmed in this session.
    confirmed: test_points::Confirmed,
    project: Entity<project::Project>,
    assembly: Option<Arc<Assembly>>,
    route: Vec<String>,
    /// The layer open below the last module of the route.
    inside: inside::Opened,
    selected: Option<String>,
    silicon: Option<Entity<CapabilityGraphView>>,
    show_chip: bool,
    wiring_detail: bool,
    topology: topology::Cache,
    /// The recorded structure with the engineer's names, for the Tree tab.
    wiring: topology::Cache,
    wiring_names: (std::sync::Weak<view_file::ViewFile>, Arc<view_file::ViewFile>),
    /// Session view state: list hidden modules again, drawn dim.
    show_hidden: bool,
    naming: Option<Naming>,
    connecting: Option<Connecting>,
    explorer: explorer::State,
    layer_canvas: layers::State,
    /// What the detail pane shows is linked to its module, and the modules
    /// agent conversations were opened about.
    context: context_panel::State,
    /// The proposals of the links file the header counts and the list shows.
    proposals: proposals::State,
    diagram_list: diagram_list::State,
    changes: changes::State,
    /// The chips of the workspace that have a capability catalog.
    chips: chips::State,
    /// What the next chat message would carry as context, from the
    /// selection drawn last. The chat reads it; the graph never reads the chat.
    pub(crate) selection: Rc<[chat_panel::ContextChip]>,
    selection_draft: Option<Vec<chat_panel::ContextChip>>,
    /// Where modules, wires and linked files were drawn last, for the
    /// chat's marks over the graph.
    pub(crate) shapes: Rc<chat_panel::Shapes>,
    pub(crate) selection_revision: u64,
    selection_design: Option<(std::path::PathBuf, String)>,
    /// The chat box open on one node of a picture, and unsent words.
    node_chat: node_chat::State,
    /// The corner radius the debugger's Styling menu sets, pushed by the
    /// host when it changes; chips and badges of this view use it.
    pub(crate) view_radius: f32,
    error: Option<String>,
    /// The message there that says why an action was refused.
    refusal: Option<String>,
    open_task: Option<Task<anyhow::Result<()>>>,
    /// Edit mode, the engine's capabilities and the intent being edited.
    edit: edit_mode::State,
}
/// What is still to say once an action worked: a warning about the design, but
/// not why an earlier action was refused.
fn after_success(shown: Option<String>, refusal: Option<String>) -> Option<String> {
    shown.filter(|shown| refusal.as_ref() != Some(shown))
}

impl SystemGraphView {
    /// Says why an action was refused, until one works.
    pub(super) fn refuse(&mut self, reason: impl Into<String>, cx: &mut Context<Self>) {
        self.refusal = Some(reason.into());
        self.error = self.refusal.clone();
        cx.notify();
    }

    /// An action worked, so what another was refused for is no news any more.
    pub(super) fn worked(&mut self, cx: &mut Context<Self>) {
        self.error = after_success(self.error.take(), self.refusal.take());
        cx.notify();
    }

    /// The nearest recorded occurrence on the route. A group the engineer
    /// made is not part of the recorded graph, so it stands for its layer.
    pub(super) fn current_instance(&self) -> Option<&str> {
        self.route
            .iter()
            .rev()
            .map(String::as_str)
            .find(|id| !self.is_group(id))
    }

    /// Why "Draw a new icon with agent…" cannot run: the agent's file tools
    /// work inside the open project folders of a local project.
    pub(super) fn icon_draw_blocker(&self, cx: &App) -> Option<&'static str> {
        if !self.project.read(cx).is_local() {
            return Some("needs a local project");
        }
        let Some(folder) = self.icons_folder() else {
            return Some("save the graph first");
        };
        self.icon_project_folder(&folder, cx)
            .is_none()
            .then_some("the graph is outside the open folders")
    }

    /// The icons folder beside the graph and its view file.
    fn icons_folder(&self) -> Option<std::path::PathBuf> {
        Some(self.document.view_path()?.parent()?.join("icons"))
    }

    fn icon_project_folder(&self, folder: &std::path::Path, cx: &App) -> Option<std::path::PathBuf> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).abs_path().to_path_buf())
            .find(|root| folder.starts_with(root))
    }

    pub(super) fn draw_icon(&mut self, subject: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.icon_draw_blocker(cx).is_some() {
            return;
        }
        let Some(icons_folder) = self.icons_folder() else {
            return;
        };
        let Some(project_folder) = self.icon_project_folder(&icons_folder, cx) else {
            return;
        };
        window.dispatch_action(
            Box::new(zed_actions::agent::DrawBkptSystemIcon {
                project_folder,
                icons_folder,
                subject,
            }),
            cx,
        );
    }

    /// The picture drawn for a layer or group: its chosen icon when that
    /// resolves, otherwise none and the default picture.
    fn glyph(&self, node: &str) -> Option<Arc<icon::Icon>> {
        match self.topology.latest().icon(node)? {
            icon::IconRef::Premade(name) => icon::premade(name),
            icon::IconRef::File(file) => self.document.icons.icons.get(file).cloned(),
        }
    }

    /// Chosen icon files that are not in the icons folder or do not parse.
    /// They fall back to the default picture and go in the report.
    fn missing_icons(&self) -> Vec<view_file::Issue> {
        let set = &self.document.icons;
        let mut missing: Vec<view_file::Issue> = self
            .topology
            .latest()
            .icon_choices()
            .filter_map(|(node, reference, entry)| {
                let icon::IconRef::File(file) = reference else {
                    return None;
                };
                if set.icons.contains_key(file) {
                    return None;
                }
                let reason = set
                    .refused
                    .get(file)
                    .map_or_else(|| "it is not in the icons folder".to_owned(), Clone::clone);
                Some(view_file::Issue {
                    entry: view_file::EntryRef {
                        section: view_file::Section::Icon,
                        index: entry,
                        member: None,
                    },
                    text: format!(
                        "The icon icons/{file} for {} is not shown: {reason}",
                        self.topology.latest().layer_label(node)
                    ),
                })
            })
            .collect();
        missing.sort_by_key(|issue| issue.entry.index);
        missing
    }

    fn open_is_group(&self) -> bool {
        self.route
            .last()
            .is_some_and(|id| self.is_group(id))
    }

    /// Only the view knows what is a group: a recorded id may also begin
    /// with `~`. The topology last built is the one on screen.
    fn is_group(&self, id: &str) -> bool {
        self.topology.latest().group(id).is_some()
    }
    /// The view of the open graph: the recorded graph with the engineer's
    /// names, groups and hidden items applied.
    fn topology(&mut self, assembly: &Arc<Assembly>) -> Arc<topology::Topology> {
        self.topology
            .viewed(assembly, &self.document.view, self.show_hidden)
    }

    /// The recorded tree with the engineer's names only: groups and hidden
    /// modules never change what the Tree tab says is wired to what.
    fn wiring_topology(&mut self, assembly: &Arc<Assembly>) -> Arc<topology::Topology> {
        if self.wiring_names.0.as_ptr() != Arc::as_ptr(&self.document.view) {
            self.wiring_names = (
                Arc::downgrade(&self.document.view),
                Arc::new(view_file::names_only(&self.document.view)),
            );
        }
        self.wiring.viewed(assembly, &self.wiring_names.1, false)
    }

    /// The project folder a design file is written into and validated from.
    pub(super) fn project_folder(&self, cx: &App) -> Option<std::path::PathBuf> {
        catalog::settings_root(&self.project, cx)
    }

    /// The open local project folder that holds the design file. Links are
    /// resolved against it and its links file is written there. `None`
    /// for a remote project, a design not saved yet, or one outside every
    /// open folder.
    pub(super) fn design_root(&self, cx: &App) -> Option<std::path::PathBuf> {
        let project = self.project.read(cx);
        if !project.is_local() {
            return None;
        }
        let design = plain_path(self.document.source_path()?);
        project
            .visible_worktrees(cx)
            .filter(|tree| !tree.read(cx).is_single_file())
            .map(|tree| tree.read(cx).abs_path().to_path_buf())
            .filter(|root| design.starts_with(plain_path(root)))
            .max_by_key(|root| root.components().count())
    }

    /// Why files cannot be linked to the open design, if they cannot.
    pub(super) fn links_blocker(&self, cx: &App) -> Option<&'static str> {
        if !self.project.read(cx).is_local() {
            return Some(REMOTE_PROJECT);
        }
        if self.document.source_path().is_none() {
            return Some(NO_OPEN_DESIGN);
        }
        self.design_root(cx).is_none().then_some(OUTSIDE_PROJECT)
    }

    pub(super) fn portable_source(&self) -> Option<Arc<str>> {
        self.document.design()
    }
    pub fn new(
        project: Entity<project::Project>,
        bench: Entity<crate::bench_runtime::BenchRuntime>,
        cx: &mut Context<Self>,
    ) -> Self {
        let document = document::State::new(&project, cx);
        let changes = changes::State::watch(&project, cx);
        // Only the markers show the bench, so the graph is drawn again only
        // when what they say changed, never for a status line.
        let bench_changes = cx.observe(&bench, |view, _, cx| {
            if view.document.view.known_assignments().next().is_none() {
                return;
            }
            let before = view.test_point_markers(cx);
            let revision = &view.test_points.bench_revision;
            revision.set(revision.get().wrapping_add(1));
            if *view.test_point_markers(cx) != *before {
                cx.notify()
            }
        });
        let mut view = Self {
            bench,
            _bench_changes: bench_changes,
            test_points: Default::default(),
            confirmed: Default::default(),
            document,
            catalog: Default::default(),
            catalog_packs: catalog_packs::State::watch(cx),
            project,
            assembly: None,
            route: Vec::new(),
            inside: Default::default(),
            selected: None,
            silicon: None,
            show_chip: false,
            wiring_detail: false,
            topology: Default::default(),
            wiring: Default::default(),
            wiring_names: Default::default(),
            show_hidden: false,
            naming: None,
            connecting: None,
            explorer: Default::default(),
            layer_canvas: Default::default(),
            context: Default::default(),
            proposals: Default::default(),
            diagram_list: Default::default(),
            changes,
            chips: Default::default(),
            selection: Rc::from([]),
            selection_draft: None,
            shapes: Rc::default(),
            selection_revision: 0,
            node_chat: node_chat::State::default(),
            selection_design: None,
            view_radius: va_gpui_kit::theme::PANE_RADIUS,
            error: None,
            refusal: None,
            open_task: None,
            edit: Default::default(),
        };
        view.check_engine(cx);
        view.initialize_document(cx);
        view.watch_graph_files(cx);
        view
    }
    fn install(&mut self, result: Result<Assembly>) {
        match result {
            Ok(a) => {
                self.document.epoch += 1;
                self.route = vec![a.root.clone()];
                self.inside = Default::default();
                self.assembly = Some(Arc::new(a));
                self.settle_bench_picture();
                self.error = None;
                self.naming = None;
                self.edit.forget_document();
                self.selected = None;
                self.show_chip = false;
                self.wiring_detail = false;
                self.topology = Default::default();
                self.explorer = Default::default();
                self.layer_canvas = Default::default();
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }
    /// The same design drawn again with other hand edits: the open layer,
    /// the zoom, the pan and the picked modules stay where they still exist.
    fn install_reprojected(&mut self, assembly: Assembly) {
        self.layer_canvas.carry_across_revision();
        self.assembly = Some(Arc::new(assembly));
        self.settle_bench_picture();
        self.topology = Default::default();
        self.wiring = Default::default();
        self.settle_route();
        self.invalidate_context();
    }

    /// Opens the layer of a module a chat was about.
    pub(crate) fn show_module(&mut self, instance: &str, cx: &mut Context<Self>) {
        if self.assembly.as_ref().is_some_and(|assembly| assembly.scene(inside::owner(instance)).is_some()) {
            self.navigate(instance);
            cx.notify();
        }
    }

    /// Opens a module, a group, or a layer below one by its key.
    fn navigate(&mut self, id: &str) {
        let Some(assembly) = self.assembly.clone() else {
            return;
        };
        let source = self.source(&assembly);
        if let Some((route, stops)) = source.way(id) {
            self.clear_flow_selection();
            // A group is a view of its modules: it has no wiring of its own
            // to show.
            if source.topology.group(id).is_some() {
                self.wiring_detail = false;
            }
            self.show_chip = false;
            self.explorer.selected_part = None;
            self.explorer.reveal(&route);
            self.route = route;
            self.open_below(stops);
            self.selected = None;
            self.naming = None;
        }
    }

    /// Opens the name field for a rename or a new group.
    pub(super) fn start_naming(
        &mut self,
        purpose: Purpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(assembly) = self.assembly.clone() else {
            return;
        };
        let topology = self.topology(&assembly);
        let (label, value, placeholder) = match &purpose {
            Purpose::Rename(node) if topology.group(node).is_some() => (
                "Rename group".to_owned(),
                topology.layer_label(node).to_owned(),
                "Group name",
            ),
            Purpose::Rename(node) => (
                format!("Rename {}", topology.layer_label(node)),
                topology.layer_label(node).to_owned(),
                "Name",
            ),
            Purpose::Group(members) => (
                format!("Group {} modules as", members.len()),
                String::new(),
                "Group name",
            ),
            Purpose::AddModule(parent) => (
                format!("Add a module in {}", topology.layer_label(parent)),
                String::new(),
                "Module name",
            ),
            Purpose::AddPoint(occurrence) => (
                format!("Add a pin or connection on {}", topology.layer_label(occurrence)),
                String::new(),
                "Name, such as PA5 or VIN",
            ),
            Purpose::Dispute { relation, .. } => (
                format!("Remove the recorded wire {relation} because"),
                String::new(),
                "Reason, such as not fitted on this build",
            ),
            Purpose::Relabel { current, .. } => ("Rename".to_owned(), current.clone(), "Name"),
            Purpose::NameRow { current: Some(current), .. } => ("Rename row".to_owned(), current.clone(), "Row name"),
            Purpose::NameRow { current: None, .. } => ("Name row".to_owned(), String::new(), "Row name"),
        };
        let second = matches!(purpose, Purpose::AddModule(_)).then(|| {
            cx.new(|cx| InputState::new(window, cx).placeholder("First pin or connection (optional)"))
        });
        let adding = matches!(purpose, Purpose::AddModule(_) | Purpose::AddPoint(_));
        let editing = adding && self.edit_mode();
        let intent = editing.then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Intent (optional)")));
        let input = cx.new(|cx| {
            let state = InputState::new(window, cx).placeholder(placeholder);
            if value.is_empty() {
                state
            } else {
                state.default_value(value)
            }
        });
        input.focus_handle(cx).focus(window, cx);
        let events = cx.subscribe(&input, |view, _, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                view.apply_naming(cx);
            }
        });
        self.connecting = None;
        self.naming = Some(Naming {
            purpose,
            label,
            input,
            second,
            probe: true,
            planned: editing,
            intent,
            _events: events,
        });
        cx.notify();
    }

    /// Starts connecting a point of `module` to another point by hand.
    pub(super) fn start_connecting(&mut self, module: String, from: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Type to narrow the list"));
        filter.focus_handle(cx).focus(window, cx);
        let filtering = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                cx.notify();
            }
        });
        self.naming = None;
        let editing = self.edit_mode();
        let intent = editing.then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Intent (optional)")));
        self.connecting = Some(Connecting {
            design: self.design_identity(),
            from: from.map(|contact| declared::End { occurrence: module.clone(), contact }),
            start: module,
            to: None,
            kind: declared::Kind::Wire,
            filter,
            planned: editing,
            intent,
            _filtering: filtering,
        });
        cx.notify();
    }

    /// The step of a connection by hand and the points it offers, filtered
    /// by what the engineer typed.
    pub(in crate::system_graph) fn connect_shown(&self, assembly: &Assembly, cx: &App) -> Option<ConnectShown> {
        let connecting = self.connecting.as_ref()?;
        let topology = self.topology.latest();
        let name = |id: &str| topology.layer_label(id).to_owned();
        let (prompt, offered) = match (&connecting.from, &connecting.to) {
            (None, _) => (
                format!("Connect from {}: choose a pin or connection", name(&connecting.start)),
                Some(connecting.start.as_str()),
            ),
            (Some(from), None) => (
                format!("Connect {} {} to: pick a module in the Diagram", name(&from.occurrence), from.contact),
                None,
            ),
            (Some(from), Some(to)) => (
                format!("Connect {} {} to a pin or connection of {}", name(&from.occurrence), from.contact, name(to)),
                Some(to.as_str()),
            ),
        };
        let wanted = connecting.filter.read(cx).value().trim().to_lowercase();
        let points: Rc<[(String, String)]> = offered
            .and_then(|occurrence| assembly.scene(occurrence))
            .map(|scene| {
                scene
                    .contacts
                    .iter()
                    .map(|contact| {
                        let label = if contact.label.is_empty() || contact.label == contact.id {
                            contact.id.clone()
                        } else {
                            format!("{} {}", contact.id, contact.label)
                        };
                        (contact.id.clone(), label)
                    })
                    .filter(|(_, label)| wanted.is_empty() || label.to_lowercase().contains(&wanted))
                    .collect()
            })
            .unwrap_or_else(|| Rc::from([]));
        Some(ConnectShown {
            prompt: prompt.into(),
            points,
            filter: connecting.filter.clone(),
            flow: connecting.kind == declared::Kind::Flow,
            waiting: offered.is_none(),
            planned: connecting.intent.is_some().then_some(connecting.planned),
            intent: connecting.intent.clone(),
        })
    }

    /// Switches what is being added or connected between planned and
    /// "already exists".
    pub(super) fn toggle_planned(&mut self, cx: &mut Context<Self>) {
        if let Some(naming) = &mut self.naming {
            naming.planned = !naming.planned;
        } else if let Some(connecting) = &mut self.connecting {
            connecting.planned = !connecting.planned;
        }
        cx.notify();
    }

    pub(super) fn toggle_connect_kind(&mut self, cx: &mut Context<Self>) {
        if let Some(connecting) = &mut self.connecting {
            connecting.kind = match connecting.kind {
                declared::Kind::Wire => declared::Kind::Flow,
                declared::Kind::Flow => declared::Kind::Wire,
            };
        }
        cx.notify();
    }

    pub(super) fn cancel_connecting(&mut self, cx: &mut Context<Self>) {
        self.connecting = None;
        cx.notify();
    }

    /// Where a connection by hand stands, for the automation report.
    #[cfg(feature = "automation")]
    pub(crate) fn connecting_report(&self) -> serde_json::Value {
        match &self.connecting {
            None => serde_json::Value::Null,
            Some(connecting) => serde_json::json!({
                "start": connecting.start,
                "from": connecting.from.as_ref().map(|end| [&end.occurrence, &end.contact]),
                "to": connecting.to,
                "kind": if connecting.kind == declared::Kind::Flow { "flow" } else { "wire" },
                "planned": connecting.planned,
            }),
        }
    }

    /// The `system-graph-edit` automation hook: the same hand edits as the
    /// Diagram's menus and the detail pane, by the engineer.
    #[cfg(feature = "automation")]
    pub(crate) fn automate_edit(&mut self, request: &serde_json::Value, window: &mut Window, cx: &mut Context<Self>) -> std::result::Result<serde_json::Value, String> {
        let field = |key: &str| request[key].as_str().map(str::to_owned).ok_or(format!("system-graph-edit needs {key}"));
        let end = |key: &str| -> std::result::Result<declared::End, String> {
            Ok(declared::End {
                occurrence: request[key]["occurrence"].as_str().ok_or(format!("{key} needs occurrence"))?.to_owned(),
                contact: request[key]["contact"].as_str().ok_or(format!("{key} needs contact"))?.to_owned(),
            })
        };
        // In edit mode what is added is planned unless the request says.
        let planned = request["planned"].as_bool().unwrap_or_else(|| self.edit_mode());
        let intent = request["intent"].as_str().map(str::to_owned);
        let op = match request["op"].as_str().unwrap_or_default() {
            "edit_mode" => {
                let on = request["on"].as_bool().ok_or("edit_mode needs on: true or false")?;
                let refused = self.set_edit_mode(on, cx).err();
                return Ok(serde_json::json!({"on": self.edit_mode(), "error": refused}));
            }
            "edit_report" => {
                let mut report = self.edit_report();
                report["lines"] = self.edit_lines_report(request["conversation"].as_str(), cx);
                return Ok(report);
            }
            "draft_read" | "draft_list" | "draft_keep" | "draft_discard" => return Ok(self.automate_draft(request, cx)),
            "start_design" => {
                let refused = self.start_design(field("name")?, window, cx).err();
                return Ok(serde_json::json!({"queued": refused.is_none(), "error": refused}));
            }
            "undo" => {
                let undone = self.undo_edit(cx);
                return Ok(serde_json::json!({"undone": undone, "error": (!undone).then(|| self.error.clone()).flatten()}));
            }
            "set_intent" => declared::EditOp::SetIntent {
                element: declared::Element {
                    occurrence: field("occurrence")?,
                    contact: request["contact"].as_str().map(str::to_owned),
                    relation: request["relation"].as_str().map(str::to_owned),
                },
                intent: match &request["intent"] {
                    serde_json::Value::Null => None,
                    serde_json::Value::String(text) => Some(text.clone()),
                    _ => return Err("set_intent needs intent: a string, or null to clear it".to_owned()),
                },
            },
            "accept_source" | "dismiss_source" => {
                let review = if request["op"] == "accept_source" { "accepted" } else { "disputed" };
                self.automate_review_source(&field("source")?, review, cx)?;
                return Ok(serde_json::json!({"queued": true}));
            }
            "open_proposal" => {
                self.automate_open_proposal(&field("entry")?, cx)?;
                return Ok(serde_json::json!({"opened": true}));
            }
            "add_module" => declared::EditOp::AddModule {
                parent: field("parent")?,
                label: field("label")?,
                point: request["point"].as_str().map(str::to_owned),
                planned,
                intent,
            },
            "add_point" => declared::EditOp::AddPoint {
                occurrence: field("occurrence")?,
                label: field("label")?,
                probe: request["probe"].as_bool().unwrap_or(true),
                planned,
                intent,
            },
            "connect" => declared::EditOp::Connect {
                from: end("from")?,
                to: end("to")?,
                kind: request["kind"]
                    .as_str()
                    .map_or(Some(declared::Kind::Wire), declared::Kind::parse)
                    .ok_or("kind is wire or flow")?,
                planned,
                intent,
            },
            "dispute" => declared::EditOp::Dispute {
                owner: field("owner")?,
                relation: field("relation")?,
                reason: field("reason")?,
            },
            "accept" => declared::EditOp::Accept(declared::Which::Id(field("id")?)),
            "dismiss" => declared::EditOp::Dismiss(declared::Which::Id(field("id")?)),
            "remove" => declared::EditOp::Remove(declared::Which::Id(field("id")?)),
            "relabel" => declared::EditOp::Relabel(declared::Which::Id(field("id")?), field("label")?),
            op @ ("name_row" | "unname_row") => {
                let band = request["band"].as_u64().and_then(|band| usize::try_from(band).ok()).ok_or("system-graph-edit needs band")?;
                let (parent, members, _) = self
                    .layer_canvas
                    .band_row(band)
                    .ok_or(format!("Band {band} of the Diagram drawn last is not a row that can be named"))?;
                let edit = if op == "name_row" {
                    view_file::Op::NameRow { parent, members, name: field("name")? }
                } else {
                    view_file::Op::UnnameRow { parent, members }
                };
                let applied = self.edit_view(edit, cx);
                return Ok(serde_json::json!({"applied": applied, "error": (!applied).then(|| self.error.clone()).flatten()}));
            }
            other => return Err(format!("Unknown hand edit {other:?}")),
        };
        let queued = self.write_declared(op, declared::Seen::Any, cx);
        Ok(serde_json::json!({"queued": queued, "error": (!queued).then(|| self.error.clone()).flatten()}))
    }

    /// A module clicked in the Diagram while connecting is where the wire
    /// goes. Returns whether the click was taken for that.
    pub(super) fn pick_connect_module(&mut self, module: &str, cx: &mut Context<Self>) -> bool {
        let Some(connecting) = &mut self.connecting else {
            return false;
        };
        if connecting.from.is_none() {
            return false;
        }
        connecting.to = Some(module.to_owned());
        cx.notify();
        true
    }

    /// The point chosen in the tools row: first where the wire starts, then
    /// where it ends. Nothing is written before the second point.
    pub(super) fn pick_connect_point(&mut self, contact: String, cx: &mut Context<Self>) {
        let Some(connecting) = &mut self.connecting else {
            return;
        };
        let Some(from) = connecting.from.clone() else {
            connecting.from = Some(declared::End { occurrence: connecting.start.clone(), contact });
            cx.notify();
            return;
        };
        let Some(to) = connecting.to.clone() else {
            return;
        };
        let kind = connecting.kind;
        let planned = connecting.planned;
        let intent = typed_intent(connecting.intent.as_ref(), cx);
        let op = declared::EditOp::Connect { from, to: declared::End { occurrence: to, contact }, kind, planned, intent };
        if self.write_declared(op, declared::Seen::Any, cx) {
            self.connecting = None;
        }
        cx.notify();
    }

    /// A refusal keeps the field open with its message in the error row.
    fn apply_naming(&mut self, cx: &mut Context<Self>) {
        let Some(naming) = &self.naming else {
            return;
        };
        let name = naming.input.read(cx).value().to_string();
        let second = naming
            .second
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .filter(|point| !point.is_empty());
        let (planned, intent) = (naming.planned, typed_intent(naming.intent.as_ref(), cx));
        let hand = |purpose: &Purpose| match purpose {
            Purpose::AddModule(parent) => Some((
                declared::EditOp::AddModule { parent: parent.clone(), label: name.clone(), point: second.clone(), planned, intent: intent.clone() },
                declared::Seen::Any,
            )),
            Purpose::AddPoint(occurrence) => Some((
                declared::EditOp::AddPoint { occurrence: occurrence.clone(), label: name.clone(), probe: naming.probe, planned, intent: intent.clone() },
                declared::Seen::Any,
            )),
            Purpose::Dispute { owner, relation, seen } => Some((
                declared::EditOp::Dispute { owner: owner.clone(), relation: relation.clone(), reason: name.clone() },
                seen.clone(),
            )),
            Purpose::Relabel { at, seen, .. } => Some((
                declared::EditOp::Relabel(declared::Which::At(at.clone()), name.clone()),
                seen.clone(),
            )),
            Purpose::Rename(_) | Purpose::Group(_) | Purpose::NameRow { .. } => None,
        };
        if let Some((op, seen)) = hand(&naming.purpose) {
            if self.write_declared(op, seen, cx) {
                self.naming = None;
            }
            cx.notify();
            return;
        }
        let op = match &naming.purpose {
            Purpose::Rename(node) => view_file::Op::Alias {
                occurrence: node.clone(),
                name,
            },
            Purpose::Group(members) => view_file::Op::Group {
                members: members.clone(),
                name,
            },
            Purpose::NameRow { parent, members, .. } => view_file::Op::NameRow {
                parent: parent.clone(),
                members: members.clone(),
                name,
            },
            _ => return,
        };
        if self.edit_view(op, cx) {
            self.naming = None;
            cx.notify();
        }
    }
    /// After a view edit or an undo the open layer may sit elsewhere in the
    /// view tree or be gone. Follow it to its new place, otherwise keep the
    /// longest prefix of the route that is still a path of the view.
    fn settle_route(&mut self) {
        let Some(assembly) = self.assembly.clone() else {
            return;
        };
        let topology = self.topology(&assembly);
        let route = match self.route.last().and_then(|id| topology.path(id)) {
            Some(route) => route,
            None => {
                let mut kept: Vec<String> = Vec::new();
                for id in &self.route {
                    kept.push(id.clone());
                    if topology.path(id).as_ref() != Some(&kept) {
                        kept.pop();
                        break;
                    }
                }
                if kept.is_empty() {
                    kept.push(assembly.root.clone());
                }
                kept
            }
        };
        self.inside.settle(route.last().map(String::as_str), route.last() == self.route.last());
        if route != self.route {
            self.explorer.selected_part = None;
            self.selected = None;
            self.route = route;
            self.explorer.reveal(&self.route);
            if self.open_is_group() {
                self.wiring_detail = false;
            }
        }
    }

    fn choose_contact(&mut self, id: String, contact: String) {
        if self.route.last() == Some(&id) {
            self.clear_flow_selection();
            self.explorer.selected_part = None;
            self.selected = Some(contact);
        }
    }
}

/// The intent typed into an optional field: `None` when it is empty.
fn typed_intent(input: Option<&Entity<InputState>>, cx: &App) -> Option<String> {
    input
        .map(|input| input.read(cx).value().to_string())
        .filter(|text| !text.trim().is_empty())
}

impl SystemGraphView {
    /// The header chip saying how much of the view file no longer matches,
    /// with each entry and a Forget button in its popover.
    fn view_report(&self, unresolved: usize, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        gpui_component::popover::Popover::new("system-view-report-popover")
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new("system-view-report")
                    .ghost()
                    .xsmall()
                    .debug_selector(|| "system-view-report".into())
                    .label(format!("View: {unresolved} unresolved"))
                    .tooltip(
                        "Some names, groups, hidden items or diagrams in the view file cannot be shown on this graph. They are kept in the file.",
                    ),
            )
            .content(move |_, window, cx| {
                let palette = current_palette(cx);
                // Read when shown, so a Forget never leaves stale entry numbers.
                let issues = owner
                    .read_with(cx, |view, _| {
                        let mut issues = view.topology.latest().issues().to_vec();
                        issues.extend(view.missing_icons());
                        issues
                    })
                    .unwrap_or_default();
                let mut panel = div()
                    .id("system-view-report-entries")
                    .w(sp(420.).min(window.viewport_size().width - sp(40.)))
                    .max_h(sp(360.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(sp(4.))
                    .child(
                        div()
                            .text_size(sp(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("View entries that do not apply to this graph"),
                    );
                if issues.is_empty() {
                    panel = panel.child(
                        div()
                            .text_size(sp(11.))
                            .text_color(palette.text_dim)
                            .child("Every entry applies."),
                    );
                }
                for (number, issue) in issues.into_iter().enumerate() {
                    let owner = owner.clone();
                    let entry = issue.entry;
                    let selector = format!("system-view-forget-{number}");
                    panel = panel.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(sp(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(sp(11.))
                                    .child(issue.text),
                            )
                            .child(
                                Button::new(("system-view-forget", number))
                                    .xsmall()
                                    .ghost()
                                    .label("Forget")
                                    .tooltip("Remove this entry from the view file")
                                    .debug_selector(move || selector.clone())
                                    .on_click(move |_, _, cx| {
                                        owner
                                            .update(cx, |view, cx| {
                                                view.edit_view(view_file::Op::Forget(entry), cx);
                                            })
                                            .log_err();
                                    }),
                            ),
                    );
                }
                panel
            })
            .into_any_element()
    }

    /// Shows the catalog of the chip in context, or lets the engineer pick
    /// among the workspace's chips.
    fn open_chip_catalog(&mut self, cx: &mut Context<Self>) {
        let choices = self.chip_targets();
        let chosen = match self.chip_choice() {
            chips::Choice::Open(index) => Some(index),
            chips::Choice::Pick => None,
            chips::Choice::Hidden => {
                self.show_chip = false;
                return;
            }
        };
        match &self.silicon {
            Some(silicon) => silicon.update(cx, |silicon, cx| silicon.choose(choices, chosen, cx)),
            None => self.silicon = Some(cx.new(|cx| CapabilityGraphView::new(choices, chosen, cx))),
        }
    }

    fn undo_button(&self, cx: &Context<Self>) -> AnyElement {
        look::quiet(
            Button::new("system-undo")
                .small()
                .label("Undo")
                .debug_selector(|| "system-undo".into())
                .tooltip("Undo the last change to names, groups, hidden items, icons, test points or hand edits")
                .disabled(!self.can_undo())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.undo_edit(cx);
                })),
            self.view_radius,
            cx,
        )
        .into_any_element()
    }
}

impl SystemGraphView {
    pub(crate) fn set_view_radius(&mut self, radius: f32, cx: &mut Context<Self>) {
        if self.view_radius != radius {
            self.view_radius = radius;
            cx.notify();
        }
    }

    /// The selection for the chat when no picture set one: the selected
    /// contact of the open layer, else the open layer.
    fn fallback_selection(&self) -> Vec<chat_panel::ContextChip> {
        let Some(instance) = self.current_instance().map(str::to_owned) else {
            return Vec::new();
        };
        let name = self.topology.latest().layer_label(&instance).to_owned();
        match &self.selected {
            Some(contact) => vec![chat_panel::ContextChip::contact(instance, name, contact.clone())],
            None => vec![chat_panel::ContextChip::layer(instance, name)],
        }
    }

    /// Keeps the selection this render settled on. The chat is told only
    /// when it changed, and after this render, so the graph is not drawn
    /// again for it.
    fn commit_selection(&mut self, cx: &mut Context<Self>) {
        let chips = match self.selection_draft.take() {
            Some(chips) => chips,
            None => self.fallback_selection(),
        };
        let design = self.design_identity();
        if *self.selection == *chips && self.selection_design == design {
            return;
        }
        self.selection = chips.into();
        self.selection_design = design;
        self.selection_revision = self.selection_revision.wrapping_add(1);
        let project = self.project.entity_id();
        cx.defer(move |cx| crate::notify_graph_composers(project, cx));
    }

    pub(super) fn set_selection_draft(&mut self, chips: Vec<chat_panel::ContextChip>) {
        self.selection_draft = Some(chips);
    }
}

impl Render for SystemGraphView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.selection_draft = None;
        self.shapes.clear();
        self.begin_node_chat_frame(window, cx);
        let view = self.render_view(window, cx);
        self.commit_selection(cx);
        ui::utils::WithRemSize::new(cx.theme().font_size)
            .size_full()
            .child(view.relative().children(self.node_chat_scrim(window, cx)))
    }
}

impl SystemGraphView {
    fn render_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = current_palette(cx);
        let (background, ink) = (p.surface, p.text);
        if self.document.opening_workspace {
            return div()
                .size_full()
                .p(sp(10.))
                .child("Opening workspace assembly…");
        }
        let mut view = div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(background)
            .text_color(ink);
        self.refresh_proposals(cx);
        self.refresh_inside(cx);
        self.refresh_chips(cx);
        if self
            .connecting
            .as_ref()
            .is_some_and(|connecting| !context_panel::same_design(connecting.design.as_ref(), self.design_identity().as_ref()))
        {
            self.connecting = None;
        }
        let radius = self.view_radius;
        let mut segments = Vec::new();
        for (tree, button_id, label) in [
            (false, "system-view-explorer", "Layers"),
            (true, "system-view-wiring", "Tree"),
        ] {
            let active = !self.show_chip && self.wiring_detail == tree;
            let in_group = self.open_is_group() && tree;
            segments.push((
                Button::new(button_id)
                    .small()
                    .label(label)
                    .debug_selector(move || button_id.into())
                    .when(in_group, |button| {
                        button.tooltip(
                            "A group you made has no tree or layout of its own. Open one of its modules or the layer it is in.",
                        )
                    })
                    .disabled((self.assembly.is_none() && tree) || in_group)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_chip = false;
                        this.wiring_detail = tree;
                        if tree {
                            this.inside.leave();
                        }
                        cx.notify();
                    })),
                active,
            ));
        }
        if self.has_chip_catalog() {
            segments.push((
                Button::new("system-chip")
                    .small()
                    .label("Capability catalog")
                    .debug_selector(|| "system-chip".into())
                    .tooltip("The capability catalog of the chip this workspace uses")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_chip = !this.show_chip;
                        if this.show_chip {
                            this.open_chip_catalog(cx);
                        }
                        cx.notify();
                    })),
                self.show_chip,
            ));
        }
        let modes = look::segmented("system-view-modes", segments, radius, cx);
        let catalog_error = self.chip_catalog_error().map(|error| {
            div()
                .id("system-chip-error")
                .debug_selector(|| "system-chip-error".into())
                .flex_none()
                .text_size(sp(11.))
                .text_color(p.text_dim)
                .tooltip(ui::Tooltip::text(error.to_owned()))
                .child(if self.has_chip_catalog() { "Some catalogs unavailable" } else { "Capability catalog unavailable" })
        });
        let mut heading = div()
            .id("system-mode-bar")
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(6.))
            .px(sp(12.))
            .py(sp(6.))
            .border_b_1()
            .border_color(p.border_faint)
            .child(modes)
            .children(catalog_error)
            .child(self.catalog_packs_menu(cx))
            .child(div().flex_1().min_w_0());
        if let Some(assembly) = self.assembly.clone() {
            let topology = self.topology(&assembly);
            let unresolved = topology.issues().len() + self.missing_icons().len();
            heading = heading
                .when(unresolved > 0, |el| el.child(self.view_report(unresolved, cx)))
                .child(explorer::find(self, &assembly, window, cx));
        }
        self.update_change_marks();
        heading = heading
            .children(self.change_base_controls(cx))
            .children(self.git_changes_menu(cx))
            .children(self.proposals_menu(cx))
            .children(self.diagrams_menu(cx))
            .when(self.assembly.is_some(), |heading| heading.child(self.map_workspace_button(false, cx)))
            .child(look::quiet(
                Button::new("system-open")
                    .small()
                    .label("Open design")
                    .debug_selector(|| "system-open".into())
                    .tooltip("Choose a system design file (bkpt.system-design.v1)")
                    .on_click(cx.listener(|this, _, window, cx| this.open(window, cx))),
                radius,
                cx,
            ))
            .child(self.graphs_menu(cx))
            .child(self.edit_toggle(cx))
            .child(self.undo_button(cx));
        view = view.child(heading);
        let error = self.error.as_ref().map(|message| {
            div()
                .flex()
                .items_center()
                .gap(sp(8.))
                .px(sp(12.))
                .text_color(p.danger)
                .child(message.clone())
                .child(
                    Button::new("system-dismiss-error")
                        .small()
                        .ghost()
                        .label("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        })),
                )
        });
        // The conflict has its own row: later edits, Dismiss and a graph Save
        // leave it, and its two ways out, in place until one is chosen.
        let conflict = self.view_conflict().map(|message| {
            div()
                .id("system-view-conflict")
                .debug_selector(|| "system-view-conflict".into())
                .flex()
                .items_center()
                .gap(sp(8.))
                .px(sp(12.))
                .text_color(p.warn)
                .child(message)
                .child(
                    look::quiet(
                        Button::new("system-view-reload")
                            .small()
                            .label("Reload")
                            .debug_selector(|| "system-view-reload".into())
                            .on_click(cx.listener(|this, _, _, cx| this.reload_view(cx))),
                        radius,
                        cx,
                    ),
                )
                .child(
                    Button::new("system-view-overwrite")
                        .small()
                        .ghost()
                        .label("Overwrite")
                        .debug_selector(|| "system-view-overwrite".into())
                        .on_click(cx.listener(|this, _, _, cx| this.overwrite_view(cx))),
                )
        });
        let Some(a) = self.assembly.clone() else {
            view = view.children(error);
            let found = self.catalog.found();
            let found_ink = current_palette(cx).text_dim;
            let empty = div().flex_1().child(
                div()
                    .p(sp(24.))
                    .flex()
                    .flex_col()
                    .gap(sp(10.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Start a system graph"),
                    )
                    .child("Ask the agent to map this workspace from its schematics and sources into a system design, use Open design to choose one, or start a design and draw it by hand.")
                    // A graph the agent has just written is offered right
                    // here. Finding it in the Graphs menu is not obvious.
                    .children((!found.is_empty()).then(|| {
                        let mut list = div().flex().flex_col().gap(sp(6.)).child(
                            div().text_size(sp(12.)).text_color(found_ink).child(
                                if found.len() == 1 {
                                    "A graph was found in this workspace".to_owned()
                                } else {
                                    format!("{} graphs were found in this workspace", found.len())
                                },
                            ),
                        );
                        for (index, graph) in found.iter().enumerate().take(5) {
                            let path = graph.path.clone();
                            let selector = format!("system-found-{index}");
                            list = list.child(
                                look::quiet(
                                    Button::new(SharedString::from(selector.clone()))
                                        .small()
                                        .label(format!("Open {}", graph.label))
                                        .debug_selector(move || selector.clone())
                                        .disabled(graph.missing)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_file(path.clone(), window, cx)
                                        })),
                                    radius,
                                    cx,
                                ),
                            );
                        }
                        list
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(sp(6.))
                            .child(self.map_workspace_button(found.is_empty(), cx))
                            .child(self.start_design_controls(cx)),
                    ),
            );
            let content = if self.show_chip
                && let Some(silicon) = &self.silicon
            {
                div().flex_1().min_h_0().min_w_0().child(silicon.clone())
            } else {
                empty
            };
            return view.child(div().flex().flex_1().min_h_0().child(content));
        };
        let Some(id) = self.route.last().cloned() else {
            return view;
        };
        let group = self.open_is_group();
        if a.scene(&id).is_none() && !group {
            return view;
        }
        view = view.children(error).children(conflict);
        let mut tools = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(5.))
            .p(sp(5.));
        if let Some(naming) = &self.naming {
            tools = tools
                .child(div().text_size(sp(12.)).child(naming.label.clone()))
                .child(
                    div()
                        .id("system-view-name")
                        .debug_selector(|| "system-view-name".into())
                        .w(sp(180.))
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                            if event.keystroke.key == "escape" {
                                this.naming = None;
                                cx.notify();
                            }
                        }))
                        .child(Input::new(&naming.input).small()),
                )
                .when_some(naming.second.as_ref(), |row, second| {
                    row.child(
                        div()
                            .id("system-view-name-second")
                            .debug_selector(|| "system-view-name-second".into())
                            .w(sp(160.))
                            .child(Input::new(second).small()),
                    )
                })
                .when_some(naming.intent.as_ref(), |row, intent| {
                    row.child(
                        div()
                            .id("system-view-name-intent")
                            .debug_selector(|| "system-view-name-intent".into())
                            .w(sp(220.))
                            .child(Input::new(intent).small()),
                    )
                    .child(
                        Button::new("system-view-name-planned")
                            .small()
                            .ghost()
                            .debug_selector(|| "system-view-name-planned".into())
                            .label(if naming.planned { "Planned" } else { "Already exists" })
                            .tooltip("Planned: it does not exist yet and takes no part in nets, traces or test points. Click if it already exists.")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_planned(cx))),
                    )
                })
                .when(matches!(naming.purpose, Purpose::AddPoint(_)), |row| {
                    row.child(
                        Button::new("system-view-name-probe")
                            .small()
                            .ghost()
                            .debug_selector(|| "system-view-name-probe".into())
                            .label(if naming.probe { "A probe can sit on it" } else { "No probe access" })
                            .tooltip("Whether a probe lead can touch this point")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(naming) = &mut this.naming {
                                    naming.probe = !naming.probe;
                                }
                                cx.notify();
                            })),
                    )
                })
                .child(
                    look::amber(
                        Button::new("system-view-name-apply")
                            .small()
                            .label("Apply")
                            .debug_selector(|| "system-view-name-apply".into())
                            .on_click(cx.listener(|this, _, _, cx| this.apply_naming(cx))),
                        radius,
                        cx,
                    ),
                )
                .child(
                    Button::new("system-view-name-cancel")
                        .small()
                        .ghost()
                        .label("Cancel")
                        .debug_selector(|| "system-view-name-cancel".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.naming = None;
                            cx.notify();
                        })),
                );
        }
        let canvas = if self.show_chip
            && let Some(silicon) = &self.silicon
        {
            silicon.clone().into_any_element()
        } else if self.wiring_detail && !group {
            layers::render(self, &a, &id, cx)
        } else {
            layers::render_explorer(self, &a, &id, window, cx)
        };
        let content = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(!self.show_chip && self.naming.is_some(), |el| el.child(tools))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(canvas),
            );
        let mut body = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0();
        if self.show_chip || self.wiring_detail {
            body = body.child(explorer::render(self, &a, cx));
        }
        body = body.child(content);
        view.child(body).child(explorer::path(self, &a, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{Assembly, Binding, ContactKind, Endpoint, query::binding_description};
    use anyhow::Result;

    fn demo() -> Result<Assembly> {
        Assembly::parse(include_bytes!("system_graph/drone.json"))
    }

    #[test]
    fn a_refusal_goes_with_the_next_action_that_works_and_a_warning_stays() {
        let said = |text: &str| Some(text.to_owned());
        assert_eq!(super::after_success(said("Not a file"), said("Not a file")), None);
        assert_eq!(super::after_success(said("The view file is damaged"), said("Not a file")), said("The view file is damaged"));
        assert_eq!(super::after_success(said("The view file is damaged"), None), said("The view file is damaged"));
        assert_eq!(super::after_success(None, said("Not a file")), None, "it was dismissed");
    }

    /// A named net on a layer, as the design engine projects one.
    fn add_net(assembly: &mut Assembly, layer: &str, label: &str) -> String {
        let id = format!("net-{}", label.to_lowercase().replace(' ', "-"));
        let definition = assembly
            .instances
            .iter()
            .find(|instance| instance.id == layer)
            .map(|instance| instance.definition.clone())
            .unwrap_or_default();
        if let Some(scene) = assembly.scenes.iter_mut().find(|scene| scene.id == definition) {
            scene.contacts.push(super::model::Contact {
                kind: ContactKind::Net,
                provenance: None,
                evidence: Vec::new(),
                id: id.clone(),
                at: [0.; 3],
                label: label.into(),
                signal: String::new(),
                intent: None,
            });
        }
        id
    }

    fn refused(error: super::view_file::Refusal) -> anyhow::Error {
        anyhow::anyhow!("{error}")
    }

    /// A test point at `place`, added as the Instruments panel adds one.
    fn point_at(
        view: &super::view_file::ViewFile,
        place: super::view_file::Place,
        label: &str,
    ) -> Result<(super::view_file::ViewFile, Option<String>)> {
        use super::view_file::{TestPointOp, apply_test_points};
        let wanted = place.clone();
        let view = apply_test_points(view, TestPointOp::Add { label: label.into(), at: Some(place) }).map_err(refused)?;
        let id = view.test_point_at(&wanted).map(|point| point.id.clone());
        Ok((view, id))
    }

    /// Puts a channel's tip on `place`.
    fn tip_at(
        view: &super::view_file::ViewFile,
        channel: &str,
        place: super::view_file::Place,
        label: &str,
    ) -> Result<super::view_file::ViewFile> {
        use super::view_file::{TestPointOp, apply_test_points};
        let (view, test_point) = point_at(view, place, label)?;
        apply_test_points(
            &view,
            TestPointOp::Assign { instrument: "demo.scope".into(), channel: channel.into(), test_point, remember: None },
        )
        .map_err(refused)
    }

    /// Clips a channel's reference lead to `place`, or takes it off.
    fn reference_at(
        view: &super::view_file::ViewFile,
        channel: &str,
        place: Option<super::view_file::Place>,
    ) -> Result<super::view_file::ViewFile> {
        use super::view_file::{TestPointOp, apply_test_points};
        let (view, reference) = match place {
            Some(place) => point_at(view, place, "Reference")?,
            None => (view.clone(), None),
        };
        apply_test_points(
            &view,
            TestPointOp::Reference { instrument: "demo.scope".into(), channel: channel.into(), reference },
        )
        .map_err(refused)
    }

    fn leads(view: &super::view_file::ViewFile, assembly: &Assembly) -> Vec<Binding> {
        super::test_points::effective_bindings(view, Some(assembly), &Default::default())
    }

    fn place(instance: &str, contact: &str, net: bool) -> super::view_file::Place {
        super::view_file::Place { occurrence: instance.into(), contact: contact.into(), net }
    }

    fn drone_with_spare_controller() -> Result<std::sync::Arc<Assembly>> {
        use super::model::Instance;

        let mut assembly = demo()?;
        assembly.instances.extend([
            Instance {
                id: "spare-cpu".into(),
                definition: "processor".into(),
                parent: Some("spare-board".into()),
                mount: Some("U1".into()),
                planned: false,
                draft: false,
                reference: None,
                draft_intents: Vec::new(),
            },
            Instance {
                id: "spare-board".into(),
                definition: "controller".into(),
                parent: Some("airframe".into()),
                mount: None,
                planned: false,
                draft: false,
                reference: None,
                draft_intents: Vec::new(),
            },
        ]);
        Ok(std::sync::Arc::new(Assembly::parse(&serde_json::to_vec(
            &assembly,
        )?)?))
    }

    #[test]
    fn tree_reveals_the_chosen_occurrence_without_expanding_its_peer() -> Result<()> {
        use std::collections::BTreeMap;

        let assembly = drone_with_spare_controller()?;
        let mut tree = super::explorer::State::default();
        let mut topology = super::topology::Cache::default();
        let names: BTreeMap<_, _> = tree
            .rows(&assembly, &topology.get(&assembly))
            .iter()
            .map(|row| (row.id.as_str(), row.label.as_str()))
            .collect();
        assert!(
            names["controller"].contains("FC") && names["controller"].contains("Flight controller")
        );
        assert!(
            names["spare-board"].contains("spare-board")
                && names["spare-board"].contains("Flight controller")
        );
        let rows: BTreeMap<_, _> = tree
            .rows(&assembly, &topology.get(&assembly))
            .iter()
            .map(|row| (row.id.as_str(), (row.depth, row.has_children)))
            .collect();
        assert_eq!(
            rows,
            BTreeMap::from([
                ("airframe", (0, true)),
                ("controller", (1, true)),
                ("processor", (2, false)),
                ("spare-board", (1, true)),
                ("spare-cpu", (2, false)),
            ])
        );

        tree.toggle("controller");
        assert!(
            tree.rows(&assembly, &topology.get(&assembly))
                .iter()
                .any(|row| row.id == "spare-cpu")
        );
        assert!(
            !tree
                .rows(&assembly, &topology.get(&assembly))
                .iter()
                .any(|row| row.id == "processor")
        );
        tree.toggle("spare-board");
        tree.toggle("airframe");
        assert_eq!(tree.rows(&assembly, &topology.get(&assembly)).len(), 1);
        tree.reveal(&["airframe".to_owned(), "spare-board".to_owned(), "spare-cpu".to_owned()]);
        let visible: Vec<_> = tree
            .rows(&assembly, &topology.get(&assembly))
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        assert!(
            visible.contains(&"airframe")
                && visible.contains(&"spare-board")
                && visible.contains(&"spare-cpu")
                && visible.contains(&"controller")
        );
        assert!(!visible.contains(&"processor"));
        Ok(())
    }

    #[test]
    fn tree_refreshes_when_a_replacement_reuses_the_same_occurrence_ids() -> Result<()> {
        use std::sync::Arc;

        let previous = drone_with_spare_controller()?;
        let mut tree = super::explorer::State::default();
        let mut topology = super::topology::Cache::default();
        assert!(
            tree.rows(&previous, &topology.get(&previous))
                .iter()
                .any(|row| row.id == "spare-board")
        );
        let mut next = demo()?;
        next.scenes
            .iter_mut()
            .find(|scene| scene.id == "controller")
            .expect("demo board definition")
            .name = "Replacement board".into();
        let next = Arc::new(next);
        let rows = tree.rows(&next, &topology.get(&next));
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .any(|row| row.id == "controller" && row.label.contains("Replacement board"))
        );
        assert!(!rows.iter().any(|row| row.id == "spare-board"));
        Ok(())
    }

    #[test]
    fn wiring_draws_the_selected_occurrences_real_electrical_connections() -> Result<()> {
        use super::{
            layers::{self, EdgeKind, NodeId},
            model::Connection,
        };
        use std::{collections::BTreeSet, sync::Arc};

        let mut shared = drone_with_spare_controller()?;
        let assembly = Arc::make_mut(&mut shared);
        let pin = |instance: &str, contact: &str| Endpoint {
            instance: instance.into(),
            contact: contact.into(),
        };
        assembly.connections.extend([
            Connection::Unspecified([pin("controller", "tp7"), pin("spare-board", "tp7")]),
            Connection::Unspecified([pin("spare-board", "tp7"), pin("spare-cpu", "pkg-22")]),
        ]);
        let graph = layers::project(assembly, "controller");
        let contact = |index: usize| match &graph.nodes[index].id {
            NodeId::Contact(endpoint) => (endpoint.instance.as_str(), endpoint.contact.as_str()),
            _ => panic!("Electrical edge ended at something other than a contact"),
        };
        let canonical = |mut pair: [(&str, &str); 2]| {
            pair.sort();
            pair.map(|(instance, contact)| (instance.to_owned(), contact.to_owned()))
        };
        let actual: BTreeSet<_> = graph
            .edges
            .iter()
            .filter(|edge| matches!(edge.kind, EdgeKind::Electrical))
            .map(|edge| canonical([contact(edge.from), contact(edge.to)]))
            .collect();
        let expected = [
            [("airframe", "esc1-j1-1"), ("controller", "j4-1")],
            [("controller", "j4-1"), ("controller", "tp7")],
            [("airframe", "camera-j2-1"), ("controller", "j5-1")],
            [("controller", "j5-1"), ("controller", "tp8")],
            [("controller", "tp7"), ("processor", "pkg-22")],
            [("controller", "tp8"), ("processor", "pkg-56")],
            [("controller", "tp7"), ("spare-board", "tp7")],
        ]
        .map(canonical)
        .into_iter()
        .collect();
        assert_eq!(actual, expected);
        assert!(
            graph
                .edges
                .iter()
                .any(|edge| matches!(edge.kind, EdgeKind::SceneLink))
        );
        Ok(())
    }

    #[test]
    fn wiring_keeps_a_remote_reported_net_and_physical_reference_distinct() -> Result<()> {
        use super::layers::{self, EdgeKind, NodeId};

        let mut assembly = demo()?;
        let net = add_net(&mut assembly, "controller", "Output");
        let view = tip_at(&Default::default(), "CH3", place("controller", &net, true), "Output")?;
        let view = reference_at(&view, "CH3", Some(place("processor", "pkg-56", false)))?;
        let graph = layers::project_with_leads(&assembly, "processor", &leads(&view, &assembly));
        let endpoint_for_channel = |from: usize, to: usize| {
            let pair = (&graph.nodes[from].id, &graph.nodes[to].id);
            match pair {
                (
                    NodeId::Channel {
                        instrument,
                        channel,
                    },
                    NodeId::Contact(pin),
                )
                | (
                    NodeId::Contact(pin),
                    NodeId::Channel {
                        instrument,
                        channel,
                    },
                ) if instrument == "demo.scope" && channel == "CH3" => Some(pin),
                _ => None,
            }
        };
        let mut declared = Vec::new();
        for edge in &graph.edges {
            if let Some(pin) = endpoint_for_channel(edge.from, edge.to) {
                let connection = match edge.kind {
                    EdgeKind::ReportedNet => "reported net",
                    EdgeKind::Reference => "physical reference",
                    _ => panic!("Unexpected probe edge"),
                };
                declared.push((connection, pin.instance.as_str(), pin.contact.as_str()));
            }
        }
        declared.sort();
        assert_eq!(
            declared,
            [
                ("physical reference", "processor", "pkg-56"),
                ("reported net", "controller", net.as_str()),
            ]
        );
        let view = reference_at(&view, "CH3", None)?;
        let graph = layers::project_with_leads(&assembly, "controller", &leads(&view, &assembly));
        assert!(
            !graph
                .edges
                .iter()
                .any(|edge| matches!(edge.kind, EdgeKind::ProbeTip | EdgeKind::Reference))
        );
        Ok(())
    }

    #[test]
    fn moving_a_tip_preserves_its_independent_reference() -> Result<()> {
        let a = demo()?;
        let endpoint = |contact: &str| Endpoint {
            instance: "controller".into(),
            contact: contact.into(),
        };
        let view = tip_at(&Default::default(), "CH3", place("controller", "tp7", false), "TP7")?;
        let view = reference_at(&view, "CH3", Some(place("controller", "j4-1", false)))?;
        let view = tip_at(&view, "CH3", place("controller", "tp8", false), "TP8")?;
        let leads = leads(&view, &a);
        assert_eq!(leads.len(), 1);
        assert!(leads[0].reference.as_ref() == Some(&endpoint("j4-1")));
        Ok(())
    }
    #[test]
    fn named_net_declaration_leaves_the_clip_unknown() -> Result<()> {
        let mut a = demo()?;
        let id = add_net(&mut a, "controller", "Signal X");
        let ep = Endpoint {
            instance: "controller".into(),
            contact: id.clone(),
        };
        let view = tip_at(&Default::default(), "CH2", place("controller", &id, true), "Signal X")?;
        let leads = leads(&view, &a);
        let binding = binding_description(&leads[0]);
        assert!(binding["tip"].is_null() && binding["reference"].is_null());
        assert_eq!(binding["reported_net"], serde_json::to_value(&ep)?);
        Ok(())
    }
    #[test]
    fn rejects_dangling_endpoints_and_parent_cycles() -> Result<()> {
        let mut a = serde_json::to_value(demo()?)?;
        let first = &mut a["connections"][0];
        let ends = if first.is_array() { first } else { &mut first["endpoints"] };
        ends[0]["instance"] = "missing".into();
        assert!(Assembly::parse(&serde_json::to_vec(&a)?).is_err());
        let mut a = demo()?;
        a.instances[1].parent = Some("processor".into());
        assert!(Assembly::parse(&serde_json::to_vec(&a)?).is_err());
        Ok(())
    }

    #[test]
    fn a_selected_toolkit_without_the_design_engine_falls_back_to_studios_own() {
        use super::design_engine;
        use std::path::PathBuf;
        let (selected, own) = (
            PathBuf::from("old-toolkit/bkpt-system"),
            PathBuf::from("studio/bkpt-system"),
        );
        // A Toolkit that has the engine is used as selected.
        assert_eq!(
            design_engine(selected.clone(), true, true, None).ok(),
            Some(selected.clone())
        );
        // With no override the discovered path is reported as it is, present
        // or not, so the existing "cannot start" error names it.
        assert_eq!(
            design_engine(own.clone(), false, false, None).ok(),
            Some(own.clone())
        );
        assert_eq!(
            design_engine(selected.clone(), false, true, Some(own.clone())).ok(),
            Some(own)
        );
        let refused = design_engine(selected, false, true, None)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(refused.contains("old-toolkit") && refused.contains("bkpt-system"));
    }
}
