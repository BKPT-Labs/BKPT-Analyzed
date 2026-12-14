// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded numeric history. Frozen chunks make UI snapshots cheap to clone.
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Arc};

const CHUNK: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "usize", into = "usize")]
pub struct WatchHistoryLimit(usize);

impl WatchHistoryLimit {
    pub const CHOICES: [Self; 4] = [Self(1024), Self(8192), Self(32768), Self(65536)];

    pub fn samples(self) -> usize { self.0 }
}

impl Default for WatchHistoryLimit {
    fn default() -> Self { Self(8192) }
}

impl TryFrom<usize> for WatchHistoryLimit {
    type Error = &'static str;

    fn try_from(samples: usize) -> Result<Self, Self::Error> {
        Self::CHOICES.into_iter().find(|limit| limit.0 == samples).ok_or("Unsupported Watch history limit")
    }
}

impl From<WatchHistoryLimit> for usize {
    fn from(limit: WatchHistoryLimit) -> Self { limit.samples() }
}
#[derive(Clone, Copy, Debug, Serialize)]
pub struct TracePoint {
    pub time_us: u64,
    pub value: f64,
    /// A new segment never joins across a capture restart, loss or clock change.
    pub segment: u64,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct TraceSeries {
    #[serde(skip)]
    chunks: VecDeque<Arc<Vec<TracePoint>>>,
    /// A snapshot may still share the first chunk after newer samples displace its prefix.
    #[serde(skip)]
    first_offset: usize,
    #[serde(skip)]
    tail: Vec<TracePoint>,
    #[serde(skip)]
    limit: WatchHistoryLimit,
    pub total: u64,
    pub evicted: u64,
    pub segment: u64,
    /// Absolute sample index of the last clock rewind, independent of loss gaps.
    #[serde(skip)]
    pub clock_epoch: u64,
}
impl TraceSeries {
    pub fn set_limit(&mut self, limit: WatchHistoryLimit) {
        self.limit = limit;
        self.trim_chunks();
    }

    fn trim_chunks(&mut self) {
        let expired = self.len().saturating_sub(self.limit.samples());
        self.evicted += expired as u64;
        self.first_offset += expired;
        while self.first_offset >= CHUNK {
            self.chunks.pop_front();
            self.first_offset -= CHUNK;
        }
    }

    pub fn push(&mut self, time_us: u64, value: f64) {
        if !value.is_finite() {
            self.break_segment();
            return;
        }
        if self.tail.len() == CHUNK {
            self.chunks.push_back(Arc::new(std::mem::replace(
                &mut self.tail,
                Vec::with_capacity(CHUNK),
            )));
        }
        if self.last().is_some_and(|p| time_us < p.time_us) {
            self.break_segment();
            self.clock_epoch = self.total;
        }
        self.tail.push(TracePoint {
            time_us,
            value,
            segment: self.segment,
        });
        self.total += 1;
        self.trim_chunks();
    }
    pub fn break_segment(&mut self) {
        self.segment = self.segment.wrapping_add(1);
    }
    pub fn len(&self) -> usize {
        self.chunks.len() * CHUNK + self.tail.len() - self.first_offset
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn last(&self) -> Option<&TracePoint> {
        self.tail
            .last()
            .or_else(|| self.chunks.back().and_then(|c| c.last()))
    }
    pub fn points(&self) -> impl Iterator<Item = &TracePoint> {
        self.recent(self.len())
    }

    pub fn recent(&self, count: usize) -> impl Iterator<Item = &TracePoint> {
        let offset = self.first_offset + self.len().saturating_sub(count);
        let first_chunk = (offset / CHUNK).min(self.chunks.len());
        self.chunks.range(first_chunk..)
            .flat_map(|c| c.iter())
            .chain(self.tail.iter())
            .skip(offset - first_chunk * CHUNK)
    }
    /// Min/max per screen column preserves narrow spikes with bounded paint work.
    pub fn envelope(&self, columns: usize, window_us: u64) -> Vec<(usize, f64, f64, u64)> {
        let Some(end) = self.last().map(|p| p.time_us) else {
            return vec![];
        };
        let columns = columns.clamp(1, 1024);
        let start = end.saturating_sub(window_us.max(1));
        let mut bins: Vec<Option<(f64, f64, u64)>> = vec![None; columns];
        for p in self
            .points()
            .filter(|p| p.time_us >= start && p.time_us <= end)
        {
            let x = (((p.time_us - start) as u128 * columns as u128 / window_us.max(1) as u128)
                as usize)
                .min(columns - 1);
            match &mut bins[x] {
                Some((lo, hi, segment)) if *segment == p.segment => {
                    *lo = lo.min(p.value);
                    *hi = hi.max(p.value);
                }
                cell => *cell = Some((p.value, p.value, p.segment)),
            }
        }
        bins.into_iter()
            .enumerate()
            .filter_map(|(x, v)| v.map(|(lo, hi, s)| (x, lo, hi, s)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resizing_keeps_newest_samples_and_preserves_a_held_snapshot() {
        let mut series = TraceSeries::default();
        series.set_limit(WatchHistoryLimit::try_from(32768).unwrap());
        for time in 0..24000 {
            series.push(time, time as f64);
        }
        let held = series.clone();
        series.set_limit(WatchHistoryLimit::try_from(1024).unwrap());
        assert_eq!(series.len(), 1024);
        let oldest = series.evicted;
        assert_eq!(series.points().next().unwrap().time_us, oldest);
        for time in 24000..24256 {
            series.push(time, time as f64);
            assert_eq!(series.len(), 1024);
            assert_eq!(series.points().next().unwrap().time_us, time - 1023);
            assert_eq!(series.recent(7).next().unwrap().time_us, time - 6);
        }
        assert_eq!(series.total, 24256);
        assert_eq!(series.points().next().unwrap().time_us, oldest + 256);
        assert_eq!(held.len(), 24000);
        assert_eq!(held.points().next().unwrap().time_us, 0);
        assert_eq!(held.last().unwrap().time_us, 23999);
        series.set_limit(WatchHistoryLimit::try_from(65536).unwrap());
        for time in 24256..28000 {
            series.push(time, time as f64);
        }
        assert_eq!(series.points().next().unwrap().time_us, oldest + 256);
        assert_eq!(series.len() as u64, series.total - series.evicted);
    }

    #[test]
    fn suffix_reads_cross_chunk_and_tail_boundaries() {
        let mut series = TraceSeries::default();
        for time in 0..(CHUNK as u64 * 4 + 10) {
            series.push(time, time as f64);
            if time >= CHUNK as u64 {
                for count in [0, 1, 3, CHUNK, CHUNK + 2, 2 * CHUNK + 1, usize::MAX] {
                    let values: Vec<_> = series.recent(count).map(|point| point.time_us).collect();
                    let expected: Vec<_> = ((time + 1).saturating_sub(count as u64)..=time).collect();
                    assert_eq!(values, expected);
                }
            }
        }
    }

    #[test]
    fn bounded_history_preserves_spikes_and_snapshot_isolation() {
        let mut series = TraceSeries::default();
        for n in 0..20_000 {
            series.push(n * 1000, if n == 19_999 { 100. } else { 1. });
        }
        assert!(series.len() <= 8192);
        assert_eq!(series.total - series.evicted, series.len() as u64);
        let frozen = series.clone();
        series.break_segment();
        series.push(20_000_000, 42.);
        assert_eq!(frozen.last().unwrap().value, 100.);
        assert!(frozen
            .envelope(100, 10_000_000)
            .iter()
            .any(|(_, _, hi, _)| *hi == 100.));
        assert!(series.last().unwrap().segment > frozen.last().unwrap().segment);
    }
    #[test]
    #[ignore = "explicit performance measurement; prints timings, no machine-specific threshold"]
    fn trace_history_performance() {
        let mut rows = vec![TraceSeries::default(); 32];
        let now = std::time::Instant::now();
        for n in 0..100_000 {
            for row in &mut rows {
                row.push(n * 1000, (n % 997) as f64);
            }
        }
        let ingest = now.elapsed();
        let now = std::time::Instant::now();
        for _ in 0..200 {
            std::hint::black_box(rows.clone());
        }
        let clones = now.elapsed();
        let now = std::time::Instant::now();
        for _ in 0..100 {
            for row in &rows {
                std::hint::black_box(row.envelope(512, 10_000_000));
            }
        }
        eprintln!("3.2M point ingestion={ingest:?}; 32-row snapshot={:?}; 32-row plot preparation={:?}; max_points={}",clones/200,now.elapsed()/100,rows[0].len());
    }
}
