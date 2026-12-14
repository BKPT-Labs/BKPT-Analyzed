// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded PC totals, independent of the diagnostic/event journal.
use crate::{EventKind, EventScope, JournalEvent};
use std::{collections::{BTreeMap, VecDeque}, sync::Arc};

const CAPACITY: usize = 2048;
const LINE_CAPACITY: usize = 16_384;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PcLine {
    pub scope: EventScope,
    pub file: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key { scope: EventScope, address: String }

#[derive(Clone, Debug)]
pub struct PcProfileRow {
    pub event: Arc<JournalEvent>,
    pub samples: u64,
}

/// Cumulative counts for retained functions in each capture. Eviction drops the
/// oldest newly admitted function, not individual samples in a time window.
#[derive(Clone, Debug, Default)]
pub struct PcProfiles {
    rows: Arc<BTreeMap<Arc<Key>, Arc<PcProfileRow>>>,
    order: Arc<VecDeque<Arc<Key>>>,
    lines: Arc<BTreeMap<PcLine, u64>>,
    line_order: Arc<VecDeque<PcLine>>,
    next_id: u64,
    pub revision: u64,
    pub generation: u64,
    pub evicted_rows: u64,
    pub evicted_samples: u64,
    pub evicted_lines: u64,
}
impl PcProfiles {
    pub fn rows(&self) -> impl Iterator<Item = &Arc<PcProfileRow>> { self.rows.values() }
    pub fn lines(&self) -> impl Iterator<Item = (&PcLine, &u64)> { self.lines.iter() }
    pub fn record(&mut self, mut event: JournalEvent) {
        let Some(pc) = event.pc.as_ref().filter(|pc| event.kind == EventKind::Pc && pc.count > 0) else { return; };
        let count = u64::from(pc.count);
        if let Some(source) = pc.source.as_ref().filter(|source| source.line > 0) {
            let key = PcLine { scope: event.scope.clone(), file: source.file.clone(), line: source.line };
            let lines = Arc::make_mut(&mut self.lines);
            if !lines.contains_key(&key) {
                let order = Arc::make_mut(&mut self.line_order);
                if lines.len() == LINE_CAPACITY {
                    if let Some(old) = order.pop_front() { lines.remove(&old); self.evicted_lines += 1; }
                }
                order.push_back(key.clone());
            }
            let total = lines.entry(key).or_default();
            *total = total.saturating_add(count);
        }
        let key = Arc::new(Key { scope: event.scope.clone(), address: pc.function_start.as_ref().unwrap_or(&pc.pc).clone() });
        let rows = Arc::make_mut(&mut self.rows);
        if let Some(row) = rows.get_mut(&key) {
            event.id = row.event.id;
            *row = Arc::new(PcProfileRow { event: Arc::new(event), samples: row.samples.saturating_add(count) });
        } else {
            let order = Arc::make_mut(&mut self.order);
            if rows.len() == CAPACITY {
                if let Some(old) = order.pop_front().and_then(|key| rows.remove(&key)) {
                    self.evicted_rows += 1;
                    self.evicted_samples = self.evicted_samples.saturating_add(old.samples);
                }
            }
            self.next_id += 1;
            event.id = self.next_id;
            rows.insert(key.clone(), Arc::new(PcProfileRow { event: Arc::new(event), samples: count }));
            order.push_back(key);
        }
        self.revision += 1;
    }
    pub fn clear(&mut self) {
        self.rows = Default::default(); self.order = Default::default();
        self.lines = Default::default(); self.line_order = Default::default(); self.evicted_lines = 0;
        self.evicted_rows = 0; self.evicted_samples = 0;
        self.generation += 1; self.revision += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(address: usize) -> JournalEvent {
        let mut event = JournalEvent::new(EventKind::Pc, "function", "PC sample", EventScope::default());
        event.pc = Some(serde_json::from_value(serde_json::json!({"pc":format!("0x{address:x}"),"count":3})).unwrap());
        event
    }
    #[test]
    fn totals_are_bounded_and_snapshots_and_clear_keep_identity() {
        let mut profiles = PcProfiles::default();
        profiles.record(event(0));
        let old = profiles.clone();
        profiles.record(event(0));
        assert_eq!(old.rows().next().unwrap().samples, 3);
        assert_eq!(profiles.rows().next().unwrap().samples, 6);
        for address in 1..=CAPACITY { profiles.record(event(address)); }
        assert_eq!(profiles.rows().count(), CAPACITY);
        assert_eq!((profiles.evicted_rows, profiles.evicted_samples), (1, 6));
        let last_id = profiles.rows().map(|row| row.event.id).max().unwrap();
        profiles.clear(); profiles.record(event(0));
        assert!(profiles.rows().next().unwrap().event.id > last_id);
        assert_eq!(profiles.evicted_samples, 0);
        assert_eq!(old.rows().next().unwrap().samples, 3);
    }
    #[test]
    fn line_counts_keep_actual_sample_lines_and_scope_and_clear() {
        let mut profiles = PcProfiles::default();
        let mut first = event(1);
        first.scope.core = Some("control".into());
        first.scope.image = Some("secure".into());
        first.pc = Some(serde_json::from_value(serde_json::json!({"pc":"0x104","function_start":"0x100","count":3,
            "source":{"file":"shared.c","line":7}})).unwrap());
        profiles.record(first.clone());
        let old = profiles.clone();
        first.pc.as_mut().unwrap().source.as_mut().unwrap().line = 9;
        profiles.record(first.clone());
        first.scope.image = Some("nonsecure".into());
        profiles.record(first.clone());
        first.scope.core = Some("worker".into());
        profiles.record(first);
        assert_eq!(profiles.rows().count(), 3);
        assert_eq!(profiles.lines().count(), 4);
        assert!(profiles.lines().all(|(_, count)| *count == 3));
        assert_eq!(old.lines().count(), 1);
        profiles.clear();
        assert_eq!(profiles.lines().count(), 0);
        assert_eq!(old.lines().count(), 1);
    }
}
