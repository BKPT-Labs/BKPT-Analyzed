// SPDX-License-Identifier: GPL-3.0-or-later
//! Presentation state for Toolkit-owned resources and acquisition.
use crate::{LiveWatches, SymbolContext};
#[cfg(test)]
use crate::WatchSource;
use bkpt_client::protocol::{resources::Resources, results as r};
use bkpt_debug_model::Connection;
use serde::{Deserialize, Serialize};

pub(crate) fn activity_error(error: &bkpt_client::protocol::Error) -> String {
    let mut message = format!("{}: {}", error.code.chars().take(128).collect::<String>(),
        error.message.chars().take(512).collect::<String>());
    if let Some(refused) = error.details.as_ref().and_then(|details| details.get("refused"))
        .and_then(serde_json::Value::as_array) {
        for refusal in refused.iter().take(8) {
            let Some(reason) = refusal.get("reason").and_then(serde_json::Value::as_str)
                .map(str::trim).filter(|reason| !reason.is_empty()) else { continue; };
            message.push_str(" · ");
            if let Some(feature) = refusal.get("feature").and_then(serde_json::Value::as_str)
                .map(str::trim).filter(|feature| !feature.is_empty()) {
                message.extend(feature.chars().take(128));
                message.push_str(": ");
            }
            message.extend(reason.chars().take(512));
        }
    }
    crate::event_journal::bounded(message)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSettings {
    pub cpu_hz: u32,
    pub trace_hz: u32,
    pub swo_hz: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    Off,
    Sampling,
    Probe,
    #[default]
    OnChip,
}

pub use bkpt_client::protocol::operations::CounterName;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceChannels {
    pub mode: CaptureMode,
    pub itm_ports: u32,
    pub pc_sample_cycles: u32,
    pub exceptions: bool,
    pub counters: Vec<CounterName>,
    pub probe_interval_ms: u64,
    pub probe_burst_ms: u32,
}
impl Default for TraceChannels {
    fn default() -> Self {
        Self { mode: CaptureMode::OnChip, itm_ports: 0, pc_sample_cycles: 0,
            exceptions: false, counters: vec![], probe_interval_ms: 100, probe_burst_ms: 5 }
    }
}
impl TraceChannels {
    pub fn on_chip_enabled(&self) -> bool {
        self.itm_ports != 0 || self.pc_sample_cycles != 0 || self.exceptions || !self.counters.is_empty()
    }
    pub fn enabled(&self) -> bool {
        match self.mode {
            CaptureMode::Off => false,
            CaptureMode::Sampling | CaptureMode::Probe => true,
            CaptureMode::OnChip => self.on_chip_enabled(),
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.pc_sample_cycles != 0
            && (!(64..=16384).contains(&self.pc_sample_cycles) || !self.pc_sample_cycles.is_power_of_two()) {
            return Err("PC sampling interval must be a power of two from 64 to 16384 core cycles.".into());
        }
        if !(20..=60_000).contains(&self.probe_interval_ms) || !(1..=5).contains(&self.probe_burst_ms) {
            return Err("Probe sampling needs an interval from 20 to 60000 ms and a burst from 1 to 5 ms.".into());
        }
        if self.counters.len() > 6 || self.counters.iter().enumerate().any(|(index, counter)| self.counters[..index].contains(counter)) {
            return Err("Choose each event counter at most once.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn activity_refusals_keep_actionable_reasons_with_bounded_output() {
        let error = bkpt_client::protocol::Error::new("capability_unavailable", "A requested source was refused")
            .detail(json!({"refused":[{"feature":"dwt.counters.cyc","reason":"Turn PC sampling off to use the cycle counter"},
                {"feature":null,"reason":42},{"reason":"  "},{"reason":"Use another available source"}],
                "vendor":[{"register":"unrelated detail"}]}));
        let message = activity_error(&error);
        assert!(message.contains("dwt.counters.cyc: Turn PC sampling off to use the cycle counter"));
        assert!(message.contains("Use another available source"));
        assert!(!message.contains("unrelated detail"));
        let oversized = bkpt_client::protocol::Error::new("refused", "Unavailable")
            .detail(json!({"refused":vec![json!({"feature":"界".repeat(1000),"reason":"é".repeat(3000)});32]}));
        assert!(activity_error(&oversized).len() <= 2048);
        assert_eq!(activity_error(&bkpt_client::protocol::Error::new("native_error", "Capture failed")),
            "native_error: Capture failed");
    }
    #[test]
    fn capture_preferences_preserve_legacy_channels_and_validate_configurable_sampling() {
        let old: TraceChannels = serde_json::from_value(json!({"itm_ports":1,"pc_sample_cycles":1024})).unwrap();
        assert_eq!(old.mode, CaptureMode::OnChip);
        assert!(old.enabled());
        assert_eq!(old.probe_interval_ms, 100);
        assert_eq!(old.probe_burst_ms, 5);
        let mut current = TraceChannels { mode:CaptureMode::Off, exceptions:true, counters:vec![CounterName::Cpi], ..Default::default() };
        assert!(!current.enabled());
        assert!(current.on_chip_enabled());
        current.mode = CaptureMode::OnChip;
        assert!(current.enabled());
        current.probe_interval_ms = 19;
        assert!(current.validate().is_err());
        current.probe_interval_ms = 60000;
        current.probe_burst_ms = 6;
        assert!(current.validate().is_err());
        current.probe_burst_ms = 1;
        current.counters.push(CounterName::Cpi);
        assert!(current.validate().is_err());
    }
    #[test]
    fn pc_sampling_intervals_match_the_negotiated_trace_contract() {
        for cycles in [0, 64, 128, 1024, 16384] {
            assert!(TraceChannels { itm_ports: u32::MAX, pc_sample_cycles: cycles, ..Default::default() }.validate().is_ok());
        }
        for cycles in [1, 63, 65, 16385, u32::MAX] {
            assert!(TraceChannels { itm_ports: 0, pc_sample_cycles: cycles, ..Default::default() }.validate().is_err());
        }
    }
    #[tokio::test]
    async fn data_events_keep_core_image_capture_identity_and_break_on_loss() {
        let state = crate::tests::state().await;
        let connection = state.model.connection().unwrap();
        let core = &connection.cores()[&"control".into()];
        let context = SymbolContext {
            role: "control".into(),
            session: Some(connection.session_id().into()),
            source_revision: Some(core.source_revision),
            identities: core.artifacts.clone(),
        };
        let intent = |image: &str| crate::SymbolWatch {
            peripheral: None, rtos: None,
            image: image.into(),
            name: "counter".into(),
            elf: "app.elf".into(),
            scalar: Some(crate::ScalarType::I32),
            interval_ms: 10, event_interval_ms: 50,
            enabled: true,
            source: WatchSource::DataWrite,
            graph: true,
        };
        let status: r::ActivityStatus=serde_json::from_value(json!({"activity_id":"trace-1","session_id":"session","core_id":"ap0","kind":"hardware_trace","state":"running","samples":1,"retained":1,"history_limit":128,"evicted":0,"discarded":0})).unwrap();
        let mut watches = LiveWatches {
            context: Some(context),
            hardware: Some(status),
            hardware_bindings: vec![HardwareBinding {
                image: "app".into(),
                name: "counter".into(),
                address: 0x20000010,
                size: 4,
                scalar: None,
            }],
            rows: ["app", "boot"]
                .map(|image| crate::WatchRow {
                    intent: intent(image),
                    value: None,
                    hardware_value: None,
                    series: Default::default(),
                })
                .into(),
            ..Default::default()
        };
        let mut sample:r::Sample=serde_json::from_value(json!({"sequence":1,"session_id":"session","core_id":"ap0","state_revision":7,"source_revision":core.source_revision,"elf":"app.elf","core_state":"running","provenance":"hardware-event","clock":"trace","host_begin_us":1,"host_end_us":2,"atomic":false,"values":[],"hardware":{"data":{"total":1,"evicted":0,"events":[{"watch_index":0,"comparator":2,"name":"app:counter","address":"0x20000010","kind":"data","value":4294967295u32,"write":true,"size":4,"t_us":100,"timestamp_valid":true,"degraded":false,"loss_epoch":0,"attribution":{"image_id":null,"candidates":[],"outcome":"no_address","security_state":"unknown"}}]},"attribution":{"image_id":null,"candidates":[],"outcome":"no_address","security_state":"unknown"}}})).unwrap();
        assert_eq!(watches.watch_status(&watches.rows[0].intent, Some(connection)), "Armed · core halted");
        let mut unapplied=watches.rows[0].intent.clone();unapplied.source=WatchSource::DataRead;
        assert_eq!(watches.watch_status(&unapplied, Some(connection)), "Not applied");
        let saved=watches.hardware.take();
        assert_eq!(watches.watch_status(&watches.rows[0].intent, Some(connection)), "Not started");
        watches.hardware=saved;
        watches.error=Some("Clock configuration rejected".into());
        assert_eq!(watches.watch_status(&watches.rows[0].intent, Some(connection)), "Capture failed");
        watches.error=None;
        watches.hardware_sample("old-capture", &sample, Some(connection));
        assert!(watches.rows[0].hardware_value.is_none());
        sample.core_id = "ap3".into();
        watches.hardware_sample("trace-1", &sample, Some(connection));
        assert!(watches.rows[0].hardware_value.is_none());
        sample.core_id = "ap0".into();
        watches.hardware_sample("trace-1", &sample, Some(connection));
        assert_eq!(watches.rows[0].hardware_value.as_ref().unwrap().value, -1.);
        assert!(watches.rows[1].hardware_value.is_none());
        watches.hardware_sample("trace-1", &sample, Some(connection));
        assert_eq!(watches.rows[0].series.total, 1);
        sample.sequence = 2;
        sample
            .hardware
            .as_mut()
            .unwrap()
            .data
            .as_mut()
            .unwrap()
            .events[0]
            .loss_epoch = 1;
        watches.hardware_sample("trace-1", &sample, Some(connection));
        assert_eq!(watches.rows[0].series.total, 2);
        assert_eq!(watches.rows[0].series.segment, 1);
        sample.sequence = 3;
        sample.host_end_us = 0;
        sample
            .hardware
            .as_mut()
            .unwrap()
            .data
            .as_mut()
            .unwrap()
            .events[0]
            .timestamp_valid = false;
        watches.hardware_sample("trace-1", &sample, Some(connection));
        assert!(watches.rows[0].hardware_value.as_ref().unwrap().host_us > 0);
        assert!(watches.rows[0].series.last().unwrap().time_us > 0);
        watches.disconnected();
        assert!(watches.hardware.is_none());
        assert!(watches.rows[0].hardware_value.is_none());
    }
}
impl TraceSettings {
    pub fn validate(&self, explicit: bool) -> Result<(), String> {
        if self.cpu_hz == 0 || self.swo_hz == 0 || self.swo_hz > 50_000_000 {
            return Err(
                "Set the firmware's actual core clock and SWO rate in Hardware Trace.".into(),
            );
        }
        if explicit && (self.trace_hz < self.swo_hz || self.trace_hz % self.swo_hz != 0) {
            return Err("Set a trace-source clock that is a whole multiple of the SWO rate in Hardware Trace.".into());
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct ResourceSnapshot {
    pub context: SymbolContext,
    pub state_revision: u64,
    pub breakpoint_revision: u64,
    pub pending: bool,
    pub resources: Option<Resources>,
    pub error: Option<String>,
}
impl ResourceSnapshot {
    pub fn current(&self, connection: Option<&Connection>, revision: u64) -> bool {
        self.context.current(connection)
            && self.breakpoint_revision == revision
            && connection
                .and_then(|c| c.cores().get(&self.context.role))
                .is_some_and(|c| c.state_revision == self.state_revision)
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct HardwareBinding {
    pub image: String,
    pub name: String,
    pub address: u32,
    pub size: u8,
    pub scalar: Option<crate::ScalarType>,
}
#[derive(Clone, Debug, Serialize)]
pub struct HardwareValue {
    pub value: f64,
    pub event: r::TraceDataEvent,
    pub host_us: u64,
}
impl LiveWatches {
    pub(crate) fn hardware_sample(
        &mut self,
        activity: &str,
        sample: &r::Sample,
        connection: Option<&Connection>,
    ) {
        let Some(context) = &self.context else {
            return;
        };
        if self.pending
            || !context.current(connection)
            || self
                .hardware
                .as_ref()
                .is_none_or(|a| a.activity_id != activity)
            || Some(&sample.session_id) != context.session.as_ref()
            || Some(sample.source_revision) != context.source_revision
            || connection
                .and_then(|c| c.cores().get(&context.role))
                .is_none_or(|c| c.endpoint != sample.core_id)
            || sample.sequence <= self.hardware_sequence
        {
            return;
        }
        self.hardware_sequence = sample.sequence;
        let Some(data) = sample.hardware.as_ref().and_then(|h| h.data.as_ref()) else {
            return;
        };
        // Some decoders provide no host timestamp. Use a monotonic arrival clock,
        // explicitly presented as such, never as a recovered hardware timestamp.
        static ARRIVAL_CLOCK: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let host_us = if sample.host_end_us > 0 {
            sample.host_end_us
        } else {
            ARRIVAL_CLOCK
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_micros() as u64
                + 1
        };
        for event in &data.events {
            let Some(binding) = self.hardware_bindings.get(event.watch_index as usize) else {
                continue;
            };
            if event.kind != "data" || event.size != binding.size {
                continue;
            }
            let address = u32::from_str_radix(event.address.trim_start_matches("0x"), 16).ok();
            if address != Some(binding.address) {
                continue;
            }
            let Some(raw) = event.value else {
                continue;
            };
            let Some(row) = self.rows.iter_mut().find(|r| {
                r.intent.enabled
                    && r.intent.source.hardware()
                    && r.intent.name == binding.name
                    && r.intent.image == binding.image
            }) else {
                continue;
            };
            let scalar = row.intent.scalar.or(binding.scalar);
            let value = match scalar {
                Some(crate::ScalarType::I8) => (raw as i8) as f64,
                Some(crate::ScalarType::I16) => (raw as i16) as f64,
                Some(crate::ScalarType::I32) => (raw as i32) as f64,
                Some(crate::ScalarType::F32) => f32::from_bits(raw) as f64,
                _ => raw as f64,
            };
            let time = if event.timestamp_valid {
                event.t_us
            } else {
                host_us
            };
            if row.hardware_value.as_ref().is_some_and(|old| {
                old.event.loss_epoch != event.loss_epoch
                    || old.event.timestamp_valid != event.timestamp_valid
            }) || event.degraded
            {
                row.series.break_segment();
            }
            if row.intent.graph {
                row.series.push(time, value);
            }
            row.hardware_value = Some(HardwareValue {
                value,
                event: event.clone(),
                host_us,
            });
        }
    }
}
