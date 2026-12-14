// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_debug_runtime::{config::Setup, recordings as r, Snapshot};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PlaybackSpeed {
    Half,
    #[default]
    Normal,
    Double,
}

impl PlaybackSpeed {
    pub fn multiplier(self) -> f64 {
        match self { Self::Half => 0.5, Self::Normal => 1., Self::Double => 2. }
    }

    pub fn advance(self, position: u64, elapsed: Duration, end: u64) -> u64 {
        position.saturating_add((elapsed.as_nanos() as f64 * self.multiplier()) as u64).min(end)
    }
}

pub(crate) struct PlaybackFrame {
    pub playback: Arc<r::Playback>,
    pub values: BTreeMap<String, (u64, f64)>,
    pub projected: Result<(Setup, Snapshot), String>,
    bytes: usize,
}

impl PlaybackFrame {
    pub fn prepare(playback: r::Playback, setup: Option<&Setup>) -> Result<Arc<Self>, String> {
        let bytes = serde_json::to_vec(&playback).map_err(|error| error.to_string())?.len();
        let mut values = BTreeMap::new();
        for sample in &playback.samples {
            for value in sample.value["values"].as_array().into_iter().flatten() {
                if let Some(number) = value["scalar"]["value"].as_f64().or(value["scalar"].as_f64()) {
                    values.insert(r::stream_key(sample, value), (sample.elapsed_ns.parse().unwrap_or(0), number));
                }
            }
        }
        let setup = bkpt_debug_runtime::replay::setup(&playback, setup);
        let projected = bkpt_debug_runtime::replay::snapshot(&playback, &setup).map(|snapshot| (setup, snapshot));
        Ok(Arc::new(Self { playback: Arc::new(playback), values, projected, bytes }))
    }
}

const CACHE_BYTES: usize = 64 * 1024 * 1024;
const LOOKAHEAD: usize = 32;

#[derive(Default)]
pub(crate) struct PlaybackCache {
    times: Vec<u64>,
    frames: BTreeMap<u64, Arc<PlaybackFrame>>,
    pub bytes: usize,
    pub hits: u64,
    pub reads: u64,
    pub prefetching: bool,
    pub error: Option<String>,
    blocked_at: Option<u64>,
}

impl PlaybackCache {
    pub fn initialize(&mut self, data: &r::Timeline) {
        // The halt and the later replies that complete its inspection are distinct observations.
        self.times = data.points.iter()
            .flat_map(|point| std::iter::once(point.elapsed_ns.as_str()).chain(point.inspection_ns.as_deref()))
            .filter_map(|time| time.parse::<u64>().ok())
            .chain([0]).chain(data.end_ns.parse::<u64>()).collect();
        self.times.sort_unstable();
        self.times.dedup();
    }

    pub fn observation_at(&self, cursor: u64) -> u64 {
        self.times.get(self.times.partition_point(|at| *at <= cursor).saturating_sub(1)).copied().unwrap_or(0)
    }

    pub fn get(&mut self, at: u64) -> Option<Arc<PlaybackFrame>> {
        let frame = self.frames.get(&at)?.clone();
        self.hits += 1;
        Some(frame)
    }

    pub fn len(&self) -> usize { self.frames.len() }

    fn window(&self, cursor: u64) -> &[u64] {
        let start = self.times.partition_point(|at| *at <= cursor).saturating_sub(1);
        &self.times[start..(start + LOOKAHEAD).min(self.times.len())]
    }

    pub fn next(&mut self, cursor: u64) -> Option<u64> {
        let start = self.observation_at(cursor);
        let end = self.window(cursor).last().copied().unwrap_or(start);
        self.frames.retain(|at, _| *at >= start && *at <= end);
        self.bytes = self.frames.values().map(|frame| frame.bytes).sum();
        if self.error.is_some() || self.blocked_at == Some(start) { return None; }
        self.window(cursor).iter().find(|at| !self.frames.contains_key(at)).copied()
    }

    pub fn block(&mut self, cursor: u64) { self.blocked_at = Some(self.observation_at(cursor)); }

    pub fn insert(&mut self, at: u64, frame: Arc<PlaybackFrame>) -> bool {
        if self.frames.contains_key(&at) { return true; }
        if self.frames.len() >= LOOKAHEAD || frame.bytes > CACHE_BYTES.saturating_sub(self.bytes) { return false; }
        self.bytes += frame.bytes;
        self.frames.insert(at, frame);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(bytes: usize) -> Arc<PlaybackFrame> {
        let playback = serde_json::from_value(serde_json::json!({
            "schema_version":1,"recording":{"recording_id":"fixture","format":"test","metadata":{},"finalized":true,"complete":true,"committed_seq":1,"dropped_at_finalize":0},
            "cursor_ns":"0","cursor_seq":0,"cores":[],"halted":[],"observations":[],"samples":[],"warnings":[]
        })).unwrap();
        Arc::new(PlaybackFrame { playback: Arc::new(playback), values: BTreeMap::new(), projected: Err("fixture".into()), bytes })
    }

    #[test]
    fn cache_budget_evicts_outside_the_current_window_and_reuses_exact_queries() {
        let mut cache = PlaybackCache { times: (0..100).collect(), ..Default::default() };
        let first = frame(CACHE_BYTES / 2);
        assert!(cache.insert(0, first.clone()));
        assert!(cache.insert(1, frame(CACHE_BYTES / 2)));
        assert!(!cache.insert(2, frame(1)));
        assert!(Arc::ptr_eq(&cache.get(0).unwrap(), &first));
        assert!(cache.get(3).is_none(), "Never reuse a nearby timestamp as an exact query");
        cache.block(0);
        assert_eq!(cache.next(0), None, "Do not repeatedly read a frame that will not fit");
        assert_eq!(cache.next(2), Some(2));
        assert_eq!(cache.bytes, 0);
        assert!(cache.insert(2, frame(1)));
        assert_eq!(cache.next(90), Some(90));
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn speeds_use_elapsed_time_including_late_frames_and_clamp_at_end() {
        for (speed, expected) in [(PlaybackSpeed::Half, 625_000_000), (PlaybackSpeed::Normal, 1_250_000_000), (PlaybackSpeed::Double, 2_500_000_000)] {
            assert_eq!(speed.advance(0, Duration::from_millis(1250), u64::MAX), expected);
            assert_eq!(speed.advance(99, Duration::MAX, 100), 100);
        }
    }

    #[test]
    fn play_visits_halt_then_its_inspection_before_the_next_state_change() {
        let timeline = r::Timeline {
            schema_version: 1,
            supports_investigations: false,
            recording: frame(0).playback.recording.clone(),
            start_ns: "0".into(),
            end_ns: "50".into(),
            points: [(10, "halted", Some("25")), (40, "running", None)].into_iter()
                .map(|(time, label, inspection)| r::TimelinePoint {
                    seq: time, elapsed_ns: time.to_string(), label: label.into(),
                    core_id: Some("core-1".into()), inspection_ns: inspection.map(str::to_owned),
                }).collect(),
            compact_intervals: vec![], open_interval: None, capture_regions: vec![],
            markers: vec![], warnings: vec![],
        };
        let mut cache = PlaybackCache::default();
        cache.initialize(&timeline);
        assert_eq!(cache.window(11), &[10, 25, 40, 50]);
        assert_eq!(cache.observation_at(24), 10);
        assert_eq!(cache.observation_at(25), 25);
        assert_eq!(cache.observation_at(39), 25);
        assert_eq!(cache.observation_at(40), 40);
    }

    #[test]
    fn cache_selects_only_past_observations_and_bounds_lookahead() {
        let mut cache = PlaybackCache { times: (0..100).map(|time| time * 1000).collect(), ..Default::default() };
        assert_eq!(cache.observation_at(2500), 2000);
        assert_eq!(cache.next(2500), Some(2000));
        assert_eq!(cache.window(2500).len(), LOOKAHEAD);
        assert_eq!(cache.window(99000), &[99000]);
        cache.error = Some("reader failed".into());
        assert_eq!(cache.next(2500), None);
    }
}
