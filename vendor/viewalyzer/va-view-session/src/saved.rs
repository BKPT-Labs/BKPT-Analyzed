// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-attachment display cache. All expensive or historical reads go to the
//! installed engine through the host callback. Each request slot is bounded.
use crate::{
    headroom,
    timeline::Display,
    wire::{self, Command, Data},
    Ns,
};
use va_presentation::traces::source::*;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
    GutterChoices,
    Gutter(wire::GutterKind),
    GutterValue(wire::GutterKind),
    Timeline(wire::Layer),
    Envelope(i64),
    Summary(i64, usize),
    Samples(i64),
}
pub fn slot(q: &Command) -> Option<Slot> {
    Some(match q {
        Command::GutterChoices => Slot::GutterChoices,
        Command::Gutter { row, .. } => Slot::Gutter(*row),
        Command::GutterValue { row, .. } => Slot::GutterValue(*row),
        Command::Timeline { layer, .. } => Slot::Timeline(*layer),
        Command::Envelope { channel, .. } => Slot::Envelope(*channel),
        Command::Summary { channel, bins, .. } => Slot::Summary(*channel, *bins),
        Command::Samples { channel, .. } => Slot::Samples(*channel),
        _ => return None,
    })
}
use va_view_data::headroom::covered_width;
struct Received<T> {
    key: Command,
    value: T,
}

fn same_timeline_grid(a: &Command, b: &Command) -> bool {
    matches!((a, b), (
        Command::Timeline { start_ns: a0, end_ns: a1, columns: ac, integrity_mask: am, .. },
        Command::Timeline { start_ns: b0, end_ns: b1, columns: bc, integrity_mask: bm, .. }
    ) if (a0, a1, ac, am) == (b0, b1, bc, bm))
}

pub struct RecordingSource {
    pub(crate) os: String,
    pub(crate) settings: wire::TimelineSettings,
    choices: RefCell<Option<(Vec<String>, Vec<String>)>>,
    gutters: RefCell<HashMap<wire::GutterKind, Received<Rc<crate::gutters::Band>>>>,
    gutter_values: RefCell<HashMap<wire::GutterKind, Received<Option<f64>>>>,
    pub path: PathBuf,
    pub events: u64,
    pub bounds: (Ns, Ns),
    pub disk: bool,
    pub(crate) lanes: Vec<wire::Lane>,
    pub(crate) channels: Vec<wire::Channel>,
    names: Arc<HashMap<i64, String>>,
    send: Box<dyn Fn(Command)>,
    pending: RefCell<HashMap<Slot, Command>>,
    errors: RefCell<HashMap<Slot, (Command, String)>>,
    terminal: RefCell<Option<String>>,
    visible: Cell<(Ns, Ns)>,
    plot_columns: Cell<usize>,
    sizes: RefCell<HashMap<i64, u64>>,
    display: RefCell<Rc<Display>>,
    // The front page is displayed. Keep two previous lane bands for return
    // scrolls within the same time range and resolution of this attachment.
    layers: RefCell<HashMap<wire::Layer, VecDeque<Received<Display>>>>,
    envelopes: RefCell<HashMap<i64, Received<Vec<wire::TraceBin>>>>,
    summaries: RefCell<HashMap<(i64, usize), Received<Summary>>>,
    samples: RefCell<HashMap<i64, Received<Vec<(Ns, Option<f64>)>>>>,
    pub(crate) timeline_painted: Cell<Option<((Ns, Ns), bool, Option<Ns>)>>,
    pub(crate) trace_painted: Cell<Option<((Ns, Ns), Option<Ns>, Option<(i64, Ns, f64)>)>>,
}
impl RecordingSource {
    pub fn new(
        open: Data,
        os: String,
        lanes: Vec<wire::Lane>,
        channels: Vec<wire::Channel>,
        send: impl Fn(Command) + 'static,
    ) -> Result<Self, String> {
        let Data::Opened {
            path,
            events,
            start_ns,
            end_ns,
            disk_backed,
            settings,
        } = open
        else {
            return Err("Expected an opened recording".into());
        };
        let names = Arc::new(lanes.iter().map(|l| (l.id, l.name.clone())).collect());
        let initial = Rc::new(Display::new(
            Default::default(),
            start_ns,
            Arc::clone(&names),
        ));
        Ok(Self {
            settings,
            choices: Default::default(),
            gutters: Default::default(),
            gutter_values: Default::default(),
            layers: Default::default(),
            os,
            path,
            events,
            bounds: (start_ns, end_ns.max(start_ns.saturating_add(1))),
            disk: disk_backed,
            lanes,
            channels,
            names,
            send: Box::new(send),
            pending: Default::default(),
            errors: Default::default(),
            sizes: Default::default(),
            terminal: Default::default(),
            visible: Cell::new((start_ns, end_ns)),
            plot_columns: Cell::new(1),
            display: RefCell::new(initial),
            envelopes: Default::default(),
            summaries: Default::default(),
            samples: Default::default(),
            timeline_painted: Default::default(),
            trace_painted: Default::default(),
        })
    }
    fn request(&self, q: Command) {
        let Some(s) = slot(&q) else { return };
        if self.terminal.borrow().is_some()
            || self.pending.borrow().get(&s) == Some(&q)
            || self
                .errors
                .borrow()
                .get(&s)
                .is_some_and(|(key, _)| key == &q)
        {
            return;
        }
        self.pending.borrow_mut().insert(s, q.clone());
        (self.send)(q);
    }
    pub fn receive(&self, q: Command, result: Result<Data, String>) {
        let Some(s) = slot(&q) else { return };
        if self.pending.borrow().get(&s) != Some(&q) {
            return;
        }
        self.pending.borrow_mut().remove(&s);
        self.errors.borrow_mut().remove(&s);
        match result {
            Ok(Data::GutterChoices { tasks, intervals }) => {
                *self.choices.borrow_mut() = Some((tasks, intervals));
            }
            Ok(Data::Gutter { band }) => {
                if let Command::Gutter { row, .. } = &q {
                    self.gutters.borrow_mut().insert(
                        *row,
                        Received {
                            value: Rc::new(crate::gutters::Band::new(*row, band)),
                            key: q,
                        },
                    );
                }
            }
            Ok(Data::GutterValue { value }) => {
                if let Command::GutterValue { row, .. } = &q {
                    self.gutter_values
                        .borrow_mut()
                        .insert(*row, Received { value, key: q });
                }
            }
            Ok(Data::Timeline { frame }) => {
                let Command::Timeline { layer, .. } = &q else {
                    return;
                };
                let held = self.display();
                let occupancy = matches!(layer, wire::Layer::Occupancy | wire::Layer::All);
                if occupancy
                    && covered_width(frame.range, self.visible.get())
                        < covered_width(held.range, self.visible.get())
                {
                    return;
                }
                let update = Display::new(frame, self.bounds.0, self.names.clone());
                let mut layers = self.layers.borrow_mut();
                let pages = layers.entry(*layer).or_default();
                pages.retain(|p| same_timeline_grid(&p.key, &q) && p.key != q);
                pages.truncate(2);
                *self.display.borrow_mut() = Rc::new(held.with_layers(*layer, update.clone()));
                pages.push_front(Received { key: q, value: update });
            }
            Ok(Data::Envelope { channel, bins, .. }) => {
                self.envelopes.borrow_mut().insert(
                    channel,
                    Received {
                        key: q,
                        value: bins,
                    },
                );
                *self.sizes.borrow_mut().entry(channel).or_default() += 1;
            }
            Ok(Data::Samples { channel, points }) => {
                self.samples.borrow_mut().insert(
                    channel,
                    Received {
                        key: q,
                        value: points,
                    },
                );
            }
            Ok(Data::Summary {
                channel,
                statistics,
                histogram,
                ..
            }) => {
                let Command::Summary { bins, .. } = &q else {
                    return;
                };
                let stats = statistics.map(|v| v.unwrap_or(f64::NAN));
                self.summaries.borrow_mut().insert(
                    (channel, *bins),
                    Received {
                        key: q,
                        value: Summary {
                            statistics: stats,
                            histogram: Histogram {
                                min: stats[1],
                                max: stats[2],
                                counts: histogram,
                            },
                            error: None,
                        },
                    },
                );
            }
            other => {
                let msg = match other {
                    Err(e) | Ok(Data::Invalidated { message: e }) => e,
                    _ => "Unexpected recording response".into(),
                };
                self.errors.borrow_mut().insert(s, (q, msg));
            }
        }
    }
    pub(crate) fn display(&self) -> Rc<Display> {
        self.display.borrow().clone()
    }
    pub fn stop(&self, error: String) {
        *self.terminal.borrow_mut() = Some(error);
        self.pending.borrow_mut().clear();
    }
    pub fn stopped(&self) -> Option<String> {
        self.terminal.borrow().clone()
    }
    pub fn status(&self) -> Option<String> {
        self.stopped()
            .or_else(|| self.errors.borrow().values().next().map(|e| e.1.clone()))
    }
    pub fn busy(&self) -> bool {
        !self.pending.borrow().is_empty()
    }
    pub fn timeline_state(&self) -> (usize, usize, bool, (Ns, Ns)) {
        let d = self.display();
        (d.cells, d.events, d.complete, d.range)
    }
    pub fn timeline_paint(&self) -> Option<((Ns, Ns), bool, Option<Ns>)> {
        self.timeline_painted.get()
    }
    pub fn trace_paint(&self) -> Option<((Ns, Ns), Option<Ns>, Option<(i64, Ns, f64)>)> {
        self.trace_painted.get()
    }
    pub(crate) fn timeline(
        &self,
        view: (Ns, Ns),
        columns: usize,
        mut actors: Vec<i64>,
        states: bool,
        inversions: bool,
        mask: u8,
    ) -> bool {
        actors.truncate(128);
        actors.sort_unstable();
        actors.dedup();
        let mut restored = false;
        self.visible.set(view);
        let screen = columns.div_ceil(64) * 64;
        self.plot_columns.set(screen);
        for layer in [
            wire::Layer::Occupancy,
            wire::Layer::States,
            wire::Layer::Contentions,
        ] {
            let overlay = layer == wire::Layer::States;
            if (overlay && !states && mask == 0)
                || (layer == wire::Layer::Contentions
                    && !inversions)
            {
                continue;
            }
            let actors = if overlay && !states {
                &[][..]
            } else {
                actors.as_slice()
            };
            let integrity_mask = if overlay { mask } else { 0 };
            let budget = if layer == wire::Layer::Occupancy {
                3072
            } else {
                6144
            };
            let mut layers = self.layers.borrow_mut();
            let pages = layers.entry(layer).or_default();
            let hit = pages.iter().position(|page| {
                let Command::Timeline { start_ns, end_ns, columns, actors: ids, integrity_mask: m, .. } = &page.key else {
                    return false;
                };
                let range = (*start_ns, *end_ns);
                *m == integrity_mask
                    && headroom::timeline_window(view, Some(range), self.bounds) == range
                    && *columns >= headroom::columns(screen, view, range, budget)
                    && (ids == actors || (layer == wire::Layer::Occupancy
                        && (self.disk || !page.value.summary_mode())
                        && actors.iter().all(|actor| ids.binary_search(actor).is_ok())))
            });
            let slot = Slot::Timeline(layer);
            if let Some(index) = hit {
                // A reply still in flight for the previous scroll position
                // must not replace this page after we return to it.
                self.pending.borrow_mut().remove(&slot);
                self.errors.borrow_mut().remove(&slot);
                if index != 0 {
                    let page = pages.remove(index).unwrap();
                    let drawn = self.display().with_layers(layer, page.value.clone());
                    *self.display.borrow_mut() = Rc::new(drawn);
                    pages.push_front(page);
                    restored = true;
                }
                continue;
            }
            if layer == wire::Layer::Contentions && self.pending.borrow().contains_key(&slot) {
                continue;
            }
            // All vertical pages at this resolution share their time grid.
            let held = pages.front().and_then(|page| match page.key {
                Command::Timeline { start_ns, end_ns, .. } => Some((start_ns, end_ns)),
                _ => None,
            });
            let range = headroom::timeline_window(view, held, self.bounds);
            let columns = headroom::columns(screen, view, range, budget);
            drop(layers);
            self.request(Command::Timeline {
                start_ns: range.0,
                end_ns: range.1,
                columns,
                actors: actors.to_vec(),
                layer,
                integrity_mask,
            });
        }
        restored
    }
    pub(crate) fn gutter_choices(&self) -> (Vec<String>, Vec<String>) {
        if let Some(choices) = &*self.choices.borrow() {
            return choices.clone();
        }
        self.request(Command::GutterChoices);
        Default::default()
    }
    pub(crate) fn gutter(
        &self,
        row: wire::GutterKind,
        config: wire::GutterConfig,
        view: (Ns, Ns),
    ) -> (Option<Rc<crate::gutters::Band>>, bool, Option<String>) {
        // Start chart and lane work before optional recording-wide reductions.
        if self.display().range.0 == self.display().range.1 {
            return (None, false, None);
        }
        let cache = self.gutters.borrow();
        let hit = cache.get(&row);
        let held = hit.and_then(|r| match &r.key {
            Command::Gutter {
                config: c,
                start_ns,
                end_ns,
                ..
            } if c == &config => Some((*start_ns, *end_ns)),
            _ => None,
        });
        let range = if row == wire::GutterKind::Overview {
            self.bounds
        } else {
            headroom::window(view, held, self.bounds)
        };
        let q = Command::Gutter {
            row,
            config,
            start_ns: range.0,
            end_ns: range.1,
            columns: headroom::columns(self.plot_columns.get(), view, range, 2048),
        };
        let ready = hit.is_some_and(|v| v.key == q);
        let building=self.pending.borrow().get(&Slot::Gutter(row)).is_some_and(|pending|matches!((pending,&q),(Command::Gutter{config:a,..},Command::Gutter{config:b,..}) if a==b));
        if !ready && !building {
            self.request(q);
        }
        (
            hit.filter(|_| held.is_some()).map(|v| v.value.clone()),
            ready,
            self.errors
                .borrow()
                .get(&Slot::Gutter(row))
                .map(|e| e.1.clone()),
        )
    }
    pub(crate) fn gutter_value(
        &self,
        row: wire::GutterKind,
        config: wire::GutterConfig,
        at_ns: i64,
    ) -> Option<f64> {
        let q = Command::GutterValue { row, config, at_ns };
        if let Some(hit) = self.gutter_values.borrow().get(&row).filter(|v| v.key == q) {
            return hit.value;
        }
        let compatible = self
            .gutter_values
            .borrow()
            .get(&row)
            .and_then(|v| match (&q, &v.key) {
                (
                    Command::GutterValue { config, .. },
                    Command::GutterValue {
                        config: previous, ..
                    },
                ) if previous == config => v.value,
                _ => None,
            });
        if !self.pending.borrow().contains_key(&Slot::GutterValue(row)) {
            self.request(q);
        }
        compatible
    }
}
impl VisibleSeries for RecordingSource {
    fn admit(&self, _: &HashSet<i64>) -> bool {
        false
    }
}
impl SeriesQueries for RecordingSource {
    fn pending(&self) -> bool {
        self.busy()
    }
    fn error(&self) -> Option<String> {
        self.status()
    }
    fn version(&self) -> (usize, u64) {
        (self as *const _ as usize, 0)
    }
    fn end(&self, id: i64) -> Option<Ns> {
        self.channels
            .iter()
            .find(|c| c.actor == id)
            .map(|c| c.last_ns)
    }
    fn round_trip(&self) -> Option<Duration> {
        None
    }
    fn envelope_toward(
        &self,
        id: i64,
        a: Ns,
        b: Ns,
        columns: usize,
        travel: i128,
    ) -> Option<Envelope> {
        let cache = self.envelopes.borrow();
        let old = cache.get(&id);
        let held = old.and_then(|r| match r.key {
            Command::Envelope {
                start_ns, end_ns, ..
            } => Some((start_ns, end_ns)),
            _ => None,
        });
        let range = headroom::window_toward((a, b), held, self.bounds, travel);
        let columns = headroom::columns(columns, (a, b), range, wire::MAX_COLUMNS);
        let q = Command::Envelope {
            channel: id,
            start_ns: range.0,
            end_ns: range.1,
            columns,
        };
        let pending = old.is_none_or(|r| r.key != q);
        if pending {
            self.request(q);
        }
        Some(Envelope {
            bins: old?
                .value
                .iter()
                .map(|b| Bin {
                    at: b.at,
                    min: b.min.unwrap_or(f64::NAN),
                    max: b.max.unwrap_or(f64::NAN),
                    gap: b.gap,
                })
                .collect(),
            range: held?,
            revision: self.sizes.borrow().get(&id).copied(),
            pending,
            failed: false,
        })
    }
    fn request_summary(&self, id: i64, start: Ns, end: Ns, bins: usize) -> Option<Summary> {
        let bins = bins.clamp(1, wire::MAX_COLUMNS);
        let q = Command::Summary {
            channel: id,
            start_ns: start,
            end_ns: end,
            bins,
        };
        let cache = self.summaries.borrow();
        if let Some(r) = cache.get(&(id, bins)).filter(|r| r.key == q) {
            let s = &r.value;
            return Some(Summary {
                statistics: s.statistics,
                histogram: Histogram {
                    min: s.histogram.min,
                    max: s.histogram.max,
                    counts: s.histogram.counts.clone(),
                },
                error: s.error.clone(),
            });
        }
        self.request(q);
        None
    }
    fn recent_samples(&self, id: i64, t: Ns, n: usize) -> Vec<(Ns, f64)> {
        let limit = n.clamp(1, wire::MAX_PAGE);
        let q = Command::Samples {
            channel: id,
            at_ns: t,
            limit,
        };
        if let Some(r) = self.samples.borrow().get(&id).filter(
            |r| matches!(r.key,Command::Samples{at_ns,limit:old,..} if at_ns==t && old>=limit),
        ) {
            return r
                .value
                .iter()
                .skip(r.value.len().saturating_sub(limit))
                .map(|(at, v)| (*at, v.unwrap_or(f64::NAN)))
                .collect();
        }
        self.request(q);
        Vec::new()
    }
    fn in_memory(&self) -> bool {
        false
    }
    fn value_at(&self, id: i64, t: Ns) -> Option<f64> {
        self.recent_samples(id, t, 1)
            .last()
            .map(|p| p.1)
            .filter(|v| v.is_finite())
    }
    fn exact_read_pending(&self, id: i64, t: Ns) -> bool {
        !self
            .samples
            .borrow()
            .get(&id)
            .is_some_and(|r| matches!(r.key,Command::Samples{at_ns,..} if at_ns==t))
    }
    fn exact_read_empty(&self, id: i64, t: Ns) -> bool {
        self.samples.borrow().get(&id).is_some_and(|r| {
            matches!(r.key,Command::Samples{at_ns,..} if at_ns==t) && r.value.is_empty()
        })
    }
}
