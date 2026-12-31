// SPDX-License-Identifier: GPL-3.0-or-later

use editor::{
    Editor, EditorEvent, ExternalDebugMarker, ExternalDebugger, ExternalHover, ExternalValues, SelectionEffects,
    scroll::Autoscroll,
};
use gpui::{prelude::*, *};
use gpui_component::input::GutterMarker;
use language::{Buffer, BufferEvent, DiskState};
use crate::source_syntax::{self, WatchedWord};
use std::{cell::RefCell, collections::{BTreeMap, BTreeSet}, ops::Range, path::Path, rc::Rc, sync::Arc, time::{Duration, Instant, SystemTime}};
use text::{Point, ToPoint as _};
use std::hash::{Hash, Hasher};

pub struct SourceView {
    pub editor: Entity<Editor>,
    window: AnyWindowHandle,
    decorations: ExternalDebugger,
    _subscription: Subscription,
}

/// Answers what the debugger knows about a place in the text of a view.
pub type SourceHover = Rc<dyn Fn(&Entity<SourceView>, text::Anchor, &mut Window, &mut App) -> Task<Option<ExternalHover>>>;

pub enum SourceEvent {
    Gutter {
        row: u32,
        revision: u64,
    },
    ContextAction {
        id: String,
        word: String,
        row: u32,
        revision: u64,
    },
    InlineWatch {
        word: String,
        position: Point,
        revision: u64,
    },
}
impl EventEmitter<SourceEvent> for SourceView {}

impl SourceView {
    pub fn new(editor: Entity<Editor>, window: &Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&editor, |this, _, event, cx| {
            if let EditorEvent::ExternalBreakpointRequested { row } = event {
                cx.emit(SourceEvent::Gutter {
                    row: *row,
                    revision: this.buffer_revision(cx),
                });
            }
            if let EditorEvent::ExternalRunToRequested { word, row } = event {
                cx.emit(SourceEvent::ContextAction {
                    id: "set-run-to".into(),
                    word: word.clone(),
                    row: *row,
                    revision: this.buffer_revision(cx),
                });
            }
            if let EditorEvent::ExternalInlineWatchRequested { word, position } = event {
                cx.emit(SourceEvent::InlineWatch {
                    word: word.clone(),
                    position: *position,
                    revision: this.buffer_revision(cx),
                });
            }
            // Navigation and caret events belong to the editor. Forward only
            // changes that affect source freshness or debugger decorations.
            if matches!(
                event,
                EditorEvent::BufferEdited
                    | EditorEvent::DirtyChanged
                    | EditorEvent::Saved
                    | EditorEvent::FileHandleChanged
            ) {
                cx.notify();
            }
        });
        editor.update(cx, |editor, cx| {
            editor.set_external_debugger(Some(ExternalDebugger::default()), cx)
        });
        let cleanup = editor.clone();
        cx.on_release(move |_, cx| {
            cleanup.update(cx, |editor, cx| {
                editor.set_external_debugger(None, cx);
                editor.set_external_hover(None);
                editor.hide_external_hover(cx);
            })
        })
        .detach();
        Self {
            editor,
            window: window.window_handle(),
            decorations: Default::default(),
            _subscription: subscription,
        }
    }
    pub fn buffer_revision(&self, cx: &App) -> u64 {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.text_version(cx).hash(&mut hash);
        hash.finish()
    }
    fn text_version(&self, cx: &App) -> Option<(EntityId, clock::Global)> {
        let buffer = self.editor.read(cx).buffer().read(cx).as_singleton()?;
        Some((buffer.entity_id(), buffer.read(cx).version()))
    }
    pub fn set_gutter(&mut self, _: bool, markers: Vec<GutterMarker>, cx: &mut Context<Self>) {
        self.decorations.markers = markers
            .into_iter()
            .map(|m| ExternalDebugMarker {
                row: m.row,
                glyph: m.glyph,
                label: m.label,
                color: m.color,
            })
            .collect();
        self.apply_decorations(cx);
    }
    pub fn set_line_backgrounds(&mut self, rows: Vec<(u32, Hsla)>, cx: &mut Context<Self>) {
        self.decorations.backgrounds = rows;
        self.apply_decorations(cx);
    }
    pub fn set_sample_counts(&mut self, counts: Option<BTreeMap<u32, u64>>, cx: &mut Context<Self>) {
        if self.decorations.sample_counts.as_deref() == counts.as_ref() { return; }
        self.decorations.sample_counts = counts.map(std::sync::Arc::new);
        self.apply_decorations(cx);
    }
    pub fn set_values(&mut self, values: Option<Arc<ExternalValues>>, cx: &mut Context<Self>) {
        if self.decorations.values == values { return; }
        self.decorations.values = values;
        self.apply_decorations(cx);
    }
    #[cfg(any(test, feature = "automation"))]
    pub fn values(&self) -> Option<&ExternalValues> {
        self.decorations.values.as_deref()
    }
    fn set_hover(&self, hover: SourceHover, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        self.editor.update(cx, |editor, _| {
            editor.set_external_hover(Some(Rc::new(move |position, window, cx| match view.upgrade() {
                Some(view) => hover(&view, position, window, cx),
                None => Task::ready(None),
            })))
        });
    }
    #[cfg(feature = "automation")]
    pub fn sample_counts(&self) -> Option<&BTreeMap<u32, u64>> {
        self.decorations.sample_counts.as_deref()
    }
    fn apply_decorations(&self, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_external_debugger(Some(self.decorations.clone()), cx)
        });
    }
    pub fn reveal_line_centered(&mut self, row: u32, cx: &mut Context<Self>) {
        let editor = self.editor.downgrade();
        let window = self.window;
        cx.defer(move |cx| {
            if let Err(error) = window.update(cx, |_, window, cx| {
                if let Err(error) = editor.update(cx, |editor, cx| {
                    let snapshot = editor.buffer().read(cx).snapshot(cx);
                    let point = snapshot.clip_point(Point::new(row, 0), text::Bias::Left);
                    editor.change_selections(
                        SelectionEffects::scroll(Autoscroll::center()),
                        window,
                        cx,
                        |selections| selections.select_ranges([point..point]),
                    );
                }) {
                    log::debug!("Source editor closed: {error}");
                }
            }) {
                log::debug!("Source window closed: {error}");
            }
        });
    }
    #[cfg(feature = "automation")]
    pub fn gutter_markers(&self) -> &[ExternalDebugMarker] {
        &self.decorations.markers
    }
    #[cfg(feature = "automation")]
    pub fn value(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }
    #[cfg(feature = "automation")]
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.focus_handle(cx).focus(window, cx);
    }
    #[cfg(feature = "automation")]
    pub fn select_row(&self, row: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            let point = editor
                .buffer()
                .read(cx)
                .snapshot(cx)
                .clip_point(Point::new(row, 0), text::Bias::Left);
            editor.change_selections(
                SelectionEffects::scroll(Autoscroll::center()),
                window,
                cx,
                |selections| selections.select_ranges([point..point]),
            );
        });
    }
}
impl Render for SourceView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(self.editor.clone())
    }
}

/// Rows of a file as saved, which a build compiles and breakpoint lines name,
/// against the rows shown while edits are unsaved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineMap {
    /// Changed blocks in order: saved rows, shown rows. Rows between blocks
    /// shift by the blocks before them.
    changes: Vec<(Range<u32>, Range<u32>)>,
    /// Row counts of the saved and shown text; `None` maps rows unchanged.
    rows: Option<(u32, u32)>,
}

impl LineMap {
    pub fn between(saved: &str, shown: &str, budget: Duration) -> Self {
        // Lines without their terminators, as editor rows count them: a final
        // newline added or removed changes only the row after it.
        let saved: Vec<&str> = saved.split('\n').collect();
        let shown: Vec<&str> = shown.split('\n').collect();
        // A bound for pathological files: past it the rest counts as one
        // changed block, which still maps every row somewhere sensible.
        let deadline = Instant::now() + budget;
        let row = |index: usize| u32::try_from(index).unwrap_or(u32::MAX);
        let changes = similar::capture_diff_slices_deadline(similar::Algorithm::Myers, &saved, &shown, Some(deadline))
            .iter()
            .map(similar::DiffOp::as_tag_tuple)
            .filter(|(tag, ..)| *tag != similar::DiffTag::Equal)
            .map(|(_, saved, shown)| (row(saved.start)..row(saved.end), row(shown.start)..row(shown.end)))
            .collect();
        Self { changes, rows: Some((row(saved.len()), row(shown.len()))) }
    }

    pub fn is_identity(&self) -> bool {
        self.changes.is_empty()
    }

    /// The saved row for a shown row. A changed line keeps its place in its
    /// block; an added line takes the saved line after the block, as a debugger
    /// moves a breakpoint from a line without code to the next one.
    pub fn saved_row(&self, shown: u32) -> u32 {
        let row = map_row(self.changes.iter().map(|(saved, shown)| (shown, saved)), shown);
        self.rows.map_or(row, |(saved, _)| row.min(saved.saturating_sub(1)))
    }

    /// Where a saved row shows now; a removed line shows at the line that took
    /// its place.
    pub fn shown_row(&self, saved: u32) -> u32 {
        let row = map_row(self.changes.iter().map(|(saved, shown)| (saved, shown)), saved);
        self.rows.map_or(row, |(_, shown)| row.min(shown.saturating_sub(1)))
    }
}

fn map_row<'a>(changes: impl Iterator<Item = (&'a Range<u32>, &'a Range<u32>)>, row: u32) -> u32 {
    let mut shift = 0i64;
    for (from, to) in changes {
        if row < from.start {
            break;
        }
        if row < from.end {
            let offset = row - from.start;
            return if offset < to.end - to.start { to.start + offset } else { to.end };
        }
        shift = i64::from(to.end) - i64::from(from.end);
    }
    u32::try_from((i64::from(row) + shift).max(0)).unwrap_or(u32::MAX)
}

fn line_map(snapshot: &text::BufferSnapshot, saved: &clock::Global, budget: Duration) -> LineMap {
    LineMap::between(&snapshot.rope_for_version(saved).to_string(), &snapshot.as_rope().to_string(), budget)
}

/// The shown and saved buffer versions a line map describes.
type LinesKey = (clock::Global, clock::Global);

pub struct Document {
    primary: Entity<SourceView>,
    views: BTreeMap<String, Entity<SourceView>>,
    /// The latest line map and the versions it describes.
    lines: RefCell<(Option<LinesKey>, Rc<LineMap>)>,
    lines_task: Option<Task<()>>,
    hover: Option<SourceHover>,
    watched: BTreeSet<WatchedWord>,
    /// Where the text uses the watched words, as of the latest search.
    uses: Vec<(text::Anchor, String)>,
    uses_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}
pub enum DocumentEvent {
    Changed,
    Gutter {
        view: Entity<SourceView>,
        row: u32,
        revision: u64,
    },
    ContextAction {
        view: Entity<SourceView>,
        id: String,
        word: String,
        row: u32,
        revision: u64,
    },
    InlineWatch {
        view: Entity<SourceView>,
        word: String,
        position: Point,
        revision: u64,
    },
}
impl EventEmitter<DocumentEvent> for Document {}
impl Document {
    pub fn new(editor: Entity<Editor>, window: &Window, cx: &mut Context<Self>) -> Self {
        let buffer = editor.read(cx).buffer().read(cx).as_singleton();
        let primary = cx.new(|cx| SourceView::new(editor, window, cx));
        let mut result = Self {
            primary: primary.clone(),
            views: BTreeMap::new(),
            lines: RefCell::new((None, Rc::default())),
            lines_task: None,
            hover: None,
            watched: BTreeSet::new(),
            uses: vec![],
            uses_task: None,
            _subscriptions: vec![],
        };
        if let Some(buffer) = buffer {
            result.refresh_lines(&buffer, cx);
            result._subscriptions.push(cx.subscribe(&buffer, |this, buffer, event, cx| {
                if matches!(
                    event,
                    BufferEvent::Edited { .. } | BufferEvent::DirtyChanged | BufferEvent::Saved | BufferEvent::Reloaded
                ) {
                    this.refresh_lines(&buffer, cx);
                }
                if matches!(
                    event,
                    BufferEvent::Edited { .. } | BufferEvent::Reloaded | BufferEvent::Reparsed | BufferEvent::LanguageChanged(_)
                ) {
                    this.refresh_uses(cx);
                }
            }));
        }
        result.subscribe(&primary, cx);
        result
    }
    /// Map the shown rows to the saved ones off the UI thread; typing replaces
    /// the pending diff, and markers keep the previous map until it lands.
    fn refresh_lines(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let buffer = buffer.read(cx);
        // A save changes the saved version alone; either one changes the map.
        let key = (buffer.version(), buffer.saved_version().clone());
        if self.lines.borrow().0.as_ref() == Some(&key) {
            return;
        }
        if !buffer.is_dirty() {
            *self.lines.borrow_mut() = (Some(key), Rc::default());
            self.lines_task = None;
            cx.emit(DocumentEvent::Changed);
            return;
        }
        let snapshot = buffer.text_snapshot();
        self.lines_task = Some(cx.spawn(async move |this, cx| {
            let saved = key.1.clone();
            let lines = cx
                .background_spawn(async move { line_map(&snapshot, &saved, Duration::from_millis(200)) })
                .await;
            let applied = this.update(cx, |this, cx| {
                *this.lines.borrow_mut() = (Some(key), Rc::new(lines));
                this.lines_task = None;
                cx.emit(DocumentEvent::Changed);
                cx.notify();
            });
            if let Err(error) = applied {
                log::debug!("Source document closed before its line map: {error}");
            }
        }));
    }
    pub fn set_hover(&mut self, hover: SourceHover, cx: &mut Context<Self>) {
        for view in std::iter::once(&self.primary).chain(self.views.values()) {
            view.update(cx, |view, cx| view.set_hover(hover.clone(), cx));
        }
        self.hover = Some(hover);
    }
    pub(crate) fn watch_words(&mut self, words: BTreeSet<WatchedWord>, cx: &mut Context<Self>) {
        if self.watched != words {
            self.watched = words;
            self.refresh_uses(cx);
        }
    }
    /// Search the text off the UI thread; until it is done the previous places follow the edits.
    fn refresh_uses(&mut self, cx: &mut Context<Self>) {
        if self.watched.is_empty() {
            self.uses.clear();
            self.uses_task = None;
            return;
        }
        let Some(snapshot) = self.buffer(cx).map(Buffer::snapshot) else { return };
        let words = self.watched.clone();
        self.uses_task = Some(cx.spawn(async move |this, cx| {
            let uses = cx.background_spawn(async move { source_syntax::uses(&snapshot, &words) }).await;
            let applied = this.update(cx, |this, cx| {
                this.uses = uses;
                this.uses_task = None;
                cx.emit(DocumentEvent::Changed);
                cx.notify();
            });
            if let Err(error) = applied {
                log::debug!("Source document closed before its variables were found: {error}");
            }
        }));
    }
    /// The rows that use the watched words, from left to right.
    pub(crate) fn uses(&self, cx: &App) -> Vec<(u32, &str)> {
        let Some(buffer) = self.buffer(cx).filter(|_| !self.uses.is_empty()) else { return vec![] };
        let snapshot = buffer.text_snapshot();
        self.uses.iter().map(|(place, word)| (place.to_point(&snapshot).row, word.as_str())).collect()
    }
    fn subscribe(&mut self, view: &Entity<SourceView>, cx: &mut Context<Self>) {
        self._subscriptions
            .push(cx.subscribe(view, |_, view, event, cx| {
                cx.emit(match event {
                    SourceEvent::Gutter { row, revision } => DocumentEvent::Gutter {
                        view,
                        row: *row,
                        revision: *revision,
                    },
                    SourceEvent::ContextAction {
                        id,
                        word,
                        row,
                        revision,
                    } => DocumentEvent::ContextAction {
                        view,
                        id: id.clone(),
                        word: word.clone(),
                        row: *row,
                        revision: *revision,
                    },
                    SourceEvent::InlineWatch { word, position, revision } => DocumentEvent::InlineWatch {
                        view,
                        word: word.clone(),
                        position: *position,
                        revision: *revision,
                    },
                });
            }));
        self._subscriptions.push(cx.observe(view, |_, _, cx| {
            cx.emit(DocumentEvent::Changed);
            cx.notify();
        }));
    }
    pub fn primary(&self) -> Entity<SourceView> {
        self.primary.clone()
    }
    #[cfg(feature = "automation")]
    pub fn source_views(&self) -> impl Iterator<Item = (Option<&str>, &Entity<SourceView>)> {
        std::iter::once((None, &self.primary)).chain(
            self.views.iter().map(|(role, view)| (Some(role.as_str()), view)),
        )
    }
    fn buffer<'a>(&self, cx: &'a App) -> Option<&'a Buffer> {
        let buffer = self.primary.read(cx).editor.read(cx).buffer().read(cx).as_singleton()?;
        Some(buffer.read(cx))
    }
    /// The shown text has edits that are not saved, so no build has them.
    pub fn unsaved(&self, cx: &App) -> bool {
        self.buffer(cx).is_some_and(Buffer::is_dirty)
    }
    /// When the file was last written, as the editor last saw it on disk.
    pub fn saved_at(&self, cx: &App) -> Option<SystemTime> {
        match self.buffer(cx)?.file()?.disk_state() {
            DiskState::Present { mtime, .. } => Some(mtime.timestamp_for_user()),
            _ => None,
        }
    }
    /// Shown rows against the saved file's rows, for markers: the latest map,
    /// which may trail the newest keystroke until its diff lands. Compares
    /// text, not edit history, so an edit typed and removed again maps nothing.
    pub fn lines(&self, cx: &App) -> Rc<LineMap> {
        if !self.unsaved(cx) {
            return Rc::default();
        }
        self.lines.borrow().1.clone()
    }
    /// The map for the text shown right now, for a click or a navigation.
    /// The background diff usually has it already; one that has not landed
    /// yet is computed here, within a short budget.
    pub fn current_lines(&self, cx: &App) -> Rc<LineMap> {
        let Some(buffer) = self.buffer(cx).filter(|buffer| buffer.is_dirty()) else {
            return Rc::default();
        };
        let key = (buffer.version(), buffer.saved_version().clone());
        if self.lines.borrow().0.as_ref() == Some(&key) {
            return self.lines.borrow().1.clone();
        }
        let lines = Rc::new(line_map(&buffer.text_snapshot(), &key.1, Duration::from_millis(50)));
        *self.lines.borrow_mut() = (Some(key), lines.clone());
        lines
    }
    pub fn view(
        &mut self,
        core: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SourceView> {
        if let Some(view) = self.views.get(core) {
            return view.clone();
        }
        let editor = self.primary.read(cx).editor.clone();
        let cloned = editor.update(cx, |editor, cx| cx.new(|cx| editor.clone(window, cx)));
        let view = cx.new(|cx| SourceView::new(cloned, window, cx));
        self.subscribe(&view, cx);
        if let Some(hover) = self.hover.clone() {
            view.update(cx, |view, cx| view.set_hover(hover, cx));
        }
        self.views.insert(core.to_owned(), view.clone());
        view
    }
}

pub fn preview(
    text: String,
    _path: &Path,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SourceView> {
    let buffer = cx.new(|cx| language::Buffer::local(text, cx));
    let editor = cx.new(|cx| {
        let mut editor = Editor::for_buffer(buffer, None, window, cx);
        editor.set_read_only(true);
        editor
    });
    cx.new(|cx| SourceView::new(editor, window, cx))
}
pub fn editor(input: &Entity<SourceView>) -> Entity<SourceView> {
    input.clone()
}

#[cfg(test)]
mod tests {
    use super::LineMap;
    const BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

    #[test]
    fn rows_follow_unsaved_edits_to_the_saved_lines() {
        let saved = "a\nb\nc\nd\ne\n";
        assert!(LineMap::between(saved, saved, BUDGET).is_identity());

        // Two lines added after b: c, d, e move down by two.
        let added = LineMap::between(saved, "a\nb\nnew1\nnew2\nc\nd\ne\n", BUDGET);
        assert_eq!((0..7).map(|row| added.saved_row(row)).collect::<Vec<_>>(), [0, 1, 2, 2, 2, 3, 4]);
        assert_eq!((0..5).map(|row| added.shown_row(row)).collect::<Vec<_>>(), [0, 1, 4, 5, 6]);

        // b removed: c..e move up; b shows where c now is.
        let removed = LineMap::between(saved, "a\nc\nd\ne\n", BUDGET);
        assert_eq!((0..5).map(|row| removed.shown_row(row)).collect::<Vec<_>>(), [0, 1, 1, 2, 3]);
        assert_eq!((0..4).map(|row| removed.saved_row(row)).collect::<Vec<_>>(), [0, 2, 3, 4]);

        // c changed in place: rows keep their numbers in both directions.
        let changed = LineMap::between(saved, "a\nb\nC\nd\ne\n", BUDGET);
        assert!(!changed.is_identity());
        assert!((0..5).all(|row| changed.saved_row(row) == row && changed.shown_row(row) == row));

        // Rows past the end stay on the last row.
        assert_eq!(added.shown_row(9), 7);
        assert_eq!(removed.saved_row(9), 5);
    }

    #[test]
    fn edits_at_the_end_of_the_file_map_to_rows_that_exist() {
        // The last line removed: its marker shows on the row before.
        let removed = LineMap::between("a\nb", "a", BUDGET);
        assert_eq!((removed.shown_row(0), removed.shown_row(1)), (0, 0));
        // A line appended: it maps to the last saved line.
        let appended = LineMap::between("a", "a\nb", BUDGET);
        assert_eq!((appended.saved_row(0), appended.saved_row(1)), (0, 0));
        // Only the final newline differs: every real line keeps its row.
        let newline = LineMap::between("a\nb\n", "a\nb", BUDGET);
        assert!((0..2).all(|row| newline.saved_row(row) == row && newline.shown_row(row) == row));
        let empty = LineMap::between("", "x\ny", BUDGET);
        assert_eq!((empty.saved_row(1), empty.shown_row(0)), (0, 0));
    }
}
