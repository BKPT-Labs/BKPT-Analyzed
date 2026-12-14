// SPDX-License-Identifier: GPL-3.0-or-later
//! Convert a bounded recording window into display runs. Both native hosts use
//! the same lane ordering, cache keys, clipping and overlays.
use super::{DensityCell, TimelineInversion};
use crate::{
    theme::Palette,
    time_controls::{fmt_tick_step, measurement_handles, nice_ticks, paint_time_markers},
};
use gpui::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
use va_view_data::timeline::ActorKind;
type Ns = i64;
pub use va_view_data::timeline::{TimelineRecording, TimelineSummary};
pub trait TimelineOverlay: 'static {
    fn columns(&self) -> usize;
    fn range(&self) -> (Ns, Ns);
    fn state_runs(&self, actor: i64) -> Option<&Vec<(usize, usize, u8)>>;
    fn density(&self) -> impl Iterator<Item = DensityCell>;
}
thread_local! {
    static SUMMARY_RASTER: RefCell<Option<SummaryRasterCache>> = const { RefCell::new(None) };
    static TIMELINE_RASTER: RefCell<Option<TimelineRasterCache>> = const { RefCell::new(None) };
    /// Last painted Timeline geometry/order. The automation-only query reads
    /// this so GUI tests can address the real gutter at any DPI/window size.
    pub static TIMELINE_LAYOUT: RefCell<(Option<(f32, f32, f32, f32, f32, f32)>, Vec<(i64, String)>)> = const { RefCell::new((None, Vec::new())) };
}
#[cfg(feature = "automation")]
thread_local! {
    static TIMELINE_PAINT: Cell<Option<TimelinePaint>> = const { Cell::new(None) };
}
pub fn lane_colour(p: &Palette, kind: ActorKind, i: usize) -> Rgba {
    const TASK: [u32; 6] = [0x5B9DFF, 0x4CD17A, 0xFFB84D, 0xC879FF, 0x37D5E6, 0xFF6F91];
    match kind {
        ActorKind::Isr => p.accent_red,
        ActorKind::UserEvent => rgb(TASK[(i + 2) % TASK.len()]),
        _ => rgb(TASK[i % TASK.len()]),
    }
}

type TimelineRasterRun = va_view_data::timeline::SpanRun;

struct TimelineRasterCache {
    recording: Arc<dyn TimelineRecording>,
    t0: Ns,
    t1: Ns,
    width_bits: u32,
    lane_ids: Vec<i64>,
    runs: Rc<Vec<Vec<TimelineRasterRun>>>,
}

struct SummaryRasterCache {
    frame: std::sync::Weak<dyn TimelineSummary>,
    view: (Ns, Ns),
    columns: usize,
    lanes: Vec<i64>,
    runs: Rc<Vec<Vec<va_view_data::timeline::CoverageRun>>>,
}

/// Tiny paint snapshot for native-frame automation. It describes the frame
/// actually drawn, not a query result published after the previous paint.
#[cfg(feature = "automation")]
#[derive(Clone, Copy)]
pub struct TimelinePaint {
    pub generation: usize,
    pub view: (Ns, Ns),
    pub loaded: (Ns, Ns),
    pub overlay: Option<(Ns, Ns)>,
    pub geometry: [f32; 4],
    pub summary: bool,
}

#[cfg(feature = "automation")]
pub fn timeline_paint_snapshot() -> Option<TimelinePaint> {
    TIMELINE_PAINT.with(Cell::get)
}

fn timeline_summary_raster(
    frame: &Arc<dyn TimelineSummary>,
    view: (Ns, Ns),
    columns: usize,
    lanes: &[(i64, Rgba)],
) -> Rc<Vec<Vec<va_view_data::timeline::CoverageRun>>> {
    SUMMARY_RASTER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(c) = slot.as_ref().filter(|c| {
            c.frame.ptr_eq(&Arc::downgrade(frame))
                && c.view == view
                && c.columns == columns
                && c.lanes.len() == lanes.len()
                && c.lanes.iter().zip(lanes).all(|(a, b)| *a == b.0)
        }) {
            return c.runs.clone();
        }
        let runs: Rc<Vec<Vec<va_view_data::timeline::CoverageRun>>> = Rc::new(
            lanes
                .iter()
                .map(|(id, _)| {
                    let cells = frame.cells_for(*id);
                    va_view_data::timeline::coverage_runs(cells, view, columns)
                })
                .collect(),
        );
        *slot = Some(SummaryRasterCache {
            frame: Arc::downgrade(frame),
            view,
            columns,
            lanes: lanes.iter().map(|l| l.0).collect(),
            runs: runs.clone(),
        });
        runs
    })
}

fn timeline_raster(
    rec: &Arc<dyn TimelineRecording>,
    t0: Ns,
    t1: Ns,
    width: f32,
    lanes: &[(i64, Rgba)],
) -> Rc<Vec<Vec<TimelineRasterRun>>> {
    let width_bits = width.to_bits();
    if let Some(hit) = TIMELINE_RASTER.with(|slot| {
        let slot = slot.borrow();
        let cached = slot.as_ref()?;
        (Arc::ptr_eq(&cached.recording, rec)
            && cached.t0 == t0
            && cached.t1 == t1
            && cached.width_bits == width_bits
            && cached.lane_ids.len() == lanes.len()
            && cached
                .lane_ids
                .iter()
                .zip(lanes)
                .all(|(id, lane)| *id == lane.0))
        .then(|| cached.runs.clone())
    }) {
        return hit;
    }

    let _t = crate::perf::scope("timeline:raster");
    let cols = width.max(1.0) as usize;
    let mut cover = vec![0.0f32; cols];
    // Range-difference buffer for columns that a span covers completely.
    // This avoids walking every pixel of every long slice.
    let mut full = vec![0i32; cols + 1];
    let all_runs: Vec<Vec<TimelineRasterRun>> = lanes
        .iter()
        .map(|(id, _)| {
            va_view_data::timeline::span_runs(
                rec.spans_in(*id, t0, t1),
                t0,
                t1,
                width,
                &mut cover,
                &mut full,
            )
        })
        .collect();
    let runs = Rc::new(all_runs);
    TIMELINE_RASTER.with(|slot| {
        *slot.borrow_mut() = Some(TimelineRasterCache {
            recording: rec.clone(),
            t0,
            t1,
            width_bits,
            lane_ids: lanes.iter().map(|lane| lane.0).collect(),
            runs: runs.clone(),
        });
    });
    runs
}

pub fn order_timeline_lanes(
    lanes: &mut [(i64, String, ActorKind, Rgba, Option<i64>)],
    os: &str,
    order_by_priority: bool,
    manual: Option<&(usize, Vec<i64>)>,
    rec_key: usize,
) {
    let original_position: std::collections::HashMap<i64, usize> = lanes
        .iter()
        .enumerate()
        .map(|(i, lane)| (lane.0, i))
        .collect();
    if order_by_priority {
        lanes.sort_by(|a, b| {
            let group = |lane: &(i64, String, ActorKind, Rgba, Option<i64>)| match (lane.2, lane.4)
            {
                (ActorKind::Task, Some(_)) => 0u8,
                (ActorKind::Task, None) => 1,
                (ActorKind::Isr, _) => 2,
                (ActorKind::UserEvent, _) => 3,
                _ => 4,
            };
            let mut ordering = group(a).cmp(&group(b));
            if ordering == std::cmp::Ordering::Equal && group(a) == 0 {
                let (Some(a_priority), Some(b_priority)) = (a.4, b.4) else {
                    unreachable!()
                };
                ordering = if a_priority == b_priority {
                    std::cmp::Ordering::Equal
                } else if va_view_data::timeline::higher_priority(os, a_priority, b_priority) {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                };
            }
            ordering.then_with(|| original_position[&a.0].cmp(&original_position[&b.0]))
        });
    } else if let Some((_, order)) = manual.filter(|(key, _)| *key == rec_key) {
        let positions: std::collections::HashMap<i64, usize> =
            order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        lanes.sort_by_key(|lane| {
            (
                positions.get(&lane.0).copied().unwrap_or(usize::MAX),
                original_position[&lane.0],
            )
        });
    }
}

pub fn fmt_tick(ns: f64) -> String {
    fmt_tick_step(ns, 1.0)
}

/// A retained raster stays attached to its original time range. Reproject
/// and clip it; stretching old pixel coordinates into the new view lies.
pub fn state_pixels(
    range: (Ns, Ns),
    columns: usize,
    start: usize,
    end: usize,
    view: (Ns, Ns),
    width: f32,
) -> Option<(f32, f32)> {
    if columns == 0 || view.0 >= view.1 || !width.is_finite() || width <= 0. {
        return None;
    }
    let span = (range.1 as i128 - range.0 as i128) as f64;
    let offset = (range.0 as i128 - view.0 as i128) as f64;
    let scale = width as f64 / (view.1 as i128 - view.0 as i128) as f64;
    let x = |column: usize| {
        ((offset + column.min(columns) as f64 / columns as f64 * span) * scale)
            .clamp(0., width as f64) as f32
    };
    let (a, b) = (x(start), x(end));
    (b > a).then_some((a, b))
}

/// Prepares the same interactive Timeline for every native host. The caller owns
/// the recording session and supplies its immutable, bounded display window.
#[allow(clippy::too_many_arguments)]
pub fn render_timeline<
    T: super::view::TimelineController,
    R: TimelineRecording,
    O: TimelineOverlay,
    S: TimelineSummary,
>(
    app: &T,
    p: Palette,
    rec: &Arc<R>,
    rec_key: usize,
    mut lanes: Vec<(i64, String, ActorKind, Rgba, Option<i64>)>,
    full: (Ns, Ns),
    all_inversions: Rc<Vec<TimelineInversion>>,
    integrity_markers: Rc<Vec<crate::integrity::Marker>>,
    disk_overlay: Option<Arc<O>>,
    summary_cells: Option<Arc<S>>,
    show_task_states: bool,
    is_disk: bool,
    loaded: (Ns, Ns),
    status: Option<String>,
    gutters: Option<AnyElement>,
    report_paint: impl Fn((Ns, Ns), (Ns, Ns), bool, Option<Ns>, Bounds<Pixels>) + 'static,
    states: impl Fn(&Arc<R>, Ns, Ns, f32) -> Rc<std::collections::HashMap<i64, Vec<(usize, usize, u8)>>>
        + 'static,
    request: impl Fn(&mut T, (Ns, Ns), usize, crate::timeline::view::ActorBand, &mut Context<T>)
        + Clone
        + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    use crate::timeline::view::{Lane, TimelineDisplay};
    let generation = app.generation();
    let view = app.time().viewport.unwrap_or(full);
    let origin = rec.time_origin();
    let empty = std::collections::HashSet::new();
    let hidden = if app.timeline().timeline_hidden_lanes.0 == generation {
        &app.timeline().timeline_hidden_lanes.1
    } else {
        &empty
    };
    let selected_slice = app.timeline().selected_slice.and_then(|(key, actor, i)| {
        if key != Arc::as_ptr(rec) as usize {
            return None;
        }
        let span = rec.spans_for(actor).get(i)?;
        Some((actor, span.start, span.end))
    });
    let flash = app.time().flash.and_then(|(time, at)| {
        let age = at.elapsed().as_secs_f32();
        (age < 0.9).then(|| (time, 1. - age / 0.9))
    });
    let summary = summary_cells.is_some();
    #[cfg(feature = "automation")]
    let coverage = disk_overlay.as_ref().map(|f| f.range());
    let model = TimelineDisplay {
        lanes: lanes
            .drain(..)
            .map(|(id, name, _, color, priority)| Lane {
                id,
                name,
                color,
                priority,
            })
            .collect(),
        full,
        loaded,
        origin,
        lane_order_key: rec_key,
        summary,
        paged: is_disk,
        task_states: show_task_states,
        inversions: all_inversions,
        show_inversions: !app.enabled("Hide Timeline Inversions"),
        hidden,
        selected_slice,
        flash,
        analysis_sel: app.time().analysis_sel,
        measurements: app.time().measurement_markers.clone(),
        outliers: app.time().outlier_markers.clone(),
        ticks: nice_ticks(view.0 - origin, view.1.max(view.0 + 1) - origin, 8),
        hover_label: app
            .time()
            .hover
            .map_or_else(String::new, |t| fmt_tick((t - origin) as f64)),
        marker_handles: measurement_handles(
            &app.time().measurement_markers,
            view,
            &p,
            "timeline-marker-strip",
        ),
        status,
        gutters,
    };
    let source = Rc::new(TimelineLayers {
        rec: rec.clone(),
        disk_overlay,
        summary_cells,
        integrity_markers,
        states,
        render_states: show_task_states && !is_disk,
    });
    crate::timeline::view::render(
        app,
        p,
        model,
        source,
        move |view, loaded, summary, cursor, bounds| {
            #[cfg(feature = "automation")]
            TIMELINE_PAINT.with(|slot| {
                slot.set(Some(TimelinePaint {
                    generation,
                    view,
                    loaded,
                    overlay: coverage,
                    geometry: [
                        bounds.origin.x.into(),
                        bounds.origin.y.into(),
                        bounds.size.width.into(),
                        bounds.size.height.into(),
                    ],
                    summary,
                }))
            });
            report_paint(view, loaded, summary, cursor, bounds);
        },
        request,
        cx,
    )
}

type StateRuns = std::collections::HashMap<i64, Vec<(usize, usize, u8)>>;
struct TimelineLayers<R, O, S, F> {
    rec: Arc<R>,
    disk_overlay: Option<Arc<O>>,
    summary_cells: Option<Arc<S>>,
    integrity_markers: Rc<Vec<crate::integrity::Marker>>,
    states: F,
    render_states: bool,
}
struct CachedRows<O> {
    exact: Option<Rc<Vec<Vec<TimelineRasterRun>>>>,
    summary: Option<Rc<Vec<Vec<va_view_data::timeline::CoverageRun>>>>,
    overlay: Option<Arc<O>>,
    states: Option<Rc<StateRuns>>,
    time: (Ns, Ns),
    width: f32,
    columns: usize,
}
impl<O: TimelineOverlay> crate::timeline::view::Raster for CachedRows<O> {
    fn runs(&self, lane: usize) -> impl Iterator<Item = crate::timeline::view::Run> {
        use crate::timeline::view::Run;
        let scale = self.width / self.columns as f32;
        self.summary
            .iter()
            .flat_map(move |v| v[lane].iter())
            .map(move |run| Run {
                start: run.start as f32 * scale,
                end: run.end as f32 * scale,
                opacity: 0.15 + 0.83 * run.coverage,
            })
            .chain(
                self.exact
                    .iter()
                    .flat_map(move |v| v[lane].iter())
                    .map(|run| Run {
                        start: run.start_col as f32,
                        end: run.end_col as f32,
                        opacity: 0.50 + 0.48 * run.coverage,
                    }),
            )
            .filter(|run| run.end > run.start)
    }
    fn states(&self, id: i64) -> impl Iterator<Item = (f32, f32, u8)> {
        self.overlay
            .as_ref()
            .and_then(|f| f.state_runs(id))
            .or_else(|| self.states.as_ref().and_then(|r| r.get(&id)))
            .into_iter()
            .flatten()
            .filter_map(|&(a, b, state)| {
                let (start, end) = if let Some(frame) = &self.overlay {
                    state_pixels(frame.range(), frame.columns(), a, b, self.time, self.width)?
                } else {
                    (a as f32, b as f32)
                };
                Some((start, end, state))
            })
    }
}
impl<
        R: TimelineRecording,
        O: TimelineOverlay,
        S: TimelineSummary,
        F: Fn(&Arc<R>, Ns, Ns, f32) -> Rc<StateRuns> + 'static,
    > crate::timeline::view::TimelineSource for TimelineLayers<R, O, S, F>
{
    fn raster(
        &self,
        time: (Ns, Ns),
        width: f32,
        lanes: &[(i64, Rgba)],
    ) -> impl crate::timeline::view::Raster {
        let columns = width.ceil().clamp(1., 8192.) as usize;
        CachedRows {
            exact: self.summary_cells.is_none().then(|| {
                timeline_raster(
                    &(self.rec.clone() as Arc<dyn TimelineRecording>),
                    time.0,
                    time.1,
                    width,
                    lanes,
                )
            }),
            summary: self.summary_cells.as_ref().map(|f| {
                timeline_summary_raster(
                    &(f.clone() as Arc<dyn TimelineSummary>),
                    time,
                    columns,
                    lanes,
                )
            }),
            overlay: self.disk_overlay.clone(),
            states: self
                .render_states
                .then(|| (self.states)(&self.rec, time.0, time.1, width)),
            time,
            width,
            columns,
        }
    }
    fn density(&self) -> impl Iterator<Item = DensityCell> {
        self.disk_overlay
            .iter()
            .flat_map(|overlay| overlay.density())
    }
    fn actor_name(&self, id: i64) -> String {
        self.rec.actor_name(id)
    }
    fn slice_at(&self, actor: i64, t: Ns) -> Option<(usize, i64, usize)> {
        let spans = self.rec.spans_for(actor);
        let ix = spans.partition_point(|s| s.start <= t).checked_sub(1)?;
        (spans[ix].end >= t).then_some((Arc::as_ptr(&self.rec) as usize, actor, ix))
    }
    fn markers(&self, b: Bounds<Pixels>, w: &mut Window, cx: &mut App, p: &Palette, t: (Ns, Ns)) {
        crate::integrity::paint_markers(w, cx, b, p, t.0, t.1, &self.integrity_markers, true);
    }
    fn time_markers(
        &self,
        b: Bounds<Pixels>,
        w: &mut Window,
        p: &Palette,
        t: (Ns, Ns),
        m: &[Ns],
        o: &[Ns],
    ) {
        paint_time_markers(b, w, p, t, m, o);
    }
    fn lanes(&self, lanes: &[crate::timeline::view::Lane]) {
        TIMELINE_LAYOUT.with(|slot| {
            slot.borrow_mut().1 = lanes.iter().map(|l| (l.id, l.name.clone())).collect()
        });
    }
    fn geometry(&self, b: Bounds<Pixels>, label: f32, row: f32) {
        TIMELINE_LAYOUT.with(|slot| {
            slot.borrow_mut().0 = Some((
                b.origin.x.into(),
                b.origin.y.into(),
                b.size.width.into(),
                b.size.height.into(),
                label,
                row,
            ))
        });
    }
    fn scope(name: &'static str) -> impl Sized {
        crate::perf::scope(name)
    }
}
