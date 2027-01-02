// SPDX-License-Identifier: GPL-3.0-or-later
//! Gutter intent and presentation shared by both application hosts.
use crate::native_source::{LineMap, SourceView as InputState};
use crate::{DebugWorkspace, PanelKind};
use bkpt_debug_model::{config::CoreRole, BreakpointStatus, RunState, SourceLocation};
use bkpt_debug_runtime::{
    Command, SourceBreakpointAction, SourceBreakpointOutcome, SourceBreakpointRequest,
    SourceContext,
};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::GutterMarker,
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
    Sizable,
};
use std::path::{Path, PathBuf};
use va_gpui_kit::theme::Palette;

impl DebugWorkspace {
    pub(crate) fn source_image(&self, role: &CoreRole) -> Option<String> {
        let cursor = self.code_sources.state.cores.get(role)?.cursor.as_ref()?;
        self.source_image_at(role, &self.source_path(&cursor.source.path))
    }
    pub(crate) fn source_path(&self, path: &str) -> PathBuf {
        let path = self.source_setup().map_or_else(|| PathBuf::from(path), |setup| setup.root.join(path));
        self.source_build_guard().and_then(|guard| guard.source().editor_path(&path)).unwrap_or(path)
    }
    pub(crate) fn source_matches(&self, source: &str, path: &Path) -> bool {
        same_source_path(&self.source_path(source), path)
    }
    /// Lines of the session's breakpoints in `path` that no saved intent owns
    /// and whose line passes `at`.
    fn session_only_lines(&self, role: &CoreRole, path: &Path, image: Option<&str>, at: impl Fn(u32) -> bool) -> Vec<u32> {
        let (Some(connection), Some(image)) = (&self.live.snapshot.connection, image) else { return vec![] };
        let Some(context) = SourceContext::capture(connection, role, image) else { return vec![] };
        let saved = self.saved_point_rows(role);
        self.live.snapshot.source_breakpoints.get(role)
            .filter(|state| state.context.as_ref() == Some(&context))
            .into_iter()
            .flat_map(|state| &state.points)
            .filter(|point| point.image_id.as_deref() == Some(image))
            .filter(|point| !saved.iter().any(|row| row.point.as_ref().is_some_and(|bound| bound.number == point.number)))
            .filter_map(|point| point.source.as_ref())
            .filter(|source| self.source_matches(&source.path, path) && at(source.line))
            .map(|source| source.line)
            .collect()
    }
    /// Saved breakpoints in `path` whose requested or landed line passes `at`.
    pub(crate) fn saved_points_where(&self, role: &CoreRole, path: &Path, image: Option<&str>, at: impl Fn(u32) -> bool) -> Vec<crate::saved_breakpoints::SavedPointRow> {
        self.saved_point_rows(role).into_iter().filter(|point| (
            (self.source_matches(&point.requested.path, path) && at(point.requested.line))
            || (self.source_matches(&point.source.path, path) && at(point.source.line)))
            && image.is_none_or(|image| image == point.target.image_id.0)).collect()
    }
    pub(crate) fn source_tools(&self, role: &CoreRole, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let lane = &role.0;
        let active = self.presentations.views.get(&PanelKind::Source)
            .filter(|view| view.mode == crate::CorePresentation::Selected)
            .and_then(|_| self.active_source_path(cx));
        let path = active.or_else(|| self.code_sources.state.cores.get(role)?.cursor.as_ref()
            .map(|cursor| self.source_path(&cursor.source.path)));
        let role = path.as_deref().map_or(role, |path| self.file_role(role, path));
        let selected = path.as_deref().and_then(|path| self.source_image_at(role, path));
        let drift = path.as_deref().and_then(|path| self.source_drift(role, path, cx));
        let images = path.as_ref().map(|path| self.source_owners(role, path)).unwrap_or_default();
        let multiple = self.live.setup.as_ref().and_then(|s| s.session.core(role)).is_some_and(|c| c.images.len() > 1);
        let weak = cx.weak_entity();
        let role = role.clone();
        let project_path = |path: &str| self.live.setup.as_ref()
            .and_then(|setup| Path::new(path).strip_prefix(&setup.root).ok())
            .map_or_else(|| path.to_owned(), |file| file.display().to_string());
        let outcome = self.live.snapshot.source_breakpoints.get(&role).and_then(|state| {
            match &state.outcome {
                Some(SourceBreakpointOutcome::Rejected { request, reason }) => Some(
                    crate::saved_breakpoints::bind_failure(&project_path(&request.source.path), reason),
                ),
                Some(SourceBreakpointOutcome::Unknown { reason, .. }) => Some(reason.clone()),
                Some(SourceBreakpointOutcome::Pending(_)) => Some("Breakpoint request pending".into()),
                _ => state.error.clone(),
            }
        });
        let saved = self.saved_point_rows(&role);
        let failed = |point: &&crate::saved_breakpoints::SavedPointRow| point.point.is_none() && point.bind_failed();
        let unbound = saved.iter().filter(failed)
            .find(|point| path.as_ref().is_some_and(|path| self.source_matches(&point.requested.path, path)))
            .or_else(|| saved.iter().find(failed))
            .map(|point| format!("{}:{} · {}", project_path(&point.requested.path), point.requested.line, point.message));
        let message = crate::saved_breakpoints::source_breakpoint_message(
            self.code_sources.marker_messages.get(&role).map(String::as_str), outcome,
        );
        let color = match (&message, &unbound, &drift) {
            (None, Some(_), _) => p.err,
            (None, None, Some(_)) => p.warn,
            _ => p.text_dim,
        };
        let message_id = SharedString::from(format!("source-message-{lane}"));
        let message = message.or(unbound).or(drift)
            .unwrap_or_else(|| if self.code_sources.index.is_none() { "Reading compiled source…".into() } else { "Click gutter / F9: breakpoint · right-click a function: Set Run to".into() });
        div().flex().items_center()
            .when(multiple, |bar| bar.child(
                Button::new(SharedString::from(format!("source-image-{lane}"))).ghost().xsmall()
                    .label(selected.clone().unwrap_or_else(|| if images.len() > 1 { "Choose image for this file".into() } else { "Image unavailable".into() }))
                    .dropdown_caret(images.len() > 1)
                    .tooltip("Image is detected from compiled source and the selected frame. Choose only when this file belongs to multiple images.")
                    .dropdown_menu(move |mut menu, _, _| {
                        for image in &images {
                            let image = image.clone(); let role = role.clone(); let weak = weak.clone(); let path = path.clone();
                            menu = menu.item(PopupMenuItem::new(image.clone()).checked(selected.as_ref() == Some(&image))
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        if let Some(path) = &path { this.code_sources.images.insert((role.clone(), path.clone()), image.clone()); }
                                        this.code_sources.marker_messages.remove(&role); cx.notify();
                                    });
                                }));
                        }
                        menu
                    })
            )).child({
                let full = message.clone();
                div().id(message_id).min_w_0().truncate().text_color(color)
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .child(message)
            }).into_any_element()
    }
    pub(crate) fn source_gutter(
        &mut self,
        path: &Path,
        view: &Entity<InputState>,
        row: u32,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        if self.recordings.active() {
            self.message_banner.set_local(Some("Leave Recorded mode before setting breakpoints".into()));
            cx.notify(); return;
        }
        let role = self.source_role(view);
        let Some(role) = role else {
            self.message_banner.set_local(Some("Choose a target in Setup before setting breakpoints".into()));
            cx.notify();
            return;
        };
        let role = self.file_role(&role, path).clone();
        let result = self.source_gutter_request(path, view, &role, row, revision, cx);
        if let Err(reason) = result {
            self.message_banner.set_local(Some(format!("Cannot set breakpoint at {}:{}: {reason}", path.display(), row + 1)));
            self.code_sources.marker_messages.insert(role, reason);
        } else {
            self.message_banner.set_local(None);
        }
        cx.notify();
    }
    fn source_gutter_request(
        &mut self,
        path: &Path,
        view: &Entity<InputState>,
        role: &CoreRole,
        row: u32,
        revision: u64,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let document = self
            .code_sources
            .documents
            .get(path)
            .ok_or("Source is no longer open")?;
        if view.read(cx).buffer_revision(cx) != revision {
            return Err("The file changed while the click was handled; click the line again".into());
        }
        // Breakpoint lines name the saved file, which the build compiled; the
        // strip says when the shown lines differ from it. Existing breakpoints
        // are found where their markers show, which a removed line can move
        // off the saved row a new one would take.
        let lines = document.read(cx).current_lines(cx);
        let shown = row;
        let row = lines.saved_row(shown);
        // A click finds breakpoints shown on its row and those on the saved
        // line it maps to: an added line maps to the next saved line, where a
        // breakpoint set from it shows, so clicking it again removes that one.
        let shown_at = |line: u32| lines.shown_row(line.saturating_sub(1)) == shown || line == row + 1;
        if matches!(self.live.snapshot.phase, bkpt_debug_runtime::Phase::Opening | bkpt_debug_runtime::Phase::Closing) {
            return Err("Wait for the current connection action before changing breakpoints".into());
        }
        let selected_image = self.source_image_at(role, path);
        let waiting: Vec<_> = self.live.snapshot.waiting_breakpoints.iter().filter(|request|
            request.saved_id.is_none() && request.context.role == *role && Some(request.context.image.as_str()) == selected_image.as_deref()
                && self.source_matches(&request.source.path, path) && shown_at(request.source.line)
                && request.context.matches(self.live.snapshot.connection.as_ref())).collect();
        if !waiting.is_empty() {
            let mut exact = waiting.iter().copied().filter(|request| request.source.line == row + 1);
            let request = match (exact.next(), exact.next()) {
                (Some(request), None) => request.clone(),
                (None, None) if waiting.len() == 1 => waiting[0].clone(),
                _ => return Err("Several pending changes show on this line. Cancel the individual change in Breakpoints".into()),
            };
            self.command(Command::CancelWaitingBreakpoint(request), cx);
            return Ok(());
        }
        let saved = self.saved_points_where(role, path, selected_image.as_deref(), shown_at);
        // A removed line can show a saved breakpoint and one set for this
        // session only on one row: the click's own saved line picks between
        // them, else only a lone breakpoint is removed.
        let session_only = self.session_only_lines(role, path, selected_image.as_deref(), shown_at);
        let chosen = if session_only.is_empty() {
            choose_saved_point(&saved, path, row + 1)?
        } else {
            let exact_saved = saved.iter()
                .filter(|point| same_source_path(Path::new(&point.requested.path), path) && point.requested.line == row + 1)
                .count();
            let exact_session = session_only.iter().filter(|line| **line == row + 1).count();
            match (exact_saved, exact_session) {
                (1, 0) => choose_saved_point(&saved, path, row + 1)?,
                (0, 1) => None,
                (0, 0) if saved.is_empty() => None,
                _ => return Err("Several breakpoints resolve here. Remove the individual breakpoint in Breakpoints, or click its original line".into()),
            }
        };
        if let Some(saved) = chosen {
            return self.remove_saved_breakpoint(&saved.id, &saved.target, cx);
        }
        let image = selected_image
            .or_else(|| self.live.snapshot.connection.is_none().then(|| {
                let core = self.live.setup.as_ref()?.session.core(role)?;
                (core.images.len() == 1).then(|| core.images[0].id.0.clone())
            }).flatten())
            .ok_or_else(|| {
                let Some(index) = &self.code_sources.index else {
                    return "Reading compiled source information. Retry when indexing finishes".to_owned();
                };
                let owners = self.source_owners(role, path);
                if owners.len() > 1 {
                    return format!("Choose an image for this file on {} ({})", self.core_label(role), owners.join(", "));
                }
                if let Some((image, error)) = index.images.iter()
                    .filter(|((r, _), _)| r == role)
                    .find_map(|((_, image), result)| Some((image, result.as_ref().err()?))) {
                    return format!("Could not read compiled source information for {} / {}: {error}", self.core_label(role), image.0);
                }
                let images = self.source_setup().and_then(|setup| setup.session.core(role))
                    .map(|core| core.images.iter().map(|image| image.elf.as_str()).collect::<Vec<_>>().join(", "))
                    .unwrap_or_default();
                format!("Could not match this file to the symbols for {} ({}). Select its owning core or check the loaded ELF", self.core_label(role), images)
            })?;
        if self.live.snapshot.connection.is_none() {
            return self.save_source_intent(path, role, &image, row + 1, cx);
        }
        let connection = self
            .live
            .snapshot
            .connection
            .as_ref()
            .ok_or("Attach to a target before setting a breakpoint")?;
        let context = SourceContext::capture(connection, role, &image)
            .ok_or("Image identity is unavailable; refresh the session")?;
        let state = self
            .live
            .snapshot
            .source_breakpoints
            .get(role)
            .filter(|s| s.context.as_ref() == Some(&context));
        // A point a saved intent owns goes with that intent, never alone, or
        // the intent would set it again in the next session.
        let saved_rows = self.saved_point_rows(role);
        let points: Vec<_> = state
            .into_iter()
            .flat_map(|s| &s.points)
            .filter(|p| {
                p.source
                    .as_ref()
                    .is_some_and(|s| self.source_matches(&s.path, path) && shown_at(s.line))
            })
            .filter(|p| !saved_rows.iter().any(|row| row.point.as_ref().is_some_and(|bound| bound.number == p.number)))
            .collect();
        if points.iter().any(|p| p.image_id.is_none()) {
            return Err("This breakpoint has unknown image ownership; use the Breakpoints view to remove it".into());
        }
        // As for saved intents: the point on the click's own saved line, else
        // the only one shown there; converged points are never guessed.
        let owned: Vec<_> = points.iter().copied().filter(|p| p.image_id.as_deref() == Some(&image)).collect();
        let exact: Vec<_> = owned.iter().copied()
            .filter(|p| p.source.as_ref().is_some_and(|source| source.line == row + 1))
            .collect();
        let point = match (exact.as_slice(), owned.as_slice()) {
            ([point], _) | ([], [point]) => *point,
            ([], []) => return self.save_source_intent(path, role, &image, row + 1, cx),
            _ => return Err("Several breakpoints show on this line. Remove the one you mean in the Breakpoints view".into()),
        };
        let action = SourceBreakpointAction::Remove {
            number: point.number.clone(),
        };
        self.code_sources.next_breakpoint += 1;
        let source = SourceLocation {
            path: path.to_string_lossy().into_owned(),
            line: point.source.as_ref().map_or(row + 1, |source| source.line),
        };
        self.command(
            Command::SourceBreakpoint(SourceBreakpointRequest {
                ticket: self.code_sources.next_breakpoint,
                saved_id: None,
                context,
                source,
                action,
            }),
            cx,
        );
        self.code_sources.marker_messages.remove(role);
        Ok(())
    }
    pub(crate) fn active_source_path(&self, cx: &App) -> Option<PathBuf> {
        let editor = self.code_sources.active_editor.as_ref()?.upgrade()?;
        let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
        let path = buffer.read(cx).file()?.as_local()?.abs_path(cx);
        Some(path)
    }
    pub(crate) fn active_source_location(&self, cx: &App) -> Option<(PathBuf, u32)> {
        use language::ToPoint as _;
        let path = self.active_source_path(cx)?;
        let editor = self.code_sources.active_editor.as_ref()?.upgrade()?;
        let editor = editor.read(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let (anchor, buffer) = snapshot.anchor_to_buffer_anchor(editor.selections.newest_anchor().head())?;
        let shown = anchor.to_point(buffer).row;
        let row = self.code_sources.documents.get(&path)
            .map_or(shown, |document| document.read(cx).current_lines(cx).saved_row(shown));
        Some((path, row + 1))
    }
    /// Why a shown file's lines may differ from the ones its build compiled.
    /// Breakpoints are still placed, on the built lines, so this only informs.
    fn source_drift(&self, role: &CoreRole, path: &Path, cx: &App) -> Option<String> {
        let document = self.code_sources.documents.get(path)?.read(cx);
        let name = self.live.setup.as_ref()
            .and_then(|setup| path.strip_prefix(&setup.root).ok())
            .unwrap_or(path)
            .display();
        let index = self.code_sources.index.as_ref();
        // A file shared by several images with none chosen yet is newer than
        // its build when it is newer than any of their ELFs.
        let images = self.source_image_at(role, path).map(|image| vec![image]).unwrap_or_else(|| self.source_owners(role, path));
        let newer = document.saved_at(cx).is_some_and(|saved| images.iter()
            .filter_map(|image| index?.image(role, image)?.built)
            .any(|built| saved > built));
        if newer {
            return Some(format!("{name} was saved after the last build · breakpoints use the built line numbers, so one may land on a nearby line; rebuild to match"));
        }
        document.unsaved(cx).then(|| format!("{name} has unsaved edits the build does not have · a breakpoint on a new or changed line goes to the nearest built line"))
    }
    /// ELFs to look at again, with the time the source index has for each,
    /// while no session holds or is opening a build and an open file is newer
    /// than one, or an image failed to load (an ELF caught mid-write).
    fn stale_builds(&self, cx: &App) -> Option<Vec<(PathBuf, Option<std::time::SystemTime>)>> {
        if self.live.snapshot.connection.is_some()
            || self.recordings.active()
            || matches!(self.live.snapshot.phase, bkpt_debug_runtime::Phase::Opening | bkpt_debug_runtime::Phase::Closing)
            || self.code_sources.documents.is_empty()
        {
            return None;
        }
        let index = self.code_sources.index.as_ref()?;
        let failed = index.images.values().any(Result::is_err);
        let newer = index.images.values().filter_map(|image| image.as_ref().ok()?.built).min()
            .is_some_and(|oldest| self.code_sources.documents.values()
                .any(|document| document.read(cx).saved_at(cx).is_some_and(|saved| saved > oldest)));
        if !failed && !newer && !self.disassembly_visible() {
            return None;
        }
        let setup = self.source_setup()?;
        let config = setup.effective_config().ok()?;
        Some(config.cores.into_iter()
            .flat_map(|core| {
                let role = core.role;
                core.images.into_iter().map(move |image| (role.clone(), image))
            })
            .map(|(role, image)| {
                let built = index.images.get(&(role, image.id)).and_then(|image| image.as_ref().ok()?.built);
                (setup.root.join(&image.elf), built)
            })
            .collect())
    }
    /// A build outside Studio rewrites the ELF without telling it. While inspecting compiled code
    /// or when a file is newer than its build, look at the ELF times every two seconds, off the
    /// UI thread. A changed ELF reloads the source index once two reads agree,
    /// so a link in progress is not read half written; the reload clears the
    /// strip and picks up the new functions and files.
    fn watch_build_times(&mut self, cx: &mut Context<Self>) {
        if self.code_sources.build_watch.is_some() || self.stale_builds(cx).is_none() {
            return;
        }
        self.code_sources.build_watch = Some(cx.spawn(async move |this, cx| {
            let mut previous = None;
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                let Ok(Some((builds, key))) = this.update(cx, |this, cx| {
                    this.stale_builds(cx).map(|builds| (builds, this.code_sources.index_key.clone()))
                }) else { break };
                let (built, paths): (Vec<_>, Vec<_>) = builds.into_iter().map(|(path, built)| (built, path)).unzip();
                let seen = cx.background_spawn(async move {
                    paths.into_iter()
                        .map(|path| std::fs::metadata(path).ok().and_then(|metadata| Some((metadata.modified().ok()?, metadata.len()))))
                        .collect::<Vec<_>>()
                }).await;
                let changed = seen.iter().zip(&built).any(|(seen, built)| seen.map(|(time, _)| time) != *built);
                if changed && previous.as_ref() == Some(&seen) {
                    let reloaded = this.update(cx, |this, cx| {
                        // Reading the same files again backs off (4 s, 8 s, ... at
                        // most a minute): a file locked for a while (an antivirus
                        // scan, a linker finishing) recovers without a rebuild,
                        // and an ELF that cannot load costs one read a minute.
                        let attempts = match &this.code_sources.build_reloaded {
                            Some((stats, attempts, at)) if *stats == seen => {
                                let wait = std::time::Duration::from_secs(2u64 << (*attempts).min(5)).min(std::time::Duration::from_secs(60));
                                if at.elapsed() < wait {
                                    return false;
                                }
                                *attempts
                            }
                            _ => 0,
                        };
                        // A session may have started while the ELFs were read; its
                        // index must keep describing the build it loaded.
                        if this.stale_builds(cx).is_none() || this.code_sources.index_key != key {
                            return false;
                        }
                        this.code_sources.build_reloaded = Some((seen.clone(), attempts + 1, std::time::Instant::now()));
                        this.code_sources.index_key.clear();
                        this.ensure_source_index(cx);
                        true
                    });
                    match reloaded {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(error) => {
                            log::debug!("Build watch owner closed: {error}");
                            break;
                        }
                    }
                }
                previous = Some(seen);
            }
            if let Err(error) = this.update(cx, |this, _| this.code_sources.build_watch = None) {
                log::debug!("Build watch owner closed: {error}");
            }
        }));
    }
    pub(crate) fn sync_source_markers(&mut self, cx: &mut Context<Self>) {
        self.settle_saved_breakpoints();
        self.watch_build_times(cx);
        let roles: Vec<_> = self.code_sources.state.cores.keys().cloned().collect();
        for role in &roles {
            if self.recordings.active() {
                continue;
            }
            if let (Some(connection), Some(image)) =
                (&self.live.snapshot.connection, self.source_image(role))
            {
                if let Some(context) = SourceContext::capture(connection, role, &image) {
                    let key = (
                        context.clone(),
                        connection.cores()[role].state_revision,
                        self.live.snapshot.breakpoint_revisions.get(role).copied().unwrap_or(0),
                    );
                    if self.code_sources.breakpoint_reads.get(role) != Some(&key)
                        && self.live.snapshot.busy.as_deref().is_none_or(|busy| busy == "Configuring instruction history")
                        && !self.live.snapshot.needs_refresh
                        && self
                            .live
                            .snapshot
                            .controls
                            .cores
                            .get(role)
                            .is_none_or(|c| c.pending.is_none() && !c.needs_refresh)
                    {
                        self.code_sources.breakpoint_reads.insert(role.clone(), key);
                        self.command(Command::ReadSourceBreakpoints(context), cx);
                    }
                }
            }
        }
        let selected = self
            .presentations
            .views
            .get(&PanelKind::Source)
            .and_then(|v| v.selected.clone());
        let docs: Vec<_> = self
            .code_sources
            .documents
            .iter()
            .map(|(p, d)| (p.clone(), d.clone()))
            .collect();
        for (path, document) in docs {
            let lines = document.read(cx).lines(cx);
            let primary = document.read(cx).primary();
            let mut views = vec![(selected.clone(), primary)];
            for role in &roles {
                if self.code_sources.state.cores[role]
                    .cursor
                    .as_ref()
                    .is_some_and(|c| self.source_matches(&c.source.path, &path))
                {
                    if let Some(input) = self.code_sources.inputs.get(role) {
                        views.push((Some(role.clone()), input.clone()));
                    }
                }
            }
            for (role, input) in views {
                let mut markers = Vec::new();
                let mut backgrounds = Vec::new();
                if let Some(role) = role.as_ref() {
                    (markers, backgrounds) = self.source_markers(role, &path, &lines, cx);
                }
                let counts = self.live.trace_ui.acquisition.show_line_hits
                    .then(|| role.as_ref().map(|role| self.source_sample_counts(role, &path, &lines)))
                    .flatten();
                input.update(cx, |i, cx| {
                    i.set_gutter(true, markers, cx);
                    i.set_line_backgrounds(backgrounds, cx);
                    i.set_sample_counts(counts, cx);
                });
            }
        }
        self.sync_inline_values(cx);
    }
    /// Sample-only snapshots bypass breakpoint/stack refresh. Update decorations
    /// without issuing reads or changing the selected source location.
    pub(crate) fn sync_live_sample_counts(&self, cx: &mut Context<Self>) {
        let selected = self.presentations.views.get(&PanelKind::Source).and_then(|v| v.selected.clone());
        for (path, document) in &self.code_sources.documents {
            let lines = document.read(cx).lines(cx);
            let mut views = vec![(selected.as_ref(), document.read(cx).primary())];
            for (role, input) in &self.code_sources.inputs {
                if self.code_sources.state.cores.get(role).and_then(|c| c.cursor.as_ref())
                    .is_some_and(|c| self.source_matches(&c.source.path, path)) {
                    views.push((Some(role), input.clone()));
                }
            }
            for (role, input) in views {
                let counts = role.map(|role| self.source_sample_counts(role, path, &lines));
                input.update(cx, |input, cx| input.set_sample_counts(counts, cx));
            }
        }
    }
    fn source_sample_counts(&self, role: &CoreRole, path: &Path, lines: &LineMap) -> std::collections::BTreeMap<u32, u64> {
        let mut counts = std::collections::BTreeMap::<u32, u64>::new();
        let Some(connection) = &self.live.snapshot.connection else { return counts; };
        let Some(core) = connection.cores().get(role) else { return counts; };
        let Some(image) = self.source_image_at(role, path) else { return counts; };
        let mut files = std::collections::BTreeMap::new();
        for (line, count) in self.live.snapshot.pc_profiles.lines() {
            let scope = &line.scope;
            if scope.session.as_deref() != Some(connection.session_id())
                || scope.incarnation != Some(connection.incarnation())
                || scope.core.as_deref() != Some(role.0.as_str())
                || scope.endpoint.as_deref() != Some(core.endpoint.as_str())
                || scope.source_revision != Some(core.source_revision)
                || scope.image.as_deref() != Some(image.as_str()) { continue; }
            if !*files.entry(&line.file).or_insert_with(|| self.source_matches(&line.file, path)) { continue; }
            let total = counts.entry(lines.shown_row(line.line.saturating_sub(1))).or_default();
            *total = total.saturating_add(*count);
        }
        counts
    }
    /// Markers name lines of the saved file; `lines` places them on the rows
    /// shown while edits are unsaved.
    fn source_markers(
        &mut self,
        execution_role: &CoreRole,
        path: &Path,
        lines: &LineMap,
        cx: &App,
    ) -> (Vec<GutterMarker>, Vec<(u32, Hsla)>) {
        let p = va_gpui_kit::theme::current_palette(cx);
        let mut markers = Vec::new();
        let mut backgrounds = Vec::new();
        let role = self.file_role(execution_role, path);
        let image = self.source_image_at(role, path);
        let saved = self.saved_point_rows(role);
        let mut mark = |source: &SourceLocation, glyph: &str, label: String, color: Rgba| {
            if self.source_matches(&source.path, path) {
                markers.push(GutterMarker {
                    row: lines.shown_row(source.line.saturating_sub(1)),
                    glyph: glyph.to_owned().into(),
                    label: label.into(),
                    color: color.into(),
                });
            }
        };
        let mut removals = std::collections::BTreeSet::new();
        for request in self.live.snapshot.waiting_breakpoints.iter().filter(|request|
            &request.context.role == role && image.as_deref() == Some(&request.context.image)
                && request.context.matches(self.live.snapshot.connection.as_ref())) {
            let (source, change) = match &request.action {
                SourceBreakpointAction::Add { .. } if request.saved_id.is_some() => continue,
                SourceBreakpointAction::Add { .. } => (&request.source, "Breakpoint pending until halt"),
                SourceBreakpointAction::Remove { number } => {
                    removals.insert(number.as_str());
                    let landed = self.live.snapshot.source_breakpoints.get(role)
                        .and_then(|points| points.confirmed_point(&request.context, number))
                        .and_then(|point| point.source.as_ref());
                    (landed.unwrap_or(&request.source), "Breakpoint removal pending until halt")
                }
            };
            mark(source, "◇", format!("{} · {change}", role.0), p.warn);
        }
        for point in &saved {
            if image.as_deref().is_some_and(|image| image != point.target.image_id.0) { continue }
            let (glyph, color) = match point.point.as_ref().map(|p| p.status()) {
                Some(BreakpointStatus::Set | BreakpointStatus::Conditional) => ("●", p.danger),
                Some(BreakpointStatus::Disabled) => ("○", p.text_dim),
                _ if point.bind_failed() => ("×", p.err),
                _ => ("◇", p.warn),
            };
            mark(&point.source, glyph, point.message.clone(), color);
        }
        let state = self.live.snapshot.source_breakpoints.get(role).filter(|s| {
            s.context.as_ref().is_some_and(|c| {
                c.matches(self.live.snapshot.connection.as_ref())
                    && Some(c.image.as_str()) == image.as_deref()
            })
        });
        #[cfg(feature = "automation")]
        let state = state.or_else(|| {
            self.code_sources
                .preview
                .as_ref()
                .and_then(|_| self.code_sources.preview_breakpoints.get(role))
        });
        if let Some(state) = state {
            for point in state
                .points
                .iter()
                .filter(|point| !removals.contains(point.number.as_str()))
                .filter(|b| self.breakpoint_image(role, b).as_deref().is_none_or(|owner| Some(owner) == image.as_deref()))
                .filter(|b| !saved.iter().any(|s| s.point.as_ref().is_some_and(|p| p.number == b.number)))
            {
                if let Some(source) = &point.source {
                    let point_image = self.breakpoint_image(role, point);
                    let (glyph, status, color) = match point.status() {
                        BreakpointStatus::Set => ("●", "set", p.danger),
                        BreakpointStatus::Disabled => ("○", "disabled", p.text_dim),
                        BreakpointStatus::Pending => ("◇", "pending", p.warn),
                        BreakpointStatus::Rejected => ("×", "rejected", p.err),
                        BreakpointStatus::Conditional => ("◆", "conditional", p.danger),
                    };
                    mark(
                        source,
                        glyph,
                        format!(
                            "{} · breakpoint · {status} · {}{}",
                            role.0,
                            point_image.as_deref().unwrap_or("image unknown"),
                            point
                                .condition
                                .as_ref()
                                .map_or(String::new(), |c| format!(" · {c}"))
                        ),
                        color,
                    );
                }
            }
            if let Some(outcome) = &state.outcome {
                let (request, glyph, reason) = match outcome {
                    SourceBreakpointOutcome::Pending(request) => {
                        (request, "◇", "Breakpoint request pending")
                    }
                    SourceBreakpointOutcome::Rejected { request, reason } => {
                        (request, "×", reason.as_str())
                    }
                    SourceBreakpointOutcome::Unknown { request, reason } => {
                        (request, "◇", reason.as_str())
                    }
                };
                mark(
                    &request.source,
                    glyph,
                    format!("{} · {reason}", role.0),
                    p.warn,
                );
            }
        }
        let role = execution_role;
        drop(mark);
        coalesce_breakpoint_markers(&mut markers);
        let mut mark = |source: &SourceLocation, glyph: &str, label: String, color: Rgba| {
            if self.source_matches(&source.path, path) {
                markers.push(GutterMarker {
                    row: lines.shown_row(source.line.saturating_sub(1)),
                    glyph: glyph.to_owned().into(),
                    label: label.into(),
                    color: color.into(),
                });
            }
        };
        if let Some(core) = self
            .code_sources
            .state
            .cores
            .get(role)
            .filter(|c| !c.pending && c.state == Some(RunState::Halted))
        {
            if let Some(halt) = &core.halt {
                mark(
                    halt,
                    "▶",
                    format!("{} · current program counter", role.0),
                    p.warn,
                );
                if self.source_matches(&halt.path, path) {
                    backgrounds.push((lines.shown_row(halt.line.saturating_sub(1)), p.warn_soft.into()));
                }
            }
            if let Some(cursor) = core.cursor.as_ref().filter(|c| c.frame > 0) {
                mark(
                    &cursor.source,
                    "↪",
                    format!("{} · selected frame #{}", role.0, cursor.frame),
                    p.accent,
                );
                if self.source_matches(&cursor.source.path, path) {
                    backgrounds.insert(
                        0,
                        (lines.shown_row(cursor.source.line.saturating_sub(1)), p.accent_soft.into()),
                    );
                }
            }
        }
        (markers, backgrounds)
    }
}

pub(crate) fn same_source_path(left: &Path, right: &Path) -> bool {
    if left == right { return true; }
    let style = util::paths::PathStyle::local();
    let normalize = |path: &Path| {
        let path = util::paths::SanitizedPath::from_arc(path.into());
        style.normalize_lexically(path.as_path())
    };
    let left = normalize(left);
    let right = normalize(right);
    left == right || cfg!(windows) && left.to_str().zip(right.to_str())
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

pub(crate) fn choose_saved_point<'a>(
    points: &'a [crate::saved_breakpoints::SavedPointRow],
    path: &Path,
    line: u32,
) -> Result<Option<&'a crate::saved_breakpoints::SavedPointRow>, String> {
    // A click at an original line selects that intent even if other requests
    // landed there. An ambiguous landing must never delete a group implicitly.
    let requested: Vec<_> = points.iter().filter(|point| {
        same_source_path(Path::new(&point.requested.path), path) && point.requested.line == line
    }).collect();
    let candidates: Vec<_> = if requested.is_empty() { points.iter().collect() } else { requested };
    match candidates.as_slice() {
        [] => Ok(None),
        [point] => Ok(Some(point)),
        _ => Err("Several breakpoints resolve here. Remove the individual breakpoint in Breakpoints, or click its original line".into()),
    }
}

fn coalesce_breakpoint_markers(markers: &mut Vec<GutterMarker>) {
    let mut rows: std::collections::BTreeMap<u32, GutterMarker> = Default::default();
    for marker in markers.drain(..) {
        if let Some(existing) = rows.get_mut(&marker.row) {
            existing.label = format!("{}\n{}", existing.label, marker.label).into();
            if matches!(marker.glyph.as_ref(), "●" | "◆") {
                existing.glyph = marker.glyph;
                existing.color = marker.color;
            }
        } else {
            rows.insert(marker.row, marker);
        }
    }
    markers.extend(rows.into_values());
}

#[cfg(test)]
mod tests {
    use super::{choose_saved_point, coalesce_breakpoint_markers};
    use crate::saved_breakpoints::SavedPointRow;
    use bkpt_debug_model::SourceLocation;
    use gpui::rgb;
    use gpui_component::input::GutterMarker;
    use std::path::Path;

    #[gpui::test]
    fn source_breakpoint_uses_the_compiled_file_owner_and_keeps_shared_files_scoped(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        use bkpt_debug_runtime::source_index::{ImageSources, SourceIndex, source_path};
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, _| {
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let mut first = setup.session.cores[0].clone();
            first.role = "left".into();
            let mut second = first.clone();
            second.role = "right".into();
            setup.session.cores = vec![second.clone(), first.clone()];
            let file = setup.root.join("consumer").join("main.c");
            let other = setup.root.join("producer").join("main.c");
            let shared = setup.root.join("shared.h");
            let files = |paths: &[&Path]| Ok(ImageSources {
                code: Default::default(), ambiguous_zero: Default::default(), identity: "build".into(),
                files: paths.iter().map(|path| source_path(&path.to_string_lossy())).collect(),
                functions: Default::default(), built: None,
            });
            workspace.code_sources.index = Some(SourceIndex { images: [
                ((second.role.clone(), "app".into()), files(&[&file, &shared])),
                ((first.role.clone(), "app".into()), files(&[&other, &shared])),
            ].into() });
            workspace.live.setup = Some(setup);
            assert_eq!(workspace.file_role(&first.role, &file), &second.role);
            assert_eq!(workspace.file_role(&second.role, &other), &first.role);
            assert_eq!(workspace.file_role(&first.role, &shared), &first.role);
            assert_eq!(workspace.file_role(&second.role, &shared), &second.role);
            workspace.code_sources.index.as_mut().unwrap().images.insert(
                (first.role.clone(), "app".into()), Err("unread ELF".into()));
            assert_eq!(workspace.file_role(&first.role, &file), &first.role,
                "An unread peer cannot establish exclusive ownership");
        });
    }

    #[gpui::test]
    fn replay_source_navigation_does_not_request_live_breakpoints(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        use bkpt_debug_model::{CoreState, DebugSession, RunState};
        use bkpt_debug_runtime::source_index::{ImageSources, SourceIndex, source_path};
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let role = bkpt_debug_model::config::CoreRole("application".into());
            let path = setup.root.join("main.c");
            let mut model = DebugSession::new(setup.session.clone()).unwrap();
            model.connect("recorded-session".into(), 0, vec![CoreState {
                role: role.clone(), endpoint: "ap0".into(), state: RunState::Halted,
                state_revision: 1, stop_id: 1, source_revision: 1,
                artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
            }]).unwrap();
            workspace.live.setup = Some(setup);
            workspace.live.snapshot.connection = model.connection().cloned();
            workspace.code_sources.state.observe(model.connection(), &[(role.clone(), SourceLocation {
                path: path.to_string_lossy().into_owned(), line: 50,
            })].into());
            workspace.code_sources.index = Some(SourceIndex { images: [((role.clone(), "app".into()), Ok(ImageSources {
                code: Default::default(), ambiguous_zero: Default::default(), identity: "build".into(), files: [source_path(&path.to_string_lossy())].into(), functions: Default::default(), built: None,
            }))].into() });
            assert_eq!(workspace.source_image(&role).as_deref(), Some("app"));
            workspace.recordings.path = Some(std::env::temp_dir().join("recorded-session"));
            workspace.sync_source_markers(cx);
            assert!(workspace.recordings.error.is_none());
            assert!(workspace.code_sources.breakpoint_reads.is_empty());
        });
    }

    fn saved(id: &str, requested: u32, landed: u32, image: &str) -> SavedPointRow {
        SavedPointRow {
            id: id.into(),
            target: bkpt_debug_model::config::ImageTarget { core_role: "core".into(), image_id: image.into() },
            requested: SourceLocation { path: "main.c".into(), line: requested },
            source: SourceLocation { path: "main.c".into(), line: landed },
            point: None,
            message: String::new(),
        }
    }

    #[test]
    fn converged_breakpoints_select_original_intent_and_never_remove_an_ambiguous_group() {
        let mut points = vec![saved("a", 215, 219, "app"), saved("b", 217, 219, "app")];
        assert!(choose_saved_point(&points, Path::new("main.c"), 219).is_err());
        assert_eq!(choose_saved_point(&points, Path::new("main.c"), 215).expect("selection").expect("point").id, "a");
        points.push(saved("c", 219, 219, "app"));
        assert_eq!(choose_saved_point(&points, Path::new("main.c"), 219).expect("selection").expect("point").id, "c");
        points.push(saved("d", 219, 219, "secure"));
        assert!(choose_saved_point(&points, Path::new("main.c"), 219).is_err());
    }

    #[test]
    fn one_marker_keeps_all_converged_requests_in_its_tooltip() {
        let mut markers = ["215 → 219", "217 → 219", "219"].into_iter().map(|label| GutterMarker {
            row: 218, glyph: "●".into(), label: label.to_owned().into(), color: rgb(0xff0000).into(),
        }).collect();
        coalesce_breakpoint_markers(&mut markers);
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].label.as_ref(), "215 → 219\n217 → 219\n219");
    }
}
