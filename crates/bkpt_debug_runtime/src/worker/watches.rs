// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{CaptureMode, LiveWatches, SymbolContext, SymbolWatch, TraceChannels, WatchRow};

pub(super) struct WatchUpdate {
    pub publish_capture: bool,
    pub poll_stop: Option<Reply<r::ActivityStatus>>,
    pub capture_stops: Vec<(u64, r::ActivityStatus)>,
    pub capture_stop_failures: Vec<CaptureStopFailure>,
    pub capture_generation: Option<u64>,
    pub channels: crate::TraceChannels,
    pub trace_settings: crate::TraceSettings,
    pub sequence: u64,
    pub intents: Option<Vec<SymbolWatch>>,
    pub activity: Option<r::ActivityStatus>,
    pub hardware: Option<r::ActivityStatus>,
    pub hardware_status_order: u64,
    pub profile: Option<r::ActivityStatus>,
    pub profile_status_order: u64,
    pub capture_reason: Option<String>,
    pub bindings: Vec<crate::HardwareBinding>,
    pub hardware_samples: Vec<r::Sample>,
    pub samples: Vec<r::Sample>,
    pub error: Option<String>,
    pub capture_error: Option<String>,
    pub uncertain: bool,
}
pub(super) struct CaptureStopFailure {
    pub(super) previous: r::ActivityStatus,
    pub(super) receipt: Option<r::ActivityStatus>,
    pub(super) error: String,
}
pub(super) struct CaptureRequest {
    pub settings: crate::TraceSettings,
    pub channels: TraceChannels,
    pub hardware_changed: bool,
}
impl Worker {
    pub(super) fn set_watches(
        &mut self,
        role: m::config::CoreRole,
        intents: Vec<SymbolWatch>,
    ) -> std::result::Result<(), String> {
        if self.state.view.live_watches.get(&role).is_some_and(|watch| watch.pending) {
            if self.agent_operation.is_some() {
                return Err("Wait for this core's live-watch update".into());
            }
            if intents.len() > 16 { return Err("A core supports up to 16 live watches".into()); }
            for intent in &intents { intent.validate()?; }
            let context = self.symbol_context(&role)?;
            self.deferred_watches.insert(role, (self.state.control_fence(), context, intents));
            return Ok(());
        }
        self.configure_watches(role, intents, None)
    }
    pub(super) fn pump_deferred_watches(&mut self) {
        if self.state.view.busy.is_some() { return; }
        let ready: Vec<_> = self.deferred_watches.keys().filter(|role|
            self.state.view.live_watches.get(*role).is_none_or(|watch| !watch.pending)
        ).cloned().collect();
        for role in ready {
            let (fence, context, intents) = self.deferred_watches.remove(&role).unwrap();
            let current = self.state.control_fence();
            if fence.epoch != current.epoch || fence.generation != current.generation
                || fence.revocation != current.revocation || fence.incarnation != current.incarnation
                || !context.current(self.state.model.connection()) { continue; }
            if let Err(error) = self.configure_watches(role, intents, None) {
                self.state.view.record_error(error);
            }
        }
    }
    pub(super) fn configure_watches(
        &mut self,
        role: m::config::CoreRole,
        intents: Vec<SymbolWatch>,
        capture: Option<(crate::TraceSettings, crate::TraceChannels)>,
    ) -> std::result::Result<(), String> {
        let result = self.try_set_watches(role.clone(), intents, capture);
        self.state.view.live_watches.entry(role).or_default().request_error = result.as_ref().err().cloned();
        result
    }
    fn try_set_watches(&mut self, role: m::config::CoreRole, mut intents: Vec<SymbolWatch>, capture: Option<(crate::TraceSettings, crate::TraceChannels)>) -> std::result::Result<(), String> {
        if let Some((settings, channels)) = capture.as_ref().filter(|(_, channels)| channels.mode == CaptureMode::Off) {
            return self.stop_capture(role, settings.clone(), channels.clone());
        }
        self.can_read()?;
        let context = self.symbol_context(&role)?;
        context
            .session
            .as_ref()
            .ok_or("Attach this core to start live watches")?;
        if intents.iter().any(|i| i.enabled && !i.source.hardware()) {
            self.state.require_operation(&role, "watch.start")?;
        }
        let config = self.state.setup.effective_config()?;
        let core = config.core(&role).ok_or("Unknown watch core")?;
        if intents.len() > 16 {
            return Err("A core supports up to 16 live watches".into());
        }
        let mut names = std::collections::BTreeSet::new();
        let activity = intents.iter().any(|i| i.rtos.is_some()).then(|| {
            self.state.view.rtos.get(&role).and_then(|s| s.inventory.as_ref())
                .map(|i| i.activity_bindings(self.state.model.connection(), &role)).unwrap_or_default()
        });
        for intent in &mut intents {
            intent.validate()?;
            if let Some(binding) = &intent.rtos {
                if !activity.as_ref().is_some_and(|current| current.contains(binding))
                    || binding.slot.as_ref().is_some_and(|s| s.image_id != intent.image || s.name != intent.name) {
                    return Err("RTOS activity is waiting for discovery in the current session and images".into());
                }
            }
            if !names.insert((intent.image.clone(), intent.name.clone())) {
                return Err("This symbol is already watched in this image".into());
            }
            if intent.peripheral.is_some() {
                let configured = self.state.setup.svd(&role).ok_or("Configure this core's SVD in Setup")?;
                let canonical = std::fs::canonicalize(configured).map_err(|e| e.to_string())?;
                if canonical != std::fs::canonicalize(&intent.elf).map_err(|e| e.to_string())? {
                    return Err("The core's SVD changed. Remove the old register watch and select it again.".into());
                }
                // Toolkit emits the canonical path in sample metadata. Normalize
                // once at admission, not on every sample or in the UI thread.
                intent.elf = canonical;
                continue;
            }
            let image = core
                .images
                .iter()
                .find(|i| i.id.0 == intent.image)
                .ok_or("The watched image is no longer configured")?;
            let configured = self.state.setup.path(&image.elf);
            let expected = std::fs::canonicalize(&configured).map_err(|e| e.to_string())?;
            if std::fs::canonicalize(&intent.elf).map_err(|e| e.to_string())? != expected {
                return Err("The watched ELF changed. Remove the watch and select the symbol from its new image.".into());
            }
            // Toolkit lists symbols under the resolved path. The views ask for this
            // watch by the configured one, and so do later edits that keep its history.
            intent.elf = configured;
        }
        let previous = self
            .state
            .view
            .live_watches
            .get(&role)
            .cloned()
            .unwrap_or_default();
        if previous.pending {
            return Err("Wait for this core's live-watch update".into());
        }
        if previous.cleanup_uncertain {
            return Err(
                "Live-watch cleanup is uncertain. Disconnect before starting another watch.".into(),
            );
        }
        let acquisition = |rows: &[SymbolWatch]| {
            rows.iter()
                .cloned()
                .map(|mut i| {
                    i.graph = false;
                    i
                })
                .collect::<Vec<_>>()
        };
        let old: Vec<_> = previous.rows.iter().map(|r| r.intent.clone()).collect();
        let publish_capture = capture.is_some();
        let (requested_settings, channels) = capture.unwrap_or_else(|| (
            self.state.view.trace_settings.get(&role).cloned().unwrap_or_default(),
            self.state.view.trace_channels.get(&role).cloned().unwrap_or_default(),
        ));
        if channels.mode != CaptureMode::Off { channels.validate()?; }
        let hardware_rows = |rows: &[SymbolWatch]| {
            acquisition(rows).into_iter().filter(|i| i.enabled && i.source.hardware())
                .map(|mut i| { i.event_interval_ms = 50; i }).collect::<Vec<_>>()
        };
        let old_data_watches = hardware_rows(&old);
        let data_watches = hardware_rows(&intents);
        if matches!(channels.mode, CaptureMode::Sampling | CaptureMode::Probe) && !data_watches.is_empty() {
            return Err("Switch to On-chip SWO trace to capture data watches. PC sampling captures PCs only.".into());
        }
        if channels.mode == CaptureMode::Off && data_watches.iter().any(|intent| !old_data_watches.contains(intent)) {
            return Err("Switch to On-chip SWO trace before adding or changing data watches.".into());
        }
        let capture_changed = channels != previous.channels || requested_settings != previous.trace_settings;
        let settled = !publish_capture && capture_settled(&previous, &channels);
        let capture_ready = settled || capture_ready(&previous, &channels, !data_watches.is_empty());
        if acquisition(&old) == acquisition(&intents)
            && !capture_changed
            && capture_ready
            && previous.error.is_none()
            && previous.context.as_ref() == Some(&context)
            && poll_ready(previous.activity.as_ref(), intents.iter().any(|i| i.enabled && !i.source.hardware()))
        {
            if let Some(state) = self.state.view.live_watches.get_mut(&role) {
                for (row, intent) in state.rows.iter_mut().zip(intents) {
                    if row.intent.graph != intent.graph {
                        row.series.break_segment();
                    }
                    row.intent = intent;
                }
            }
            if publish_capture {
                self.state.view.trace_settings.insert(role.clone(), requested_settings);
                self.state.view.trace_channels.insert(role.clone(), channels);
            }
            return Ok(());
        }
        // A memory-watch failure retried alone leaves a settled capture failure as it is.
        let hardware_changed = old_data_watches != data_watches || (previous.error.is_some() && !settled)
            || capture_changed || !capture_ready || previous.context.as_ref() != Some(&context);
        let mut settings = requested_settings.clone();
        let capture_enabled = channels.enabled() || (channels.mode == CaptureMode::OnChip && !data_watches.is_empty());
        let mut plan = CapturePlan::new(&channels, &settings, !data_watches.is_empty());
        let capture_pending = hardware_changed && (capture_enabled || previous.hardware.is_some() || previous.profile.is_some());
        if capture_pending {
            self.can_read_core(&role)?;
            if self.state.model.connection().and_then(|c| c.cores().get(&role))
                .is_none_or(|c| c.state != m::RunState::Halted) && !self.state.captures_while_running(&role) {
                return Err("Pause this core before changing PC sampling or on-chip capture; it will stay halted.".into());
            }
            // Asked for directly, a refused capture is the request's error. Carried
            // along with a watch change, it is skipped with its reason so the
            // memory watches still start.
            let refuse = |plan: &mut CapturePlan, reason: String| -> std::result::Result<(), String> {
                if publish_capture { return Err(reason); }
                plan.refuse(reason);
                Ok(())
            };
            if channels.mode == CaptureMode::Sampling {
                plan.allow_probe_fallback = self.state.require_operation(&role, "profile.start").is_ok();
                let on_chip = self.state.require_operation(&role, "trace.start")
                    .and_then(|_| self.on_chip_sampling_supported(&role))
                    .and_then(|_| crate::trace_setup(&settings, &self.state.setup, self.state.view.scan.as_ref(), &role));
                match on_chip {
                    Ok(resolved) => { settings = resolved; plan.trace = Some(sampling_channels(&channels)); plan.probe = false; },
                    Err(reason) => match self.state.require_operation(&role, "profile.start") {
                        Ok(()) => { plan.trace = None; plan.probe = true; plan.reason = Some(format!("Using probe sampling: {reason}")); }
                        Err(refused) => refuse(&mut plan, format!("PC sampling is not available: {refused}"))?,
                    },
                }
            } else if channels.mode == CaptureMode::Probe {
                if let Err(refused) = self.state.require_operation(&role, "profile.start") {
                    refuse(&mut plan, format!("Probe sampling is not available: {refused}"))?;
                }
            } else if capture_enabled {
                if data_watches.len() > 4 {
                    return Err("Toolkit traces at most four variables at the same time. Halt watchpoints use the same comparators of the core.".into());
                }
                match self.state.require_operation(&role, "trace.start")
                    .and_then(|_| crate::trace_setup(&settings, &self.state.setup, self.state.view.scan.as_ref(), &role)) {
                    Ok(resolved) => settings = resolved,
                    Err(refused) => refuse(&mut plan, format!("On-chip capture is not available: {refused}"))?,
                }
            }
        }
        let client = self.client()?;
        self.state.retain_watch_health(&previous);
        let mut options = self.scoped(&role)?;
        // The core may stop at any moment, and that does not matter to a trace that needs no halt.
        if !hardware_changed || self.state.captures_while_running(&role) { options.expected_state_revision = None; }
        // Keep the accepted rows and activity live until the replacement passes
        // metadata validation. Samples arriving during validation still belong here.
        let watch = self.state.view.live_watches.entry(role.clone()).or_default();
        watch.pending = true;
        watch.capture_pending = capture_pending;
        let capture_generation = Some(self.state.capture_generation());
        self.tasks.spawn(async move {
            let result = replace_planned(
                client,
                intents,
                previous,
                options,
                &context,
                CaptureRequest { settings, channels, hardware_changed },
                plan,
            )
            .await;
            let result = WatchUpdate { publish_capture, capture_generation, trace_settings: requested_settings, ..result };
            Job::Watches(role, context, result)
        });
        Ok(())
    }
    fn stop_capture(&mut self, role: m::config::CoreRole, settings: crate::TraceSettings, channels: TraceChannels) -> std::result::Result<(), String> {
        self.can_read()?;
        let context = self.symbol_context(&role)?;
        context.session.as_ref().ok_or("Attach this core to stop capture")?;
        let previous = self.state.view.live_watches.get(&role).cloned().unwrap_or_default();
        if previous.pending {
            return Err("Wait for this core's live-watch update".into());
        }
        if previous.cleanup_uncertain {
            return Err("Live-watch cleanup is uncertain. Disconnect before starting another watch.".into());
        }
        self.state.retain_watch_health(&previous);
        if !capture_owned(previous.profile.as_ref()) && !capture_owned(previous.hardware.as_ref()) {
            let watch = self.state.view.live_watches.entry(role.clone()).or_default();
            watch.profile = None;
            watch.profile_status_order = 0;
            watch.hardware = None;
            watch.hardware_status_order = 0;
            watch.hardware_bindings.clear();
            watch.hardware_sequence = 0;
            watch.channels = channels.clone();
            watch.trace_settings = settings.clone();
            watch.capture_reason = None;
            watch.capture_error = None;
            // Values from a capture that is gone are not current.
            for row in &mut watch.rows { row.hardware_value = None; }
            if watch.activity.is_none() && watch.rows.is_empty() {
                watch.error = None;
                watch.request_error = None;
            }
            self.state.view.resources.remove(&role);
            self.state.view.trace_channels.insert(role.clone(), channels);
            self.state.view.trace_settings.insert(role, settings);
            return Ok(());
        }
        self.can_read_core(&role)?;
        if self.state.model.connection().and_then(|connection| connection.cores().get(&role))
            .is_none_or(|core| core.state != m::RunState::Halted) && !self.state.captures_while_running(&role) {
            return Err("Pause this core before changing PC sampling or on-chip capture; it will stay halted.".into());
        }
        let client = self.client()?;
        let options = self.scoped(&role)?;
        let intents = previous.rows.iter().map(|row| row.intent.clone()).collect();
        let context = previous.context.clone().unwrap_or(context);
        // Stopping accepted capture owners must not depend on ELF/SVD availability
        // or replace an independent poller with unaccepted form edits.
        let plan = CapturePlan { admit_watches: false, ..CapturePlan::new(&channels, &settings, false) };
        let watch = self.state.view.live_watches.entry(role.clone()).or_default();
        watch.pending = true;
        watch.capture_pending = true;
        let capture_generation = Some(self.state.capture_generation());
        self.tasks.spawn(async move {
            let result = replace_planned(client, intents, previous, options, &context,
                CaptureRequest { settings, channels, hardware_changed: true }, plan).await;
            Job::Watches(role, context, WatchUpdate { publish_capture: true, capture_generation, ..result })
        });
        Ok(())
    }
    fn on_chip_sampling_supported(&self, role: &m::config::CoreRole) -> std::result::Result<(), String> {
        let Some(scan) = &self.state.view.scan else { return Ok(()); };
        let endpoint = self.state.endpoint(role)?;
        let summary = crate::target_summary(scan, self.state.view.target_capabilities.as_ref(), &self.state.view.capture_operations);
        if let Some(feature) = summary.cores.iter().find(|core| core.id == endpoint || (endpoint == "default" && summary.cores.len() == 1))
            .and_then(|core| core.features.iter().find(|feature| feature.label == "PC sampling on-chip (SWO)"))
            .filter(|feature| feature.state == crate::TargetSupport::Unsupported) {
            return Err(feature.reason.clone());
        }
        Ok(())
    }
    pub(super) fn finish_watches(
        &mut self,
        role: m::config::CoreRole,
        context: SymbolContext,
        mut result: WatchUpdate,
    ) {
        if result.capture_generation.is_some_and(|generation| generation != self.state.capture_generation()) { return; }
        for (order, status) in &result.capture_stops {
            self.state.retain_capture_status(*order, status, None);
        }
        for failure in &result.capture_stop_failures {
            self.state.retain_capture_stop_failure(&failure.previous, failure.receipt.as_ref(), &failure.error);
        }
        if let Some((order, status)) = result.hardware.as_ref().and_then(|activity|
            self.state.recent_activity_status(&activity.activity_id, &activity.session_id)) {
            if order > result.hardware_status_order {
                result.hardware_status_order = order;
                result.hardware = Some(status);
            }
        }
        if let Some((order, status)) = result.profile.as_ref().and_then(|activity|
            self.state.recent_activity_status(&activity.activity_id, &activity.session_id)) {
            if order > result.profile_status_order {
                result.profile_status_order = order;
                result.profile = Some(status);
            }
        }
        for (order, activity) in [(result.hardware_status_order, result.hardware.as_ref()),
            (result.profile_status_order, result.profile.as_ref())] {
            if let Some(activity) = activity {
                self.state.retain_capture_status(order, activity, Some(&context));
            }
        }
        self.state.prune_capture_health();
        let early_hardware = result
            .hardware
            .as_ref()
            .map(|a| self.state.recent_activity_samples(&a.activity_id))
            .unwrap_or_default();
        let early = result
            .activity
            .as_ref()
            .map(|a| self.state.recent_activity_samples(&a.activity_id))
            .unwrap_or_default();
        let Some(watch) = self.state.view.live_watches.get_mut(&role) else {
            return;
        };
        watch.pending = false;
        watch.capture_pending = false;
        let Some(intents) = result.intents else {
            watch.request_error = result.error;
            watch.cleanup_uncertain |= result.uncertain;
            // A stop reply can report a failed cleanup with a changed activity
            // state. Keep it unless a later status event already superseded it.
            if let Some(reply) = result.poll_stop {
                if reply.order >= watch.poll_status_order && watch.activity.as_ref().is_some_and(|activity|
                    activity.activity_id == reply.result.activity_id && activity.session_id == reply.result.session_id) {
                    watch.poll_status_order = reply.order;
                    watch.activity = Some(reply.result);
                }
            }
            if let Some(activity) = watch.activity.as_ref().map(|activity| activity.activity_id.clone()) {
                for sample in early {
                    watch.sample(&activity, &sample, self.state.model.connection());
                }
            }
            if let Some(activity) = watch.hardware.as_ref().map(|activity| activity.activity_id.clone()) {
                for sample in early_hardware {
                    watch.hardware_sample(&activity, &sample, self.state.model.connection());
                }
            }
            return;
        };
        // Preserve prior entries, including absence, until metadata admission
        // accepts the request. A native start failure still records its intent.
        if result.publish_capture {
            self.state.view.trace_channels.insert(role.clone(), result.channels.clone());
            self.state.view.trace_settings.insert(role.clone(), result.trace_settings.clone());
        }
        let same_poll = watch.activity.as_ref().is_some_and(|old| result.activity.as_ref().is_some_and(|next| old.activity_id == next.activity_id));
        let same_hardware = watch.hardware.as_ref().is_some_and(|old| result.hardware.as_ref().is_some_and(|next| old.activity_id == next.activity_id));
        watch.rows = intents.into_iter().map(|intent| {
            let prior = watch.rows.iter().find(|row| {
                watch.context.as_ref() == Some(&context)
                    && row.intent.source == intent.source
                    && row.intent.scalar == intent.scalar
                    && row.intent.image == intent.image
                    && row.intent.name == intent.name
                    && row.intent.elf == intent.elf
                    && row.intent.peripheral == intent.peripheral
                    && row.intent.rtos == intent.rtos
            });
            let same_stream = if intent.source.hardware() { same_hardware } else { same_poll };
            let mut series = prior.map(|row| row.series.clone()).unwrap_or_default();
            series.set_limit(watch.history_limit);
            if !same_stream || prior.is_some_and(|row| row.intent.graph != intent.graph) { series.break_segment(); }
            let value = prior.filter(|_| same_stream).and_then(|row| row.value.clone());
            let hardware_value = prior.filter(|_| same_stream).and_then(|row| row.hardware_value.clone());
            WatchRow { intent, value, series, hardware_value }
        }).collect();
        watch.context = Some(context.clone());
        watch.channels = result.channels;
        watch.trace_settings = result.trace_settings;
        watch.request_error = None;
        if watch.hardware.as_ref().map(|activity| &activity.activity_id)
            != result.hardware.as_ref().map(|activity| &activity.activity_id) {
            watch.hardware_sequence = 0;
        }
        if watch.activity.as_ref().map(|activity| &activity.activity_id)
            != result.activity.as_ref().map(|activity| &activity.activity_id) {
            watch.last_sequence = 0;
        }
        // An unchanged poller can publish a newer status while SWO is configured.
        if !same_poll { watch.activity = result.activity; watch.poll_status_order = 0; }
        if !same_hardware || result.hardware_status_order >= watch.hardware_status_order {
            watch.hardware = result.hardware;
            watch.hardware_status_order = result.hardware_status_order;
        }
        let same_profile = watch.profile.as_ref().is_some_and(|old| result.profile.as_ref().is_some_and(|next| old.activity_id == next.activity_id));
        if !same_profile || result.profile_status_order >= watch.profile_status_order {
            watch.profile = result.profile;
            watch.profile_status_order = result.profile_status_order;
        }
        watch.capture_reason = result.capture_reason;
        watch.hardware_bindings = result.bindings;

        watch.error = result.error;
        watch.capture_error = result.capture_error;
        watch.cleanup_uncertain = result.uncertain;
        // Activity events can precede the start reply, before we own its ID.
        // The retained status must also carry an early failure into the view.
        for (activity, capture) in watch.activity.iter().map(|a| (a, false))
            .chain(watch.hardware.iter().chain(watch.profile.iter()).map(|a| (a, true))) {
            if let Some(error) = &activity.error {
                let message = Some(crate::hardware_trace::activity_error(error));
                if capture { watch.capture_error = message; } else { watch.error = message; }
            }
            if let Some(error) = &activity.cleanup_error {
                watch.error = Some(crate::hardware_trace::activity_error(error));
                watch.cleanup_uncertain = true;
            }
        }
        self.state.view.resources.remove(&role);
        if !context.current(self.state.model.connection()) {
            if watch.activity.is_some() || !watch.rows.is_empty() {
                watch.error =
                    Some("The watched core or ELF images changed. Restart the watches.".into());
            }
            return;
        }
        if let Some(activity) = watch.hardware.as_ref().map(|a| a.activity_id.clone()) {
            for sample in result.hardware_samples.into_iter().chain(early_hardware) {
                watch.hardware_sample(&activity, &sample, self.state.model.connection());
            }
        }
        if let Some(activity) = watch.activity.as_ref().map(|a| a.activity_id.clone()) {
            for sample in result.samples {
                watch.sample(&activity, &sample, self.state.model.connection());
            }
            for sample in early {
                watch.sample(&activity, &sample, self.state.model.connection());
            }
        }
    }
}
fn poll_ready(activity: Option<&r::ActivityStatus>, enabled: bool) -> bool {
    match (enabled, activity) {
        (false, None) => true,
        (true, Some(activity)) => activity.state == "running"
            && activity.error.is_none() && activity.cleanup_error.is_none(),
        _ => false,
    }
}
#[derive(Clone)]
struct CapturePlan {
    admit_watches: bool,
    trace: Option<TraceChannels>,
    probe: bool,
    allow_probe_fallback: bool,
    reason: Option<String>,
    /// The target refused the requested capture at admission: nothing starts,
    /// the reason is reported, and memory watches go ahead.
    refused: Option<String>,
}
impl CapturePlan {
    fn new(channels: &TraceChannels, settings: &crate::TraceSettings, data_watches: bool) -> Self {
        let trace = match channels.mode {
            CaptureMode::OnChip if channels.on_chip_enabled() || data_watches => Some(channels.clone()),
            CaptureMode::Sampling if settings.cpu_hz != 0 => Some(sampling_channels(channels)),
            _ => None,
        };
        Self { probe: channels.mode == CaptureMode::Probe || (channels.mode == CaptureMode::Sampling && trace.is_none()),
            allow_probe_fallback: channels.mode == CaptureMode::Sampling, trace, reason: None, admit_watches: true, refused: None }
    }
    fn refuse(&mut self, reason: String) {
        self.trace = None;
        self.probe = false;
        self.refused = Some(reason);
    }
}
fn sampling_channels(channels: &TraceChannels) -> TraceChannels {
    TraceChannels { pc_sample_cycles: if channels.pc_sample_cycles == 0 { 16384 } else { channels.pc_sample_cycles }, ..Default::default() }
}
fn capture_owned(activity: Option<&r::ActivityStatus>) -> bool {
    activity.is_some_and(|activity| activity.cleanup_error.is_some()
        || !matches!(activity.state.as_str(), "failed" | "stopped" | "completed"))
}
pub(super) fn capture_stop_failure(previous: &r::ActivityStatus, error: &Error) -> CaptureStopFailure {
    let receipt = error.remote.as_ref().and_then(|remote| remote.details.as_ref())
        .and_then(|details| serde_json::from_value::<r::ActivityStatus>(details.clone()).ok())
        .filter(|receipt| receipt.activity_id == previous.activity_id
            && receipt.session_id == previous.session_id && receipt.core_id == previous.core_id
            && receipt.kind == previous.kind
            && match (&previous.trace, &receipt.trace) {
                (Some(previous), Some(receipt)) => previous.source_revision == receipt.source_revision
                    && previous.image_identities == receipt.image_identities
                    && previous.image_set == receipt.image_set,
                (None, None) => true,
                _ => false,
            });
    CaptureStopFailure { previous: previous.clone(), receipt, error: error.to_string() }
}
/// A capture that failed or was refused stays reported until the user changes or
/// retries it; a watch change alone must not restart it, which needs a halt.
fn capture_settled(previous: &LiveWatches, channels: &TraceChannels) -> bool {
    previous.capture_error.is_some() && &previous.channels == channels && !previous.cleanup_uncertain
        && !capture_owned(previous.profile.as_ref()) && !capture_owned(previous.hardware.as_ref())
}
fn capture_ready(previous: &LiveWatches, channels: &TraceChannels, data_watches: bool) -> bool {
    let healthy = |activity: Option<&r::ActivityStatus>| activity.is_some_and(|a| a.state == "running" && a.error.is_none() && a.cleanup_error.is_none());
    match channels.mode {
        CaptureMode::Off => !previous.cleanup_uncertain
            && !capture_owned(previous.profile.as_ref()) && !capture_owned(previous.hardware.as_ref()),
        CaptureMode::Probe => healthy(previous.profile.as_ref()) && previous.hardware.is_none(),
        CaptureMode::Sampling => healthy(previous.profile.as_ref()) != healthy(previous.hardware.as_ref()),
        CaptureMode::OnChip if channels.on_chip_enabled() || data_watches => healthy(previous.hardware.as_ref()) && previous.profile.is_none(),
        CaptureMode::OnChip => previous.profile.is_none() && previous.hardware.is_none(),
    }
}
#[cfg(test)]
pub(super) async fn replace(client: Client, intents: Vec<SymbolWatch>, previous: LiveWatches,
    options: CallOptions, context: &SymbolContext, capture: CaptureRequest) -> WatchUpdate {
    let plan = CapturePlan::new(&capture.channels, &capture.settings, intents.iter().any(|i| i.enabled && i.source.hardware()));
    replace_planned(client, intents, previous, options, context, capture, plan).await
}
async fn replace_planned(
    client: Client,
    intents: Vec<SymbolWatch>,
    previous: LiveWatches,
    options: CallOptions,
    context: &SymbolContext,
    capture: CaptureRequest,
    mut plan: CapturePlan,
) -> WatchUpdate {
    let CaptureRequest { settings, channels, hardware_changed } = capture;
    let software = |intents: Vec<SymbolWatch>| intents.into_iter()
        .filter(|intent| intent.enabled && !intent.source.hardware())
        .map(|mut intent| { intent.graph = false; intent }).collect::<Vec<_>>();
    let new_software = software(intents.clone());
    let software_changed = plan.admit_watches && (software(previous.rows.iter().map(|row| row.intent.clone()).collect()) != new_software
        || previous.context.as_ref() != Some(context)
        || !poll_ready(previous.activity.as_ref(), !new_software.is_empty()));
    let mut out = WatchUpdate {
        publish_capture: false,
        poll_stop: None,
        capture_stops: vec![],
        capture_stop_failures: vec![],
        capture_generation: None,
        channels: channels.clone(),
        trace_settings: settings.clone(),
        sequence: 0,
        intents: None,
        activity: previous.activity,
        hardware: previous.hardware,
        hardware_status_order: previous.hardware_status_order,
        profile: previous.profile,
        profile_status_order: previous.profile_status_order,
        capture_reason: previous.capture_reason,
        bindings: previous.hardware_bindings,
        hardware_samples: vec![],
        samples: vec![],
        error: None,
        // Kept unless this update reconfigures capture.
        capture_error: previous.capture_error,
        uncertain: false,
    };
    // Reject changed or unsafe SVD bindings before stopping any accepted activity.
    // Toolkit checks the content identity again when the new activity starts.
    for intent in intents.iter().filter(|intent| plan.admit_watches && intent.enabled && intent.peripheral.is_some()) {
        match super::peripherals::resolve(&client, intent).await {
            Ok(current) if intent.source.hardware() || current.read_safe() => {}
            Ok(_) => {
                out.error = Some("This register has read side effects. Use DWT trace instead.".into());
                return out;
            }
            Err(error) => {
                out.error = Some(error.to_string());
                return out;
            }
        }
    }
    if let Some(previous) = out.activity.as_ref().filter(|_| software_changed) {
        match client
            .call::<op::ActivityStop>(
                a::ActivityId {
                    activity_id: previous.activity_id.clone(),
                },
                CallOptions::default(),
            )
            .await
        {
            Ok(reply) => {
                out.sequence = out.sequence.max(reply.event_sequence);
                if let Some(error) = &reply.result.cleanup_error {
                    out.error = Some(format!("Watch cleanup failed: {error}"));
                    out.uncertain = true;
                    out.poll_stop = Some(reply);
                    return out;
                }
                out.activity = None;
            }
            Err(e) => {
                out.uncertain = e.outcome == Outcome::Unknown;
                out.error = Some(e.to_string());
                return out;
            }
        }
    }
    // The old poller must stop before newly requested rows become accepted.
    out.intents = Some(intents.clone());
    if hardware_changed {
        if let Some(old) = &out.profile {
            match client.call::<op::ActivityStop>(a::ActivityId { activity_id: old.activity_id.clone() }, CallOptions::default()).await {
                Ok(reply) => {
                    out.sequence = out.sequence.max(reply.event_sequence);
                    out.profile_status_order = reply.order;
                    out.capture_stops.push((reply.order, reply.result.clone()));
                    if let Some(error) = &reply.result.cleanup_error {
                        out.error = Some(format!("PC sampling cleanup failed: {error}"));
                        out.capture_error = out.error.clone();
                        out.profile = Some(reply.result); out.uncertain = true; return out;
                    }
                    out.profile = None;
                }
                Err(error) => {
                    let failure = capture_stop_failure(old, &error);
                    out.uncertain = error.outcome == Outcome::Unknown || error.code == "cleanup_incomplete"
                        || failure.receipt.as_ref().is_some_and(|status| status.cleanup_error.is_some());
                    if let Some(receipt) = &failure.receipt { out.profile = Some(receipt.clone()); }
                    // The old capture is still owned: memory watches wait with it.
                    out.error = Some(error.to_string());
                    out.capture_error = out.error.clone();
                    out.capture_stop_failures.push(failure);
                    return out;
                }
            }
        }
        out.capture_reason = plan.reason.take();
        out.capture_error = plan.refused.take();
        if let Some(old) = &out.hardware {
            match client
                .call::<op::ActivityStop>(
                    a::ActivityId {
                        activity_id: old.activity_id.clone(),
                    },
                    CallOptions::default(),
                )
                .await
            {
                Ok(reply) => {
                    out.sequence = out.sequence.max(reply.event_sequence);
                    out.hardware_status_order = reply.order;
                    out.capture_stops.push((reply.order, reply.result.clone()));
                    if let Some(error) = &reply.result.cleanup_error {
                        out.error = Some(error.to_string());
                        out.capture_error = out.error.clone();
                        out.hardware = Some(reply.result);
                        out.uncertain = true;
                        return out;
                    }
                    out.hardware = None;
                    out.bindings.clear();
                }
                Err(error) => {
                    let failure = capture_stop_failure(old, &error);
                    out.uncertain = error.outcome == Outcome::Unknown || error.code == "cleanup_incomplete"
                        || failure.receipt.as_ref().is_some_and(|status| status.cleanup_error.is_some());
                    if let Some(receipt) = &failure.receipt { out.hardware = Some(receipt.clone()); }
                    // The old capture is still owned: memory watches wait with it.
                    out.error = Some(error.to_string());
                    out.capture_error = out.error.clone();
                    out.capture_stop_failures.push(failure);
                    return out;
                }
            }
        }
        if let Some(trace_channels) = &plan.trace {
            match super::trace::start(&client, &intents, context, &settings, trace_channels, options.clone()).await {
                Ok((reply, bindings)) => {
                    out.sequence = out.sequence.max(reply.event_sequence);
                    out.hardware_status_order = reply.order;
                    out.hardware = Some(reply.result); out.bindings = bindings;
                }
                Err(error) if plan.allow_probe_fallback && safe_sampling_fallback(&error) => {
                    plan.probe = true;
                    out.capture_reason = Some(format!("PC sampling over SWO was refused, so the probe takes the samples: {error}"));
                }
                // A capture the target refuses leaves memory watches to start
                // on their own; only an uncertain cleanup stops everything.
                Err(error) => {
                    if capture_start_error(&mut out, error) { return out; }
                }
            }
        }
        if plan.probe {
            match client.call::<op::ProfileStart>(a::ProfileStart {
                interval_ms: channels.probe_interval_ms, burst_ms: channels.probe_burst_ms,
                history_limit: 128, duration_ms: None, sample_limit: None,
            }, options.clone()).await {
                Ok(reply) => {
                    out.sequence = out.sequence.max(reply.event_sequence);
                    out.profile_status_order = reply.order;
                    out.profile = Some(reply.result);
                }
                Err(error) => { if capture_start_error(&mut out, error) { return out; } }
            }
        }
    }
    // A read recovers a terminal status that arrived before start returned; one
    // already terminal (a refused start's receipt) has nothing left to recover.
    if let Some(profile) = out.profile.as_ref().filter(|status| capture_owned(Some(status))) {
        match client.call::<op::ActivityRead>(a::ActivityRead { activity_id: profile.activity_id.clone(), after_sequence: 0, limit: 128 }, CallOptions::default()).await {
            Ok(reply) => {
                out.sequence = out.sequence.max(reply.event_sequence);
                out.profile_status_order = reply.order;
                out.profile = Some(reply.result.activity);
                // The journal has already received these samples on the ordered
                // bus; this read recovers a terminal status before start returned.
            }
            // The start receipt stands; its next status event replaces it.
            Err(error) => { out.capture_reason = Some(format!("PC sampling started; its first status could not be read: {error}")); }
        }
    }
    if let Some(hardware) = out.hardware.as_ref().filter(|status| capture_owned(Some(status))) {
        if let Ok(reply) = client
            .call::<op::ActivityRead>(
                a::ActivityRead {
                    activity_id: hardware.activity_id.clone(),
                    after_sequence: 0,
                    limit: 128,
                },
                CallOptions::default(),
            )
            .await
        {
            out.sequence = out.sequence.max(reply.event_sequence);
            out.hardware_status_order = reply.order;
            out.hardware = Some(reply.result.activity);
            out.hardware_samples = reply.result.samples;
        }
    }
    if !software_changed { return out; }
    let enabled: Vec<_> = intents
        .into_iter()
        .filter(|i| i.enabled && !i.source.hardware())
        .collect();
    if enabled.is_empty() {
        return out;
    }
    let args = a::WatchStart {
        symbols: enabled
            .iter()
            .filter(|i| i.peripheral.is_none() && i.rtos.is_none())
            .map(|i| a::WatchSymbol {
                name: i.name.clone(),
                image_id: Some(i.image.clone()),
                r#type: i.scalar,
                interval_ms: Some(i.interval_ms),
                halted_only: i.source == crate::WatchSource::Halt,
            })
            .collect(),
        ranges: enabled.iter().filter_map(|i| i.rtos.as_ref().map(|b| b.range(i.interval_ms))).collect(),
        peripherals: enabled.iter().filter_map(|i| i.peripheral.as_ref().map(|p| a::WatchPeripheral {
            svd: i.elf.to_string_lossy().into_owned(), svd_identity: Some(p.svd_identity.clone()),
            peripheral: p.peripheral.clone(), register: p.register.clone(),
            interval_ms: Some(i.interval_ms), halted_only: i.source == crate::WatchSource::Halt,
        })).collect(),
        interval_ms: enabled.iter().map(|i| i.interval_ms).min().unwrap_or(100),
        event_interval_ms: enabled.iter().map(|i| i.event_interval_ms).min().unwrap_or(50),
        recording: None,
        history_limit: 128,
        duration_ms: None,
        sample_limit: None,
        sample_while_halted: false,
        allow_side_effects: enabled.iter().any(|i| i.peripheral.is_none()),
        on_demand: false,
    };
    let options = CallOptions { expected_state_revision: None, ..options };
    match client.call::<op::WatchStart>(args, options).await {
        Ok(reply) => {
            out.sequence = out.sequence.max(reply.event_sequence);
            out.activity = Some(reply.result);
        }
        Err(e) => {
            out.uncertain = e.outcome == Outcome::Unknown;
            out.error = Some(e.to_string());
            return out;
        }
    }
    // The first halted sample can precede the start reply. Read retained samples
    // after ownership is known; subsequent event delivery is sequence-deduplicated.
    let id = out.activity.as_ref().unwrap().activity_id.clone();
    match client
        .call::<op::ActivityRead>(
            a::ActivityRead {
                activity_id: id,
                after_sequence: 0,
                limit: 128,
            },
            CallOptions::default(),
        )
        .await
    {
        Ok(reply) => {
            out.sequence = out.sequence.max(reply.event_sequence);
            out.activity = Some(reply.result.activity);
            out.samples = reply.result.samples;
        }
        Err(e) => {
            out.error = Some(format!(
                "Watch started, but its initial values could not be read: {e}"
            ))
        }
    }
    out
}

fn safe_sampling_fallback(error: &Error) -> bool {
    if error.remote.as_ref().and_then(|error| error.details.as_ref())
        .is_some_and(|details| details.get("truncated").is_some()) {
        return false;
    }
    let cleanup_confirmed = error.remote.as_ref().and_then(|error| error.details.as_ref())
        .and_then(|details| details.get("activity")).is_none_or(|activity|
            activity.get("cleanup_error").is_some_and(serde_json::Value::is_null)
                && activity.get("state").and_then(serde_json::Value::as_str)
                    .is_some_and(|state| matches!(state, "failed" | "stopped" | "completed")));
    cleanup_confirmed && error.outcome != Outcome::Unknown && matches!(error.code.as_str(),
        "unsupported" | "not_supported" | "capability_unavailable" | "bad_arguments" | "invalid_argument" | "native_error" | "trace_refused")
}

/// Records a capture start failure; true when its cleanup is uncertain, which
/// must stop the update before anything else starts.
fn capture_start_error(out: &mut WatchUpdate, error: Error) -> bool {
    out.uncertain |= error.outcome == Outcome::Unknown;
    out.uncertain |= error.remote.as_ref().and_then(|error| error.details.as_ref())
        .is_some_and(|details| details.get("truncated").is_some());
    if let Some(activity) = error.remote.as_ref().and_then(|error| error.details.as_ref())
        .and_then(|details| details.get("activity")) {
        match serde_json::from_value::<r::ActivityStatus>(activity.clone()) {
            Ok(activity) => {
                out.uncertain |= activity.cleanup_error.is_some();
                match activity.kind.as_str() {
                    "hardware_trace" => out.hardware = Some(activity),
                    "pc_profile" => out.profile = Some(activity),
                    _ => out.uncertain = true,
                }
            }
            Err(_) => out.uncertain = true,
        }
    }
    let message = error.remote.as_deref().map_or_else(|| error.to_string(), crate::hardware_trace::activity_error);
    if out.uncertain {
        out.error = Some(message.clone());
    }
    out.capture_error = Some(message);
    out.uncertain
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn off_is_ready_only_when_capture_ownership_has_ended_with_confirmed_cleanup() {
        let channels = TraceChannels { mode:CaptureMode::Off, ..Default::default() };
        for state in ["failed", "stopped", "completed", "running", "starting", "unknown"] {
            for cleanup in [serde_json::Value::Null, serde_json::json!({"code":"cleanup_incomplete","message":"Owner remains"})] {
                let activity: r::ActivityStatus = serde_json::from_value(serde_json::json!({
                    "activity_id":"capture","session_id":"session","core_id":"ap0","kind":"hardware_trace",
                    "state":state,"samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0,
                    "cleanup_error":cleanup})).unwrap();
                let ended = matches!(state, "failed" | "stopped" | "completed") && cleanup.is_null();
                for profile in [false, true] {
                    let mut previous = LiveWatches::default();
                    if profile { previous.profile = Some(activity.clone()); }
                    else { previous.hardware = Some(activity.clone()); }
                    assert_eq!(capture_ready(&previous, &channels, false), ended);
                    previous.cleanup_uncertain = true;
                    assert!(!capture_ready(&previous, &channels, false));
                }
            }
        }
    }
    #[test]
    fn sampling_fallback_requires_a_known_refusal_and_confirmed_cleanup() {
        let mut error = Error { code:"trace_refused".into(), message:"Route refused".into(), outcome:Outcome::Rejected, remote:None };
        assert!(safe_sampling_fallback(&error));
        error.outcome = Outcome::Unknown;
        assert!(!safe_sampling_fallback(&error));
        error.outcome = Outcome::Rejected;
        for code in ["busy", "timeout", "stale_state", "target_lost"] {
            error.code = code.into();
            assert!(!safe_sampling_fallback(&error));
        }
        error.code = "native_error".into();
        error.remote = Some(Box::new(p::Error::new("native_error", "Setup failed")
            .detail(serde_json::json!({"truncated":true}))));
        assert!(!safe_sampling_fallback(&error));
        for state in ["running", "failed"] {
            for cleanup in [serde_json::Value::Null, serde_json::json!({"code":"cleanup_incomplete"})] {
                error.remote = Some(Box::new(p::Error::new("native_error", "Setup failed")
                    .detail(serde_json::json!({"activity":{"state":state,"cleanup_error":cleanup}}))));
                assert_eq!(safe_sampling_fallback(&error), state == "failed" && cleanup.is_null());
            }
        }
    }
}
