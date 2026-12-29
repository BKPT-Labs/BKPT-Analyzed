// SPDX-License-Identifier: GPL-3.0-or-later

use crate::bench_runtime::{
    BenchRuntime, BenchSnapshot, ChannelSnapshot, InstrumentSnapshot, InstrumentState,
    QuantitySnapshot, Requester,
};
use crate::bench_runtime::CHOSEN_LIMIT;
use crate::bench_schedule::{DEFAULT_WATCH_INTERVAL, WATCH_INTERVALS, seconds_label};
use crate::system_graph::{
    SystemGraphView,
    test_points::TestPointRow,
    view_file::{RememberedInstrument, TestPointOp},
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Icon, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use util::ResultExt as _;
use va_gpui_kit::{
    layout::{Layout, LayoutNode, NodePath, SplitAxis},
    saved_layout::SavedLayout,
    state_file::{self, StateFile},
    theme::{MONO_FONT, Palette, R_SM, alpha, current_palette, sp},
    tiling::{self, ChromeNames, DragSource, TileChrome},
};

/// A watch is said to fall behind when it reaches a period this much
/// longer than the interval asked for.
const BEHIND: f64 = 1.25;
/// The share of the panel body the test point list takes, at least and at most.
const LIST_RATIO_MIN: f32 = 0.1;
const LIST_RATIO_MAX: f32 = 0.7;
const DEFAULT_LIST_RATIO: f32 = 0.3;
const STATUS_HEIGHT: f32 = 22.;
const LINE_HEIGHT: f32 = 24.;

const TILE_CHROME: ChromeNames = ChromeNames {
    header: "instruments-tile-header",
    tabs: "instruments-tile-tabs",
    frame: "instruments-tile",
    body: "instruments-tile-content",
};

/// "Every 0.1 s" for an interval in milliseconds.
fn interval_label(milliseconds: u64) -> String {
    format!(
        "Every {} s",
        seconds_label(Duration::from_millis(milliseconds))
    )
}

/// The kind in an instrument id `kind/manufacturer/model/serial`.
fn glyph(id: &str) -> &'static str {
    let kind = id.split('/').next().unwrap_or_default().to_ascii_lowercase();
    if kind.contains("scope") {
        "∿"
    } else if kind.contains("meter") || kind == "dmm" {
        "Ω"
    } else if kind.contains("supply") || kind.contains("power") || kind == "psu" {
        "⎓"
    } else {
        "▣"
    }
}

/// A part of an automation selector that names a thing by its id, so a
/// rediscovery or a removal never moves a selector onto another one.
fn selector_token(id: &str) -> String {
    let mut token = String::with_capacity(id.len());
    for character in id.chars() {
        if character.is_ascii_alphanumeric() {
            token.push(character.to_ascii_lowercase());
        } else if !token.ends_with('-') {
            token.push('-');
        }
    }
    token.trim_matches('-').to_owned()
}

/// How a test point is named in a menu: its label, with where it is when
/// another point has the same label.
fn point_name(point: &TestPointRow, points: &[TestPointRow]) -> String {
    let shared = points
        .iter()
        .filter(|other| other.label == point.label)
        .nth(1)
        .is_some();
    if shared {
        format!("{} ({})", point.label, point.location)
    } else {
        point.label.clone()
    }
}

/// What a test point is: on a pin of the graph, on a net of the graph, or
/// a label the engineer typed for a point the graph does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointKind {
    Pin,
    Net,
    Label,
}

impl PointKind {
    fn of(point: &TestPointRow) -> Self {
        match (&point.place, point.physical) {
            (None, _) => Self::Label,
            (Some(_), true) => Self::Pin,
            (Some(_), false) => Self::Net,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Pin => "Pin",
            Self::Net => "Net",
            Self::Label => "Label",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Pin => "icons/crosshair.svg",
            Self::Net => "icons/link.svg",
            Self::Label => "icons/pencil.svg",
        }
    }
}

/// The model an instrument id names, for an instrument the bench has not
/// described: `kind/manufacturer/model/serial`, decoded.
fn model_of(id: &str) -> String {
    crate::bench_runtime::model_from_id(id).unwrap_or_else(|| id.to_owned())
}

/// The end of a serial number, enough to tell two of a model apart.
fn short_serial(serial: &str) -> String {
    let count = serial.chars().count();
    serial.chars().skip(count.saturating_sub(6)).collect()
}

fn state_text(instrument: &InstrumentSnapshot) -> String {
    match &instrument.state {
        InstrumentState::NotDiscovered => "Not found yet".to_owned(),
        InstrumentState::Identified => "Ready".to_owned(),
        InstrumentState::Measuring if instrument.watching > 0 => {
            format!("{} watching", instrument.watching)
        }
        InstrumentState::Measuring => "Measuring".to_owned(),
        InstrumentState::Failing(_) => "Failing".to_owned(),
    }
}

/// Only an instrument the bench found holds a resource to let go.
fn releasable(instrument: Option<&InstrumentSnapshot>) -> bool {
    instrument.is_some_and(|instrument| instrument.state != InstrumentState::NotDiscovered && !instrument.resource.is_empty())
}

fn close_tip(on_tab: bool, model: &str) -> String {
    if on_tab {
        format!("Close {model}; its watches keep running")
    } else {
        "Close this tile; its watches keep running".to_owned()
    }
}

fn model_name(instrument: &InstrumentSnapshot) -> String {
    if instrument.model.is_empty() {
        instrument.label.clone()
    } else {
        instrument.model.clone()
    }
}

/// The colours of an instrument box. Every state draws the same border
/// width, bottom edge and dot slot, so a state change never resizes the box.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BoxLook {
    background: Rgba,
    border: Rgba,
    edge: Rgba,
    dot: Option<Rgba>,
    state: Rgba,
}

fn box_look(open: bool, measuring: bool, failing: bool, p: &Palette) -> BoxLook {
    BoxLook {
        background: if open { p.accent_soft } else { p.surface_2 },
        border: if failing {
            p.err
        } else if open {
            p.accent_line
        } else {
            p.border
        },
        edge: if open { p.accent } else { p.border },
        dot: if failing {
            Some(p.err)
        } else if measuring {
            Some(p.ok)
        } else {
            None
        },
        state: if failing {
            p.err
        } else if measuring {
            p.ok
        } else {
            p.text_dim
        },
    }
}

/// A one-line text slot that is always laid out, truncates, and carries
/// its whole text as a tooltip, so text appearing in it moves nothing.
fn text_slot(selector: String, text: Option<String>, color: Rgba) -> Stateful<Div> {
    let id = SharedString::from(selector.clone());
    div()
        .id(id)
        .debug_selector(move || selector)
        .h(sp(18.))
        .min_w_0()
        .truncate()
        .text_color(color)
        .when_some(text, |slot, text| {
            slot.tooltip(ui::Tooltip::text(text.clone())).child(text)
        })
}

/// An interned instrument id: the item the tile layout arranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InstrumentTile(u64);

fn intern(ids: &mut Vec<String>, id: &str) -> InstrumentTile {
    let index = match ids.iter().position(|known| known == id) {
        Some(index) => index,
        None => {
            ids.push(id.to_owned());
            ids.len() - 1
        }
    };
    InstrumentTile(index as u64)
}

/// Selector tokens for instrument ids: each id keeps its plain token, and
/// an id whose token another id already has, in id order, gets `-2`, `-3`
/// and so on, so no two instruments share an element id.
fn selector_tokens<'a>(ids: impl Iterator<Item = &'a str>) -> HashMap<String, String> {
    let mut ids: Vec<&str> = ids.collect();
    ids.sort_unstable();
    ids.dedup();
    let mut used: HashSet<String> = HashSet::with_capacity(ids.len());
    let mut tokens = HashMap::with_capacity(ids.len());
    for id in ids {
        let plain = selector_token(id);
        let mut token = plain.clone();
        let mut number = 2;
        while used.contains(&token) {
            token = format!("{plain}-{number}");
            number += 1;
        }
        used.insert(token.clone());
        tokens.insert(id.to_owned(), token);
    }
    tokens
}

type Chosen = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// The Instruments arrangement as saved beside the project's debug layout.
#[derive(Debug, Serialize, Deserialize)]
struct SavedInstruments {
    version: u32,
    tiles: SavedLayout<String>,
    list_ratio: f32,
    interval_milliseconds: u64,
    chosen: Chosen,
}

impl SavedInstruments {
    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("Unsupported Instruments file version {}", self.version));
        }
        self.tiles.items()?;
        if !self.list_ratio.is_finite() || !(LIST_RATIO_MIN..=LIST_RATIO_MAX).contains(&self.list_ratio) {
            return Err("Invalid test point list height".into());
        }
        if !WATCH_INTERVALS.contains(&self.interval_milliseconds) {
            return Err("Invalid watch interval".into());
        }
        let channels: usize = self.chosen.values().map(BTreeMap::len).sum();
        if channels > CHOSEN_LIMIT {
            return Err(format!("More than {CHOSEN_LIMIT} channels have chosen quantities"));
        }
        for quantities in self.chosen.values().flat_map(BTreeMap::values) {
            let distinct: HashSet<&String> = quantities.iter().collect();
            if distinct.len() != quantities.len() {
                return Err("A channel lists a quantity twice".into());
            }
        }
        Ok(())
    }
}

/// The owner of each Instruments file, by its path.
#[derive(Default)]
struct InstrumentsFiles(HashMap<PathBuf, WeakEntity<InstrumentsPreferences>>);
impl Global for InstrumentsFiles {}

/// A bench this arrangement keeps in step, with the generation of its
/// preferences last taken or given.
struct AttachedBench {
    bench: WeakEntity<BenchRuntime>,
    generation: u64,
    _changes: Subscription,
}

/// One Instruments file: which instrument tiles are open and how they are
/// tiled, how tall the test point list is, and the bench's interval and
/// chosen quantities. There is one owner per file, shared by every window
/// and project that resolves to it, so no two writers race on it.
pub(crate) struct InstrumentsPreferences {
    /// Shared with the views by `Rc`, so a render clones no tree.
    layout: Rc<Layout<InstrumentTile>>,
    /// Instrument ids by `InstrumentTile`.
    ids: Rc<Vec<String>>,
    /// The ids of the instruments whose tiles are open.
    open: Rc<HashSet<String>>,
    list_ratio: f32,
    /// The interval and chosen quantities, once read from the file or a bench.
    bench_preferences: Option<(u64, Chosen)>,
    benches: Vec<AttachedBench>,
    file: Option<StateFile>,
    /// Why the file could not be read. The file is then left as it is.
    load_error: Option<String>,
    /// Why the last write failed, until a write succeeds.
    write_error: Option<String>,
    /// A save waiting for a divider drag to end.
    pending_save: Option<Task<()>>,
    /// Waits for the writer to finish, then shows or clears its error.
    watching_writes: Option<Task<()>>,
}

impl InstrumentsPreferences {
    /// An arrangement saved nowhere, for a project with no folder chosen yet.
    pub(crate) fn unsaved() -> Self {
        Self {
            layout: Rc::new(Layout::empty()),
            ids: Rc::default(),
            open: Rc::default(),
            list_ratio: DEFAULT_LIST_RATIO,
            bench_preferences: None,
            benches: Vec::new(),
            file: None,
            load_error: None,
            write_error: None,
            pending_save: None,
            watching_writes: None,
        }
    }

    /// The owner of the file at `path`, read from it when it is first asked
    /// for, before anything can edit it.
    pub(crate) fn for_file(path: PathBuf, cx: &mut App) -> Entity<Self> {
        if let Some(owner) = cx
            .default_global::<InstrumentsFiles>()
            .0
            .get(&path)
            .and_then(WeakEntity::upgrade)
        {
            return owner;
        }
        let owner = cx.new(|_| {
            let mut preferences = Self::unsaved();
            preferences.load(path.clone());
            preferences
        });
        let files = &mut cx.default_global::<InstrumentsFiles>().0;
        files.retain(|_, kept| kept.upgrade().is_some());
        files.insert(path, owner.downgrade());
        owner
    }

    fn load(&mut self, path: PathBuf) {
        let result = state_file::read::<SavedInstruments>(&path).and_then(|saved| match saved {
            Some(saved) => {
                saved.validate()?;
                let mut ids = Vec::new();
                let layout = saved.tiles.restore(|id| Some(intern(&mut ids, id)))?;
                self.layout = Rc::new(layout);
                self.ids = Rc::new(ids);
                self.list_ratio = saved.list_ratio;
                self.bench_preferences = Some((saved.interval_milliseconds, saved.chosen));
                self.arranged();
                Ok(())
            }
            None => Ok(()),
        });
        match result {
            Ok(()) => self.file = Some(StateFile::new(path)),
            Err(error) => {
                self.load_error = Some(format!("Could not restore {}: {error}. Saved file preserved.", path.display()))
            }
        }
    }

    /// Why the arrangement cannot be saved, if it cannot.
    fn error(&self) -> Option<&String> {
        self.load_error.as_ref().or(self.write_error.as_ref())
    }

    /// Keeps `bench` in step with this file: a bench joining takes the
    /// saved interval and choices, and a choice made on any bench is saved
    /// and given to the others.
    pub(crate) fn attach(&mut self, bench: &Entity<BenchRuntime>, cx: &mut Context<Self>) {
        if self.benches.iter().any(|kept| kept.bench.entity_id() == bench.entity_id()) {
            return;
        }
        match &self.bench_preferences {
            Some((interval, chosen)) => {
                bench.update(cx, |bench, cx| bench.restore_preferences(*interval, chosen, cx))
            }
            None => self.bench_preferences = Some(bench.read(cx).preferences()),
        }
        let generation = bench.read(cx).preferences_generation();
        let changes = cx.observe(bench, |preferences, bench, cx| preferences.bench_changed(&bench, cx));
        self.benches.push(AttachedBench { bench: bench.downgrade(), generation, _changes: changes });
    }

    pub(crate) fn detach(&mut self, bench: EntityId) {
        self.benches.retain(|kept| kept.bench.entity_id() != bench);
    }

    fn bench_changed(&mut self, bench: &Entity<BenchRuntime>, cx: &mut Context<Self>) {
        let generation = bench.read(cx).preferences_generation();
        let Some(changed) = self.benches.iter_mut().find(|kept| kept.bench.entity_id() == bench.entity_id()) else {
            return;
        };
        if changed.generation == generation {
            return;
        }
        changed.generation = generation;
        let (interval, chosen) = bench.read(cx).preferences();
        for other in self.benches.iter_mut().filter(|kept| kept.bench.entity_id() != bench.entity_id()) {
            if let Some(other_bench) = other.bench.upgrade() {
                other_bench.update(cx, |other_bench, cx| other_bench.restore_preferences(interval, &chosen, cx));
                other.generation = other_bench.read(cx).preferences_generation();
            }
        }
        self.bench_preferences = Some((interval, chosen));
        self.save(cx);
    }

    fn tile(&mut self, id: &str) -> InstrumentTile {
        match self.ids.iter().position(|known| known == id) {
            Some(index) => InstrumentTile(index as u64),
            None => intern(Rc::make_mut(&mut self.ids), id),
        }
    }

    #[cfg(all(test, feature = "automation"))]
    fn id(&self, tile: InstrumentTile) -> Option<&str> {
        usize::try_from(tile.0)
            .ok()
            .and_then(|index| self.ids.get(index))
            .map(String::as_str)
    }

    fn arranged(&mut self) {
        let ids = &self.ids;
        self.open = Rc::new(
            self.layout
                .open_panels()
                .into_iter()
                .filter_map(|tile| usize::try_from(tile.0).ok().and_then(|index| ids.get(index)).cloned())
                .collect(),
        );
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.pending_save = None;
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let (interval_milliseconds, chosen) = self
            .bench_preferences
            .clone()
            .unwrap_or_else(|| (DEFAULT_WATCH_INTERVAL, Chosen::new()));
        let ids = &self.ids;
        let saved = SavedInstruments {
            version: 1,
            tiles: SavedLayout::capture(&self.layout, |tile| {
                usize::try_from(tile.0)
                    .ok()
                    .and_then(|index| ids.get(index))
                    .cloned()
                    .unwrap_or_default()
            }),
            list_ratio: self.list_ratio,
            interval_milliseconds,
            chosen,
        };
        file.save(&saved);
        self.watch_writes(cx);
    }

    /// Once the writer has caught up, the error of its last write, or none,
    /// is what the panel shows.
    fn watch_writes(&mut self, cx: &mut Context<Self>) {
        if self.watching_writes.is_some() {
            return;
        }
        self.watching_writes = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let finished = this.update(cx, |preferences, cx| {
                    let Some(file) = preferences.file.as_ref() else {
                        preferences.watching_writes = None;
                        return true;
                    };
                    if file.writing() {
                        return false;
                    }
                    let error = file.error();
                    if error != preferences.write_error {
                        preferences.write_error = error;
                        cx.notify();
                    }
                    preferences.watching_writes = None;
                    true
                });
                if finished.unwrap_or(true) {
                    break;
                }
            }
        }));
    }

    /// Changes the tiles and saves.
    fn rearrange(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Layout<InstrumentTile>)) {
        change(Rc::make_mut(&mut self.layout));
        self.arranged();
        self.save(cx);
        cx.notify();
    }

    /// A divider moved: the geometry changes at once, and one save follows
    /// once the drag ends.
    fn resized(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.pending_save.is_some() {
            return;
        }
        self.pending_save = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let saved = this.update(cx, |preferences, cx| {
                    if cx.has_active_drag() {
                        return false;
                    }
                    preferences.save(cx);
                    true
                });
                if saved.unwrap_or(true) {
                    break;
                }
            }
        }));
    }

    /// An instrument box was clicked: a closed tile opens as a new column on
    /// the right, a tile behind another tab comes to the front, and the
    /// tile shown closes.
    fn click(&mut self, id: &str, cx: &mut Context<Self>) {
        let tile = self.tile(id);
        self.rearrange(cx, |layout| {
            if !layout.is_open(tile) {
                layout.append(tile, SplitAxis::Horizontal);
            } else if layout.is_active(tile) {
                layout.close(tile);
            } else {
                layout.open(tile, true);
            }
        });
    }

    fn close(&mut self, tile: InstrumentTile, cx: &mut Context<Self>) {
        self.rearrange(cx, |layout| layout.close(tile));
    }

    fn set_list_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        let ratio = ratio.clamp(LIST_RATIO_MIN, LIST_RATIO_MAX);
        if ratio != self.list_ratio {
            self.list_ratio = ratio;
            self.resized(cx);
        }
    }

    fn set_split_ratio(&mut self, path: &NodePath, index: usize, value: f32, cx: &mut Context<Self>) {
        Rc::make_mut(&mut self.layout).set_ratio(path, index, value);
        self.resized(cx);
    }
}

/// The payload of the divider between the test point list and the tiles.
struct ListResize(EntityId);

/// The Instruments panel: a client of the project's bench, of the graph
/// document's test points and of the Instruments file of its project.
pub(crate) struct InstrumentsView {
    bench: Entity<BenchRuntime>,
    graph: WeakEntity<SystemGraphView>,
    preferences: Entity<InstrumentsPreferences>,
    /// Taken when the bench repaints, never per frame, with the instruments
    /// the overlay remembers and the bench has not found added as not found.
    snapshot: Rc<BenchSnapshot>,
    remembered: Vec<RememberedInstrument>,
    /// Selector tokens by instrument id, distinct even when two ids fold
    /// to the same text, and the arrangement ids they were made with.
    tokens: Rc<HashMap<String, String>>,
    tokens_for: Rc<Vec<String>>,
    /// The channel whose test point is being typed as a label.
    typing: Option<(String, String, Entity<InputState>, Subscription)>,
    error: Option<String>,
    /// A tile grip or tab is being dragged, so the tiles show drop zones.
    dragging: bool,
    tab_strips: tiling::TabStrips<InstrumentTile>,
    /// The test point list, its own view so a watch reading never redraws it.
    list: Entity<TestPointList>,
    /// What this panel shows of the graph document, so a hover or a pan
    /// in the graph redraws nothing here.
    shown: Shown,
    _preferences_changes: Subscription,
    _subscriptions: Vec<Subscription>,
}

/// The parts of the graph document the panel draws.
struct Shown {
    points: Rc<[TestPointRow]>,
    confirmed: crate::system_graph::test_points::Confirmed,
    conflict: Option<String>,
}

impl Shown {
    fn of(graph: &SystemGraphView) -> Self {
        Self {
            points: graph.test_point_rows(),
            confirmed: graph.confirmed().clone(),
            conflict: graph.view_conflict(),
        }
    }

    fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.points, &other.points) && self.confirmed == other.confirmed && self.conflict == other.conflict
    }
}

impl InstrumentsView {
    pub(crate) fn new(
        bench: Entity<BenchRuntime>,
        graph: Entity<SystemGraphView>,
        preferences: Entity<InstrumentsPreferences>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&bench, |view, _, cx| {
                view.refresh(cx);
                cx.notify();
            }),
            cx.observe(&graph, |view, graph, cx| {
                let graph = graph.read(cx);
                let remembered = graph.remembered_instruments();
                let shown = Shown::of(graph);
                let mut changed = false;
                if remembered != view.remembered {
                    view.remembered = remembered;
                    view.refresh(cx);
                    changed = true;
                }
                if !shown.same(&view.shown) {
                    view.shown = shown;
                    changed = true;
                }
                if changed {
                    cx.notify()
                }
            }),
        ];
        let remembered = graph.read(cx).remembered_instruments();
        let snapshot = Rc::new(with_remembered(bench.read(cx).snapshot(), &remembered));
        let shown = Shown::of(graph.read(cx));
        let list = cx.new(|cx| TestPointList::new(Some(&graph), window, cx));
        let mut view = Self {
            _preferences_changes: Self::observe_preferences(&preferences, cx),
            snapshot,
            remembered,
            tokens: Rc::default(),
            tokens_for: Rc::default(),
            bench,
            graph: graph.downgrade(),
            preferences,
            typing: None,
            error: None,
            dragging: false,
            tab_strips: Default::default(),
            list,
            shown,
            _subscriptions: subscriptions,
        };
        view.retokenize(true, cx);
        view
    }

    fn observe_preferences(preferences: &Entity<InstrumentsPreferences>, cx: &mut Context<Self>) -> Subscription {
        cx.observe(preferences, |view, _, cx| {
            view.retokenize(false, cx);
            cx.notify();
        })
    }

    /// Shows the Instruments file of another project folder.
    pub(crate) fn set_preferences(&mut self, preferences: Entity<InstrumentsPreferences>, cx: &mut Context<Self>) {
        if self.preferences == preferences {
            return;
        }
        self._preferences_changes = Self::observe_preferences(&preferences, cx);
        self.preferences = preferences;
        self.dragging = false;
        self.retokenize(true, cx);
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.snapshot = Rc::new(with_remembered(self.bench.read(cx).snapshot(), &self.remembered));
        self.retokenize(true, cx);
    }

    /// Makes the selector tokens again when the instruments shown or
    /// arranged changed.
    fn retokenize(&mut self, snapshot_changed: bool, cx: &mut Context<Self>) {
        let ids = self.preferences.read(cx).ids.clone();
        if !snapshot_changed && Rc::ptr_eq(&ids, &self.tokens_for) {
            return;
        }
        self.tokens = Rc::new(selector_tokens(
            self.snapshot
                .instruments
                .iter()
                .map(|instrument| instrument.id.as_str())
                .chain(ids.iter().map(String::as_str)),
        ));
        self.tokens_for = ids;
    }

    fn token(&self, id: &str) -> String {
        self.tokens.get(id).cloned().unwrap_or_else(|| selector_token(id))
    }

    /// The instrument as the overlay keeps it with an assignment.
    fn remember(&self, instrument: &str) -> Option<RememberedInstrument> {
        self.snapshot
            .instruments
            .iter()
            .find(|candidate| candidate.id == instrument)
            .map(remembered_of)
    }

    fn bench(&self, cx: &mut Context<Self>, action: impl FnOnce(&mut BenchRuntime, &mut Context<BenchRuntime>)) {
        self.bench.update(cx, action);
    }

    fn edit(&mut self, op: TestPointOp, cx: &mut Context<Self>) {
        self.error = match self.graph.update(cx, |graph, cx| graph.edit_test_points(op, cx)) {
            Ok(result) => result.err(),
            Err(error) => Some(error.to_string()),
        };
        cx.notify();
    }

    fn start_typing(&mut self, instrument: String, channel: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Test point label"));
        input.focus_handle(cx).focus(window, cx);
        let events = cx.subscribe(&input, |view, input, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                let text = input.read(cx).value().trim().to_owned();
                view.assign_typed(text, cx);
            }
        });
        self.typing = Some((instrument, channel, input, events));
        cx.notify();
    }

    fn assign_typed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some((instrument, channel, _, _)) = self.typing.take() else {
            return;
        };
        if text.is_empty() {
            cx.notify();
            return;
        }
        let remember = self.remember(&instrument);
        self.edit(
            TestPointOp::AddAssigned {
                label: text,
                instrument,
                channel,
                remember,
            },
            cx,
        )
    }

    /// The bench controls in a row of their own and, below it, the
    /// instrument boxes. Every control is always drawn at a fixed width, so
    /// the boxes rewrap only when the panel is resized.
    fn strip(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let snapshot = self.snapshot.clone();
        let open = self.preferences.read(cx).open.clone();
        let mut boxes = div().flex().flex_wrap().gap(sp(6.)).px(sp(8.)).py(sp(6.));
        for instrument in snapshot.instruments.iter() {
            let open = open.contains(&instrument.id);
            let measuring = instrument.state == InstrumentState::Measuring;
            let failing = match &instrument.state {
                InstrumentState::Failing(message) => Some(message.clone()),
                _ => None,
            };
            let look = box_look(open, measuring, failing.is_some(), p);
            let dim = instrument.state == InstrumentState::NotDiscovered;
            let selector = format!("instruments-box-{}", self.token(&instrument.id));
            let id = instrument.id.clone();
            let tip = failing
                .clone()
                .unwrap_or_else(|| format!("{}\n{}", instrument.label, instrument.serial));
            let hover = p.surface_hover;
            boxes = boxes.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .relative()
                    .flex()
                    .items_center()
                    .gap(sp(6.))
                    .px(sp(8.))
                    .py(sp(5.))
                    .rounded(sp(5.))
                    .overflow_hidden()
                    .border_1()
                    .cursor_pointer()
                    .border_color(look.border)
                    .bg(look.background)
                    .when(dim, |el| el.opacity(0.5))
                    .when(!open, |el| el.hover(move |el| el.bg(hover)))
                    .tooltip(ui::Tooltip::text(tip))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.preferences.update(cx, |preferences, cx| preferences.click(&id, cx))
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(sp(6.))
                            .rounded_full()
                            .when_some(look.dot, |dot, color| dot.bg(color)),
                    )
                    .child(div().text_size(sp(16.)).text_color(p.text_dim).child(glyph(&instrument.id)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(sp(12.))
                                    .text_color(p.text)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(model_name(instrument)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(sp(6.))
                                    .text_size(sp(10.))
                                    .text_color(p.text_dim)
                                    .child(short_serial(&instrument.serial))
                                    // A fixed width: a state change never resizes or rewraps the boxes.
                                    .child(
                                        div()
                                            .w(sp(72.))
                                            .truncate()
                                            .text_color(look.state)
                                            .child(state_text(instrument)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(2.))
                            .bg(look.edge),
                    ),
            );
        }
        let busy = snapshot.manual_busy;
        let watching = snapshot.watching.is_some();
        let interval = snapshot.interval_milliseconds;
        let bench = self.bench.downgrade();
        let controls = div()
            .id("instruments-controls")
            .debug_selector(|| "instruments-controls".into())
            .flex_shrink_0()
            .h(sp(LINE_HEIGHT + 6.))
            .flex()
            .items_center()
            .gap(sp(4.))
            .px(sp(8.))
            .overflow_x_scroll()
            .border_b_1()
            .border_color(p.border_faint)
            .child(
                Button::new("instruments-discover")
                    .xsmall()
                    .ghost()
                    .w(sp(68.))
                    .label("Discover")
                    .tooltip("Find the instruments connected to this computer")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, _, cx| view.bench(cx, |bench, cx| bench.discover(cx)))),
            )
            .child(
                Button::new("instruments-interval")
                    .xsmall()
                    .ghost()
                    .w(sp(100.))
                    .label(interval_label(interval))
                    .tooltip("How often each watched reading is refreshed")
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for milliseconds in WATCH_INTERVALS {
                            let bench = bench.clone();
                            let selector = format!("instruments-interval-{milliseconds}");
                            menu = menu.item(
                                PopupMenuItem::element(move |_, _| {
                                    let selector = selector.clone();
                                    div()
                                        .id(SharedString::from(selector.clone()))
                                        .debug_selector(move || selector.clone())
                                        .child(interval_label(milliseconds))
                                })
                                .checked(milliseconds == interval)
                                .on_click(move |_, _, cx| {
                                    bench
                                        .update(cx, |bench, cx| bench.set_interval(milliseconds, cx))
                                        .log_err();
                                }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("instruments-stop-all")
                    .xsmall()
                    .ghost()
                    .w(sp(64.))
                    .label("Stop all")
                    .tooltip("Stop every watched reading")
                    .disabled(!watching)
                    .on_click(cx.listener(|view, _, _, cx| view.bench(cx, |bench, cx| bench.stop_all(cx)))),
            )
            .child(
                Button::new("instruments-cancel")
                    .xsmall()
                    .ghost()
                    .w(sp(60.))
                    .label("Cancel")
                    .disabled(!busy)
                    .on_click(cx.listener(|view, _, _, cx| view.bench(cx, |bench, cx| bench.cancel_manual(cx)))),
            )
            .child(
                Button::new("instruments-open-traces")
                    .xsmall()
                    .ghost()
                    .w(sp(88.))
                    .label("Open Traces")
                    .on_click(cx.listener(|view, _, _, cx| view.bench(cx, |bench, cx| bench.reveal_traces(cx)))),
            )
            .child(self.traces_series(snapshot.charted.len()));
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_faint)
            .child(controls)
            .child(boxes)
    }

    /// "In Traces (N)": every series this session plotted, to remove one or
    /// all of them, also those of an instrument no longer connected. It is
    /// always drawn, disabled while nothing is plotted.
    fn traces_series(&self, count: usize) -> impl IntoElement {
        let bench = self.bench.downgrade();
        Button::new("instruments-traces-series")
            .xsmall()
            .ghost()
            .w(sp(108.))
            .label(format!("In Traces ({count})"))
            .tooltip("Series this session plotted in Traces")
            .disabled(count == 0)
            .dropdown_menu(move |mut menu, _, cx| {
                // Read when the menu opens, so a removal never leaves stale rows.
                let series = bench
                    .read_with(cx, |bench, _| bench.charted().to_vec())
                    .unwrap_or_default();
                menu = menu.max_h(px(360.)).scrollable(true);
                let entry = |selector: String, label: String| {
                    PopupMenuItem::element(move |_, _| {
                        let selector = selector.clone();
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .child(label.clone())
                    })
                };
                let keys: Vec<String> = series.iter().map(|(key, _)| key.clone()).collect();
                let all = bench.clone();
                menu = menu.item(
                    entry("instruments-traces-remove-all".to_owned(), "Remove all from Traces".to_owned())
                        .on_click(move |_, _, cx| {
                            all.update(cx, |bench, cx| bench.forget_series(keys.clone(), cx))
                                .log_err();
                        }),
                );
                for (number, (key, label)) in series.into_iter().enumerate() {
                    let bench = bench.clone();
                    menu = menu.item(
                        entry(format!("instruments-traces-remove-{number}"), format!("Remove {label}"))
                            .on_click(move |_, _, cx| {
                                bench
                                    .update(cx, |bench, cx| bench.forget_series(vec![key.clone()], cx))
                                    .log_err();
                            }),
                    );
                }
                menu
            })
    }

    /// The fixed row at the bottom: the result of the last action on the
    /// left, a mark when the Instruments file cannot be saved, and the
    /// watches with how often they really refresh in a fixed share on the
    /// right. It is always drawn at one height, so no message moves anything.
    fn status_row(&self, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let preferences_error = self.preferences.read(cx).error().cloned();
        let left = match self.shown.conflict.clone() {
            Some(message) => div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(sp(8.))
                .child(
                    div()
                        .id("instruments-view-conflict")
                        .debug_selector(|| "instruments-view-conflict".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.warn)
                        .tooltip(ui::Tooltip::text(message.clone()))
                        .child(message),
                )
                .child(
                    Button::new("instruments-view-reload")
                        .xsmall()
                        .label("Reload")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.graph.update(cx, |graph, cx| graph.reload_view(cx)).log_err();
                        })),
                )
                .child(
                    Button::new("instruments-view-overwrite")
                        .xsmall()
                        .ghost()
                        .label("Overwrite")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.graph.update(cx, |graph, cx| graph.overwrite_view(cx)).log_err();
                        })),
                ),
            None => {
                let (text, color) = match self.error.clone() {
                    Some(error) => (Some(error), p.err),
                    None => (Some(self.snapshot.status.clone()).filter(|status| !status.is_empty()), p.text_dim),
                };
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .child(text_slot("instruments-status-text".into(), text, color).flex_1())
            }
        };
        div()
            .id("instruments-status")
            .debug_selector(|| "instruments-status".into())
            .h(sp(STATUS_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(sp(12.))
            .px(sp(8.))
            .overflow_hidden()
            .bg(p.surface_2)
            .border_t_1()
            .border_color(p.border_faint)
            .text_size(sp(11.))
            .child(left)
            .child(
                div()
                    .id("instruments-preferences-error")
                    .debug_selector(|| "instruments-preferences-error".into())
                    .size(sp(16.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(preferences_error, |slot, error| {
                        slot.tooltip(ui::Tooltip::text(error))
                            .child(Icon::default().path("icons/warning.svg").xsmall().text_color(p.warn))
                    }),
            )
            .child(
                text_slot("instruments-watching".into(), self.snapshot.watching.clone(), p.text_dim)
                    .flex_shrink_0()
                    .w(relative(0.4))
                    .text_right(),
            )
    }

    fn empty(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        div()
            .p(sp(16.))
            .flex()
            .flex_col()
            .gap(sp(8.))
            .items_start()
            .child(
                div()
                    .whitespace_normal()
                    .text_size(sp(12.))
                    .text_color(p.text_dim)
                    .child("Discover finds the oscilloscopes, meters and supplies on this computer and its network, and lists them here to watch or read."),
            )
            .child(
                Button::new("instruments-discover-first")
                    .small()
                    .primary()
                    .label("Discover")
                    .disabled(self.snapshot.manual_busy)
                    .on_click(cx.listener(|view, _, _, cx| view.bench(cx, |bench, cx| bench.discover(cx)))),
            )
    }

    fn node(
        &self,
        node: &LayoutNode<InstrumentTile>,
        path: NodePath,
        ids: &[String],
        points: &Rc<[TestPointRow]>,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            LayoutNode::Tile { id, panels, active } => self.tile(*id, panels, *active, ids, points, p, window, cx),
            LayoutNode::Split { axis, weights, children } => tiling::split(
                "instruments-tiles",
                &path,
                *axis,
                weights,
                children.len(),
                None,
                true,
                p,
                cx,
                |index, cx| match children.get(index) {
                    Some(child) => {
                        let mut child_path = path.clone();
                        child_path.push(index);
                        self.node(child, child_path, ids, points, p, window, cx)
                    }
                    None => div().into_any_element(),
                },
                |view: &mut Self, path, index, value, cx| {
                    view.preferences
                        .update(cx, |preferences, cx| preferences.set_split_ratio(path, index, value, cx))
                },
            ),
        }
    }

    fn draggable(&self, bar: Stateful<Div>, source: DragSource<InstrumentTile>, ghost: String, cx: &mut Context<Self>) -> Stateful<Div> {
        tiling::draggable(bar, source, ghost, cx, |view, cx| {
            view.dragging = true;
            cx.notify();
        })
    }

    /// One tile of the arrangement: an instrument, or a tab group of them.
    fn tile(
        &self,
        tile: u64,
        items: &[InstrumentTile],
        active: usize,
        ids: &[String],
        points: &Rc<[TestPointRow]>,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id_of = |item: &InstrumentTile| {
            usize::try_from(item.0)
                .ok()
                .and_then(|index| ids.get(index))
                .cloned()
                .unwrap_or_default()
        };
        let Some(item) = items.get(active).or_else(|| items.first()).copied() else {
            return div().into_any_element();
        };
        let instrument_id = id_of(&item);
        let instrument = self.snapshot.instruments.iter().find(|instrument| instrument.id == instrument_id);
        let token = self.token(&instrument_id);
        let model = instrument.map_or_else(|| model_of(&instrument_id), model_name);
        let grouped = items.len() > 1;
        let source = if grouped {
            DragSource::Tile { id: tile, anchor: item }
        } else {
            DragSource::Panel(item)
        };
        let ghost = if grouped { "Tab group".to_owned() } else { model.clone() };
        let detail = instrument.map_or_else(
            || "Not found on the bench yet".to_owned(),
            |instrument| format!("{} · {}", instrument.manufacturer, state_text(instrument)),
        );
        let grip = self.draggable(
            tiling::grip("instruments-tile-grip", tile, grouped, p)
                .when(grouped, |grip| grip.tooltip(ui::Tooltip::text("Drag tab group")))
                .when(!grouped, |grip| {
                    grip.flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(div().flex_shrink_0().text_color(p.text_dim).child(glyph(&instrument_id)))
                        .child(div().flex_shrink_0().font_weight(FontWeight::SEMIBOLD).child(model.clone()))
                        .child(div().min_w_0().truncate().text_color(p.text_dim).child(detail))
                }),
            source,
            ghost,
            cx,
        );
        let (stop_id, release_id) = (instrument_id.clone(), instrument_id.clone());
        let watching = instrument.map_or(0, |instrument| instrument.watching);
        let releasable = releasable(instrument);
        let mut body = div()
            .id(SharedString::from(format!("instruments-tile-body-{token}")))
            .debug_selector({
                let selector = format!("instruments-tile-body-{token}");
                move || selector
            })
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px(sp(8.))
            .pb(sp(6.))
            .bg(p.surface_2);
        match instrument {
            Some(instrument) => {
                for channel in instrument.channels.iter() {
                    body = body.child(self.channel_row(&token, instrument, channel, points, p, window, cx));
                }
            }
            None => {
                body = body.child(
                    div()
                        .py(sp(8.))
                        .text_size(sp(11.))
                        .text_color(p.text_dim)
                        .child("Not found on the bench yet. Discover to measure; its test points stay assigned."),
                );
            }
        }
        let drop = self.dragging.then(|| {
            tiling::drop_overlay(
                ("instruments-tiles-drop", tile),
                Some(format!("instruments-tiles-drop-{tile}")),
                tile,
                items.to_vec(),
                p,
                cx,
                move |view: &mut Self, target, source, cx| {
                    if let Some(target) = target {
                        view.preferences.update(cx, |preferences, cx| {
                            preferences.rearrange(cx, |layout| target.apply(layout, source, tile))
                        });
                    }
                    view.dragging = false;
                },
            )
        });
        let mut chrome = TileChrome::new(tile, TILE_CHROME, grip, body, p).bordered(false);
        if grouped {
            chrome = chrome.tabs(&self.tab_strips.follow(tile, item, active), items.iter().enumerate().map(|(index, item)| {
                let id = id_of(item);
                let snapshot = self.snapshot.instruments.iter().find(|instrument| instrument.id == id);
                let look = snapshot.map(|instrument| {
                    let failing = matches!(instrument.state, InstrumentState::Failing(_));
                    box_look(false, instrument.state == InstrumentState::Measuring, failing, p)
                });
                let name = snapshot.map_or_else(|| model_of(&id), model_name);
                let selector = format!("instruments-tile-tab-{}", self.token(&id));
                let hover = p.surface_hover;
                let tab = div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .px(sp(8.))
                    .flex()
                    .items_center()
                    .gap(sp(5.))
                    .cursor_pointer()
                    .hover(move |tab| tab.bg(hover))
                    .child(div().text_color(p.text_dim).child(glyph(&id)))
                    .child(name.clone())
                    .child(
                        div()
                            .size(sp(6.))
                            .rounded_full()
                            .when_some(look.and_then(|look| look.dot), |dot, color| dot.bg(color)),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.preferences.update(cx, |preferences, cx| {
                            preferences.rearrange(cx, |layout| layout.activate(tile, index))
                        })
                    }));
                let item = *item;
                let close_selector = format!("instruments-tab-close-{}", self.token(&id));
                let close = div()
                    .id(SharedString::from(close_selector.clone()))
                    .debug_selector(move || close_selector)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |button| button.bg(hover))
                    .child("×")
                    .tooltip(ui::Tooltip::text(close_tip(true, &name)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.preferences.update(cx, |preferences, cx| {
                            if preferences.layout.find_tile_of(item) == Some(tile) {
                                preferences.close(item, cx);
                            }
                        });
                    }));
                tiling::tab(self.draggable(tab, DragSource::Panel(item), name, cx), close, index == active, p)
            }));
        }
        let close_tip = if grouped {
            "Close all tabs in this view. Instrument watches keep running.".to_owned()
        } else {
            close_tip(false, &model)
        };
        chrome
            .trailing(
                Button::new(SharedString::from(format!("instruments-tile-{token}-stop")))
                    .xsmall()
                    .ghost()
                    .label("Stop")
                    .tooltip("Stop this instrument's watches")
                    .disabled(watching == 0)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let instrument = stop_id.clone();
                        view.bench(cx, move |bench, cx| bench.stop_instrument(&instrument, cx))
                    })),
            )
            .trailing(
                Button::new(SharedString::from(format!("instruments-tile-{token}-release")))
                    .xsmall()
                    .ghost()
                    .label("Release")
                    .tooltip("Free this instrument for other programs")
                    .disabled(!releasable)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let instrument = release_id.clone();
                        view.bench(cx, move |bench, cx| bench.release_instrument(&instrument, cx))
                    })),
            )
            .trailing(
                Button::new(SharedString::from(format!("instruments-tile-{token}-close")))
                    .xsmall()
                    .ghost()
                    .label("✕")
                    .tooltip(close_tip)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.preferences.update(cx, |preferences, cx| {
                            preferences.rearrange(cx, |layout| layout.remove_tile(tile))
                        })
                    })),
            )
            .overlay(drop)
            .render(p)
            .into_any_element()
    }

    /// A channel: always two lines. The first names the channel, its test
    /// point and reference, with the failure or the last reading in a slot
    /// on the right; the second holds the quantities, the fall-behind mark
    /// and Run and Read.
    fn channel_row(
        &self,
        token: &str,
        instrument: &InstrumentSnapshot,
        channel: &ChannelSnapshot,
        points: &Rc<[TestPointRow]>,
        p: &Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let prefix = format!("instruments-{token}-{}", selector_token(&channel.id));
        let graph = self.graph.upgrade();
        let graph = graph.as_ref().map(|graph| graph.read(cx));
        let assigned = graph.and_then(|graph| graph.assigned_test_point(&instrument.id, &channel.id));
        let reference = graph.and_then(|graph| graph.assigned_reference(&instrument.id, &channel.id));
        let unconfirmed = graph.is_some_and(|graph| graph.assignment_unconfirmed(&instrument.id, &channel.id));
        let running = channel.quantities.iter().any(|quantity| quantity.watched);
        let interval = self.snapshot.interval_milliseconds as f64 / 1000.;
        let typing = self
            .typing
            .as_ref()
            .filter(|(owner, which, _, _)| *owner == instrument.id && *which == channel.id)
            .map(|(_, _, input, _)| input.clone());
        let line = || div().h(sp(LINE_HEIGHT)).flex().items_center().gap(sp(6.)).min_w_0().overflow_hidden();
        let mut header = line().child(
            div()
                .w(sp(44.))
                .flex_shrink_0()
                .text_size(sp(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(channel.id.clone()),
        );
        header = match typing {
            Some(input) => header.child(
                div()
                    .id(SharedString::from(format!("{prefix}-type")))
                    .debug_selector({
                        let selector = format!("{prefix}-type");
                        move || selector.clone()
                    })
                    .w(sp(160.))
                    .flex_shrink_0()
                    .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            view.typing = None;
                            cx.notify();
                        }
                    }))
                    .child(Input::new(&input).xsmall()),
            ),
            None => header.child(
                div()
                    .flex_shrink_0()
                    .child(self.picker(&prefix, instrument, channel, assigned.as_ref(), unconfirmed, points, cx)),
            ),
        };
        header = header.child(
            div()
                .flex_shrink_0()
                .child(self.reference_menu(&prefix, instrument, channel, assigned.is_some(), reference.as_ref(), points, cx)),
        );
        let agent = channel.quantities.iter().find_map(|quantity| match &quantity.started_by {
            Some(Requester::Agent(conversation)) if quantity.watched => Some(conversation.clone()),
            _ => None,
        });
        header = header.when_some(agent, |header, conversation| {
            header.child(
                div()
                    .id(SharedString::from(format!("{prefix}-agent")))
                    .debug_selector({
                        let selector = format!("{prefix}-agent");
                        move || selector.clone()
                    })
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(sp(3.))
                    .text_size(sp(10.))
                    .text_color(p.accent)
                    .tooltip(ui::Tooltip::text(format!(
                        "An agent started this watch (conversation {conversation}). It stops when that conversation ends; you can stop it any time."
                    )))
                    .child(Icon::default().path("icons/sparkle.svg").xsmall())
                    .child("Agent"),
            )
        });
        let (reading, reading_color, reading_font) = match (&channel.failure, &channel.latest_line) {
            (Some(failure), _) => (Some(failure.clone()), p.err, None),
            (None, Some(line)) if !running => (Some(line.clone()), p.text_dim, Some(MONO_FONT)),
            _ => (None, p.text_dim, None),
        };
        header = header.child(
            text_slot(format!("{prefix}-reading"), reading, reading_color)
                .flex_1()
                .text_right()
                .text_size(sp(11.))
                .when_some(reading_font, |slot, font| slot.font_family(font)),
        );

        let found = instrument.state != InstrumentState::NotDiscovered;
        let message = if !found {
            Some("Not found on the bench yet. Discover to measure; its test points stay assigned.")
        } else if channel.offline {
            Some("Offline: the last discovery did not offer this channel. Its test point stays assigned.")
        } else if channel.quantities.is_empty() {
            Some("This channel reports nothing it can read yet.")
        } else {
            None
        };
        let second = match message {
            Some(message) => line().child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(sp(11.))
                    .text_color(p.text_dim)
                    .child(message),
            ),
            None => self.chips(&prefix, instrument, channel, interval, found, p, cx),
        };
        div()
            .id(SharedString::from(prefix.clone()))
            .debug_selector({
                let selector = prefix.clone();
                move || selector
            })
            .flex_shrink_0()
            .flex()
            .flex_col()
            .py(sp(2.))
            .border_t_1()
            .border_color(p.border_faint)
            .child(header)
            .child(second)
    }

    /// The quantities of a channel, the mark of a reading that falls behind
    /// the interval, and Run and Read. The quantities wrap onto more lines
    /// in a narrow tile; a chip keeps its width while readings arrive, so
    /// the wrap changes only when a quantity is chosen, watched or the tile
    /// is resized.
    fn chips(
        &self,
        prefix: &str,
        instrument: &InstrumentSnapshot,
        channel: &ChannelSnapshot,
        interval: f64,
        found: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let running = channel.quantities.iter().any(|quantity| quantity.watched);
        let chips_selector = format!("{prefix}-chips");
        let mut chips = div()
            .id(SharedString::from(chips_selector.clone()))
            .debug_selector(move || chips_selector)
            .flex_1()
            .min_w_0()
            .py(sp(2.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(4.));
        for (quantity_index, quantity) in channel.quantities.iter().enumerate() {
            let (instrument_id, channel_id, quantity_id) =
                (instrument.id.clone(), channel.id.clone(), quantity.id.clone());
            let (label, tip) = chip_text(quantity);
            let (name, value) = chip_parts(quantity);
            let (background, border) = if quantity.watched {
                (p.ok_soft, p.ok)
            } else if quantity.selected {
                (p.accent_soft, p.accent_line)
            } else {
                (alpha(p.surface_3, 0.), p.border)
            };
            let selector = format!("{prefix}-quantity-{quantity_index}");
            let hover = p.surface_hover;
            chips = chips.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .h(sp(20.))
                    .px(sp(6.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(sp(4.))
                    .rounded(sp(R_SM))
                    .border_1()
                    .border_color(border)
                    .bg(background)
                    .text_size(sp(11.))
                    .text_color(p.text)
                    .cursor_pointer()
                    .when(!quantity.watched, |chip| chip.hover(move |chip| chip.bg(hover)))
                    .when(quantity.watched, |chip| chip.w(sp(WATCHED_CHIP_WIDTH)))
                    .tooltip(ui::Tooltip::text(format!("{label}\n{tip}")))
                    .child(div().flex_shrink_0().child(name))
                    .when_some(value, |chip, value| {
                        chip.child(div().flex_1().min_w_0().truncate().font_family(MONO_FONT).child(value))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let (instrument, channel, quantity) =
                            (instrument_id.clone(), channel_id.clone(), quantity_id.clone());
                        view.bench(cx, move |bench, cx| {
                            bench.toggle_quantity(&instrument, &channel, &quantity, cx)
                        })
                    })),
            );
        }
        let any_selected = channel.quantities.iter().any(|quantity| quantity.selected);
        let asked = seconds_label(Duration::from_secs_f64(interval));
        let behind: Vec<String> = channel
            .quantities
            .iter()
            .filter(|quantity| quantity.watched)
            .filter_map(|quantity| {
                let period = quantity.period?.as_secs_f64();
                (period > interval * BEHIND).then(|| {
                    format!(
                        "{} reaches every {} s ({asked} s asked)",
                        quantity.label,
                        seconds_label(Duration::from_secs_f64(period))
                    )
                })
            })
            .collect();
        let behind_selector = format!("{prefix}-behind");
        let behind = div()
            .id(SharedString::from(behind_selector.clone()))
            .debug_selector(move || behind_selector)
            .size(sp(16.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .when(!behind.is_empty(), |slot| {
                slot.tooltip(ui::Tooltip::text(behind.join("\n")))
                    .child(Icon::default().path("icons/warning.svg").xsmall().text_color(p.warn))
            });
        let (run_instrument, run_channel) = (instrument.id.clone(), channel.id.clone());
        let (read_instrument, read_channel) = (instrument.id.clone(), channel.id.clone());
        let controls = div()
            .h(sp(LINE_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(sp(6.))
            .child(behind)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(4.))
                    .pl(sp(6.))
                    .border_l_1()
                    .border_color(p.border_faint)
                    .child(
                        Button::new(SharedString::from(format!("{prefix}-run")))
                            .xsmall()
                            .ghost()
                            .icon(Icon::default().path(if running { "icons/stop.svg" } else { "icons/play_filled.svg" }))
                            .when(running, |button| button.text_color(p.err))
                            .when(!running, |button| button.text_color(p.ok))
                            .tooltip(if running {
                                "Stop every watch of this channel"
                            } else {
                                "Start watching the chosen quantities into Traces"
                            })
                            .disabled(!running && (!any_selected || !found))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let (instrument, channel) = (run_instrument.clone(), run_channel.clone());
                                view.bench(cx, move |bench, cx| {
                                    if bench.channel_running(&instrument, &channel) {
                                        bench.stop_channel(&instrument, &channel, cx)
                                    } else {
                                        bench.start_channel(&instrument, &channel, cx)
                                    }
                                })
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{prefix}-read")))
                            .xsmall()
                            .ghost()
                            .label("Read")
                            .tooltip("Take one reading of each chosen quantity now")
                            .disabled(self.snapshot.manual_busy || !any_selected || !found)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let (instrument, channel) = (read_instrument.clone(), read_channel.clone());
                                view.bench(cx, move |bench, cx| bench.read_channel(&instrument, &channel, cx))
                            })),
                    ),
            );
        div()
            .min_h(sp(LINE_HEIGHT))
            .min_w_0()
            .flex()
            .items_start()
            .gap(sp(6.))
            .child(chips)
            .child(controls)
    }


    /// The test point a channel is on: one from the list, None, or a label
    /// typed now.
    fn picker(
        &self,
        prefix: &str,
        instrument: &InstrumentSnapshot,
        channel: &ChannelSnapshot,
        assigned: Option<&(String, String)>,
        unconfirmed: bool,
        points: &Rc<[TestPointRow]>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let owner = cx.weak_entity();
        let points = points.clone();
        let remember = remembered_of(instrument);
        let (instrument, channel) = (instrument.id.clone(), channel.id.clone());
        let assigned_id = assigned.map(|(id, _)| id.clone());
        let prefix = prefix.to_owned();
        let label = match assigned {
            None => "No test point".to_owned(),
            Some((id, label)) => {
                let name = points
                    .iter()
                    .find(|point| point.id == *id)
                    .map_or_else(|| label.clone(), |point| point_name(point, &points));
                name
            }
        };
        Button::new(SharedString::from(format!("{prefix}-picker")))
            .xsmall()
            .outline()
            .label(label)
            .tooltip(if unconfirmed {
                "Saved from an earlier session. Readings say so until you choose the test point again."
            } else {
                "The test point this channel's lead touches"
            })
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.max_h(px(360.)).scrollable(true);
                let entry = |selector: String, label: String, icon: Option<&'static str>| {
                    PopupMenuItem::element(move |_, _| {
                        let selector = selector.clone();
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .when_some(icon, |entry, icon| entry.child(Icon::default().path(icon).xsmall()))
                            .child(label.clone())
                    })
                };
                for point in points.iter() {
                    let (owner, instrument, channel, id, remember) = (
                        owner.clone(),
                        instrument.clone(),
                        channel.clone(),
                        point.id.clone(),
                        remember.clone(),
                    );
                    menu = menu.item(
                        entry(
                            format!("{prefix}-point-{}", selector_token(&point.id)),
                            format!("{} · {}", point.label, point.location),
                            Some(PointKind::of(point).icon()),
                        )
                        .checked(assigned_id.as_deref() == Some(point.id.as_str()))
                        .on_click(move |_, _, cx| {
                            let op = TestPointOp::Assign {
                                instrument: instrument.clone(),
                                channel: channel.clone(),
                                test_point: Some(id.clone()),
                                remember: Some(remember.clone()),
                            };
                            owner.update(cx, |view, cx| view.edit(op, cx)).log_err();
                        }),
                    );
                }
                let (none_owner, none_instrument, none_channel) = (owner.clone(), instrument.clone(), channel.clone());
                menu = menu.item(
                    entry(format!("{prefix}-point-none"), "None".to_owned(), None)
                        .checked(assigned_id.is_none())
                        .on_click(move |_, _, cx| {
                            let op = TestPointOp::Assign {
                                instrument: none_instrument.clone(),
                                channel: none_channel.clone(),
                                test_point: None,
                                remember: None,
                            };
                            none_owner.update(cx, |view, cx| view.edit(op, cx)).log_err();
                        }),
                );
                let (type_owner, type_instrument, type_channel) = (owner.clone(), instrument.clone(), channel.clone());
                menu.item(
                    entry(format!("{prefix}-point-type"), "Type a label…".to_owned(), None).on_click(move |_, window, cx| {
                        let (instrument, channel) = (type_instrument.clone(), type_channel.clone());
                        type_owner
                            .update(cx, |view, cx| view.start_typing(instrument, channel, window, cx))
                            .log_err();
                    }),
                )
            })
    }

    /// The optional reference point, behind its own small menu so the
    /// common case stays one picker.
    fn reference_menu(
        &self,
        prefix: &str,
        instrument: &InstrumentSnapshot,
        channel: &ChannelSnapshot,
        assigned: bool,
        reference: Option<&(String, String)>,
        points: &Rc<[TestPointRow]>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let owner = cx.weak_entity();
        let points = points.clone();
        let (instrument, channel) = (instrument.id.clone(), channel.id.clone());
        let reference_id = reference.map(|(id, _)| id.clone());
        let prefix = prefix.to_owned();
        Button::new(SharedString::from(format!("{prefix}-reference")))
            .xsmall()
            .ghost()
            .label(reference.map_or_else(
                || "Ref".to_owned(),
                |(id, label)| {
                    let name = points
                        .iter()
                        .find(|point| point.id == *id)
                        .map_or_else(|| label.clone(), |point| point_name(point, &points));
                    format!("Ref: {name}")
                },
            ))
            .tooltip(
                "The reference point is where the probe's ground or reference lead clips. The reading is the voltage at the test point measured against it.",
            )
            .disabled(!assigned)
            .dropdown_menu(move |mut menu, _, _| {
                let entry = |selector: String, label: String| {
                    PopupMenuItem::element(move |_, _| {
                        let selector = selector.clone();
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .child(label.clone())
                    })
                };
                for point in points.iter().filter(|point| point.physical || point.place.is_none()) {
                    let (owner, instrument, channel, id) =
                        (owner.clone(), instrument.clone(), channel.clone(), point.id.clone());
                    menu = menu.item(
                        entry(format!("{prefix}-reference-{}", selector_token(&point.id)), point_name(point, &points))
                            .checked(reference_id.as_deref() == Some(point.id.as_str()))
                            .on_click(move |_, _, cx| {
                                let op = TestPointOp::Reference {
                                    instrument: instrument.clone(),
                                    channel: channel.clone(),
                                    reference: Some(id.clone()),
                                };
                                owner.update(cx, |view, cx| view.edit(op, cx)).log_err();
                            }),
                    );
                }
                let (owner, instrument, channel) = (owner.clone(), instrument.clone(), channel.clone());
                menu.item(
                    entry(format!("{prefix}-reference-none"), "No reference".to_owned())
                        .checked(reference_id.is_none())
                        .on_click(move |_, _, cx| {
                            let op = TestPointOp::Reference {
                                instrument: instrument.clone(),
                                channel: channel.clone(),
                                reference: None,
                            };
                            owner.update(cx, |view, cx| view.edit(op, cx)).log_err();
                        }),
                )
            })
    }

    /// The region under the strip: the test point list, the divider that
    /// sets its height, and the instrument tiles.
    fn body(&self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let owner = cx.entity_id();
        let preferences = self.preferences.read(cx);
        let list_ratio = preferences.list_ratio;
        let layout = preferences.layout.clone();
        let ids = preferences.ids.clone();
        let points = self.shown.points.clone();
        let tiles = match layout.root() {
            Some(root) => self.node(root, Vec::new(), &ids, &points, p, window, cx),
            None if self.snapshot.instruments.is_empty() => self.empty(p, cx).into_any_element(),
            None => div().into_any_element(),
        };
        div()
            .id("instruments-body")
            .debug_selector(|| "instruments-body".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .on_drag_move(cx.listener(move |view, event: &DragMoveEvent<ListResize>, _, cx| {
                if event.drag(cx).0 != owner {
                    return;
                }
                let ratio = f32::from(event.event.position.y - event.bounds.origin.y)
                    / f32::from(event.bounds.size.height).max(1.);
                view.preferences
                    .update(cx, |preferences, cx| preferences.set_list_ratio(ratio, cx));
            }))
            .child(
                div()
                    .id("instruments-list")
                    .debug_selector(|| "instruments-list".into())
                    .h(relative(list_ratio))
                    .w_full()
                    .flex_shrink_0()
                    .min_h_0()
                    .flex()
                    // Drawn again only when the list itself changes.
                    .child(AnyView::from(self.list.clone()).cached(StyleRefinement::default().size_full())),
            )
            .child(va_gpui_kit::divider::divider_with_selector(
                "instruments-list-divider",
                Some("instruments-list-divider".into()),
                false,
                ListResize(owner),
                p,
            ))
            .child(
                div()
                    .id("instruments-tiles")
                    .debug_selector(|| "instruments-tiles".into())
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .child(tiles),
            )
    }
}


impl Render for InstrumentsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dragging && !cx.has_active_drag() {
            self.dragging = false;
        }
        let p = current_palette(cx);
        div()
            .id("instruments-panel")
            .debug_selector(|| "instruments-panel".into())
            .size_full()
            .flex()
            .flex_col()
            .bg(p.surface)
            .text_color(p.text)
            .child(self.strip(&p, cx))
            .child(self.body(&p, window, cx))
            .child(self.status_row(&p, cx))
    }
}

const ROW_HEIGHT: f32 = 26.;
const ICON_WIDTH: f32 = 16.;
const NAME_WIDTH: f32 = 160.;
const KIND_WIDTH: f32 = 56.;
const USED_BY_WIDTH: f32 = 220.;
const REMOVE_WIDTH: f32 = 64.;
const WHERE_MIN_WIDTH: f32 = 120.;
/// The columns, their gaps and the row and list padding.
const GRID_MIN_WIDTH: f32 =
    ICON_WIDTH + NAME_WIDTH + KIND_WIDTH + WHERE_MIN_WIDTH + USED_BY_WIDTH + REMOVE_WIDTH + 5. * 8. + 2. * 6. + 2. * 8.;
/// A watched chip's width: its name and a value slot, whatever the value.
const WATCHED_CHIP_WIDTH: f32 = 150.;

/// The test points of the document, one row each, drawn only for the rows
/// in view, so a thousand points cost what a dozen do.
struct TestPointList {
    graph: WeakEntity<SystemGraphView>,
    points: Rc<[TestPointRow]>,
    /// The model of each instrument a point lists, for its channels.
    models: Rc<std::collections::HashMap<String, String>>,
    label: Entity<InputState>,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl TestPointList {
    fn new(graph: Option<&Entity<SystemGraphView>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let label = cx.new(|cx| InputState::new(window, cx).placeholder("Add label…"));
        let mut subscriptions = vec![cx.subscribe_in(&label, window, |list, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                list.add_label(window, cx);
            }
        })];
        if let Some(graph) = graph {
            subscriptions.push(cx.observe(graph, |list, graph, cx| {
                let points = graph.read(cx).test_point_rows();
                if !Rc::ptr_eq(&points, &list.points) {
                    list.points = points;
                    list.models = models_of(&list.points);
                    cx.notify();
                }
            }));
        }
        let points: Rc<[TestPointRow]> = graph.map_or_else(|| Rc::from([]), |graph| graph.read(cx).test_point_rows());
        Self {
            models: models_of(&points),
            points,
            graph: graph.map_or_else(WeakEntity::new_invalid, Entity::downgrade),
            label,
            error: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn add_label(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.label.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        match self.graph.update(cx, |graph, cx| graph.add_label_test_point(text, cx)) {
            Ok(Ok(_)) => {
                self.error = None;
                self.label.update(cx, |input, cx| input.set_value("", window, cx));
            }
            Ok(Err(message)) => self.error = Some(message),
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn row(&self, point: &TestPointRow, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = point.id.clone();
        let token = selector_token(&point.id);
        let kind = PointKind::of(point);
        let label = kind == PointKind::Label;
        let channels = point
            .channels
            .iter()
            .map(|(instrument, channel)| {
                let model = self.models.get(instrument).cloned().unwrap_or_else(|| model_of(instrument));
                format!("{model} {channel}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let selector = format!("instruments-point-{token}");
        let hover = p.surface_hover;
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .when_some(point.stated_to_agent.clone(), |row, stated| row.tooltip(ui::Tooltip::text(stated)))
            .h(sp(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap(sp(8.))
            .px(sp(6.))
            .rounded(sp(3.))
            .text_size(sp(11.))
            .hover(move |el| el.bg(hover))
            .child(
                div()
                    .w(sp(ICON_WIDTH))
                    .flex_shrink_0()
                    .flex()
                    .justify_center()
                    .child(
                        Icon::default()
                            .path(kind.icon())
                            .xsmall()
                            .text_color(if label { p.text_faint } else { p.text }),
                    ),
            )
            .child(
                div()
                    .w(sp(NAME_WIDTH))
                    .flex_shrink_0()
                    .truncate()
                    .font_family(MONO_FONT)
                    .when(label, |name| name.italic().text_color(p.text_dim))
                    .child(point.label.clone()),
            )
            .child(
                div()
                    .w(sp(KIND_WIDTH))
                    .flex_shrink_0()
                    .text_color(p.text_dim)
                    .child(kind.name()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(sp(WHERE_MIN_WIDTH))
                    .truncate()
                    .text_color(if label { p.text_faint } else { p.text_dim })
                    .child(if label { "not in the graph".to_owned() } else { point.location.clone() }),
            )
            .child(
                text_slot(format!("instruments-point-{token}-used"), Some(channels).filter(|used| !used.is_empty()), p.text)
                    .w(sp(USED_BY_WIDTH))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .w(sp(REMOVE_WIDTH))
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .child(
                        Button::new(SharedString::from(format!("instruments-point-{token}-remove")))
                            .xsmall()
                            .ghost()
                            .label("Remove")
                            .on_click(cx.listener(move |list, _, _, cx| {
                                let op = TestPointOp::Remove { id: id.clone() };
                                list.error = match list.graph.update(cx, |graph, cx| graph.edit_test_points(op, cx)) {
                                    Ok(result) => result.err(),
                                    Err(error) => Some(error.to_string()),
                                };
                                cx.notify();
                            })),
                    ),
            )
    }
}

/// The model each instrument id in the points names.
fn models_of(points: &[TestPointRow]) -> Rc<std::collections::HashMap<String, String>> {
    Rc::new(
        points
            .iter()
            .flat_map(|point| point.channels.iter())
            .map(|(instrument, _)| (instrument.clone(), model_of(instrument)))
            .collect(),
    )
}

impl Render for TestPointList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let count = self.points.len();
        // The error slot takes the free space and the input gives way, so a
        // narrow panel keeps Add label in view and a message moves nothing.
        let header = div()
            .h(sp(30.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(sp(6.))
            .px(sp(8.))
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(sp(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("Test points ({count})")),
            )
            .child(
                text_slot("instruments-add-label-error".into(), self.error.clone(), p.err)
                    .flex_1()
                    .text_right()
                    .text_size(sp(11.)),
            )
            .child(
                div()
                    .id("instruments-add-label")
                    .debug_selector(|| "instruments-add-label".into())
                    .w(sp(200.))
                    .min_w(sp(80.))
                    .flex_shrink(1.)
                    .child(Input::new(&self.label).xsmall()),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("instruments-add-label-button")
                        .xsmall()
                        .outline()
                        .label("Add label")
                        .on_click(cx.listener(|list, _, window, cx| list.add_label(window, cx))),
                ),
            );
        let mut section = div()
            .id("instruments-points-section")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header);
        if count == 0 {
            section = section.child(
                div()
                    .px(sp(8.))
                    .whitespace_normal()
                    .text_size(sp(11.))
                    .text_color(p.text_dim)
                    .child("No test points yet. Right-click a pin or wire in System Graph and choose Add test point, or type a label here."),
            );
        } else {
            let column = |width: Option<f32>, title: &'static str| {
                div()
                    .flex_shrink_0()
                    .when_some(width, |cell, width| cell.w(sp(width)))
                    .when(width.is_none(), |cell| cell.flex_1().min_w(sp(WHERE_MIN_WIDTH)))
                    .child(title)
            };
            let list = cx.weak_entity();
            // Narrower than its columns, the grid scrolls sideways, so Remove stays reachable.
            section = section.child(
                div()
                    .id("instruments-points-grid")
                    .debug_selector(|| "instruments-points-grid".into())
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_x_scroll()
                    .child(
                        div()
                            .id("instruments-points-columns")
                            .debug_selector(|| "instruments-points-columns".into())
                            .h_full()
                            .w_full()
                            .min_w(sp(GRID_MIN_WIDTH))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .h(sp(18.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(sp(8.))
                                    .px(sp(14.))
                                    .text_size(sp(10.))
                                    .text_color(p.text_faint)
                                    .child(column(Some(ICON_WIDTH), ""))
                                    .child(column(Some(NAME_WIDTH), "Name"))
                                    .child(column(Some(KIND_WIDTH), "Kind"))
                                    .child(column(None, "Where"))
                                    .child(column(Some(USED_BY_WIDTH), "Used by"))
                                    .child(column(Some(REMOVE_WIDTH), "")),
                            )
                            .child(
                                uniform_list("instruments-points", count, move |range, _, cx| {
                                    list.update(cx, |list, cx| {
                                        let p = current_palette(cx);
                                        let points = list.points.clone();
                                        range
                                            .filter_map(|index| points.get(index))
                                            .map(|point| list.row(point, &p, cx))
                                            .collect::<Vec<_>>()
                                    })
                                    .unwrap_or_default()
                                })
                                .track_scroll(&self.scroll)
                                .flex_1()
                                .min_h_0()
                                .px(sp(8.)),
                            ),
                    ),
            );
        }
        section
    }
}

/// A remembered instrument the bench has not found this session, shown so
/// its tile keeps its channels and their test points.
/// A remembered channel the last discovery did not offer is kept as offline,
/// as `bkpt_system instruments` keeps it.
fn with_remembered(mut snapshot: BenchSnapshot, remembered: &[RememberedInstrument]) -> BenchSnapshot {
    for kept in remembered {
        if let Some(found) = snapshot.instruments.iter_mut().find(|instrument| instrument.id == kept.id) {
            let offered: Vec<String> = found.channels.iter().map(|channel| channel.id.clone()).collect();
            for missing in crate::system_graph::bench::merged_channels(&offered, &kept.channels).into_iter().skip(offered.len()) {
                found.channels.push(ChannelSnapshot {
                    id: missing,
                    quantities: Vec::new(),
                    latest_line: None,
                    failure: None,
                    offline: true,
                });
            }
            continue;
        }
        snapshot.instruments.push(InstrumentSnapshot {
            id: kept.id.clone(),
            label: kept.label.clone(),
            model: kept.model.clone(),
            manufacturer: crate::bench_runtime::manufacturer_from_id(&kept.id).unwrap_or_default(),
            serial: kept.serial.clone(),
            resource: String::new(),
            state: InstrumentState::NotDiscovered,
            watching: 0,
            channels: kept
                .channels
                .iter()
                .map(|channel| ChannelSnapshot {
                    id: channel.clone(),
                    quantities: Vec::new(),
                    latest_line: None,
                    failure: None,
                    offline: false,
                })
                .collect(),
        });
    }
    snapshot
}

/// An instrument as Instruments lists it, found on the bench or remembered
/// with the graph, with the channels its tile shows, as the overlay keeps it.
pub(crate) fn listed_instrument(
    devices: &[crate::bench_runtime::Device],
    remembered: &[RememberedInstrument],
    id: &str,
) -> Option<RememberedInstrument> {
    let kept = remembered.iter().find(|kept| kept.id == id);
    let Some(device) = devices.iter().find(|device| device.id == id) else {
        return kept.cloned();
    };
    let offered: Vec<String> = device.channels.iter().map(|channel| channel.id.clone()).collect();
    let saved = kept.map(|kept| kept.channels.as_slice()).unwrap_or_default();
    Some(RememberedInstrument {
        id: device.id.clone(),
        label: device.label.clone(),
        model: device.model.clone(),
        serial: device.serial.clone(),
        channels: crate::system_graph::bench::merged_channels(&offered, saved),
        rest: Default::default(),
    })
}

fn remembered_of(instrument: &InstrumentSnapshot) -> RememberedInstrument {
    RememberedInstrument {
        id: instrument.id.clone(),
        label: instrument.label.clone(),
        model: instrument.model.clone(),
        serial: instrument.serial.clone(),
        channels: instrument.channels.iter().map(|channel| channel.id.clone()).collect(),
        rest: Default::default(),
    }
}

/// A chip's text and tooltip in its three states: not chosen, chosen, and
/// watched, where a watch with no value says why instead of showing nothing.
fn chip_text(quantity: &QuantitySnapshot) -> (String, String) {
    if !quantity.watched {
        let tip = if quantity.selected {
            "Chosen: Start watches it, Read reads it. Click to leave it out."
        } else {
            "Click to choose it for Start and Read."
        };
        return (quantity.label.clone(), tip.to_owned());
    }
    if let Some(note) = &quantity.note {
        return (
            format!("● {} · unavailable", quantity.label),
            format!("Watching. The instrument gave no value: {note}"),
        );
    }
    match quantity.latest.as_ref().and_then(|latest| latest.value.map(|value| (value, &latest.unit))) {
        Some((value, unit)) => (
            format!("● {} {value} {unit}", quantity.label),
            "Watching. Click to stop this watch.".to_owned(),
        ),
        None => (
            format!("● {} · waiting", quantity.label),
            "Watching. No reading has arrived yet.".to_owned(),
        ),
    }
}

/// A chip's name and, while it is watched, its value slot: the value,
/// "unavailable" or "waiting".
fn chip_parts(quantity: &QuantitySnapshot) -> (String, Option<String>) {
    if !quantity.watched {
        return (quantity.label.clone(), None);
    }
    let name = format!("● {}", quantity.label);
    if quantity.note.is_some() {
        return (name, Some("unavailable".to_owned()));
    }
    match quantity.latest.as_ref().and_then(|latest| latest.value.map(|value| (value, &latest.unit))) {
        Some((value, unit)) => (name, Some(format!("{value} {unit}"))),
        None => (name, Some("waiting".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::{WATCH_INTERVALS, glyph, interval_label, short_serial};

    #[test]
    fn the_interval_choices_read_in_seconds() {
        let labels: Vec<String> = WATCH_INTERVALS.into_iter().map(interval_label).collect();
        assert_eq!(
            labels,
            [
                "Every 0.1 s",
                "Every 0.2 s",
                "Every 0.5 s",
                "Every 1 s",
                "Every 2 s",
                "Every 5 s",
                "Every 10 s",
                "Every 30 s"
            ]
        );
        assert_eq!(
            crate::bench_schedule::Watches::default().interval_milliseconds(),
            100
        );
    }

    #[test]
    fn a_chip_tells_chosen_watched_and_watched_without_a_value_apart() {
        use super::chip_text;
        use crate::bench_runtime::{LatestValue, QuantitySnapshot};
        let quantity = |selected: bool, watched: bool, note: Option<&str>, value: Option<f64>| QuantitySnapshot {
            id: "vpp".into(),
            label: "Vpp".into(),
            selected,
            watched,
            started_by: None,
            note: note.map(str::to_owned),
            latest: value.map(|value| LatestValue {
                value: Some(value),
                unit: "V".into(),
                observed_at: String::new(),
                age: None,
            }),
            period: None,
        };
        let idle = chip_text(&quantity(false, false, None, None));
        let chosen = chip_text(&quantity(true, false, None, None));
        assert_eq!(idle.0, chosen.0);
        assert_ne!(idle.1, chosen.1);
        assert_eq!(chip_text(&quantity(true, true, None, Some(0.128))).0, "● Vpp 0.128 V");
        assert_eq!(chip_text(&quantity(true, true, Some("no signal"), Some(0.128))).0, "● Vpp · unavailable");
        assert_eq!(chip_text(&quantity(true, true, None, None)).0, "● Vpp · waiting");
    }

    #[test]
    fn a_box_names_its_kind_and_the_end_of_its_serial() {
        assert_eq!(glyph("oscilloscope/Siglent/SDS3034X HD/SDS3HA0Q800623"), "∿");
        assert_eq!(glyph("multimeter/Keysight/34465A/MY1"), "Ω");
        assert_eq!(glyph("power_supply/Rigol/DP832/DP8"), "⎓");
        assert_eq!(glyph("dmm/Siglent%20Technologies/SDM3055/SDM35GBQ4R0653"), "Ω");
        assert_eq!(glyph("psu/Siglent%20Technologies/SPD3303X-E/SPD3XHBQ1R3227"), "⎓");
        assert_eq!(short_serial("SDS3HA0Q800623"), "800623");
        assert_eq!(short_serial("P1"), "P1");
    }

    #[test]
    fn selectors_name_things_by_id_and_duplicate_labels_say_where() {
        use super::{TestPointRow, model_of, point_name, selector_token};
        assert_eq!(
            selector_token("oscilloscope/Siglent%20Technologies/SDS3034X HD/SDS3HA0Q800623"),
            "oscilloscope-siglent-20technologies-sds3034x-hd-sds3ha0q800623"
        );
        assert_eq!(selector_token("tp-0a1b2c3d"), "tp-0a1b2c3d");
        let row = |id: &str, label: &str, location: &str| TestPointRow {
            id: id.into(),
            label: label.into(),
            location: location.into(),
            place: None,
            physical: true,
            channels: Vec::new(),
            stated_to_agent: None,
        };
        let points = [
            row("tp-1", "PA1", "Board A › U3 · PA1"),
            row("tp-2", "PA1", "Board B › U3 · PA1"),
            row("tp-3", "VBAT", "net VBAT"),
        ];
        assert_eq!(point_name(&points[0], &points), "PA1 (Board A › U3 · PA1)");
        assert_eq!(point_name(&points[1], &points), "PA1 (Board B › U3 · PA1)");
        assert_eq!(point_name(&points[2], &points), "VBAT");
        assert_eq!(model_of("oscilloscope/Siglent%20Technologies/SDS3034X%20HD/S1"), "SDS3034X HD");
        assert_eq!(model_of("scope"), "scope");
    }

    #[test]
    fn a_remembered_channel_the_bench_no_longer_offers_stays_as_offline() {
        use super::with_remembered;
        use crate::bench_runtime::{BenchSnapshot, ChannelSnapshot, InstrumentSnapshot, InstrumentState};
        use crate::system_graph::view_file::RememberedInstrument;
        let found = InstrumentSnapshot {
            id: "scope".into(),
            label: "Scope".into(),
            model: "SDS".into(),
            manufacturer: String::new(),
            serial: "S1".into(),
            resource: "tcp".into(),
            state: InstrumentState::Identified,
            watching: 0,
            channels: vec![ChannelSnapshot { id: "CH1".into(), quantities: Vec::new(), latest_line: None, failure: None, offline: false }],
        };
        let snapshot = BenchSnapshot {
            instruments: vec![found],
            status: String::new(),
            watching: None,
            manual_busy: false,
            interval_milliseconds: 500,
            charted: Vec::new(),
        };
        let kept = RememberedInstrument {
            id: "scope".into(),
            label: "Scope".into(),
            model: "SDS".into(),
            serial: "S1".into(),
            channels: vec!["CH1".into(), "CH2".into()],
            rest: Default::default(),
        };
        let merged = with_remembered(snapshot, &[kept]);
        let channels: Vec<(&str, bool)> = merged.instruments[0]
            .channels
            .iter()
            .map(|channel| (channel.id.as_str(), channel.offline))
            .collect();
        assert_eq!(channels, [("CH1", false), ("CH2", true)]);
    }

    #[test]
    fn a_row_names_its_kind_from_its_place() {
        use super::{PointKind, TestPointRow};
        let row = |place: Option<serde_json::Value>, physical: bool| TestPointRow {
            id: "tp-1".into(),
            label: "DSHOT1".into(),
            location: "Flight controller › U3 · PA1".into(),
            place: place.map(|place| serde_json::from_value(place).expect("a place")),
            physical,
            channels: Vec::new(),
            stated_to_agent: None,
        };
        let pin = row(Some(serde_json::json!({"occurrence": "U3", "contact": "PA1"})), true);
        let net = row(Some(serde_json::json!({"occurrence": "U3", "contact": "VBAT", "net": true})), false);
        let label = row(None, false);
        assert_eq!(PointKind::of(&pin), PointKind::Pin);
        assert_eq!(PointKind::of(&net), PointKind::Net);
        assert_eq!(PointKind::of(&label), PointKind::Label);
        let names: Vec<&str> = [PointKind::Pin, PointKind::Net, PointKind::Label].map(PointKind::name).to_vec();
        assert_eq!(names, ["Pin", "Net", "Label"]);
        let icons = [PointKind::Pin, PointKind::Net, PointKind::Label].map(PointKind::icon);
        assert_eq!(icons, ["icons/crosshair.svg", "icons/link.svg", "icons/pencil.svg"]);
    }

    #[test]
    fn colliding_selector_tokens_get_distinct_element_ids() {
        use super::selector_tokens;
        let ids = ["scope/Siglent/SDS/SN-A", "scope/Siglent/SDS/SN_A", "dmm/Siglent/SDM/M1"];
        let tokens = selector_tokens(ids.into_iter());
        assert_eq!(tokens["dmm/Siglent/SDM/M1"], "dmm-siglent-sdm-m1", "an unambiguous token is unchanged");
        assert_eq!(tokens["scope/Siglent/SDS/SN-A"], "scope-siglent-sds-sn-a");
        assert_eq!(tokens["scope/Siglent/SDS/SN_A"], "scope-siglent-sds-sn-a-2");
        let again = selector_tokens(ids.into_iter().rev());
        assert_eq!(again, tokens, "the same ids give the same tokens in any order");
    }

    #[test]
    fn release_needs_a_found_instrument_and_close_names_the_front_tab() {
        use super::{close_tip, releasable};
        use crate::bench_runtime::{InstrumentSnapshot, InstrumentState};
        let instrument = |state: InstrumentState, resource: &str| InstrumentSnapshot {
            id: "scope".into(),
            label: "Scope".into(),
            model: "SDS".into(),
            manufacturer: String::new(),
            serial: "S1".into(),
            resource: resource.into(),
            state,
            watching: 0,
            channels: Vec::new(),
        };
        assert!(releasable(Some(&instrument(InstrumentState::Identified, "tcp"))));
        assert!(!releasable(Some(&instrument(InstrumentState::NotDiscovered, ""))));
        assert!(!releasable(Some(&instrument(InstrumentState::Identified, ""))));
        assert!(!releasable(None), "a tile whose instrument is not on the bench");
        assert_eq!(close_tip(true, "SDM3055"), "Close SDM3055; its watches keep running");
        assert_eq!(close_tip(false, "SDM3055"), "Close this tile; its watches keep running");
    }

    #[test]
    fn a_saved_file_with_too_many_channels_or_a_repeated_quantity_is_refused() {
        use super::{Chosen, SavedInstruments};
        use crate::bench_runtime::CHOSEN_LIMIT;
        use va_gpui_kit::saved_layout::SavedLayout;
        let saved = |chosen: Chosen| SavedInstruments {
            version: 1,
            tiles: SavedLayout { version: 1, root: None },
            list_ratio: 0.3,
            interval_milliseconds: 100,
            chosen,
        };
        let mut chosen = Chosen::new();
        for index in 0..CHOSEN_LIMIT {
            chosen.entry(format!("instrument-{}", index % 2)).or_default().insert(format!("CH{index}"), vec!["vpp".into()]);
        }
        assert!(saved(chosen.clone()).validate().is_ok());
        chosen.entry("instrument-0".into()).or_default().insert("one more".into(), Vec::new());
        assert!(saved(chosen).validate().is_err(), "the limit counts channels over every instrument");
        let mut repeated = Chosen::new();
        repeated.entry("scope".into()).or_default().insert("CH1".into(), vec!["vpp".into(), "vpp".into()]);
        assert!(saved(repeated).validate().is_err());
    }

    /// An Instruments panel on a bench with no engine and no graph
    /// document, in a window of its own.
    #[cfg(feature = "automation")]
    mod panel {
        use super::super::{
            InstrumentTile, InstrumentsPreferences, InstrumentsView, Shown, TestPointList, box_look, selector_token,
        };
        use crate::bench_runtime::{
            BenchRuntime, BenchSnapshot, ChannelSnapshot, InstrumentSnapshot, InstrumentState, LatestValue,
            QuantitySnapshot,
        };
        use crate::system_graph::test_points::TestPointRow;
        use gpui::{
            AppContext as _, Bounds, Entity, MouseButton, Pixels, TestAppContext, VisualTestContext, WeakEntity,
            point, px, size,
        };
        use std::{cell::RefCell, rc::Rc, time::Duration};
        use va_gpui_kit::{
            layout::{LayoutNode, SplitAxis},
            theme::{Palette, ThemeKind},
            tiling::{DragSource, DropTarget},
        };

        pub(super) const SCOPE: &str = "oscilloscope/Siglent%20Technologies/SDS3034X%20HD/SDS3HA0Q800623";
        pub(super) const METER: &str = "dmm/Siglent%20Technologies/SDM3055/SDM35GBQ4R0653";
        const SUPPLY: &str = "psu/Siglent%20Technologies/SPD3303X-E/SPD3XHBQ1R3227";

        pub(super) fn quantity(id: &str, watched: bool, period: Option<f64>) -> QuantitySnapshot {
            QuantitySnapshot {
                id: id.into(),
                label: id.to_uppercase(),
                selected: true,
                watched,
                started_by: None,
                note: None,
                latest: watched.then(|| LatestValue {
                    value: Some(0.0155),
                    unit: "V".into(),
                    observed_at: String::new(),
                    age: None,
                }),
                period: period.map(Duration::from_secs_f64),
            }
        }

        pub(super) fn instrument(id: &str, state: InstrumentState, quantities: Vec<QuantitySnapshot>) -> InstrumentSnapshot {
            InstrumentSnapshot {
                id: id.into(),
                label: id.into(),
                model: crate::bench_runtime::model_from_id(id).unwrap_or_default(),
                manufacturer: "Siglent Technologies".into(),
                serial: id.rsplit('/').next().unwrap_or_default().into(),
                resource: "tcp".into(),
                watching: quantities.iter().filter(|quantity| quantity.watched).count(),
                state,
                channels: vec![ChannelSnapshot {
                    id: "CH1".into(),
                    quantities,
                    latest_line: None,
                    failure: None,
                    offline: false,
                }],
            }
        }

        pub(super) fn snapshot(instruments: Vec<InstrumentSnapshot>) -> BenchSnapshot {
            BenchSnapshot {
                instruments,
                status: String::new(),
                watching: None,
                manual_busy: false,
                interval_milliseconds: 100,
                charted: Vec::new(),
            }
        }

        pub(super) fn bench(cx: &mut TestAppContext) -> Entity<BenchRuntime> {
            cx.new(|cx| BenchRuntime::new(Rc::new(RefCell::new(Vec::new())), cx))
        }

        /// An arrangement saved nowhere, keeping `bench` in step.
        pub(super) fn unsaved(bench: &Entity<BenchRuntime>, cx: &mut TestAppContext) -> Entity<InstrumentsPreferences> {
            let preferences = cx.new(|_| InstrumentsPreferences::unsaved());
            preferences.update(cx, |preferences, cx| preferences.attach(bench, cx));
            preferences
        }

        /// Runs until the writer thread's outcome reached the owner.
        fn wait_for(cx: &mut TestAppContext, preferences: &Entity<InstrumentsPreferences>, done: impl Fn(&InstrumentsPreferences) -> bool) {
            for _ in 0..400 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
                if preferences.read_with(cx, |preferences, _| done(preferences)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the writer never reported");
        }

        pub(super) struct Panel {
            pub(super) view: Entity<InstrumentsView>,
            pub(super) preferences: Entity<InstrumentsPreferences>,
            pub(super) visual: VisualTestContext,
        }

        impl Panel {
            pub(super) fn open(cx: &mut TestAppContext, preferences: Option<Entity<InstrumentsPreferences>>) -> Self {
                Self::open_at(cx, preferences, size(px(1400.), px(900.)))
            }

            pub(super) fn open_at(
                cx: &mut TestAppContext,
                preferences: Option<Entity<InstrumentsPreferences>>,
                window_size: gpui::Size<Pixels>,
            ) -> Self {
                cx.update(gpui_component::init);
                let bench = bench(cx);
                let preferences = preferences.unwrap_or_else(|| unsaved(&bench, cx));
                let made: Rc<RefCell<Option<Entity<InstrumentsView>>>> = Rc::default();
                let window = cx.add_window({
                    let (made, preferences) = (made.clone(), preferences.clone());
                    move |window, cx| {
                        let view = cx.new(|cx| {
                            let list = cx.new(|cx| TestPointList::new(None, window, cx));
                            let snapshot = Rc::new(bench.read(cx).snapshot());
                            InstrumentsView {
                                _preferences_changes: InstrumentsView::observe_preferences(&preferences, cx),
                                _subscriptions: Vec::new(),
                                bench,
                                graph: WeakEntity::new_invalid(),
                                preferences,
                                snapshot,
                                remembered: Vec::new(),
                                tokens: Rc::default(),
                                tokens_for: Rc::default(),
                                typing: None,
                                error: None,
                                dragging: false,
                                tab_strips: Default::default(),
                                list,
                                shown: Shown { points: Rc::from([]), confirmed: Default::default(), conflict: None },
                            }
                        });
                        *made.borrow_mut() = Some(view.clone());
                        gpui_component::Root::new(view, window, cx)
                    }
                });
                let visual = VisualTestContext::from_window(window.into(), cx);
                visual.simulate_resize(window_size);
                let view = made.borrow_mut().take().expect("the panel view");
                Self { view, preferences, visual }
            }

            pub(super) fn show(&mut self, snapshot: BenchSnapshot) {
                self.view.update(&mut self.visual, |view, cx| {
                    view.snapshot = Rc::new(snapshot);
                    view.retokenize(true, cx);
                    cx.notify();
                });
            }

            pub(super) fn click(&mut self, id: &str) {
                self.preferences
                    .update(&mut self.visual, |preferences, cx| preferences.click(id, cx));
            }

            pub(super) fn bounds(&mut self, selector: &str) -> Bounds<Pixels> {
                self.visual.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    window
                        .debug_element_bounds(selector)
                        .unwrap_or_else(|| panic!("{selector} is drawn"))
                })
            }

            pub(super) fn tile_of(&mut self, id: &str) -> u64 {
                self.preferences.update(&mut self.visual, |preferences, _| {
                    let tile = preferences.tile(id);
                    preferences.layout.find_tile_of(tile).expect("an open tile")
                })
            }

            /// Presses at `start`, moves far enough to start a drag, draws, and
            /// releases where `end` says, given the window as drawn mid-drag.
            pub(super) fn drag_to(
                &mut self,
                start: gpui::Point<Pixels>,
                end: impl FnOnce(&mut gpui::Window) -> gpui::Point<Pixels>,
            ) {
                let left = MouseButton::Left;
                self.visual.simulate_mouse_down(start, left, Default::default());
                self.visual
                    .simulate_mouse_move(start + point(px(12.), px(0.)), left, Default::default());
                let end = self.visual.update(|window, cx| {
                    window.draw(cx).clear(cx);
                    end(window)
                });
                self.visual.simulate_mouse_move(end, left, Default::default());
                self.visual.simulate_mouse_up(end, left, Default::default());
            }

            pub(super) fn drag(&mut self, start: gpui::Point<Pixels>, end: gpui::Point<Pixels>) {
                self.drag_to(start, |_| end);
            }
        }

        #[gpui::test]
        fn a_box_click_opens_a_column_fronts_a_hidden_tab_and_closes_the_shown_tile(cx: &mut TestAppContext) {
            let bench = bench(cx);
            let preferences = unsaved(&bench, cx);
            preferences.update(cx, |preferences, cx| {
                let (scope, meter) = (preferences.tile(SCOPE), preferences.tile(METER));
                preferences.click(SCOPE, cx);
                preferences.click(METER, cx);
                assert!(matches!(preferences.layout.root(), Some(LayoutNode::Split { axis: SplitAxis::Horizontal, children, weights })
                    if children.len() == 2 && weights == &[0.5, 0.5]));
                let target = preferences.layout.find_tile_of(scope).expect("the scope tile");
                preferences.rearrange(cx, |layout| DropTarget::Group.apply(layout, DragSource::Panel(meter), target));
                assert!(preferences.layout.is_active(meter));

                preferences.click(SCOPE, cx);
                assert_eq!(preferences.layout.tile_count(), 1, "fronting a tab moves nothing");
                assert!(preferences.layout.is_active(scope));

                preferences.click(SCOPE, cx);
                assert!(!preferences.layout.is_open(scope));
                assert_eq!(preferences.layout.open_panels(), [meter]);

                preferences.click(SCOPE, cx);
                assert_eq!(preferences.layout.open_panels(), [meter, scope]);
                assert!(matches!(preferences.layout.root(), Some(LayoutNode::Split { axis: SplitAxis::Horizontal, .. })));
            });
        }

        #[gpui::test]
        fn detaching_an_inactive_tab_keeps_the_front_instrument(cx: &mut TestAppContext) {
            let bench = bench(cx);
            let preferences = unsaved(&bench, cx);
            preferences.update(cx, |preferences, cx| {
                let (scope, meter, supply) = (preferences.tile(SCOPE), preferences.tile(METER), preferences.tile(SUPPLY));
                preferences.click(SCOPE, cx);
                preferences.click(METER, cx);
                preferences.click(SUPPLY, cx);
                let group = preferences.layout.find_tile_of(scope).expect("the scope tile");
                for item in [meter, supply] {
                    preferences.rearrange(cx, |layout| DropTarget::Group.apply(layout, DragSource::Panel(item), group));
                }
                preferences.rearrange(cx, |layout| layout.activate(group, 1));
                assert!(preferences.layout.is_active(meter));
                preferences.click(SCOPE, cx);
                preferences.click(METER, cx);
                assert!(preferences.layout.is_active(meter), "the front instrument stays in front");
                preferences.rearrange(cx, |layout| {
                    DropTarget::Split(va_gpui_kit::layout::DropEdge::Right).apply(layout, DragSource::Panel(scope), group)
                });
                assert!(preferences.layout.is_active(meter), "and when another tab is dragged out");
            });
        }

        #[gpui::test]
        fn the_arrangement_round_trips_by_instrument_id_and_keeps_undiscovered_tiles(cx: &mut TestAppContext) {
            let folder = tempfile::tempdir().expect("a settings folder");
            let path = folder.path().join("instruments-0123456789abcdef.json");
            let first = bench(cx);
            let before = cx.update(|cx| InstrumentsPreferences::for_file(path.clone(), cx));
            before.update(cx, |preferences, cx| {
                assert!(preferences.error().is_none());
                preferences.attach(&first, cx);
                preferences.click(SCOPE, cx);
                preferences.click(METER, cx);
                preferences.click(SUPPLY, cx);
                preferences.set_list_ratio(0.5, cx);
                preferences.save(cx);
            });
            first.update(cx, |bench, cx| bench.set_interval(200, cx));
            cx.run_until_parked();
            // Dropping the writer flushes the newest arrangement; dropping the
            // owner lets the next request read the file again.
            before.update(cx, |preferences, _| preferences.file = None);
            drop(before);
            cx.run_until_parked();

            let second = bench(cx);
            let after = cx.update(|cx| InstrumentsPreferences::for_file(path.clone(), cx));
            after.update(cx, |preferences, cx| {
                assert!(preferences.error().is_none(), "{:?}", preferences.error());
                let open: Vec<&str> = preferences
                    .layout
                    .open_panels()
                    .into_iter()
                    .filter_map(|tile| preferences.id(tile))
                    .collect();
                assert_eq!(open, [SCOPE, METER, SUPPLY]);
                assert_eq!(preferences.list_ratio, 0.5);
                preferences.attach(&second, cx);
            });
            assert_eq!(second.read_with(cx, |bench, _| bench.preferences().0), 200);

            let mut panel = Panel::open(cx, Some(after.clone()));
            panel.show(snapshot(vec![instrument(SCOPE, InstrumentState::Identified, vec![quantity("vrms", false, None)])]));
            panel.bounds(&format!("instruments-tile-body-{}", selector_token(SUPPLY)));
            assert_eq!(after.read_with(&panel.visual, |preferences, _| preferences.layout.tile_count()), 3);
        }

        #[gpui::test]
        fn one_owner_per_file_keeps_every_bench_in_step_and_a_rebind_moves_the_bench(cx: &mut TestAppContext) {
            let folder = tempfile::tempdir().expect("a settings folder");
            let (path_a, path_b) = (folder.path().join("instruments-a.json"), folder.path().join("instruments-b.json"));
            let (window_one, window_two) = (bench(cx), bench(cx));
            let first = cx.update(|cx| InstrumentsPreferences::for_file(path_a.clone(), cx));
            let second = cx.update(|cx| InstrumentsPreferences::for_file(path_a.clone(), cx));
            assert_eq!(first, second, "two windows on one folder share one owner");
            for bench in [&window_one, &window_two] {
                first.update(cx, |preferences, cx| preferences.attach(bench, cx));
            }
            window_one.update(cx, |bench, cx| bench.set_interval(2_000, cx));
            cx.run_until_parked();
            assert_eq!(window_two.read_with(cx, |bench, _| bench.preferences().0), 2_000, "the other window follows");

            let other = cx.update(|cx| InstrumentsPreferences::for_file(path_b.clone(), cx));
            assert_ne!(first, other);
            first.update(cx, |preferences, _| preferences.detach(window_one.entity_id()));
            other.update(cx, |preferences, cx| preferences.attach(&window_one, cx));
            window_one.update(cx, |bench, cx| bench.set_interval(5_000, cx));
            cx.run_until_parked();
            assert_eq!(window_two.read_with(cx, |bench, _| bench.preferences().0), 2_000, "the old file no longer hears it");
            assert_eq!(first.read_with(cx, |preferences, _| preferences.bench_preferences.as_ref().map(|saved| saved.0)), Some(2_000));
            assert_eq!(other.read_with(cx, |preferences, _| preferences.bench_preferences.as_ref().map(|saved| saved.0)), Some(5_000));
        }

        #[gpui::test]
        fn a_malformed_or_future_file_is_refused_and_preserved(cx: &mut TestAppContext) {
            let folder = tempfile::tempdir().expect("a settings folder");
            let future = serde_json::json!({
                "version": 2,
                "tiles": {"version": 1, "root": null},
                "list_ratio": 0.3,
                "interval_milliseconds": 100,
                "chosen": {}
            })
            .to_string();
            for (name, contents) in [("malformed.json", "{ not json".to_owned()), ("future.json", future)] {
                let path = folder.path().join(name);
                std::fs::write(&path, &contents).expect("a saved file");
                let bench = bench(cx);
                let preferences = cx.update(|cx| InstrumentsPreferences::for_file(path.clone(), cx));
                preferences.update(cx, |preferences, cx| {
                    preferences.attach(&bench, cx);
                    let error = preferences.error().cloned().unwrap_or_default();
                    assert!(error.contains("Saved file preserved"), "{name}: {error}");
                    preferences.click(SCOPE, cx);
                    preferences.set_list_ratio(0.6, cx);
                });
                bench.update(cx, |bench, cx| bench.set_interval(1_000, cx));
                cx.run_until_parked();
                assert_eq!(std::fs::read_to_string(&path).ok(), Some(contents), "{name} is left as it was");
            }
        }

        #[gpui::test]
        fn a_failed_write_is_reported_and_the_next_good_write_clears_it(cx: &mut TestAppContext) {
            let folder = tempfile::tempdir().expect("a settings folder");
            let settings = folder.path().join("settings");
            std::fs::create_dir_all(&settings).expect("a settings folder");
            let path = settings.join("instruments.json");
            let preferences = cx.update(|cx| InstrumentsPreferences::for_file(path.clone(), cx));
            std::fs::remove_dir_all(&settings).expect("the folder removed");
            std::fs::write(&settings, "a file where the folder was").expect("a blocking file");
            preferences.update(cx, |preferences, cx| preferences.click(SCOPE, cx));
            wait_for(cx, &preferences, |preferences| preferences.error().is_some());

            let mut panel = Panel::open(cx, Some(preferences.clone()));
            panel.view.update(&mut panel.visual, |view, cx| {
                let mut shown = (*view.snapshot).clone();
                shown.status = "Released SDM3055".into();
                view.snapshot = Rc::new(shown);
                cx.notify();
            });
            let mark = panel.bounds("instruments-preferences-error");
            assert!(panel.bounds("instruments-status-text").size.width > px(0.), "the bench status keeps its place");

            std::fs::remove_file(&settings).expect("the blocking file removed");
            std::fs::create_dir_all(&settings).expect("the folder back");
            preferences.update(&mut panel.visual, |preferences, cx| preferences.click(METER, cx));
            wait_for(&mut panel.visual, &preferences, |preferences| preferences.error().is_none());
            assert_eq!(panel.bounds("instruments-preferences-error"), mark, "the mark keeps its slot when empty");
        }

        #[gpui::test]
        fn measuring_open_and_idle_differ_without_changing_the_box_size(cx: &mut TestAppContext) {
            let palette = Palette::for_theme(ThemeKind::Dark);
            let idle = box_look(false, false, false, &palette);
            let open = box_look(true, false, false, &palette);
            let measuring = box_look(false, true, false, &palette);
            let both = box_look(true, true, false, &palette);
            let failing = box_look(false, false, true, &palette);
            for (one, other) in [(idle, open), (idle, measuring), (open, measuring), (open, both), (measuring, both), (idle, failing)] {
                assert_ne!(one, other);
            }
            assert_eq!(idle.dot, None);
            assert_eq!(measuring.dot, Some(palette.ok));
            assert_eq!(open.edge, palette.accent);

            let mut panel = Panel::open(cx, None);
            let selector = format!("instruments-box-{}", selector_token(SCOPE));
            let meter = instrument(METER, InstrumentState::Identified, vec![quantity("vrms", false, None)]);
            panel.show(snapshot(vec![
                instrument(SCOPE, InstrumentState::Identified, vec![quantity("vrms", false, None)]),
                meter.clone(),
            ]));
            let idle_bounds = panel.bounds(&selector);
            panel.click(SCOPE);
            assert_eq!(panel.bounds(&selector), idle_bounds, "open");
            let watched = vec![quantity("vrms", true, None), quantity("frequency", true, None)];
            panel.show(snapshot(vec![instrument(SCOPE, InstrumentState::Measuring, watched), meter.clone()]));
            assert_eq!(panel.bounds(&selector), idle_bounds, "open and measuring");
            panel.click(SCOPE);
            assert_eq!(panel.bounds(&selector), idle_bounds, "measuring");
            panel.show(snapshot(vec![
                instrument(SCOPE, InstrumentState::Failing("No answer".into()), vec![quantity("vrms", false, None)]),
                meter,
            ]));
            assert_eq!(panel.bounds(&selector), idle_bounds, "failing");
        }

        #[gpui::test]
        fn status_watching_behind_and_failure_never_move_the_list_or_the_tiles(cx: &mut TestAppContext) {
            let mut panel = Panel::open(cx, None);
            let token = selector_token(SCOPE);
            let row = format!("instruments-{token}-ch1");
            let quiet = snapshot(vec![instrument(
                SCOPE,
                InstrumentState::Identified,
                vec![quantity("vrms", false, None), quantity("frequency", false, None)],
            )]);
            panel.show(quiet.clone());
            panel.click(SCOPE);
            let watched = [
                "instruments-list".to_owned(),
                "instruments-tiles".to_owned(),
                "instruments-status".to_owned(),
                "instruments-watching".to_owned(),
                "instruments-preferences-error".to_owned(),
                "instruments-add-label".to_owned(),
                "instruments-add-label-button".to_owned(),
                format!("instruments-box-{token}"),
                format!("instruments-tile-{token}-close"),
                row.clone(),
                format!("{row}-chips"),
                format!("{row}-behind"),
                format!("{row}-reading"),
                format!("{row}-run"),
                format!("{row}-read"),
            ];
            let measure = |panel: &mut Panel| -> Vec<Bounds<Pixels>> {
                watched.iter().map(|selector| panel.bounds(selector)).collect()
            };
            let before = measure(&mut panel);

            let mut busy = snapshot(vec![instrument(
                SCOPE,
                InstrumentState::Measuring,
                vec![quantity("vrms", true, Some(0.13)), quantity("frequency", true, Some(0.1))],
            )]);
            busy.status = crate::bench_engine::NO_INSTRUMENT_SUPPORT.to_owned() + ". The next action tries again.";
            busy.watching = Some("Watching 2 · about 0.13 s each (0.1 s asked)".into());
            busy.instruments[0].channels[0].failure =
                Some("The instrument did not answer within 2 s. Check its cable and that no other program holds it. ".repeat(4));
            busy.charted = vec![("one".into(), "SDS3034X HD CH1 Vrms".into())];
            panel.show(busy.clone());
            panel.view.update(&mut panel.visual, |view, cx| {
                view.error = Some("Could not assign the test point".into());
                cx.notify();
            });
            let list = panel.view.read_with(&panel.visual, |view, _| view.list.clone());
            list.update(&mut panel.visual, |list, cx| {
                list.error = Some("A test point with this label exists".into());
                cx.notify();
            });
            panel.preferences.update(&mut panel.visual, |preferences, cx| {
                preferences.write_error = Some("Could not save layout".into());
                cx.notify();
            });
            assert_eq!(measure(&mut panel), before, "every message shown");
            let behind = format!("{row}-behind");
            assert_eq!(panel.bounds(&behind).size, size(va_gpui_kit::theme::sp(16.), va_gpui_kit::theme::sp(16.)));

            let mut read = quiet.clone();
            read.instruments[0].channels[0].latest_line = Some("CH1 vrms: 0.0155 V · DSHOT1 · 13:22:51".into());
            panel.show(read);
            assert_eq!(measure(&mut panel), before, "the last reading");

            panel.view.update(&mut panel.visual, |view, cx| {
                view.shown.conflict = Some("The test points file changed on disk while edits here were not saved.".into());
                cx.notify();
            });
            assert_eq!(measure(&mut panel), before, "the conflict with its buttons");
            let buttons = |panel: &mut Panel| [panel.bounds("instruments-view-reload"), panel.bounds("instruments-view-overwrite")];
            let conflict_buttons = buttons(&mut panel);
            for watching in ["Watching 2 · about 0.13 s each (0.1 s asked)", "Watching 12 · about 0.125 s each (0.1 s asked)"] {
                let mut shown = busy.clone();
                shown.watching = Some(watching.into());
                panel.show(shown);
                assert_eq!(buttons(&mut panel), conflict_buttons, "Reload and Overwrite stay with {watching}");
            }

            panel.view.update(&mut panel.visual, |view, cx| {
                view.shown.conflict = None;
                view.error = None;
                cx.notify();
            });
            list.update(&mut panel.visual, |list, cx| {
                list.error = None;
                cx.notify();
            });
            panel.preferences.update(&mut panel.visual, |preferences, cx| {
                preferences.write_error = None;
                cx.notify();
            });
            panel.show(quiet);
            assert_eq!(measure(&mut panel), before, "every message gone");
        }

        #[gpui::test]
        fn starting_a_watch_plotting_and_a_new_interval_never_rewrap_the_boxes(cx: &mut TestAppContext) {
            // Narrow enough that the boxes share their row with the controls block.
            let mut panel = Panel::open_at(cx, None, size(px(1000.), px(800.)));
            let idle = |state: InstrumentState, quantities: Vec<QuantitySnapshot>| {
                vec![
                    instrument(SCOPE, state, quantities),
                    instrument(METER, InstrumentState::Identified, vec![quantity("vrms", false, None)]),
                    instrument(SUPPLY, InstrumentState::Identified, vec![quantity("voltage", false, None)]),
                ]
            };
            panel.show(snapshot(idle(InstrumentState::Identified, vec![quantity("vrms", false, None)])));
            panel.click(SCOPE);
            let mut watched = vec!["instruments-list".to_owned(), "instruments-tiles".to_owned(), "instruments-controls".to_owned()];
            watched.extend([SCOPE, METER, SUPPLY].map(|id| format!("instruments-box-{}", selector_token(id))));
            let measure = |panel: &mut Panel| -> Vec<Bounds<Pixels>> {
                watched.iter().map(|selector| panel.bounds(selector)).collect()
            };
            let before = measure(&mut panel);
            let watching = || idle(InstrumentState::Measuring, vec![quantity("vrms", true, None)]);
            let mut step = snapshot(watching());
            step.watching = Some("Watching 1 · every 0.1 s".into());
            panel.show(step.clone());
            assert_eq!(measure(&mut panel), before, "a watch started");
            step.charted = vec![("one".into(), "Vrms".into())];
            panel.show(step.clone());
            assert_eq!(measure(&mut panel), before, "the first series plotted");
            step.charted = (0..9).map(|index| (format!("key-{index}"), format!("series {index}"))).collect();
            panel.show(step.clone());
            let nine = measure(&mut panel);
            step.charted.push(("key-9".into(), "series 9".into()));
            panel.show(step.clone());
            assert_eq!(measure(&mut panel), nine, "nine series to ten");
            assert_eq!(nine, before);
            step.interval_milliseconds = 10_000;
            panel.show(step);
            assert_eq!(measure(&mut panel), before, "Every 0.1 s to Every 10 s");
        }

        #[gpui::test]
        fn a_chip_keeps_its_place_while_readings_arrive_and_nothing_is_clipped(cx: &mut TestAppContext) {
            let mut panel = Panel::open_at(cx, None, size(px(460.), px(800.)));
            let token = selector_token(SCOPE);
            let row = format!("instruments-{token}-ch1");
            let reading = |vrms: Option<f64>, frequency_note: Option<&str>| {
                let mut vrms_quantity = quantity("vrms", true, None);
                vrms_quantity.latest = vrms.map(|value| LatestValue { value: Some(value), unit: "V".into(), observed_at: String::new(), age: None });
                let mut frequency = quantity("frequency", true, None);
                frequency.note = frequency_note.map(str::to_owned);
                let mut vpp = quantity("vpp", false, None);
                vpp.selected = false;
                snapshot(vec![instrument(SCOPE, InstrumentState::Measuring, vec![vrms_quantity, frequency, vpp, quantity("period", false, None)])])
            };
            panel.show(reading(None, None));
            panel.click(SCOPE);
            let chips: Vec<String> = (0..4).map(|index| format!("{row}-quantity-{index}")).collect();
            let measure = |panel: &mut Panel| -> Vec<Bounds<Pixels>> {
                chips.iter().map(|selector| panel.bounds(selector)).collect()
            };
            let waiting = measure(&mut panel);
            for (vrms, note) in [(Some(0.0155), None), (Some(12345.6789), Some("no signal")), (Some(-0.000001), None)] {
                panel.show(reading(vrms, note));
                assert_eq!(measure(&mut panel), waiting, "{vrms:?} {note:?}");
            }
            let area = panel.bounds(&format!("{row}-chips"));
            let run = panel.bounds(&format!("{row}-run"));
            for chip in &waiting {
                assert!(chip.right() <= area.right() && chip.right() <= run.left(), "a chip is cut off: {chip:?}");
            }
            assert!(waiting.iter().any(|chip| chip.top() > waiting[0].top()), "the chips wrapped in the narrow tile");
        }

        #[gpui::test]
        fn a_narrow_panel_keeps_add_label_in_view_and_scrolls_the_grid(cx: &mut TestAppContext) {
            let mut panel = Panel::open_at(cx, None, size(px(520.), px(800.)));
            let list = panel.view.read_with(&panel.visual, |view, _| view.list.clone());
            list.update(&mut panel.visual, |list, cx| {
                list.points = Rc::from([TestPointRow {
                    id: "tp-1".into(),
                    label: "DSHOT1".into(),
                    location: "label only".into(),
                    place: None,
                    physical: false,
                    channels: vec![(SCOPE.into(), "CH1".into())],
                    stated_to_agent: None,
                }]);
                cx.notify();
            });
            let window = panel.bounds("instruments-panel");
            let button = panel.bounds("instruments-add-label-button");
            assert!(button.right() <= window.right(), "{button:?} in {window:?}");
            let grid = panel.bounds("instruments-points-grid");
            let columns = panel.bounds("instruments-points-columns");
            assert!(columns.size.width > grid.size.width, "the grid is wider than the panel and scrolls");
            panel.bounds("instruments-point-tp-1-remove");
        }

        #[gpui::test]
        fn dragging_a_tile_grip_onto_another_tile_tabs_them_and_onto_its_edge_splits(cx: &mut TestAppContext) {
            let mut panel = Panel::open(cx, None);
            panel.show(snapshot(vec![
                instrument(SCOPE, InstrumentState::Identified, vec![quantity("vrms", false, None)]),
                instrument(METER, InstrumentState::Identified, vec![quantity("vrms", false, None)]),
            ]));
            panel.click(SCOPE);
            panel.click(METER);
            let (scope_tile, meter_tile) = (panel.tile_of(SCOPE), panel.tile_of(METER));
            panel.bounds("instruments-tiles-split-[]");
            let start = panel.bounds(&format!("instruments-tile-grip-{scope_tile}")).center();
            let drop = format!("instruments-tiles-drop-{meter_tile}");
            panel.drag_to(start, |window| {
                window.debug_element_bounds(&drop).expect("the drop overlay is drawn while dragging").center()
            });
            panel.preferences.read_with(&panel.visual, |preferences, _| {
                assert_eq!(preferences.layout.tile_count(), 1);
                let items: Vec<&str> = preferences
                    .layout
                    .tile_items(meter_tile)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|tile| preferences.id(tile))
                    .collect();
                assert_eq!(items, [METER, SCOPE]);
            });
            assert!(!panel.view.read_with(&panel.visual, |view, _| view.dragging));

            let start = panel.bounds(&format!("instruments-tile-tab-{}", selector_token(SCOPE))).center();
            let body = panel.bounds(&format!("instruments-tile-body-{}", selector_token(SCOPE)));
            let end = point(body.right() - px(3.), body.center().y);
            panel.drag(start, end);
            panel.preferences.read_with(&panel.visual, |preferences, _| {
                assert_eq!(preferences.layout.tile_count(), 2);
                let scope = preferences.ids.iter().position(|id| id == SCOPE).map(|index| InstrumentTile(index as u64));
                assert_eq!(preferences.layout.open_panels().last().copied(), scope);
                assert!(matches!(preferences.layout.root(), Some(LayoutNode::Split { axis: SplitAxis::Horizontal, .. })));
            });
        }

        #[gpui::test]
        fn dragging_the_list_divider_changes_the_list_height_within_limits(cx: &mut TestAppContext) {
            let mut panel = Panel::open(cx, None);
            let body = panel.bounds("instruments-body");
            let ratio_of = |panel: &mut Panel| {
                let list = panel.bounds("instruments-list");
                f32::from(list.size.height) / f32::from(body.size.height)
            };
            assert!((ratio_of(&mut panel) - super::super::DEFAULT_LIST_RATIO).abs() < 0.01);
            for (target, expected) in [(0.5, 0.5), (0.98, 0.7), (0.02, 0.1)] {
                let start = panel.bounds("instruments-list-divider").center();
                let end = point(start.x, body.origin.y + body.size.height * target);
                panel.drag(start, end);
                let saved = panel.preferences.read_with(&panel.visual, |preferences, _| preferences.list_ratio);
                assert!((saved - expected).abs() < 0.01, "{target}: {saved}");
                assert!((ratio_of(&mut panel) - expected).abs() < 0.01, "{target}");
            }
        }

        #[gpui::test]
        fn dragging_a_divider_saves_once_after_the_drag(cx: &mut TestAppContext) {
            let folder = tempfile::tempdir().expect("a settings folder");
            let path = folder.path().join("instruments.json");
            let preferences = cx.update(|cx| InstrumentsPreferences::for_file(path.clone(), cx));
            let mut panel = Panel::open(cx, Some(preferences.clone()));
            panel.show(snapshot(vec![
                instrument(SCOPE, InstrumentState::Identified, vec![quantity("vrms", false, None)]),
                instrument(METER, InstrumentState::Identified, vec![quantity("vrms", false, None)]),
            ]));
            panel.click(SCOPE);
            panel.click(METER);
            let tiles = panel.bounds("instruments-tiles");
            let start = panel.bounds("instruments-tiles-handle-[]-0").center();
            let left = MouseButton::Left;
            panel.visual.simulate_mouse_down(start, left, Default::default());
            for step in 1..=5 {
                let x = start.x - px(20. * step as f32);
                panel.visual.simulate_mouse_move(point(x, start.y), left, Default::default());
                panel.visual.update(|window, cx| window.draw(cx).clear(cx));
            }
            let held = panel.preferences.read_with(&panel.visual, |preferences, _| preferences.pending_save.is_some());
            assert!(held, "the geometry changed and the save waits for the drag to end");
            let end = point(tiles.origin.x + tiles.size.width * 0.3, start.y);
            panel.visual.simulate_mouse_move(end, left, Default::default());
            panel.visual.simulate_mouse_up(end, left, Default::default());
            panel.visual.executor().advance_clock(Duration::from_millis(300));
            panel.visual.run_until_parked();
            preferences.read_with(&panel.visual, |preferences, _| {
                assert!(preferences.pending_save.is_none(), "saved once the drag ended");
                assert!(matches!(preferences.layout.root(), Some(LayoutNode::Split { weights, .. })
                    if (weights[0] - 0.3).abs() < 0.02));
            });
            preferences.update(&mut panel.visual, |preferences, _| preferences.file = None);
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).expect("the saved file")).expect("JSON");
            let weight = saved["tiles"]["root"]["weights"][0].as_f64().unwrap_or_default();
            assert!((weight - 0.3).abs() < 0.02, "the final ratio is saved: {weight}");
        }
    }
}
