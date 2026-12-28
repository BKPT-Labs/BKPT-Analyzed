// SPDX-License-Identifier: GPL-3.0-or-later
//! Live debugger journal, following BKPT-Debug's bounded, receive-time event table.
use serde::Serialize;
use std::{collections::VecDeque, sync::{Arc, atomic::{AtomicU64, Ordering}}, time::Instant};

const CAPACITY: usize = 20_000;
const CHUNK: usize = 256;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind { Session, Trace, Rtos, Itm, Pc, Exception, Instruction, Diagnostic }
impl EventKind {
    pub const ALL: [Self; 8] = [Self::Session, Self::Trace, Self::Rtos, Self::Itm, Self::Pc, Self::Exception, Self::Instruction, Self::Diagnostic];
    pub fn label(self) -> &'static str {
        match self {
            Self::Session => "Session", Self::Trace => "Trace", Self::Rtos => "RTOS", Self::Itm => "ITM",
            Self::Pc => "PC", Self::Exception => "Exception", Self::Instruction => "Instruction", Self::Diagnostic => "Diagnostic",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct EventScope {
    pub session: Option<String>,
    pub incarnation: Option<u64>,
    pub core: Option<String>,
    pub endpoint: Option<String>,
    pub architecture: Option<String>,
    pub security: Option<String>,
    pub image: Option<String>,
    pub source_revision: Option<u64>,
    pub capture: Option<String>,
    pub clock: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct JournalEvent {
    pub pc: Option<bkpt_client::protocol::results::PcCount>,
    pub id: u64,
    pub received_us: u64,
    pub kind: EventKind,
    pub source: String,
    pub detail: String,
    pub observation: String,
    pub scope: EventScope,
    pub source_time_us: Option<u64>,
    pub repeats: u64,
    #[serde(skip)]
    merge_key: Option<String>,
}
impl JournalEvent {
    pub fn new(kind: EventKind, source: impl Into<String>, detail: impl Into<String>, scope: EventScope) -> Self {
        Self { pc: None, id: 0, received_us: 0, kind, source: bounded(source.into()), detail: bounded(detail.into()),
            observation: "Debugger".into(), scope, source_time_us: None, repeats: 1, merge_key: None }
    }
    pub(crate) fn observed(mut self, observation: &str, time: Option<u64>) -> Self {
        self.observation = bounded(observation.into()); self.source_time_us = time; self
    }
    pub(crate) fn merge(mut self, key: String) -> Self { self.merge_key = Some(key); self }
    pub fn matches(&self, kind: Option<EventKind>, query: &str) -> bool {
        kind.is_none_or(|kind| kind == self.kind) && (query.is_empty() ||
            format!("{} {} {} {} {} {}", self.kind.label(), self.source, self.detail, self.observation,
                self.scope.core.as_deref().unwrap_or(""), self.scope.image.as_deref().unwrap_or("")).to_lowercase().contains(query))
    }
}
pub(crate) fn bounded(mut text: String) -> String {
    if text.len() > 2048 {
        let mut end = 2045;
        while !text.is_char_boundary(end) { end -= 1; }
        text.truncate(end); text.push('…');
    }
    text
}

#[derive(Clone, Debug)]
pub struct EventJournal {
    instance_id: u64,
    chunks: VecDeque<Arc<Vec<Arc<JournalEvent>>>>,
    tail: Vec<Arc<JournalEvent>>,
    epoch: Instant,
    pub(crate) recorded_time_us: Option<u64>,
    next_id: u64,
    pub revision: u64,
    pub generation: u64,
    pub evicted: u64,
}
impl Default for EventJournal {
    fn default() -> Self {
        Self { instance_id: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed), chunks: VecDeque::new(), tail: Vec::new(), epoch: Instant::now(), recorded_time_us: None, next_id: 1, revision: 0, generation: 0, evicted: 0 }
    }
}
impl EventJournal {
    /// Distinguishes replacement stores whose row IDs and revisions restart.
    /// Snapshot clones and clearing rows retain the same identity.
    pub fn instance_id(&self) -> u64 { self.instance_id }
    pub fn rows(&self) -> impl Iterator<Item = &Arc<JournalEvent>> {
        self.chunks.iter().flat_map(|chunk| chunk.iter()).chain(self.tail.iter())
    }
    /// The line that was added last, also when it has been cleared since.
    pub fn last_id(&self) -> u64 { self.next_id - 1 }
    pub fn len(&self) -> usize { self.chunks.len() * CHUNK + self.tail.len() }
    pub fn clear(&mut self) {
        self.chunks.clear(); self.tail.clear(); self.evicted = 0;
        self.generation += 1; self.revision += 1;
    }
    pub(crate) fn now_us(&self) -> u64 { self.recorded_time_us.unwrap_or_else(|| self.epoch.elapsed().as_micros() as u64) }
    pub fn push(&mut self, event: JournalEvent) { self.push_at(event, self.now_us()); }
    fn push_at(&mut self, mut event: JournalEvent, received_us: u64) {
        event.received_us = received_us;
        self.revision += 1;
        if let Some(last) = self.tail.last_mut() {
            if event.pc.is_none() && event.merge_key.is_some() && event.merge_key == last.merge_key && event.kind == last.kind
                && event.scope == last.scope && event.observation == last.observation
                && received_us.saturating_sub(last.received_us) < 250_000 {
                event.id = last.id; event.repeats = last.repeats.saturating_add(event.repeats);
                *last = Arc::new(event); return;
            }
        }
        if self.tail.len() == CHUNK {
            self.chunks.push_back(Arc::new(std::mem::replace(&mut self.tail, Vec::with_capacity(CHUNK))));
        }
        event.id = self.next_id; self.next_id += 1;
        self.tail.push(Arc::new(event));
        if self.len() > CAPACITY {
            if let Some(chunk) = self.chunks.pop_front() { self.evicted += chunk.len() as u64; }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(core: &str) -> JournalEvent {
        JournalEvent::new(EventKind::Trace, "counter", "1 sample", EventScope { core: Some(core.into()), ..Default::default() }).merge("counter".into())
    }
    #[test]
    fn bounded_history_survives_snapshot_coalescing_and_clear_never_reuses_ids() {
        let mut journal = EventJournal::default();
        for n in 0..25_000 { journal.push_at(event("a"), n * 300_000); }
        let snapshot = journal.clone();
        assert!(snapshot.len() <= CAPACITY);
        assert_eq!(snapshot.len() as u64 + snapshot.evicted, 25_000);
        let last = snapshot.rows().last().unwrap().id;
        journal.clear(); journal.push(event("a"));
        assert_eq!(journal.len(), 1);
        assert!(journal.rows().next().unwrap().id > last);
        assert_eq!(snapshot.rows().last().unwrap().id, last);
    }
    #[test]
    fn replacement_identity_changes_but_snapshot_and_clear_preserve_it() {
        let mut journal = EventJournal::default();
        let instance = journal.instance_id();
        journal.push(event("a"));
        let snapshot = journal.clone();
        journal.clear();
        assert_eq!(journal.instance_id(), instance);
        assert_eq!(snapshot.instance_id(), instance);
        let mut replacement = EventJournal::default();
        replacement.push(event("b"));
        assert_eq!((replacement.revision, replacement.generation), (snapshot.revision, snapshot.generation));
        assert_ne!(replacement.instance_id(), snapshot.instance_id());
        assert_eq!(snapshot.rows().next().unwrap().scope.core.as_deref(), Some("a"));
    }
    #[test]
    fn coalescing_keeps_core_image_capture_identity_and_immutable_snapshots() {
        let mut journal = EventJournal::default();
        journal.push_at(event("a"), 0);
        let before = journal.clone();
        journal.push_at(event("a"), 50_000);
        assert_eq!(journal.len(), 1);
        assert_eq!(journal.rows().next().unwrap().repeats, 2);
        assert_eq!(before.rows().next().unwrap().repeats, 1);
        journal.push_at(event("b"), 60_000);
        let mut other_image = event("b"); other_image.scope.image = Some("secure".into());
        journal.push_at(other_image.clone(), 70_000);
        other_image.scope.capture = Some("new".into()); journal.push_at(other_image, 80_000);
        assert_eq!(journal.len(), 4);
        assert!(journal.rows().next().unwrap().matches(Some(EventKind::Trace), "counter"));
        assert!(!journal.rows().next().unwrap().matches(Some(EventKind::Itm), "counter"));
    }
}
