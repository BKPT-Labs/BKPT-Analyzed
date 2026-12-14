// SPDX-License-Identifier: GPL-3.0-or-later
//! The native canvas consumes a bounded display frame from the installed engine.
use crate::{wire, ActorKind, Ns, PresentationSession, Span};
use gpui::{prelude::*, *};
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};
use va_presentation::time_controls::waiting_panel;
use va_presentation::timeline::{DensityCell, InversionFact, TimelineInversion};

use va_presentation::timeline::layers::{self, lane_colour, order_timeline_lanes, render_timeline};
struct Occupancy {
    cells: Vec<va_view_data::timeline::Cell>,
    cell_lanes: HashMap<i64, std::ops::Range<usize>>,
}
impl layers::TimelineSummary for Occupancy {
    fn cells_for(&self, id: i64) -> &[va_view_data::timeline::Cell] {
        self.cell_lanes
            .get(&id)
            .map_or(&[], |r| &self.cells[r.clone()])
    }
}
#[derive(Clone)]
struct Overlay {
    range: (Ns, Ns),
    columns: usize,
    states: Arc<HashMap<i64, Vec<(usize, usize, u8)>>>,
    contentions: Arc<Vec<DensityCell>>,
}
impl layers::TimelineOverlay for Overlay {
    fn columns(&self) -> usize {
        self.columns
    }
    fn range(&self) -> (Ns, Ns) {
        self.range
    }
    fn state_runs(&self, id: i64) -> Option<&Vec<(usize, usize, u8)>> {
        self.states.get(&id)
    }
    fn density(&self) -> impl Iterator<Item = DensityCell> {
        self.contentions.iter().copied()
    }
}
struct Recording {
    origin: Ns,
    names: Arc<HashMap<i64, String>>,
    details: RefCell<HashMap<i64, String>>,
    spans: HashMap<i64, Vec<Span>>,
}
impl Recording {
    fn time_origin(&self) -> Ns {
        self.origin
    }
    fn actor_name(&self, id: i64) -> String {
        self.names
            .get(&id)
            .cloned()
            .or_else(|| self.details.borrow().get(&id).cloned())
            .unwrap_or_else(|| format!("#{id}"))
    }
    fn spans_in(&self, id: i64, start: Ns, end: Ns) -> &[Span] {
        let Some(items) = self.spans.get(&id) else {
            return &[];
        };
        let a = items.partition_point(|s| s.end < start);
        let b = items.partition_point(|s| s.start <= end);
        items.get(a..b).unwrap_or_default()
    }
}
impl layers::TimelineRecording for Recording {
    fn actor_name(&self, id: i64) -> String {
        self.actor_name(id)
    }
    fn time_origin(&self) -> Ns {
        self.time_origin()
    }
    fn spans_for(&self, actor: i64) -> &[va_view_data::timeline::Span] {
        self.spans.get(&actor).map_or(&[], Vec::as_slice)
    }
    fn spans_in(&self, actor: i64, start: Ns, end: Ns) -> &[va_view_data::timeline::Span] {
        self.spans_in(actor, start, end)
    }
}

#[derive(Clone)]
pub(crate) struct Display {
    rec: Arc<Recording>,
    summary: Option<Arc<Occupancy>>,
    overlay: Arc<Overlay>,
    inversions: Rc<Vec<TimelineInversion>>,
    pub(crate) markers: Rc<Vec<crate::integrity::Marker>>,
    pub range: (Ns, Ns),
    pub events: usize,
    pub complete: bool,
    pub cells: usize,
}
impl Display {
    pub(crate) fn summary_mode(&self) -> bool {
        self.summary.is_some()
    }
    pub(crate) fn with_layers(&self, layer: wire::Layer, new: Self) -> Self {
        match layer {
            wire::Layer::All => new,
            wire::Layer::Occupancy => {
                new.rec.details.borrow_mut().extend(
                    self.rec
                        .details
                        .borrow()
                        .iter()
                        .map(|(k, v)| (*k, v.clone())),
                );
                Self {
                    rec: new.rec,
                    range: new.range,
                    events: new.events,
                    complete: new.complete,
                    cells: new.cells,
                    summary: new.summary,
                    ..self.clone()
                }
            }
            wire::Layer::States => Self {
                markers: new.markers,
                overlay: Arc::new(Overlay {
                    contentions: self.overlay.contentions.clone(),
                    ..(*new.overlay).clone()
                }),
                ..self.clone()
            },
            wire::Layer::Contentions => {
                self.rec.details.borrow_mut().extend(
                    new.rec
                        .details
                        .borrow()
                        .iter()
                        .map(|(k, v)| (*k, v.clone())),
                );
                Self {
                    inversions: new.inversions,
                    overlay: Arc::new(Overlay {
                        contentions: new.overlay.contentions.clone(),
                        ..(*self.overlay).clone()
                    }),
                    ..self.clone()
                }
            }
        }
    }
    pub(crate) fn selected(&self, selection: (usize, i64, usize)) -> Option<(i64, i64)> {
        let (key, id, i) = selection;
        if Arc::as_ptr(&self.rec) as usize != key {
            return None;
        }
        Some((id, self.rec.spans.get(&id)?.get(i)?.event_id))
    }
    pub(crate) fn locate(&self, (id, event): (i64, i64)) -> Option<(usize, i64, usize)> {
        Some((
            Arc::as_ptr(&self.rec) as usize,
            id,
            self.rec
                .spans
                .get(&id)?
                .iter()
                .position(|s| s.event_id == event)?,
        ))
    }
    pub(crate) fn new(
        frame: wire::TimelineFrame,
        origin: Ns,
        names: Arc<HashMap<i64, String>>,
    ) -> Self {
        Prepared::new(frame, origin, names).finish()
    }
}
struct Prepared {
    rec: Recording,
    summary: Option<Arc<Occupancy>>,
    overlay: Arc<Overlay>,
    inversions: Vec<TimelineInversion>,
    markers: Vec<crate::integrity::Marker>,
    range: (Ns, Ns),
    events: usize,
    complete: bool,
    cells: usize,
}
impl Prepared {
    fn finish(self) -> Display {
        Display {
            rec: Arc::new(self.rec),
            summary: self.summary,
            overlay: self.overlay,
            inversions: Rc::new(self.inversions),
            markers: Rc::new(self.markers),
            range: self.range,
            events: self.events,
            complete: self.complete,
            cells: self.cells,
        }
    }
    fn new(frame: wire::TimelineFrame, origin: Ns, names: Arc<HashMap<i64, String>>) -> Self {
        let mut rec = Recording {
            origin,
            names,
            details: RefCell::new(frame.names.into_iter().collect()),
            spans: HashMap::new(),
        };
        for s in frame.spans {
            rec.spans.entry(s.actor).or_default().push(Span {
                start: s.start_ns,
                end: s.end_ns,
                event_id: s.event,
            });
        }
        let cells = frame.cells.len();
        let summary = frame.summary.then(|| {
            let mut f = Occupancy {
                cells: Vec::with_capacity(cells),
                cell_lanes: Default::default(),
            };
            for (actor, start, end, coverage) in frame.cells {
                let n = f.cells.len();
                f.cells.push(va_view_data::timeline::Cell {
                    actor,
                    start,
                    end,
                    coverage,
                });
                f.cell_lanes.entry(actor).or_insert(n..n).end = n + 1;
            }
            Arc::new(f)
        });
        let inversions = TimelineInversion::index(frame.inversions.into_iter().map(
            |(start, mutex, acquired, released, waiter, holder)| InversionFact {
                start,
                mutex,
                acquired,
                released,
                waiter,
                holder,
            },
        ));
        let markers = frame
            .markers
            .into_iter()
            .map(|(t, kind, count)| crate::integrity::Marker {
                t,
                kind: if kind == 0 {
                    crate::integrity::MarkerKind::Corruption
                } else {
                    crate::integrity::MarkerKind::Loss
                },
                count,
            })
            .collect();
        let contentions = frame
            .contention_cells
            .into_iter()
            .map(
                |(actor, holder, start, end, onsets, mean_concurrency)| DensityCell {
                    actor,
                    holder,
                    start,
                    end,
                    onsets,
                    mean_concurrency,
                },
            )
            .collect();
        Self {
            rec,
            summary,
            overlay: Arc::new(Overlay {
                range: frame.range,
                columns: frame.columns,
                states: Arc::new(frame.states),
                contentions: Arc::new(contentions),
            }),
            range: frame.range,
            events: frame.events,
            complete: frame.events_complete,
            cells,
            inversions,
            markers,
        }
    }
}
pub struct PreparedLiveTimeline {
    pub(crate) packet: wire::LiveTimeline,
    frame: Prepared,
}
impl PreparedLiveTimeline {
    pub(crate) fn matches(&self, query: &wire::LiveWindow) -> bool {
        self.packet.revision == query.revision
            && self.packet.halt_id == query.halt_id
            && query
                .halt_range
                .is_none_or(|halt| self.frame.range == query.range.unwrap_or(halt))
    }
}
impl From<wire::LiveTimeline> for PreparedLiveTimeline {
    fn from(mut packet: wire::LiveTimeline) -> Self {
        let names = Arc::new(
            packet
                .lanes
                .iter()
                .map(|l| (l.id, l.name.clone()))
                .collect(),
        );
        let frame = Prepared::new(std::mem::take(&mut packet.frame), packet.origin, names);
        Self { packet, frame }
    }
}

pub(crate) struct LiveDisplay {
    pub(crate) metrics: crate::gutters::LiveRows,
    pub(crate) note: Option<String>,
    pub(crate) id: u64,
    pub(crate) origin: Ns,
    pub(crate) published: std::time::Instant,
    pub(crate) display: Rc<Display>,
    pub(crate) lanes: Vec<wire::Lane>,
    pub(crate) bounds: (Ns, Ns),
    os: String,
}
impl LiveDisplay {
    pub(crate) fn new(ready: PreparedLiveTimeline) -> Self {
        let packet = ready.packet;
        Self {
            metrics: crate::gutters::LiveRows::new(packet.source_range, packet.metrics),
            note: if packet.limited {
                Some("Live preview history shortened to its memory budget".into())
            } else if packet.discontinuities > 0 {
                Some("Live preview interrupted. The complete recording is retained.".into())
            } else {
                None
            },
            id: packet.snapshot,
            origin: packet.origin,
            published: std::time::Instant::now(),
            display: Rc::new(ready.frame.finish()),
            os: packet.os,
            lanes: packet.lanes,
            bounds: packet.source_range,
        }
    }
}
pub struct HostedTimeline {
    menu_font: fn(&App) -> (SharedString, Pixels),
    refresh: Option<Task<()>>,
    owner: Entity<PresentationSession>,
    focus: FocusHandle,
    _updates: Subscription,
}
impl HostedTimeline {
    pub fn new(
        owner: Entity<PresentationSession>,
        menu_font: fn(&App) -> (SharedString, Pixels),
        cx: &mut Context<Self>,
    ) -> Self {
        let id = cx.entity_id();
        let focus = cx.focus_handle();
        owner.update(cx, |session, _| session.add_timeline(id, focus.clone()));
        let weak = owner.downgrade();
        cx.on_release(move |_, cx| {
            let _ = weak.update(cx, |session, _| session.remove_timeline(id));
        })
        .detach();
        let updates = cx.observe(&owner, |_, _, cx| cx.notify());
        Self {
            owner,
            menu_font,
            focus,
            _updates: updates,
            refresh: None,
        }
    }
}
impl Render for HostedTimeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        PresentationSession::track_visible_pane(&self.owner, cx.entity_id(), window, cx);
        if self.refresh.is_none() && self.owner.read(cx).live_view_demand.is_some() {
            self.refresh = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(700))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.refresh = None;
                    cx.notify();
                });
            }));
        }
        let focus = self.focus.clone();
        let pane_id = cx.entity_id();
        self.owner.update(cx, |app, cx| {
            let p = va_presentation::theme::current_palette(cx);
            if app.empty_halt {
                return waiting_panel(
                    &p,
                    "No events at this halt",
                    "Continue to collect the next buffer.",
                );
            }
            let saved = app.recording.clone();
            let live = app.live_timeline.clone();
            let (catalog, os, bounds, disk, display) = if let Some(source) = &saved {
                if let Some(error) = source.stopped() {
                    return waiting_panel(&p, "Recording closed", &error);
                }
                (
                    &source.lanes,
                    &source.os,
                    source.bounds,
                    source.disk,
                    source.display(),
                )
            } else if let Some(live) = &live {
                (
                    &live.lanes,
                    &live.os,
                    app.halt_range.unwrap_or(live.bounds),
                    false,
                    live.display.clone(),
                )
            } else {
                app.demand_timeline(None, 1024, Vec::new());
                return waiting_panel(
                    &p,
                    "Timeline",
                    app.live_timeline_error.as_deref().unwrap_or(
                        if app.live_view_demand.is_some() {
                            "Waiting for live scheduling events"
                        } else {
                            "Open a ViewAlyzer recording or start a capture."
                        },
                    ),
                );
            };
            app.changed_timeline_options(cx);
            let mut lanes = catalog
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let kind = match l.kind.as_str() {
                        "Task" => ActorKind::Task,
                        "Isr" => ActorKind::Isr,
                        "UserEvent" => ActorKind::UserEvent,
                        _ => ActorKind::Other,
                    };
                    (
                        l.id,
                        l.name.clone(),
                        kind,
                        lane_colour(
                            &p,
                            kind,
                            if disk || live.is_some() {
                                l.id.unsigned_abs() as usize
                            } else {
                                i
                            },
                        ),
                        l.priority,
                    )
                })
                .collect::<Vec<_>>();
            order_timeline_lanes(
                &mut lanes,
                os,
                app.settings.toggle("Timeline Order By Priority"),
                app.timeline_interaction.timeline_lane_order.as_ref(),
                app.trace_gen,
            );
            let painted_source = saved.clone();
            if saved.is_none() && app.navigation.viewport.is_none() {
                app.navigation.viewport = Some(app.following_window(bounds.1));
            }
            let view = app.navigation.viewport.unwrap_or(bounds);
            let metrics: &dyn crate::gutters::Source = if let Some(source) = &saved {
                source.as_ref()
            } else {
                let live = live.as_ref().unwrap();
                live.metrics.demand.replace(Default::default());
                &live.metrics
            };
            let gutters = crate::gutters::render(app, &p, metrics, view, cx);
            let options = crate::gutters::options(app, &p, Some(metrics), (self.menu_font)(cx), cx);
            let drawn = render_timeline(
                app,
                p,
                &display.rec,
                app.trace_gen,
                lanes,
                bounds,
                display.inversions.clone(),
                Rc::new(
                    display
                        .markers
                        .iter()
                        .copied()
                        .filter(|m| match m.kind {
                            crate::integrity::MarkerKind::Loss => {
                                app.integrity_highlight.shows_loss()
                            }
                            crate::integrity::MarkerKind::Corruption => {
                                app.integrity_highlight.shows_corruption()
                            }
                        })
                        .collect(),
                ),
                Some(display.overlay.clone()),
                display.summary.clone(),
                !app.settings.toggle("Hide Timeline Task States"),
                true,
                display.range,
                saved
                    .as_ref()
                    .and_then(|s| s.status())
                    .or_else(|| app.live_timeline_error.clone())
                    .or_else(|| live.as_ref().and_then(|s| s.note.clone())),
                gutters,
                move |view, loaded, summary, cursor, _bounds| {
                    let Some(painted_source) = &painted_source else {
                        return;
                    };
                    if loaded.1 > loaded.0 && loaded.0 <= view.0 && loaded.1 >= view.1 {
                        painted_source
                            .timeline_painted
                            .set(Some((view, summary, cursor)));
                    } else {
                        painted_source.timeline_painted.set(None);
                    }
                },
                |_, _, _, _| Rc::default(),
                move |app, view, columns, actors, cx| {
                    let (columns, actors) = app.timeline_extent(pane_id, view, columns, actors);
                    if let Some(s) = &app.recording {
                        let selected = app
                            .timeline_interaction
                            .selected_slice
                            .and_then(|slice| s.display().selected(slice))
                            .or(app.saved_selection);
                        if s.timeline(
                            view,
                            columns,
                            actors,
                            !app.settings.toggle("Hide Timeline Task States"),
                            !app.settings.toggle("Hide Timeline Inversions"),
                            u8::from(app.integrity_highlight.shows_corruption())
                                | u8::from(app.integrity_highlight.shows_loss()) << 1,
                        ) {
                            if let Some(event) = selected {
                                app.saved_selection = Some(event);
                                app.timeline_interaction.selected_slice = s.display().locate(event);
                            }
                            cx.notify();
                        }
                    } else {
                        app.demand_timeline(app.is_held().then_some(view), columns, actors);
                    }
                },
                cx,
            );
            div()
                .size_full()
                .track_focus(&focus)
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    focus.focus(window, cx)
                })
                .flex()
                .flex_col()
                .child(options)
                .child(div().min_h_0().flex_1().child(drawn))
                .into_any_element()
        })
    }
}
