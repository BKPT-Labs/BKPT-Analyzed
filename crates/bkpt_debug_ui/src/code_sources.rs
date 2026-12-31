// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve source once per document; preserve a separate viewport per logical core.
use crate::{CorePresentation, DebugEvent, DebugWorkspace, PanelKind};
use bkpt_debug_model::{config::CoreRole, SourceCursor, SourceLocation, Sources};
use crate::native_source::Document;
use gpui::*;
use crate::native_source::SourceView as InputState;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug)]
pub struct SourceRequest {
    pub recorded: bool,
    pub role: CoreRole,
    pub cursor: SourceCursor,
    pub path: PathBuf,
    pub generation: u64,
}
#[derive(Default)]
pub(crate) struct CodeSources {
    pub active_editor: Option<WeakEntity<editor::Editor>>,
    pub disassembly: std::cell::RefCell<BTreeMap<bkpt_debug_model::PanelId, Entity<crate::disassembly_view::DisassemblyView>>>,
    pub subscriptions: BTreeMap<PathBuf, Subscription>,
    pub images: BTreeMap<(CoreRole, PathBuf), String>,
    pub frame_images: BTreeMap<CoreRole, (bkpt_debug_runtime::SourceContext, PathBuf, u64)>,
    pub index_key: String,
    pub index: Option<bkpt_debug_runtime::source_index::SourceIndex>,
    /// Looks at ELF times while a file is newer than its build; see
    /// `watch_build_times`.
    pub build_watch: Option<Task<()>>,
    /// The ELF times and sizes the last watch-triggered reload read, how many
    /// reloads read them, and when the last one started.
    pub build_reloaded: Option<(Vec<Option<(std::time::SystemTime, u64)>>, u32, std::time::Instant)>,
    pub breakpoint_reads: BTreeMap<CoreRole, (bkpt_debug_runtime::SourceContext, u64, u64)>,
    pub marker_messages: BTreeMap<CoreRole, String>,
    pub next_breakpoint: u64,
    pub after_save: Option<bkpt_debug_runtime::Command>,
    pub settled_breakpoints: BTreeMap<String, (bkpt_debug_model::SourceLocation, String)>,
    pub selected_frames: BTreeMap<CoreRole, crate::frame_selection::SelectedFrame>,
    pub pinned_frames: std::collections::BTreeSet<bkpt_debug_model::PanelId>,
    pub pinned_images: std::collections::BTreeSet<bkpt_debug_model::PanelId>,
    pub state: Sources,
    #[cfg(feature = "automation")]
    pub preview: Option<bkpt_debug_model::DebugSession>,
    #[cfg(feature = "automation")]
    pub preview_breakpoints: BTreeMap<CoreRole, bkpt_debug_runtime::SourceBreakpoints>,
    pub documents: BTreeMap<PathBuf, Entity<Document>>,
    pub inputs: BTreeMap<CoreRole, Entity<InputState>>,
    pub requested: BTreeMap<CoreRole, SourceCursor>,
    pub applied: BTreeMap<CoreRole, SourceCursor>,
    pub errors: BTreeMap<CoreRole, String>,
    /// Ignore an outstanding automatic reveal for this stop after the engineer opens a file.
    pub manual_file_at: Option<SourceRequest>,
    pub host_navigation: Option<(CoreRole, SourceCursor)>,
    pub explicit_navigation: Option<(CoreRole, SourceCursor)>,
}
impl DebugWorkspace {
    pub fn set_active_source_editor(&mut self, editor: Option<Entity<editor::Editor>>, cx: &mut Context<Self>) {
        let editor = editor.map(|editor| editor.downgrade());
        if self.code_sources.active_editor != editor {
            self.code_sources.active_editor = editor;
            cx.notify();
        }
    }
    pub fn document_registered(&self, path: &std::path::Path, document: &Entity<Document>) -> bool {
        self.code_sources.documents.get(path) == Some(document)
    }
    #[cfg(feature = "automation")]
    pub(crate) fn displayed_source_input(&self, role: &CoreRole, cx: &App) -> Option<Entity<InputState>> {
        if self.source.is_some() && !self.split_source_visible()
            && self.presentations.views.get(&PanelKind::Source).and_then(|view| view.selected.as_ref()) == Some(role) {
            if let Some(document) = self.active_source_path(cx).and_then(|path| self.code_sources.documents.get(&path)) {
                return Some(document.read(cx).primary());
            }
        }
        if self.source.is_some() && !self.split_source_visible() && self.source_follows(role) {
            let cursor = self.code_sources.state.cores.get(role)?.cursor.as_ref()?;
            let document = self.code_sources.documents.get(&self.source_path(&cursor.source.path))?;
            Some(document.read(cx).primary())
        } else {
            self.code_sources.inputs.get(role).cloned()
        }
    }
    pub fn file_core_labels(&self, path: &std::path::Path) -> Vec<String> {
        self.code_sources
            .state
            .cores
            .iter()
            .filter_map(|(role, core)| {
                let cursor = core.cursor.as_ref()?;
                let file = self.source_path(&cursor.source.path);
                (file == path).then(|| self.core_label(role))
            })
            .collect()
    }
    pub fn register_document(
        &mut self,
        path: PathBuf,
        document: Entity<Document>,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        let hover_path = path.clone();
        document.update(cx, |document, cx| {
            document.set_hover(std::rc::Rc::new(move |view, position, window, cx| {
                let Some(workspace) = workspace.upgrade() else { return Task::ready(None) };
                workspace.update(cx, |workspace, cx| workspace.hover_value(&hover_path, view, position, window, cx))
            }), cx);
        });
        let event_path = path.clone();
        let subscription = cx.subscribe(&document, move |this, _, event, cx| {
            this.perf.count(crate::perf::Counter::NotifyDocument, 1);
            if let crate::native_source::DocumentEvent::Gutter { view, row, revision } = event {
                this.source_gutter(&event_path, view, *row, *revision, cx);
            }
            if let crate::native_source::DocumentEvent::ContextAction { view, id, word, row: _, revision } = event {
                if id == "set-run-to" {
                    this.source_run_to(&event_path, view, word, *revision, cx);
                }
            }
            if let crate::native_source::DocumentEvent::InlineWatch { view, word, position, revision } = event {
                this.toggle_inline_watch(&event_path, view, word, *position, *revision, cx);
            }
            cx.notify();
        });
        self.code_sources.subscriptions.insert(path.clone(), subscription);
        self.code_sources.documents.insert(path, document);
        self.sync_source_markers(cx);
        cx.notify();
    }
    pub fn source_request_current(&self, request: &SourceRequest) -> bool {
        if request.recorded != self.recordings.active() { return false; }
        if self.recordings.active() {
            return self.recordings.source_request.as_ref().is_some_and(|wanted|
                wanted.generation == request.generation && wanted.cursor == request.cursor && wanted.path == request.path && wanted.role == request.role);
        }
        request.generation == self.live.generation
            && self
                .code_sources
                .state
                .cores
                .get(&request.role)
                .and_then(|core| core.cursor.as_ref())
                == Some(&request.cursor)
    }
    pub fn source_uses(&self, path: &std::path::Path) -> bool {
        self.code_sources
            .state
            .cores
            .values()
            .filter_map(|c| c.cursor.as_ref())
            .any(|c| {
                self.source_path(&c.source.path) == path
            })
    }
    pub fn forget_document(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        self.code_sources.documents.remove(path);
        self.code_sources.subscriptions.remove(path);
        self.code_sources.requested.clear();
        self.code_sources.applied.clear();
        self.code_sources.inputs.clear();
        cx.notify();
    }
    pub(crate) fn keep_opened_file_at_current_stop(&mut self) {
        self.code_sources.manual_file_at = if self.recordings.active() {
            self.recordings.source_request.clone()
        } else {
            self.presentations.views.get(&PanelKind::Source)
                .and_then(|view| view.selected.as_ref())
                .and_then(|role| {
                    let cursor = self.code_sources.state.cores.get(role)?.cursor.clone()?;
                    Some(SourceRequest {
                        recorded: false,
                        role: role.clone(),
                        path: self.source_path(&cursor.source.path),
                        cursor,
                        generation: self.live.generation,
                    })
                })
        };
    }

    pub fn source_follows(&self, role: &CoreRole) -> bool {
        if self.code_sources.manual_file_at.as_ref().is_some_and(|request|
            &request.role == role && self.source_request_current(request)) {
            return false;
        }
        if self.recordings.active() {
            return self.recordings.source_request.as_ref().is_some_and(|request| &request.role == role);
        }
        if matches!(self.live.snapshot.control.driver, bkpt_debug_runtime::DebugActor::Agent(_)) && !self.live.follow_agent {
            return self.code_sources.explicit_navigation.as_ref().is_some_and(|(selected, cursor)| selected == role
                && self.code_sources.state.cores.get(role).and_then(|core| core.cursor.as_ref()) == Some(cursor));
        }
        self.presentations
            .views
            .get(&PanelKind::Source)
            .is_some_and(|v| {
                v.mode == CorePresentation::Selected && v.selected.as_ref() == Some(role)
            })
    }
    pub fn source_failed(
        &mut self,
        request: &SourceRequest,
        error: String,
        cx: &mut Context<Self>,
    ) {
        if self.recordings.active() && self.source_request_current(request) {
            self.recordings.error = Some(format!("Recorded source is unavailable: {error}"));
            self.recordings.source_request = None;
            cx.notify();
            return;
        }
        if self.source_request_current(request) {
            self.code_sources.errors.insert(request.role.clone(), error);
            cx.notify();
        }
    }
    pub(crate) fn navigate_source(
        &mut self,
        role: CoreRole,
        source: SourceLocation,
        frame: u32,
        cx: &mut Context<Self>,
    ) {
        self.code_sources.frame_images.remove(&role);
        self.code_sources.images.retain(|(r, _), _| r != &role);
        self.code_sources.manual_file_at = None;
        self.code_sources.state.select(&role, source, frame);
        self.code_sources.explicit_navigation = self.code_sources.state.cores.get(&role)
            .and_then(|core| core.cursor.clone()).map(|cursor| (role.clone(), cursor));
        if let Some(view) = self.presentations.views.get_mut(&PanelKind::Source) {
            view.selected = Some(role.clone());
            if let Some((_, lane)) = view.slots.iter().find(|(r, _)| r == &role) {
                if let Some(input) = self.live.inputs.get_mut(&lane.id) {
                    input.selection.frame = frame;
                }
            }
        }
        self.reveal_source(cx);
        self.sync_visible(cx);
        cx.notify();
    }
    pub(crate) fn code_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_source_index(cx);
        let cursors: Vec<_> = self
            .code_sources
            .state
            .cores
            .iter()
            .filter_map(|(r, c)| c.cursor.clone().map(|cursor| (r.clone(), cursor)))
            .collect();
        for (role, cursor) in cursors {
            if self.code_sources.applied.get(&role) != Some(&cursor) {
                self.code_sources.images.retain(|(r, _), _| r != &role);
            }
            let source_lane = self
                .presentations
                .views
                .get(&PanelKind::Source)
                .and_then(|v| v.slots.iter().find(|(r, _)| r == &role))
                .map(|(_, lane)| *lane);
            if let Some(lane) = source_lane {
                if let Some(input) = self
                    .live
                    .inputs
                    .get_mut(&lane.id)
                    .filter(|input| input.selection.frame != cursor.frame)
                {
                    input.selection.frame = cursor.frame;
                    if self.code_mode != crate::CodeMode::Source {
                        self.refresh(lane, cx);
                    }
                }
            }
            let path = self.source_path(&cursor.source.path);
            let request = SourceRequest {
                recorded: false,
                role: role.clone(),
                cursor: cursor.clone(),
                path: path.clone(),
                generation: self.live.generation,
            };
            let requested = self.code_sources.requested.get(&role) == Some(&cursor);
            let follow = self.source_follows(&role);
            let host_navigation = (role.clone(), cursor.clone());
            if self.source.is_some()
                && (!requested
                    || (follow
                        && self.code_sources.host_navigation.as_ref() != Some(&host_navigation)))
            {
                self.code_sources
                    .requested
                    .insert(role.clone(), cursor.clone());
                if follow {
                    self.code_sources.host_navigation = Some(host_navigation);
                }
                cx.emit(DebugEvent::OpenLocation(request.clone()));
            } else if self.source.is_none()
                && !requested
                && !self.code_sources.documents.contains_key(&path)
            {
                self.code_sources
                    .requested
                    .insert(role.clone(), cursor.clone());
                let load_path = path.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let result = cx
                        .background_spawn(async move {
                            std::fs::read_to_string(&load_path)
                                .map_err(|e| format!("Cannot read {}: {e}", load_path.display()))
                        })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        if !this.source_request_current(&request) {
                            return;
                        }
                        match result {
                            Ok(text) => {
                                let input = crate::native_source::preview(text, &request.path, window, cx);
                                let editor = input.read(cx).editor.clone();
                                let document = cx.new(|cx| Document::new(editor, window, cx));
                                if !this.code_sources.documents.contains_key(&request.path) {
                                    this.register_document(request.path, document, cx);
                                }
                                cx.notify();
                            }
                            Err(error) => this.source_failed(&request, error, cx),
                        }
                    });
                })
                .detach();
            }
            let Some(document) = self.code_sources.documents.get(&path).cloned() else {
                if let Some(old) = self.code_sources.inputs.remove(&role) {
                    old.update(cx, |input, cx| { input.set_gutter(true, vec![], cx); input.set_line_backgrounds(vec![], cx); input.set_sample_counts(None, cx); input.set_values(None, cx); });
                }
                self.code_sources.applied.remove(&role);
                continue;
            };
            let input = document.update(cx, |doc, cx| doc.view(&role.0, window, cx));
            if self.code_sources.applied.get(&role) != Some(&cursor) {
                // The cursor names a saved line; unsaved edits can move it.
                let row = document.read(cx).current_lines(cx).shown_row(cursor.source.line.saturating_sub(1));
                input.update(cx, |input, cx| input.reveal_line_centered(row, cx));
                self.code_sources
                    .applied
                    .insert(role.clone(), cursor.clone());
                self.code_sources.errors.remove(&role);
            }
            self.code_sources.inputs.insert(role, input);
        }
        self.sync_source_markers(cx);
    }
}

#[cfg(test)]
mod tests {
    use crate::{code_sources::SourceRequest, DebugWorkspace};
    use bkpt_debug_model::{config::CoreRole, SourceCursor, SourceLocation};
    #[test]
    fn replay_shows_its_source_then_returns_to_the_project_split() {
        let mut view = DebugWorkspace::new();
        let code = crate::PanelKind::Source;
        view.presentations.ensure(code, &["first".into(), "second".into()]);
        view.presentations.views.get_mut(&code).unwrap().mode = crate::CorePresentation::Stacked;
        assert!(view.split_source_visible());
        view.recordings.path = Some("session.sqlite".into());
        assert!(!view.split_source_visible());
        view.recordings.path = None;
        assert!(view.split_source_visible());
        assert_eq!(view.presentations.views[&code].mode, crate::CorePresentation::Stacked);
    }
    #[test]
    fn agent_follow_off_preserves_explicit_navigation_without_following_later_stops() {
        let mut view = DebugWorkspace::new();
        view.live.follow_agent = false;
        let role: CoreRole = "application".into();
        view.live.snapshot.control.driver = bkpt_debug_runtime::DebugActor::Agent("one".into());
        let cursor = SourceCursor { source: SourceLocation { path: "main.c".into(), line: 20 }, frame: 2, navigation: 1 };
        view.code_sources.state.cores.entry(role.clone()).or_default().cursor = Some(cursor.clone());
        assert!(!view.source_follows(&role));
        view.code_sources.explicit_navigation = Some((role.clone(), cursor));
        assert!(view.source_follows(&role));
        view.code_sources.state.cores.get_mut(&role).unwrap().cursor.as_mut().unwrap().navigation += 1;
        assert!(!view.source_follows(&role));
    }
    #[test]
    fn opening_a_file_takes_precedence_over_an_outstanding_stop_reveal() {
        let mut view = DebugWorkspace::new();
        let role: CoreRole = "app".into();
        let cursor = SourceCursor {
            source: SourceLocation { path: "halt.c".into(), line: 3 },
            frame: 0,
            navigation: 1,
        };
        view.presentations.ensure(crate::PanelKind::Source, std::slice::from_ref(&role));
        view.code_sources.state.cores.entry(role.clone()).or_default().cursor = Some(cursor.clone());
        assert!(view.source_follows(&role));
        view.keep_opened_file_at_current_stop();
        assert!(!view.source_follows(&role));
        view.code_sources.state.cores.get_mut(&role).unwrap().cursor.as_mut().unwrap().navigation += 1;
        assert!(view.source_follows(&role));
    }

    #[test]
    fn recorded_navigation_has_its_own_core_frame_and_generation() {
        let mut view = DebugWorkspace::new();
        let request = SourceRequest {
            recorded: true,
            role: "recorded-core".into(),
            cursor: SourceCursor { source: SourceLocation { path: "fault.c".into(), line: 68 }, frame: 2, navigation: 12 },
            path: "fault.c".into(), generation: 12,
        };
        view.recordings.path = Some("session.sqlite".into());
        view.recordings.source_request = Some(request.clone());
        assert!(view.source_request_current(&request));
        assert!(view.source_follows(&request.role));
        assert!(!view.source_follows(&"live-core".into()));
        let mut stale = request.clone();
        stale.cursor.frame = 0;
        assert!(!view.source_request_current(&stale));
        view.recordings.source_request = None;
        assert!(!view.source_request_current(&request));
        view.recordings.path = None;
        view.live.generation = request.generation;
        view.code_sources.state.cores.entry(request.role.clone()).or_default().cursor = Some(request.cursor.clone());
        assert!(!view.source_request_current(&request));
    }
    #[test]
    fn pending_load_must_match_core_navigation_and_session_generation() {
        let mut view = DebugWorkspace::new();
        let role: CoreRole = "worker".into();
        let cursor = SourceCursor {
            source: SourceLocation {
                path: "shared.c".into(),
                line: 99,
            },
            frame: 2,
            navigation: 5,
        };
        view.code_sources
            .state
            .cores
            .entry(role.clone())
            .or_default()
            .cursor = Some(cursor.clone());
        let request = SourceRequest {
            recorded: false,
            role: role.clone(),
            cursor,
            path: "shared.c".into(),
            generation: 0,
        };
        assert!(view.source_request_current(&request));
        view.code_sources
            .state
            .cores
            .get_mut(&role)
            .unwrap()
            .cursor
            .as_mut()
            .unwrap()
            .navigation += 1;
        assert!(!view.source_request_current(&request));
        view.code_sources.state.cores.get_mut(&role).unwrap().cursor = Some(request.cursor.clone());
        view.live.generation += 1;
        assert!(!view.source_request_current(&request));
    }
}
