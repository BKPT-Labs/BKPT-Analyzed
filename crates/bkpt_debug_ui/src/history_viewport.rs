// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded, pointer-anchored history navigation, independent of the renderer.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct HistoryViewPreferences {
    pub follow_source: bool,
    pub depth_heat: bool,
    pub gray_grouped: bool,
    pub tooltips: bool,
    pub inspector: bool,
    pub fold_recursion: bool,
}
impl Default for HistoryViewPreferences {
    fn default() -> Self {
        Self {
            follow_source: false,
            depth_heat: true,
            gray_grouped: false,
            tooltips: true,
            inspector: true,
            fold_recursion: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub start: u64,
    pub end: u64,
}
impl Range {
    pub fn new(start: u64, end: u64) -> Self {
        Self {
            start,
            end: end.max(start.saturating_add(1)),
        }
    }
    pub fn span(self) -> u64 {
        self.end.saturating_sub(self.start).max(1)
    }
    pub fn at(self, fraction: f64) -> u64 {
        self.start + (self.span() as f64 * fraction.clamp(0., 1.)) as u64
    }
    pub fn zoom(self, all: Self, fraction: f64, factor: f64) -> Self {
        let fraction = fraction.clamp(0., 1.);
        let span = (self.span() as f64 * factor.clamp(0.01, 100.))
            .round()
            .clamp(1., all.span() as f64);
        let start = self.start as f64 + self.span() as f64 * fraction - span * fraction;
        Self::clamped(all, start, span)
    }
    pub fn pan(self, all: Self, fraction: f64) -> Self {
        Self::clamped(
            all,
            self.start as f64 + self.span() as f64 * fraction,
            self.span() as f64,
        )
    }
    fn clamped(all: Self, start: f64, span: f64) -> Self {
        let span = (span as u64).clamp(1, all.span());
        let start = (start.max(all.start as f64) as u64).min(all.end - span);
        Self {
            start,
            end: start + span,
        }
    }
    pub fn overscan(self, all: Self) -> Self {
        let margin = self.span() / 6;
        Self {
            start: self.start.saturating_sub(margin).max(all.start),
            end: self.end.saturating_add(margin).min(all.end),
        }
    }
    pub fn contains(self, other: Self) -> bool {
        self.start <= other.start && self.end >= other.end
    }
    pub fn follow_growth(self, previous: Self, current: Self) -> Self {
        if self == previous { return current; }
        let start = if self.end >= previous.end {
            current.end.saturating_sub(self.span())
        } else { self.start };
        Self::clamped(current, start as f64, self.span() as f64)
    }
}

/// Stable powers of two avoid changing aggregation cells on every wheel event.
pub(crate) fn cell_width(range: Range, pixels: u32) -> u64 {
    (range
        .span()
        .saturating_mul(5)
        .div_ceil(pixels.max(1) as u64 * 2))
    .max(1)
    .next_power_of_two()
}
pub(crate) fn query_window(visible: Range, all: Range, pixels: u32) -> (Range, u32) {
    let cell = cell_width(visible, pixels.clamp(64, 3000));
    let padded = visible.overscan(all);
    let start = padded.start / cell * cell;
    let count = (padded.end - start).div_ceil(cell);
    let count = (count + count % 2).clamp(26, 1638);
    let end = start.saturating_add(count * cell).min((1 << 53) - 1);
    (Range::new(start, end), (count * 5 / 2) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn growing_history_preserves_zoom_and_pinned_windows_and_clamps_pruning() {
        let old = Range::new(100, 1000);
        let new = Range::new(200, 1200);
        assert_eq!(old.follow_growth(old, new), new);
        assert_eq!(Range::new(800, 1000).follow_growth(old, new), Range::new(1000, 1200));
        assert_eq!(Range::new(300, 500).follow_growth(old, new), Range::new(300, 500));
        assert_eq!(Range::new(100, 150).follow_growth(old, new), Range::new(200, 250));
    }
    #[test]
    fn zoom_keeps_pointer_anchor_and_pan_preserves_span_at_edges() {
        let all = Range::new(100, 10100);
        let r = Range::new(2100, 6100);
        let z = r.zoom(all, 0.25, 0.5);
        assert_eq!(z.at(0.25), r.at(0.25));
        assert_eq!(z.span(), 2000);
        assert_eq!(z.pan(all, -100.), Range::new(100, 2100));
        assert_eq!(z.pan(all, 100.), Range::new(8100, 10100));
        assert_eq!(r.zoom(all, 0., 100.), all);
    }
    #[test]
    fn large_instruction_offsets_retain_small_windows() {
        let all = Range::new(0, (1 << 53) - 1);
        let r = Range::new(all.end - 1000, all.end);
        let z = r.zoom(all, 0.5, 0.5);
        assert_eq!(z.span(), 500);
        assert_eq!(z.at(0.5), r.at(0.5));
        assert!(all.contains(z.overscan(all)));
        assert_eq!(Range::new(0, 1).zoom(all, 0.5, 0.1).span(), 1);
    }
    #[test]
    fn stable_lod_and_missing_preferences() {
        assert_eq!(cell_width(Range::new(0, 1024), 800), 4);
        assert_eq!(cell_width(Range::new(0, 1200), 800), 4);
        let p: HistoryViewPreferences = serde_json::from_str("{}").unwrap();
        assert!(p.depth_heat && p.tooltips && p.inspector);
        assert!(!p.follow_source);
    }
    #[test]
    fn queries_keep_a_stable_grid_and_bounded_payload() {
        let all = Range::new(0, 1_000_000);
        for width in [64, 800, 3000, 8000] {
            let visible = Range::new(10123, 20023);
            let (q, px) = query_window(visible, all, width);
            let cell = cell_width(visible, width.clamp(64, 3000));
            assert_eq!(q.start % cell, 0);
            assert_eq!(q.span() % cell, 0);
            assert_eq!(cell_width(q, px), cell);
            assert!(q.contains(visible));
            assert!((64..=4096).contains(&px));
        }
    }
}
