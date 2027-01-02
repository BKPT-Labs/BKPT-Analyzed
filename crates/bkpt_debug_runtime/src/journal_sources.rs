// SPDX-License-Identifier: GPL-3.0-or-later
//! Observe accepted Toolkit messages without issuing reads or changing target state.
use crate::{event_journal::{EventKind as K, EventScope, JournalEvent}, state::State};
use bkpt_client::{EventBody, protocol::results as r};
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct JournalSources {
    session: Option<(String, u64)>,
    cores: BTreeMap<String, (u64, u64, String)>,
    samples: BTreeMap<(String, String), u64>,
    itm: BTreeMap<(String, String, u32), (EventScope, String)>,
    exceptions: BTreeMap<(String, String, u64, u16), (u64, u64, u64)>,
    profiles: BTreeMap<(String, String), (u64, u64)>,
    activities: BTreeMap<(String, String), (EventScope, String)>,
    counters: BTreeMap<(String, String), (EventScope, u64, [u64; 7])>,
}
impl State {
    fn journal_scope(&self, endpoint: Option<&str>) -> EventScope {
        let connection = self.model.connection();
        let core = endpoint.and_then(|endpoint| connection?.cores().values().find(|core| core.endpoint == endpoint));
        EventScope { session: connection.map(|c| c.session_id().into()), incarnation: connection.map(|c| c.incarnation()),
            core: core.map(|c| c.role.0.clone()), endpoint: core.map(|c| c.endpoint.clone()), architecture: self.view.architecture.clone(), source_revision: core.map(|c| c.source_revision), ..Default::default() }
    }
    fn journal_session(&mut self) {
        let Some(connection) = self.model.connection() else { return; };
        let key = (connection.session_id().to_string(), connection.incarnation());
        if self.journal_sources.session.as_ref() != Some(&key) {
            self.journal_sources = JournalSources { session: Some(key), ..Default::default() };
            self.view.events.push(JournalEvent::new(K::Session, "Debugger", "Session attached", self.journal_scope(None)));
        }
    }
    pub(crate) fn journal_core(&mut self, core: &r::CoreState) {
        self.journal_session();
        let mut scope = self.journal_scope(Some(&core.core_id));
        if scope.core.is_none() { return; }
        scope.source_revision = Some(core.source_revision);
        let stamp = (core.state_revision, core.stop_id, core.state.clone());
        if self.journal_sources.cores.get(&core.core_id).is_some_and(|old| old == &stamp || old.0 > stamp.0) { return; }
        self.journal_sources.cores.insert(core.core_id.clone(), stamp);
        let mut detail = core.state.clone();
        if let Some(stop) = &core.stopped {
            detail.push_str(&format!(" · {}", stop.native_reason.as_deref().unwrap_or(&stop.reason)));
            if let Some(number) = &stop.breakpoint {
                detail.push_str(&format!(" · breakpoint #{number}"));
                if let Some(location) = &stop.breakpoint_location {
                    detail.push_str(&format!(".{location}"));
                }
            }
            let function = stop.presentation.as_ref().map(|hint| &hint.display_name).or(stop.function.as_ref());
            if let Some(function) = function { detail.push_str(&format!(" · {function}")); }
            let raw_function = stop.function.as_ref().filter(|raw| Some(*raw) != function);
            if let Some(pc) = &stop.pc { detail.push_str(&format!(" · PC {pc}")); }
            if let Some(raw) = raw_function { detail.push_str(&format!(" · symbol {raw}")); }
            if let Some(point) = &stop.watchpoint {
                detail.push_str(&format!(" · {} {}", point.access, point.expression.as_deref().unwrap_or("watchpoint")));
                if let Some(value) = &point.value { detail.push_str(&format!(" = {value}")); }
            }
            scope.image = stop.image_id.clone();
        }
        self.view.events.push(JournalEvent::new(K::Session, scope.core.clone().unwrap_or_default(), detail, scope));
    }
    pub(crate) fn journal_event(&mut self, body: &EventBody) {
        self.journal_session();
        let session = self.model.connection().map(|c| c.session_id().to_string());
        let same = |id: &str| session.as_deref() == Some(id);
        match body {
            EventBody::Core(event) if same(&event.session_id) => self.journal_core(&event.core),
            EventBody::Joined(event) if same(&event.session_id) => {
                let detail = event.note.clone().unwrap_or_else(|| "This CPU has started and is part of the session now".into());
                self.view.events.push(JournalEvent::new(K::Session, "Debugger", detail, self.journal_scope(Some(&event.core.core_id))));
            }
            EventBody::Opened(event) if same(&event.session_id) => for core in &event.cores { self.journal_core(core); },
            EventBody::Closed(event) if same(&event.session_id) => self.view.events.push(JournalEvent::new(K::Session, "Debugger", "Session ended", self.journal_scope(None))),
            EventBody::Sample(event) if same(&event.session_id) => self.journal_sample(&event.activity_id, &event.sample),
            EventBody::Samples(event) if same(&event.session_id) => for sample in &event.samples { self.journal_sample(&event.activity_id, sample); },
            EventBody::Activity(event) if same(&event.session_id) => {
                let mut scope = self.journal_scope(Some(&event.result.core_id));
                scope.capture = Some(event.result.activity_id.clone());
                let detail = format!("{} · {}{}{}", event.result.kind, event.result.state,
                    event.result.error.as_ref().map_or(String::new(), |e| format!(" · {e}")),
                    event.result.cleanup_error.as_ref().map_or(String::new(), |e| format!(" · Cleanup: {e}")));
                let key = (event.result.core_id.clone(), event.result.activity_id.clone());
                let current = (scope.clone(), detail.clone());
                if self.journal_sources.activities.get(&key) != Some(&current) {
                    self.view.capture_lifecycle_revision = self.view.capture_lifecycle_revision.wrapping_add(1);
                    if self.journal_sources.activities.len() >= 128 && !self.journal_sources.activities.contains_key(&key) {
                        self.journal_sources.activities.pop_first();
                    }
                    self.journal_sources.activities.insert(key, current);
                    self.view.events.push(JournalEvent::new(K::Trace, event.result.kind.clone(), detail, scope));
                }
            }
            EventBody::Diagnostic(event) if same(&event.session_id) => self.view.events.push(JournalEvent::new(K::Diagnostic,
                event.source.clone(), event.message.clone(), self.journal_scope(event.scope.as_ref().map(|s| s.core_id.as_str())))),
            EventBody::Etm(event) if same(&event.session_id) => {
                let mut scope = self.journal_scope(Some(&event.scope.core_id));
                scope.capture = event.result.capture.as_ref().map(|p| p.display().to_string());
                self.view.events.push(JournalEvent::new(K::Instruction, "Instruction History", format!("{} · stop {}{}",
                    event.result.stage, event.result.stop_id, event.result.error.as_ref().map_or(String::new(), |e| format!(" · {e}"))), scope)
                    .observed("Hardware event", None));
            }
            _ => {}
        }
    }
    fn journal_sample(&mut self, activity: &str, sample: &r::Sample) {
        let Some(connection) = self.model.connection().filter(|c| c.session_id() == sample.session_id) else { return; };
        let Some(core) = connection.cores().values().find(|c| c.endpoint == sample.core_id && c.source_revision == sample.source_revision
            && sample.image_identities.as_ref().is_none_or(|images| images.iter().all(|(id, value)| c.artifacts.get(&id.as_str().into()) == Some(value)))) else { return; };
        let role = core.role.clone();
        let now = self.view.events.now_us();
        let key = (sample.core_id.clone(), activity.to_string());
        if self.journal_sources.samples.get(&key).is_some_and(|seq| *seq >= sample.sequence) { return; }
        if self.journal_sources.samples.len() >= 128 && !self.journal_sources.samples.contains_key(&key) { self.journal_sources.samples.pop_first(); }
        self.journal_sources.samples.insert(key, sample.sequence);
        let mut scope = self.journal_scope(Some(&sample.core_id));
        scope.capture = Some(activity.into()); scope.clock = Some(sample.clock.clone());
        let observation = match sample.provenance.as_str() {
            "hardware-event" => "Hardware event", "halt-snapshot" => "Halt snapshot", "firmware-generated" => "Firmware generated",
            "probe-sampled" | "probe-sample" => "Probe sample", _ => "Observation unknown",
        };
        for value in &sample.values {
            let watch = self.view.live_watches.get(&role).filter(|w| w.activity.as_ref().is_some_and(|a| a.activity_id == activity));
            let rtos = watch.and_then(|w| w.rows.iter().find(|r| r.intent.rtos.as_ref().is_some_and(|binding| binding.current(self.model.connection(), &role)) && r.intent.matches_value(value)));
            let (kind, source, detail) = if let Some(row) = rtos {
                let scalar = row.intent.rtos.as_ref().and_then(|binding| binding.scalar(value));
                let pointer = scalar.map(|s| s.value as u64);
                if let Some(slot) = row.intent.rtos.as_ref().and_then(|b| b.slot.as_ref()) {
                    (K::Rtos, slot.name.clone(), pointer.map_or("Unknown", |p| slot.label(p as u32)).into())
                } else {
                    let name = pointer.and_then(|pointer| self.view.rtos.get(&role)?.inventory.as_ref()?.name_of(pointer));
                    (K::Rtos, "RTOS activity".into(), name.map(str::to_owned).unwrap_or_else(|| pointer.map_or("Unknown task".into(), |p| format!("Task 0x{p:x}"))))
                }
            } else {
                let name = value.symbol.as_ref().map(|s| s.name.clone()).or_else(|| value.peripheral.as_ref().map(|p| format!("{}.{}", p.peripheral, p.register))).unwrap_or_else(|| value.address.clone());
                let detail = value.scalar.as_ref().map_or_else(|| format!("0x{}", value.contents), |s| s.value.to_string());
                (K::Trace, name, detail)
            };
            let mut scope = scope.clone(); scope.image = value.symbol.as_ref().map(|s| s.image_id.clone()).or_else(|| rtos.map(|row| row.intent.image.clone()));
            self.view.events.push(JournalEvent::new(kind, source, detail.clone(), scope).observed(observation, Some(value.host_end_us))
                .merge(format!("value:{}:{}", value.entry_index, if kind == K::Rtos { value.contents.clone() } else { String::new() })));
        }
        if let Some(itm) = &sample.itm {
            let key = (activity.into(), sample.core_id.clone(), itm.port);
            if self.journal_sources.itm.len() >= 128 && !self.journal_sources.itm.contains_key(&key) { self.journal_sources.itm.pop_first(); }
            let mut scope = scope.clone(); scope.image = itm.attribution.image_id.clone(); scope.security = Some(itm.attribution.security_state.clone());
            let (previous, tail) = self.journal_sources.itm.entry(key).or_insert_with(|| (scope.clone(), String::new()));
            if previous != &scope { tail.clear(); *previous = scope.clone(); }
            tail.push_str(&itm.text);
            while let Some(end) = tail.find('\n') {
                let line: String = tail.drain(..=end).collect();
                self.view.events.push(JournalEvent::new(K::Itm, format!("ITM port {}", itm.port), line.trim_end_matches(['\r', '\n']), scope.clone())
                    .observed("Firmware generated", Some(itm.t_us)));
            }
            if tail.len() > 16_384 {
                self.view.events.push(JournalEvent::new(K::Itm, format!("ITM port {}", itm.port), format!("{} [line truncated]", crate::event_journal::bounded(std::mem::take(tail))), scope)
                    .observed("Firmware generated", Some(itm.t_us)));
            }
        }
        if let Some(profile) = &sample.profile {
            let time = profile.start_us.or((sample.host_end_us != 0).then_some(sample.host_end_us));
            for pc in &profile.pcs {
                let mut scope = scope.clone(); scope.image = pc.image_id.clone();
                let source = pc.function.clone().unwrap_or_else(|| pc.pc.clone());
                let mut event = JournalEvent::new(K::Pc, source, format!("Profile count {} · PC {}", pc.count, pc.pc), scope)
                    .observed(observation, time);
                event.pc = Some(pc.clone());
                event.received_us = now;
                self.view.pc_profiles.record(event);
            }
            // Emit at most one capture summary per second. PC addresses belong
            // in the bounded profile store, never one diagnostic row each.
            let key = (sample.core_id.clone(), activity.to_owned());
            let summaries = &mut self.journal_sources.profiles;
            if summaries.len() >= 128 && !summaries.contains_key(&key) { summaries.pop_first(); }
            let first = summaries.get(&key).is_none_or(|(_, total)| *total == 0);
            let (published, total) = summaries.entry(key).or_insert((now, 0));
            *total = total.saturating_add(profile.pcs.iter().map(|pc| u64::from(pc.count)).sum::<u64>());
            if !profile.pcs.is_empty() && (first || now.saturating_sub(*published) >= 1_000_000) {
                *published = now;
                self.view.events.push(JournalEvent::new(K::Pc, "PC Sampling", format!("{total} samples observed in this capture · see PC Sampling"), scope.clone()).observed(observation, time));
            }
        }
        if let Some(hardware) = &sample.hardware {
            let mut scope = scope.clone(); scope.security = Some(hardware.attribution.security_state.clone()); scope.image = hardware.attribution.image_id.clone();
            if let Some(counters) = &hardware.counters {
                let key = (activity.into(), sample.core_id.clone());
                let values = [counters.loss_epoch, counters.cpi, counters.exc, counters.sleep, counters.lsu, counters.fold, counters.cyc];
                let previous = self.journal_sources.counters.get(&key);
                let publish = previous.is_none_or(|(old_scope, last, old)|
                    old_scope != &scope || old[0] != values[0] || (old != &values && now.saturating_sub(*last) >= 1_000_000));
                if publish {
                    if self.journal_sources.counters.len() >= 128 && !self.journal_sources.counters.contains_key(&key) {
                        self.journal_sources.counters.pop_first();
                    }
                    self.journal_sources.counters.insert(key, (scope.clone(), now, values));
                    self.view.events.push(JournalEvent::new(K::Trace, "DWT counters", format!(
                        "CPI {} · Exception {} · Sleep {} · LSU {} · Fold {} · Cycle {} · loss epoch {}",
                        counters.cpi, counters.exc, counters.sleep, counters.lsu, counters.fold, counters.cyc, counters.loss_epoch), scope.clone())
                        .observed("Hardware event", None));
                }
            }
            if let Some(data) = &hardware.data {
                for event in &data.events {
                    let mut scope = scope.clone(); scope.image = event.attribution.image_id.clone(); scope.security = Some(event.attribution.security_state.clone());
                    let detail = format!("{}{}{}{}", event.write.map_or("access", |write| if write { "write" } else { "read" }),
                        event.value.map_or(String::new(), |v| format!(" 0x{v:x}")), event.pc.map_or(String::new(), |pc| format!(" · PC 0x{pc:x}")),
                        if event.degraded { " · degraded" } else { "" });
                    self.view.events.push(JournalEvent::new(K::Trace, event.name.clone(), detail, scope).observed("Hardware event", event.timestamp_valid.then_some(event.t_us)));
                }
            }
            if let Some(exceptions) = &hardware.exceptions {
                for event in &exceptions.exceptions {
                    let key = (activity.into(), sample.core_id.clone(), exceptions.loss_epoch, event.num);
                    if self.journal_sources.exceptions.len() >= 1024 && !self.journal_sources.exceptions.contains_key(&key) { self.journal_sources.exceptions.pop_first(); }
                    let previous = self.journal_sources.exceptions.insert(key, (event.enter, event.exit, event.returned)).unwrap_or_default();
                    for (action, count, previous) in [("enter", event.enter, previous.0), ("exit", event.exit, previous.1), ("return", event.returned, previous.2)] {
                        let delta = count.saturating_sub(previous);
                        if delta > 0 {
                            self.view.events.push(JournalEvent::new(K::Exception, format!("{} (# {})", event.name, event.num), format!("{action} ×{delta} · depth {}", event.max_depth), scope.clone())
                                .observed("Hardware event", None).merge(format!("exception:{}:{action}:{}", event.num, exceptions.loss_epoch)));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bkpt_client::Event;
    use serde_json::json;
    #[tokio::test]
    async fn activity_heartbeats_are_quiet_but_errors_transitions_and_peer_cores_remain() {
        let mut state = crate::tests::state().await;
        state.journal_session();
        state.view.events.clear();
        let mut event: r::ActivityStateEvent = serde_json::from_value(json!({
            "type":"event", "event":"activity_state", "seq":"1", "session_id":"session",
            "result":{"activity_id":"capture", "session_id":"session", "kind":"hardware_trace",
                "core_id":"ap0", "state":"running", "samples":0, "retained":0,
                "history_limit":128, "evicted":0, "discarded":0}
        })).unwrap();
        for count in 0..10 {
            event.result.samples = count;
            state.journal_event(&EventBody::Activity(Box::new(event.clone())));
        }
        assert_eq!(state.view.events.len(), 1);
        assert_eq!(state.view.capture_lifecycle_revision, 1);
        event.result.core_id = "ap3".into();
        state.journal_event(&EventBody::Activity(Box::new(event.clone())));
        assert_eq!(state.view.events.len(), 2);
        event.result.state = "stopped".into();
        state.journal_event(&EventBody::Activity(Box::new(event.clone())));
        event.result.cleanup_error = Some(serde_json::from_value(json!({"code":"cleanup_failed", "message":"probe unavailable"})).unwrap());
        state.journal_event(&EventBody::Activity(Box::new(event.clone())));
        state.journal_event(&EventBody::Activity(Box::new(event)));
        let rows: Vec<_> = state.view.events.rows().collect();
        assert_eq!(rows.len(), 4);
        assert_ne!(rows[0].scope.core, rows[1].scope.core);
        assert!(rows[3].detail.contains("probe unavailable"));
        assert_eq!(state.view.capture_lifecycle_revision, 4);
        state.journal_event(&wire(11, sample(11, "ap0", "watch sample")).body);
        assert_eq!(state.view.capture_lifecycle_revision, 4, "ordinary samples do not refresh recording metadata");
    }
    fn sample(sequence: u64, endpoint: &str, text: &str) -> r::Sample {
        serde_json::from_value(json!({"sequence":sequence,"session_id":"session","core_id":endpoint,
            "state_revision":7,"source_revision":2,"elf":"app.elf","core_state":"running","provenance":"firmware-generated",
            "clock":"trace","host_begin_us":10,"host_end_us":20,"atomic":false,"values":[],
            "itm":{"port":0,"t_us":20,"text":text,"attribution":{"image_id":"app","candidates":[],"outcome":"unique","security_state":"unknown"}}})).unwrap()
    }
    fn wire(sequence: u64, sample: r::Sample) -> Event {
        Event { order: sequence, sequence, body: EventBody::Sample(Box::new(r::ActivitySampleEvent {
            r#type:r::EventType::Event,event:"activity_sample".into(),seq:sequence.to_string(),session_id:"session".into(),activity_id:"capture".into(),sample,
        })) }
    }
    #[tokio::test]
    async fn journal_preserves_wire_order_and_itm_tails_per_core_without_replay() {
        let mut state = crate::tests::state().await;
        state.view.events.clear();
        state.event(wire(2, sample(1, "ap3", "peer\n"))).unwrap();
        assert_eq!(state.view.events.len(), 0);
        state.event(wire(1, sample(1, "ap0", "hel"))).unwrap();
        state.event(wire(3, sample(2, "ap0", "lo\n"))).unwrap();
        let rows: Vec<_> = state.view.events.rows().collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].detail, "peer"); assert_eq!(rows[1].detail, "hello");
        assert_ne!(rows[0].scope.core, rows[1].scope.core);
        assert_eq!(rows[1].scope.image.as_deref(), Some("app"));
        assert_eq!(rows[1].source_time_us, Some(20));
        state.event(wire(4, sample(2, "ap0", "lo\n"))).unwrap();
        assert_eq!(state.view.events.len(), 2);
        state.view.events.clear();
        state.event(wire(5, sample(3, "ap0", "next\n"))).unwrap();
        assert_eq!(state.view.events.len(), 1);
        assert_eq!(state.view.events.rows().next().unwrap().detail, "next");
        state.event(wire(6, sample(4, "ap0", "old image fragment"))).unwrap();
        let mut changed = sample(5, "ap0", "other image\n");
        changed.itm.as_mut().unwrap().attribution.image_id = Some("boot".into());
        state.event(wire(7, changed)).unwrap();
        let row = state.view.events.rows().last().unwrap();
        assert_eq!(row.detail, "other image");
        assert_eq!(row.scope.image.as_deref(), Some("boot"));
    }
    #[tokio::test]
    async fn counter_observations_keep_identity_and_loss_epochs_without_flooding_events() {
        let mut state = crate::tests::state().await;
        state.view.events.clear();
        let mut input = sample(1, "ap0", "");
        input.itm = None;
        input.hardware = Some(serde_json::from_value(json!({"exceptions":null,"data":null,
            "attribution":{"image_id":"app","candidates":[],"outcome":"unique","security_state":"unknown"},
            "counters":{"loss_epoch":0,"cpi":256,"exc":0,"sleep":0,"lsu":0,"fold":0,"cyc":0}})).unwrap());
        for sequence in 1..100 {
            input.sequence = sequence;
            input.hardware.as_mut().unwrap().counters.as_mut().unwrap().cpi = sequence * 256;
            state.journal_sample("capture", &input);
        }
        assert_eq!(state.view.events.len(), 1);
        let first = state.view.events.rows().next().unwrap();
        assert_eq!(first.scope.core.as_deref(), Some("control"));
        assert_eq!(first.scope.image.as_deref(), Some("app"));
        assert_eq!(first.scope.capture.as_deref(), Some("capture"));
        assert_eq!(first.observation, "Hardware event");
        assert!(first.detail.contains("CPI 256"));
        input.sequence = 100;
        input.hardware.as_mut().unwrap().counters.as_mut().unwrap().loss_epoch = 1;
        state.journal_sample("capture", &input);
        assert_eq!(state.view.events.len(), 2);
        assert!(state.view.events.rows().last().unwrap().detail.contains("loss epoch 1"));
        input.sequence = 101;
        input.hardware.as_mut().unwrap().attribution.image_id = Some("boot".into());
        state.journal_sample("capture", &input);
        assert_eq!(state.view.events.len(), 3);
        input.sequence = 102;
        input.core_id = "ap3".into();
        state.journal_sample("capture", &input);
        assert_eq!(state.view.events.len(), 4);
        assert_eq!(state.view.events.rows().last().unwrap().scope.core.as_deref(), Some("worker"));
    }
    #[tokio::test]
    async fn empty_profile_heartbeat_does_not_hide_a_short_first_burst() {
        let mut state = crate::tests::state().await;
        state.view.events.clear();
        let mut input = sample(1, "ap0", "");
        input.itm = None;
        input.profile = Some(serde_json::from_value(json!({"total":0,"sleep":0,"native_reads_per_second":0,
            "source":"dwt","statistical":true,"support_observed":true,"pcs":[]})).unwrap());
        state.journal_sample("capture", &input);
        assert_eq!(state.view.events.len(), 0);
        input.sequence = 2;
        input.profile.as_mut().unwrap().pcs.push(serde_json::from_value(json!({"pc":"0x08000100","count":1})).unwrap());
        state.journal_sample("capture", &input);
        assert_eq!(state.view.events.len(), 1);
        assert!(state.view.events.rows().next().unwrap().detail.starts_with("1 samples observed"));
    }
    #[tokio::test]
    async fn pc_volume_keeps_diagnostics_and_itm_while_profiles_reject_replays() {
        let mut state = crate::tests::state().await;
        state.view.events.clear();
        let mut input = sample(1, "ap0", "firmware line\n");
        state.journal_sample("capture", &input);
        input.itm = None;
        input.profile = Some(serde_json::from_value(json!({"total":32,"sleep":0,"native_reads_per_second":0,"source":"dwt","statistical":true,"support_observed":true,"pcs":(0..32).map(|n| json!({"pc":format!("0x{:x}",0x08000000+n*4),"count":1,"image_id":"app"})).collect::<Vec<_>>()})).unwrap());
        for sequence in 2..1002 { input.sequence = sequence; state.journal_sample("capture", &input); }
        assert_eq!(state.view.pc_profiles.rows().count(), 32);
        assert_eq!(state.view.pc_profiles.rows().map(|row|row.samples).sum::<u64>(), 32_000);
        state.journal_sample("capture", &input);
        assert_eq!(state.view.pc_profiles.rows().map(|row|row.samples).sum::<u64>(), 32_000);
        assert_eq!(state.view.events.evicted, 0);
        assert_eq!(state.view.events.rows().next().unwrap().detail, "firmware line");
        assert!(state.view.events.rows().all(|event| event.pc.is_none()));
    }
    #[tokio::test]
    async fn journal_rejects_stale_sample_identity_and_keeps_new_session_history() {
        let mut state = crate::tests::state().await;
        let initial = state.view.events.len();
        for core in &crate::tests::status(0).result.cores { state.journal_core(core); }
        assert_eq!(state.view.events.len(), initial);
        let mut stale = sample(1, "ap0", "old\n"); stale.session_id = "old".into();
        state.event(wire(1, stale)).unwrap();
        let mut stale = sample(2, "ap0", "wrong image\n"); stale.source_revision = 99;
        state.event(wire(2, stale)).unwrap();
        assert_eq!(state.view.events.len(), initial);
        state.model.disconnect();
        state.new_transport(state.capabilities.clone().unwrap());
        let mut status = crate::tests::status(0); status.result.session_id = "new".into();
        state.status(status).unwrap();
        assert!(state.view.events.len() > initial);
        assert_eq!(state.view.events.rows().last().unwrap().scope.session.as_deref(), Some("new"));
    }
}
