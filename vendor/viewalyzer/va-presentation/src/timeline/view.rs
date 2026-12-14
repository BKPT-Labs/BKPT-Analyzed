// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    clipped_vertical_span, paint_inversions, timeline_query_rows, DensityCell, LaneViewport,
    TimelineInversion,
};
use crate::{
    theme::{alpha, sp, Palette},
};
use gpui::{prelude::*, *};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
};
type Ns = i64;
const MONO_FONT: &str = "Consolas";

#[derive(Clone)]
pub struct Lane {
    pub id: i64,
    pub name: String,
    pub color: Rgba,
    pub priority: Option<i64>,
}

pub struct TimelineDisplay<'a> {
    pub lanes: Vec<Lane>,
    pub full: (Ns, Ns),
    pub loaded: (Ns, Ns),
    pub origin: Ns,
    pub lane_order_key: usize,
    pub summary: bool,
    pub paged: bool,
    pub task_states: bool,
    pub inversions: Rc<Vec<TimelineInversion>>,
    pub show_inversions: bool,
    pub hidden: &'a HashSet<i64>,
    pub selected_slice: Option<(i64, Ns, Ns)>,
    pub flash: Option<(Ns, f32)>,
    pub analysis_sel: Option<(Ns, Ns)>,
    pub measurements: Vec<Ns>,
    pub outliers: Vec<Ns>,
    pub ticks: Vec<(Ns, String)>,
    pub hover_label: String,
    pub marker_handles: Vec<AnyElement>,
    pub status: Option<String>,
    pub gutters: Option<AnyElement>,
}

/// The resident row page and its on-screen subrange in that page.
pub struct ActorBand {
    pub ids: Vec<i64>,
    pub visible: std::ops::Range<usize>,
}

impl ActorBand {
    /// The engine bounds its actor list. Give every pane's on-screen rows
    /// priority over overscan, interleaving panes if their combined rows exceed the budget.
    pub fn union(pages: &[&Self], limit: usize) -> Vec<i64> {
        if limit == 0 {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        for resident in [false, true] {
            let mut ranges: Vec<_> = pages
                .iter()
                .map(|p| {
                    if resident {
                        p.ids.iter()
                    } else {
                        p.ids[p.visible.clone()].iter()
                    }
                })
                .collect();
            loop {
                let mut any = false;
                for range in &mut ranges {
                    if let Some(&id) = range.next() {
                        any = true;
                        if seen.insert(id) {
                            result.push(id);
                            if result.len() == limit {
                                return result;
                            }
                        }
                    }
                }
                if !any {
                    break;
                }
            }
        }
        result
    }
}

use crate::navigation::TimeAction;
pub enum Action {
    HideLane(i64, bool),
    Reorder(usize, Vec<i64>),
    SelectSlice((usize, i64, usize)),
}

#[derive(Default)]
pub struct TimelineInteraction {
    pub timeline_hidden_lanes: (usize, HashSet<i64>),
    pub timeline_lane_order: Option<(usize, Vec<i64>)>,
    pub selected_slice: Option<(usize, i64, usize)>,
}

pub trait TimelineController: super::gutters::GutterController {
    fn timeline(&self) -> &TimelineInteraction;
    fn timeline_mut(&mut self) -> &mut TimelineInteraction;
    fn timeline_action(&mut self, action: Action, _: &mut Context<Self>) {
        use self::Action::*;
        match action {
            HideLane(actor, hide) => {
                if self.timeline_mut().timeline_hidden_lanes.0 != self.generation() {
                    self.timeline_mut().timeline_hidden_lanes = (self.generation(), Default::default());
                }
                if hide {
                    self.timeline_mut().timeline_hidden_lanes.1.insert(actor);
                } else {
                    self.timeline_mut().timeline_hidden_lanes.1.remove(&actor);
                }
            }
            Reorder(generation, order) => {
                self.timeline_mut().timeline_lane_order = Some((generation, order));
                self.set_enabled("Timeline Order By Priority", false);
            }
            SelectSlice(selection) => self.timeline_mut().selected_slice = Some(selection),
        }
    }
}

pub struct Run {
    pub start: f32,
    pub end: f32,
    pub opacity: f32,
}

/// Borrow cached per-lane runs; paint never materializes a second set of pixels.
pub trait Raster {
    fn runs(&self, lane: usize) -> impl Iterator<Item = Run>;
    fn states(&self, actor: i64) -> impl Iterator<Item = (f32, f32, u8)>;
}

pub trait TimelineSource: 'static {
    fn raster(&self, time: (Ns, Ns), width: f32, lanes: &[(i64, Rgba)]) -> impl Raster;
    fn density(&self) -> impl Iterator<Item = DensityCell>;
    fn actor_name(&self, id: i64) -> String;
    fn slice_at(&self, actor: i64, time: Ns) -> Option<(usize, i64, usize)>;
    fn markers(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
        palette: &Palette,
        time: (Ns, Ns),
    );
    fn time_markers(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        palette: &Palette,
        time: (Ns, Ns),
        markers: &[Ns],
        outliers: &[Ns],
    );
    fn lanes(&self, lanes: &[Lane]);
    fn geometry(&self, bounds: Bounds<Pixels>, label_width: f32, lane_height: f32);
    fn scope(name: &'static str) -> impl Sized;
}

#[derive(Clone)]
struct TimelineLaneDrag {
    actor_id: i64,
}

pub fn render<T: TimelineController, S: TimelineSource>(
    app: &T,
    p: Palette,
    display: TimelineDisplay<'_>,
    source: Rc<S>,
    report_paint: impl Fn((Ns, Ns), (Ns, Ns), bool, Option<Ns>, Bounds<Pixels>) + 'static,
    request: impl Fn(&mut T, (Ns, Ns), usize, ActorBand, &mut Context<T>) + Clone + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    const LANE_H: f32 = 28.;
    const LABEL_W: f32 = 148.;
    let TimelineDisplay {
        mut lanes,
        full,
        loaded,
        origin,
        lane_order_key: rec_key,
        summary: disk_summary,
        paged: is_disk,
        task_states: show_task_states,
        inversions: all_inversions,
        show_inversions,
        hidden,
        selected_slice,
        flash,
        analysis_sel,
        measurements,
        outliers,
        ticks,
        hover_label,
        marker_handles,
        status,
        gutters,
    } = display;
    // Keep the complete order for drag/drop so hidden lanes retain their place.
    let lane_order: Vec<i64> = lanes.iter().map(|lane| lane.id).collect();
    let hidden_strip = (!hidden.is_empty()).then(|| {
        div()
            .id("timeline-hidden-lanes")
            .flex_shrink_0()
            .max_h(sp(82.))
            .overflow_y_scroll()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(5.))
            .px(sp(6.))
            .py(sp(4.))
            .bg(p.pane_header_bg)
            .border_b_1()
            .border_color(p.pane_border)
            .child(
                div()
                    .text_size(sp(9.))
                    .text_color(p.text_muted)
                    .child("Hidden lanes"),
            )
            .children(
                lanes
                    .iter()
                    .filter(|lane| hidden.contains(&lane.id))
                    .map(|lane| {
                        let actor_id = lane.id;
                        div()
                            .id(("timeline-restore-lane", actor_id as u64))
                            .h(sp(22.))
                            .max_w(sp(220.))
                            .px(sp(7.))
                            .flex()
                            .items_center()
                            .gap(sp(5.))
                            .rounded(sp(3.))
                            .border_1()
                            .border_color(alpha(lane.color, 0.55))
                            .bg(alpha(lane.color, 0.10))
                            .text_color(p.text_primary)
                            .text_size(sp(10.))
                            .cursor_pointer()
                            .hover(|d| d.bg(alpha(lane.color, 0.22)))
                            .child(crate::icon("eye-off", 12., lane.color))
                            .child(div().min_w_0().text_ellipsis().child(lane.name.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.timeline_action(Action::HideLane(actor_id, false), cx);
                                cx.notify();
                            }))
                    }),
            )
    });
    lanes.retain(|lane| !hidden.contains(&lane.id));
    source.lanes(&lanes);
    let lane_index: HashMap<i64, usize> = lanes
        .iter()
        .enumerate()
        .map(|(i, lane)| (lane.id, i))
        .collect();
    let inversions = if !show_inversions {
        Rc::new(Vec::new())
    } else {
        all_inversions
    };
    // View window: the full recording unless zoomed/panned.
    let (t0, t1) = app.time().viewport.unwrap_or(full);
    let t1 = t1.max(t0 + 1);
    let dur = (t1 - t0) as f64;
    let hover_t = app.time().hover;
    let pinned_t = app.time().pinned;
    let zoomed = app.time().viewport.is_some();
    // Track bounds are captured in prepaint so wheel/hover handlers can map x -> time.
    let track_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));

    let ruler = div()
        .h(sp(20.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .border_b_1()
        .border_color(p.pane_border)
        .child(
            div()
                .w(sp(LABEL_W))
                .flex_shrink_0()
                .flex()
                .items_center()
                .px(sp(6.))
                .gap(sp(6.))
                .text_size(sp(9.))
                .font_family(MONO_FONT)
                .text_color(p.text_muted)
                .whitespace_nowrap()
                .child(hover_label)
                .when(zoomed, |d| {
                    d.child(
                        div()
                            .id("timeline-fit")
                            .px(sp(4.))
                            .rounded(sp(2.))
                            .border_1()
                            .border_color(p.card_border)
                            .cursor_pointer()
                            .hover(|d| d.border_color(p.accent_blue))
                            .child("fit")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.time_action(TimeAction::Fit, cx);
                                cx.notify();
                            })),
                    )
                }),
        )
        .child(
            div()
                .flex_1()
                .relative()
                .h_full()
                .overflow_hidden()
                .text_size(sp(9.))
                .font_family(MONO_FONT)
                .text_color(p.text_muted)
                .children(ticks.iter().map(|(t_rel, label)| {
                    let frac = ((*t_rel as f64 - (t0 - origin) as f64) / dur) as f32;
                    div()
                        .absolute()
                        .left(relative(frac))
                        .top_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .pl(sp(3.))
                        .border_l_1()
                        .border_color(alpha(p.pane_border, 0.9))
                        .whitespace_nowrap()
                        .child(label.clone())
                }))
                .children(
                    [(pinned_t, p.accent_amber), (hover_t, p.text_title)]
                        .into_iter()
                        .filter_map(|(t, col)| {
                            // time-at-cursor chip riding the ruler with the cursor
                            let t = t?;
                            if t < t0 || t > t1 {
                                return None;
                            }
                            let frac = ((t - t0) as f64 / dur) as f32;
                            let chip = div()
                                .px(sp(3.))
                                .rounded(sp(2.))
                                .bg(p.pane_bg)
                                .border_1()
                                .border_color(alpha(col, 0.55))
                                .text_color(col)
                                .whitespace_nowrap()
                                .child(SharedString::from(format!(
                                    "{} s",
                                    format!("{:.6}", (t - origin) as f64 / 1e9)
                                )));
                            // fixed-width box centered on the cursor, clamped inside
                            // the ruler lane so it never rides over the name gutter
                            // (measured width lags one frame; fine for a hover chip)
                            let holder = div()
                                .absolute()
                                .top_0()
                                .h_full()
                                .w(sp(64.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(chip);
                            Some(match track_bounds.get() {
                                Some(b) => {
                                    let w = f32::from(b.size.width);
                                    let half = f32::from(sp(32.));
                                    holder.left(px(
                                        (frac * w - half).clamp(0.0, (w - 2.0 * half).max(0.0))
                                    ))
                                }
                                None => holder.left(relative(frac)).ml(sp(-32.)),
                            })
                        }),
                ),
        );

    // Marker grabbers and adjacent deltas get their own lane. Keeping them
    // out of the time ruler prevents marker text from covering tick labels.
    let marker_strip = if measurements.is_empty() {
        None
    } else {
        let lane = div()
            .flex_1()
            .min_w_0()
            .relative()
            .h_full()
            .overflow_hidden()
            .children(marker_handles)
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<super::MeasurementMarkerDrag>, _, cx| {
                    let time = super::time_at_x(
                        event.bounds,
                        event.event.position.x,
                        this.time().viewport.unwrap_or(full),
                    );
                    this.time_action(TimeAction::MoveMarker(event.drag(cx).0, time, full), cx);
                },
            ));
        Some(
            div()
                .id("timeline-marker-strip")
                .h(sp(18.))
                .flex_shrink_0()
                .flex()
                .bg(alpha(p.pane_header_bg, 0.72))
                .border_b_1()
                .border_color(p.pane_border)
                .child(
                    div()
                        .w(sp(LABEL_W))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .px(sp(6.))
                        .font_family(MONO_FONT)
                        .text_size(sp(8.))
                        .text_color(p.text_muted)
                        .child("MEASURE"),
                )
                .child(lane),
        )
    };

    let lanes_h = sp(LANE_H * lanes.len().max(1) as f32);
    let label_lanes = lanes.clone();
    let label_order = Rc::new(lane_order);
    let label_view = cx.entity();
    // The scroll container supplies the actual clipping bounds at prepaint.
    // Build only intersecting labels; long captures can contain thousands of
    // separate task lifetimes, but only a few dozen rows fit in the viewport.
    let labels = canvas(
        move |bounds, window, cx| {
            let clip = window.content_mask().bounds;
            let lane_h = f32::from(sp(LANE_H));
            let first = (((f32::from(clip.top() - bounds.top()) / lane_h).floor()).max(0.0)
                as usize)
                .min(label_lanes.len());
            let end =
                (((f32::from(clip.bottom() - bounds.top()) / lane_h).ceil()).max(first as f32)
                    as usize)
                    .min(label_lanes.len());
            let mut visible = label_view.update(cx, |_, cx| {
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .border_r_1()
                    .border_color(p.pane_border)
                    .children(label_lanes[first..end].iter().map(
                        |Lane {
                             id: actor_id,
                             name,
                             color,
                             priority,
                         }| {
                            let actor_id = *actor_id;
                            let target_order = label_order.clone();
                            let ghost_name = name.clone();
                            let priority = *priority;
                            div()
                                .id(("timeline-lane-label", actor_id as u64))
                                .h(sp(LANE_H))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(sp(5.))
                                .px(sp(6.))
                                .cursor_grab()
                                .text_size(sp(10.))
                                .text_color(p.text_primary)
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .hover(|d| d.bg(alpha(p.accent_blue, 0.08)))
                                .drag_over::<TimelineLaneDrag>(move |d, _, _, _| {
                                    d.bg(alpha(p.accent_blue, 0.18))
                                        .border_t_1()
                                        .border_color(p.accent_blue)
                                })
                                .on_drop(cx.listener(
                                    move |this, drag: &TimelineLaneDrag, _, cx| {
                                        if drag.actor_id == actor_id {
                                            return;
                                        }
                                        let mut order = (*target_order).clone();
                                        let Some(from) =
                                            order.iter().position(|id| *id == drag.actor_id)
                                        else {
                                            return;
                                        };
                                        order.remove(from);
                                        let Some(to) = order.iter().position(|id| *id == actor_id)
                                        else {
                                            return;
                                        };
                                        order.insert(to, drag.actor_id);
                                        this.timeline_action(Action::Reorder(rec_key, order), cx);
                                        cx.notify();
                                    },
                                ))
                                .on_drag(TimelineLaneDrag { actor_id }, move |_, _, _, cx| {
                                    cx.new(|_| {
                                        super::TabGhost::new(ghost_name.clone().into(), "grip", p)
                                    })
                                })
                                .child(crate::icon("grip", 9., alpha(p.text_muted, 0.75)))
                                .child(div().w(sp(3.)).h(sp(12.)).rounded(sp(1.)).bg(*color))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(name.clone()),
                                )
                                .children(priority.map(|prio| {
                                    div()
                                        .text_size(sp(8.5))
                                        .font_family(MONO_FONT)
                                        .text_color(p.text_muted)
                                        .child(format!("p{prio}"))
                                }))
                                .child(
                                    div()
                                        .id(("timeline-hide-lane", actor_id as u64))
                                        .size(sp(20.))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(sp(3.))
                                        .cursor_pointer()
                                        .hover(|d| d.bg(alpha(p.text_muted, 0.18)))
                                        .child(crate::icon("eye", 13., p.text_muted))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.timeline_action(
                                                Action::HideLane(actor_id, true),
                                                cx,
                                            );
                                            cx.stop_propagation();
                                            cx.notify();
                                        })),
                                )
                        },
                    ))
                    .into_any_element()
            });
            visible.layout_as_root(
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(px((end - first) as f32 * lane_h)),
                ),
                window,
                cx,
            );
            visible.prepaint_at(
                bounds.origin + point(px(0.), px(first as f32 * lane_h)),
                window,
                cx,
            );
            visible
        },
        |_, mut visible, window, cx| visible.paint(window, cx),
    )
    .w(sp(LABEL_W))
    .h(lanes_h)
    .flex_shrink_0();

    let lane_ids: Vec<_> = lanes.iter().map(|lane| (lane.id, lane.color)).collect();
    let selected_span = selected_slice.and_then(|(actor, start, end)| {
        let row = lanes.iter().position(|lane| lane.id == actor)?;
        Some((row, start, end, lanes[row].color))
    });
    let lane_count = lanes.len();
    let grid_ticks = ticks.clone();
    let tb_prepaint = track_bounds.clone();
    let overlay_view = cx.entity();
    let overlay_lanes = lane_ids.clone();
    let overlay_generation = app.generation();
    let prepaint = source.clone();
    let hit = source.clone();
    let track = canvas(
        move |bounds, window, cx| {
            tb_prepaint.set(Some(bounds));
            if is_disk {
                let clip = window.content_mask().bounds;
                let row = f32::from(sp(LANE_H));
                let first = (f32::from(clip.top() - bounds.top()) / row).floor().max(0.) as usize;
                let end = (f32::from(clip.bottom() - bounds.top()) / row)
                    .ceil()
                    .max(0.) as usize;
                let rows = window.use_keyed_state(
                    ("timeline-query-rows", overlay_generation as u64),
                    cx,
                    |_, _| Cell::new((0, 0)),
                );
                let rows = rows.read(cx);
                let band = timeline_query_rows((first, end), rows.get(), overlay_lanes.len());
                if band.0 < band.1 {
                    rows.set(band);
                }
                let held = rows.get();
                let band = (
                    held.0.min(overlay_lanes.len()),
                    held.1.min(overlay_lanes.len()),
                );
                let actors = ActorBand {
                    ids: overlay_lanes[band.0..band.1]
                        .iter()
                        .map(|row| row.0)
                        .collect(),
                    visible: first.clamp(band.0, band.1) - band.0
                        ..end.clamp(band.0, band.1) - band.0,
                };
                let overlay_view = overlay_view.clone();
                let request = request.clone();
                let columns = f32::from(bounds.size.width).max(1.) as usize;
                cx.defer(move |cx| {
                    overlay_view.update(cx, |app, cx| {
                        if app.generation() == overlay_generation {
                            request(app, (t0, t1), columns, actors, cx);
                        }
                    })
                });
            }
            prepaint.geometry(bounds, f32::from(sp(LABEL_W)), f32::from(sp(LANE_H)));
        },
        move |bounds, _, window, cx| {
            let _paint_timer = S::scope("paint:Timeline");
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            if w < 4.0 {
                return;
            }
            let lane_h = crate::theme::ui_scale() * LANE_H;
            let clip = window.content_mask().bounds;
            let clip_y = (
                f32::from(clip.top()).max(y0),
                f32::from(clip.bottom()).min(y0 + f32::from(bounds.size.height)),
            );
            if clip_y.1 <= clip_y.0 {
                return;
            }
            report_paint((t0, t1), loaded, disk_summary, pinned_t.or(hover_t), bounds);
            let lane_visible = |li: usize| {
                let top = y0 + li as f32 * lane_h;
                clipped_vertical_span(top, top + lane_h, clip_y).is_some()
            };
            let px_per_ns = w as f64 / dur;
            for (t_rel, _) in &grid_ticks {
                let x = x0 + ((*t_rel + origin - t0) as f64 * px_per_ns) as f32;
                if x >= x0 && x <= x0 + w {
                    window.paint_quad(fill(
                        Bounds::new(point(px(x), px(y0)), size(sp(1.), bounds.size.height)),
                        alpha(p.pane_border, 0.9),
                    ));
                }
            }
            let bar_top = 4.0 * crate::theme::ui_scale();
            let bar_h = sp(LANE_H - 8.0);
            let raster = source.raster((t0, t1), w, &lane_ids);
            for (li, (id, color)) in lane_ids.iter().enumerate() {
                if !lane_visible(li) {
                    continue;
                }
                let top = y0 + li as f32 * lane_h;
                window.paint_quad(fill(
                    Bounds::new(point(px(x0), px(top + lane_h - 1.0)), size(px(w), sp(1.))),
                    alpha(p.pane_border, 0.6),
                ));
                if show_task_states {
                    for (start, end, state) in raster.states(*id) {
                        super::paint_state(
                            window,
                            cx,
                            &p,
                            Bounds::new(
                                point(px(x0 + start), px(top + bar_top)),
                                size(px(end - start), bar_h),
                            ),
                            state,
                        );
                    }
                }
                for run in raster.runs(li) {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(x0 + run.start), px(top + bar_top)),
                            size(px(run.end - run.start), bar_h),
                        ),
                        alpha(*color, run.opacity),
                    ));
                }
            }
            // analysis region: dim everything outside it, heavily
            if let Some((s0, s1)) = analysis_sel {
                let dim = alpha(p.app_background, 0.78);
                let xs = (x0 + ((s0 - t0) as f64 * px_per_ns) as f32).clamp(x0, x0 + w);
                let xe = (x0 + ((s1 - t0) as f64 * px_per_ns) as f32).clamp(x0, x0 + w);
                if xs > x0 {
                    window.paint_quad(fill(
                        Bounds::new(point(px(x0), px(y0)), size(px(xs - x0), bounds.size.height)),
                        dim,
                    ));
                }
                if xe < x0 + w {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(xe), px(y0)),
                            size(px(x0 + w - xe), bounds.size.height),
                        ),
                        dim,
                    ));
                }
                // hairline edges so the region reads as a bracket
                for x in [xs, xe] {
                    window.paint_quad(fill(
                        Bounds::new(point(px(x), px(y0)), size(sp(1.), bounds.size.height)),
                        alpha(p.accent_blue, 0.8),
                    ));
                }
            }
            // Selected slice (Details panel selection): restore its lane colour
            // at full strength after region dimming, then add a broad glow and
            // crisp amber frame. This is intentionally stronger than a normal
            // slice while preserving the lane's colour identity.
            if let Some((li, s0, s1, selected_col)) = selected_span {
                if s1 >= t0 && s0 <= t1 && li < lane_count {
                    let ly = y0 + li as f32 * lane_h;
                    let xs = (x0 + ((s0 - t0) as f64 * px_per_ns) as f32).max(x0);
                    let xe = (x0 + ((s1 - t0) as f64 * px_per_ns) as f32)
                        .min(x0 + w)
                        .max(xs + 4.0);
                    let top = ly + bar_top;
                    let bh = f32::from(bar_h);
                    window.paint_quad(fill(
                        Bounds::new(point(px(xs), px(top)), size(px(xe - xs), px(bh))),
                        alpha(selected_col, 0.98),
                    ));
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(xs - 2.5), px(top - 3.0)),
                            size(px(xe - xs + 5.0), px(bh + 6.0)),
                        ),
                        alpha(p.accent_amber, 0.18),
                    ));
                    let frame_top = top - 2.0;
                    let frame_h = bh + 4.0;
                    let c = alpha(p.accent_amber, 1.0);
                    window.paint_quad(fill(
                        Bounds::new(point(px(xs), px(frame_top)), size(px(xe - xs), sp(2.0))),
                        c,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(xs), px(frame_top + frame_h - 2.0)),
                            size(px(xe - xs), sp(2.0)),
                        ),
                        c,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(px(xs), px(frame_top)), size(sp(2.0), px(frame_h))),
                        c,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(xe - 2.0), px(frame_top)),
                            size(sp(2.0), px(frame_h)),
                        ),
                        c,
                    ));
                }
            }
            if show_inversions {
                let _timer = S::scope("paint:Timeline inversions");
                paint_inversions(
                    window,
                    cx,
                    &p,
                    &inversions,
                    source.density(),
                    &lane_index,
                    LaneViewport {
                        time: (t0, t1),
                        x: x0,
                        y: y0,
                        width: w,
                        lane_height: lane_h,
                        clip_y,
                    },
                    |actor| source.actor_name(actor),
                );
            }
            source.markers(bounds, window, cx, &p, (t0, t1));
            // double-click flash strip, fading out
            if let Some((ft, a)) = flash {
                if ft >= t0 && ft <= t1 {
                    let x = x0 + ((ft - t0) as f64 * px_per_ns) as f32;
                    let bw = f32::from(sp(16.));
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(x - bw / 2.0), px(y0)),
                            size(px(bw), bounds.size.height),
                        ),
                        alpha(p.accent_amber, 0.30 * a),
                    ));
                }
            }
            // hover cursor
            if let Some(pt) = pinned_t {
                if pt >= t0 && pt <= t1 {
                    let x = x0 + ((pt - t0) as f64 * px_per_ns) as f32;
                    window.paint_quad(fill(
                        Bounds::new(point(px(x), px(y0)), size(sp(1.5), bounds.size.height)),
                        alpha(p.accent_amber, 0.95),
                    ));
                }
            }
            if let Some(ht) = hover_t {
                if ht >= t0 && ht <= t1 {
                    let x = x0 + ((ht - t0) as f64 * px_per_ns) as f32;
                    window.paint_quad(fill(
                        Bounds::new(point(px(x), px(y0)), size(sp(1.), bounds.size.height)),
                        alpha(p.text_title, 0.9),
                    ));
                }
            }
            source.time_markers(bounds, window, &p, (t0, t1), &measurements, &outliers);
        },
    )
    .w_full()
    .h(sp(LANE_H * lane_count.max(1) as f32));

    // Interactions on the track: wheel = zoom at cursor, shift+wheel or horizontal
    // wheel = pan, drag = pan, hover = cursor. x -> time via the prepaint bounds.
    let tb_wheel = track_bounds.clone();
    let tb_hover = track_bounds.clone();
    let tb_click = track_bounds.clone();
    let tb_down = track_bounds.clone();
    let tb_measure = track_bounds.clone();
    let lane_actor_ids: Vec<i64> = lanes.iter().map(|lane| lane.id).collect();
    let track_wrap = div()
        .id("timeline-track")
        .debug_selector(|| "timeline-track".into())
        .flex_1()
        .min_w_0()
        .h(lanes_h)
        .cursor(CursorStyle::Crosshair)
        .child(track)
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            let Some(bounds) = tb_down.get() else { return };
            let time = super::time_at_x(bounds, event.position.x, this.time().viewport.unwrap_or(full));
            this.time_action(TimeAction::Press(time, event.modifiers.control || event.modifiers.platform), cx);
        }))
        .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            if !(event.modifiers.control || event.modifiers.platform) {
                return;
            }
            let Some(bounds) = tb_measure.get() else { return };
            let time = super::time_at_x(bounds, event.position.x, this.time().viewport.unwrap_or(full));
            this.time_action(TimeAction::AddMarker(time, full), cx);
            cx.notify();
            cx.stop_propagation();
        }))
        .on_scroll_wheel(cx.listener(move |this, e: &ScrollWheelEvent, _, cx| {
            // Plain wheel scrolls the lane list (parent container); ctrl/cmd+wheel zooms,
            // shift+wheel or horizontal wheel pans.
            let horizontal = matches!(e.delta, ScrollDelta::Lines(l) if l.x.abs() > l.y.abs())
                || matches!(e.delta, ScrollDelta::Pixels(pt) if f32::from(pt.x).abs() > f32::from(pt.y).abs());
            if !(e.modifiers.control || e.modifiers.platform || e.modifiers.shift || horizontal) {
                return;
            }
            cx.stop_propagation();
            let Some(b) = tb_wheel.get() else { return };
            let w = f32::from(b.size.width).max(1.0);
            let frac = ((f32::from(e.position.x) - f32::from(b.origin.x)) / w).clamp(0.0, 1.0) as f64;
            let (v0, v1) = this.time().viewport.unwrap_or(full);
            let span = (v1 - v0).max(1000) as f64;
            let (dx, dy) = match e.delta {
                ScrollDelta::Lines(l) => (l.x, l.y),
                ScrollDelta::Pixels(pt) => (f32::from(pt.x) / 40.0, f32::from(pt.y) / 40.0),
            };
            let (n0, n1) = if e.modifiers.shift || dx.abs() > dy.abs() {
                let d = if dx.abs() > dy.abs() { dx } else { dy } as f64;
                let shift = -(span * 0.1 * d) as i64;
                (v0 + shift, v1 + shift)
            } else {
                // notches may be coalesced into one event: use the magnitude
                let factor = 1.25f64.powf(-(dy.clamp(-6.0, 6.0) as f64));
                let anchor = v0 as f64 + span * frac;
                let new_span = (span * factor).max(1000.0).min((full.1 - full.0) as f64 * 1.1);
                let n0 = anchor - new_span * frac;
                (n0 as i64, (n0 + new_span) as i64)
            };
            this.time_action(TimeAction::Inspect((n0,n1), full), cx);
            cx.notify();
        }))
        .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
            let _t = S::scope("hover:timeline");
            if this.gestures().playing { return; }
            if this.gestures().following {
                if !e.modifiers.shift { return; }
                this.time_action(TimeAction::Inspect(this.time().viewport.unwrap_or(full), full), cx);
                cx.notify();
            }
            let Some(b) = tb_hover.get() else { return };
            let w = f32::from(b.size.width).max(1.0);
            let frac = ((f32::from(e.position.x) - f32::from(b.origin.x)) / w).clamp(0.0, 1.0) as f64;
            let (v0, v1) = this.time().viewport.unwrap_or(full);
            let t = v0 + ((v1 - v0) as f64 * frac) as i64;
            this.time_action(TimeAction::Hover {
                time: t, zoom: (e.modifiers.control || e.modifiers.platform) && cx.has_active_drag(),
                select: e.modifiers.shift,
            }, cx);
        }))
        .on_drag(super::TimelinePan, |_, _, _, cx| cx.new(|_| EmptyView))
        .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<super::TimelinePan>, _, cx| {
            let w = f32::from(e.bounds.size.width).max(1.0);
            let (v0, v1) = this.time().viewport.unwrap_or(full);
            let span_ns = (v1 - v0).max(1);
            let span = span_ns as f64;
            let frac = ((f32::from(e.event.position.x) - f32::from(e.bounds.origin.x)) / w) as f64;
            if this.gestures().zoom_drag || e.event.modifiers.control || e.event.modifiers.platform {
                let t = v0 + (span * frac.clamp(0.0, 1.0)) as i64;
                this.time_action(TimeAction::Hover {time:t, zoom:true, select:false}, cx);
                return;
            }
            let grabbed = this.gestures().pan_anchor.or(this.gestures().pan_origin).unwrap_or_else(|| v0 + (span * frac) as i64);
            // integer span so repeated pans can't erode the window width
            let n0 = (grabbed as f64 - span * frac) as i64;
            this.time_action(TimeAction::Pan(grabbed, (n0, n0 + span_ns), full), cx);
            cx.notify();
        }))
        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
            if e.modifiers().control || e.modifiers().platform || matches!(e, ClickEvent::Mouse(m) if m.up.button != MouseButton::Left) {
                return;
            }
            // a drag is not a click
            if this.gestures().pan_anchor.is_some() {
                return;
            }
            let double_click = matches!(e, ClickEvent::Mouse(m) if m.up.click_count >= 2);
            if double_click {
                if let Some(b) = tb_click.get() {
                    let bw = f32::from(b.size.width).max(1.0);
                    let frac = ((f32::from(e.position().x) - f32::from(b.origin.x)) / bw).clamp(0.0, 1.0) as f64;
                    let (v0, v1) = this.time().viewport.unwrap_or(full);
                    let t = v0 + ((v1 - v0) as f64 * frac) as i64;
                    if disk_summary {
                        let width = (v1-v0).max(8000)/8;
                        this.time_action(TimeAction::Inspect((t-width/2,t+width/2),full),cx);
                    } else {
                        this.time_action(TimeAction::Pin(t), cx);
                    }
                }
            }
            // a plain click lets the analysis region go (shift-clicks are
            // part of sweeping one out)
            if !e.modifiers().shift {
                this.time_action(TimeAction::ClearSelection, cx);
            }
            // A single click never pins the shared cursor; the double-click
            // above does.
            // segment click -> Details panel selection (MainComponent's
            // onSegmentClicked -> setSelectedTask wiring in the C++ app)
            if let Some(b) = tb_click.get() {
                let pos = e.position();
                let lane_h = crate::theme::ui_scale() * LANE_H;
                let li = ((f32::from(pos.y) - f32::from(b.origin.y)) / lane_h).floor();
                let bw = f32::from(b.size.width).max(1.0);
                let frac = ((f32::from(pos.x) - f32::from(b.origin.x)) / bw).clamp(0.0, 1.0) as f64;
                let (v0, v1) = this.time().viewport.unwrap_or(full);
                let t = v0 + ((v1 - v0) as f64 * frac) as i64;
                // The Details panel keeps showing the LAST clicked slice:
                // only a hit on another slice replaces it, a miss never
                // clears it.
                if li >= 0.0 && (li as usize) < lane_actor_ids.len() {
                    let aid = lane_actor_ids[li as usize];
                    if let Some(selection) = hit.slice_at(aid, t) {
                        this.timeline_action(Action::SelectSlice(selection), cx);
                    }
                }
            }
            cx.notify();
        }))
        .on_mouse_up(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.time_action(TimeAction::Release(full), cx);
        }))
        .on_mouse_up_out(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.time_action(TimeAction::Release(full), cx);
        }));

    div()
        .size_full()
        .flex()
        .flex_col()
        .children(hidden_strip)
        .child(ruler)
        .children(marker_strip)
        .children(status.map(|status|div().h(sp(18.)).flex_shrink_0().overflow_hidden().whitespace_nowrap().px(sp(8.)).text_size(sp(10.)).text_color(p.text_muted).child(status)))
        .child(
            div()
                .id("timeline-scroll")
                .debug_selector(|| "timeline-scroll".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_row()
                .items_start()
                .child(labels)
                .child(track_wrap),
        )
        .when(show_task_states, |d| d.child(
            div().flex_shrink_0().px(sp(8.)).py(sp(3.)).text_size(sp(10.)).text_color(p.text_muted)
                .child("Shaded states: amber = ready, red = blocked, blue = sleeping, gray = suspended. Solid bars = running. Gaps are unknown.")))
        .children(gutters)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::ActorBand;

    #[test]
    fn visible_rows_from_both_windows_precede_resident_neighbors() {
        let top = ActorBand {
            ids: (0..96).collect(),
            visible: 0..16,
        };
        let bottom = ActorBand {
            ids: (80..176).collect(),
            visible: 80..96,
        };
        let chosen = ActorBand::union(&[&top, &bottom], 128);
        assert_eq!(chosen.len(), 128);
        assert!((0..16).chain(160..176).all(|actor| chosen.contains(&actor)));
        assert_eq!(ActorBand::union(&[&top, &bottom], 4), [0, 160, 1, 161]);
    }
}
