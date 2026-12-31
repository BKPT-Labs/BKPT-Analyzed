// SPDX-License-Identifier: GPL-3.0-or-later
//! Rows of Watch that the editor also shows, behind the lines that use the variable.
use crate::{
    native_source::SourceView,
    source_syntax::{Declared, WatchedWord, declared_in, function_at, source_name},
    DebugWorkspace, PanelKind,
};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::{Command, Snapshot, Snapshots, Symbol, SymbolCatalog, SymbolWatch};
use editor::ExternalValues;
use gpui::{AsyncApp, Context, Entity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use text::ToOffset as _;

/// The most bytes that Toolkit samples for one watch.
const LARGEST_WATCH: u64 = 64;
/// The longest value behind a line; Watch shows all of it.
const LONGEST_VALUE: usize = 48;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct InlineWatch {
    pub image: String,
    pub symbol: String,
    pub file: PathBuf,
}

/// By project and core, like the watches that they show.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct InlineWatches(pub BTreeMap<String, BTreeMap<CoreRole, BTreeSet<InlineWatch>>>);

impl InlineWatches {
    pub fn validate(&self) -> Result<(), String> {
        let cores = || self.0.values().flat_map(BTreeMap::values);
        if self.0.len() > 128 || self.0.values().any(|cores| cores.len() > 256) || cores().any(|shown| shown.len() > 256) {
            return Err("Too many saved inline watches".into());
        }
        if cores().flatten().any(|shown| shown.symbol.is_empty() || shown.symbol.len() > 4096 || shown.image.len() > 256) {
            return Err("Invalid saved inline watch".into());
        }
        Ok(())
    }
}

/// The first answer that `find` accepts, or None once `limit` has passed.
pub(crate) async fn wait_for<T>(
    snapshots: &mut Snapshots,
    limit: Duration,
    cx: &AsyncApp,
    find: impl Fn(&Snapshot) -> Option<T>,
) -> Option<T> {
    let mut expired = std::pin::pin!(cx.background_executor().timer(limit));
    loop {
        let found = find(&snapshots.borrow_and_update());
        if found.is_some() {
            return found;
        }
        match futures::future::select(Box::pin(snapshots.changed()), expired.as_mut()).await {
            futures::future::Either::Left((Ok(()), _)) => {}
            _ => return None,
        }
    }
}

impl DebugWorkspace {
    pub(crate) fn inline_watches(&self, role: &CoreRole) -> impl Iterator<Item = &InlineWatch> {
        self.inline_watches.0.get(&self.watch_workspace()).and_then(|cores| cores.get(role)).into_iter().flatten()
    }

    pub(crate) fn has_inline_watches(&self) -> bool {
        self.inline_watches.0.get(&self.watch_workspace()).is_some_and(|cores| cores.values().any(|shown| !shown.is_empty()))
    }

    /// A row that left Watch has no value to show in the code.
    pub(crate) fn keep_inline_watches_of(&mut self, role: &CoreRole, watches: &[SymbolWatch]) {
        let project = self.watch_workspace();
        if let Some(shown) = self.inline_watches.0.get_mut(&project).and_then(|cores| cores.get_mut(role)) {
            shown.retain(|shown| watches.iter().any(|watch| {
                watch.peripheral.is_none() && watch.name == shown.symbol && watch.image == shown.image
            }));
        }
    }

    pub(crate) fn toggle_inline_watch(
        &mut self,
        path: &Path,
        view: &Entity<SourceView>,
        word: &str,
        position: text::Point,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(role) = self.source_role(view) else { return };
        let role = self.file_role(&role, path).clone();
        if let Err(reason) = self.change_inline_watch(&role, path, view, word, position, revision, cx) {
            self.code_sources.marker_messages.insert(role, reason);
        }
        cx.notify();
    }

    fn change_inline_watch(
        &mut self,
        role: &CoreRole,
        path: &Path,
        view: &Entity<SourceView>,
        word: &str,
        position: text::Point,
        revision: u64,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.recordings.active() {
            return Err("Close the recording before you change what is watched".into());
        }
        let project = self.watch_workspace();
        if let Some(shown) = self.inline_watches.0.get_mut(&project).and_then(|cores| cores.get_mut(role)) {
            let before = shown.len();
            shown.retain(|shown| shown.file != path || source_name(&shown.symbol).0 != word);
            if shown.len() != before {
                self.code_sources.marker_messages.remove(role);
                self.save_layout();
                return Ok(());
            }
        }
        if view.read(cx).buffer_revision(cx) != revision {
            return Err("The file changed while the click was handled; try Watch Inline again".into());
        }
        let buffer = view.read(cx).editor.read(cx).buffer().read(cx).as_singleton().ok_or("Open one source file to watch inline")?;
        let snapshot = buffer.read(cx).snapshot();
        let declared = function_at(&snapshot, position.to_offset(&snapshot))
            .and_then(|function| declared_in(&snapshot, &function, word));
        if declared == Some(Declared::Local) {
            return Err(format!(
                "‘{word}’ is a local variable, and watching one inline is not implemented yet. Halt the core and point at it to see or change its value"
            ));
        }
        let image = self.source_image_at(role, path).ok_or_else(|| {
            format!("Studio does not know which image of {} this file belongs to. Build the project, or choose the image in Debug Source", self.core_label(role))
        })?;
        let mut snapshots = self.live.runtime.as_ref().ok_or("Open a project first")?.snapshots();
        let panel = match self.live.inline_symbols {
            Some(panel) => panel,
            None => *self.live.inline_symbols.insert(self.presentations.inspector_id()),
        };
        let previous = snapshots.borrow().symbols.get(&panel).map_or(0, |catalog| catalog.generation);
        self.command(
            Command::Symbols { panel, role: role.clone(), filter: word.into(), image: Some(image) },
            cx,
        );
        let watched = WatchedWord { word: word.into(), function_static: declared == Some(Declared::Static) };
        let (role, path) = (role.clone(), path.to_path_buf());
        self.live.inline_lookup = Some(cx.spawn(async move |this, cx| {
            // Reading the symbols of a large image for the first time takes seconds.
            let catalog = wait_for(&mut snapshots, Duration::from_secs(30), cx, |snapshot| {
                snapshot.symbols.get(&panel).filter(|catalog| !catalog.loading && catalog.generation > previous).cloned()
            }).await;
            let finished = this.update(cx, |this, cx| {
                if let Err(reason) = this.add_inline_watch(&role, path, &watched, catalog, cx) {
                    this.code_sources.marker_messages.insert(role, reason);
                }
                cx.notify();
            });
            if let Err(error) = finished {
                log::debug!("Debug workspace closed before its inline watch: {error}");
            }
        }));
        Ok(())
    }

    pub(crate) fn add_inline_watch(
        &mut self,
        role: &CoreRole,
        file: PathBuf,
        watched: &WatchedWord,
        catalog: Option<SymbolCatalog>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let catalog = catalog.ok_or("The symbols of this image did not arrive in time; try Watch Inline again")?;
        if let Some(error) = catalog.error {
            return Err(error);
        }
        let watches = self.symbol_watch_intents(role);
        let symbol = watched_symbol(&catalog.symbols, watched, &watches, catalog.truncated)?.clone();
        self.add_symbol_watch(role.clone(), &symbol, cx);
        if !self.symbol_watch_intents(role).iter().any(|watch| watch.name == symbol.name && watch.image == symbol.image_id) {
            // Watch has already said why it did not take the variable.
            return Ok(());
        }
        self.inline_watches.0.entry(self.watch_workspace()).or_default().entry(role.clone()).or_default()
            .insert(InlineWatch { image: symbol.image_id, symbol: symbol.name, file });
        self.code_sources.marker_messages.remove(role);
        self.save_layout();
        Ok(())
    }

    /// Put the values of the inline watches behind the lines that use them. Every view shows
    /// those of its own core.
    pub(crate) fn sync_inline_values(&self, cx: &mut Context<Self>) {
        let selected = self.presentations.views.get(&PanelKind::Source).and_then(|view| view.selected.as_ref());
        let mut watches = BTreeMap::new();
        for (path, document) in &self.code_sources.documents {
            let mut views = vec![(selected, document.read(cx).primary())];
            for (role, input) in &self.code_sources.inputs {
                if self.code_sources.state.cores.get(role).and_then(|core| core.cursor.as_ref())
                    .is_some_and(|cursor| self.source_matches(&cursor.source.path, path)) {
                    views.push((Some(role), input.clone()));
                }
            }
            let mut words = BTreeSet::new();
            let mut shown = Vec::new();
            for (role, view) in views {
                let mut values = BTreeMap::new();
                if let Some(role) = role.map(|role| self.file_role(role, path)) {
                    for inline in self.inline_watches(role).filter(|inline| &inline.file == path) {
                        let watches = watches.entry(role).or_insert_with(|| self.symbol_watch_intents(role));
                        let Some(watch) = watches.iter().find(|watch| watch.name == inline.symbol && watch.image == inline.image) else { continue };
                        let (word, function_static) = source_name(&inline.symbol);
                        values.insert(word.clone(), self.inline_value(role, watch, &word));
                        words.insert(WatchedWord { word, function_static });
                    }
                }
                shown.push((view, values));
            }
            document.update(cx, |document, cx| document.watch_words(words, cx));
            for (view, values) in shown {
                let values = (!values.is_empty()).then(|| {
                    let mut rows: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
                    for (row, word) in document.read(cx).uses(cx) {
                        let row = rows.entry(row).or_default();
                        if let Some(value) = values.get(word).filter(|value| !row.contains(&value.as_str())) {
                            row.push(value);
                        }
                    }
                    Arc::new(ExternalValues {
                        rows: rows.into_iter().filter(|(_, row)| !row.is_empty()).map(|(row, values)| (row, values.join(", ").into())).collect(),
                        names: values.keys().cloned().collect(),
                    })
                });
                view.update(cx, |view, cx| view.set_values(values, cx));
            }
        }
    }

    fn inline_value(&self, role: &CoreRole, watch: &SymbolWatch, word: &str) -> String {
        let (value, observed) = self.watch_value(role, watch);
        let mut text = format!("{word}{}{value}", if observed { " = " } else { ": " });
        if let Some((end, _)) = text.char_indices().nth(word.chars().count() + LONGEST_VALUE) {
            text.truncate(end);
            text.push('…');
        }
        text
    }
}

fn watched_symbol<'a>(
    symbols: &'a [Symbol],
    watched: &WatchedWord,
    watches: &[SymbolWatch],
    truncated: bool,
) -> Result<&'a Symbol, String> {
    let word = &watched.word;
    let found: Vec<_> = symbols.iter()
        .filter(|symbol| !symbol.function && symbol.size > 0)
        .filter(|symbol| source_name(&symbol.name) == (word.clone(), watched.function_static))
        .collect();
    let symbol = match found[..] {
        [symbol] => symbol,
        [] if truncated => return Err(format!("Too many symbols contain ‘{word}’ to find this one. Add it in Symbols, then choose Watch Inline again")),
        [] => return Err(format!("The firmware has no variable ‘{word}’ in memory. It can be a constant, a macro, or optimized out")),
        [..] => {
            let mut watched = found.iter().filter(|symbol| watches.iter().any(|watch| watch.name == symbol.name && watch.image == symbol.image_id));
            match (watched.next(), watched.next()) {
                (Some(symbol), None) => symbol,
                _ => return Err(format!(
                    "The firmware has {} variables named ‘{word}’, and telling them apart by file is not implemented yet. Add the right one in Symbols, then choose Watch Inline again", found.len()
                )),
            }
        }
    };
    if symbol.size > LARGEST_WATCH {
        return Err(format!(
            "‘{word}’ has {} bytes, and a watch reads up to {LARGEST_WATCH}. Halt the core and point at one of its members or elements to see it", symbol.size
        ));
    }
    Ok(symbol)
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::{
        native_source::{Document, SourceView},
        source_syntax::{WatchedWord, tests::{CODE, c_buffer}},
        DebugWorkspace, PanelKind,
    };
    use bkpt_debug_model::{config::CoreRole, CoreState, DebugSession, RunState, SourceLocation};
    use bkpt_debug_runtime::{
        config::Setup, source_index::{ImageSources, SourceIndex, source_path}, LiveValue, LiveWatches, Symbol, SymbolCatalog, WatchRow,
    };
    use editor::{Editor, EditorEvent};
    use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
    use std::path::PathBuf;

    pub(crate) struct Session {
        pub workspace: Entity<DebugWorkspace>,
        pub document: Entity<Document>,
        pub path: PathBuf,
        pub left: Entity<SourceView>,
        pub right: Entity<SourceView>,
    }

    /// Two cores of the same kind that run the same file: `left` is halted in `work`, `right` in
    /// `other`. `left` is the selected one, and `right` has a view of its own.
    pub(crate) fn two_halted_cores(cx: &mut TestAppContext) -> (Session, VisualTestContext) {
        cx.update(|cx| {
            settings::init(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            gpui_component::init(cx);
            editor::init(cx);
        });
        let buffer = c_buffer(CODE, cx);
        let mut shown = None;
        let window = cx.add_window(|window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, None, window, cx));
            shown = Some(editor.clone());
            gpui_component::Root::new(editor, window, cx)
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let document = visual.update(|window, cx| cx.new(|cx| Document::new(shown.unwrap(), window, cx)));
        let right = visual.update(|window, cx| document.update(cx, |document, cx| document.view("right", window, cx)));
        let left = document.read_with(&visual, |document, _| document.primary());

        let mut setup = Setup::draft(std::env::temp_dir());
        let path = setup.root.join("firmware").join("main.c");
        let mut core = setup.session.cores.remove(0);
        for role in ["right", "left"] {
            core.role = role.into();
            setup.session.cores.push(core.clone());
        }
        let mut model = DebugSession::new(setup.session.clone()).unwrap();
        let halted = |role: &str, endpoint: &str| CoreState {
            role: role.into(), endpoint: endpoint.into(), state: RunState::Halted,
            state_revision: 1, stop_id: 1, source_revision: 1,
            artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
        };
        model.connect("session".into(), 0, vec![halted("right", "ap1"), halted("left", "ap0")]).unwrap();
        let stop = |line| SourceLocation { path: path.to_string_lossy().into_owned(), line };
        let workspace = visual.new(|_| DebugWorkspace::new());
        workspace.update(&mut visual, |workspace, cx| {
            workspace.live.snapshot.connection = model.connection().cloned();
            workspace.code_sources.state.observe(model.connection(), &[("left".into(), stop(6)), ("right".into(), stop(14))].into());
            workspace.code_sources.index = Some(SourceIndex { images: ["left", "right"].map(|role| ((role.into(), "app".into()), Ok(ImageSources {
                identity: "build".into(), files: [source_path(&path.to_string_lossy())].into(), functions: Default::default(), built: None,
            }))).into() });
            workspace.live.setup = Some(setup);
            workspace.presentations.ensure(PanelKind::Source, &["right".into(), "left".into()]);
            workspace.presentations.views.get_mut(&PanelKind::Source).unwrap().selected = Some("left".into());
            workspace.code_sources.inputs.insert("right".into(), right.clone());
            workspace.register_document(path.clone(), document.clone(), cx);
        });
        visual.run_until_parked();
        (Session { workspace, document, path, left, right }, visual)
    }

    fn symbol(name: &str, size: u64) -> Symbol {
        serde_json::from_value(serde_json::json!({
            "name": name, "address": 0x2000_0000, "size": size, "type": "OBJECT", "image_id": "app", "elf": "app.elf", "function": false, "section": "bss",
        })).unwrap()
    }

    impl Session {
        fn watch(&self, core: &str, word: &str, symbols: Vec<Symbol>, cx: &mut VisualTestContext) -> Result<(), String> {
            let role = CoreRole::from(core);
            let watched = WatchedWord { word: word.into(), function_static: false };
            let result = self.workspace.update(cx, |workspace, cx| {
                let catalog = SymbolCatalog {
                    context: workspace.catalog_context(&role), filter: word.into(), image: Some("app".into()), generation: 1,
                    loading: false, symbols: symbols.into(), truncated: false, error: None,
                };
                workspace.add_inline_watch(&role, self.path.clone(), &watched, Some(catalog), cx)
            });
            self.sync(cx);
            result
        }

        fn sample(&self, core: &str, value: f64, cx: &mut VisualTestContext) {
            let role = CoreRole::from(core);
            self.workspace.update(cx, |workspace, _| {
                let intent = workspace.symbol_watch_intents(&role).remove(0);
                let value = LiveValue {
                    sample: serde_json::from_value(serde_json::json!({
                        "sequence": 1, "session_id": "session", "core_id": "ap1", "state_revision": 1, "source_revision": 1, "elf": null,
                        "core_state": "halted", "provenance": "probe", "image_set": null, "image_identities": null, "clock": "host",
                        "host_begin_us": 1, "host_end_us": 2, "atomic": false, "values": [], "profile": null, "itm": null, "hardware": null,
                    })).unwrap(),
                    value: serde_json::from_value(serde_json::json!({
                        "entry_index": 0, "interval_ms": 10, "host_begin_us": 1, "host_end_us": 2, "address": "0x20000000", "length": 4,
                        "contents": "00", "symbol": null, "peripheral": null, "scalar": { "value": value, "type": "i32" }, "read_effects": "unknown",
                    })).unwrap(),
                };
                let context = Some(workspace.catalog_context(&role));
                workspace.live.snapshot.live_watches.insert(role, LiveWatches {
                    context, rows: vec![WatchRow { intent, value: Some(value), hardware_value: None, series: Default::default() }], ..Default::default()
                });
            });
            self.sync(cx);
        }

        fn sync(&self, cx: &mut VisualTestContext) {
            self.workspace.update(cx, |workspace, cx| workspace.sync_inline_values(cx));
            cx.run_until_parked();
            self.workspace.update(cx, |workspace, cx| workspace.sync_inline_values(cx));
        }

        fn ask_inline(&self, view: &Entity<SourceView>, place: &str, word: &str, cx: &mut VisualTestContext) {
            let before = &CODE[..CODE.find(place).unwrap() + place.find(word).unwrap()];
            let row = before.matches('\n').count() as u32;
            let column = (before.len() - before.rfind('\n').map_or(0, |at| at + 1)) as u32;
            let editor = view.read_with(cx, |view, _| view.editor.clone());
            editor.update(cx, |_, cx| cx.emit(EditorEvent::ExternalInlineWatchRequested {
                word: word.into(), position: text::Point::new(row, column),
            }));
            cx.run_until_parked();
        }

        fn message(&self, core: &str, cx: &mut VisualTestContext) -> Option<String> {
            self.workspace.read_with(cx, |workspace, _| workspace.code_sources.marker_messages.get(&CoreRole::from(core)).cloned())
        }
    }

    fn rows(view: &Entity<SourceView>, cx: &mut VisualTestContext) -> Vec<(u32, String)> {
        view.read_with(cx, |view, _| {
            view.values().into_iter().flat_map(|values| &values.rows).map(|(row, text)| (*row, text.to_string())).collect()
        })
    }

    #[gpui::test]
    fn an_inline_watch_is_a_watch_that_the_code_of_its_core_also_shows(cx: &mut TestAppContext) {
        let (session, mut cx) = two_halted_cores(cx);
        let cx = &mut cx;
        session.watch("right", "counter", vec![symbol("counter", 4), symbol("counter_limit", 4)], cx).unwrap();
        session.workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.symbol_watch_intents(&"right".into())[0].name, "counter", "Watch has the variable too");
            assert!(workspace.symbol_watch_intents(&"left".into()).is_empty(), "the other core did not ask for it");
        });

        for (value, text) in [(4., "counter = 4"), (6., "counter = 6")] {
            session.sample("right", value, cx);
            assert_eq!(rows(&session.right, cx), [1, 5, 9, 13].map(|row| (row, text.to_owned())), "every use shows the value of now");
            assert!(rows(&session.left, cx).is_empty());
        }

        // Text that is added above moves the values along with the lines.
        let buffer = session.left.read_with(cx, |view, cx| view.editor.read(cx).buffer().read(cx).as_singleton().unwrap());
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "\n\n")], None, cx));
        session.sync(cx);
        assert_eq!(rows(&session.right, cx).into_iter().map(|(row, _)| row).collect::<Vec<_>>(), [3, 7, 11, 15]);
        buffer.update(cx, |buffer, cx| buffer.edit([(0..2, "")], None, cx));
        session.sync(cx);

        let saved = session.workspace.read_with(cx, |workspace, _| serde_json::to_value(workspace.saved_layout()).unwrap());
        let mut reopened = DebugWorkspace::new();
        reopened.restore_layout(serde_json::from_value(saved).unwrap()).unwrap();
        reopened.live.setup = session.workspace.read_with(cx, |workspace, _| workspace.live.setup.clone());
        assert_eq!(reopened.inline_watches(&"right".into()).count(), 1, "the choice is saved with the project");

        session.ask_inline(&session.right, "= counter,", "counter", cx);
        session.sync(cx);
        assert!(rows(&session.right, cx).is_empty(), "the same entry of the menu stops it");
        session.workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.symbol_watch_intents(&"right".into()).len(), 1, "Watch keeps the variable");
        });
    }

    #[gpui::test]
    fn removing_the_row_in_watch_removes_the_value_in_the_code(cx: &mut TestAppContext) {
        let (session, mut cx) = two_halted_cores(cx);
        let cx = &mut cx;
        session.watch("left", "counter", vec![symbol("counter", 4)], cx).unwrap();
        session.sample("left", 4., cx);
        assert_eq!(rows(&session.left, cx).len(), 4);
        session.workspace.update(cx, |workspace, cx| workspace.set_symbol_watches("left".into(), vec![], cx));
        session.sync(cx);
        assert!(rows(&session.left, cx).is_empty());
        session.workspace.read_with(cx, |workspace, _| assert!(!workspace.has_inline_watches()));
    }

    #[gpui::test]
    fn what_cannot_be_watched_inline_says_why(cx: &mut TestAppContext) {
        let (session, mut cx) = two_halted_cores(cx);
        let cx = &mut cx;
        session.ask_inline(&session.right, "return shared + box", "shared", cx);
        let message = session.message("right", cx).unwrap();
        assert!(message.contains("local variable") && message.contains("not implemented yet"), "{message}");
        assert_eq!(session.message("left", cx), None);

        let refused = |symbols, cx: &mut VisualTestContext| session.watch("left", "counter", symbols, cx).unwrap_err();
        assert!(refused(vec![symbol("counter_limit", 4)], cx).contains("optimized out"));
        assert!(refused(vec![symbol("counter", 65)], cx).contains("65 bytes"));
        assert!(refused(vec![symbol("counter", 4), symbol("_ZL7counter", 4)], cx).contains("2 variables"));
        session.workspace.read_with(cx, |workspace, _| assert!(!workspace.has_inline_watches()));
    }
}
