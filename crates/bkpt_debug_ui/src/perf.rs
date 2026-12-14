// SPDX-License-Identifier: GPL-3.0-or-later
//! Runtime timing for the shared debugger workspace. Adapted from ViewAlyzer-RS
//! d330a8b `perf.rs` / `perf_element.rs`. Runtime collection is available only in
//! debug builds; release builds cannot enable it, including through automation.
//!
//! Disabled (the default) a scope costs one branch and never reads the clock.
//! Enabled, it keeps bounded per-call samples for element construction, the gpui
//! layout/prepaint/paint phases of the workspace subtree, the trace canvases and
//! snapshot delivery, plus per-frame work counters, and renders them in the Traces
//! panel. Numbers describe the previous completed frame; nested scopes overlap.

use crate::PanelKind;
use gpui::*;
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    time::{Duration, Instant},
};

pub const SAMPLE_CAPACITY: usize = 240;
/// Renders further apart than this are idle, not slow frames.
const IDLE_GAP: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Scope {
    /// Start to start between workspace element builds, idle gaps excluded.
    FrameInterval,
    /// `DebugWorkspace::render`: element construction of every open panel.
    WorkspaceRender,
    /// `DebugWorkspace::inputs` at the top of every render.
    WorkspaceInputs,
    /// Layout serialization + change check at the top of every render.
    SaveLayout,
    /// gpui phases of the workspace subtree, including child views and canvases.
    ElementLayout,
    ElementPrepaint,
    ElementPaint,
    /// Traces panel element construction (all tiles, chips, stats rows).
    TraceView,
    /// `Charts::sync` against the live snapshot.
    TraceSync,
    /// Chip + stats row construction per tile.
    TraceHeader,
    /// Canvas prepaint: window stats and per-column binning.
    TracePrepare,
    /// Canvas paint: path building, quads and axis text.
    TracePaint,
    /// Path construction (`PathBuilder::build`) inside the canvas paint.
    TracePaths,
    /// Axis label shaping + painting inside the canvas paint.
    TraceText,
    /// Cloning the runtime snapshot out of the watch channel.
    SnapshotClone,
    /// Only visible symbol rows, built by the virtual list.
    SymbolRows,
    DisassemblyRows,
    DisassemblyBands,
    HistoryFlamePaint,
    HistoryFunctionSort,
    HistoryFunctionRows,
    HistoryCallLayout,
    HistoryCallPaint,
    /// Delay beyond the diagnostic timer's requested interval; not frame time.
    SchedulerDelay,
    /// Applying a snapshot to the workspace (symbol/resource sync, panel pruning).
    SnapshotApply,
    /// Whole `Window::draw` of a hidden automation frame: every view, Taffy layout
    /// and text shaping included, GPU presentation excluded.
    WindowDraw,
    /// gpui phases of the host's window root, when the host wraps it. Taffy's
    /// `compute_layout` runs between the root's layout and prepaint phases, so
    /// `window draw` minus these three is layout solving plus text measurement.
    RootLayout,
    RootPrepaint,
    RootPaint,
    /// Gap between the root's layout request and its prepaint: Taffy's
    /// `compute_layout`, including the text shaping its measure callbacks run.
    LayoutSolve,
}
impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Scope::FrameInterval => "frame interval",
            Scope::WorkspaceRender => "workspace build",
            Scope::WorkspaceInputs => "workspace inputs",
            Scope::SaveLayout => "save layout",
            Scope::ElementLayout => "el layout",
            Scope::ElementPrepaint => "el prepaint",
            Scope::ElementPaint => "el paint",
            Scope::TraceView => "trace build",
            Scope::TraceSync => "trace sync",
            Scope::TraceHeader => "trace header",
            Scope::TracePrepare => "trace prepare",
            Scope::TracePaint => "trace paint",
            Scope::TracePaths => "trace paths",
            Scope::TraceText => "trace text",
            Scope::SnapshotClone => "snapshot clone",
            Scope::SymbolRows => "symbol rows",
            Scope::DisassemblyRows => "disassembly rows",
            Scope::DisassemblyBands => "disassembly bands",
            Scope::HistoryFlamePaint => "history flame paint",
            Scope::HistoryFunctionSort => "history function sort",
            Scope::HistoryFunctionRows => "history function rows",
            Scope::HistoryCallLayout => "history call layout",
            Scope::HistoryCallPaint => "history call paint",
            Scope::SchedulerDelay => "UI wake delay",
            Scope::SnapshotApply => "snapshot apply",
            Scope::WindowDraw => "window draw",
            Scope::RootLayout => "root layout",
            Scope::RootPrepaint => "root prepaint",
            Scope::RootPaint => "root paint",
            Scope::LayoutSolve => "layout solve",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Counter {
    /// Per frame, reset at every workspace render.
    Tiles,
    Signals,
    PointsRetained,
    PointsVisible,
    Columns,
    PathCommands,
    Paths,
    Quads,
    TextRuns,
    SymbolRows,
    /// Cumulative until reset: what asked the workspace to re-render.
    NotifySnapshot,
    NotifyHover,
    NotifyTick,
    NotifyDocument,
}
impl Counter {
    pub const ALL: [Counter; 14] = [
        Counter::Tiles,
        Counter::Signals,
        Counter::PointsRetained,
        Counter::PointsVisible,
        Counter::Columns,
        Counter::PathCommands,
        Counter::Paths,
        Counter::Quads,
        Counter::TextRuns,
        Counter::SymbolRows,
        Counter::NotifySnapshot,
        Counter::NotifyHover,
        Counter::NotifyTick,
        Counter::NotifyDocument,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Counter::Tiles => "tiles",
            Counter::Signals => "signals",
            Counter::PointsRetained => "points retained",
            Counter::PointsVisible => "points visible",
            Counter::Columns => "columns",
            Counter::PathCommands => "path commands",
            Counter::Paths => "paths",
            Counter::Quads => "quads",
            Counter::TextRuns => "text runs",
            Counter::SymbolRows => "symbol rows",
            Counter::NotifySnapshot => "notify snapshot",
            Counter::NotifyHover => "notify hover",
            Counter::NotifyTick => "notify tick",
            Counter::NotifyDocument => "notify document",
        }
    }
    fn per_frame(self) -> bool {
        self < Counter::NotifySnapshot
    }
}

#[derive(Default)]
struct Series {
    calls: u64,
    total: Duration,
    last: Duration,
    samples: VecDeque<u32>,
}
impl Series {
    fn record(&mut self, d: Duration) {
        if self.samples.len() == SAMPLE_CAPACITY {
            self.samples.pop_front();
        }
        self.samples
            .push_back(d.as_micros().min(u32::MAX as u128) as u32);
        self.calls = self.calls.saturating_add(1);
        self.total += d;
        self.last = d;
    }
    fn stats(&self, name: &'static str) -> SeriesStats {
        let mut sorted: Vec<u32> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let n = sorted.len();
        let rank = |pct: usize| (n > 0).then(|| sorted[(n * pct).div_ceil(100).max(1) - 1] as f64 / 1e3);
        SeriesStats {
            name,
            calls: self.calls,
            samples: n,
            last_ms: self.last.as_secs_f64() * 1e3,
            mean_ms: (n > 0).then(|| sorted.iter().map(|&v| v as f64).sum::<f64>() / n as f64 / 1e3),
            p50_ms: rank(50),
            p95_ms: rank(95),
            max_ms: sorted.last().map(|&v| v as f64 / 1e3),
            total_ms: self.total.as_secs_f64() * 1e3,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SeriesStats {
    pub name: &'static str,
    pub calls: u64,
    pub samples: usize,
    pub last_ms: f64,
    pub mean_ms: Option<f64>,
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub total_ms: f64,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub measurement: &'static str,
    pub sample_capacity: usize,
    pub frames: u64,
    /// 1000 / median frame interval while rendering continuously.
    pub fps_estimate: Option<f64>,
    pub scopes: Vec<SeriesStats>,
    pub panels: Vec<SeriesStats>,
    pub last_frame: BTreeMap<&'static str, u64>,
    pub max_frame: BTreeMap<&'static str, u64>,
    pub totals: BTreeMap<&'static str, u64>,
}

struct Metrics {
    frames: u64,
    last_frame_start: Option<Instant>,
    scopes: BTreeMap<Scope, Series>,
    panels: BTreeMap<PanelKind, Series>,
    frame: [u64; Counter::ALL.len()],
    last_frame: [u64; Counter::ALL.len()],
    max_frame: [u64; Counter::ALL.len()],
    totals: [u64; Counter::ALL.len()],
}
impl Metrics {
    fn new() -> Self {
        Self {
            frames: 0,
            last_frame_start: None,
            scopes: BTreeMap::new(),
            panels: BTreeMap::new(),
            frame: [0; Counter::ALL.len()],
            last_frame: [0; Counter::ALL.len()],
            max_frame: [0; Counter::ALL.len()],
            totals: [0; Counter::ALL.len()],
        }
    }
    fn begin_frame(&mut self, now: Instant) {
        if let Some(previous) = self.last_frame_start {
            let gap = now.saturating_duration_since(previous);
            if gap < IDLE_GAP {
                self.scopes.entry(Scope::FrameInterval).or_default().record(gap);
            }
        }
        self.last_frame_start = Some(now);
        self.frames += 1;
        for counter in Counter::ALL {
            let i = counter as usize;
            if counter.per_frame() {
                self.last_frame[i] = self.frame[i];
                self.max_frame[i] = self.max_frame[i].max(self.frame[i]);
                self.frame[i] = 0;
            }
        }
    }
    fn snapshot(&self) -> Snapshot {
        let interval = self.scopes.get(&Scope::FrameInterval).map(|s| s.stats(Scope::FrameInterval.name()));
        let counters = |values: &[u64; Counter::ALL.len()], per_frame: bool| {
            Counter::ALL
                .iter()
                .filter(|c| c.per_frame() == per_frame)
                .map(|c| (c.name(), values[*c as usize]))
                .collect::<BTreeMap<_, _>>()
        };
        Snapshot {
            measurement: "Previous completed frame; CPU time on the UI thread, GPU excluded; nested scopes overlap",
            sample_capacity: SAMPLE_CAPACITY,
            frames: self.frames,
            fps_estimate: interval.and_then(|s| s.p50_ms).filter(|ms| *ms > 0.).map(|ms| 1e3 / ms),
            scopes: self.scopes.iter().map(|(scope, s)| s.stats(scope.name())).collect(),
            panels: self.panels.iter().map(|(kind, s)| s.stats(kind.title())).collect(),
            last_frame: counters(&self.last_frame, true),
            max_frame: counters(&self.max_frame, true),
            totals: counters(&self.totals, false),
        }
    }
}

/// Shared by the workspace and every closure that paints for it. Cloning shares
/// the same enable state and samples.
#[derive(Clone, Default)]
pub struct Profiler(Rc<RefCell<Option<Metrics>>>);

impl Profiler {
    pub fn enabled(&self) -> bool {
        self.0.borrow().is_some()
    }
    pub fn set_enabled(&self, enabled: bool) {
        let enabled = enabled && cfg!(debug_assertions);
        let mut m = self.0.borrow_mut();
        if enabled != m.is_some() {
            *m = enabled.then(Metrics::new);
        }
    }
    pub fn reset(&self) {
        let mut m = self.0.borrow_mut();
        if m.is_some() {
            *m = Some(Metrics::new());
        }
    }
    /// Marks the start of a workspace element build and returns its scope guard.
    pub fn frame_begin(&self) -> Option<Sample> {
        if !self.enabled() { return None; }
        let now = Instant::now();
        self.0.borrow_mut().as_mut()?.begin_frame(now);
        Some(Sample {
            metrics: self.0.clone(),
            target: Target::Scope(Scope::WorkspaceRender),
            start: now,
        })
    }
    pub fn scope(&self, scope: Scope) -> Option<Sample> {
        self.enabled().then(|| Sample {
            metrics: self.0.clone(),
            target: Target::Scope(scope),
            start: Instant::now(),
        })
    }
    pub fn panel_scope(&self, kind: PanelKind) -> Option<Sample> {
        self.enabled().then(|| Sample {
            metrics: self.0.clone(),
            target: Target::Panel(kind),
            start: Instant::now(),
        })
    }
    /// A duration measured elsewhere (e.g. before the entity could be borrowed).
    pub fn record(&self, scope: Scope, d: Duration) {
        if let Some(m) = self.0.borrow_mut().as_mut() {
            m.scopes.entry(scope).or_default().record(d);
        }
    }
    pub fn count(&self, counter: Counter, n: u64) {
        if let Some(m) = self.0.borrow_mut().as_mut() {
            let i = counter as usize;
            m.frame[i] = m.frame[i].saturating_add(n);
            m.totals[i] = m.totals[i].saturating_add(n);
        }
    }
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.0.borrow().as_ref().map(Metrics::snapshot)
    }
    /// Overlay text, one entry per line.
    pub fn overlay_lines(&self) -> Vec<String> {
        let Some(s) = self.snapshot() else {
            return Vec::new();
        };
        let ms = |v: Option<f64>| v.map(|v| format!("{v:6.2}")).unwrap_or_else(|| "     -".into());
        let mut lines = vec![format!(
            "workspace redraws {} · gap p50 {} p95 {} ms · ~{}/s",
            s.frames,
            ms(s.scopes.iter().find(|x| x.name == Scope::FrameInterval.name()).and_then(|x| x.p50_ms)).trim(),
            ms(s.scopes.iter().find(|x| x.name == Scope::FrameInterval.name()).and_then(|x| x.p95_ms)).trim(),
            s.fps_estimate.map(|f| format!("{f:.0}")).unwrap_or_else(|| "-".into()),
        )];
        lines.push(format!("{:<16} {:>6} {:>6} {:>6} {:>6}  {:>6}", "scope", "last", "p50", "p95", "max", "calls"));
        for x in s.scopes.iter().filter(|x| x.name != Scope::FrameInterval.name()).chain(s.panels.iter()) {
            lines.push(format!(
                "{:<16} {:>6.2} {} {} {}  {:>6}",
                x.name,
                x.last_ms,
                ms(x.p50_ms),
                ms(x.p95_ms),
                ms(x.max_ms),
                x.calls
            ));
        }
        let f = &s.last_frame;
        lines.push(format!(
            "last frame: {} tiles  {} signals  {} retained  {} visible  {} cols",
            f["tiles"], f["signals"], f["points retained"], f["points visible"], f["columns"]
        ));
        lines.push(format!(
            "            {} paths  {} path cmds  {} quads  {} text runs",
            f["paths"], f["path commands"], f["quads"], f["text runs"]
        ));
        let t = &s.totals;
        lines.push(format!(
            "notify: snapshot {}  hover {}  tick {}  document {}",
            t["notify snapshot"], t["notify hover"], t["notify tick"], t["notify document"]
        ));
        lines
    }
}

enum Target {
    Scope(Scope),
    Panel(PanelKind),
}
pub struct Sample {
    metrics: Rc<RefCell<Option<Metrics>>>,
    target: Target,
    start: Instant,
}
impl Drop for Sample {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed();
        if let Some(m) = self.metrics.borrow_mut().as_mut() {
            match self.target {
                Target::Scope(scope) => m.scopes.entry(scope).or_default().record(elapsed),
                Target::Panel(kind) => m.panels.entry(kind).or_default().record(elapsed),
            }
        }
    }
}

/// Records the gpui layout, prepaint and paint phases of the wrapped subtree.
/// Taffy's single `compute_layout` runs inside the window root's prepaint, so for a
/// child view the prepaint phase covers hitboxes and canvas prepaint closures.
pub struct Measured {
    perf: Profiler,
    phases: [Scope; 3],
    child: AnyElement,
    /// End of the layout request; the root's prepaint starts after `compute_layout`.
    layout_done: Option<Instant>,
}
impl Measured {
    /// The workspace subtree (`el layout` / `el prepaint` / `el paint`).
    pub fn new(perf: Profiler, child: AnyElement) -> Self {
        Self::with_scopes(
            perf,
            [Scope::ElementLayout, Scope::ElementPrepaint, Scope::ElementPaint],
            child,
        )
    }
    /// A host's window root (`root layout` / `root prepaint` / `root paint`).
    pub fn root(perf: Profiler, child: AnyElement) -> Self {
        Self::with_scopes(
            perf,
            [Scope::RootLayout, Scope::RootPrepaint, Scope::RootPaint],
            child,
        )
    }
    pub fn with_scopes(perf: Profiler, phases: [Scope; 3], child: AnyElement) -> Self {
        Self {
            perf,
            phases,
            child,
            layout_done: None,
        }
    }
}
impl Element for Measured {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let t = self.perf.scope(self.phases[0]);
        let id = self.child.request_layout(window, cx);
        drop(t);
        if self.phases[0] == Scope::RootLayout {
            self.layout_done = Some(Instant::now());
        }
        (id, ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(done) = self.layout_done.take() {
            self.perf.record(Scope::LayoutSolve, done.elapsed());
        }
        let _t = self.perf.scope(self.phases[1]);
        self.child.prepaint(window, cx);
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let _t = self.perf.scope(self.phases[2]);
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: a glob would also pull gpui's `test` attribute macro over std's.
    use super::{Counter, Profiler, Scope, Series, SAMPLE_CAPACITY};
    use crate::PanelKind;
    use std::time::{Duration, Instant};

    #[test]
    fn disabled_profiler_records_nothing_and_has_no_snapshot() {
        let perf = Profiler::default();
        assert!(perf.frame_begin().is_none());
        assert!(perf.scope(Scope::TracePaint).is_none());
        perf.count(Counter::Paths, 3);
        perf.record(Scope::TracePaths, Duration::from_millis(1));
        assert!(perf.snapshot().is_none());
        assert!(perf.overlay_lines().is_empty());
    }

    #[test]
    fn bounded_series_reports_nearest_rank_percentiles() {
        let mut series = Series::default();
        for ms in 1..=300u64 {
            series.record(Duration::from_millis(ms));
        }
        let s = series.stats("x");
        assert_eq!(s.calls, 300);
        assert_eq!(s.samples, SAMPLE_CAPACITY);
        assert_eq!(s.last_ms, 300.);
        assert_eq!(s.p50_ms, Some(180.));
        assert_eq!(s.p95_ms, Some(288.));
        assert_eq!(s.max_ms, Some(300.));
        assert_eq!(series.stats("x").mean_ms, Some(180.5));
    }

    #[test]
    fn enablement_respects_build_mode() {
        let perf = Profiler::default();
        perf.set_enabled(true);
        assert_eq!(perf.enabled(), cfg!(debug_assertions));
        if !cfg!(debug_assertions) {
            let sample = perf.scope(Scope::TraceView);
            perf.count(Counter::Paths, 4);
            drop(sample);
            assert!(perf.frame_begin().is_none());
            assert!(perf.snapshot().is_none());
            assert!(perf.overlay_lines().is_empty());
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn frames_roll_counters_and_skip_idle_intervals() {
        let perf = Profiler::default();
        perf.set_enabled(true);
        {
            let _frame = perf.frame_begin().unwrap();
            perf.count(Counter::Paths, 4);
            perf.count(Counter::NotifyHover, 1);
        }
        {
            let _frame = perf.frame_begin().unwrap();
            perf.count(Counter::Paths, 2);
        }
        let s = perf.snapshot().unwrap();
        assert_eq!(s.frames, 2);
        assert_eq!(s.last_frame["paths"], 4);
        assert_eq!(s.max_frame["paths"], 4);
        assert_eq!(s.totals["notify hover"], 1);
        assert_eq!(s.scopes.iter().find(|x| x.name == "workspace build").unwrap().calls, 2);
        // Two consecutive renders produce one interval sample; a long gap produces none.
        assert_eq!(s.scopes.iter().find(|x| x.name == "frame interval").unwrap().samples, 1);
        perf.0.borrow_mut().as_mut().unwrap().last_frame_start = Some(Instant::now() - Duration::from_secs(5));
        drop(perf.frame_begin());
        let s = perf.snapshot().unwrap();
        assert_eq!(s.scopes.iter().find(|x| x.name == "frame interval").unwrap().samples, 1);
        assert!(!perf.overlay_lines().is_empty());
        perf.reset();
        assert_eq!(perf.snapshot().unwrap().frames, 0);
        perf.set_enabled(false);
        assert!(perf.snapshot().is_none());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn samples_in_flight_survive_disable_without_recording() {
        let perf = Profiler::default();
        perf.set_enabled(true);
        let sample = perf.scope(Scope::TraceView);
        perf.set_enabled(false);
        drop(sample);
        perf.set_enabled(true);
        assert!(perf.snapshot().unwrap().scopes.is_empty());
        let panel = perf.panel_scope(PanelKind::Traces);
        drop(panel);
        assert_eq!(perf.snapshot().unwrap().panels[0].name, "Traces");
    }
}
