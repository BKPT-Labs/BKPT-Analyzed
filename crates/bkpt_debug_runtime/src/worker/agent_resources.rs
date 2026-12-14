// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{AgentResource, CaptureMode, SymbolWatch, WatchSource};
use serde_json::Value;

impl Worker {
    pub(super) fn fail_agent_activity_start(
        &mut self,
        role: Option<&m::config::CoreRole>,
        conversation: &str,
        arguments: &Value,
        error: &Error,
        capture: bool,
    ) {
        if error.outcome == Outcome::NotSent { return; }
        let mut uncertain = error.outcome == Outcome::Unknown || error.code == "cleanup_incomplete";
        uncertain |= error.remote.as_ref().and_then(|remote| remote.details.as_ref())
            .is_some_and(|details| details.get("truncated").is_some());
        if let Some(value) = error.remote.as_ref().and_then(|remote| remote.details.as_ref())
            .and_then(|details| details.get("activity")) {
            match serde_json::from_value::<r::ActivityStatus>(value.clone()) {
                Ok(status) => {
                    uncertain |= status.cleanup_error.is_some()
                        || !matches!(status.state.as_str(), "stopped" | "completed" | "failed");
                    // A rejected start can still own native resources. Adopt only
                    // a receipt validated against this session and requested core.
                    if let Err(receipt_error) = self.finish_agent_activity(status, 0, role, conversation, true, arguments) {
                        uncertain = true;
                        log::warn!("Cannot reconcile failed agent capture: {receipt_error}");
                    }
                }
                Err(receipt_error) => {
                    uncertain = true;
                    log::warn!("Invalid failed agent capture receipt: {receipt_error}");
                }
            }
        }
        if let Some(watch) = role.and_then(|role| self.state.view.live_watches.get_mut(role)) {
            watch.cleanup_uncertain |= uncertain;
            if capture && !uncertain {
                watch.capture_error = Some(error.to_string());
            } else {
                watch.error = Some(error.to_string());
            }
        }
    }

    pub(super) fn fail_agent_activity_stop(&mut self, arguments: &Value, error: &Error) {
        if error.outcome == Outcome::NotSent {
            return;
        }
        let Some(id) = arguments["activity_id"].as_str() else {
            return;
        };
        let uncertain = error.outcome == Outcome::Unknown || error.code == "cleanup_incomplete";
        if !uncertain {
            return;
        }
        let previous = self
            .state
            .view
            .live_watches
            .iter()
            .find_map(|(role, watch)| {
                watch
                    .activity
                    .iter()
                    .chain(watch.hardware.iter())
                    .chain(watch.profile.iter())
                    .find(|status| status.activity_id == id)
                    .map(|status| (role.clone(), status.clone()))
            });
        if let Some((role, previous)) = previous {
            let failure = watches::capture_stop_failure(&previous, error);
            self.state.retain_capture_stop_failure(
                &failure.previous,
                failure.receipt.as_ref(),
                &failure.error,
            );
            if let Some(watch) = self.state.view.live_watches.get_mut(&role) {
                watch.cleanup_uncertain = true;
                watch.error = Some(error.to_string());
            }
        }
        if let Some(resource) = self.state.view.agent_resources.get_mut(id) {
            resource.state = "cleanup_pending".into();
        }
    }
    pub(super) fn remember_agent_resource(
        &mut self,
        id: &str,
        role: &m::config::CoreRole,
        kind: &str,
        state: &str,
        conversation: &str,
        created: bool,
    ) -> Result<()> {
        if id.is_empty() || id.len() > 256 {
            return Err(crate::agent_operations::error(
                "Invalid resource identity",
                Outcome::Unknown,
            ));
        }
        let session = self
            .state
            .model
            .connection()
            .ok_or_else(|| {
                crate::agent_operations::error(
                    "Resource arrived after disconnect",
                    Outcome::Unknown,
                )
            })?
            .session_id()
            .to_owned();
        let retained = !created || !self.state.view.control.owned_by(conversation);
        let ledger = &mut self.state.view.agent_resources;
        if ledger.len() >= 64 && !ledger.contains_key(id) {
            if let Some(old) = ledger
                .iter()
                .find(|(_, resource)| !resource.active())
                .map(|(id, _)| id.clone())
            {
                ledger.remove(&old);
            } else {
                if !created {
                    // Inventory reads remain useful at capacity. Existing shared
                    // owners still reconcile even when another ledger entry cannot fit.
                    return Ok(());
                }
                return Err(crate::agent_operations::error(
                    "Resource ledger is full; inspect and stop an existing activity",
                    Outcome::Unknown,
                ));
            }
        }
        let entry = ledger.entry(id.into()).or_insert_with(|| AgentResource {
            id: id.into(),
            session,
            role: role.clone(),
            kind: kind.into(),
            state: state.into(),
            created_by: None,
            retained,
        });
        entry.state = state.into();
        if created {
            entry.created_by = Some(conversation.into());
        }
        entry.retained |= retained;
        Ok(())
    }

    pub(super) fn finish_agent_activity(
        &mut self,
        mut status: r::ActivityStatus,
        mut order: u64,
        asked_role: Option<&m::config::CoreRole>,
        conversation: &str,
        created: bool,
        arguments: &Value,
    ) -> Result<()> {
        let connection = self.state.model.connection().ok_or_else(|| {
            crate::agent_operations::error("Activity arrived after disconnect", Outcome::Unknown)
        })?;
        let role = connection
            .cores()
            .iter()
            .find(|(_, core)| core.endpoint == status.core_id)
            .map(|(role, _)| role.clone())
            .ok_or_else(|| {
                crate::agent_operations::error("Activity belongs to another core", Outcome::Unknown)
            })?;
        if status.session_id != connection.session_id()
            || asked_role.is_some_and(|asked| asked != &role)
        {
            return Err(crate::agent_operations::error(
                "Activity belongs to another session or requested core",
                Outcome::Unknown,
            ));
        }
        if let Some((newer_order, newer)) = self
            .state
            .recent_activity_status(&status.activity_id, &status.session_id)
        {
            if newer_order > order {
                status = newer;
                order = newer_order;
            }
        }
        let context = self
            .symbol_context(&role)
            .map_err(|reason| crate::agent_operations::error(reason, Outcome::Unknown))?;
        self.state.reconcile_activity(order, &status);
        self.remember_agent_resource(
            &status.activity_id,
            &role,
            &status.kind,
            if status.cleanup_error.is_some() {
                "cleanup_pending"
            } else {
                &status.state
            },
            conversation,
            created,
        )?;
        self.state
            .retain_capture_status(order, &status, Some(&context));
        if !created {
            return Ok(());
        }

        // Reuse the same accepted-watch reducer as UI changes. Only the channel
        // this reply created changes; independent accepted captures stay intact.
        let previous = self
            .state
            .view
            .live_watches
            .entry(role.clone())
            .or_default();
        let mut update = watches::WatchUpdate {
            publish_capture: false,
            poll_stop: None,
            capture_stops: vec![],
            capture_stop_failures: vec![],
            capture_generation: None,
            channels: previous.channels.clone(),
            trace_settings: previous.trace_settings.clone(),
            sequence: self.state.sequence,
            intents: Some(previous.rows.iter().map(|row| row.intent.clone()).collect()),
            activity: previous.activity.clone(),
            hardware: previous.hardware.clone(),
            hardware_status_order: previous.hardware_status_order,
            profile: previous.profile.clone(),
            profile_status_order: previous.profile_status_order,
            capture_reason: previous.capture_reason.clone(),
            bindings: previous.hardware_bindings.clone(),
            hardware_samples: vec![],
            samples: vec![],
            error: None,
            // Replaced below when this reply starts a capture.
            capture_error: previous.capture_error.clone(),
            uncertain: false,
        };
        match status.kind.as_str() {
            "live_memory" => {
                let rows = update.intents.as_mut().unwrap();
                rows.retain(|row| row.source.hardware());
                rows.extend(self.agent_symbol_watches(&role, arguments));
                update.activity = Some(status);
            }
            "pc_profile" => {
                update.channels.mode = CaptureMode::Probe;
                update.channels.probe_interval_ms =
                    arguments["interval_ms"].as_u64().unwrap_or(100);
                update.channels.probe_burst_ms = arguments["burst_ms"].as_u64().unwrap_or(5) as u32;
                update.publish_capture = true;
                update.capture_error = None;
                update.profile = Some(status);
                update.profile_status_order = order;
            }
            "hardware_trace" | "itm_text" => {
                if let Some(trace) = &status.trace {
                    update.channels.mode = CaptureMode::OnChip;
                    update.channels.itm_ports = trace.itm_ports;
                    update.channels.pc_sample_cycles = trace.applied_pc_sample_cycles;
                    update.channels.exceptions = trace.exceptions;
                    update.channels.counters = trace.counters.clone();
                    update.trace_settings.cpu_hz = trace.cpu_hz;
                    update.trace_settings.trace_hz = trace.trace_hz.unwrap_or(trace.cpu_hz);
                    update.trace_settings.swo_hz = trace.applied_swo_hz;
                }
                // Raw addresses carry no ELF symbol identity. Their events still
                // enter the shared trace/event views; never invent symbol bindings.
                update.bindings.clear();
                update.publish_capture = true;
                update.capture_error = None;
                update.hardware = Some(status);
                update.hardware_status_order = order;
            }
            _ => return Ok(()), // Domain/recorder status is in the shared activity ledger.
        }
        self.finish_watches(role, context, update);
        Ok(())
    }

    fn agent_symbol_watches(
        &self,
        role: &m::config::CoreRole,
        arguments: &Value,
    ) -> Vec<SymbolWatch> {
        // Match human watch submission, including local overrides and the
        // current launch overlay rather than a previous session's model config.
        let config = match self.state.setup.effective_config() {
            Ok(config) => config,
            Err(error) => {
                log::warn!("Cannot resolve agent watch images: {error}");
                return vec![];
            }
        };
        let Some(core) = config.core(role) else {
            return vec![];
        };
        arguments["symbols"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| {
                let symbol: a::WatchSymbol = serde_json::from_value(value.clone()).ok()?;
                let image = match symbol.image_id.as_deref() {
                    Some(id) => core.images.iter().find(|image| image.id.0 == id)?,
                    None if core.images.len() == 1 => &core.images[0],
                    _ => return None,
                };
                Some(SymbolWatch {
                    rtos: None,
                    peripheral: None,
                    image: image.id.0.clone(),
                    name: symbol.name,
                    elf: self.state.setup.path(&image.elf),
                    scalar: symbol.r#type,
                    interval_ms: symbol
                        .interval_ms
                        .or_else(|| arguments["interval_ms"].as_u64())
                        .unwrap_or(100),
                    event_interval_ms: arguments["event_interval_ms"].as_u64().unwrap_or(50),
                    enabled: true,
                    source: if symbol.halted_only {
                        WatchSource::Halt
                    } else {
                        WatchSource::Poll
                    },
                    graph: true,
                })
            })
            .collect()
    }
}
