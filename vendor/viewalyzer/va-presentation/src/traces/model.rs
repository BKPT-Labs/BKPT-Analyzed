// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
// Shared chart series, layout state, and drag payloads.
pub const CONTROL_BAR_H: f32 = 24.0;
pub const TIME_AXIS_H: f32 = 22.0;
pub const Y_AXIS_W: f32 = 52.0;
pub const TIME_STRIP_H: f32 = 14.0;
pub const MARKER_STRIP_H: f32 = 18.0;
pub(super) const DIVIDER: f32 = 3.0;
pub const STRIP_COLORS: [u32; 8] = [
    0x4E80C9, 0x58B97A, 0xE4A33B, 0xB57BD9, 0x3FB8C4, 0xD97B8A, 0x9BC53D, 0xE07B39,
];

pub fn signal_window_key(view:(Ns,Ns),version:(usize,u64),travel:i128)->(Ns,Ns,(usize,u64),i128){
    (view.0,view.1,version,travel)
}
pub fn keep_pending_ring(held:(Ns,Ns),incoming:(Ns,Ns),view:(Ns,Ns))->bool{
    let covered=|range:(Ns,Ns)|(range.1.min(view.1) as i128-range.0.max(view.0) as i128).max(0);
    covered(held)>covered(incoming)
}

/// One trace as the charts see it.
#[derive(Clone)]
pub struct TraceSeries<S> {
    pub id: i64,
    pub name: String,
    /// Channel namespace from the store actor ("poll" = debug-port sampled,
    /// "derived" = domain-materialized, "user_trace"/"external"/... others).
    pub ns: String,
    pub color: Rgba,
    pub samples: SampleRing,
    pub last: f64,
    pub count: u64,
    /// Firmware display hint (graph, bar, counter, ...).
    pub display: String,
    /// Unit suffix from a Trace Domain descriptor ("" when unclaimed).
    pub unit: String,
    /// Domain badge shown in the chart chip: the claiming descriptor's
    /// display name, an external import's source tag, or "" for core VA.
    pub domain: String,
    /// Waveform-native backing (full-rate imports): the ring is then a
    /// per-window envelope refreshed from the store, not raw samples.
    pub signal: Option<S>,
    /// Level-bar scale from the claiming descriptor: (min, max, warn).
    pub range: Option<(f64, f64, Option<f64>)>,
    /// Enum value names: user's per-channel setting, else the claiming
    /// descriptor's `names` map. Shown instead of numbers when present.
    pub enum_names: Option<Rc<HashMap<i64, String>>>,
    /// Draw as step by default (descriptor hint for sampled values).
    pub step_default: bool,
}

/// "0=CLOSED,1=LISTEN" (user settings) into a value-name map.
pub fn parse_enum_map(s: &str) -> Option<Rc<HashMap<i64, String>>> {
    let mut m = HashMap::new();
    for part in s.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            if let Ok(k) = k.trim().parse::<i64>() {
                let v = v.trim();
                if !v.is_empty() {
                    m.insert(k, v.to_string());
                }
            }
        }
    }
    (!m.is_empty()).then(|| Rc::new(m))
}

/// The chart tree has one revision for scoped snapshots used by virtual rows.
/// All native layout operations remain available through the underlying tree.
pub struct TraceLayout {
    pub(super) tree: Layout<i64>,
    pub(super) revision: u64,
    pub(super) uniform: std::cell::Cell<Option<bool>>,
}

impl Default for TraceLayout {
    fn default() -> Self {
        Self {
            tree: Layout::empty(),
            revision: 0,
            uniform: Default::default(),
        }
    }
}

impl std::ops::Deref for TraceLayout {
    type Target = Layout<i64>;
    fn deref(&self) -> &Self::Target {
        &self.tree
    }
}

impl std::ops::DerefMut for TraceLayout {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.revision = self.revision.wrapping_add(1);
        self.uniform.set(None);
        &mut self.tree
    }
}

impl TraceLayout {
    pub(super) fn uniform_rows(&self) -> Option<&[LayoutNode<i64>]> {
        let Some(LayoutNode::Split {
            axis: SplitAxis::Vertical,
            weights,
            children,
        }) = &self.root
        else {
            return None;
        };
        let uniform = self.uniform.get().unwrap_or_else(|| {
            let equal = weights
                .windows(2)
                .all(|pair| (pair[0] - pair[1]).abs() < 1e-6);
            self.uniform.set(Some(equal));
            equal
        });
        uniform.then_some(children)
    }
}

#[cfg(test)]
mod virtual_layout_tests {
    use super::TraceLayout;

    #[test]
    fn moving_a_divider_invalidates_a_cached_uniform_layout() {
        let mut layout = TraceLayout::default();
        for actor in 1..=4 {
            layout.append_bottom(actor);
        }
        assert_eq!(layout.uniform_rows().unwrap().len(), 4);
        let revision = layout.revision;
        layout.set_ratio(&vec![], 0, 0.33);
        assert_ne!(layout.revision, revision);
        assert!(layout.uniform_rows().is_none());
    }
}

#[derive(Clone)]
pub(super) struct EnumClick {
    pub(super) tile: u64,
    pub(super) actor: i64,
    pub(super) generation: usize,
    pub(super) revision: u64,
    pub(super) source: Option<(usize, u64)>,
    pub(super) time: Ns,
    pub(super) position: (f32, f32),
    pub(super) window: AnyWindowHandle,
}

/// Per-view UI state (which charts, how tiled, collapsed, hidden ...).
pub struct TraceViewState {
    pub(super) pending_enum: Option<EnumClick>,
    pub layout: TraceLayout,
    pub(super) series_index: Rc<HashMap<i64, usize>>,
    pub known: Vec<i64>,
    /// Stable identity of channels from the preceding recording. A new
    /// generation may reuse the user's layout when the same firmware starts
    /// producing the same channel ids/names again.
    pub signatures: HashMap<i64, (String, String)>,
    pub hidden: Vec<i64>,
    /// Traces drawn as steps (hold value); default is straight anti-aliased lines.
    /// Explicit user interpolation choices; absent = the series default.
    pub step: HashMap<i64, bool>,
    /// Manual Y range per tile (None = auto-fit the visible window).
    pub y_manual: HashMap<u64, (f64, f64)>,
    /// Chart type per tile (None = the first trace's firmware display hint).
    pub types: HashMap<u64, ChartType>,
    /// Per-trace render-style override inside a tile (mixed overlays:
    /// line / dots / stems / ghost counter over the tile's base type).
    pub type_series: HashMap<(u64, i64), ChartType>,
    /// Tile whose type menu is open.
    pub type_menu: Option<u64>,
    /// Tile whose enum name-map editor popover is open.
    pub enum_editor: Option<u64>,
    /// Double-click rename on an enum segment: (tile, value, local x, local y).
    pub enum_rename: Option<(u64, i64, f32, f32)>,
    pub enum_rename_input: Option<Entity<crate::widgets::text_input::TextInput>>,
    /// Cached editor inputs per tile (created on first open).
    pub enum_inputs: HashMap<u64, Entity<crate::widgets::text_input::TextInput>>,
    /// Tiles with the statistics side panel open.
    pub stats_open: HashSet<u64>,
    /// Statistic reference lines drawn in the plot, per tile (bit set: Last, Min, Max, Mean, RMS).
    pub stat_lines: HashMap<u64, u8>,
    /// Tiles in normalized mode: each trace fits the height on its own range.
    pub normalized: HashSet<u64>,
    /// Selected trace pill per tile: the Y axis follows and edits that trace.
    pub selected: HashMap<u64, i64>,
    /// Per-trace manual Y range (independent shift/zoom inside a tile).
    pub y_series: HashMap<(u64, i64), (f64, f64)>,
    /// Traces drawn with a gradient area fill under the line (travels with the
    /// trace when it is moved/overlaid onto another chart).
    pub gradient: HashSet<i64>,
    /// Active header tooltip: (tile, control slot).
    pub tip: Option<(u64, u32)>,
    pub dragging: bool,
    /// Trace generation the layout was built for: bumped when a capture starts or a
    /// file is opened, NOT when a live capture ends (its layout carries over).
    pub source_key: usize,
    /// false (default): every top-level chart row keeps a readable minimum
    /// height and the panel scrolls vertically when they overflow. true:
    /// squish everything to fit the panel (the pre-existing behavior).
    pub fit_all: bool,
    /// Bulk visibility filter over channel groups: 0 = both, 1 = sampled
    /// (ns "poll"), 2 = derived. Applying a mode presses/releases the same
    /// per-trace hide used by the eye button, so individual chips can still
    /// override afterwards; channels outside both groups are never touched.
    pub group_filter: u8,
    /// Group of every known channel (1 = sampled "poll", 2 = derived, absent =
    /// neither), recorded as channels arrive. The header chip reads this
    /// instead of the series list so it stays honest about traces that showed
    /// up (or were hidden) without going through the chip.
    pub groups: HashMap<i64, u8>,
    /// Window each signal-backed ring currently holds (envelope refresh key).
    pub signal_window: HashMap<i64, (Ns, Ns, (usize,u64), i128)>,
    /// Source identity of the envelope each drawing ring currently holds. A
    /// ring stays drawn, at its own times, while a replacement window loads.
    pub(super) signal_held: HashMap<i64, HeldSignal>,
    pub signal_stats_pending: bool,
    pub virtual_scroll:UniformListScrollHandle,
    pub(super) virtual_visible:std::ops::Range<usize>,
    pub(super) virtual_admitted:HashSet<i64>,
    /// Visible chart rows per mounted host pane. One disk cache admits their union.
    pub(super) virtual_panes: HashMap<gpui::EntityId, (std::ops::Range<usize>, HashSet<i64>)>,
}

impl Default for TraceViewState {
    fn default() -> Self {
        Self {
            layout: TraceLayout::default(),
            series_index: Default::default(),
            known: Vec::new(),
            signatures: HashMap::new(),
            hidden: Vec::new(),
            step: HashMap::new(),
            y_manual: HashMap::new(),
            types: HashMap::new(),
            type_menu: None,
            enum_editor: None,
            enum_rename: None,
            pending_enum: None,
            enum_rename_input: None,
            enum_inputs: HashMap::new(),
            stats_open: HashSet::new(),
            stat_lines: HashMap::new(),
            normalized: HashSet::new(),
            selected: HashMap::new(),
            y_series: HashMap::new(),
            gradient: HashSet::new(),
            tip: None,
            dragging: false,
            source_key: 0,
            fit_all: false,
            group_filter: 0,
            groups: HashMap::new(),
            type_series: HashMap::new(),
            signal_window: HashMap::new(),
            signal_held: HashMap::new(),
            signal_stats_pending: false,
            virtual_scroll:UniformListScrollHandle::new(),
            virtual_visible:0..0,virtual_admitted:HashSet::new(),virtual_panes:HashMap::new(),
        }
    }
}

impl TraceViewState {
    /// Native reconciles a complete series snapshot. The browser appends only
    /// the catalog page that just arrived; paints retain the immutable index.
    pub fn index_series<S>(&mut self, series: &[TraceSeries<S>], offset: usize) {
        if offset == 0 {
            if self.series_index.len() == series.len()
                && series
                    .iter()
                    .enumerate()
                    .all(|(i, s)| self.series_index.get(&s.id) == Some(&i))
            {
                return;
            }
            self.series_index =
                Rc::new(series.iter().enumerate().map(|(i, s)| (s.id, i)).collect());
        } else {
            Rc::make_mut(&mut self.series_index)
                .extend(series.iter().enumerate().map(|(i, s)| (s.id, offset + i)));
        }
    }

    pub(super) fn admit_signal_rings(&mut self, actors: &HashSet<i64>, resized: bool) {
        // Keep each still-admitted ring drawn at its real timestamps until
        // the source returns the replacement envelope for its new budget.
        if resized {
            self.signal_window.clear();
        }
        self.retain_signal_rings(|id| actors.contains(&id));
    }

    /// Release only the admission made by a dock pane that has stopped painting.
    pub fn release_pane(&mut self, pane: EntityId) -> bool {
        self.virtual_panes.remove(&pane).is_some()
    }

    pub fn reset_visible_sources(&mut self) {
        self.retain_signal_rings(|_| false);
        self.virtual_visible=0..0;
        self.virtual_admitted.clear();
    }

    pub(super) fn retain_signal_rings(&mut self, keep: impl Fn(i64) -> bool) {
        self.signal_window.retain(|actor, _| keep(*actor));
        self.signal_held.retain(|actor, held| {
            if keep(*actor) {
                return true;
            }
            release_plot_ring(&held.ring);
            false
        });
    }

    fn clear_layout_preferences(&mut self) {
        *self.layout = Layout::empty();
        self.known.clear();
        self.signatures.clear();
        self.hidden.clear();
        self.step.clear();
        self.y_manual.clear();
        self.types.clear();
        self.type_series.clear();
        self.stats_open.clear();
        self.stat_lines.clear();
        self.normalized.clear();
        self.selected.clear();
        self.y_series.clear();
        self.gradient.clear();
        self.groups.clear();
        self.group_filter = 0;
    }

    pub fn reset_for<S>(&mut self, key: usize, series: &[TraceSeries<S>]) {
        if self.source_key == key {
            return;
        }

        // Live captures reveal their channels progressively, so compatibility
        // is intentionally based on the channels known so far. One matching
        // channel is enough to retain the previous template; any reused id
        // with a different name/namespace proves that this is another trace.
        let mut matched = false;
        let compatible = !self.signatures.is_empty()
            && series.iter().all(|s| match self.signatures.get(&s.id) {
                Some((name, ns)) if name == &s.name && ns == &s.ns => {
                    matched = true;
                    true
                }
                Some(_) => false,
                None => true,
            })
            && matched;
        if !compatible {
            self.clear_layout_preferences();
        }

        // Popovers, editors, drags and signal caches never carry into another
        // recording even when its durable chart arrangement does.
        self.type_menu = None;
        self.enum_editor = None;
        self.enum_rename = None;
        self.pending_enum = None;
        self.enum_rename_input = None;
        self.enum_inputs.clear();
        self.tip = None;
        self.dragging = false;
        self.retain_signal_rings(|_| false);
        self.virtual_visible=0..0;self.virtual_admitted.clear();self.virtual_panes.clear();
        self.signal_stats_pending = false;
        self.source_key = key;
    }
    /// Make sure every series has a chart (unless the user hid it), and that
    /// channels arriving mid-session obey the active group filter instead of
    /// popping up in front of a chip that says they are filtered out.
    pub fn sync<S>(&mut self, series: &[TraceSeries<S>], complete: bool) {
        // A later-arriving channel can expose an id collision that the first
        // live packet could not. Do not apply layout choices to a differently
        // named signal merely because the firmware reused its numeric id.
        if series.iter().any(|s| {
            self.signatures
                .get(&s.id)
                .is_some_and(|(name, ns)| name != &s.name || ns != &s.ns)
        }) {
            self.clear_layout_preferences();
        }

        // A file load is complete immediately; a live capture is complete on
        // stop. At that point remove channels absent from the new trace while
        // retaining the arrangement of every channel that still exists.
        if complete {
            let present: HashSet<i64> = series.iter().map(|s| s.id).collect();
            let stale: Vec<i64> = self
                .known
                .iter()
                .copied()
                .filter(|id| !present.contains(id))
                .collect();
            for id in stale {
                self.signal_window.remove(&id);
                if let Some(held) = self.signal_held.remove(&id) {
                    release_plot_ring(&held.ring);
                }
                self.layout.close(id);
                self.hidden.retain(|x| *x != id);
                self.known.retain(|x| *x != id);
                self.signatures.remove(&id);
                self.step.remove(&id);
                self.groups.remove(&id);
                self.gradient.remove(&id);
                self.type_series.retain(|(_, sid), _| *sid != id);
                self.y_series.retain(|(_, sid), _| *sid != id);
            }
        }

        for s in series {
            self.signatures.insert(s.id, (s.name.clone(), s.ns.clone()));
            let group = match s.ns.as_str() {
                "poll" => 1u8,
                "derived" => 2u8,
                _ => 0,
            };
            if group != 0 {
                self.groups.insert(s.id, group);
            }
            if !self.known.contains(&s.id) {
                self.known.push(s.id);
                if self.group_filter != 0 && group != 0 && group != self.group_filter {
                    if !self.hidden.contains(&s.id) {
                        self.hidden.push(s.id);
                    }
                } else {
                    self.layout.append_bottom(s.id);
                }
            }
        }
    }

    /// The mode the panel is *actually* in, read off channel visibility: what
    /// the chip must show. A stored mode goes stale whenever traces change
    /// behind the chip's back (reload, re-record, derived channels
    /// materializing, per-trace eye toggles), so it is never trusted for the
    /// label -- only as the intent applied to newly arriving channels.
    pub fn effective_filter(&self) -> u8 {
        let (mut poll_any, mut der_any) = (false, false);
        let (mut poll_seen, mut der_seen) = (false, false);
        for (id, g) in &self.groups {
            let visible = !self.hidden.contains(id);
            match g {
                1 => {
                    poll_seen = true;
                    poll_any |= visible;
                }
                2 => {
                    der_seen = true;
                    der_any |= visible;
                }
                _ => {}
            }
        }
        if poll_seen && der_seen {
            if poll_any && !der_any {
                return 1;
            }
            if der_any && !poll_any {
                return 2;
            }
        }
        0
    }

    /// Both groups present, so the filter chip earns its header slot.
    pub fn groups_present(&self) -> bool {
        self.groups.values().any(|g| *g == 1) && self.groups.values().any(|g| *g == 2)
    }
}

#[derive(Clone)]
pub struct ChartDrag {
    pub id: i64,
}
#[derive(Clone)]
pub(super) struct ChartDividerDrag {
    pub(super) split: String,
    pub(super) index: usize,
}
#[derive(Clone)]
pub struct ChartPan;
#[derive(Clone)]
pub struct YAxisPan {
    pub tile: u64,
}

pub(super) struct ChartGhost {
    pub(super) title: SharedString,
    pub(super) color: Rgba,
    pub(super) palette: Palette,
}
impl Render for ChartGhost {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        div()
            .h(sp(22.))
            .px(sp(8.))
            .flex()
            .items_center()
            .gap(sp(6.))
            .rounded(sp(4.))
            .bg(p.card_active_bg)
            .border_1()
            .border_color(self.color)
            .text_size(sp(10.))
            .text_color(p.text_title)
            .font_family(MONO_FONT)
            .child(div().w(sp(10.)).h(sp(2.)).bg(self.color))
            .child(self.title.clone())
    }
}

/// What the whole view renders against this frame.
#[derive(Clone)]
pub struct TraceFrame {
    pub live: bool,
    pub t0: Ns,
    pub t1: Ns,
    /// full recording range for clamping (static) or None (live)
    pub full: Option<(Ns, Ns)>,
    /// origin for the time axis labels
    pub t_origin: Ns,
    pub cursor: Option<Ns>,
    pub pinned: Option<Ns>,
    pub integrity_markers: Rc<Vec<crate::integrity::Marker>>,
}
