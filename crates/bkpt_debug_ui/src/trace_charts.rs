// SPDX-License-Identifier: GPL-3.0-or-later
//! Presentation adapter for the ViewAlyzer chart painters. Debugger identities
//! and clock domains stay explicit; a chart never joins across a trace gap.
use crate::trace_chart_types::{ChartType, TypedSeries};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::LiveWatches;
#[cfg(test)]
use bkpt_debug_runtime::WatchSource;
use gpui::*;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::Rc,
};
use va_gpui_kit::{
    layout::{DropEdge, Layout},
    theme::Palette,
};

pub type Ns = i64;
pub type SampleRing = Rc<RefCell<VecDeque<(Ns, f64)>>>;

pub(crate) const INSTRUMENT_CLOCK: &str = "instrument-host-read";
const INSTRUMENT_CLOCK_LABEL: &str = "Host read time";
const INSTRUMENT_ORIGIN: &str = "instrument";
const INSTRUMENT_SERIES_LIMIT: usize = 32;
const INSTRUMENT_SAMPLE_LIMIT: usize = 4096;

/// One bench instrument reading, timed when the host read the instrument.
#[derive(Clone, Debug, PartialEq)]
pub struct InstrumentSample {
    pub key: String,
    pub label: String,
    /// The instrument and channel the reading came from, such as "SDS3034X HD CH1".
    pub source: String,
    pub unit: String,
    pub unix_ns: i64,
    pub value: f64,
}

struct InstrumentSeries {
    signal_key: String,
    label: String,
    source: SharedString,
    samples: VecDeque<(Ns, f64)>,
    total: u64,
    signal: Option<u64>,
    /// A chart type asked for before Traces showed the series; taken when it does.
    kind_on_arrival: Option<ChartType>,
}

fn saved_tile_items<'a>(node: Option<&'a va_gpui_kit::saved_layout::SavedNode<String>>, key: &str) -> Option<&'a Vec<String>> {
    match node? {
        va_gpui_kit::saved_layout::SavedNode::Tile { items, .. } => items.iter().any(|item| item == key).then_some(items),
        va_gpui_kit::saved_layout::SavedNode::Split { children, .. } => children.iter().find_map(|child| saved_tile_items(Some(child), key)),
    }
}

/// The colour of series `id`, counted from 1, readable on the theme's well.
pub fn signal_color(p: &Palette, id: u64) -> Rgba {
    let colors = [p.accent, p.warn, p.ok, p.info, p.syn_str, p.syn_num, p.danger, p.syn_kw];
    readable_on_well(colors[(id as usize).saturating_sub(1) % colors.len()], p)
}

/// The amber that names where a series comes from.
pub(crate) fn source_color(p: &Palette) -> Rgba {
    readable_on_well(p.warn, p)
}

/// A theme's status colours are often pale on a light well. This shades a
/// colour toward the theme's text until a thin line or small label in it
/// reads on the well; a colour that already reads is returned unchanged.
fn readable_on_well(color: Rgba, p: &Palette) -> Rgba {
    const READABLE_CONTRAST: f32 = 4.5;
    let luminance = |color: Rgba| {
        let linear = |channel: f32| {
            if channel <= 0.04045 { channel / 12.92 } else { ((channel + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let well = luminance(p.well);
    let reads = |color: Rgba| {
        let shade = luminance(color);
        (shade.max(well) + 0.05) / (shade.min(well) + 0.05) >= READABLE_CONTRAST
    };
    (0..=8u8)
        .map(|step| va_gpui_kit::theme::mix(Rgba { a: color.a, ..p.text }, color, f32::from(step) * 0.1))
        .find(|shade| reads(*shade))
        .unwrap_or(color)
}

pub(crate) fn acquisition_clock(role: &CoreRole, state: &LiveWatches, row: &bkpt_debug_runtime::WatchRow) -> String {
    let hardware = row.intent.source.hardware();
    let domain = if !hardware { "poll" }
        else if row.hardware_value.as_ref().is_some_and(|v| v.event.timestamp_valid) { "trace" }
        else { "arrival" };
    // Poll timestamps are monotonic within an activity, trace cycles within a core/capture.
    serde_json::to_string(&(state.context.as_ref().and_then(|c| c.session.as_ref()), domain, Some(role),
        if hardware { state.hardware.as_ref().map(|a| &a.activity_id) }
        else { state.activity.as_ref().map(|a| &a.activity_id) })).expect("serializable acquisition clock")
}

/// Names for an enum lane's values, by the time they were learned. An RTOS
/// inventory names task addresses as of its halt, and an address can change
/// hands between halts: each inventory starts a generation, and a sample is
/// named by the generation it was taken in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnumNames {
    pub slot: Option<bkpt_debug_runtime::SlotActivity>,
    clock: Option<String>,
    /// In time order: the names for samples taken at or after `from`.
    pub generations: Vec<(Ns, std::collections::HashMap<i64, String>)>,
    /// The newest generation's values, sorted; see `settle`.
    lanes: Vec<i64>,
}
impl EnumNames {
    pub(crate) fn slot(slot: &bkpt_debug_runtime::SlotActivity) -> Self {
        Self { slot: Some(slot.clone()), ..Self::default() }
    }
    pub(crate) fn recorded(mut generations: Vec<(Ns, std::collections::HashMap<i64, String>)>) -> Self {
        generations.sort_by_key(|(at,_)|*at);
        if let Some((at,_))=generations.first_mut() { *at=0; }
        // Apply the live inventory's backfill/rename ambiguity rules, retaining
        // all generations for a complete recording rather than a live ring.
        for index in 1..generations.len() {
            let (previous, next) = generations.split_at_mut(index);
            let names=&mut previous[index-1].1;
            for (address,name) in &next[0].1 {
                match names.get_mut(address) {
                    Some(old) if old != name => *old=format!("{old} or {name}"),
                    None => { names.insert(*address,name.clone()); }
                    _ => {}
                }
            }
        }
        let mut lanes: Vec<_> = generations.iter().flat_map(|(_, names)| names.keys().copied()).collect();
        lanes.sort_unstable();
        lanes.dedup();
        Self { slot: None, clock: Some("recording-observation".into()), generations, lanes }
    }
    pub fn clock_matches(&self, clock: &str) -> bool {
        self.clock.as_deref() == Some(clock)
    }
    pub fn observe_tasks(&mut self, clock: &str, last: Ns, oldest: Ns, names: std::collections::HashMap<i64, String>) -> bool {
        // Sampler restarts reset acquisition time, even within one debug session.
        if !self.clock_matches(clock) {
            *self = Self { clock: Some(clock.to_owned()), ..Default::default() };
        }
        let mut renamed = false;
        if let Some((_, previous)) = self.generations.last_mut() {
            for (address, name) in &names {
                match previous.get(address) {
                    None => { previous.insert(*address, name.clone()); }
                    Some(old) if old != name => {
                        previous.insert(*address, format!("{old} or {name}"));
                        renamed = true;
                    }
                    Some(_) => {}
                }
            }
        }
        // Discovery precedes starting this sampler; its first samples already
        // belong to that inventory, including samples delivered before the UI.
        let from = if self.generations.is_empty() { 0 } else { last.saturating_add(1) };
        self.generations.push((from, names));
        while self.generations.len() > 1 && (self.generations.len() > 64 || self.generations[1].0 <= oldest) {
            self.generations.remove(0);
        }
        self.settle();
        renamed
    }
    pub fn task_label(&self, time: Option<Ns>, value: i64) -> String {
        if let Some(slot) = &self.slot { return u32::try_from(value).map_or("Unknown", |v| slot.label(v)).into(); }
        let name = match time { Some(time) => self.name(time, value), None => self.latest(value) };
        name.map(str::to_owned).unwrap_or_else(|| format!("Unknown task (0x{value:x})"))
    }
    /// Call after editing `generations`: the lanes an enum chart shows are the
    /// newest generation's values, computed here rather than at every paint.
    pub fn settle(&mut self) {
        self.lanes = self.generations.last().map(|(_, names)| names.keys().copied().collect()).unwrap_or_default();
        self.lanes.sort_unstable();
    }
    /// The generation a sample at `time` belongs to. A sample before the first
    /// one has no naming evidence (it was evicted or never read) and stays a number.
    fn generation(&self, time: Ns) -> Option<&std::collections::HashMap<i64, String>> {
        let after = self.generations.partition_point(|(from, _)| *from <= time);
        self.generations.get(after.checked_sub(1)?).map(|(_, names)| names)
    }
    pub fn name(&self, time: Ns, value: i64) -> Option<&str> {
        self.generation(time)?.get(&value).map(String::as_str)
    }
    /// Which generation a sample at `time` falls in (0 before the first), so a
    /// painter can end a run where the evidence for its name changes.
    pub fn era(&self, time: Ns) -> usize {
        self.generations.partition_point(|(from, _)| *from <= time)
    }
    /// The newest name a value has, for the lane's own label.
    pub fn latest(&self, value: i64) -> Option<&str> {
        self.generations.iter().rev().find_map(|(_, names)| names.get(&value)).map(String::as_str)
    }
    /// The newest generation's values, sorted.
    pub fn lanes(&self) -> &[i64] {
        &self.lanes
    }
}

#[derive(Clone)]
pub struct Signal {
    pub id: u64,
    pub key: String,
    pub label: String,
    pub clock: String,
    pub clock_label: &'static str,
    /// Where an instrument series comes from; empty for every other signal.
    pub source: SharedString,
    pub segments: Vec<SampleRing>,
    pub ring: SampleRing,
    pub stamp: String,
    total: u64,
    /// Segment of the last sample actually displayed. A reported loss can
    /// advance the runtime's segment before a new sample arrives.
    segment: u64,
    origin: String,
    clipped_to_hold: bool,
    clock_epoch: u64,
    pub color: Rgba,
    pub gaps: bool,
    /// Exact cursor readout supplied separately from a decimated overview.
    pub recorded_readout: Option<(Ns, Option<(Ns, f64)>)>,
    pub recorded_categorical: bool,
    pub recorded_sequence_bound: bool,
}
impl Signal {
    fn trim_history(&mut self, keep: usize) {
        let expired = self.ring.borrow().len().saturating_sub(keep);
        if expired == 0 {
            return;
        }
        self.ring.borrow_mut().drain(..expired);
        if self.segments.len() <= 1 {
            return; // The single segment shares the flattened ring.
        }
        let mut remaining = expired;
        let mut empty = 0;
        for segment in &self.segments {
            let mut samples = segment.borrow_mut();
            if remaining < samples.len() {
                samples.drain(..remaining);
                break;
            }
            remaining -= samples.len();
            empty += 1;
        }
        self.segments.drain(..empty);
        if let [segment] = self.segments.as_slice() {
            self.ring = segment.clone();
        }
    }

    fn append_recent(&mut self, series: &bkpt_debug_runtime::TraceSeries, count: usize, through: Option<Ns>) {
        self.trim_history(series.len() - count);
        for point in series.recent(count) {
            let time = point.time_us.saturating_mul(1000).min(i64::MAX as u64) as Ns;
            if through.is_some_and(|through| time > through) {
                self.clipped_to_hold = true;
                continue;
            }
            if time < self.last() {
                self.segments.clear();
                self.ring = SampleRing::default();
            }
            if self.segments.is_empty() {
                self.segments.push(self.ring.clone());
            } else if point.segment != self.segment && !self.ring.borrow().is_empty() {
                if self.segments.len() == 1 {
                    // Keep the old segment intact when the flat lookup starts
                    // spanning more than one segment.
                    let joined = self.ring.borrow().clone();
                    self.ring = Rc::new(RefCell::new(joined));
                }
                self.segments.push(SampleRing::default());
            }
            let sample = (time, point.value);
            self.ring.borrow_mut().push_back(sample);
            if let Some(tail) = self.segments.last().filter(|_| self.segments.len() > 1) {
                tail.borrow_mut().push_back(sample);
            }
            self.segment = point.segment;
        }
        self.total = series.total;
    }

    pub(crate) fn recorded(id:u64,key:String,label:String,points:Vec<Vec<(Ns,f64)>>)->Self {
        let total=points.iter().map(Vec::len).sum::<usize>() as u64;
        let segments:Vec<SampleRing>=points.into_iter().map(|points|Rc::new(RefCell::new(points.into_iter().collect()))).collect();
        let ring=Rc::new(RefCell::new(segments.iter().flat_map(|segment|segment.borrow().iter().copied().collect::<Vec<_>>()).collect()));
        Self {id,key,label,clock:"recording-observation".into(),clock_label:"Recorded observation time",source:SharedString::default(),gaps:segments.len()>1,segments,ring,stamp:"Recorded probe sample".into(),total,segment:0,origin:"recording".into(),clipped_to_hold:false,clock_epoch:0,color:gpui::rgb(0x58b6e8),recorded_readout:None,recorded_categorical:false,recorded_sequence_bound:false}
    }
    /// A one-segment signal over `ring` for painter tests; identity fields are placeholders.
    #[cfg(test)]
    pub fn test_only(ring: SampleRing) -> Signal {
        Signal {
            id: 1,
            key: "test".into(),
            label: "test".into(),
            clock: "test".into(),
            clock_label: "test",
            source: SharedString::default(),
            segments: vec![ring.clone()],
            ring,
            stamp: String::new(),
            total: 0,
            segment: 0,
            origin: String::new(),
            clipped_to_hold: false,
            clock_epoch: 0,
            color: gpui::rgb(0xffffff),
            gaps: false,
            recorded_readout: None,
            recorded_categorical: false,
            recorded_sequence_bound: false,
        }
    }
    pub fn typed(&self, ring: SampleRing, cursor: Option<Ns>) -> TypedSeries {
        let value = match cursor {
            Some(time) => self.value_at(time),
            None => ring.borrow().back().map(|sample| sample.1),
        };
        TypedSeries::observed(ring, self.label.clone(), self.color, value, crate::trace_chart_types::fmt_val)
    }
    pub fn last(&self) -> Ns {
        self.ring.borrow().back().map_or(0, |p| p.0)
    }
    fn recorded_task_sample(&self, at: Ns) -> Option<(Ns, f64)> {
        let samples = self.segments.iter().rev().find_map(|segment| {
            let samples = segment.borrow();
            (samples.front()?.0 <= at && at <= samples.back()?.0).then_some(samples)
        })?;
        let last = samples.partition_point(|(time, _)| *time <= at).checked_sub(1)?;
        let cached = samples[last];
        if let Some((cursor, exact)) = self.recorded_readout {
            if cursor == at {
                // A seek can cover only a bounded sample window. Trust its sample inside
                // this run, including a sequence-specific selection within a batch.
                if let Some(sample) = exact.filter(|(time, _)| *time >= samples[0].0 && *time <= at) {
                    return Some(sample);
                }
                // An observation delivered exactly at a sequence boundary can belong
                // to a later record at the same time. Only fallback to earlier evidence.
                if cached.0 == at && self.recorded_sequence_bound {
                    let before = samples.partition_point(|(time, _)| *time < at);
                    return before.checked_sub(1).map(|previous| samples[previous]);
                }
            }
        }
        Some(cached)
    }
    pub fn value_at(&self, at: Ns) -> Option<f64> {
        if self.recorded_categorical {
            return self.recorded_task_sample(at).map(|(_, value)| value);
        }
        if let Some((cursor, exact)) = self.recorded_readout {
            if at == cursor { return exact.map(|(_,value)| value); }
            // The overview is for painting, not evidence of intermediate values.
            let ring = self.ring.borrow();
            return ring.binary_search_by_key(&at, |point| point.0).ok().map(|index| ring[index].1);
        }
        // Toolkit batches can deliver the end of one acquisition segment and the
        // start of another at the same observation time. The newest sample wins.
        self.segments.iter().rev().find_map(|r| {
            let r = r.borrow();
            let first = r.front()?.0;
            let last = r.back()?.0;
            // No fabricated value inside a loss gap or outside retained history.
            (at >= first && at <= last)
                .then(|| crate::trace_chart_types::value_at(&r, at))
                .flatten()
        })
    }
    pub fn readout(&self, style: &Style, cursor: Option<Ns>) -> String {
        let sample = match cursor {
            Some(time) if self.recorded_categorical => self.recorded_task_sample(time),
            Some(time) if self.recorded_readout.is_some_and(|(cursor,_)|cursor==time) => self.recorded_readout.and_then(|(_,value)|value),
            Some(time) => self.value_at(time).map(|value| (time, value)),
            None => self.ring.borrow().back().copied(),
        };
        sample.map(|(time, value)| {
            if style.kind == ChartType::Rtos {
                style.names.as_deref().unwrap_or(&EnumNames::default()).task_label(Some(time), value as i64)
            } else {
                crate::trace_chart_types::fmt_val(value)
            }
        }).unwrap_or_else(|| "—".into())
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Style {
    pub kind: ChartType,
    pub linear: bool,
    pub area: bool,
    pub stats: bool,
    pub normalized: bool,
    /// Names for the values of an enum lane, supplied by whoever knows them
    /// (the RTOS inventory for a task pointer). Session state, never saved.
    #[serde(skip)]
    pub names: Option<std::rc::Rc<EnumNames>>,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            kind: ChartType::Graph,
            linear: false,
            area: true,
            stats: false,
            normalized: false,
            names: None,
        }
    }
}
pub struct Charts {
    /// Full and compact replay both have a bounded view of the session.
    pub(crate) replay_axis: Option<Rc<crate::replay_axis::ReplayAxis>>,
    pub layout: Layout<u64>,
    pub signals: BTreeMap<u64, Signal>,
    pub styles: BTreeMap<u64, Style>,
    pub hidden: BTreeSet<u64>,
    pub span: Ns,
    pub ends: BTreeMap<String, Ns>,
    retained: BTreeMap<String, (Ns, Ns)>,
    held_through: BTreeMap<String, Ns>,
    pub(crate) preset_span: bool,
    check_released_cursor: bool,
    pub cursor: Option<(String, Ns)>,
    pub hovered_tile: Option<u64>,
    pub pinned: bool,
    pub message: Option<String>,
    pub selected: BTreeMap<u64, u64>,
    pub drag_edge: Option<(u64, Option<DropEdge>)>,
    pub selection: Option<(String, Ns, Ns)>,
    next_id: u64,
    pub saved: BTreeMap<String, SavedCharts>,
    workspace: String,
    pending: Option<SavedCharts>,
    /// The layout `pending` held when it was restored, for signals that arrive later.
    restored: Option<SavedCharts>,
    instruments: BTreeMap<String, InstrumentSeries>,
    instrument_origin: Option<i64>,
    /// Chart types asked for series not recorded yet, by reading and place
    /// (see `SeriesPlace`); the new series of that reading at that place
    /// takes its type.
    wanted_kinds: BTreeMap<SeriesPlace, ChartType>,
    /// A chart type changed outside a menu, so the layout should be saved.
    unsaved_style: bool,
}
/// The series of one reading at one place. A bench series key is the
/// reading (instrument, channel and quantity, each ended by U+001F), then
/// its unit, U+001F and the place. The same reading on another place, as
/// after a lead moved, is another series.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SeriesPlace {
    pub(crate) reading: String,
    pub(crate) place: String,
}
impl SeriesPlace {
    pub(crate) fn holds(&self, key: &str) -> bool {
        key.strip_prefix(self.reading.as_str())
            .and_then(|rest| rest.split_once('\u{1f}'))
            .is_some_and(|(_, place)| place == self.place)
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SavedCharts {
    layout: va_gpui_kit::saved_layout::SavedLayout<String>,
    styles: BTreeMap<String, Style>,
    hidden: BTreeSet<String>,
}
impl SavedCharts {
    pub fn validate(&self) -> Result<(), String> {
        self.layout.items()?;
        if self.styles.len() > 256 || self.hidden.len() > 256 {
            return Err("Too many saved trace signals".into());
        }
        Ok(())
    }
}
impl Default for Charts {
    fn default() -> Self {
        Self {
            replay_axis: None,
            layout: Layout::empty(),
            signals: BTreeMap::new(),
            styles: BTreeMap::new(),
            hidden: BTreeSet::new(),
            span: 10_000_000_000,
            ends: BTreeMap::new(),
            retained: BTreeMap::new(),
            held_through: BTreeMap::new(),
            preset_span: false,
            check_released_cursor: false,
            cursor: None,
            hovered_tile: None,
            pinned: false,
            message: None,
            selected: BTreeMap::new(),
            drag_edge: None,
            selection: None,
            next_id: 1,
            saved: BTreeMap::new(),
            workspace: String::new(),
            pending: None,
            restored: None,
            instruments: BTreeMap::new(),
            instrument_origin: None,
            wanted_kinds: BTreeMap::new(),
            unsaved_style: false,
        }
    }
}
impl Charts {
    pub fn preferences(&self) -> BTreeMap<String, SavedCharts> {
        let mut saved = self.saved.clone();
        if !self.workspace.is_empty() && !self.signals.is_empty() {
            saved.insert(self.workspace.clone(), self.capture_keeping_pending());
        }
        saved
    }
    /// While a session's layout waits for its watches, its geometry and the
    /// entries for its absent signals stay saved under the instrument charts.
    fn capture_keeping_pending(&self) -> SavedCharts {
        let current = self.capture();
        let Some(pending) = &self.pending else { return current };
        let present: BTreeSet<&String> = self.signals.values().map(|signal| &signal.key).collect();
        let mut styles = pending.styles.clone();
        styles.retain(|key, _| !present.contains(key));
        styles.extend(current.styles.iter().map(|(key, style)| (key.clone(), style.clone())));
        let mut hidden: BTreeSet<String> = pending.hidden.iter().filter(|key| !present.contains(key)).cloned().collect();
        hidden.extend(current.hidden.iter().cloned());
        let merged = SavedCharts { layout: pending.layout.clone(), styles, hidden };
        if merged.validate().is_ok() { merged } else { current }
    }
    pub(crate) fn carry_instruments_from(&mut self, mut previous: Charts) {
        self.instruments = std::mem::take(&mut previous.instruments);
        for series in self.instruments.values_mut() {
            series.signal = None;
        }
        self.instrument_origin = previous.instrument_origin;
        self.wanted_kinds = std::mem::take(&mut previous.wanted_kinds);
    }
    /// A signal that arrives after the saved layout was restored still takes
    /// its saved style, hidden flag and chart.
    fn apply_saved_entry(&mut self, id: u64) {
        let Some(signal) = self.signals.get(&id) else { return };
        let Some(saved) = self.pending.as_ref().or(self.restored.as_ref()) else { return };
        let style = saved.styles.get(&signal.key).cloned();
        let hidden = saved.hidden.contains(&signal.key);
        let tile = if hidden { None } else {
            saved_tile_items(saved.layout.root.as_ref(), &signal.key).and_then(|items| items.iter().find_map(|key| {
                let other = self.signals.values().find(|other| &other.key == key && other.id != id && other.clock == signal.clock)?;
                self.tile_for(other.id)
            }))
        };
        if let Some(style) = style {
            self.styles.insert(id, style);
        }
        if hidden {
            self.layout.close(id);
            self.hidden.insert(id);
        } else if let Some(tile) = tile {
            self.layout.move_to_tile(id, tile);
        }
    }
    fn capture(&self) -> SavedCharts {
        SavedCharts {
            layout: va_gpui_kit::saved_layout::SavedLayout::capture(&self.layout, |id| {
                self.signals[id].key.clone()
            }),
            styles: self
                .signals
                .iter()
                .map(|(id, s)| {
                    (
                        s.key.clone(),
                        self.styles.get(id).cloned().unwrap_or_default(),
                    )
                })
                .collect(),
            hidden: self
                .hidden
                .iter()
                .filter_map(|id| self.signals.get(id).map(|s| s.key.clone()))
                .collect(),
        }
    }
    pub fn sync(&mut self, workspace: &str, states: &BTreeMap<CoreRole, LiveWatches>, p: &Palette) {
        if self.workspace != workspace {
            let saved = self.preferences();
            let previous = std::mem::take(self);
            self.carry_instruments_from(previous);
            self.saved = saved;
            self.workspace = workspace.into();
            self.pending = self.saved.get(workspace).cloned();
        }
        if states.is_empty() && !self.instruments.is_empty() {
            // Instrument charts stay; the ending session's layout waits for its watches.
            if self.signals.values().any(|signal| signal.origin != INSTRUMENT_ORIGIN) {
                let saved = self.capture_keeping_pending();
                self.saved.insert(workspace.into(), saved.clone());
                self.pending = Some(saved);
            }
        } else if states.is_empty() {
            if !self.signals.is_empty() {
                let saved = self.capture();
                self.saved.insert(workspace.into(), saved.clone());
                self.pending = Some(saved);
                self.signals.clear();
                self.layout = Layout::empty();
                self.styles.clear();
                self.hidden.clear();
                self.cursor = None;
                self.hovered_tile = None;
                self.pinned = false;
                self.ends.clear();
                self.retained.clear();
                self.held_through.clear();
                self.selection = None;
            }
            return;
        }
        // A signal keeps its place in the colour order, in the colours of the theme shown now.
        for (id, signal) in self.signals.iter_mut().filter(|(_, signal)| signal.origin != "recording") {
            signal.color = signal_color(p, *id);
        }
        let mut seen = BTreeSet::new();
        let mut samples_changed = false;
        for (role, state) in states {
            let mut slot_tile = None;
            for row in state.rows.iter().filter(|r| r.intent.graph).take(256) {
                let intent = &row.intent;
                let mut key = serde_json::to_string(&(
                    role,
                    &intent.image,
                    &intent.elf,
                    &intent.name,
                    intent.scalar,
                ))
                .unwrap();
                if let Some(peripheral) = &intent.peripheral {
                    key.push_str(&serde_json::to_string(peripheral).unwrap());
                }
                let id = self
                    .signals
                    .values()
                    .find(|s| s.key == key)
                    .map(|s| s.id)
                    .unwrap_or_else(|| {
                        let id = self.next_id;
                        self.next_id += 1;
                        self.layout.append_bottom(id);
                        if intent.rtos.as_ref().is_some_and(|b| b.slot.is_some()) {
                            if let Some(tile) = slot_tile { self.layout.move_to_tile(id, tile); }
                        }
                        id
                    });
                if slot_tile.is_none() && intent.rtos.as_ref().is_some_and(|b| b.slot.is_some()) {
                    slot_tile = self.tile_for(id);
                }
                seen.insert(id);
                let trace_clock = row
                    .hardware_value
                    .as_ref()
                    .is_some_and(|v| v.event.timestamp_valid);
                let clock_label = if !intent.source.hardware() {
                    "Probe samples · acquisition clock"
                } else if trace_clock {
                    "Hardware events · trace clock"
                } else {
                    "Hardware events · host arrival"
                };
                let clock = acquisition_clock(role, state, row);
                let origin = format!("{:?}:{:?}", state.context, intent.source);
                if let Some(old) = self.signals.get(&id).filter(|s| s.clock == clock && self.is_held(&clock)) {
                    if old.origin == origin && old.total <= row.series.total && old.clock_epoch == row.series.clock_epoch {
                        continue;
                    }
                    self.held_through.remove(&clock);
                    self.ends.remove(&clock);
                }
                let stamp = format!(
                    "{:?}:{:?}:{}:{}:{}:{:?}",
                    state.context,
                    intent.source,
                    row.series.total,
                    row.series.evicted,
                    row.series.segment,
                    row.series.last()
                );
                if self
                    .signals
                    .get(&id)
                    .is_some_and(|s| !s.clipped_to_hold && s.clock_epoch == row.series.clock_epoch && s.stamp == stamp && s.clock == clock)
                {
                    continue;
                }
                let degraded = row.hardware_value.as_ref()
                    .is_some_and(|value| value.event.degraded || value.event.loss_epoch > 0);
                samples_changed = true;
                if let Some(old) = self.signals.get_mut(&id) {
                    let delta = row.series.total.saturating_sub(old.total) as usize;
                    if !old.clipped_to_hold && old.origin == origin
                        && old.clock == clock
                        && old.clock_epoch == row.series.clock_epoch
                        && old.total <= row.series.total
                        && delta <= row.series.len()
                    {
                        old.append_recent(&row.series, delta, None);
                        old.gaps = degraded || old.segments.len() > 1;
                        old.stamp = stamp;
                        continue;
                    }
                }
                let mut signal = Signal {
                    id,
                    key,
                    label: format!("{} · {} · {}", role.0, intent.image, intent.name),
                    clock,
                    clock_label,
                    source: SharedString::default(),
                    gaps: degraded,
                    segments: Vec::new(),
                    ring: Rc::new(RefCell::new(VecDeque::with_capacity(row.series.len()))),
                    stamp,
                    origin,
                    total: 0,
                    segment: 0,
                    clipped_to_hold: false,
                    clock_epoch: row.series.clock_epoch,
                    color: signal_color(p, id),
                    recorded_readout: None,
                    recorded_categorical: false,
                    recorded_sequence_bound: false,
                };
                let through = self.held_through.get(&signal.clock).copied();
                if through.is_some() && row.series.clock_epoch != 0 {
                    // This watch was first graphed after the hold. With a clock
                    // rewind in its own history we cannot date it against that hold.
                    signal.clipped_to_hold = true;
                    signal.total = row.series.total;
                } else {
                    let current_epoch = row.series.total.saturating_sub(row.series.clock_epoch);
                    let count = (row.series.len() as u64).min(current_epoch) as usize;
                    signal.append_recent(&row.series, count, through);
                }
                signal.gaps |= signal.segments.len() > 1;
                self.signals.insert(id, signal);
            }
        }
        let mut added_instruments = Vec::new();
        if !self.instruments.is_empty() {
            samples_changed |= self.sync_instruments(&mut seen, &mut added_instruments, p);
        }
        let removed: Vec<_> = self
            .signals
            .keys()
            .filter(|id| !seen.contains(id))
            .copied()
            .collect();
        for id in removed {
            samples_changed = true;
            self.layout.close(id);
            self.signals.remove(&id);
            self.styles.remove(&id);
            self.hidden.remove(&id);
        }
        if !added_instruments.is_empty() {
            for id in added_instruments {
                self.apply_saved_entry(id);
            }
            let arrived: Vec<(u64, ChartType)> = self
                .instruments
                .values_mut()
                .filter_map(|series| Some((series.signal?, series.kind_on_arrival.take()?)))
                .collect();
            for (id, kind) in arrived {
                self.set_kind(id, kind);
                self.unsaved_style = true;
            }
        }
        // Instrument charts alone must not consume the layout saved for a session's watches.
        if self.pending.is_some() && self.signals.values().any(|signal| signal.origin != INSTRUMENT_ORIGIN) {
            if let Some(saved) = self.pending.take() {
                if let Ok(layout) = saved
                    .layout
                    .restore(|key| self.signals.values().find(|s| &s.key == key).map(|s| s.id))
                {
                    self.layout = layout;
                    for (id, s) in &self.signals {
                        // Instrument signals took their saved entry on arrival and may have been edited since.
                        if s.origin != INSTRUMENT_ORIGIN {
                            if let Some(style) = saved.styles.get(&s.key) {
                                self.styles.insert(*id, style.clone());
                            }
                            if saved.hidden.contains(&s.key) {
                                self.hidden.insert(*id);
                            }
                        }
                        if self.hidden.contains(id) {
                            self.layout.close(*id);
                        } else if !self.layout.is_open(*id) {
                            self.layout.append_bottom(*id);
                        }
                    }
                }
                self.restored = Some(saved);
            }
        }
        // Reconfigured acquisition domains can invalidate a previously valid overlay.
        for tile in self.layout.tile_ids() {
            let ids = self.layout.tile_items(tile).unwrap_or_default();
            if let Some(first) = ids.first().and_then(|id| self.signals.get(id)) {
                let clock = first.clock.clone();
                for id in ids.into_iter().skip(1) {
                    if self.signals[&id].clock != clock {
                        self.layout.close(id);
                        self.layout.append_bottom(id);
                    }
                }
            }
        }
        if samples_changed {
            self.update_retained_ranges();
        }
        self.held_through.retain(|clock, _| self.signals.values().any(|signal| &signal.clock == clock));
        if std::mem::take(&mut self.check_released_cursor) {
            let retained = |clock: &String, time: Ns| self.retained.get(clock)
                .is_some_and(|(first, last)| (*first..=*last).contains(&time));
            if self.cursor.as_ref().is_some_and(|(clock, time)| !retained(clock, *time)) {
                self.cursor = None;
                self.pinned = false;
            }
            if self.selection.as_ref().is_some_and(|(clock, a, b)| !retained(clock, *a) || !retained(clock, *b)) {
                self.selection = None;
            }
        }
        self.ends
            .retain(|k, _| self.signals.values().any(|s| &s.clock == k));
        if self
            .cursor
            .as_ref()
            .is_some_and(|(k, _)| !self.signals.values().any(|s| &s.clock == k))
        {
            self.cursor = None;
            self.pinned = false;
        }
        // A later session can reuse a clock name; an ended clock's range must not reappear there.
        if self
            .selection
            .as_ref()
            .is_some_and(|(clock, _, _)| !self.signals.values().any(|s| &s.clock == clock))
        {
            self.selection = None;
        }
        if self.hovered_tile.is_some_and(|tile| self.layout.tile_items(tile).is_none()) {
            self.hovered_tile = None;
        }
    }
    pub fn window(&self, s: &Signal) -> (Ns, Ns) {
        self.clock_window(&s.clock, 0)
    }
    /// Stores one reading; `Ok(false)` when nothing visible changed.
    pub(crate) fn record_instrument_sample(&mut self, sample: &InstrumentSample) -> Result<bool, String> {
        if !sample.value.is_finite() {
            return Err(format!("{} reading is not a finite number", sample.label));
        }
        if !self.instruments.contains_key(&sample.key) && self.instruments.len() >= INSTRUMENT_SERIES_LIMIT {
            return Err(format!("Traces can show at most {INSTRUMENT_SERIES_LIMIT} instrument series"));
        }
        let label = if sample.unit.is_empty() { sample.label.clone() } else { format!("{} ({})", sample.label, sample.unit) };
        let origin = *self.instrument_origin.get_or_insert(sample.unix_ns);
        let time = sample.unix_ns.saturating_sub(origin);
        let wanted = if self.instruments.contains_key(&sample.key) {
            None
        } else {
            self.wanted_kinds.keys().find(|wanted| wanted.holds(&sample.key)).cloned()
        };
        let series = self.instruments.entry(sample.key.clone()).or_insert_with(|| InstrumentSeries {
            signal_key: format!("instrument:{}", sample.key),
            label: String::new(),
            source: SharedString::default(),
            samples: VecDeque::new(),
            total: 0,
            signal: None,
            kind_on_arrival: None,
        });
        // A series keeps the label it was created with, so earlier samples are never relabelled.
        let created = series.label.is_empty();
        if created {
            series.label = label;
            series.source = sample.source.clone().into();
            series.kind_on_arrival = wanted.and_then(|wanted| self.wanted_kinds.remove(&wanted));
        }
        if series.samples.back().is_some_and(|(last, _)| time <= *last) {
            return Ok(created);
        }
        if series.samples.len() >= INSTRUMENT_SAMPLE_LIMIT {
            series.samples.pop_front();
        }
        series.samples.push_back((time, sample.value));
        series.total += 1;
        Ok(true)
    }
    pub(crate) fn forget_instrument_series(&mut self, key: &str) -> bool {
        let Some(series) = self.instruments.remove(key) else { return false };
        if self.instruments.is_empty() {
            // The next reading starts a new axis instead of dating itself from a forgotten one.
            self.instrument_origin = None;
        }
        if let Some(id) = series.signal.filter(|id| self.signals.get(id).is_some_and(|signal| signal.key == series.signal_key)) {
            self.layout.close(id);
            self.signals.remove(&id);
            self.styles.remove(&id);
            self.hidden.remove(&id);
            self.update_retained_ranges();
        }
        // With no session, no later sync would clean up; a new series must not inherit this view.
        if !self.signals.values().any(|signal| signal.clock == INSTRUMENT_CLOCK) {
            self.held_through.remove(INSTRUMENT_CLOCK);
            self.ends.remove(INSTRUMENT_CLOCK);
            if self.cursor.as_ref().is_some_and(|(clock, _)| clock == INSTRUMENT_CLOCK) {
                self.cursor = None;
                self.pinned = false;
            }
            if self.selection.as_ref().is_some_and(|(clock, _, _)| clock == INSTRUMENT_CLOCK) {
                self.selection = None;
            }
        }
        true
    }
    #[cfg(test)]
    pub(crate) fn has_instrument_series(&self, key: &str) -> bool {
        self.instruments.contains_key(key)
    }
    /// The chart type of one signal, as its tile's type menu sets it.
    pub(crate) fn set_kind(&mut self, id: u64, kind: ChartType) {
        self.styles.entry(id).or_default().kind = kind;
    }
    pub(crate) fn holds_instrument_series(&self, series: &SeriesPlace) -> bool {
        self.instruments.keys().any(|key| series.holds(key))
    }
    /// Sets the chart type of the instrument series of one reading at one
    /// place, in every unit it was read in. With none and `keep_for_new`,
    /// the next such series takes it.
    pub(crate) fn set_instrument_kind(&mut self, wanted: &SeriesPlace, kind: ChartType, keep_for_new: bool) -> Result<(), String> {
        let mut shown = Vec::new();
        let mut matched = false;
        for (_, series) in self.instruments.iter_mut().filter(|(key, _)| wanted.holds(key)) {
            matched = true;
            match series.signal.filter(|id| self.signals.get(id).is_some_and(|signal| signal.key == series.signal_key)) {
                Some(id) => shown.push(id),
                None => series.kind_on_arrival = Some(kind),
            }
        }
        for id in shown {
            self.set_kind(id, kind);
        }
        if matched || !keep_for_new {
            return Ok(());
        }
        if !self.wanted_kinds.contains_key(wanted) && self.wanted_kinds.len() >= INSTRUMENT_SERIES_LIMIT {
            return Err(format!("At most {INSTRUMENT_SERIES_LIMIT} chart types can wait for their series"));
        }
        self.wanted_kinds.insert(wanted.clone(), kind);
        Ok(())
    }
    /// Drops the chart types still waiting for a first series of these
    /// readings: their watch ended without one.
    pub(crate) fn forget_waiting_kinds(&mut self, readings: &[String]) {
        self.wanted_kinds.retain(|wanted, _| !readings.contains(&wanted.reading));
    }
    /// Each instrument series by key with the chart type it is drawn with,
    /// or will be once Traces shows it.
    pub(crate) fn instrument_kinds(&self) -> Vec<(String, ChartType)> {
        let saved = self.pending.as_ref().or(self.restored.as_ref());
        self.instruments
            .iter()
            .map(|(key, series)| {
                let shown = series
                    .signal
                    .filter(|id| self.signals.get(id).is_some_and(|signal| signal.key == series.signal_key));
                let kind = match shown {
                    Some(id) => self.styles.get(&id).map(|style| style.kind),
                    None => series
                        .kind_on_arrival
                        .or_else(|| saved.and_then(|saved| saved.styles.get(&series.signal_key)).map(|style| style.kind)),
                };
                (key.clone(), kind.unwrap_or(ChartType::Graph))
            })
            .collect()
    }
    pub(crate) fn take_unsaved_style(&mut self) -> bool {
        std::mem::take(&mut self.unsaved_style)
    }
    /// Copies only the readings each signal has not shown yet.
    fn sync_instruments(&mut self, seen: &mut BTreeSet<u64>, added: &mut Vec<u64>, p: &Palette) -> bool {
        let mut changed = false;
        let through = self.held_through.get(INSTRUMENT_CLOCK).copied();
        for series in self.instruments.values_mut() {
            let current = series.signal.filter(|id| self.signals.get(id).is_some_and(|signal| signal.key == series.signal_key));
            let id = match current {
                Some(id) => id,
                None => {
                    // Replayed charts insert ids of their own, which can be at or past `next_id`.
                    let mut id = self.next_id;
                    while self.signals.contains_key(&id) || self.layout.is_open(id) {
                        id += 1;
                    }
                    self.next_id = id + 1;
                    self.layout.append_bottom(id);
                    added.push(id);
                    id
                }
            };
            series.signal = Some(id);
            seen.insert(id);
            if let Some(signal) = self.signals.get_mut(&id).filter(|signal| signal.key == series.signal_key) {
                if signal.label != series.label {
                    signal.label.clone_from(&series.label);
                }
                if through.is_some() {
                    continue;
                }
                let delta = series.total.saturating_sub(signal.total) as usize;
                if !signal.clipped_to_hold && delta == 0 {
                    continue;
                }
                if !signal.clipped_to_hold && delta <= series.samples.len() {
                    let mut ring = signal.ring.borrow_mut();
                    ring.extend(series.samples.range(series.samples.len() - delta..).copied());
                    let expired = ring.len().saturating_sub(INSTRUMENT_SAMPLE_LIMIT);
                    ring.drain(..expired);
                    drop(ring);
                    signal.total = series.total;
                    changed = true;
                    continue;
                }
            }
            let ring: VecDeque<_> = series.samples.iter().copied()
                .filter(|(time, _)| through.is_none_or(|through| *time <= through)).collect();
            let clipped_to_hold = ring.len() < series.samples.len();
            let ring = Rc::new(RefCell::new(ring));
            self.signals.insert(id, Signal {
                id,
                key: series.signal_key.clone(),
                label: series.label.clone(),
                clock: INSTRUMENT_CLOCK.into(),
                clock_label: INSTRUMENT_CLOCK_LABEL,
                source: series.source.clone(),
                segments: vec![ring.clone()],
                ring,
                stamp: String::new(),
                total: series.total,
                segment: 0,
                origin: INSTRUMENT_ORIGIN.into(),
                clipped_to_hold,
                clock_epoch: 0,
                color: signal_color(p, id),
                gaps: false,
                recorded_readout: None,
                recorded_categorical: false,
                recorded_sequence_bound: false,
            });
            changed = true;
        }
        changed
    }
    pub(crate) fn update_retained_ranges(&mut self) {
        self.retained.clear();
        for signal in self.signals.values() {
            if self.hidden.contains(&signal.id) || signal.clock == crate::debug_timeline::RECORDING_CLOCK {
                continue;
            }
            let samples = signal.ring.borrow();
            if let (Some(first), Some(last)) = (samples.front(), samples.back()) {
                if let Some((oldest, newest)) = self.retained.get_mut(&signal.clock) {
                    *oldest = (*oldest).min(first.0);
                    *newest = (*newest).max(last.0);
                } else {
                    self.retained.insert(signal.clock.clone(), (first.0, last.0));
                }
            }
        }
    }
    pub(crate) fn retained_durations(&self) -> Option<(Ns, Ns)> {
        let mut durations = self.retained.values().map(|(first, last)| last.saturating_sub(*first));
        let first = durations.next()?;
        Some(durations.fold((first, first), |(min, max), duration| (min.min(duration), max.max(duration))))
    }
    pub(crate) fn has_retained_samples(&self, clock: &str) -> bool {
        self.retained.contains_key(clock)
    }
    pub(crate) fn is_held(&self, clock: &str) -> bool { self.held_through.contains_key(clock) }
    pub(crate) fn holding_history(&self) -> bool { !self.held_through.is_empty() }
    pub(crate) fn partially_held(&self) -> bool {
        self.holding_history() && self.retained.keys().any(|clock| !self.is_held(clock))
    }
    pub(crate) fn hold_clock(&mut self, clock: &str) {
        if let Some(&(_, last)) = self.retained.get(clock).filter(|_| !self.is_held(clock)) {
            self.held_through.insert(clock.to_owned(), last);
        }
    }
    pub(crate) fn hold_all(&mut self) {
        for (clock, (_, last)) in &self.retained {
            self.held_through.entry(clock.clone()).or_insert(*last);
        }
    }
    pub(crate) fn follow_live(&mut self) {
        self.held_through.clear();
        self.ends.clear();
        self.check_released_cursor = true;
    }
    pub(crate) fn select_span(&mut self, span: Ns) {
        self.span = span;
        self.preset_span = true;
    }
    fn retained_window(&self, clock: &str, end: Option<Ns>) -> Option<(Ns, Ns)> {
        let &(first, last) = self.retained.get(clock)?;
        if self.preset_span && end.is_none() && !self.is_held(clock) {
            return Some((last.saturating_sub(self.span), last));
        }
        // Painters need a positive interval even when only one sample has arrived.
        let span = self.span.min(last.saturating_sub(first)).max(1);
        let end = end.unwrap_or(last).clamp(first.saturating_add(span).min(last), last);
        Some((end.saturating_sub(span), end))
    }

    pub(crate) fn recording_axis(&self, clock: &str) -> Option<&crate::replay_axis::ReplayAxis> {
        if clock == crate::debug_timeline::RECORDING_CLOCK { self.replay_axis.as_deref() } else { None }
    }
    pub(crate) fn display_time(&self, clock: &str, raw: Ns) -> Ns {
        self.recording_axis(clock).map_or(raw, |axis| axis.display(raw))
    }
    pub(crate) fn raw_time(&self, clock: &str, display: Ns) -> Ns {
        self.recording_axis(clock).map_or(display, |axis| axis.raw(display))
    }
    pub(crate) fn follow_recording_cursor(&mut self, raw: Ns) {
        let clock = crate::debug_timeline::RECORDING_CLOCK;
        self.ends.insert(clock.into(), self.display_time(clock, raw));
    }
    pub fn clock_window(&self, clock: &str, fallback_end: Ns) -> (Ns, Ns) {
        if let Some(axis) = self.recording_axis(clock) {
            let (first, last) = axis.bounds();
            if first == last { return (first, last); }
            let end = self.ends.get(clock).copied().unwrap_or(last).clamp(first.saturating_add(1), last);
            // At the beginning of a followed replay the observed prefix may be shorter than the preset.
            return (end.saturating_sub(self.span.max(1)).max(first), end);
        }
        if let Some(window) = self.retained_window(clock, self.ends.get(clock).copied()) {
            return window;
        }
        let end = self.ends.get(clock).copied().unwrap_or_else(|| {
            self.signals
                .values()
                .filter(|v| v.clock == clock)
                .map(Signal::last)
                .max()
                .unwrap_or(fallback_end)
        });
        (end.saturating_sub(self.span), end)
    }
    pub fn set_window_end(&mut self, clock: &str, end: Ns) {
        let end = if let Some(axis) = self.recording_axis(clock) {
            let (first, last) = axis.bounds();
            end.clamp(first.saturating_add(self.span.max(1)).min(last), last)
        } else { self.retained_window(clock, Some(end)).map_or(end, |(_, end)| end) };
        self.ends.insert(clock.into(), end);
    }
    pub fn dock(&mut self, id: u64, tile: u64, edge: Option<DropEdge>) {
        if !self.signals.contains_key(&id) || self.layout.tile_items(tile).is_none() {
            return;
        }
        if edge.is_none()
            && self
                .layout
                .tile_items(tile)
                .unwrap_or_default()
                .iter()
                .any(|other| {
                    self.signals
                        .get(other)
                        .is_some_and(|s| s.clock != self.signals[&id].clock)
                })
        {
            self.message=Some("These signals use different clocks. Keep them in separate charts until their clocks can be correlated.".into());
            return;
        }
        if self.hidden.remove(&id) {
            self.update_retained_ranges();
        }
        self.message = None;
        if let Some(edge) = edge {
            self.layout.split_with(id, tile, edge);
        } else {
            self.layout.move_to_tile(id, tile);
        }
    }
    pub(crate) fn tile_for(&self, id: u64) -> Option<u64> {
        self.layout.tile_ids().into_iter().find(|tile|
            self.layout.tile_items(*tile).is_some_and(|items| items.contains(&id)))
    }
    /// Move one overlay member immediately below its current chart. A signal
    /// already on its own row stays put, without replacing its tile identity.
    pub fn separate(&mut self, id: u64) {
        let Some(tile) = self.tile_for(id) else { return };
        if self.layout.tile_items(tile).is_none_or(|items| items.len() < 2) {
            return;
        }
        self.dock(id, tile, Some(DropEdge::Bottom));
        if self.selected.get(&tile) == Some(&id) {
            self.selected.remove(&tile);
        }
        if let Some(new_tile) = self.tile_for(id) {
            self.selected.insert(new_tile, id);
        }
        self.drag_edge = None;
    }
    pub fn zoom(&mut self, clock: &str, start: Ns, end: Ns, fraction: f64, factor: f64) {
        self.preset_span = false;
        let fraction = fraction.clamp(0., 1.);
        let anchor = start as f64 + (end - start) as f64 * fraction;
        let max_span = self.recording_axis(clock).map_or(3_600_000_000_000, |axis| {
            let (first, last) = axis.bounds();
            (last-first).max(1)
        });
        self.span = ((end - start) as f64 * factor).clamp(max_span.min(1000) as f64, max_span as f64) as Ns;
        if self.has_retained_samples(clock) && !self.is_held(clock) {
            self.ends.remove(clock);
        } else {
            self.set_window_end(clock, (anchor + (1. - fraction) * self.span as f64) as Ns);
        }
    }
    pub fn fit(&mut self) {
        self.ends.clear();
        self.preset_span = false;
        self.span = self.retained_durations().map_or(10_000_000_000, |(_, longest)| longest.max(1000));
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub rms: f64,
    pub count: usize,
}
pub fn stats(ring: &VecDeque<(Ns, f64)>, start: Ns, end: Ns) -> Stats {
    let a = ring.partition_point(|p| p.0 < start);
    let b = ring.partition_point(|p| p.0 <= end);
    if a == b {
        return Stats::default();
    }
    let mut s = Stats {
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
        ..Default::default()
    };
    let mut square = 0.;
    for (_, v) in ring.range(a..b) {
        s.min = s.min.min(*v);
        s.max = s.max.max(*v);
        s.mean += v;
        square += v * v;
        s.count += 1;
    }
    s.mean /= s.count as f64;
    s.rms = (square / s.count as f64).sqrt();
    s
}
pub fn range(s: Stats) -> (f64, f64) {
    if s.count == 0 {
        return (0., 1.);
    }
    let pad = if s.max - s.min < 1e-12 {
        s.max.abs().max(1.) * 0.05
    } else {
        (s.max - s.min) * 0.08
    };
    (s.min - pad, s.max + pad)
}

#[cfg(test)]
mod tests {
    use super::{
        stats, BTreeMap, BTreeSet, ChartType, Charts, CoreRole, LiveWatches, Palette, Rc, SeriesPlace,
        VecDeque, WatchSource, INSTRUMENT_SERIES_LIMIT,
    };
    fn fixture() -> (BTreeMap<CoreRole, LiveWatches>, Palette) {
        let mut states = BTreeMap::new();
        for role in ["m7", "m4"] {
            let mut state = LiveWatches::default();
            for image in ["boot", "app"] {
                let mut series = bkpt_debug_runtime::TraceSeries::default();
                series.push(1000, 1.);
                series.push(2000, 2.);
                series.break_segment();
                series.push(4000, 4.);
                state.rows.push(bkpt_debug_runtime::WatchRow {
                    intent: bkpt_debug_runtime::SymbolWatch {
            peripheral: None, rtos: None,
                        image: image.into(),
                        name: "counter".into(),
                        elf: format!("{role}/{image}.elf").into(),
                        scalar: None,
                        interval_ms: 10, event_interval_ms: 50,
                        enabled: true,
                        source: WatchSource::Poll,
                        graph: true,
                    },
                    value: None,
                    hardware_value: None,
                    series,
                });
            }
            states.insert(role.into(), state);
        }
        (
            states,
            Palette::for_theme(va_gpui_kit::theme::ThemeKind::Dark),
        )
    }
    #[test]
    fn embassy_slots_share_rtos_time_axis_and_keep_independent_bands() {
        let (mut states, palette) = fixture();
        let mut charts = Charts::default();
        let role: CoreRole = "m4".into();
        states.retain(|r, _| *r == role);
        for (index, row) in states.get_mut(&role).unwrap().rows.iter_mut().enumerate() {
            row.intent.name = format!("app::worker[{index}]");
            row.intent.rtos = Some(serde_json::from_value(serde_json::json!({
                "context":{"role":"m4","session":"test","source_revision":1,"identities":{}},
                "incarnation":1,"address":0x20000000 + index * 32,
                "slot":{"image_id":row.intent.image,"name":row.intent.name,"spawned_mask":1,"queued_mask":256}
            })).unwrap());
        }
        charts.sync("project", &states, &palette);
        let tiles = charts.layout.tile_ids();
        assert_eq!(tiles.len(), 1);
        let ids = charts.layout.tile_items(tiles[0]).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(charts.signals[&ids[0]].clock, charts.signals[&ids[1]].clock);
        let slot = states[&role].rows[0].intent.rtos.as_ref().unwrap().slot.as_ref().unwrap();
        let names = super::EnumNames::slot(slot);
        let signal = &charts.signals[&ids[0]];
        assert_eq!(crate::trace_chart_types::enum_lanes(&names, &signal.ring), Some(vec![0]));
        let style = super::Style { kind: ChartType::Rtos, names: Some(Rc::new(names)), ..Default::default() };
        assert_eq!(signal.readout(&style, Some(1_000_000)), "Spawned");
        assert_eq!(signal.readout(&style, Some(2_000_000)), "Unknown");
        assert_eq!(signal.readout(&style, Some(3_000_000)), "\u{2014}");
    }

    #[test]
    fn identities_gaps_and_clock_domains_survive_overlays() {
        let (states, p) = fixture();
        let mut c = Charts::default();
        c.sync("project", &states, &p);
        assert_eq!(c.signals.len(), 4);
        assert_eq!(
            c.signals
                .values()
                .map(|s| s.key.clone())
                .collect::<BTreeSet<_>>()
                .len(),
            4
        );
        let ids: Vec<_> = c.signals.keys().copied().collect();
        let tile = c.layout.tile_ids()[0];
        c.dock(ids[1], tile, None);
        assert_eq!(c.layout.tile_items(tile).unwrap().len(), 2);
        assert_eq!(c.signals[&ids[0]].value_at(3_000_000), None);
        assert_eq!(c.signals[&ids[0]].value_at(1_500_000), Some(1.));
        c.signals.get_mut(&ids[2]).unwrap().clock = "different-core-trace-clock".into();
        c.dock(ids[2], tile, None);
        assert_eq!(c.layout.tile_items(tile).unwrap().len(), 2);
        assert!(c.message.is_some());
    }
    #[test]
    fn separating_overlay_members_preserves_order_history_and_preferences() {
        let (states, p) = fixture();
        let mut c = Charts::default();
        c.sync("project", &states, &p);
        let ids: Vec<_> = c.signals.keys().copied().collect();
        let tile = c.tile_for(ids[0]).unwrap();
        let clock = c.signals[&ids[0]].clock.clone();
        c.signals.get_mut(&ids[2]).unwrap().clock = clock;
        c.dock(ids[1], tile, None);
        c.dock(ids[2], tile, None);
        c.selected.insert(tile, ids[1]);
        c.styles.entry(ids[1]).or_default().kind = ChartType::Gauge;
        let ring = c.signals[&ids[1]].ring.clone();
        let samples = ring.borrow().clone();
        let segments = c.signals[&ids[1]].segments.clone();
        c.separate(ids[1]);
        assert_eq!(c.layout.tile_items(tile).unwrap(), vec![ids[0], ids[2]]);
        let new_tile = c.tile_for(ids[1]).unwrap();
        assert_ne!(new_tile, tile);
        assert_eq!(c.layout.tile_items(new_tile).unwrap(), vec![ids[1]]);
        let tiles = c.layout.tile_ids();
        assert_eq!(tiles.iter().position(|t| *t == new_tile),
            tiles.iter().position(|t| *t == tile).map(|n| n + 1));
        assert!(Rc::ptr_eq(&ring, &c.signals[&ids[1]].ring));
        assert_eq!(*ring.borrow(), samples);
        assert_eq!(c.signals[&ids[1]].segments, segments);
        assert_eq!(c.styles[&ids[1]].kind, ChartType::Gauge);
        assert!(!c.hidden.contains(&ids[1]));
        c.separate(ids[2]);
        let before = serde_json::to_value(&c.layout).unwrap();
        c.separate(ids[0]); // Last member is already on its own row.
        c.separate(ids[1]); // Repeated action preserves tile identity and order.
        c.separate(u64::MAX);
        c.dock(ids[0], u64::MAX, None); // Stale drop cannot remove a signal.
        assert_eq!(serde_json::to_value(&c.layout).unwrap(), before);
        let shown: Vec<_> = c.layout.tile_ids().iter()
            .flat_map(|tile| c.layout.tile_items(*tile).unwrap()).collect();
        assert_eq!(shown.len(), ids.len());
        assert_eq!(shown.into_iter().collect::<BTreeSet<_>>(), ids.into_iter().collect());
        assert!(c.layout.tile_ids().iter().all(|tile| !c.layout.tile_items(*tile).unwrap().is_empty()));
    }
    #[test]
    fn own_chart_edge_detaches_even_when_no_other_row_exists() {
        use va_gpui_kit::layout::DropEdge;
        let (mut states, p) = fixture();
        states.retain(|role, _| role.0 == "m4");
        let mut c = Charts::default();
        c.sync("project", &states, &p);
        let ids: Vec<_> = c.signals.keys().copied().collect();
        let tile = c.tile_for(ids[0]).unwrap();
        c.dock(ids[1], tile, None);
        assert_eq!(c.layout.tile_ids().len(), 1);
        c.dock(ids[1], tile, Some(DropEdge::Bottom));
        assert_eq!(c.layout.tile_ids().len(), 2);
        assert_eq!(c.layout.tile_items(tile).unwrap(), vec![ids[0]]);
        assert_eq!(c.layout.tile_items(c.layout.tile_ids()[1]).unwrap(), vec![ids[1]]);
        c.dock(ids[1], tile, None);
        c.dock(ids[0], tile, Some(DropEdge::Top));
        assert_eq!(c.layout.tile_items(c.layout.tile_ids()[0]).unwrap(), vec![ids[0]]);
        assert_eq!(c.layout.tile_items(tile).unwrap(), vec![ids[1]]);
    }
    #[test]
    fn hiding_a_clock_preserves_its_held_samples_and_manual_window() {
        let (states, palette) = fixture();
        let mut charts = Charts::default();
        charts.sync("project", &states, &palette);
        let clock = charts.signals.values().next().unwrap().clock.clone();
        charts.hold_clock(&clock);
        let window = charts.clock_window(&clock, 0);
        charts.set_window_end(&clock, window.1);
        for signal in charts.signals.values().filter(|signal| signal.clock == clock) {
            charts.hidden.insert(signal.id);
        }
        charts.update_retained_ranges();
        charts.sync("project", &states, &palette);
        assert!(charts.is_held(&clock));
        charts.hidden.clear();
        charts.update_retained_ranges();
        assert_eq!(charts.clock_window(&clock, 0), window);
    }

    #[test]
    fn saved_charts_restore_by_elf_identity_and_do_not_recopy_unchanged_data() {
        let (states, p) = fixture();
        let mut c = Charts::default();
        c.sync("project", &states, &p);
        let id = *c.signals.keys().next().unwrap();
        let key = c.signals[&id].key.clone();
        let ring = c.signals[&id].ring.clone();
        c.styles.entry(id).or_default().kind = ChartType::Gauge;
        c.sync("project", &states, &p);
        assert!(Rc::ptr_eq(&ring, &c.signals[&id].ring));
        c.sync("project", &BTreeMap::new(), &p);
        let saved = c.preferences();
        let bytes = serde_json::to_vec(&saved).unwrap();
        let mut restored = Charts::default();
        restored.saved = serde_json::from_slice(&bytes).unwrap();
        restored.sync("project", &states, &p);
        let id = restored.signals.values().find(|s| s.key == key).unwrap().id;
        assert_eq!(restored.styles[&id].kind, ChartType::Gauge);
    }
    #[test]
    fn zoom_keeps_pointer_time_and_bounds_span() {
        let mut s = Charts::default();
        s.zoom("a", 0, 10000, 0.25, 0.5);
        assert_eq!(s.span, 5000);
        assert_eq!(s.ends["a"], 6250);
        s.zoom("a", 0, 10000, 0., 0.);
        assert_eq!(s.span, 1000);
    }

    #[test]
    fn replay_pan_and_zoom_bound_the_recording_even_when_no_samples_exist() {
        use crate::{debug_timeline::RECORDING_CLOCK as CLOCK, replay_axis::ReplayAxis};
        for intervals in [vec![],vec![(20_000,80_000)]] {
            let mut charts = Charts::default();
            charts.replay_axis = Some(Rc::new(ReplayAxis::new(10_000,100_000,intervals)));
            let (first,last) = charts.replay_axis.as_ref().unwrap().bounds();
            charts.span = 8_000;
            charts.set_window_end(CLOCK,i64::MIN);
            assert_eq!(charts.clock_window(CLOCK,0),(first,first+8_000));
            charts.set_window_end(CLOCK,i64::MAX);
            assert_eq!(charts.clock_window(CLOCK,0),(last-8_000,last));
            charts.zoom(CLOCK,last-8_000,last,0.25,1e6);
            assert_eq!(charts.clock_window(CLOCK,0),(first,last));
            charts.follow_recording_cursor(first+12);
            assert_eq!(charts.clock_window(CLOCK,0),(first,first+12));
            assert_eq!(charts.raw_time("another-clock",42),42);
        }
    }
    #[test]
    fn live_windows_fit_visible_samples_and_clamp_each_acquisition_clock() {
        let (mut states, palette) = fixture();
        let role: CoreRole = "m4".into();
        states.get_mut(&role).unwrap().rows[0].series.push(9000, 9.);
        let mut charts = Charts::default();
        charts.sync("project", &states, &palette);
        let clock = charts.signals.values().find(|signal| signal.last() == 9_000_000).unwrap().clock.clone();
        assert_eq!(charts.retained_durations(), Some((3_000_000, 8_000_000)));
        assert_eq!(charts.clock_window(&clock, 0), (1_000_000, 9_000_000));
        charts.span = 2_000_000;
        charts.set_window_end(&clock, i64::MIN);
        assert_eq!(charts.clock_window(&clock, 0), (1_000_000, 3_000_000));
        charts.set_window_end(&clock, i64::MAX);
        assert_eq!(charts.clock_window(&clock, 0), (7_000_000, 9_000_000));
        charts.fit();
        assert_eq!(charts.span, 8_000_000);
        for signal in charts.signals.values() {
            assert_eq!(charts.window(signal).0, 1_000_000);
        }
        let longest = charts.signals.values().find(|signal| signal.last() == 9_000_000).unwrap().id;
        charts.hidden.insert(longest);
        charts.update_retained_ranges();
        assert_eq!(charts.retained_durations(), Some((3_000_000, 3_000_000)));
        assert_eq!(charts.clock_window(&clock, 0), (1_000_000, 4_000_000));
    }

    #[gpui::test]
    fn wheel_zoom_follows_new_samples_until_history_is_held(cx: &mut gpui::TestAppContext) {
        use gpui::{point, px, size, AppContext, Bounds, Modifiers, ScrollDelta, ScrollEvent};
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let (mut states, palette) = fixture();
            let role = CoreRole("m4".into());
            let charts = workspace.live.trace_ui.charts.get_mut();
            charts.sync("project", &states, &palette);
            let clock = charts.signals.values().find(|s| s.label.starts_with("m4")).unwrap().clock.clone();
            let (start, end) = charts.clock_window(&clock, 0);
            workspace.scroll_trace_window(&clock, start, end, Bounds::new(point(px(0.), px(0.)), size(px(400.), px(80.))),
                &ScrollEvent { position: point(px(50.), px(40.)), modifiers: Modifiers { control: true, ..Default::default() },
                    delta: ScrollDelta::Pixels(point(px(0.), px(50.))), ..Default::default() }, cx);
            let charts = workspace.live.trace_ui.charts.get_mut();
            assert!(!charts.is_held(&clock));
            let width = charts.span;
            assert!(width < end - start);
            states.get_mut(&role).unwrap().rows[0].series.push(10_000, 1.);
            charts.sync("project", &states, &palette);
            assert_eq!(charts.clock_window(&clock, 0), (10_000_000 - width, 10_000_000));
        });
    }

    #[gpui::test]
    fn held_watch_survives_full_ring_eviction_and_follow_rejoins_live(cx: &mut gpui::TestAppContext) {
        use gpui::{point, px, size, AppContext, Bounds, Modifiers, ScrollDelta, ScrollEvent};
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let (states, palette) = fixture();
            workspace.live.snapshot.live_watches = states;
            drop(workspace.traces_view(&palette, cx));
            let (clock, signal_id) = {
                let charts = workspace.live.trace_ui.charts.borrow();
                let signal = charts.signals.values().next().unwrap();
                (signal.clock.clone(), signal.id)
            };
            workspace.live.trace_ui.charts.get_mut().span = 1_000_000;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(100.)));
            workspace.scroll_trace_window(&clock, 3_000_000, 4_000_000, bounds, &ScrollEvent {
                position: bounds.center(),
                modifiers: Modifiers { shift: true, ..Default::default() },
                delta: ScrollDelta::Pixels(point(px(0.), px(400.))),
                ..Default::default()
            }, cx);
            assert!(workspace.live.trace_ui.charts.borrow().is_held(&clock));
            for state in workspace.live.snapshot.live_watches.values_mut() {
                for row in &mut state.rows {
                    for time in 4_001..20_000 { row.series.push(time, 7.); }
                    assert!(row.series.evicted > 0);
                }
            }
            drop(workspace.traces_view(&palette, cx));
            let charts = workspace.live.trace_ui.charts.get_mut();
            assert_eq!(charts.clock_window(&clock, 0), (2_000_000, 3_000_000));
            assert_eq!(charts.signals[&signal_id].value_at(3_000_000), None, "the loss gap stays empty");
            assert_eq!(charts.signals[&signal_id].last(), 4_000_000);
            assert!(charts.signals.values().filter(|s| s.clock != clock).all(|s| s.last() == 19_999_000));
            charts.follow_live();
            drop(workspace.traces_view(&palette, cx));
            let charts = workspace.live.trace_ui.charts.get_mut();
            assert_eq!(charts.clock_window(&clock, 0), (18_999_000, 19_999_000));
            assert_eq!(charts.signals[&signal_id].value_at(2_000_000), None);
        });
    }
    #[test]
    fn held_clocks_reconcile_watch_edits_and_new_activity_while_other_cores_stay_live() {
        let (mut states, palette) = fixture();
        let role: CoreRole = "m4".into();
        let mut charts = Charts::default();
        charts.sync("project", &states, &palette);
        let clock = charts.signals.values().find(|s| s.label.starts_with("m4")).unwrap().clock.clone();
        charts.select_span(60_000_000_000);
        assert_eq!(charts.clock_window(&clock, 0), (4_000_000 - 60_000_000_000, 4_000_000));
        charts.hold_clock(&clock);
        assert_eq!(charts.clock_window(&clock, 0), (1_000_000, 4_000_000));
        let core = states.get_mut(&role).unwrap();
        let mut new_row = core.rows.pop().unwrap();
        new_row.intent.name = "new-watch".into();
        new_row.series.push(6000, 6.);
        core.rows[0].series.push(6000, 6.);
        core.rows.push(new_row);
        charts.sync("project", &states, &palette);
        assert_eq!(charts.signals.values().filter(|s| s.clock == clock).count(), 2);
        let added = charts.signals.values().find(|s| s.label.ends_with("new-watch")).unwrap().id;
        assert_eq!(charts.signals[&added].last(), 4_000_000);
        charts.hold_all();
        assert!(charts.signals.values().all(|s| charts.is_held(&s.clock)));
        charts.follow_live();
        charts.sync("project", &states, &palette);
        assert_eq!(charts.signals[&added].last(), 6_000_000);
        charts.hold_clock(&clock);
        for row in &mut states.get_mut(&role).unwrap().rows {
            row.series = Default::default();
            row.series.push(10, 1.);
        }
        charts.sync("project", &states, &palette);
        assert!(!charts.is_held(&clock));
        assert_eq!(charts.signals[&added].last(), 10_000);
        charts.hold_clock(&clock);
        charts.sync("another-project", &states, &palette);
        assert!(!charts.holding_history());
    }

    #[test]
    fn rewind_that_catches_up_between_updates_invalidates_both_held_and_following_data() {
        for hold in [false, true] {
            let (mut states, palette) = fixture();
            let role: CoreRole = "m4".into();
            states.retain(|r, _| *r == role);
            states.get_mut(&role).unwrap().rows.truncate(1);
            let mut charts = Charts::default();
            charts.sync("project", &states, &palette);
            let (id, clock) = charts.signals.values().next().map(|s| (s.id, s.clock.clone())).unwrap();
            if hold { charts.hold_clock(&clock); }
            let series = &mut states.get_mut(&role).unwrap().rows[0].series;
            series.push(1500, 15.);
            series.push(5000, 50.);
            charts.sync("project", &states, &palette);
            assert!(!charts.is_held(&clock));
            let signal = &charts.signals[&id];
            assert_eq!(signal.ring.borrow().iter().copied().collect::<Vec<_>>(), vec![(1_500_000, 15.), (5_000_000, 50.)]);
        }
    }
    #[test]
    fn incremental_samples_evict_and_clock_resets_rebuild_the_cache() {
        let (mut states, p) = fixture();
        let role: CoreRole = "m4".into();
        states.get_mut(&role).unwrap().rows.truncate(1);
        states.retain(|r, _| r == &role);
        let series = &mut states.get_mut(&role).unwrap().rows[0].series;
        *series = Default::default();
        for n in 0..8192 {
            series.push(n, n as f64);
        }
        let mut c = Charts::default();
        c.sync("p", &states, &p);
        let id = *c.signals.keys().next().unwrap();
        let ring = c.signals[&id].ring.clone();
        for n in 8192..8300 {
            states.get_mut(&role).unwrap().rows[0]
                .series
                .push(n, n as f64);
        }
        c.sync("p", &states, &p);
        assert!(Rc::ptr_eq(&ring, &c.signals[&id].ring));
        assert_eq!(ring.borrow().len(), states[&role].rows[0].series.len());
        assert_eq!(ring.borrow().back(), Some(&(8_299_000, 8299.)));
        states.get_mut(&role).unwrap().rows[0].series.push(0, 42.);
        c.sync("p", &states, &p);
        assert!(!Rc::ptr_eq(&ring, &c.signals[&id].ring));
        assert_eq!(c.signals[&id].ring.borrow().len(), 1);
        assert_eq!(c.signals[&id].value_at(0), Some(42.));
    }
    #[test]
    fn segmented_live_chart_appends_in_place_and_evicts_the_matching_segment_prefix() {
        let (mut states, palette) = fixture();
        let role: CoreRole = "m4".into();
        let state = states.get_mut(&role).unwrap();
        state.rows.truncate(1);
        state.rows[0].series = Default::default();
        let mut charts = Charts::default();
        for time in 0..4000 {
            state.rows[0].series.push(time, time as f64);
        }
        charts.sync("project", &states, &palette);
        let id = charts.signals.values().find(|s| s.last() == 3_999_000).unwrap().id;
        states.get_mut(&role).unwrap().rows[0].series.break_segment();
        charts.sync("project", &states, &palette);
        for time in 4100..8292 {
            states.get_mut(&role).unwrap().rows[0].series.push(time, time as f64);
        }
        charts.sync("project", &states, &palette);
        let joined = charts.signals[&id].ring.clone();
        let segments = charts.signals[&id].segments.clone();
        assert_eq!(segments.len(), 2);
        assert_eq!(charts.signals[&id].value_at(4_050_000), None);
        for time in 8292..8302 {
            states.get_mut(&role).unwrap().rows[0].series.push(time, time as f64);
        }
        charts.sync("project", &states, &palette);
        let signal = &charts.signals[&id];
        assert!(Rc::ptr_eq(&joined, &signal.ring));
        assert!(Rc::ptr_eq(&segments[0], &signal.segments[0]));
        assert!(Rc::ptr_eq(&segments[1], &signal.segments[1]));
        assert_eq!(segments[0].borrow().front(), Some(&(10_000, 10.)));
        assert_eq!(segments[1].borrow().back(), Some(&(8_301_000, 8301.)));
        assert_eq!(joined.borrow().len(), states[&role].rows[0].series.len());
        for time in 8302..13000 {
            states.get_mut(&role).unwrap().rows[0].series.push(time, time as f64);
        }
        charts.sync("project", &states, &palette);
        let signal = &charts.signals[&id];
        assert_eq!(signal.segments.len(), 1);
        assert!(Rc::ptr_eq(&segments[1], &signal.ring));
        assert_eq!(signal.ring.borrow().len(), states[&role].rows[0].series.len());
        assert!(!signal.gaps);
    }

    #[test]
    fn max_history_with_gaps_matches_reference_across_hold_resize_and_follow() {
        const CAPACITY: u64 = 65_536;
        const SEGMENT: u64 = 3_001;
        let (mut states, palette) = fixture();
        let role: CoreRole = "m4".into();
        states.retain(|r, _| *r == role);
        let rows = &mut states.get_mut(&role).unwrap().rows;
        rows.truncate(1);
        rows[0].series = Default::default();
        rows[0].series.set_limit(bkpt_debug_runtime::WatchHistoryLimit::try_from(CAPACITY as usize).unwrap());
        let mut charts = Charts::default();

        let publish = |states: &mut BTreeMap<CoreRole, LiveWatches>, from, end| {
            let series = &mut states.get_mut(&role).unwrap().rows[0].series;
            for tick in from..end {
                if tick % SEGMENT == 0 { series.break_segment(); }
                series.push(10 * tick, (tick % 997) as f64);
            }
        };
        let verify = |charts: &Charts, first: u64, end: u64| {
            let signal = charts.signals.values().next().unwrap();
            let expected_sample = |tick: u64| ((10_000 * tick) as i64, (tick % 997) as f64);
            assert!(signal.ring.borrow().iter().copied().eq((first..end).map(expected_sample)));
            let mut start = first;
            for segment in &signal.segments {
                let boundary = ((start / SEGMENT + 1) * SEGMENT).min(end);
                assert!(segment.borrow().iter().copied().eq((start..boundary).map(expected_sample)));
                if boundary < end {
                    assert_eq!(signal.value_at(expected_sample(boundary).0 - 1), None);
                }
                start = boundary;
            }
            assert_eq!(start, end);
        };
        publish(&mut states, 0, CAPACITY);
        charts.sync("project", &states, &palette);
        verify(&charts, 0, CAPACITY);
        let mut end = CAPACITY;
        for batch in [1, 255, 256, 4057] {
            publish(&mut states, end, end + batch);
            end += batch;
            charts.sync("project", &states, &palette);
            verify(&charts, end - CAPACITY, end);
        }

        let held_end = end;
        charts.hold_all();
        let series = &mut states.get_mut(&role).unwrap().rows[0].series;
        series.set_limit(bkpt_debug_runtime::WatchHistoryLimit::try_from(1024).unwrap());
        publish(&mut states, end, end + 184);
        end += 184;
        charts.sync("project", &states, &palette);
        verify(&charts, held_end - CAPACITY, held_end);
        let first_still_retained = end - 1024;
        let series = &mut states.get_mut(&role).unwrap().rows[0].series;
        series.set_limit(bkpt_debug_runtime::WatchHistoryLimit::try_from(CAPACITY as usize).unwrap());
        publish(&mut states, end, end + 3002);
        end += 3002;
        charts.sync("project", &states, &palette);
        verify(&charts, held_end - CAPACITY, held_end);
        charts.follow_live();
        charts.sync("project", &states, &palette);
        verify(&charts, first_still_retained, end);
    }

    #[test]
    fn series_colours_read_on_a_light_well_and_follow_a_theme_change() {
        use va_gpui_kit::theme::ThemeKind;
        let (dark, light) = (Palette::for_theme(ThemeKind::Dark), Palette::for_theme(ThemeKind::Light));
        let luminance = |color: gpui::Rgba| {
            let linear = |channel: f32| if channel <= 0.04045 { channel / 12.92 } else { ((channel + 0.055) / 1.055).powf(2.4) };
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        };
        for id in 1..=8 {
            let (shade, well) = (luminance(super::signal_color(&light, id)), luminance(light.well));
            assert!((well + 0.05) / (shade + 0.05) >= 4.5, "series {id} is too pale on a light well");
        }
        // A colour that already reads keeps the theme's own shade.
        assert_eq!(super::signal_color(&dark, 2), dark.warn);
        let mut charts = Charts::default();
        charts.record_instrument_sample(&reading("scope", 1_000, 1.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &dark);
        let id = *charts.signals.keys().next().unwrap();
        assert_eq!(charts.signals[&id].color, super::signal_color(&dark, id));
        charts.sync("project", &BTreeMap::new(), &light);
        assert_eq!(charts.signals[&id].color, super::signal_color(&light, id));
    }

    fn reading(key: &str, unix_ns: i64, value: f64) -> super::InstrumentSample {
        super::InstrumentSample { key: key.into(), label: format!("{key} reading"), source: "SDS3034X HD CH1".into(), unit: "V".into(), unix_ns, value }
    }
    fn instrument_samples(charts: &Charts, key: &str) -> Vec<(i64, f64)> {
        let signal = charts.signals.values().find(|signal| signal.key == format!("instrument:{key}")).unwrap();
        signal.ring.borrow().iter().copied().collect()
    }
    #[test]
    fn instrument_series_follow_hold_and_append_without_a_debug_session() {
        let (_, palette) = fixture();
        let mut charts = Charts::default();
        let epoch = 1_700_000_000_000_000_000;
        assert!(charts.record_instrument_sample(&reading("scope", epoch, 1.)).unwrap());
        assert!(charts.record_instrument_sample(&reading("scope", epoch + 1000, 2.)).unwrap());
        charts.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(charts.signals.len(), 1);
        let signal = charts.signals.values().next().unwrap();
        let (id, ring) = (signal.id, signal.ring.clone());
        assert_eq!((signal.key.as_str(), signal.label.as_str(), signal.clock.as_str()),
            ("instrument:scope", "scope reading (V)", super::INSTRUMENT_CLOCK));
        assert_eq!(signal.clock_label, "Host read time");
        assert_eq!(signal.source.as_ref(), "SDS3034X HD CH1");
        assert_eq!(*ring.borrow(), VecDeque::from([(0, 1.), (1000, 2.)]));
        assert_eq!(charts.clock_window(super::INSTRUMENT_CLOCK, 0), (0, 1000));
        let layout = serde_json::to_value(&charts.layout).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        assert!(Rc::ptr_eq(&ring, &charts.signals[&id].ring));
        assert_eq!(ring.borrow().len(), 2);
        assert_eq!(serde_json::to_value(&charts.layout).unwrap(), layout);
        charts.record_instrument_sample(&reading("scope", epoch + 2000, 3.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        assert!(Rc::ptr_eq(&ring, &charts.signals[&id].ring));
        assert_eq!(*ring.borrow(), VecDeque::from([(0, 1.), (1000, 2.), (2000, 3.)]));
        assert_eq!(charts.clock_window(super::INSTRUMENT_CLOCK, 0), (0, 2000));
        charts.hold_clock(super::INSTRUMENT_CLOCK);
        charts.span = 1000;
        charts.set_window_end(super::INSTRUMENT_CLOCK, 1500);
        charts.record_instrument_sample(&reading("scope", epoch + 3000, 4.)).unwrap();
        charts.record_instrument_sample(&reading("manual", epoch + 2500, 5.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        assert!(charts.is_held(super::INSTRUMENT_CLOCK));
        assert_eq!(ring.borrow().len(), 3, "a held clock keeps its observed samples");
        assert!(instrument_samples(&charts, "manual").is_empty(), "a reading after the hold waits for Follow live");
        assert_eq!(charts.clock_window(super::INSTRUMENT_CLOCK, 0), (500, 1500));
        charts.follow_live();
        charts.sync("project", &BTreeMap::new(), &palette);
        assert!(Rc::ptr_eq(&ring, &charts.signals[&id].ring));
        assert_eq!(ring.borrow().back(), Some(&(3000, 4.)));
        assert_eq!(instrument_samples(&charts, "manual"), vec![(2500, 5.)], "a one-off reading appears without another one");
        assert_eq!(charts.clock_window(super::INSTRUMENT_CLOCK, 0), (2000, 3000));
    }
    #[test]
    fn instrument_series_never_take_over_a_replayed_signal() {
        use va_gpui_kit::layout::Layout;
        let (_, palette) = fixture();
        let mut charts = Charts::default();
        charts.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        // What `install_recorded_charts` does with a recording's enumerated series.
        charts.signals.clear();
        charts.styles.clear();
        charts.layout = Layout::empty();
        for id in 0..4 {
            charts.signals.insert(id, super::Signal::recorded(id, format!("recorded-{id}"), format!("Recorded {id}"), vec![vec![(10, 1.), (20, 2.)]]));
            charts.styles.insert(id, Default::default());
            charts.layout.append_bottom(id);
        }
        charts.replay_axis = None;
        charts.record_instrument_sample(&reading("scope", 200, 2.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        for signal in charts.signals.values().filter(|signal| signal.key.starts_with("recorded-")) {
            assert!(signal.label.starts_with("Recorded"));
            assert_eq!(*signal.ring.borrow(), VecDeque::from([(10, 1.), (20, 2.)]));
        }
        assert_eq!(instrument_samples(&charts, "scope"), vec![(0, 1.), (100, 2.)]);
        let instrument = charts.signals.values().find(|signal| signal.key == "instrument:scope").unwrap();
        assert_eq!(instrument.label, "scope reading (V)");
        assert!(!charts.signals.values().any(|signal| signal.id != instrument.id && signal.label == instrument.label));
        assert_eq!(charts.layout.tile_ids().iter().filter(|tile| charts.layout.tile_items(**tile).unwrap().contains(&instrument.id)).count(), 1);
    }
    #[test]
    fn session_end_clears_ended_clock_selection_but_keeps_instrument_selection() {
        for on_instrument in [false, true] {
            let (states, palette) = fixture();
            let mut charts = Charts::default();
            charts.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
            charts.record_instrument_sample(&reading("scope", 200, 2.)).unwrap();
            charts.sync("project", &states, &palette);
            let watch = charts.signals.values().find(|signal| !signal.key.starts_with("instrument:")).unwrap();
            let clock = if on_instrument { super::INSTRUMENT_CLOCK.to_owned() } else { watch.clock.clone() };
            let tile = charts.tile_for(watch.id).unwrap();
            charts.selection = Some((clock.clone(), 0, 100));
            charts.cursor = Some((clock.clone(), 50));
            charts.pinned = true;
            charts.hovered_tile = Some(tile);
            charts.sync("project", &BTreeMap::new(), &palette);
            assert_eq!(charts.signals.len(), 1);
            assert!(charts.signals.values().all(|signal| signal.key == "instrument:scope"));
            assert_eq!(charts.hovered_tile, None);
            assert_eq!(charts.selection.is_some(), on_instrument);
            assert_eq!(charts.cursor.is_some(), on_instrument);
            assert_eq!(charts.pinned, on_instrument);
        }
    }
    #[test]
    fn forgetting_the_last_instrument_series_releases_its_clock_view() {
        let (_, palette) = fixture();
        let mut charts = Charts::default();
        for time in [0, 1000, 2000] {
            charts.record_instrument_sample(&reading("scope", time, 1.)).unwrap();
        }
        charts.sync("project", &BTreeMap::new(), &palette);
        charts.hold_clock(super::INSTRUMENT_CLOCK);
        charts.span = 500;
        charts.set_window_end(super::INSTRUMENT_CLOCK, 1000);
        charts.cursor = Some((super::INSTRUMENT_CLOCK.into(), 900));
        charts.pinned = true;
        charts.selection = Some((super::INSTRUMENT_CLOCK.into(), 600, 900));
        assert!(charts.forget_instrument_series("scope"));
        for time in [0, 4000] {
            charts.record_instrument_sample(&reading("dmm", time, 2.)).unwrap();
        }
        charts.sync("project", &BTreeMap::new(), &palette);
        assert!(!charts.is_held(super::INSTRUMENT_CLOCK));
        assert_eq!((charts.cursor.clone(), charts.pinned, charts.selection.clone()), (None, false, None));
        assert_eq!(charts.clock_window(super::INSTRUMENT_CLOCK, 0), (3500, 4000));
    }
    fn one_watch() -> BTreeMap<CoreRole, LiveWatches> {
        let (mut states, _) = fixture();
        states.retain(|role, _| role.0 == "m4");
        states.values_mut().for_each(|state| state.rows.truncate(1));
        states
    }
    /// A workspace saved with a styled watch next to a hidden instrument.
    fn saved_mixed_layout() -> BTreeMap<String, super::SavedCharts> {
        let (_, palette) = fixture();
        let mut charts = Charts::default();
        charts.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
        charts.sync("project", &one_watch(), &palette);
        let instrument = charts.signals.values().find(|signal| signal.key == "instrument:scope").unwrap().id;
        let watch = charts.signals.values().find(|signal| signal.id != instrument).unwrap().id;
        charts.styles.entry(watch).or_default().kind = ChartType::Gauge;
        charts.hidden.insert(instrument);
        charts.layout.close(instrument);
        charts.preferences()
    }
    fn restored_state(charts: &Charts) -> (serde_json::Value, BTreeSet<String>, BTreeMap<String, ChartType>) {
        let layout = va_gpui_kit::saved_layout::SavedLayout::capture(&charts.layout, |id| charts.signals[id].key.clone());
        let hidden = charts.hidden.iter().map(|id| charts.signals[id].key.clone()).collect();
        let styles = charts.signals.values().map(|signal| (signal.key.clone(), charts.styles.get(&signal.id).map_or(ChartType::Graph, |style| style.kind))).collect();
        (serde_json::to_value(layout).unwrap(), hidden, styles)
    }
    #[test]
    fn saved_layout_restores_the_same_whichever_signal_returns_first() {
        let (_, palette) = fixture();
        let mut instrument_first = Charts::default();
        instrument_first.saved = saved_mixed_layout();
        instrument_first.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
        instrument_first.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(instrument_first.hidden.len(), 1, "an instrument-only workspace still takes its saved entry");
        instrument_first.sync("project", &one_watch(), &palette);
        let mut watch_first = Charts::default();
        watch_first.saved = saved_mixed_layout();
        watch_first.sync("project", &one_watch(), &palette);
        watch_first.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
        watch_first.sync("project", &one_watch(), &palette);
        let restored = restored_state(&instrument_first);
        assert_eq!(restored, restored_state(&watch_first));
        assert_eq!(restored.1, BTreeSet::from(["instrument:scope".to_owned()]));
        assert!(restored.2.iter().any(|(key, kind)| !key.starts_with("instrument:") && *kind == ChartType::Gauge));
        assert_eq!(watch_first.layout.tile_ids().len(), 1);
    }
    #[test]
    fn capture_after_a_session_ends_keeps_the_session_entries() {
        let (_, palette) = fixture();
        let mut charts = Charts::default();
        charts.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
        charts.sync("project", &one_watch(), &palette);
        let watch = charts.signals.values().find(|signal| signal.origin != super::INSTRUMENT_ORIGIN).unwrap();
        let watch_key = watch.key.clone();
        charts.styles.entry(watch.id).or_default().kind = ChartType::Gauge;
        charts.sync("project", &BTreeMap::new(), &palette);
        let instrument = charts.signals.values().next().unwrap().id;
        charts.styles.entry(instrument).or_default().kind = ChartType::Gauge;
        let saved = charts.preferences();
        let entry = &saved["project"];
        assert_eq!(entry.styles[&watch_key].kind, ChartType::Gauge);
        assert_eq!(entry.styles["instrument:scope"].kind, ChartType::Gauge);
        assert!(entry.layout.items().unwrap().contains(&watch_key));
        let mut reopened = Charts::default();
        reopened.saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        reopened.sync("project", &one_watch(), &palette);
        let id = reopened.signals.values().find(|signal| signal.key == watch_key).unwrap().id;
        assert_eq!(reopened.styles[&id].kind, ChartType::Gauge);
    }
    #[test]
    fn an_agent_chart_type_is_the_style_the_menu_sets() {
        let (_, palette) = fixture();
        let key = |channel: &str| format!("scope\u{1f}{channel}\u{1f}vpp\u{1f}V\u{1f}not placed\u{1f}");
        let prefix = |channel: &str| SeriesPlace {
            reading: format!("scope\u{1f}{channel}\u{1f}vpp\u{1f}"),
            place: "not placed\u{1f}".into(),
        };
        let id = |charts: &Charts, channel: &str| {
            charts.signals.values().find(|signal| signal.key == format!("instrument:{}", key(channel))).unwrap().id
        };
        let (mut agent, mut human) = (Charts::default(), Charts::default());
        for charts in [&mut agent, &mut human] {
            charts.record_instrument_sample(&reading(&key("CH1"), 100, 1.)).unwrap();
            charts.sync("project", &BTreeMap::new(), &palette);
        }
        human.set_kind(id(&human, "CH1"), ChartType::Counter);
        agent.set_instrument_kind(&prefix("CH1"), ChartType::Counter, false).unwrap();
        assert_eq!(agent.styles, human.styles);
        assert_eq!(agent.preferences()["project"].styles, human.preferences()["project"].styles);
        assert_eq!(agent.instrument_kinds(), vec![(key("CH1"), ChartType::Counter)]);
        // The engineer's menu changes it afterwards.
        agent.set_kind(id(&agent, "CH1"), ChartType::Graph);
        assert_eq!(agent.instrument_kinds(), vec![(key("CH1"), ChartType::Graph)]);
        assert!(!agent.take_unsaved_style());

        // Recorded but not shown yet: Traces takes the type when it shows the series, and saves it.
        agent.record_instrument_sample(&reading(&key("CH2"), 200, 2.)).unwrap();
        assert!(agent.holds_instrument_series(&prefix("CH2")));
        agent.set_instrument_kind(&prefix("CH2"), ChartType::Gauge, false).unwrap();
        assert!(agent.instrument_kinds().contains(&(key("CH2"), ChartType::Gauge)));
        agent.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(agent.styles[&id(&agent, "CH2")].kind, ChartType::Gauge);
        assert!(agent.take_unsaved_style());
        assert_eq!(agent.preferences()["project"].styles[&format!("instrument:{}", key("CH2"))].kind, ChartType::Gauge);

        // Without a series nothing is kept, unless a watch starting asks for its first one.
        assert!(!agent.holds_instrument_series(&prefix("CH3")));
        agent.set_instrument_kind(&prefix("CH3"), ChartType::Counter, false).unwrap();
        assert!(agent.wanted_kinds.is_empty());
        agent.set_instrument_kind(&prefix("CH3"), ChartType::Counter, true).unwrap();
        agent.record_instrument_sample(&reading(&key("CH3"), 300, 3.)).unwrap();
        assert!(agent.wanted_kinds.is_empty(), "the first series took it");
        agent.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(agent.styles[&id(&agent, "CH3")].kind, ChartType::Counter);
    }
    #[test]
    fn a_chart_type_applies_to_the_placement_it_names_not_an_earlier_one_on_the_channel() {
        let (_, palette) = fixture();
        let reading_key = "scope\u{1f}CH1\u{1f}vpp\u{1f}";
        let at = |point: &str| SeriesPlace { reading: reading_key.into(), place: format!("label\u{1f}{point}\u{1f}document") };
        let key = |point: &str| format!("{reading_key}V\u{1f}label\u{1f}{point}\u{1f}document");
        let kind = |charts: &Charts, point: &str| {
            charts.instrument_kinds().into_iter().find(|(held, _)| *held == key(point)).map(|(_, kind)| kind)
        };
        let mut charts = Charts::default();
        // The lead was on A and read there.
        charts.record_instrument_sample(&reading(&key("tp-a"), 100, 1.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        charts.set_instrument_kind(&at("tp-a"), ChartType::Gauge, false).unwrap();
        // It moved to B; a watch there asks for a counter before B's first sample.
        assert!(!charts.holds_instrument_series(&at("tp-b")));
        charts.set_instrument_kind(&at("tp-b"), ChartType::Counter, true).unwrap();
        assert_eq!(kind(&charts, "tp-a"), Some(ChartType::Gauge), "A's history keeps its type");
        charts.record_instrument_sample(&reading(&key("tp-b"), 200, 2.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(kind(&charts, "tp-a"), Some(ChartType::Gauge));
        assert_eq!(kind(&charts, "tp-b"), Some(ChartType::Counter));
        // A place that only starts like another is not it.
        assert!(!at("tp").holds(&key("tp-a")));
    }
    #[test]
    fn a_chart_type_waiting_for_a_watch_that_ended_is_forgotten() {
        let place = |channel: usize| SeriesPlace {
            reading: format!("scope\u{1f}CH{channel}\u{1f}vpp\u{1f}"),
            place: "not placed\u{1f}".into(),
        };
        let mut charts = Charts::default();
        // Each watch is refused: its waiting type goes with it.
        for channel in 0..INSTRUMENT_SERIES_LIMIT {
            charts.set_instrument_kind(&place(channel), ChartType::Counter, true).unwrap();
            charts.forget_waiting_kinds(&[place(channel).reading]);
        }
        assert!(charts.wanted_kinds.is_empty());
        let valid = place(INSTRUMENT_SERIES_LIMIT);
        assert!(charts.set_instrument_kind(&valid, ChartType::Gauge, true).is_ok(), "the next watch still gets its type");
        charts
            .record_instrument_sample(&reading(&format!("{}V\u{1f}not placed\u{1f}", valid.reading), 100, 1.))
            .unwrap();
        assert_eq!(charts.instrument_kinds()[0].1, ChartType::Gauge);
    }
    #[gpui::test]
    fn the_agent_sets_chart_types_and_windows_through_the_workspace(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        let prefix = "scope\u{1f}CH1\u{1f}vpp\u{1f}";
        let key = format!("{prefix}V\u{1f}not placed\u{1f}");
        workspace.update(cx, |workspace, cx| {
            workspace.record_instrument_sample(reading(&key, 100, 1.), cx).unwrap();
            workspace.set_instrument_chart_type(prefix, "not placed\u{1f}", ChartType::Counter, false, cx).unwrap();
            assert_eq!(workspace.instrument_charts().0, vec![(key.clone(), ChartType::Counter)]);
            for seconds in crate::traces::TRACE_WINDOW_SECONDS {
                workspace.select_instrument_window(seconds, cx).unwrap();
                let charts = workspace.live.trace_ui.charts.borrow();
                // The same preset the window button selects.
                assert_eq!((charts.span, charts.preset_span), (seconds * 1_000_000_000, true));
            }
            assert!(workspace.select_instrument_window(2, cx).is_err());
            assert_eq!(workspace.instrument_charts().1, 60_000_000_000);
            assert!(!workspace.holds_instrument_series("scope\u{1f}CH2\u{1f}vpp\u{1f}", "not placed\u{1f}"));
        });
    }
    #[gpui::test]
    fn reloading_setup_keeps_instrument_series(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let (_, palette) = fixture();
            workspace.record_instrument_sample(reading("scope", 100, 1.), cx).unwrap();
            workspace.set_setup(None, cx);
            workspace.record_instrument_sample(reading("scope", 300, 2.), cx).unwrap();
            let charts = workspace.live.trace_ui.charts.get_mut();
            charts.sync("project", &BTreeMap::new(), &palette);
            assert_eq!(instrument_samples(charts, "scope"), vec![(0, 1.), (200, 2.)]);
        });
    }
    #[gpui::test]
    fn bench_readings_during_a_replay_reach_the_live_charts(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let (_, palette) = fixture();
            workspace.record_instrument_sample(reading("scope", 100, 1.), cx).unwrap();
            workspace.record_instrument_sample(reading("dmm", 100, 1.), cx).unwrap();
            workspace.suspend_live_presentation();
            workspace.record_instrument_sample(reading("scope", 200, 2.), cx).unwrap();
            workspace.forget_instrument_series("dmm", cx);
            assert!(!workspace.live.trace_ui.charts.get_mut().has_instrument_series("scope"));
            workspace.restore_live_presentation();
            let charts = workspace.live.trace_ui.charts.get_mut();
            assert!(!charts.has_instrument_series("dmm"));
            charts.sync("project", &BTreeMap::new(), &palette);
            assert_eq!(instrument_samples(charts, "scope"), vec![(0, 1.), (100, 2.)]);
        });
    }
    #[test]
    fn instrument_store_bounds_ignores_rewinds_and_refuses_invalid_input() {
        let (_, palette) = fixture();
        let mut charts = Charts::default();
        for time in 0..4100 {
            charts.record_instrument_sample(&reading("dmm", time, time as f64)).unwrap();
        }
        charts.sync("project", &BTreeMap::new(), &palette);
        let samples = instrument_samples(&charts, "dmm");
        assert_eq!(samples.len(), 4096);
        assert_eq!(samples.first(), Some(&(4, 4.)));
        for time in 4100..4110 {
            charts.record_instrument_sample(&reading("dmm", time, time as f64)).unwrap();
        }
        charts.sync("project", &BTreeMap::new(), &palette);
        let samples = instrument_samples(&charts, "dmm");
        assert_eq!((samples.len(), samples.first(), samples.last()), (4096, Some(&(14, 14.)), Some(&(4109, 4109.))));
        assert_eq!(charts.record_instrument_sample(&reading("dmm", 4109, 0.)), Ok(false));
        assert_eq!(charts.record_instrument_sample(&reading("dmm", 4000, 0.)), Ok(false));
        charts.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(instrument_samples(&charts, "dmm").last(), Some(&(4109, 4109.)));
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(charts.record_instrument_sample(&reading("supply", 5000, value)).is_err());
        }
        assert!(!charts.has_instrument_series("supply"));
        for index in 1..32 {
            charts.record_instrument_sample(&reading(&format!("probe-{index}"), 5000, 1.)).unwrap();
        }
        assert!(charts.record_instrument_sample(&reading("probe-33", 5000, 1.)).is_err());
        assert!(!charts.has_instrument_series("probe-33"));
        assert_eq!(charts.record_instrument_sample(&reading("probe-1", 5001, 2.)), Ok(true));
    }
    #[test]
    fn instrument_series_survive_workspace_switch_and_session_end_and_can_be_forgotten() {
        let (states, palette) = fixture();
        let mut charts = Charts::default();
        charts.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
        charts.sync("project", &states, &palette);
        assert_eq!(charts.signals.len(), 5);
        let watch = charts.signals.values().find(|signal| !signal.key.starts_with("instrument:")).unwrap();
        let watch_key = watch.key.clone();
        charts.styles.entry(watch.id).or_default().kind = ChartType::Gauge;
        charts.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(charts.signals.len(), 1, "the session's watches leave, the instrument stays");
        charts.sync("project", &states, &palette);
        let id = charts.signals.values().find(|signal| signal.key == watch_key).unwrap().id;
        assert_eq!(charts.styles[&id].kind, ChartType::Gauge, "the watch layout waited for its session");
        charts.sync("another-project", &BTreeMap::new(), &palette);
        assert_eq!(instrument_samples(&charts, "scope"), vec![(0, 1.)]);
        assert!(charts.has_instrument_series("scope"));
        assert!(charts.forget_instrument_series("scope"));
        assert!(charts.signals.is_empty());
        assert!(charts.layout.tile_ids().is_empty());
        charts.sync("another-project", &BTreeMap::new(), &palette);
        assert!(charts.signals.is_empty());
        assert!(!charts.has_instrument_series("scope"));
        assert!(!charts.forget_instrument_series("scope"));
    }
    #[test]
    fn forgetting_the_last_instrument_series_starts_a_new_time_axis() {
        let (_, palette) = fixture();
        let mut charts = Charts::default();
        charts.record_instrument_sample(&reading("scope", 1_000, 1.)).unwrap();
        charts.record_instrument_sample(&reading("dmm", 2_000, 1.)).unwrap();
        assert!(charts.forget_instrument_series("scope"));
        charts.record_instrument_sample(&reading("supply", 5_000, 1.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(instrument_samples(&charts, "supply"), vec![(4_000, 1.)], "another series still holds the axis");
        assert!(charts.forget_instrument_series("dmm"));
        assert!(charts.forget_instrument_series("supply"));
        charts.record_instrument_sample(&reading("scope", 90_000, 2.)).unwrap();
        charts.sync("project", &BTreeMap::new(), &palette);
        assert_eq!(instrument_samples(&charts, "scope"), vec![(0, 2.)]);
    }
    #[test]
    fn instrument_and_watch_signals_never_share_a_chart() {
        let (states, palette) = fixture();
        let mut charts = Charts::default();
        charts.record_instrument_sample(&reading("scope", 100, 1.)).unwrap();
        charts.sync("project", &states, &palette);
        let instrument = charts.signals.values().find(|signal| signal.key == "instrument:scope").unwrap().id;
        let watch = charts.signals.values().find(|signal| signal.id != instrument).unwrap().id;
        let tile = charts.tile_for(watch).unwrap();
        charts.dock(instrument, tile, None);
        assert!(charts.message.is_some());
        assert_eq!(charts.layout.tile_items(tile).unwrap(), vec![watch]);
        charts.layout.move_to_tile(instrument, tile);
        charts.sync("project", &states, &palette);
        assert_ne!(charts.tile_for(instrument), charts.tile_for(watch));
    }
    #[test]
    fn visible_stats_do_not_include_offscreen_samples() {
        let s = stats(
            &VecDeque::from([(0, 99.), (1, 3.), (2, 4.), (3, 99.)]),
            1,
            2,
        );
        assert_eq!((s.min, s.max, s.mean, s.count), (3., 4., 3.5, 2));
        assert!((s.rms - 12.5f64.sqrt()).abs() < 1e-12);
    }
}

#[cfg(test)]
mod enum_names_tests {
    use super::{EnumNames, Signal, Style};
    use crate::trace_chart_types::ChartType;
    use std::collections::HashMap;
    fn names(pairs: &[(i64, &str)]) -> HashMap<i64, String> {
        pairs.iter().map(|(v, n)| (*v, n.to_string())).collect()
    }
    #[test]
    fn recorded_readout_uses_observation_not_overview_or_later_task_name() {
        let mut signal = Signal::recorded(1,"value".into(),"value".into(),vec![vec![(10,1.),(30,100.)]]);
        signal.recorded_readout=Some((25,Some((20,7.))));
        assert_eq!(signal.value_at(25),Some(7.));
        assert_eq!(signal.value_at(24),None);
        let style=Style {kind:ChartType::Rtos,names:Some(std::rc::Rc::new(EnumNames::recorded(vec![(0,names(&[(7,"old")])),(23,names(&[(7,"replacement")]))]))),..Default::default()};
        assert_eq!(signal.readout(&style,Some(25)),"old or replacement");
        signal.recorded_readout=Some((25,None));
        assert_eq!(signal.value_at(25),None);
    }
    #[test]
    fn pending_replay_readouts_use_cached_sample_times_and_preserve_gaps() {
        let mut signal = Signal::recorded(1, "rtos".into(), "RTOS".into(),
            vec![vec![(10, 7.), (30, 7.)], vec![(50, 8.), (60, 8.)]]);
        signal.recorded_categorical = true;
        signal.recorded_readout = Some((55, Some((50, 8.))));
        let style = Style { kind: ChartType::Rtos,
            names: Some(std::rc::Rc::new(EnumNames::recorded(vec![
                (0, names(&[(7, "old"), (8, "other")])),
                (23, names(&[(7, "replacement"), (8, "other")]))]))),
            ..Default::default() };
        assert_eq!(signal.readout(&style, Some(25)), "old or replacement",
            "a pending backward seek must name the cached sample at 10, not the cursor at 25");
        assert_eq!(signal.readout(&style, Some(40)), "—", "never fill a recorded gap");
        signal.recorded_categorical = false;
        assert_eq!(signal.readout(&Style::default(), Some(25)), "—",
            "an exact response for 55 must not be relabelled as a response for 25");
        assert_eq!(signal.readout(&Style::default(), Some(55)), "8");
    }

    #[test]
    fn small_instrument_readouts_keep_three_significant_digits() {
        let signal = Signal::recorded(1, "volts".into(), "Volts".into(),
            vec![vec![(10, 0.00442), (20, 0.0353), (30, 0.25), (40, 3.)]]);
        let style = Style::default();
        assert_eq!(signal.readout(&style, Some(10)), "0.00442");
        assert_eq!(signal.readout(&style, Some(20)), "0.0353");
        assert_eq!(signal.readout(&style, Some(30)), "0.250");
        assert_eq!(signal.readout(&style, None), "3");
    }

    #[test]
    fn settled_task_reads_respect_run_bounds_and_seek_sequence() {
        let mut signal = Signal::recorded(1, "rtos".into(), "tasks".into(),
            vec![vec![(10, 7.), (30, 7.)], vec![(50, 8.), (60, 8.)]]);
        signal.recorded_categorical = true;
        let style = Style { kind: ChartType::Rtos,
            names: Some(std::rc::Rc::new(EnumNames::recorded(vec![(0, names(&[(7, "first"), (8, "second")]))]))),
            ..Default::default() };
        signal.recorded_readout = Some((25, None));
        assert_eq!(signal.value_at(25), Some(7.));
        assert_eq!(signal.readout(&style, Some(25)), "first");
        signal.recorded_readout = Some((40, Some((30, 7.))));
        assert_eq!(signal.value_at(40), None);
        assert_eq!(signal.readout(&style, Some(40)), "—");
        signal.recorded_readout = Some((55, Some((30, 7.))));
        assert_eq!(signal.readout(&style, Some(55)), "second");
        signal.recorded_readout = Some((50, None));
        signal.recorded_sequence_bound = true;
        assert_eq!(signal.value_at(50), None, "later records can share this timestamp");
        signal.recorded_sequence_bound = false;
        assert_eq!(signal.value_at(50), Some(8.));
        signal.recorded_readout = Some((60, None));
        signal.recorded_sequence_bound = true;
        assert_eq!(signal.recorded_task_sample(60), Some((50, 8.)),
            "a bounded seek can omit a signal whose earlier observation is in the same run");
    }

    #[test]
    fn recorded_batch_boundary_reads_the_latest_delivered_task() {
        let mut signal = Signal::recorded(1, "rtos".into(), "RTOS".into(),
            vec![vec![(10, 1.), (20, 1.)], vec![(20, 2.), (30, 2.)]]);
        signal.recorded_categorical = true;
        let style = Style {
            kind: ChartType::Rtos,
            names: Some(std::rc::Rc::new(EnumNames::recorded(vec![
                (0, names(&[(1, "before"), (2, "after")]))]))),
            ..Default::default()
        };
        assert_eq!(signal.value_at(20), Some(2.));
        assert_eq!(signal.readout(&style, Some(20)), "after");
        signal.recorded_readout = Some((20, Some((20, 1.))));
        assert_eq!(signal.readout(&style, Some(20)), "before",
            "a sequence-specific seek within the batch has stronger evidence");
    }

    #[test]
    fn rtos_names_cover_initial_samples_and_restart_with_the_acquisition_clock() {
        let address = 0x2000_1000;
        let mut table = EnumNames::default();
        assert!(!table.observe_tasks("watch-1", 20_000_000, 1_000, names(&[(address, "worker")])));
        assert_eq!(table.task_label(Some(1_000), address), "worker");
        assert!(table.observe_tasks("watch-1", 30_000_000, 1_000, names(&[(address, "replacement")])));
        assert_eq!(table.task_label(Some(20_000_000), address), "worker or replacement");
        assert_eq!(table.task_label(Some(30_000_001), address), "replacement");
        assert!(!table.observe_tasks("watch-2", 4_000, 1_000, names(&[(address, "replacement")])));
        assert_eq!(table.generations.len(), 1);
        assert_eq!(table.task_label(Some(1_000), address), "replacement");
        assert_eq!(table.task_label(Some(1_000), 0x2000_2000), "Unknown task (0x20002000)");
        assert_eq!(table.task_label(None, address), "replacement");
    }
    #[test]
    fn rtos_readout_uses_historical_task_names_and_never_fills_sample_gaps() {
        use std::{cell::RefCell, rc::Rc};
        let address = 0x2000_1000;
        let signal = Signal::test_only(Rc::new(RefCell::new([(10, address as f64), (20, address as f64)].into())));
        let mut table = EnumNames { generations: vec![(0, names(&[(address, "old task")])), (15, names(&[(address, "new task")]))], ..Default::default() };
        table.settle();
        let style = Style { kind: ChartType::Rtos, names: Some(Rc::new(table)), ..Default::default() };
        assert_eq!(signal.readout(&style, None), "new task");
        assert_eq!(signal.readout(&style, Some(10)), "old task");
        assert_eq!(signal.readout(&style, Some(5)), "—");
        assert_eq!(signal.readout(&style, Some(25)), "—");
        let restored: Style = serde_json::from_str(&serde_json::to_string(&style).unwrap()).unwrap();
        assert_eq!(restored.kind, ChartType::Rtos);
        assert!(restored.names.is_none(), "session task names are never persisted");
    }
    #[test]
    fn samples_are_named_by_the_generation_they_were_taken_in() {
        let mut table = EnumNames {
            generations: vec![(0, names(&[(1, "a"), (2, "b")])), (100, names(&[(1, "a"), (3, "c")]))],
            ..Default::default()
        };
        table.settle();
        assert_eq!(table.name(-5, 2), None, "before any evidence");
        assert_eq!(table.name(0, 2), Some("b"));
        assert_eq!(table.name(50, 2), Some("b"));
        assert_eq!(table.name(99, 2), Some("b"));
        assert_eq!(table.name(100, 2), None, "the newest generation never saw 2");
        assert_eq!(table.name(100, 3), Some("c"));
        assert_eq!(table.name(500, 9), None);
        assert_eq!(table.latest(2), Some("b"));
        assert_eq!(table.latest(3), Some("c"));
        assert_eq!(table.lanes(), &[1, 3]);
        assert_eq!((table.era(-5), table.era(0), table.era(99), table.era(100)), (0, 1, 1, 2));
        assert_eq!(EnumNames::default().name(0, 1), None);
        assert!(EnumNames::default().lanes().is_empty());
    }
}
