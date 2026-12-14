// SPDX-License-Identifier: GPL-3.0-or-later
//! The agent's `bkpt_viewalyzer` and `bkpt_views`. ViewAlyzer actions go
//! through the project's capture controls, the owner the capture toolbar
//! drives; view placement goes through the debug workspace the Views menu
//! drives. Neither moves keyboard focus.

use super::{
    Hosts, owners_for_project,
    viewalyzer_capture::{CaptureControls, CaptureStatus},
};
use bkpt_debug_ui::{CorePresentation, DebugWorkspace, PanelKind};
use gpui::*;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use va_view_session::{LogLevel, LogLine};

/// The most log lines one `log` reply carries.
pub const LOG_TAIL_LIMIT: usize = 200;
/// The default number of log lines.
pub const LOG_TAIL_DEFAULT: usize = 50;
/// The most one serialized `log` reply carries.
const LOG_REPLY_BYTES: usize = 16 * 1024;
/// The most text of one log line or status message in a reply.
const TEXT_LIMIT: usize = 1024;

const VIEWALYZER_VIEWS: &[PanelKind] =
    &[PanelKind::ViewAlyzerTraces, PanelKind::ViewAlyzerTimeline, PanelKind::ViewAlyzerLog];
/// The views that show the capture or recording over time.
const TIME_VIEWS: &[PanelKind] = &[PanelKind::ViewAlyzerTraces, PanelKind::ViewAlyzerTimeline];
const ROOT_CHANGED: &str = "The project folder changed while the file was being checked. Nothing was done.";

/// A file an agent named, checked to be inside the project folder or the
/// last recording's folder, in the form the engineer's file dialog gives.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckedFile {
    pub path: PathBuf,
    /// The project folder it was checked against.
    pub root: PathBuf,
}

/// One ViewAlyzer action an agent conversation asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentViewAlyzerAction {
    Status,
    Configure { roles: Option<Vec<String>>, reset_board: Option<bool> },
    Query { role: Option<String>, query: TraceQuery },
    RecordFor(u32),
    Start,
    Stop,
    Hold,
    Follow,
    /// A saved `.vadb`, from `agent_viewalyzer_file`.
    OpenRecording(CheckedFile),
    /// A `.vacf` or `.vacfg` capture settings file, from `agent_viewalyzer_file`.
    SetConfig(CheckedFile),
    DebugMode(bool),
    Fit,
    Log { user: bool, tail: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TraceQuery {
    Tasks { offset: usize },
    Channels { offset: usize },
    Statistics { channel: i64 },
}

/// One change to the debug workbench's views an agent asks for. Views are
/// named by their title in the Views menu.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentViewsAction {
    List,
    Open { view: String, mode: Option<CorePresentation> },
    Close { view: String },
    Show { view: String },
    Dock { view: String, with: String },
    ResetLayout,
}

/// The window and debug workspace an agent acts in: the project's oldest
/// open Studio window, the one the bench reveals Instruments in.
fn project_window(project: EntityId, cx: &App) -> Result<(AnyWindowHandle, Entity<DebugWorkspace>), String> {
    const NO_WINDOW: &str = "Open BKPT views for this project first";
    let owners = owners_for_project(project, cx).map_err(|_| NO_WINDOW.to_owned())?;
    let debuggers: Vec<Entity<DebugWorkspace>> =
        owners.debuggers.borrow().iter().filter_map(WeakEntity::upgrade).collect();
    let hosts: Vec<_> = cx
        .try_global::<Hosts>()
        .into_iter()
        .flat_map(|hosts| hosts.0.values())
        .filter_map(WeakEntity::upgrade)
        .collect();
    debuggers
        .into_iter()
        .find_map(|debugger| {
            let host = hosts.iter().find(|host| host.read(cx).debugger == debugger)?;
            Some((host.read(cx).window, debugger))
        })
        .ok_or_else(|| NO_WINDOW.to_owned())
}

/// Marks the views an agent action changed, after the current update, the
/// way the bench marks Instruments. `reveal` is honoured only while "Follow
/// agent" is on.
pub(crate) fn mark_agent_views(
    debugger: Entity<DebugWorkspace>,
    panels: &'static [PanelKind],
    operation: &'static str,
    reveal: Option<PanelKind>,
    cx: &mut App,
) {
    cx.defer(move |cx| {
        debugger.update(cx, |debugger, cx| debugger.agent_updated_views(panels, operation, reveal, cx))
    });
}

fn viewalyzer_enabled(cx: &App) -> Result<(), String> {
    if bkpt_debug_ui::ViewAlyzerTools::enabled(cx) {
        Ok(())
    } else {
        Err("Enable ViewAlyzer in Views first".into())
    }
}

/// The capture's status with the ViewAlyzer views open in `debugger`.
fn status_of(capture: &Entity<CaptureControls>, debugger: &Entity<DebugWorkspace>, cx: &App) -> Value {
    let workspace = debugger.read(cx);
    let open: Vec<&str> = VIEWALYZER_VIEWS
        .iter()
        .filter(|kind| workspace.panel_is_open(**kind))
        .map(|kind| kind.title())
        .collect();
    let capture = capture.read(cx);
    let mut status = status_json(&capture.status(cx), &open);
    status["last_halt"] = json!(capture.last_halt());
    if let Some(selection) = capture.group_status(cx) { status["selection"] = selection; }
    status
}

fn project_capture(project: EntityId, cx: &App) -> Result<Entity<CaptureControls>, String> {
    let owners = owners_for_project(project, cx).map_err(|error| error.to_string())?;
    owners.capture.get().map(|sources| sources.read(cx).selected()).ok_or_else(|| "Open BKPT views for this project first".to_owned())
}

/// The folders an agent's file may be in: the project folder and the
/// folder of the last recording.
fn file_folders(capture: &CaptureControls) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let root = capture.root().map(Path::to_owned).ok_or("Open a project folder first")?;
    let mut folders = vec![root.clone()];
    folders.extend(capture.last_recording().and_then(Path::parent).map(Path::to_owned));
    Ok((root, folders))
}

fn extensions(recording: bool) -> &'static [&'static str] {
    if recording { &["vadb"] } else { &["vacf", "vacfg"] }
}

/// Checks a file the agent named for `open_recording` (`recording`) or
/// `set_config`, by its spelling first and then on disk, off the UI thread.
pub fn agent_viewalyzer_file(
    project: EntityId,
    given: &str,
    recording: bool,
    cx: &mut App,
) -> Result<Task<Result<CheckedFile, String>>, String> {
    viewalyzer_enabled(cx)?;
    let capture = project_capture(project, cx)?;
    let (root, folders) = file_folders(capture.read(cx))?;
    let candidate = agent_named_path(&root, &folders, given)?;
    Ok(cx.background_spawn(async move {
        let path = resolved_file(&candidate, &root, &folders, extensions(recording))?;
        Ok(CheckedFile { path, root })
    }))
}

pub fn agent_recording_selection(project: EntityId, cx: &App) -> Result<String, String> {
    let (_, debugger) = project_window(project, cx)?;
    let owners = owners_for_project(project, cx).map_err(|error| error.to_string())?;
    let sources = owners.capture.get().ok_or("Open BKPT views first")?.read(cx);
    let settings = sources.settings();
    let config = settings.read(cx).status(cx).config.ok_or("Choose capture settings first")?;
    let debugger = debugger.read(cx);
    let mut targets = Vec::new();
    for (role, _) in sources.recording_members() {
        let (endpoint, image) = debugger.recording_binding(&role)?;
        targets.push(format!("{role} ({endpoint}, {})", image.display()));
    }
    if targets.is_empty() {
        targets.push(debugger.recording_elf().map(|path| path.display().to_string()).unwrap_or_else(|| "Capture settings".into()));
    }
    let reset = match sources.reset_policy() { Some(true) => "Reset whole device", Some(false) => "Attach without reset", None => "Use capture file reset policy" };
    Ok(format!("{} | {reset} | {}", targets.join(", "), config.display()))
}

/// Runs one ViewAlyzer action for an agent through the capture toolbar's
/// owner. Every reply is a small JSON object.
pub fn agent_viewalyzer(
    project: EntityId,
    action: AgentViewAlyzerAction,
    cx: &mut App,
) -> Result<Task<Result<String, String>>, String> {
    let capture = project_capture(project, cx)?;
    let (_, debugger) = project_window(project, cx)?;
    let owners = owners_for_project(project, cx).map_err(|e| e.to_string())?;
    let owner = owners.capture.get().ok_or("Open BKPT views for this project first")?.clone();
    let sources = owner.read(cx).multi().then(|| owner.clone());
    let done = |value: Value| Ok(Task::ready(Ok(value.to_string())));
    let running = |cx: &App| capture.read(cx).status(cx).running;
    match action {
        AgentViewAlyzerAction::Status => done(status_of(&capture, &debugger, cx)),
        AgentViewAlyzerAction::Log { user, tail } => {
            let log = capture.read(cx).log.read(cx);
            let (first, rows) = log.rows(user);
            done(log_tail(if user { "user" } else { "system" }, first, rows.iter(), tail))
        }
        AgentViewAlyzerAction::Configure { roles, reset_board } => {
            viewalyzer_enabled(cx)?;
            let known = debugger.read(cx).recorder_cores();
            let roles = match (&sources, roles.as_deref()) {
                (None, Some([role])) if known.len() == 1 && &known[0].0 == role => None,
                (None, Some(_)) => return Err("Choose the configured single core, or omit roles".into()),
                (_, roles) => roles,
            };
            owner.update(cx, |s, cx| s.configure_recording(roles, reset_board, cx)).map_err(|e| e.to_string())?;
            done(status_of(&capture, &debugger, cx))
        }
        AgentViewAlyzerAction::Query { role, query } => {
            if debugger.read(cx).snapshot().recorded_mode && role.is_some() {
                return Err("In replay, omit core_role to query the recording displayed for the selected stop".into());
            }
            let capture = match (&sources, role.as_deref()) {
                (Some(owner), Some(role)) => owner.read(cx).target(Some(role))?,
                (Some(_), None) => return Err("Choose core_role from selection.cores for a multi-core recording".into()),
                (None, Some(role)) if !debugger.read(cx).recorder_cores().iter().any(|(id, _)| id == role) =>
                    return Err(format!("Unknown recording role {role}")),
                _ => capture,
            };
            capture.read(cx).agent_query(role, query, cx)
        }
        AgentViewAlyzerAction::Start | AgentViewAlyzerAction::RecordFor(_) => {
            let duration = match action {
                AgentViewAlyzerAction::RecordFor(ms) => Some(std::time::Duration::from_millis(ms.into())),
                _ => None,
            };
            if capture.read(cx).debug_mode() {
                return Err("Debug Follow captures at each halt. Select Live for continuous recording.".into());
            }
            if let Some(owner) = &sources {
                owner.update(cx, |s, cx| s.start_group(&debugger, None, duration, cx)).map_err(|e| e.to_string())?;
            } else {
                let elf = debugger.read(cx).recording_elf();
                capture.update(cx, |capture, cx| capture.start_checked(None, elf, duration, cx)).map_err(|error| error.to_string())?;
            }
            mark_agent_views(debugger.clone(), VIEWALYZER_VIEWS, "viewalyzer start", Some(PanelKind::ViewAlyzerTraces), cx);
            let capture = owner.read(cx).selected();
            if let Some(duration) = duration {
                let mut members = owner.read(cx).recording_members();
                if sources.is_none() { members = vec![(debugger.read(cx).recorder_cores().first().map(|r| r.0.clone()).unwrap_or_default(), capture.clone())]; }
                let members: Vec<_> = members.into_iter().map(|(role, c)| (role, c.read(cx).generation(), c)).collect();
                return Ok(cx.spawn(async move |cx| {
                    let deadline = std::time::Instant::now() + duration + std::time::Duration::from_secs(90);
                    loop {
                        let result = cx.update(|cx| {
                            let mut recordings = serde_json::Map::new();
                            for (role, generation, member) in &members {
                                let member = member.read(cx);
                                if member.generation() != *generation { return Err("Recording was replaced".to_owned()); }
                                let status = member.status(cx);
                                if status.failed { return Err(format!("{role}: {}", status.message)); }
                                if status.running || status.finalizing { return Ok(None); }
                                if !member.timed_elapsed { return Err(format!("{role}: capture ended before the requested acquisition interval")); }
                                let path = status.last.ok_or_else(|| format!("{role}: {}", status.message))?;
                                if status.recording.as_ref().is_none_or(|recording| dunce::simplified(&recording.path) != dunce::simplified(&path)) {
                                    return Ok(None);
                                }
                                recordings.insert(role.clone(), json!(shown_path(&path)));
                            }
                            Ok((!owner.read(cx).group_running()).then(|| json!({"recordings":recordings}).to_string()))
                        })?;
                        if let Some(reply) = result { return Ok(reply); }
                        if std::time::Instant::now() >= deadline { return Err("Timed out waiting for the recording to save. Check ViewAlyzer status.".into()); }
                        cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                    }
                }));
            }
            done(status_of(&capture, &debugger, cx))
        }
        AgentViewAlyzerAction::Stop => {
            if let Some(owner) = sources.as_ref().filter(|s| s.read(cx).group_running()) {
                owner.update(cx, |s, cx| s.stop_group(cx));
            } else {
                capture.update(cx, |capture, cx| capture.stop_for_agent(cx)).map_err(|error| error.to_string())?;
            }
            mark_agent_views(debugger.clone(), VIEWALYZER_VIEWS, "viewalyzer stop", None, cx);
            done(status_of(&capture, &debugger, cx))
        }
        AgentViewAlyzerAction::Hold | AgentViewAlyzerAction::Follow => {
            if !running(cx) {
                return Err("Hold and Follow apply only while a capture runs, as on the toolbar, and no capture is running. Use fit to show a whole saved recording.".into());
            }
            let held = action == AgentViewAlyzerAction::Hold;
            capture.update(cx, |capture, cx| capture.set_held(held, cx));
            let operation = if held { "viewalyzer hold" } else { "viewalyzer follow" };
            mark_agent_views(debugger.clone(), TIME_VIEWS, operation, None, cx);
            done(status_of(&capture, &debugger, cx))
        }
        AgentViewAlyzerAction::Fit => {
            let session = capture.read(cx).session.clone();
            session.update(cx, |session, cx| {
                session.fit_time_view();
                cx.notify();
            });
            mark_agent_views(debugger.clone(), TIME_VIEWS, "viewalyzer fit", None, cx);
            done(status_of(&capture, &debugger, cx))
        }
        AgentViewAlyzerAction::DebugMode(on) => {
            viewalyzer_enabled(cx)?;
            if let Some(owner) = &sources {
                owner.update(cx, |s, cx| s.set_follow(on, cx)).map_err(|error| error.to_string())?;
            } else {
                capture.update(cx, |capture, cx| capture.set_debug_mode(on, cx)).map_err(|error| error.to_string())?;
            }
            done(status_of(&capture, &debugger, cx))
        }
        AgentViewAlyzerAction::OpenRecording(file) => apply_file(capture, debugger, file, true, cx),
        AgentViewAlyzerAction::SetConfig(file) => {
            let settings = sources.as_ref().map(|s| s.read(cx).settings()).unwrap_or(capture);
            apply_file(settings, debugger, file, false, cx)
        }
    }
}

/// Opens a checked recording (`recording`) or uses checked capture
/// settings. The file is checked again first: the engineer may have been
/// asked in between, and the project folder must still be the one it was
/// checked against.
fn apply_file(
    capture: Entity<CaptureControls>,
    debugger: Entity<DebugWorkspace>,
    file: CheckedFile,
    recording: bool,
    cx: &mut App,
) -> Result<Task<Result<String, String>>, String> {
    viewalyzer_enabled(cx)?;
    let running = |cx: &App| capture.read(cx).status(cx).running;
    if recording && running(cx) {
        return Err("Stop capture before opening a recording".into());
    }
    let (root, folders) = file_folders(capture.read(cx))?;
    if root != file.root {
        return Err(ROOT_CHANGED.into());
    }
    let candidate = agent_named_path(&root, &folders, &file.path.to_string_lossy())?;
    Ok(cx.spawn(async move |cx| {
        let checked = file.path.clone();
        let path = cx
            .background_spawn(async move { resolved_file(&candidate, &root, &folders, extensions(recording)) })
            .await?;
        if path != checked {
            return Err(format!("{} changed while it was being checked. Nothing was done.", checked.display()));
        }
        let still = |cx: &App| capture.read(cx).root() == Some(file.root.as_path());
        if recording {
            return cx.update(|cx| {
                if !still(cx) {
                    return Err(ROOT_CHANGED.to_owned());
                }
                if capture.read(cx).status(cx).running {
                    return Err("Stop capture before opening a recording".to_owned());
                }
                capture.update(cx, |capture, cx| capture.open_recording(path.clone(), None, cx));
                mark_agent_views(debugger.clone(), TIME_VIEWS, "viewalyzer open", Some(PanelKind::ViewAlyzerTimeline), cx);
                Ok(json!({"opening": path, "next": "Call status until recording.pending is false"}).to_string())
            });
        }
        let outcome = cx.update(|cx| {
            if !still(cx) {
                return Err(ROOT_CHANGED.to_owned());
            }
            capture.update(cx, |capture, cx| capture.set_config(path, cx)).map_err(|error| error.to_string())
        })?;
        outcome.await.map_err(|_| "ViewAlyzer capture controls closed".to_owned())??;
        Ok(cx.update(|cx| status_of(&capture, &debugger, cx)).to_string())
    }))
}

fn shown_path(path: &Path) -> PathBuf {
    dunce::simplified(path).to_owned()
}

/// The capture and recording state an agent reads, with nothing that grows
/// with the recording.
pub(crate) fn status_json(status: &CaptureStatus, open_views: &[&str]) -> Value {
    let message = bounded(&status.message, TEXT_LIMIT);
    json!({
        "enabled": status.enabled,
        "engine_selected": status.configured,
        "capture_settings": status.config.as_deref().map(shown_path),
        "loading_settings": status.loading,
        "running": status.running,
        "finalizing": status.finalizing,
        "held": status.held,
        "debug_mode": status.debug_mode,
        "debug_capture": status.debug_capture,
        "last_recording": status.last.as_deref().map(shown_path),
        "message": (!status.failed && !message.is_empty()).then_some(message),
        "error": status.failed.then_some(message),
        "recording": status.recording.as_ref().map(|recording| json!({
            "path": shown_path(&recording.path),
            "events": recording.events,
            "range_ns": [recording.range.0, recording.range.1],
            "pending": recording.pending,
            "error": recording.error.as_deref().map(|error| bounded(error, TEXT_LIMIT)),
        })),
        "view_ns": status.view.map(|(start, end)| [start, end]),
        "cursor_ns": status.cursor_ns,
        "open_views": open_views,
    })
}

fn level_name(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Info => "info",
        LogLevel::Warning => "warning",
        LogLevel::Error => "error",
        LogLevel::State => "state",
        LogLevel::Data => "data",
    }
}

/// The newest `tail` lines of one ViewAlyzer Log tab, oldest first, in a
/// reply of at most 16 KB as sent. `first` is the number of lines the tab
/// dropped before `rows`.
pub(crate) fn log_tail<'a>(
    source: &str,
    first: usize,
    rows: impl DoubleEndedIterator<Item = &'a LogLine> + ExactSizeIterator,
    tail: usize,
) -> Value {
    let total = first + rows.len();
    let envelope = |lines: Vec<Value>| {
        let count = lines.len();
        json!({"source": source, "total_lines": total, "first_line": total - count, "lines": lines})
    };
    let mut bytes = envelope(Vec::new()).to_string().len();
    let mut lines = Vec::new();
    for line in rows.rev().take(tail) {
        let entry = json!({"level": level_name(line.level), "text": bounded(&line.text, TEXT_LIMIT)});
        // The entry, the comma before it and room for a longer first_line number.
        let size = entry.to_string().len() + 1;
        if bytes + size + 8 > LOG_REPLY_BYTES {
            break;
        }
        bytes += size;
        lines.push(entry);
    }
    lines.reverse();
    envelope(lines)
}

/// At most `limit` bytes of `text`, cut at a character boundary.
fn bounded(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `path` with `.` and `..` removed by their spelling; `None` when a `..`
/// would leave the drive or root.
fn normalized(path: &Path) -> Option<PathBuf> {
    let mut parts: Vec<Component> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    parts.pop();
                }
                _ => return None,
            },
            other => parts.push(other),
        }
    }
    Some(parts.iter().collect())
}

fn same_component(left: Component, right: Component) -> bool {
    if cfg!(windows) {
        left.as_os_str().to_string_lossy().to_lowercase() == right.as_os_str().to_string_lossy().to_lowercase()
    } else {
        left == right
    }
}

/// `path` is `folder` or inside it, comparing whole components, so a
/// sibling whose name only starts with the folder's name is outside.
fn within(path: &Path, folder: &Path) -> bool {
    let mut parts = path.components();
    folder.components().all(|part| parts.next().is_some_and(|other| same_component(part, other)))
}

/// A plain absolute path: a drive letter path on Windows, never a UNC,
/// device or `\\?\` path.
fn plain_absolute(path: &Path) -> bool {
    #[cfg(windows)]
    {
        matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_))
        ) && path.is_absolute()
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

/// A file the agent named, checked by its spelling alone: relative to the
/// project folder, or a plain absolute path, inside one of `folders` once
/// `.` and `..` are removed. Reads nothing from disk.
pub(crate) fn agent_named_path(root: &Path, folders: &[PathBuf], given: &str) -> Result<PathBuf, String> {
    if given.trim().is_empty() || given.chars().any(char::is_control) {
        return Err("path must name a file".into());
    }
    if given.starts_with("\\\\") || given.starts_with("//") {
        return Err("UNC, device and \\\\?\\ paths are refused. Give a path relative to the project folder or a drive path.".into());
    }
    let path = Path::new(given);
    let joined = if plain_absolute(path) {
        path.to_owned()
    } else if path.has_root() || path.components().any(|component| matches!(component, Component::Prefix(_))) {
        return Err("path must be relative to the project folder, or a full drive path".into());
    } else {
        root.join(path)
    };
    let outside = || format!("{given} is outside the project folder and the folder of the last recording");
    let candidate = normalized(&joined).ok_or_else(outside)?;
    let inside = folders
        .iter()
        .filter_map(|folder| normalized(dunce::simplified(folder)))
        .any(|folder| within(&candidate, &folder));
    if inside { Ok(candidate) } else { Err(outside()) }
}

/// `candidate` as found on disk, after links: a regular file with one of
/// `extensions`, still inside one of `folders`. A file in the project
/// folder comes back under `root` as the engineer's file dialog names it.
pub(crate) fn resolved_file(candidate: &Path, root: &Path, folders: &[PathBuf], extensions: &[&str]) -> Result<PathBuf, String> {
    let resolved = dunce::canonicalize(candidate).map_err(|error| format!("Cannot read {}: {error}", candidate.display()))?;
    let canonical = |folder: &Path| dunce::canonicalize(folder).ok();
    // Canonical components retain the actual casing on case-sensitive Windows directories.
    if !folders.iter().filter_map(|folder| canonical(folder)).any(|folder| resolved.starts_with(folder)) {
        return Err(format!(
            "{} resolves outside the project folder and the folder of the last recording",
            candidate.display()
        ));
    }
    if !resolved.is_file() {
        return Err(format!("{} is not a file", candidate.display()));
    }
    let extension = resolved.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
    if !extensions.iter().any(|wanted| extension.eq_ignore_ascii_case(wanted)) {
        let names: Vec<String> = extensions.iter().map(|wanted| format!(".{wanted}")).collect();
        return Err(format!("Choose a {} file", names.join(" or ")));
    }
    match canonical(root).and_then(|project| resolved.strip_prefix(project).ok()) {
        Some(relative) => Ok(root.join(relative)),
        None => Ok(resolved),
    }
}

/// Changes or lists the debug workbench's views for an agent, through the
/// methods the Views menu, the tab strip and tab drops use.
pub fn agent_views(project: EntityId, action: AgentViewsAction, cx: &mut App) -> Result<String, String> {
    let (window, debugger) = project_window(project, cx)?;
    let named = |title: &str, cx: &App| -> Result<PanelKind, String> {
        let workspace = debugger.read(cx);
        workspace.view_named(title).ok_or_else(|| {
            format!("There is no view \"{title}\". Views: {}", workspace.view_titles().join(", "))
        })
    };
    let row = |kind: PanelKind, cx: &App| -> Value {
        debugger
            .read(cx)
            .view_rows(cx)
            .into_iter()
            .find(|row| row.kind == kind)
            .map(|row| json!(row))
            .unwrap_or(Value::Null)
    };
    let kind = match action {
        AgentViewsAction::List => {
            let rows = debugger.read(cx).view_rows(cx);
            return Ok(json!({"views": rows}).to_string());
        }
        AgentViewsAction::ResetLayout => {
            debugger.update(cx, |workspace, cx| workspace.reset_layout(cx));
            let open: Vec<&str> =
                debugger.read(cx).view_rows(cx).into_iter().filter(|row| row.open).map(|row| row.title).collect();
            return Ok(json!({"reset": true, "open_views": open}).to_string());
        }
        AgentViewsAction::Open { view, mode } => {
            let kind = named(&view, cx)?;
            if let Some(reason) = debugger.read(cx).view_open_refusal(kind, mode, cx) {
                return Err(reason);
            }
            window
                .update(cx, |_, window, cx| {
                    debugger.update(cx, |workspace, cx| workspace.open_view(kind, mode, window, cx))
                })
                .map_err(|error| format!("The Studio window closed: {error}"))?;
            kind
        }
        AgentViewsAction::Close { view } => {
            let kind = named(&view, cx)?;
            debugger.update(cx, |workspace, cx| workspace.close_panel(kind.primary(), cx));
            kind
        }
        AgentViewsAction::Show { view } => {
            let kind = named(&view, cx)?;
            debugger.update(cx, |workspace, cx| workspace.show_view(kind, cx))?;
            kind
        }
        AgentViewsAction::Dock { view, with } => {
            let kind = named(&view, cx)?;
            let target = named(&with, cx)?;
            if kind == target {
                return Err("with must name another view".into());
            }
            debugger.update(cx, |workspace, cx| workspace.dock_view(kind, target, cx))?;
            kind
        }
    };
    Ok(row(kind, cx).to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        CaptureStatus, LOG_REPLY_BYTES, LOG_TAIL_LIMIT, LogLevel, LogLine, TEXT_LIMIT, agent_named_path, log_tail,
        resolved_file, status_json,
    };
    use crate::viewalyzer_capture::RecordingStatus;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    fn status() -> CaptureStatus {
        CaptureStatus {
            enabled: true,
            configured: true,
            config: Some(PathBuf::from("C:/tank/capture.vacf")),
            running: false,
            finalizing: false,
            held: true,
            debug_mode: false,
            debug_capture: false,
            last: Some(PathBuf::from("C:/tank/.va/trace/capture-1.vadb")),
            message: "Recording saved".into(),
            failed: false,
            loading: false,
            view: Some((10, 20)),
            cursor_ns: Some(15),
            recording: Some(RecordingStatus {
                path: PathBuf::from("C:/tank/.va/trace/capture-1.vadb"),
                events: 1234,
                range: (0, 99),
                pending: false,
                error: None,
            }),
        }
    }

    #[test]
    fn status_reports_the_capture_and_the_open_recording() {
        let value = status_json(&status(), &["ViewAlyzer Timeline"]);
        assert_eq!(value["message"], "Recording saved");
        assert!(value["error"].is_null());
        assert_eq!(value["recording"]["events"], 1234);
        assert_eq!(value["recording"]["range_ns"], json!([0, 99]));
        assert_eq!(value["view_ns"], json!([10, 20]));
        assert_eq!(value["cursor_ns"], 15);
        assert_eq!(value["held"], true);
        assert_eq!(value["open_views"], json!(["ViewAlyzer Timeline"]));
        assert_eq!(value["capture_settings"], "C:/tank/capture.vacf");

        let failed = CaptureStatus { failed: true, message: "x".repeat(5000), recording: None, ..status() };
        let value = status_json(&failed, &[]);
        assert!(value["message"].is_null());
        assert_eq!(value["error"].as_str().map(str::len), Some(TEXT_LIMIT), "bounded");
        assert!(value["recording"].is_null());
        assert!(value.to_string().len() < 4096);
    }

    #[cfg(windows)]
    #[test]
    fn status_never_shows_a_verbatim_path() {
        let verbatim = PathBuf::from(r"\\?\D:\tank\.va\trace\capture-1.vadb");
        let given = CaptureStatus {
            last: Some(verbatim.clone()),
            config: Some(PathBuf::from(r"\\?\D:\tank\capture.vacf")),
            recording: status().recording.map(|recording| RecordingStatus { path: verbatim, ..recording }),
            ..status()
        };
        let value = status_json(&given, &[]);
        assert_eq!(value["recording"]["path"], r"D:\tank\.va\trace\capture-1.vadb");
        assert_eq!(value["last_recording"], r"D:\tank\.va\trace\capture-1.vadb");
        assert_eq!(value["capture_settings"], r"D:\tank\capture.vacf");
    }

    #[test]
    fn the_log_tail_is_the_newest_lines_within_its_bounds() {
        let rows: Vec<LogLine> = (0..300)
            .map(|index| LogLine { level: if index % 2 == 0 { LogLevel::Info } else { LogLevel::Error }, text: format!("line {index}") })
            .collect();
        let value = log_tail("system", 7, rows.iter(), 3);
        assert_eq!(value["total_lines"], 307);
        assert_eq!(value["first_line"], 304);
        assert_eq!(value["lines"][0]["text"], "line 297");
        assert_eq!(value["lines"][2], json!({"level": "error", "text": "line 299"}));

        let empty: Vec<LogLine> = Vec::new();
        assert_eq!(log_tail("user", 0, empty.iter(), 50)["lines"], json!([]));
    }

    #[test]
    fn the_log_reply_is_capped_as_sent_after_escaping() {
        let escaped = [
            "\"".repeat(1000),
            "\u{1}\u{2}\u{7f}\t".repeat(250),
            "\\\"\n".repeat(330),
            "é".repeat(600),
        ];
        let rows: Vec<LogLine> = (0..400)
            .map(|index| LogLine { level: LogLevel::Data, text: escaped[index % escaped.len()].clone() })
            .collect();
        let value = log_tail("user", 12_345_678, rows.iter(), LOG_TAIL_LIMIT);
        let sent = value.to_string().len();
        assert!(sent <= LOG_REPLY_BYTES, "{sent} bytes sent");
        let lines = value["lines"].as_array().map(Vec::len).unwrap_or_default();
        assert!(lines > 0 && lines < LOG_TAIL_LIMIT, "{lines}");
        assert_eq!(value["first_line"].as_u64(), Some(12_345_678 + 400 - lines as u64));
    }

    #[test]
    fn agent_paths_are_checked_by_spelling_before_the_disk() {
        let base = std::env::temp_dir();
        let root = base.join("tank");
        let recordings = base.join("recordings");
        let folders = [root.clone(), recordings.clone()];
        let named = |given: &str| agent_named_path(&root, &folders, given);
        assert_eq!(named("captures/a.vadb"), Ok(root.join("captures").join("a.vadb")));
        assert_eq!(named("captures/../a.vadb"), Ok(root.join("a.vadb")), "an alias inside the project");
        assert_eq!(named("./a.vadb"), Ok(root.join("a.vadb")));
        let absolute = recordings.join("b.vadb");
        assert_eq!(named(&absolute.to_string_lossy()), Ok(absolute));
        let sibling = base.join("tank-old").join("a.vadb");
        let refused = [
            String::new(),
            " ".into(),
            "a\u{0}.vadb".into(),
            "../a.vadb".into(),
            "captures/../../a.vadb".into(),
            format!("../{}/a.vadb", "tank-old"),
            sibling.to_string_lossy().into_owned(),
            base.join("elsewhere.vadb").to_string_lossy().into_owned(),
            r"\\server\share\tank\a.vadb".into(),
            "//server/share/a.vadb".into(),
            format!(r"\\?\{}", root.join("a.vadb").display()),
            r"\\.\C:\tank\a.vadb".into(),
            "C:a.vadb".into(),
            r"\tank\a.vadb".into(),
        ];
        for given in refused {
            assert!(named(&given).is_err(), "{given:?}");
        }
    }

    #[test]
    fn agent_files_are_checked_on_disk_and_saved_as_the_dialog_names_them() {
        let project = tempfile::tempdir().expect("temporary project");
        let recordings = tempfile::tempdir().expect("temporary recording folder");
        let outside = tempfile::tempdir().expect("temporary outside folder");
        let write = |folder: &Path, name: &str| {
            let path = folder.join(name);
            std::fs::write(&path, b"x").expect("fixture file");
            path
        };
        let root = project.path().to_owned();
        std::fs::create_dir(root.join("settings")).expect("fixture folder");
        let inside = write(&root, "a.vadb");
        let saved = write(recordings.path(), "b.vadb");
        let elsewhere = write(outside.path(), "c.vadb");
        write(&root.join("settings"), "capture.VACFG");
        let folders = [root.clone(), recordings.path().to_owned()];
        let resolve = |given: &str, extensions: &[&str]| {
            let candidate = agent_named_path(&root, &folders, given)?;
            resolved_file(&candidate, &root, &folders, extensions)
        };
        assert_eq!(resolve("a.vadb", &["vadb"]), Ok(inside.clone()));
        assert_eq!(resolve("settings/../a.vadb", &["vadb"]), Ok(inside), "the alias resolves to the same file");
        // The project-relative form CaptureControls::choose saves for this file.
        let settings = resolve("settings/capture.VACFG", &["vacf", "vacfg"]).expect("capture settings");
        assert_eq!(settings, root.join("settings").join("capture.VACFG"));
        assert_eq!(settings.strip_prefix(&root).ok(), Some(Path::new("settings").join("capture.VACFG").as_path()));
        assert!(!settings.to_string_lossy().starts_with(r"\\?\"));
        let recorded = resolve(&saved.to_string_lossy(), &["vadb"]).expect("in the recording folder");
        assert!(!recorded.to_string_lossy().starts_with(r"\\?\"));
        assert!(resolve(&elsewhere.to_string_lossy(), &["vadb"]).is_err());
        assert_eq!(resolve("a.vadb", &["vacf", "vacfg"]), Err("Choose a .vacf or .vacfg file".into()));
        assert!(resolve("missing.vadb", &["vadb"]).is_err());
        assert!(resolve("settings", &["vadb"]).is_err(), "a folder is not a file");
        // A file the spelling check passed still has to resolve inside after links.
        let refused = resolved_file(&elsewhere, &root, &folders, &["vadb"]).expect_err("outside on disk");
        assert!(refused.contains("resolves outside"), "{refused}");
    }
}
