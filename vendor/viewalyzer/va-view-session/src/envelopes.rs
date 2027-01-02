// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything a recording view has loaded of its traces. Zooming and scrubbing
//! draw from here, so a query is only ever seen as extra detail arriving.
//!
//! The recording is halved again and again. A page holds one such part at the
//! resolution of one query, and the whole recording is always the first page.
//! A page that came back with the recorded samples themselves also serves every
//! closer zoom. Small recordings load completely. Of larger ones the view keeps
//! two view widths on either side, and the places it has already shown.
use crate::{
    headroom,
    wire::{Channel, Command, TraceBin, MAX_COLUMNS},
    Ns,
};
use std::collections::{HashMap, VecDeque};
use va_presentation::traces::source::{Bin, Envelope};

/// The memory that a completely loaded recording may take, with its overviews.
const COMPLETE_BYTES: usize = 1 << 30;
/// Kept of a larger recording.
const PARTIAL_BYTES: usize = 256 << 20;
/// Queries on the way at once. What the user looks at next waits behind these.
const ON_THE_WAY: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Part {
    level: u32,
    index: u64,
}
impl Part {
    const WHOLE: Self = Self { level: 0, index: 0 };

    fn range(self, full: (Ns, Ns)) -> (Ns, Ns) {
        let edge = |index: u64| {
            (full.0 as i128 + ((width(full) * index as i128) >> self.level)) as Ns
        };
        (edge(self.index), edge(self.index + 1))
    }
    /// The part of this level that holds `at`.
    fn holding(full: (Ns, Ns), level: u32, at: Ns) -> Self {
        let width = width(full);
        let offset = (at as i128 - full.0 as i128).clamp(0, width - 1);
        let index = ((((offset + 1) << level) + width - 1) / width - 1) as u64;
        Self { level, index }
    }
    /// This part, then the ever larger ones around it.
    fn outward(self) -> impl Iterator<Item = Self> {
        (0..=self.level).rev().map(move |level| Self {
            level,
            index: self.index >> (self.level - level),
        })
    }
    fn halves(self) -> [Self; 2] {
        [0, 1].map(|half| Self {
            level: self.level + 1,
            index: self.index * 2 + half,
        })
    }
}

fn width(range: (Ns, Ns)) -> i128 {
    (range.1 as i128 - range.0 as i128).max(1)
}

/// The level whose pages give a view this wide at least `columns`.
fn level(full: (Ns, Ns), view: i128, columns: usize) -> u32 {
    // Closer than one column per nanosecond there is nothing more to see.
    let widest = (view * MAX_COLUMNS as i128 / columns.max(1) as i128).max(MAX_COLUMNS as i128);
    let mut level = 0;
    while width(full) >> level > widest {
        level += 1;
    }
    level
}

struct Page {
    bins: Vec<Bin>,
    /// The recorded samples themselves, not their extremes per column.
    exact: bool,
    /// The time that one column stands for, which begins half of it before its bin.
    column: i128,
    used: u64,
}
impl Page {
    fn new(bins: Vec<TraceBin>, range: (Ns, Ns), used: u64) -> Self {
        let exact = bins.iter().all(|bin| bin.at.is_some());
        let columns = bins.len().max(1) as i128;
        let column = (width(range) / columns).max(1);
        let bins = bins
            .into_iter()
            .enumerate()
            .filter(|(_, bin)| bin.min.is_some() || bin.gap)
            .map(|(column, bin)| Bin {
                at: bin.at.or_else(|| {
                    let middle = width(range) * (column as i128 * 2 + 1) / (columns * 2);
                    Some((range.0 as i128 + middle) as Ns)
                }),
                min: bin.min.unwrap_or(f64::NAN),
                max: bin.max.unwrap_or(f64::NAN),
                gap: bin.gap,
            })
            .collect();
        Self { bins, exact, column, used }
    }
    fn bytes(&self) -> usize {
        self.bins.len() * size_of::<Bin>() + size_of::<Self>()
    }
    fn before(&self, at: Ns) -> usize {
        self.bins.partition_point(|bin| bin.at.is_some_and(|t| t < at))
    }
    /// What this page knows of a range. `first` and `last` also take the neighbor
    /// outside, where the lines come from and go to.
    fn put(&self, (start, end): (Ns, Ns), first: bool, last: bool, out: &mut Vec<Bin>) {
        let (mut from, mut to) = (self.before(start), self.before(end));
        if self.exact {
            from = from.saturating_sub(usize::from(first));
            to = (to + usize::from(last)).min(self.bins.len());
            out.extend_from_slice(&self.bins[from..to]);
            return;
        }
        // The extremes of a column can be anywhere in it. One that reaches over an edge
        // of the range also stands at that edge, also when its middle is far outside.
        let (half, last_at) = (self.column / 2 + 1, end.saturating_sub(1).max(start));
        let middle = |bin: &Bin| bin.at.unwrap_or(start) as i128;
        let over_start = |bin: &Bin| middle(bin) - half <= start as i128 && middle(bin) + half >= start as i128;
        let over_end = |bin: &Bin| middle(bin) - half <= last_at as i128 && middle(bin) + half >= last_at as i128;
        let at = |bin: &Bin, at| Bin { at: Some(at), ..bin.clone() };
        match from.checked_sub(1).and_then(|index| self.bins.get(index)).filter(|bin| over_start(bin))
            .or_else(|| self.bins.get(from).filter(|bin| over_start(bin)))
        {
            Some(bin) => out.push(at(bin, start)),
            None => from = from.saturating_sub(usize::from(first)),
        }
        let edge = self.bins.get(to).filter(|bin| over_end(bin))
            .or_else(|| to.checked_sub(1).and_then(|index| self.bins.get(index)).filter(|bin| over_end(bin)));
        if edge.is_none() {
            to = (to + usize::from(last)).min(self.bins.len());
        }
        out.extend_from_slice(&self.bins[from..to]);
        out.extend(edge.map(|bin| at(bin, last_at)));
    }
}

#[derive(Default)]
struct Trace {
    samples: u64,
    loaded: u64,
    pages: HashMap<Part, Page>,
    /// What the view needs, most urgent first. The first `shown` are on screen.
    wanted: Vec<Part>,
    shown: usize,
    /// Parts nobody has asked for yet.
    rest: VecDeque<Part>,
    failed: HashMap<Part, String>,
}
impl Trace {
    fn best(&self, part: Part) -> Option<Part> {
        part.outward().find(|part| self.pages.contains_key(part))
    }
    /// Another query would not show more here.
    fn settled(&self, part: Part) -> bool {
        self.failed.contains_key(&part)
            || self.pages.contains_key(&part)
            || part.outward().any(|outer| self.pages.get(&outer).is_some_and(|page| page.exact))
    }
    fn on_screen(&self) -> &[Part] {
        &self.wanted[..self.shown]
    }
}

pub(crate) struct Envelopes {
    full: (Ns, Ns),
    complete: bool,
    limit: usize,
    traces: HashMap<i64, Trace>,
    sent: Vec<(i64, Part)>,
    bytes: usize,
    clock: u64,
    revision: u64,
}
impl Envelopes {
    pub(crate) fn new(full: (Ns, Ns), channels: &[Channel]) -> Self {
        // The coarser pages above the samples take about as much again.
        let samples = channels.iter().fold(0u64, |sum, channel| sum.saturating_add(channel.count));
        let complete = samples.saturating_mul(2 * size_of::<Bin>() as u64) <= COMPLETE_BYTES as u64;
        Self {
            full,
            complete,
            limit: if complete { COMPLETE_BYTES } else { PARTIAL_BYTES },
            traces: channels
                .iter()
                .map(|channel| (channel.actor, Trace { samples: channel.count, ..Default::default() }))
                .collect(),
            sent: Vec::new(),
            bytes: 0,
            clock: 0,
            revision: 0,
        }
    }
    /// Changes when something a view has asked for arrives.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }
    /// A chart on screen still waits for its detail.
    pub(crate) fn busy(&self) -> bool {
        self.traces.values().any(|trace| trace.on_screen().iter().any(|part| !trace.settled(*part)))
    }
    pub(crate) fn error(&self) -> Option<String> {
        self.traces
            .values()
            .find_map(|trace| trace.on_screen().iter().find_map(|part| trace.failed.get(part)).cloned())
    }

    /// The best that is loaded for `view` and around it, without waiting.
    /// `travel` is the distance a replay covers while a query is answered.
    pub(crate) fn view(&mut self, id: i64, view: (Ns, Ns), columns: usize, travel: i128) -> Option<Envelope> {
        let full = self.full;
        let wide = width(view);
        let level = level(full, wide, columns);
        let travel = travel.clamp(-8 * wide, 8 * wide);
        let parts = |range: (Ns, Ns)| {
            let last = range.1.saturating_sub(1).max(range.0);
            Part::holding(full, level, range.0).index..=Part::holding(full, level, last).index
        };
        let screen = parts(view);
        let near: Vec<_> = parts(headroom::timeline_window_toward(view, None, full, travel))
            .map(|index| Part { level, index })
            .collect();
        let middle = Part::holding(full, level, (view.0 as i128 + wide / 2) as Ns).index;
        let mut wanted = near.clone();
        wanted.sort_by_key(|part| (!screen.contains(&part.index), part.index.abs_diff(middle)));
        let mut shown = wanted.iter().filter(|part| screen.contains(&part.index)).count();
        if level > 0 {
            wanted.insert(0, Part::WHOLE);
            shown += 1;
        }

        self.clock += 1;
        let trace = self.traces.entry(id).or_default();
        trace.failed.retain(|part, _| wanted.contains(part));
        trace.wanted = wanted;
        trace.shown = shown;
        let pending = trace.on_screen().iter().any(|part| !trace.settled(*part));
        let failed = trace.on_screen().iter().any(|part| trace.failed.contains_key(part));
        let envelope = |range, bins| Envelope {
            range,
            bins,
            revision: Some(self.revision),
            pending,
            failed,
        };

        let sources: Vec<_> = near.iter().map(|part| trace.best(*part)).collect();
        // One page with every sample around the view: nothing to put together,
        // and the chart keeps its drawing while the view moves inside it.
        if let Some(source) = sources.first().copied().flatten() {
            if sources.iter().all(|other| *other == Some(source)) {
                if let Some(page) = trace.pages.get_mut(&source).filter(|page| page.exact) {
                    page.used = self.clock;
                    return Some(envelope(source.range(full), page.bins.clone()));
                }
            }
        }
        let mut bins = Vec::new();
        let mut position = 0;
        while position < near.len() {
            // Neighbors from the same page have no border between them.
            let source = sources[position];
            let count = sources[position..].iter().take_while(|other| **other == source).count();
            let next = position + count;
            if let Some(page) = source.and_then(|source| trace.pages.get_mut(&source)) {
                page.used = self.clock;
                let range = (near[position].range(full).0, near[next - 1].range(full).1);
                page.put(range, position == 0, next == near.len(), &mut bins);
            }
            position = next;
        }
        let range = (near.first()?.range(full).0, near.last()?.range(full).1);
        sources.iter().any(Option::is_some).then(|| envelope(range, bins))
    }

    fn query(&self, id: i64, part: Part) -> Command {
        let (start_ns, end_ns) = part.range(self.full);
        Command::Envelope { channel: id, start_ns, end_ns, columns: MAX_COLUMNS }
    }
    /// The next query to send, until enough are on the way.
    pub(crate) fn next(&mut self) -> Option<Command> {
        if self.sent.len() >= ON_THE_WAY {
            return None;
        }
        // What is on screen in any chart comes before what lies beside it.
        let urgent = self
            .traces
            .iter()
            .filter_map(|(id, trace)| {
                let rank = trace.wanted.iter().position(|part| {
                    !trace.settled(*part) && !self.sent.contains(&(*id, *part))
                })?;
                Some((rank >= trace.shown, rank, *id, trace.wanted[rank]))
            })
            .min();
        let (id, part) = match urgent {
            Some((_, _, id, part)) => (id, part),
            None => self.rest()?,
        };
        self.sent.push((id, part));
        Some(self.query(id, part))
    }
    /// The rest of a small recording, one part at a time while nothing else waits.
    fn rest(&mut self) -> Option<(i64, Part)> {
        if !self.complete || !self.sent.is_empty() || self.bytes >= self.limit {
            return None;
        }
        self.traces.iter_mut().find_map(|(id, trace)| {
            while let Some(part) = trace.rest.pop_front() {
                if !trace.settled(part) {
                    return Some((*id, part));
                }
            }
            None
        })
    }
    /// Keep a reply. True if a view shows it or is about to.
    pub(crate) fn receive(&mut self, query: &Command, reply: Result<Vec<TraceBin>, String>) -> bool {
        let Some(at) = self.sent.iter().position(|(id, part)| self.query(*id, *part) == *query) else {
            return false;
        };
        let (id, part) = self.sent.swap_remove(at);
        let trace = self.traces.entry(id).or_default();
        let wanted = trace.wanted.contains(&part);
        match reply {
            Ok(bins) => {
                let range = part.range(self.full);
                let page = Page::new(bins, range, self.clock);
                trace.loaded = trace.loaded.saturating_add(page.bins.len() as u64);
                // A waveform never answers with its samples. Past a few columns
                // for each of them there is nothing left to load.
                if self.complete
                    && !page.exact
                    && width(range) > MAX_COLUMNS as i128
                    && trace.loaded < trace.samples.saturating_mul(4)
                {
                    for half in part.halves() {
                        if !trace.rest.contains(&half) {
                            trace.rest.push_back(half);
                        }
                    }
                }
                self.bytes += page.bytes();
                if let Some(old) = trace.pages.insert(part, page) {
                    self.bytes -= old.bytes();
                }
                self.trim();
            }
            Err(error) => {
                trace.failed.insert(part, error);
            }
        }
        self.revision += u64::from(wanted);
        wanted
    }
    fn trim(&mut self) {
        while self.bytes > self.limit {
            let oldest = self
                .traces
                .iter()
                .flat_map(|(id, trace)| {
                    trace
                        .pages
                        .iter()
                        .filter(|(part, _)| **part != Part::WHOLE && !trace.wanted.contains(part))
                        .map(|(part, page)| (page.used, *id, *part))
                })
                .min();
            let Some((_, id, part)) = oldest else { return };
            if let Some(page) = self.traces.get_mut(&id).and_then(|trace| trace.pages.remove(&part)) {
                self.bytes -= page.bytes();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const ID: i64 = 7;
    const SCREEN: usize = 2048;

    fn channel(actor: i64, count: usize) -> Channel {
        Channel {
            style: Default::default(),
            actor,
            name: format!("trace {actor}"),
            count: count as u64,
            first_ns: 0,
            last_ns: 0,
        }
    }
    /// One sample every 1,000 ns that counts up, so that every value names its time.
    fn samples(count: usize) -> Vec<(Ns, f64)> {
        (0..count).map(|i| (i as Ns * 1000, i as f64)).collect()
    }
    /// The engine's answer: the samples if they fit in the columns, one more on
    /// either side, or else the extremes of each column.
    fn answer(samples: &[(Ns, f64)], query: &Command) -> Vec<TraceBin> {
        let Command::Envelope { start_ns, end_ns, columns, .. } = *query else {
            panic!("{query:?}")
        };
        let from = samples.partition_point(|s| s.0 < start_ns);
        let to = samples.partition_point(|s| s.0 <= end_ns);
        if to - from <= columns * 2 {
            return samples[from.saturating_sub(1)..(to + 1).min(samples.len())]
                .iter()
                .map(|(t, v)| TraceBin { at: Some(*t), min: Some(*v), max: Some(*v), gap: false })
                .collect();
        }
        let mut bins = vec![TraceBin::default(); columns];
        for (t, v) in &samples[from..to] {
            let column = (*t as i128 - start_ns as i128) * columns as i128 / width((start_ns, end_ns));
            let bin = &mut bins[(column as usize).min(columns - 1)];
            bin.min = Some(bin.min.map_or(*v, |min| min.min(*v)));
            bin.max = Some(bin.max.map_or(*v, |max| max.max(*v)));
        }
        bins
    }
    /// Answer what is on the way until nothing more is asked for.
    fn settle(cache: &mut Envelopes, samples: &[(Ns, f64)]) -> usize {
        let mut asked = 0;
        let mut queue = VecDeque::new();
        loop {
            queue.extend(std::iter::from_fn(|| cache.next()));
            let Some(query) = queue.pop_front() else { return asked };
            asked += 1;
            cache.receive(&query, Ok(answer(samples, &query)));
        }
    }
    /// No blank: the chart has something to draw over the whole view.
    fn covers(envelope: &Envelope, view: (Ns, Ns), full: (Ns, Ns), step: Ns) {
        let times: Vec<_> = envelope.bins.iter().map(|bin| bin.at.unwrap()).collect();
        assert!(times.is_sorted(), "{view:?}");
        assert!(envelope.range.0 <= view.0.max(full.0) && envelope.range.1 >= view.1.min(full.1));
        // A line needs a point on either side of the view, or right beside its edges.
        let left = times.iter().copied().find(|t| *t >= view.0).unwrap_or(Ns::MAX);
        let right = times.iter().copied().rfind(|t| *t <= view.1).unwrap_or(Ns::MIN);
        assert!(times[0] <= view.0 || left - view.0 <= step, "blank at the left of {view:?}: {left}");
        assert!(times[times.len() - 1] >= view.1 || view.1 - right <= step, "blank at the right of {view:?}: {right}");
        assert!(left.min(view.1) - right.max(view.0) <= step.max(view.1 - view.0), "{view:?}");
    }

    #[test]
    fn a_small_trace_is_asked_for_once_and_then_drawn_from_memory() {
        let samples = samples(1370);
        let full = (0, 1_370_000);
        let mut cache = Envelopes::new(full, &[channel(ID, samples.len())]);
        assert!(cache.view(ID, full, SCREEN, 0).is_none());
        assert!(cache.busy());
        assert_eq!(settle(&mut cache, &samples), 1);
        let revision = cache.revision();
        for view in [full, (400_000, 500_000), (455_000, 455_010), (0, 9_000), (1_300_000, 1_370_000), full] {
            let envelope = cache.view(ID, view, SCREEN, 0).unwrap();
            assert!(!envelope.pending && !cache.busy());
            assert_eq!((envelope.range, envelope.bins.len()), (full, 1370));
            assert_eq!(cache.next(), None, "{view:?}");
        }
        assert_eq!(cache.revision(), revision);
    }

    #[test]
    fn zooming_out_and_scrubbing_never_show_a_blank_while_queries_are_on_the_way() {
        let samples = samples(3_000_000);
        let full = (0, 3_000_000_000);
        let mut cache = Envelopes::new(full, &[channel(ID, samples.len())]);
        cache.complete = false;
        cache.view(ID, full, SCREEN, 0);
        settle(&mut cache, &samples);
        let deep = (1_500_000_000, 1_500_400_000);
        cache.view(ID, deep, SCREEN, 0);
        settle(&mut cache, &samples);
        // Not one reply arrives during these.
        let coarse = width(full) as Ns / MAX_COLUMNS as Ns * 2;
        let (mut view, mut steps) = (deep, 0);
        while width(view) < width(full) {
            let grow = (width(view) / 4) as Ns;
            view = ((view.0 - grow).max(full.0), (view.1 + grow).min(full.1));
            let envelope = cache.view(ID, view, SCREEN, 0).unwrap();
            covers(&envelope, view, full, coarse);
            steps += 1;
        }
        assert!(steps > 15);
        let wide = 30_000_000;
        for start in (0..full.1 - wide).step_by(70_000_000) {
            let view = (start, start + wide);
            covers(&cache.view(ID, view, SCREEN, 0).unwrap(), view, full, coarse);
        }
    }

    #[test]
    fn a_spike_shows_wherever_its_detail_has_come_or_not() {
        let full = (0, 3_000_000_000);
        // Also right beside the middle of the recording, where its parts meet.
        for spike in [0, 1, 777_777, 1_499_999, 1_500_000, 1_500_001, 2_999_999] {
            let mut samples = samples(3_000_000);
            samples[spike].1 = 1e9;
            let at = samples[spike].0;
            for arrived in 0..6 {
                let mut cache = Envelopes::new(full, &[channel(ID, samples.len())]);
                cache.complete = false;
                cache.view(ID, full, SCREEN, 0);
                settle(&mut cache, &samples);
                for wide in [10, 3_000, 700_000, 40_000_000] {
                    for shift in [0, wide / 3, wide] {
                        let from = (at - shift).clamp(full.0, full.1 - wide);
                        let view = (from, from + wide);
                        cache.view(ID, view, SCREEN, 0);
                        let queries: Vec<_> = (0..arrived).map_while(|_| cache.next()).collect();
                        for query in queries {
                            cache.receive(&query, Ok(answer(&samples, &query)));
                        }
                        cache.sent.clear();
                        let envelope = cache.view(ID, view, SCREEN, 0).unwrap();
                        assert!(envelope.bins.iter().map(|bin| bin.at).is_sorted(), "{view:?}");
                        assert!(envelope.bins.iter().any(|bin| bin.max == 1e9), "{at} in {view:?} after {arrived}");
                    }
                }
            }
        }
    }

    #[test]
    fn two_view_widths_on_either_side_are_loaded_at_full_detail() {
        let samples = samples(3_000_000);
        let full = (0, 3_000_000_000);
        let mut cache = Envelopes::new(full, &[channel(ID, samples.len())]);
        cache.complete = false;
        let wide = 40_000_000;
        let at = 1_000_000_000;
        cache.view(ID, (at, at + wide), SCREEN, 0);
        settle(&mut cache, &samples);
        for start in (at - 2 * wide..=at + 2 * wide).step_by(wide as usize / 8) {
            let view = (start, start + wide);
            let envelope = cache.view(ID, view, SCREEN, 0).unwrap();
            assert!(!envelope.pending, "{start}");
            let on_screen = envelope.bins.iter().filter(|bin| {
                bin.at.is_some_and(|t| (view.0..view.1).contains(&t))
            });
            assert!(on_screen.count() >= SCREEN);
        }
        // Back at the first place nothing is asked for again.
        cache.view(ID, (at, at + wide), SCREEN, 0);
        assert_eq!(cache.next(), None);
    }

    #[test]
    fn a_recording_that_fits_is_loaded_completely_without_the_view_moving() {
        let samples = samples(60_000);
        let full = (0, 60_000_000);
        let mut cache = Envelopes::new(full, &[channel(ID, samples.len())]);
        cache.view(ID, full, SCREEN, 0);
        let shown = cache.next().unwrap();
        assert!(cache.receive(&shown, Ok(answer(&samples, &shown))));
        // The rest comes one by one and does not disturb the charts.
        let revision = cache.revision();
        let query = cache.next().unwrap();
        assert_eq!(cache.next(), None);
        assert!(!cache.receive(&query, Ok(answer(&samples, &query))));
        assert!(settle(&mut cache, &samples) < 40);
        assert_eq!(cache.revision(), revision);
        for start in (0..59_000_000).step_by(700_001) {
            let view = (start, start + 900_000);
            let envelope = cache.view(ID, view, SCREEN, 0).unwrap();
            assert!(!envelope.pending);
            assert_eq!(cache.next(), None);
            let drawn: Vec<_> = envelope.bins.iter().filter(|bin| {
                bin.at.is_some_and(|t| (view.0..=view.1).contains(&t))
            }).map(|bin| (bin.at.unwrap(), bin.min)).collect();
            let recorded: Vec<_> = samples.iter().copied()
                .filter(|(t, _)| (view.0..=view.1).contains(t)).collect();
            assert_eq!(drawn, recorded, "every recorded sample, once");
        }
    }

    #[test]
    fn a_waveform_that_only_answers_in_columns_stops_loading() {
        let full = (0, 1_000_000_000);
        let mut cache = Envelopes::new(full, &[channel(ID, 100_000)]);
        cache.view(ID, full, SCREEN, 0);
        let mut asked = 0;
        while let Some(query) = cache.next() {
            asked += 1;
            assert!(asked < 200);
            let column = TraceBin { at: None, min: Some(0.), max: Some(1.), gap: false };
            cache.receive(&query, Ok(vec![column; MAX_COLUMNS]));
        }
        assert!(asked > 50);
    }

    #[test]
    fn every_chart_on_screen_goes_first_and_few_queries_wait() {
        let full = (0, 3_000_000_000);
        let mut cache = Envelopes::new(full, &[channel(1, 3_000_000), channel(2, 3_000_000)]);
        for id in [1, 2] {
            cache.view(id, full, SCREEN, 0);
        }
        let first: Vec<_> = std::iter::from_fn(|| cache.next()).collect();
        assert_eq!(first.len(), 2);
        let samples = samples(3_000_000);
        for query in &first {
            cache.receive(query, Ok(answer(&samples, query)));
        }
        let view = (1_000_000_000, 1_020_000_000);
        for id in [1, 2] {
            cache.view(id, view, SCREEN, 0);
        }
        let next: Vec<_> = std::iter::from_fn(|| cache.next()).collect();
        assert_eq!(next.len(), ON_THE_WAY);
        for (query, id) in next.iter().zip([1, 2]) {
            let Command::Envelope { channel, start_ns, end_ns, .. } = query else { panic!() };
            assert_eq!(*channel, id);
            assert!(*start_ns < view.1 && *end_ns > view.0, "{query:?}");
        }
    }

    #[test]
    fn what_is_kept_of_a_large_recording_has_a_limit() {
        let samples = samples(3_000_000);
        let full = (0, 3_000_000_000);
        let mut cache = Envelopes::new(full, &[channel(ID, samples.len())]);
        cache.complete = false;
        cache.limit = 12 * MAX_COLUMNS * size_of::<Bin>();
        for start in (0..2_900_000_000).step_by(100_000_000) {
            cache.view(ID, (start, start + 50_000_000), SCREEN, 0);
            settle(&mut cache, &samples);
            assert!(cache.bytes <= cache.limit);
            assert!(cache.traces[&ID].rest.is_empty(), "nothing is loaded in the background");
            assert_eq!(cache.bytes, cache.traces[&ID].pages.values().map(Page::bytes).sum::<usize>());
            assert!(!cache.busy());
        }
        assert!(cache.traces[&ID].pages.contains_key(&Part::WHOLE));
    }

    #[test]
    fn a_refused_query_is_reported_and_not_repeated() {
        let samples = samples(3_000_000);
        let full = (0, 3_000_000_000);
        let mut cache = Envelopes::new(full, &[channel(ID, samples.len())]);
        cache.complete = false;
        cache.view(ID, full, SCREEN, 0);
        settle(&mut cache, &samples);
        let view = (1_000_000_000, 1_020_000_000);
        cache.view(ID, view, SCREEN, 0);
        while let Some(query) = cache.next() {
            cache.receive(&query, Err("unreadable".into()));
        }
        let envelope = cache.view(ID, view, SCREEN, 0).unwrap();
        assert!(envelope.failed && !envelope.pending && !envelope.bins.is_empty());
        assert_eq!(cache.error().as_deref(), Some("unreadable"));
        assert_eq!(cache.next(), None);
        // Elsewhere, and back again, it gets another chance.
        cache.view(ID, full, SCREEN, 0);
        assert_eq!(cache.error(), None);
        cache.view(ID, view, SCREEN, 0);
        assert!(cache.next().is_some());
    }

    #[test]
    fn parts_meet_without_a_gap_at_every_level() {
        for full in [(0, 1_000_003), (-77, 12_345_678_901), (Ns::MIN, Ns::MAX)] {
            for level in [1, 2, 5, 8] {
                let mut from = full.0;
                for index in 0..1u64 << level {
                    let part = Part { level, index };
                    let (start, end) = part.range(full);
                    assert_eq!(start, from);
                    assert!(end > start);
                    for at in [start, ((start as i128 + end as i128) / 2) as Ns, end - 1] {
                        assert_eq!(Part::holding(full, level, at), part);
                    }
                    let [left, right] = part.halves().map(|half| half.range(full));
                    assert_eq!((left.0, right.1), (start, end));
                    from = end;
                }
                assert_eq!(from, full.1);
            }
        }
    }
}
