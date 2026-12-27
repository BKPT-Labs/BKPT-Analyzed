// SPDX-License-Identifier: GPL-3.0-or-later
//! Version-specific Toolkit configuration adapter. Architecture/backend restrictions
//! belong here, never in the reusable model or persisted configuration validator.
use crate::config::Setup;
use bkpt_client::protocol as p;
use serde::Deserialize;

fn core_name<'a>(setup: &'a Setup, endpoint: &'a str) -> &'a str {
    let mut matches = setup.local.cores.iter()
        .filter(|(_, binding)| binding.endpoint.as_deref() == Some(endpoint));
    match (matches.next(), matches.next()) {
        (Some((role, _)), None) => &role.0,
        _ => endpoint,
    }
}

fn brief(text: &str) -> String {
    let mut chars = text.chars();
    let mut result: String = chars.by_ref().take(256).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

pub(crate) fn open_error(error: bkpt_client::Error, setup: &Setup) -> String {
    if setup.uses_jlink_library() && error.message.contains("J-Link attach needs one unambiguous AHB-AP") {
        return format!("{error}. Check the SEGGER device, wiring and target power. Try a lower SWD speed in Probe > Advanced probe settings. If the target exposes multiple AHB-APs, use a probe that supports explicit access paths.");
    }
    if error.code != "reset_refused" {
        return connection_error(error);
    }
    let mut message = brief(&error.message);
    if let Some(details) = error.remote.as_ref().and_then(|e| e.details.as_ref()) {
        if details["session_retained"] == true {
            message.push_str(" Toolkit retained the debug session.");
        }
        if let Some(cores) = details.pointer("/session/cores").and_then(|v| v.as_array()) {
            for core in cores.iter().take(8) {
                if let (Some(id), Some(state)) = (core["core_id"].as_str(), core["state"].as_str()) {
                    message.push_str(&format!(" {} reported {}.", brief(core_name(setup, id)), brief(state).replace('-', " ")));
                }
            }
        }
    }
    crate::event_journal::bounded(message)
}

fn cleanup_details(setup: &Setup, cleanup: &p::results::SessionCleanup, message: &mut String) {
    for core in cleanup.cores.iter().filter(|c| c.error.is_some() ||
        (cleanup.simulator_terminated.is_none() && c.confirmed_after != Some(c.requested_after))).take(8) {
        let name = brief(core_name(setup, &core.core_id));
        let observed = brief(&core.observed_before).replace('-', " ");
        let requested = core.requested_after.as_str();
        message.push_str(&format!(" {name} was {observed} before disconnect."));
        match core.confirmed_after {
            Some(after) => message.push_str(&format!(" Requested {requested}, confirmed {}.", after.as_str())),
            None => message.push_str(&format!(" Requested {requested} could not be confirmed.")),
        }
        if let Some(error) = &core.error {
            message.push(' ');
            message.push_str(&brief(&error.message));
        }
    }
    for (source, error) in [("Debug server", &cleanup.native_error), ("Debug activity", &cleanup.activity_error)] {
        if let Some(error) = error {
            message.push_str(&format!(" {source}: {}", brief(&error.message)));
        }
    }
    if !cleanup.complete {
        for core in cleanup.cores.iter().filter(|c| c.error.is_none() && c.confirmed_after == Some(c.requested_after)).take(8) {
            message.push_str(&format!(" {} confirmed {}.", brief(core_name(setup, &core.core_id)), core.requested_after.as_str()));
        }
    }
}

pub(crate) fn cleanup_report(exit: crate::process::ProcessExit, setup: &Setup) -> crate::CleanupReport {
    let target_confirmed = exit.cleanup.as_ref().is_ok_and(|reply| match &reply.result {
        p::results::Cleanup::Session(c) => c.complete,
        p::results::Cleanup::None(c) => c.complete,
    });
    let confirmed = target_confirmed && exit.processes_released && exit.exit_code == Some(0) && !exit.forced;
    let mut message = match (confirmed, target_confirmed) {
        (true, _) => String::from("Toolkit cleanup confirmed"),
        (false, true) => String::from("Toolkit confirmed target cleanup, but debugger shutdown was incomplete."),
        (false, false) => String::from("Target cleanup was not confirmed."),
    };
    if !confirmed {
        message.push_str(if exit.processes_released { " Debugger processes were released." } else { " Debugger process release could not be confirmed." });
        if exit.forced {
            message.push_str(" Forced shutdown was necessary.");
        }
        match exit.exit_code {
            Some(0) => {}
            Some(code) => message.push_str(&format!(" Toolkit exited with code {code}.")),
            None => message.push_str(" Toolkit returned no exit code."),
        }
        let before = message.len();
        match &exit.cleanup {
            Ok(reply) => {
                if let p::results::Cleanup::Session(cleanup) = &reply.result {
                    if !cleanup.complete {
                        cleanup_details(setup, cleanup, &mut message);
                    }
                }
            }
            Err(error) => {
                if let Some(details) = error.remote.as_ref().and_then(|e| e.details.as_ref())
                    .filter(|_| error.code == "cleanup_incomplete") {
                    if let Ok(cleanup) = p::results::SessionCleanup::deserialize(details) {
                        cleanup_details(setup, &cleanup, &mut message);
                    }
                    if let Some(reason) = details.pointer("/instruction_trace_error/message").and_then(|v| v.as_str()) {
                        message.push_str(&format!(" Instruction trace: {}", brief(reason)));
                    }
                }
                if message.len() == before {
                    message.push(' ');
                    message.push_str(&brief(&error.message));
                }
            }
        }
        if message.len() == before && !exit.stderr_tail.trim().is_empty() {
            message.push(' ');
            message.push_str(&brief(exit.stderr_tail.trim()));
        }
    }
    crate::CleanupReport { confirmed, processes_released: exit.processes_released, forced: exit.forced,
        message: crate::event_journal::bounded(message) }
}

pub(crate) fn terminal_error(code: &str) -> bool {
    matches!(code, "target_lost" | "transport" | "closed" | "protocol")
}

pub(crate) fn connection_error(error: bkpt_client::Error) -> String {
    // Older native tools label every failed USB open as "busy". That does not
    // establish ownership, presence or driver readiness on any host platform.
    if error.message.contains("SEGGER J-Link library") || error.message.contains("J-Link library at ") {
        format!("{error}. Choose the installation containing {} in Setup > Tools > Debug & analysis > SEGGER J-Link installation.", Setup::JLINK_LIBRARY)
    } else if error.code == "tool_not_found" {
        format!("{}. In Setup > Tools, check GDB under Debug & analysis and Toolkit paths under BKPT Tools. Project paths override IDE defaults.", error.message)
    } else if error.message.contains("ST-Link present but busy (another debugger?)") {
        "The selected ST-Link could not be opened. Check its USB connection and driver, and whether another debugger owns it, then Connect again.".into()
    } else {
        error.to_string()
    }
}
impl Setup {
    // The driver's high default speed can fail the initial SWD access-port
    // check before the SDK connects. Never retry a connect behind the user.
    pub const JLINK_DEFAULT_KHZ: u32 = 2000;

    pub fn probe(&self) -> Result<p::ProbeConfig, String> {
        if let Some(reason) = self.jlink_probe_blocker() {
            return Err(reason.into());
        }
        self.probe_config(false)
    }

    pub(crate) fn scan_request(&self) -> Result<p::discovery::Scan, String> {
        if let Some(reason) = self.target_scan_unavailable() {
            return Err(reason.into());
        }
        Ok(p::discovery::Scan {
            probe: self.probe_config(true)?,
            tools: self.discovery_tools()?,
            elfs: vec![],
            trace_features: self.probe_support().map_or(!self.uses_jlink_library(), |probe| probe.trace_scan),
        })
    }

    fn probe_config(&self, scan: bool) -> Result<p::ProbeConfig, String> {
        let h = &self.local.hardware;
        if self.uses_simulator() {
            // No serial, adapter or speed: Toolkit starts the simulator from
            // the request's `simulator` block.
            return Ok(p::ProbeConfig {
                kind: p::ProbeKind::Simulator,
                serial: String::new(),
                location: None,
                interface: None,
                protocol: None,
                jtag_chain: None,
                device: None,
                jlink_dir: None,
                speed_khz: None,
                board: None,
            });
        }
        if h.serial.trim().is_empty() {
            return Err("Select a probe by serial in Setup".into());
        }
        // Compatibility is decided at the wire boundary, not when loading settings.
        // New backend identifiers survive round trips even with an older client.
        let probe = p::ProbeConfig {
            kind: serde_json::from_value(serde_json::Value::String(h.probe_kind.clone()))
                .map_err(|_| format!("This Toolkit client does not support probe backend '{}'; update Toolkit/client together", h.probe_kind))?,
            serial: h.serial.clone(),
            location: None,
            interface: None,
            protocol: None,
            jtag_chain: None,
            device: (self.uses_jlink_library() && !scan).then(|| h.device.trim().to_owned()),
            jlink_dir: self.uses_jlink_library().then(|| self.jlink_directory()).flatten(),
            speed_khz: h.speed_khz.or_else(|| self.uses_jlink_library().then_some(Self::JLINK_DEFAULT_KHZ)),
            board: (!h.board.is_empty()).then(|| h.board.clone()),
        };
        Ok(probe)
    }
    pub fn tools(&self) -> Result<p::Tools, String> {
        self.resolved_tools()
    }
    pub fn attach_config(&self) -> Result<p::DebugConfig, String> {
        self.open_config(crate::SessionMode::AttachHalted)
    }
    /// Breakpoints in a source edited since the build keep their built line
    /// numbers; Studio warns where the shown lines may differ.
    pub fn open_config(&self, mode: crate::SessionMode) -> Result<p::DebugConfig, String> {
        if let Some(reason) = self.jlink_endpoint_blocker(None) {
            return Err(reason.into());
        }
        let architecture = &self.local.hardware.architecture;
        let arch = if architecture.is_empty() {
            p::Arch::default()
        } else {
            serde_json::from_value(serde_json::Value::String(architecture.clone()))
                .map_err(|_| format!("This Toolkit client does not support architecture '{architecture}'; update Toolkit/client together"))?
        };
        let config = self.effective_config()?;
        for core in &config.cores {
            if core.images.iter().any(|image| image.elf.starts_with("bkpt-build:")) {
                return Err(format!("Build {} on this computer, or choose its local firmware files under Setup > Debug.", core.label));
            }
        }
        let cores = config
            .cores
            .iter()
            .map(|core| {
                let binding = self.local.cores.get(&core.role).ok_or_else(|| {
                    format!("Map {} to a discovered endpoint in Setup", core.label)
                })?;
                let endpoint = binding
                    .endpoint
                    .clone()
                    .ok_or("Core endpoint is not selected")?;
                let images = core
                    .images
                    .iter()
                    .map(|image| {
                        let elf = self.path(&image.elf);
                        if !elf.is_file() {
                            return Err(format!("ELF not found: {}", elf.display()));
                        }
                        Ok(p::images::ImageConfig {
                            id: image.id.0.clone(),
                            elf,
                            security: image
                                .extra
                                .get("security")
                                .cloned()
                                .map(serde_json::from_value)
                                .transpose()
                                .map_err(|e| format!("Invalid image security: {e}"))?
                                .unwrap_or_default(),
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(p::CoreConfig {
                    id: endpoint,
                    cpuid: binding.cpuid.unwrap_or(0),
                    elf: None,
                    images,
                    primary_image: Some(core.primary_image.0.clone()),
                    launch: if mode == crate::SessionMode::Start {
                        core.run_to
                            .as_ref()
                            .map(|run| p::LaunchPolicy::RunTo {
                                symbol: run.symbol.clone(),
                                image_id: Some(run.image_id.0.clone()),
                            })
                            .unwrap_or(p::LaunchPolicy::Reset)
                    } else {
                        p::LaunchPolicy::Reset
                    },
                    breakpoints: config
                        .breakpoints
                        .iter()
                        .flat_map(|point| {
                            point
                                .targets
                                .iter()
                                .filter(|target| target.core_role == core.role)
                                .map(|target| Ok(p::operations::Breakpoint {
                                    location: format!("{}:{}", self.breakpoint_path(target, &point.source)?.display(), point.line),
                                    image_id: Some(target.image_id.0.clone()),
                                    condition: point.conditions.get(&format!("{}/{}", target.core_role.0, target.image_id.0)).cloned(),
                                }))
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let value = p::DebugConfig {
            config_schema_version: 1,
            mode: if mode == crate::SessionMode::Start {
                p::AttachMode::Launch
            } else {
                p::AttachMode::Attach
            },
            on_attach: p::AttachState::Halt,
            after: if self.local.hardware.leave_halted {
                p::CloseState::Halt
            } else {
                p::CloseState::Run
            },
            mask_isr: p::MaskIsr::Auto,
            arch,
            probe: self.probe()?,
            simulator: self.simulator_config()?.map(Box::new),
            cores,
            tools: self.tools()?,
            port: 0,
            reset: None,
            debug_during_sleep: false,
            recording: self.record_sessions.then(|| p::SessionRecording { directory: self.root.join(".bkpt/sessions"), full_stack_frames: self.record_full_stack_frames,
                rtos_tasks: self.record_rtos_tasks, instruction_trace: self.record_instruction_trace, }),
        };
        p::Operation::parse(
            "session.open",
            &serde_json::to_value(&value).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Ok(value)
    }

    pub(crate) fn breakpoint_path(&self, target: &bkpt_debug_model::config::ImageTarget, source: &str) -> Result<std::path::PathBuf, String> {
        let original = self.path(source);
        match &self.launch_artifacts {
            Some(artifacts) => Ok(artifacts.source().compiled_path(target, &original)?.unwrap_or(original)),
            None => Ok(original),
        }
    }
}
