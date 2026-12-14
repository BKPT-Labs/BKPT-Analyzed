// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{EventJournal, EventScope, LiveWatches, PcProfiles, SymbolContext, state::State};
use bkpt_client::protocol::results as r;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};

// Larger than the 20,000 journal rows, 2,048 PC rows, 64 possible current
// capture owners and 128 recent captures together. Referenced health is never
// evicted to make room for an unrelated capture.
const CAPACITY: usize = 32_768;
const RECENT: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CaptureKey {
    pub session: String,
    pub incarnation: u64,
    pub core: String,
    pub endpoint: String,
    pub capture: String,
    pub source_revision: u64,
}
impl CaptureKey {
    fn identity(&self) -> (&str, &str, &str, u64) {
        (
            &self.session,
            &self.endpoint,
            &self.capture,
            self.incarnation,
        )
    }
    fn capture_identity(&self) -> (&str, &str, &str) {
        (&self.session, &self.endpoint, &self.capture)
    }
    fn matches(&self, scope: &EventScope) -> bool {
        scope.core.as_deref() == Some(&self.core)
            && scope.source_revision == Some(self.source_revision)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureLoss {
    pub overflows: u64,
    pub rejected: u64,
    pub clipped: u64,
    pub resyncs: u64,
    pub corrupt_bytes: u64,
}
impl CaptureLoss {
    fn observe(&mut self, health: &r::TraceHealth) {
        self.overflows = self.overflows.max(health.overflows);
        self.rejected = self.rejected.max(health.rejected);
        self.clipped = self.clipped.max(health.clipped);
        self.resyncs = self.resyncs.max(health.resyncs);
        self.corrupt_bytes = self.corrupt_bytes.max(health.corrupt_bytes);
    }
    pub fn has_loss(&self) -> bool {
        self.overflows != 0
            || self.rejected != 0
            || self.clipped != 0
            || self.resyncs != 0
            || self.corrupt_bytes != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureHealth {
    pub key: Arc<CaptureKey>,
    pub kind: String,
    pub native_dropped: u64,
    pub decoder_health: Option<CaptureLoss>,
    pub finalized: bool,
    pub terminal: bool,
    pub final_status_known: bool,
    pub acquisition_error: Option<String>,
    pub cleanup_error: Option<String>,
    #[serde(skip)]
    order: u64,
    #[serde(skip)]
    admission: u64,
    #[serde(skip)]
    transport: u64,
    #[serde(skip)]
    current_scope: bool,
}
impl CaptureHealth {
    pub fn has_loss(&self) -> bool {
        self.native_dropped != 0
            || self
                .decoder_health
                .as_ref()
                .is_some_and(CaptureLoss::has_loss)
    }
    fn observe(&mut self, order: u64, status: &r::ActivityStatus) {
        let terminal = matches!(status.state.as_str(), "failed" | "stopped" | "completed");
        self.terminal |= terminal;
        self.final_status_known |= terminal;
        if let Some(trace) = &status.trace {
            self.native_dropped = self.native_dropped.max(trace.native_dropped);
            self.finalized |= trace.finalized;
            if let Some(health) = &trace.decoder_health {
                self.decoder_health
                    .get_or_insert_with(Default::default)
                    .observe(health);
            }
        }
        if let Some(error) = &status.error {
            self.acquisition_error = Some(crate::event_journal::bounded(error.to_string()));
        }
        if let Some(error) = &status.cleanup_error {
            self.cleanup_error = Some(crate::event_journal::bounded(error.to_string()));
        }
        // Keep receive order out of equality so an unchanged clean status does
        // not copy a retained-history index merely to advance its watermark.
        self.order = order;
    }
    fn same_observation(&self, other: &Self) -> bool {
        self.native_dropped == other.native_dropped
            && self.decoder_health == other.decoder_health
            && self.finalized == other.finalized
            && self.terminal == other.terminal
            && self.final_status_known == other.final_status_known
            && self.acquisition_error == other.acquisition_error
            && self.cleanup_error == other.cleanup_error
    }
}

#[derive(Clone, Debug, Default)]
pub struct CaptureHealthStore {
    // Binary search accepts borrowed strings from row scopes. A changed status
    // copies Arc pointers, never the retained capture/source identity strings.
    records: Arc<Vec<Arc<CaptureHealth>>>,
    next_admission: u64,
    transport: u64,
    pub revision: u64,
}
impl CaptureHealthStore {
    pub fn records(&self) -> impl Iterator<Item = &Arc<CaptureHealth>> {
        self.records.iter()
    }
    fn find(&self, identity: (&str, &str, &str, u64)) -> Result<usize, usize> {
        self.records
            .binary_search_by(|record| record.key.identity().cmp(&identity))
    }
    pub fn get(&self, scope: &EventScope) -> Option<&CaptureHealth> {
        let index = self
            .find((
                scope.session.as_deref()?,
                scope.endpoint.as_deref()?,
                scope.capture.as_deref()?,
                scope.incarnation?,
            ))
            .ok()?;
        self.records
            .get(index)
            .map(AsRef::as_ref)
            .filter(|record| record.key.matches(scope))
    }
    fn observe(
        &mut self,
        order: u64,
        incarnation: u64,
        status: &r::ActivityStatus,
        key: Option<CaptureKey>,
    ) {
        if !matches!(status.kind.as_str(), "hardware_trace" | "pc_profile") {
            return;
        }
        let range = self.capture_range(status);
        let previous = self.records[range.clone()]
            .iter()
            .rev()
            .find(|record| record.transport == self.transport);
        if previous.is_some_and(|previous| {
            status.kind != previous.kind
                || key.as_ref().is_some_and(|key| {
                    key.core != previous.key.core
                        || key.source_revision != previous.key.source_revision
                })
                || status
                    .trace
                    .as_ref()
                    .is_some_and(|trace| trace.source_revision != previous.key.source_revision)
        }) {
            return;
        }
        if let Some(key) = key.filter(|key| key.incarnation == incarnation) {
            if let Err(index) = self.find(key.identity()) {
                if self.records.len() >= CAPACITY {
                    return;
                }
                self.next_admission += 1;
                // A session snapshot invalidates inspection incarnations without
                // ending the accepted capture. Both row scopes need its final
                // health; only a verified scope rebind may create this alias.
                let mut health = previous
                    .map(|record| record.as_ref().clone())
                    .unwrap_or_else(|| CaptureHealth {
                        key: Arc::new(key.clone()),
                        kind: status.kind.clone(),
                        native_dropped: 0,
                        decoder_health: None,
                        finalized: false,
                        terminal: false,
                        final_status_known: false,
                        acquisition_error: None,
                        cleanup_error: None,
                        order,
                        admission: 0,
                        transport: self.transport,
                        current_scope: true,
                    });
                health.key = Arc::new(key);
                health.admission = self.next_admission;
                health.current_scope = true;
                for record in &mut Arc::make_mut(&mut self.records)[range] {
                    if record.transport == self.transport && record.current_scope {
                        Arc::make_mut(record).current_scope = false;
                    }
                }
                Arc::make_mut(&mut self.records).insert(index, Arc::new(health));
                self.revision += 1;
            }
        }
        for index in self.capture_range(status) {
            let previous = &self.records[index];
            if previous.transport != self.transport || order < previous.order {
                continue;
            }
            let mut next = previous.as_ref().clone();
            next.observe(order, status);
            if !next.same_observation(previous) {
                Arc::make_mut(&mut self.records)[index] = Arc::new(next);
                self.revision += 1;
            }
        }
    }
    fn capture_range(&self, status: &r::ActivityStatus) -> std::ops::Range<usize> {
        let identity = (
            status.session_id.as_str(),
            status.core_id.as_str(),
            status.activity_id.as_str(),
        );
        self.records
            .partition_point(|record| record.key.capture_identity() < identity)
            ..self
                .records
                .partition_point(|record| record.key.capture_identity() <= identity)
    }
    fn stop_failed(
        &mut self,
        previous: &r::ActivityStatus,
        receipt: Option<&r::ActivityStatus>,
        error: &str,
    ) {
        for index in self.capture_range(previous) {
            let record = &self.records[index];
            if record.transport != self.transport
                || record.kind != previous.kind
                || previous
                    .trace
                    .as_ref()
                    .is_some_and(|trace| trace.source_revision != record.key.source_revision)
            {
                continue;
            }
            let mut next = record.as_ref().clone();
            if let Some(receipt) = receipt {
                // Failed replies have no receive-order metadata. Merge only
                // sticky finalization and cumulative loss, keeping the watermark.
                next.observe(record.order, receipt);
            }
            if next.cleanup_error.is_none() {
                next.cleanup_error = Some(crate::event_journal::bounded(error.into()));
            }
            if !next.same_observation(record) {
                Arc::make_mut(&mut self.records)[index] = Arc::new(next);
                self.revision += 1;
            }
        }
    }
    fn known_capture(&self, status: &r::ActivityStatus) -> bool {
        self.records[self.capture_range(status)]
            .iter()
            .any(|record| record.transport == self.transport)
    }
    fn begin_transport(&mut self) {
        if self.records.iter().any(|record| !record.terminal) {
            for record in Arc::make_mut(&mut self.records)
                .iter_mut()
                .filter(|record| !record.terminal)
            {
                Arc::make_mut(record).terminal = true;
            }
            self.revision += 1;
        }
        self.transport += 1;
    }
    fn disconnected(&mut self, session: &str, incarnation: u64) {
        if !self.records.iter().any(|record| {
            record.key.session == session
                && record.transport == self.transport
                && record.key.incarnation <= incarnation
                && !record.terminal
        }) {
            return;
        }
        for record in Arc::make_mut(&mut self.records) {
            if record.key.session == session
                && record.transport == self.transport
                && record.key.incarnation <= incarnation
                && !record.terminal
            {
                // Session cleanup does not contain a final decoder receipt.
                // Retain observed loss without claiming the unobserved tail clean.
                let record = Arc::make_mut(record);
                record.terminal = true;
            }
        }
        self.revision += 1;
    }
    fn prune(&mut self, events: &EventJournal, profiles: &PcProfiles) {
        if self.records.len() <= RECENT {
            return;
        }
        let referenced: BTreeSet<_> = events
            .rows()
            .map(|row| &row.scope)
            .chain(profiles.rows().map(|row| &row.event.scope))
            .filter_map(|scope| self.get(scope).map(|health| health.key.clone()))
            .collect();
        let mut admissions: Vec<_> = self.records.iter().map(|record| record.admission).collect();
        admissions.select_nth_unstable_by(RECENT - 1, |a, b| b.cmp(a));
        let recent = admissions[RECENT - 1];
        let retain = |record: &Arc<CaptureHealth>| {
            (!record.terminal && record.current_scope)
                || record.admission >= recent
                || referenced.contains(&record.key)
        };
        if self.records.iter().any(|record| !retain(record)) {
            Arc::make_mut(&mut self.records).retain(retain);
            self.revision += 1;
        }
    }
}

impl State {
    pub(crate) fn capture_generation(&self) -> u64 {
        self.view.capture_health.transport
    }
    pub(crate) fn begin_capture_transport(&mut self) {
        self.view.capture_health.begin_transport();
    }
    pub(crate) fn refresh_capture_health(&mut self) {
        let watches: Vec<_> = self.view.live_watches.values().cloned().collect();
        for watch in &watches {
            for (order, status) in [
                (watch.hardware_status_order, watch.hardware.as_ref()),
                (watch.profile_status_order, watch.profile.as_ref()),
            ] {
                if let Some(status) =
                    status.filter(|status| self.view.capture_health.known_capture(status))
                {
                    self.retain_capture_status(order, status, watch.context.as_ref());
                }
            }
        }
        self.prune_capture_health();
    }
    pub(crate) fn retain_capture_status(
        &mut self,
        order: u64,
        status: &r::ActivityStatus,
        context: Option<&SymbolContext>,
    ) {
        let Some(connection) = self
            .model
            .connection()
            .filter(|connection| connection.session_id() == status.session_id)
        else {
            return;
        };
        let incarnation = connection.incarnation();
        let key = context.and_then(|context| {
            let core = connection.cores().get(&context.role)?;
            let source_revision = context.source_revision?;
            if context.session.as_deref() != Some(&status.session_id)
                || core.endpoint != status.core_id
                || status.trace.as_ref().is_some_and(|trace| {
                    trace.source_revision != source_revision
                        || trace.image_identities.len() != context.identities.len()
                        || trace.image_identities.iter().any(|(image, identity)| {
                            context.identities.get(&image.as_str().into()) != Some(identity)
                        })
                })
            {
                return None;
            }
            Some(CaptureKey {
                session: status.session_id.clone(),
                incarnation,
                core: context.role.0.clone(),
                endpoint: status.core_id.clone(),
                capture: status.activity_id.clone(),
                source_revision,
            })
        });
        if context.is_some() && key.is_none() {
            return;
        }
        if self.view.capture_health.records.len() >= CAPACITY {
            self.prune_capture_health();
        }
        self.view
            .capture_health
            .observe(order, incarnation, status, key);
    }
    pub(crate) fn retain_watch_health(&mut self, watch: &LiveWatches) {
        for (order, status) in [
            (watch.hardware_status_order, watch.hardware.as_ref()),
            (watch.profile_status_order, watch.profile.as_ref()),
        ] {
            if let Some(status) = status {
                self.retain_capture_status(order, status, watch.context.as_ref());
            }
        }
    }
    pub(crate) fn retain_capture_stop_failure(
        &mut self,
        previous: &r::ActivityStatus,
        receipt: Option<&r::ActivityStatus>,
        error: &str,
    ) {
        if self
            .model
            .connection()
            .is_some_and(|connection| connection.session_id() == previous.session_id)
        {
            self.view
                .capture_health
                .stop_failed(previous, receipt, error);
        }
    }
    pub(crate) fn end_capture_health(&mut self) {
        let watches: Vec<_> = self.view.live_watches.values().cloned().collect();
        for watch in &watches {
            self.retain_watch_health(watch);
        }
        if let Some(connection) = self.model.connection() {
            self.view
                .capture_health
                .disconnected(connection.session_id(), connection.incarnation());
        }
        self.prune_capture_health();
    }
    pub(crate) fn prune_capture_health(&mut self) {
        self.view
            .capture_health
            .prune(&self.view.events, &self.view.pc_profiles);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{EventKind, JournalEvent};
    use serde_json::json;

    pub(crate) fn activity(id: &str, state: &str) -> r::ActivityStatus {
        let trace = json!({"output":"trace", "recording":"trace.vadb", "finalized":state == "stopped", "empty":false,
                "source_manifest":"sources.json", "source_revision":2,
                "image_set":{"primary_image":"app", "images":[{"id":"boot", "elf":"boot.elf"},{"id":"app", "elf":"app.elf"}]},
                "image_identities":{"boot":"ap0-boot-build", "app":"ap0-app-build"}, "image_attribution":"unique",
                "cpu_hz":64000000, "requested_swo_hz":2000000, "applied_swo_hz":2000000,
                "itm_port":0, "itm_ports":1, "itm_enabled":true, "itm_adopted":false,
                "exceptions":false, "counters":[], "watches":[], "applied_watches":[],
                "pc_sample_cycles":16384, "applied_pc_sample_cycles":16384, "timestamps":0,
                "continuous":true, "clock_core_id":"ap0", "native_bytes":1024, "native_dropped":0,
                "decoder_health":{"bytes_per_s":0,"share_pct":0,"overflows":0,"rejected":0,"clipped":0,"resyncs":0,"corrupt_bytes":0}});
        serde_json::from_value(json!({
            "activity_id":id, "session_id":"session", "core_id":"ap0", "kind":"hardware_trace",
            "state":state, "samples":1, "retained":1, "history_limit":128, "evicted":0, "discarded":0,
            "trace": trace
        })).unwrap()
    }
    fn key(id: &str) -> CaptureKey {
        CaptureKey {
            session: "session".into(),
            incarnation: 1,
            core: "control".into(),
            endpoint: "ap0".into(),
            capture: id.into(),
            source_revision: 2,
        }
    }
    fn scope(id: &str) -> EventScope {
        EventScope {
            session: Some("session".into()),
            incarnation: Some(1),
            core: Some("control".into()),
            endpoint: Some("ap0".into()),
            capture: Some(id.into()),
            source_revision: Some(2),
            ..Default::default()
        }
    }
    #[test]
    fn only_explicit_terminal_states_confirm_final_health() {
        for state in [
            "starting",
            "running",
            "stopping",
            "unknown",
            "future-state",
            "failed",
            "stopped",
            "completed",
        ] {
            let mut store = CaptureHealthStore::default();
            store.observe(1, 1, &activity("capture", state), Some(key("capture")));
            let terminal = matches!(state, "failed" | "stopped" | "completed");
            let health = store.get(&scope("capture")).unwrap();
            assert_eq!(health.terminal, terminal, "{state}");
            assert_eq!(health.final_status_known, terminal, "{state}");
            store.disconnected("session", 1);
            let health = store.get(&scope("capture")).unwrap();
            assert!(health.terminal);
            assert_eq!(health.final_status_known, terminal, "{state}");
        }
    }
    #[test]
    fn unordered_stop_receipt_keeps_watermark_and_sticky_final_loss() {
        let mut store = CaptureHealthStore::default();
        let previous = activity("capture", "running");
        store.observe(20, 1, &previous, Some(key("capture")));
        let mut final_status = activity("capture", "stopped");
        final_status.trace.as_mut().unwrap().native_dropped = 7;
        store.stop_failed(&previous, Some(&final_status), "Cleanup incomplete");
        assert_eq!(store.get(&scope("capture")).unwrap().order, 20);
        let mut late = activity("capture", "running");
        late.trace.as_mut().unwrap().native_dropped = 99;
        store.observe(19, 1, &late, None);
        store.observe(21, 1, &previous, None);
        let health = store.get(&scope("capture")).unwrap();
        assert_eq!(health.native_dropped, 7);
        assert!(health.terminal && health.final_status_known);
        assert_eq!(health.cleanup_error.as_deref(), Some("Cleanup incomplete"));
    }
    #[test]
    fn terminal_loss_is_monotonic_and_capture_scoped() {
        let mut store = CaptureHealthStore::default();
        store.observe(1, 1, &activity("old", "running"), Some(key("old")));
        let before = store.clone();
        let mut final_status = activity("old", "stopped");
        let trace = final_status.trace.as_mut().unwrap();
        trace.native_dropped = 7;
        trace.decoder_health.as_mut().unwrap().clipped = 1;
        trace.decoder_health.as_mut().unwrap().corrupt_bytes = 4;
        store.observe(10, 1, &final_status, None);
        store.observe(5, 1, &activity("old", "running"), None);
        store.observe(11, 1, &activity("old", "running"), None);
        store.observe(12, 1, &activity("new", "running"), Some(key("new")));
        let old = store.get(&scope("old")).unwrap();
        assert!(old.finalized && old.terminal && old.final_status_known && old.has_loss());
        assert_eq!(old.native_dropped, 7);
        assert_eq!(old.decoder_health.as_ref().unwrap().corrupt_bytes, 4);
        assert!(!store.get(&scope("new")).unwrap().has_loss());
        assert!(!before.get(&scope("old")).unwrap().has_loss());
        for foreign in [
            EventScope {
                source_revision: Some(3),
                ..scope("old")
            },
            EventScope {
                incarnation: Some(2),
                ..scope("old")
            },
            EventScope {
                endpoint: Some("ap3".into()),
                ..scope("old")
            },
            EventScope {
                core: Some("worker".into()),
                ..scope("old")
            },
            EventScope {
                session: Some("other".into()),
                ..scope("old")
            },
        ] {
            assert!(store.get(&foreign).is_none());
        }
        final_status.trace.as_mut().unwrap().source_revision = 3;
        final_status.trace.as_mut().unwrap().native_dropped = 99;
        store.observe(20, 1, &final_status, None);
        assert_eq!(store.get(&scope("old")).unwrap().native_dropped, 7);
    }
    #[test]
    fn clean_throughput_status_does_not_copy_retained_history() {
        let mut store = CaptureHealthStore::default();
        let mut status = activity("", "stopped");
        for index in 0..CAPACITY - 1 {
            let id = format!("capture-{index:05}");
            status.activity_id.clone_from(&id);
            store.observe(index as u64, 1, &status, Some(key(&id)));
        }
        store.observe(40_000, 1, &activity("live", "running"), Some(key("live")));
        let snapshot = store.clone();
        let mut status = activity("live", "running");
        for order in 40_001..41_001 {
            let trace = status.trace.as_mut().unwrap();
            trace.native_bytes = order;
            trace.decoder_health.as_mut().unwrap().bytes_per_s = order as f64;
            store.observe(order, 1, &status, None);
        }
        assert!(Arc::ptr_eq(&store.records, &snapshot.records));
        assert_eq!(store.revision, snapshot.revision);
        store.observe(
            42_000,
            1,
            &activity("over-capacity", "running"),
            Some(key("over-capacity")),
        );
        assert_eq!(store.records.len(), CAPACITY);
        assert!(Arc::ptr_eq(&store.records, &snapshot.records));
    }
    #[test]
    fn disconnect_keeps_observed_loss_but_never_invents_final_health() {
        let mut store = CaptureHealthStore::default();
        let mut status = activity("lost", "running");
        status.trace.as_mut().unwrap().native_dropped = 3;
        store.observe(1, 1, &status, Some(key("lost")));
        store.observe(2, 1, &activity("done", "stopped"), Some(key("done")));
        store.disconnected("session", 1);
        let lost = store.get(&scope("lost")).unwrap();
        assert!(lost.terminal && lost.has_loss());
        assert!(!lost.final_status_known && !lost.finalized);
        assert!(store.get(&scope("done")).unwrap().final_status_known);
    }
    #[test]
    fn disconnect_marks_all_accepted_incarnation_aliases_unknown() {
        let mut store = CaptureHealthStore::default();
        let mut status = activity("capture", "running");
        status.trace.as_mut().unwrap().native_dropped = 4;
        store.observe(1, 1, &status, Some(key("capture")));
        let mut alias = key("capture");
        alias.incarnation = 2;
        store.observe(1, 2, &status, Some(alias));
        store.disconnected("session", 2);
        for incarnation in [1, 2] {
            let mut row = scope("capture");
            row.incarnation = Some(incarnation);
            let health = store.get(&row).unwrap();
            assert!(health.terminal && health.has_loss());
            assert!(!health.final_status_known && !health.finalized);
            assert_eq!(health.native_dropped, 4);
        }
    }
    #[test]
    fn clear_and_eviction_preserve_health_referenced_by_either_store() {
        let mut store = CaptureHealthStore::default();
        let mut events = EventJournal::default();
        let mut profiles = PcProfiles::default();
        for id in ["both", "events", "profiles", "unreferenced"] {
            store.observe(1, 1, &activity(id, "stopped"), Some(key(id)));
        }
        for id in ["both", "events"] {
            events.push(JournalEvent::new(EventKind::Itm, "ITM 0", id, scope(id)));
        }
        for id in ["both", "profiles"] {
            let mut event = JournalEvent::new(EventKind::Pc, "main", "PC", scope(id));
            event.pc = Some(serde_json::from_value(json!({"pc":"0x08000000","count":1})).unwrap());
            profiles.record(event);
        }
        for index in 0..RECENT {
            let id = format!("recent-{index}");
            store.observe(2, 1, &activity(&id, "stopped"), Some(key(&id)));
        }
        store.prune(&events, &profiles);
        assert!(store.get(&scope("unreferenced")).is_none());
        for id in ["both", "events", "profiles"] {
            assert!(store.get(&scope(id)).is_some());
        }
        events.clear();
        store.prune(&events, &profiles);
        assert!(store.get(&scope("events")).is_none());
        assert!(store.get(&scope("both")).is_some());
        for index in 0..2048 {
            let mut event = JournalEvent::new(EventKind::Pc, "new", "PC", EventScope::default());
            event.pc = Some(
                serde_json::from_value(json!({"pc":format!("0x{index:08x}"),"count":1})).unwrap(),
            );
            profiles.record(event);
        }
        store.prune(&events, &profiles);
        assert!(store.get(&scope("profiles")).is_none());
        assert!(store.get(&scope("both")).is_none());
        assert_eq!(store.records.len(), RECENT);
    }
    #[tokio::test]
    async fn accepted_source_identity_survives_reload_and_rejects_foreign_receipts() {
        let mut state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        let core = &connection.cores()[&"control".into()];
        let context = SymbolContext {
            role: core.role.clone(),
            session: Some(connection.session_id().into()),
            source_revision: Some(core.source_revision),
            identities: core.artifacts.clone(),
        };
        state.retain_capture_status(1, &activity("capture", "running"), Some(&context));
        state.view.live_watches.insert(
            context.role.clone(),
            LiveWatches {
                context: Some(context.clone()),
                hardware: Some(activity("capture", "running")),
                hardware_status_order: 1,
                ..Default::default()
            },
        );
        let original = state
            .view
            .capture_health
            .records()
            .next()
            .unwrap()
            .key
            .clone();
        let mut refreshed = crate::tests::status(0);
        refreshed.result.cores[0].source_revision += 1;
        state.status(refreshed).unwrap();
        let current_incarnation = state.model.connection().unwrap().incarnation();
        assert_ne!(original.incarnation, current_incarnation);
        let mut final_status = activity("capture", "stopped");
        final_status.trace.as_mut().unwrap().native_dropped = 3;
        state.retain_capture_status(2, &final_status, None);
        let retained = state.view.capture_health.records().next().unwrap();
        assert_eq!(retained.key, original);
        assert_eq!(retained.native_dropped, 3);
        for incarnation in [original.incarnation, current_incarnation] {
            let mut row_scope = scope("capture");
            row_scope.incarnation = Some(incarnation);
            assert_eq!(
                state
                    .view
                    .capture_health
                    .get(&row_scope)
                    .unwrap()
                    .native_dropped,
                3
            );
        }
        let mut foreign = context.clone();
        foreign.identities.clear();
        final_status.trace.as_mut().unwrap().native_dropped = 99;
        state.retain_capture_status(3, &final_status, Some(&foreign));
        assert_eq!(
            state
                .view
                .capture_health
                .records()
                .next()
                .unwrap()
                .native_dropped,
            3
        );
    }
}
