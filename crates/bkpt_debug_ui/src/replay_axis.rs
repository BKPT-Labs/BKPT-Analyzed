// SPDX-License-Identifier: GPL-3.0-or-later
//! A recording's raw observation clock and its optional compact presentation.
use bkpt_debug_runtime::recordings::SampleBreaks;
use crate::trace_charts::SampleRing;
use std::{cell::RefCell, collections::VecDeque, ops::Range, rc::{Rc, Weak}};

/// Replay supplies immutable overview rings. Keep only geometry requested by visible charts.
#[derive(Debug)]
struct ProjectedSignal {
    source: Weak<RefCell<VecDeque<(i64, f64)>>>,
    indices: Range<usize>,
    split: bool,
    window: Option<(i64, i64)>,
    rings: Vec<SampleRing>,
}

#[derive(Debug)]
struct Fold {
    raw: Range<i64>,
    display: Range<i64>,
    /// Playing time excludes the whole fold, including its visible representation.
    play: i64,
}

#[derive(Debug)]
pub(crate) struct ReplayAxis {
    raw: Range<i64>,
    display_end: i64,
    folds: Vec<Fold>,
    sample_breaks: SampleBreaks,
    projections: RefCell<VecDeque<ProjectedSignal>>,
}

impl ReplayAxis {
    pub(crate) fn new(
        start: i64,
        end: i64,
        intervals: impl IntoIterator<Item = (i64, i64)>,
    ) -> Self {
        let start = start.max(0);
        let end = end.max(start);
        let mut intervals: Vec<_> = intervals
            .into_iter()
            .filter(|&(a, b)| start <= a && a < b && b <= end)
            .collect();
        intervals.sort_unstable();
        // Never interpret conflicting evidence as permission to skip time.
        if intervals.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            intervals.clear();
        }
        let folded: i64 = intervals.iter().map(|(a, b)| b - a).sum();
        let observed = end - start - folded;
        // Reserve visible space at each break without letting hours of waiting
        // dwarf a short run. A recording consisting entirely of stops still fits.
        let budget = if observed == 0 {
            100_000_000
        } else {
            (observed / intervals.len().max(1) as i64 / 8).clamp(1, 100_000_000)
        };
        let (mut removed, mut skipped) = (0, 0);
        let sample_breaks = SampleBreaks::new(intervals.iter().copied());
        let folds = intervals
            .into_iter()
            .map(|(a, b)| {
                let width = (b - a).min(budget);
                let display = a - removed..a - removed + width;
                let play = a - skipped;
                removed += b - a - width;
                skipped += b - a;
                Fold {
                    raw: a..b,
                    display,
                    play,
                }
            })
            .collect();
        Self {
            raw: start..end,
            display_end: end - removed,
            folds,
            sample_breaks,
            projections: Default::default(),
        }
    }

    /// A time scale can expand a halt without making the values on either side continuous.
    pub(crate) fn with_sample_breaks(
        mut self,
        intervals: impl IntoIterator<Item = (i64, i64)>,
    ) -> Self {
        let ranges = self
            .folds
            .iter()
            .map(|fold| (fold.raw.start, fold.raw.end))
            .chain(intervals)
            .filter(|&(a, b)| self.raw.start <= a && b <= self.raw.end);
        self.sample_breaks = SampleBreaks::new(ranges);
        self
    }

    pub(crate) fn bounds(&self) -> (i64, i64) {
        (self.raw.start, self.display_end)
    }

    pub(crate) fn display(&self, raw: i64) -> i64 {
        let raw = raw.clamp(self.raw.start, self.raw.end);
        let index = self.folds.partition_point(|fold| fold.raw.end <= raw);
        if let Some(fold) = self.folds.get(index).filter(|f| raw >= f.raw.start) {
            return interpolate(raw, &fold.raw, &fold.display);
        }
        raw - index
            .checked_sub(1)
            .map_or(0, |i| self.folds[i].raw.end - self.folds[i].display.end)
    }

    pub(crate) fn raw(&self, display: i64) -> i64 {
        let display = display.clamp(self.raw.start, self.display_end);
        let index = self
            .folds
            .partition_point(|fold| fold.display.end <= display);
        if let Some(fold) = self.folds.get(index).filter(|f| display >= f.display.start) {
            return interpolate(display, &fold.display, &fold.raw);
        }
        display
            + index
                .checked_sub(1)
                .map_or(0, |i| self.folds[i].raw.end - self.folds[i].display.end)
    }

    pub(crate) fn fold_at(&self, raw: i64) -> Option<(i64, i64)> {
        let f = self
            .folds
            .get(self.folds.partition_point(|f| f.raw.end <= raw))?;
        f.raw.contains(&raw).then_some((f.raw.start, f.raw.end))
    }

    pub(crate) fn advance(&self, raw: i64, elapsed: i64) -> i64 {
        let raw = raw.clamp(self.raw.start, self.raw.end);
        if elapsed <= 0 {
            return raw;
        }
        let index = self.folds.partition_point(|f| f.raw.end <= raw);
        let skipped_through = |index: usize| {
            index
                .checked_sub(1)
                .map_or(0, |i| self.folds[i].raw.end - self.folds[i].play)
        };
        let played = self
            .folds
            .get(index)
            .filter(|f| f.raw.contains(&raw))
            .map_or_else(|| raw - skipped_through(index), |f| f.play);
        let next = played.saturating_add(elapsed);
        next.saturating_add(skipped_through(
            self.folds.partition_point(|f| f.play <= next),
        ))
        .min(self.raw.end)
    }

    pub(crate) fn visible_breaks(
        &self,
        start: i64,
        end: i64,
    ) -> impl Iterator<Item = (i64, i64)> + '_ {
        let first = self.folds.partition_point(|f| f.display.end < start);
        self.folds[first..]
            .iter()
            .take_while(move |f| f.display.start <= end)
            .map(|f| (f.display.start, f.display.end))
    }

    pub(crate) fn separates(&self, from: i64, to: i64) -> bool {
        self.sample_breaks.separates(from, to)
    }
}

fn interpolate(at: i64, from: &Range<i64>, to: &Range<i64>) -> i64 {
    let offset = i128::from(at - from.start) * i128::from(to.end - to.start);
    to.start + (offset / i128::from(from.end - from.start)) as i64
}

/// Screen coordinates live on the display axis; samples, names and readouts use raw nanoseconds.
#[derive(Clone, Copy)]
pub(crate) struct PlotWindow<'a> {
    pub start: i64,
    pub end: i64,
    pub axis: Option<&'a ReplayAxis>,
}

impl PlotWindow<'_> {
    pub fn projected_points(self, ring: &SampleRing) -> SampleRing {
        let Some(axis) = self.axis else { return ring.clone() };
        if axis.folds.is_empty() { return ring.clone(); }
        self.project(axis, ring, false).pop().unwrap_or_default()
    }

    pub fn projected_runs(self, ring: &SampleRing) -> Vec<SampleRing> {
        let (start, end) = self.raw_bounds();
        let samples = ring.borrow();
        if samples.front().is_none_or(|p| p.0 > end) || samples.back().is_none_or(|p| p.0 < start) {
            return Vec::new();
        }
        let Some(axis) = self.axis else { return vec![ring.clone()] };
        let split = axis.separates(samples[0].0, samples[samples.len() - 1].0);
        drop(samples);
        if axis.folds.is_empty() && !split { return vec![ring.clone()]; }
        self.project(axis, ring, split)
    }

    fn project(self, axis: &ReplayAxis, ring: &SampleRing, split: bool) -> Vec<SampleRing> {
        let (start, end) = (axis.raw(self.start), axis.raw(self.end));
        let samples = ring.borrow();
        let first = samples.partition_point(|s| s.0 < start).saturating_sub(1);
        let after = (samples.partition_point(|s| s.0 <= end) + 1).min(samples.len());
        let indices = first..after;
        let source = Rc::downgrade(ring);
        let window = split.then_some((start, end));
        let mut entries = axis.projections.borrow_mut();
        if let Some(entry) = entries.iter().find(|e| e.source.ptr_eq(&source) &&
            e.indices == indices && e.split == split && e.window == window) {
            return entry.rings.clone();
        }
        let project = |range: Range<usize>| Rc::new(RefCell::new(samples.range(range)
            .map(|&(time, value)| (axis.display(time), value)).collect()));
        let rings: Vec<_> = if split {
            self.sample_runs(&samples, indices.clone())
                .filter(|r| samples[r.start].0 <= end && samples[r.end-1].0 >= start)
                .map(project).collect()
        } else {
            vec![project(indices.clone())]
        };
        entries.retain(|e| e.source.strong_count() != 0 && !(e.source.ptr_eq(&source) && split == e.split));
        // The recording reader supplies per-column extrema. Bound additional mapped geometry
        // independently of the number of channels, view changes, or disjoint capture epochs.
        const BUDGET: usize = 128 * 1024;
        let cost = indices.len();
        if cost <= BUDGET {
            let mut used = entries.iter().map(|e| e.indices.len()).sum::<usize>() + cost;
            while used > BUDGET || entries.len() >= 128 {
                let Some(old) = entries.pop_front() else { break };
                used -= old.indices.len();
            }
            entries.push_back(ProjectedSignal { source, indices, split, window, rings: rings.clone() });
        }
        rings
    }

    pub fn raw_bounds(self) -> (i64, i64) {
        self.axis.map_or((self.start, self.end), |a| {
            (a.raw(self.start), a.raw(self.end))
        })
    }

    pub fn fraction(self, raw: i64) -> f64 {
        let display = self.axis.map_or(raw, |a| a.display(raw));
        (display.saturating_sub(self.start) as f64 / (self.end - self.start).max(1) as f64)
            .clamp(0., 1.)
    }

    pub fn crosses_break(self, first: i64, last: i64) -> bool {
        self.axis.is_some_and(|axis| axis.separates(first, last))
    }

    /// Split existing sample runs at a fold. Never extend a value through an interval
    /// just because its two bounding observations landed near each other on screen.
    pub fn sample_runs<'a>(
        self,
        samples: &'a std::collections::VecDeque<(i64, f64)>,
        indices: Range<usize>,
    ) -> impl Iterator<Item = Range<usize>> + 'a
    where
        Self: 'a,
    {
        let mut start = indices.start;
        let axis: Option<&'a ReplayAxis> = self.axis;
        std::iter::from_fn(move || {
            if start >= indices.end {
                return None;
            }
            let first = samples[start].0;
            let gap = axis.and_then(|a| a.sample_breaks.next_after(first));
            let end = gap.map_or(indices.end, |gap| {
                // An actual observation inside a fold remains visible as an isolated point.
                let limit = gap.start.max(first);
                samples.partition_point(|s| s.0 <= limit).min(indices.end)
            });
            let run = start..end;
            start = end;
            Some(run)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SEC: i64 = 1_000_000_000;

    #[test]
    fn compact_projection_reuses_the_visible_samples_and_keeps_gaps_in_lines_only() {
        let axis = ReplayAxis::new(0, 100_000, [(80, 20_000)]);
        let ring: SampleRing = Rc::new(RefCell::new((0..=100_000).step_by(5)
            .map(|t| (t, t as f64)).collect()));
        let window = PlotWindow { start: axis.display(70), end: axis.display(95), axis: Some(&axis) };
        let points = window.projected_points(&ring);
        assert!(points.borrow().len() < 12);
        assert!(Rc::ptr_eq(&points, &window.projected_points(&ring)));
        let runs = window.projected_runs(&ring);
        assert!(runs.len() > 1);
        assert!(runs.iter().all(|r| r.borrow().iter().all(|&(t, value)| t == axis.display(value as i64))));
        assert!(axis.projections.borrow().iter().map(|p| p.indices.len()).sum::<usize>() < 24);
    }

    #[test]
    fn observed_time_and_action_boundaries_survive_compression() {
        // Attach halted for five minutes, capture four seconds, then free-run for a minute.
        let axis = ReplayAxis::new(0, 365 * SEC, [(304 * SEC, 364 * SEC), (0, 300 * SEC)]);
        let cap = 100_000_000;
        assert_eq!(axis.bounds(), (0, 5 * SEC + 2 * cap));
        assert_eq!(axis.display(150 * SEC), cap / 2);
        assert_eq!(axis.raw(cap / 2), 150 * SEC);
        for t in [
            0,
            300 * SEC,
            300 * SEC + 1,
            302 * SEC,
            304 * SEC,
            364 * SEC,
            365 * SEC,
        ] {
            assert_eq!(axis.raw(axis.display(t)), t);
        }
        assert_eq!(axis.advance(0, 1), 300 * SEC + 1);
        assert_eq!(axis.advance(301 * SEC, 3 * SEC), 364 * SEC);
        assert_eq!(axis.advance(305 * SEC, 2 * SEC), 365 * SEC);
        assert_eq!(axis.advance(222 * SEC, 0), 222 * SEC);
        let full = ReplayAxis::new(0, 365 * SEC, []);
        assert_eq!(full.advance(0, 10 * SEC), 10 * SEC);
        assert_eq!(full.display(364 * SEC), 364 * SEC);
    }

    #[test]
    fn full_time_keeps_uncaptured_runs_discontinuous() {
        let axis = ReplayAxis::new(0, 120, []).with_sample_breaks([(80, 110), (10, 75)]);
        assert_eq!(axis.raw(63), 63);
        assert_eq!(axis.advance(10, 7), 17);
        let view = PlotWindow {
            start: 0,
            end: 120,
            axis: Some(&axis),
        };
        let samples = [2, 10, 16, 75, 79, 80, 110, 120].map(|t| (t, 2.0)).into();
        let runs: Vec<_> = view.sample_runs(&samples, 0..8).collect();
        assert_eq!(runs, [0..2, 2..3, 3..6, 6..8]);
        assert!(view.crosses_break(10, 75));
        assert!(!view.crosses_break(75, 80));
    }

    #[test]
    fn adjacent_folds_and_extreme_timestamps_keep_their_boundaries() {
        let a = ReplayAxis::new(7, i64::MAX, [(7, 12), (12, i64::MAX - 2)]);
        assert_eq!(a.advance(7, 1), i64::MAX - 1);
        assert_eq!(a.raw(a.display(12)), 12);
        assert_eq!(a.fold_at(12), Some((12, i64::MAX - 2)));
        assert_eq!(a.raw(i64::MAX), i64::MAX);
        assert_eq!(a.display(-1), 7);
        assert_eq!(ReplayAxis::new(10, 10, []).advance(0, i64::MAX), 10);
        let overlap = ReplayAxis::new(0, 100, [(10, 60), (30, 70)]);
        assert_eq!(overlap.advance(10, 1), 11);
        assert_eq!(overlap.bounds(), (0, 100));
    }
}
