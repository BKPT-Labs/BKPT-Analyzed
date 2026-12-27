// SPDX-License-Identifier: GPL-3.0-or-later
//! Start, Attach and the Setup view share the same readiness checks.
//!
//! Explicit paths are checked asynchronously when configuration changes or the
//! user refreshes discovery. Rendering reads the cache; automatic tool lookup is
//! left to session start on the runtime worker.
use crate::{DebugEvent, DebugWorkspace, live_targets::TargetSection};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::config::{Setup, ToolkitLocation};
use bkpt_debug_runtime::Snapshot;
use gpui::{prelude::*, *};
use va_gpui_kit::theme::{sp, Palette};

pub(crate) struct Check {
    pub section: Option<TargetSection>,
    pub label: &'static str,
    /// A step the session start refuses to go without; the others inform.
    pub required: bool,
    pub done: bool,
    /// What is in place, or what exactly is missing.
    pub detail: String,
    pub paths: Option<String>,
    /// The next action when the step is not done.
    pub hint: &'static str,
}

#[derive(Default)]
pub(crate) struct FileReadiness {
    generation: u64,
    pub pending: bool,
    pub found: std::collections::BTreeMap<std::path::PathBuf, bool>,
    pub tools: Option<Result<bkpt_debug_runtime::toolchain::Tools, String>>,
    pub engine: Option<Result<std::path::PathBuf, String>>,
    pub images: Vec<std::path::PathBuf>,
    task: Option<Task<()>>,
}

// Only called on the background executor (or by focused unit tests).
pub(crate) fn inspect_files(setup: &Setup) -> std::collections::BTreeMap<std::path::PathBuf, bool> {
    let hardware = &setup.local.hardware;
    let mut paths = std::collections::BTreeSet::new();
    if let Some(path) = &setup.app_toolkit { paths.insert(path.clone()); }
    for simulator in &setup.app_simulators { paths.insert(simulator.executable.clone()); }
    for tool in [&hardware.engine, &hardware.gdb, &hardware.gdbserver, &hardware.probe_tool] {
        if tool.contains(['/', '\\']) {
            let path = setup.path(tool);
            if cfg!(windows) && path.extension().is_none() { paths.insert(path.with_extension("exe")); }
            paths.insert(path);
        }
    }
    if let Ok(config) = setup.effective_config() {
        for core in &config.cores {
            for image in &core.images { paths.insert(setup.path(&image.elf)); }
        }
    }
    paths.into_iter().map(|path| { let found = path.is_file(); (path, found) }).collect()
}

impl DebugWorkspace {
    fn sync_toolkit_status(
        &mut self,
        toolkit: Result<ToolkitLocation, String>,
        cx: &mut Context<Self>,
    ) {
        let engine = toolkit.as_ref().map(|location| location.path.clone()).map_err(Clone::clone);
        self.live.file_readiness.engine = Some(engine.clone());
        if let Some(view) = &self.app_settings {
            view.update(cx, |view, cx| view.set_toolkit(toolkit, cx));
        }
        if let Some(view) = &self.simulators_view {
            view.update(cx, |view, cx| view.set_toolkit(Some(engine), cx));
        }
    }

    pub(crate) fn refresh_readiness(&mut self, cx: &mut Context<Self>) {
        let setup = self.next_launch_setup().ok();
        self.live.preview_launch = self.live.next_launch.as_ref().and(setup.clone());
        self.sync_build_preview(cx);
        let setup = setup.or_else(|| self.live.setup.clone());
        let settings = self.app_settings.as_ref().map(|view| &view.read(cx).saved);
        let selected = settings.and_then(|settings| settings.toolkit_path.clone());
        let files = &mut self.live.file_readiness;
        files.generation += 1;
        files.task.take();
        files.found.clear();
        files.tools = None;
        files.engine = None;
        files.images.clear();
        files.pending = setup.is_some();
        if setup.is_none() && self.app_settings.is_none() {
            return;
        }
        let generation = files.generation;
        files.task = Some(cx.spawn(async move |this, cx| {
            // Publish tool discovery before scanning the project for firmware.
            // Even an empty window or an invalid debug setup can check the installation.
            let (setup, toolkit) = cx.background_spawn(async move {
                let toolkit = match &setup {
                    Some(setup) => setup.toolkit_location(),
                    None => ToolkitLocation::without_project(selected.as_deref()),
                };
                (setup, toolkit)
            }).await;
            let Ok(true) = this.update(cx, |this, cx| {
                if this.live.file_readiness.generation != generation { return false; }
                this.sync_toolkit_status(toolkit, cx);
                cx.notify();
                true
            }) else { return };
            let Some(setup) = setup else { return };
            let (found, tools, images) = cx.background_spawn(async move {
                (inspect_files(&setup), setup.tools(), bkpt_debug_runtime::config::discover_images(&setup.root))
            }).await;
            if let Err(error) = this.update(cx, |this, cx| {
                if this.live.file_readiness.generation != generation { return; }
                this.live.file_readiness.found = found;
                this.live.file_readiness.tools = Some(tools);
                this.live.file_readiness.images = images;
                this.live.file_readiness.pending = false;
                cx.notify();
            }) { log::debug!("Readiness owner closed: {error}"); }
        }));
    }
}

fn check(section: TargetSection, label: &'static str, done: bool, detail: impl Into<String>, hint: &'static str) -> Check {
    let required = matches!(section, TargetSection::Toolkit | TargetSection::Tools | TargetSection::Firmware | TargetSection::Cores);
    Check { section: Some(section), label, required, done, detail: detail.into(), paths: None, hint }
}

pub(crate) fn for_section(checks: &[Check], section: TargetSection) -> Option<&Check> {
    checks.iter().find(|check| check.section == Some(section))
}

/// The checklist for `setup`, in the order a user works through it. `single_core`
/// narrows the core steps to the session's chosen core.
pub(crate) fn checks(setup: &Setup, snapshot: &Snapshot, single_core: Option<&CoreRole>, files: &FileReadiness) -> Vec<Check> {
    if files.pending {
        return vec![Check { section: None, label: "Configured files", required: true, done: false, detail: "Checking Toolkit and ELF paths…".into(), paths: None, hint: "File checks run in the background" }];
    }
    let exists = |path: &std::path::Path| files.found.get(path).copied().unwrap_or(false);
    let h = &setup.local.hardware;
    let config = match setup.effective_config() {
        Ok(config) => config,
        Err(error) => return vec![check(TargetSection::Firmware, "Firmware image", false, error, "Match the build cores and images in Target setup")],
    };
    let cores: Vec<_> = config
        .cores
        .iter()
        .filter(|c| single_core.is_none_or(|r| r == &c.role))
        .collect();
    let mut out = Vec::with_capacity(6);

    // Explicit paths use the last asynchronous check. Bare names are resolved by
    // the runtime when starting; rendering never probes the filesystem.
    let explicit = |value: &str| -> Option<(std::path::PathBuf, bool)> {
        value.contains(['/', '\\']).then(|| {
            let path = setup.path(value);
            // The session start accepts an extensionless name for a Windows .exe.
            let found = exists(&path)
                || (cfg!(windows) && path.extension().is_none() && exists(&path.with_extension("exe")));
            (path, found)
        })
    };
    out.push(match (&setup.app_toolkit, h.engine.as_str()) {
        (Some(path), _) => check(TargetSection::Toolkit, "Toolkit", exists(path), path.display().to_string(), "Check discovery in Setup > Tools > BKPT Tools"),
        (None, value) if !value.is_empty() => match explicit(value) {
            Some((path, found)) => check(TargetSection::Toolkit, "Toolkit", found, path.display().to_string(), "Check discovery in Setup > Tools > BKPT Tools"),
            None => check(TargetSection::Toolkit, "Toolkit", true, format!("{value} (found on PATH when the session starts)"), ""),
        },
        _ => check(TargetSection::Toolkit, "Toolkit", true, "Found automatically when the session starts (beside the app or on PATH)", ""),
    });
    if let Some(engine) = &files.engine {
        out[0] = match engine {
            Ok(path) => {
                let mut row = check(TargetSection::Toolkit, "Toolkit", true, path.file_name().unwrap_or_default().to_string_lossy(), "");
                row.paths = Some(path.display().to_string());
                row
            },
            Err(error) => check(TargetSection::Toolkit, "Toolkit", false, error, "Install the Toolkit component or review paths in Setup > Tools > BKPT Tools"),
        };
    }

    let detected = snapshot.probes.iter().any(|p| p.kind == h.probe_kind && p.serial == h.serial);
    if setup.uses_simulator() {
        out.extend(simulator_checks(setup, &exists));
    } else {
        // A probe target does not use them, so registered simulators only
        // inform: a check mark when every executable is present; with none
        // registered the step shows a dash.
        if !setup.app_simulators.is_empty() {
            let missing: Vec<_> = setup.app_simulators.iter()
                .filter(|simulator| !exists(&simulator.executable))
                .map(|simulator| simulator.label.as_str())
                .collect();
            out.push(if missing.is_empty() {
                let names: Vec<_> = setup.app_simulators.iter().map(|simulator| simulator.label.as_str()).collect();
                check(TargetSection::Simulators, "Simulator", true, format!("Registered: {}", names.join(", ")), "")
            } else {
                check(TargetSection::Simulators, "Simulator", false, format!("Executable missing: {}", missing.join(", ")), "Edit the simulator in Tools > Simulators and fix its executable path")
            });
        }
        let mut probe = if h.serial.trim().is_empty() {
            let detail = if snapshot.probes.is_empty() {
                "No probe chosen; none detected yet".to_owned()
            } else {
                format!("No probe chosen; {} detected", snapshot.probes.len())
            };
            check(TargetSection::Probe, "Probe", false, detail, "Refresh probes, then pick one from the list")
        } else if let Some(reason) = setup.jlink_probe_blocker() {
            check(TargetSection::Probe, "Probe", false, reason, reason)
        } else {
            let state = if detected {
                ""
            } else if snapshot.probes.is_empty() {
                " (not checked yet)"
            } else {
                " (not detected now)"
            };
            check(TargetSection::Probe, "Probe", true, format!("{} · {}{state}", h.probe_kind, h.serial), "")
        };
        probe.required = setup.uses_jlink_library();
        out.push(probe);
    }

    let tool = |label: &str, value: &str| -> (String, bool) {
        if value.is_empty() {
            return (format!("{label} automatic"), true);
        }
        match explicit(value) {
            Some((path, found)) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| value.to_owned());
                (format!("{label} {name}{}", if found { "" } else { " (missing)" }), found)
            }
            None => (format!("{label} {value}"), true),
        }
    };
    let simulator = setup.uses_simulator();
    let (gdb, gdb_ok) = tool("gdb", &h.gdb);
    let (server, server_ok) = tool("server", &h.gdbserver);
    let (probe, probe_ok) = tool("probe tool", &h.probe_tool);
    out.push(if simulator {
        check(TargetSection::Tools, "Debug tools", gdb_ok, format!("{gdb} · the simulator is the debug server and probe"), "Choose the GDB path in Setup > Tools")
    } else {
        check(
            TargetSection::Tools, "Debug tools",
            gdb_ok && server_ok && probe_ok,
            format!("{gdb} · {server} · {probe}"),
            "Choose the tool paths in Setup > Tools",
        )
    });
    if let Some(tools) = &files.tools {
        let resolved = match tools {
            Ok(tools) => {
                let needed: Vec<(&str, &Option<std::path::PathBuf>)> = if simulator {
                    vec![("GDB", &tools.gdb)]
                } else {
                    vec![("GDB", &tools.gdb), ("debug server", &tools.gdbserver), ("probe tool", &tools.probe)]
                };
                let missing: Vec<_> = needed.into_iter().filter_map(|(name, path)| path.is_none().then_some(name)).collect();
                if missing.is_empty() {
                    let details = [("GDB", &tools.gdb), ("Server", &tools.gdbserver), ("Probe", &tools.probe)]
                        .into_iter().filter_map(|(label, path)| path.as_ref().map(|path| format!("{label}: {}", path.display())))
                        .collect::<Vec<_>>().join(" · ");
                    let names = [&tools.gdb, &tools.gdbserver, &tools.probe].into_iter().flatten()
                        .filter_map(|path| path.file_name()).map(|name| name.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" · ");
                    let mut row = check(TargetSection::Tools, "Debug tools", true, names, "");
                    row.paths = Some(details);
                    row
                } else {
                    check(TargetSection::Tools, "Debug tools", false, format!("Not found: {}", missing.join(", ")), "External tools are in Setup > Tools. Check GDB in Debug & analysis or Toolkit paths in BKPT Tools.")
                }
            }
            Err(error) => check(TargetSection::Tools, "Debug tools", false, error, "External tools for debugging are in Setup > Tools > Debug & analysis"),
        };
        if let Some(existing) = out.iter_mut().find(|check| check.section == Some(TargetSection::Tools)) { *existing = resolved; }
    }

    let mut missing = Vec::new();
    let mut found = 0usize;
    for core in &cores {
        for image in &core.images {
            let path = &image.elf;
            if path.starts_with("bkpt-build:") {
                missing.push(format!("{} · {}: build or choose firmware on this computer", core.label, image.extra.get("label").and_then(serde_json::Value::as_str).unwrap_or(&image.id.0)));
            } else if exists(&setup.path(path)) {
                found += 1;
            } else {
                missing.push(format!("{} ({path})", image.id.0));
            }
        }
    }
    out.push(if snapshot.recorded_mode {
        // The files of a recording are not the ones that this list has looked for.
        check(TargetSection::Firmware, "Firmware image", true, "From the recording", "")
    } else if !missing.is_empty() {
        check(
            TargetSection::Firmware, "Firmware image",
            false,
            format!("Missing: {}", missing.join(", ")),
            "Run a build task or choose an ELF in CPUs & firmware.",
        )
    } else if found > 0 {
        check(TargetSection::Firmware, "Firmware image", true, format!("{found} ELF file(s) found"), "")
    } else {
        check(TargetSection::Firmware, "Firmware image", false, "No image configured", "Add cores and firmware images under Edit firmware & peripherals")
    });

    let candidates: Vec<_> = snapshot
        .scan
        .as_ref()
        .map(|s| s.attach_candidates.iter().filter(|c| c.available).collect())
        .unwrap_or_default();
    let connected: Vec<_> = snapshot.connection.as_ref().into_iter().flat_map(|connection| connection.cores().values())
        .filter(|core| single_core.is_none_or(|role| role == &core.role)).collect();
    out.push(if !connected.is_empty() {
        check(TargetSection::Discovery, "Target discovered", true, connected.iter().map(|core| setup.session.core(&core.role).map(|configured| configured.label.clone()).unwrap_or_else(|| core.role.0.clone())).collect::<Vec<_>>().join(", "), "")
    } else if setup.uses_simulator() {
        check(TargetSection::Discovery, "Target discovered", false, "No scan needed: the simulator starts with the session", "Use Start or Attach")
    } else if !setup.scans_target() {
        check(TargetSection::Discovery, "Target discovered", false, "No separate scan required", "Use Attach or Start to read the target information")
    } else if setup.uses_jlink_library() {
        let inventory = snapshot.scan.as_ref().filter(|scan| {
            scan.probe.kind == "jlink" && scan.probe.serial == setup.local.hardware.serial
        });
        check(TargetSection::Discovery, "Target discovered", inventory.is_some(),
            inventory.map_or_else(|| "Optional for J-Link".to_owned(), |scan|
                format!("{} ROM table{} · {} component{}", scan.topology.tables.len(),
                    if scan.topology.tables.len() == 1 { "" } else { "s" }, scan.topology.components.len(),
                    if scan.topology.components.len() == 1 { "" } else { "s" })),
            "SEGGER selects the debug CPU during Attach or Start")
    } else if candidates.is_empty() {
        let detail = if snapshot.scan.is_some() {
            "The scan found no attachable core"
        } else {
            "The target has not been scanned yet"
        };
        check(TargetSection::Discovery, "Target discovered", false, detail, "Connect & discover reads the target over the probe")
    } else {
        let mut detail = candidates
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        if snapshot.scan_restored { detail = format!("Saved discovery · {detail}"); }
        check(TargetSection::Discovery, "Target discovered", true, detail, "")
    });

    let endpoint = |role: &CoreRole| {
        if setup.uses_jlink_library() {
            return setup.jlink_endpoint_blocker(single_core).is_none().then(|| "default".to_owned());
        }
        if cores.len() == 1 && !setup.scans_target()
            && setup.local.cores.get(role).and_then(|binding| binding.endpoint.as_ref()).is_none() {
            return Some("default".to_owned());
        }
        let binding = setup.local.cores.get(role)?;
        let endpoint = binding.endpoint.as_deref()?;
        if setup.scans_target() {
            if let Some(scan) = &snapshot.scan {
                let resolved = bkpt_debug_runtime::discovery::scan_core(scan, endpoint, binding.cpuid)?;
                if !scan.attach_candidates.iter().any(|candidate| candidate.core_id == resolved && candidate.available) {
                    return None;
                }
            }
        }
        Some(endpoint.to_owned())
    };
    let unmapped: Vec<_> = cores
        .iter()
        .filter(|c| endpoint(&c.role).is_none())
        .map(|c| c.label.clone())
        .collect();
    out.push(if cores.is_empty() {
        check(TargetSection::Cores, "CPU selection", false, "The project has no core", "Add firmware under CPUs & firmware")
    } else if let Some(reason) = setup.jlink_endpoint_blocker(single_core) {
        check(TargetSection::Cores, "CPU selection", false, reason, reason)
    } else if unmapped.is_empty() {
        let detail = cores
            .iter()
            .map(|c| format!("{} → {}", c.label, endpoint(&c.role).unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(", ");
        check(TargetSection::Cores, "CPU selection", true, detail, "")
    } else {
        check(
            TargetSection::Cores, "CPU selection",
            false,
            format!("CPU not selected: {}", unmapped.join(", ")),
            "Choose which CPU runs each firmware under CPUs & firmware",
        )
    });
    out
}

/// The Probe row of a simulated target: the registration must exist, its
/// executable must be where the registration says, and the project must have
/// chosen the MCU model the simulator runs.
/// A simulated target needs a registration on this computer whose executable
/// exists (the Simulators step) and an MCU model (the Probe step). Unlike a probe,
/// which the session start reports when missing, neither has a fallback, so both
/// block Start.
fn simulator_checks(setup: &Setup, exists: &dyn Fn(&std::path::Path) -> bool) -> Vec<Check> {
    let mut rows = if setup.local.hardware.simulator.trim().is_empty() {
        vec![check(TargetSection::Probe, "Simulator", false, "No simulator chosen", "Choose a registered simulator from Connection")]
    } else {
        let registration = match setup.simulator_instance() {
            Err(error) => check(TargetSection::Simulators, "Simulator", false, error, "Register the simulator in Tools > Simulators, then choose it as the target"),
            Ok(instance) if !exists(&instance.executable) => check(
                TargetSection::Simulators, "Simulator", false,
                format!("{} · {} (missing)", instance.label, instance.executable.display()),
                "Edit the simulator in Tools > Simulators and fix its executable path",
            ),
            Ok(instance) => check(TargetSection::Simulators, "Simulator", true, format!("{} · {}", instance.label, instance.executable.display()), ""),
        };
        let label = setup.simulator_label();
        let model = match setup.simulator_mcu() {
            None => check(TargetSection::Probe, "Simulated MCU", false, format!("{label} · no MCU chosen"), "Check the simulator and choose the MCU model under Simulator"),
            Some(mcu) => check(TargetSection::Probe, "Simulated MCU", true, format!("{label} · {mcu}"), ""),
        };
        vec![registration, model]
    };
    for row in &mut rows {
        row.required = true;
    }
    rows
}

/// What an agent does about a missing Setup step: a `bkpt_setup` operation
/// when one covers it, otherwise what to ask the engineer.
/// Never suggest connecting a probe that cannot perform a read-only scan.
pub(crate) fn agent_next_step(section: Option<TargetSection>, simulated: bool, no_scan: bool) -> &'static str {
    match section {
        None => "File checks are still running; run status again",
        Some(TargetSection::Toolkit) => "Ask the engineer to install the BKPT Toolkit component (Setup > Tools > BKPT Tools); the agent cannot install it",
        Some(TargetSection::Tools) => "Ask the engineer to set the debug tools in Setup > Tools > Debug & analysis",
        Some(TargetSection::Simulators) => "Ask the engineer to fix the simulator registration in Setup > Tools > Simulators",
        Some(TargetSection::Probe) if simulated => "The project targets a simulator. To use hardware, run bkpt_setup select_probe with probe_kind",
        Some(TargetSection::Probe) => "Run bkpt_setup probes, then bkpt_setup select_probe",
        Some(TargetSection::Firmware) => "Run bkpt_setup build for missing build outputs. For a missing file, ask the engineer to choose an ELF. Use follow_build only when asked to restore the build output.",
        Some(TargetSection::Discovery) if simulated || no_scan => "",
        Some(TargetSection::Discovery) => "Run bkpt_setup scan to read the target's CPUs over the selected probe",
        Some(TargetSection::Cores) if simulated || no_scan => "Ask the engineer to choose the core this session debugs in Setup > CPUs & firmware",
        Some(TargetSection::Cores) => "Run bkpt_setup scan; it assigns a single-CPU target. With several CPUs, ask the engineer to choose the CPU for each firmware in Setup > CPUs & firmware",
        Some(TargetSection::Recorder) => "",
    }
}

pub(crate) fn first_missing(checks: &[Check]) -> Option<&Check> {
    blocker(checks)
}

/// The first required step still missing: what keeps Start and Attach disabled.
pub(crate) fn blocker(checks: &[Check]) -> Option<&Check> {
    checks.iter().find(|c| c.required && !c.done)
}

pub(crate) fn ready(checks: &[Check]) -> bool {
    blocker(checks).is_none()
}

/// Optional checks do not block a section.
fn section_complete(section: TargetSection, checks: &[Check], simulated: bool, no_scan: bool) -> bool {
    use TargetSection::*;
    match section {
        Recorder => true,
        Simulators if !simulated => true,
        Discovery if simulated || no_scan => true,
        _ => {
            let mut related = checks.iter().filter(|check| check.section.is_some_and(|item| item.visible() == section)).peekable();
            related.peek().is_some() && related.all(|check| check.done)
        }
    }
}

impl DebugWorkspace {
    pub(crate) fn readiness_list(&self, checks: &[Check], selected: crate::live_targets::TargetSection, p: &Palette, cx: &mut Context<Self>) -> Div {
        use crate::live_targets::TargetSection;
        let missing = first_missing(checks);
        let mut list = div().flex().flex_col().flex_shrink_0().gap(sp(6.)).p(sp(6.));
        if self.live.file_readiness.pending {
            list = list.child(div().text_color(p.text_dim).child("Checking files…"));
        } else if let Some(check) = missing {
            let mut warning = div().flex().flex_wrap().items_center().gap(sp(6.)).p(sp(8.))
                .bg(p.warn_soft).text_color(p.warn)
                .child(div().flex_1().min_w(sp(140.)).child(check.detail.clone()));
            let fix = match check.section {
                Some(TargetSection::Tools) if self.live.file_readiness.tools.as_ref()
                    .and_then(|result| result.as_ref().ok())
                    .is_some_and(|tools| tools.gdb.is_some() && (tools.probe.is_none() || tools.gdbserver.is_none())) =>
                    Some((crate::workspace::ToolSection::Bkpt, "Toolkit paths…")),
                Some(TargetSection::Tools) if matches!(&self.live.file_readiness.tools, Some(Ok(tools)) if tools.gdb.is_none()) => {
                    let label = match self.live.setup.as_ref().map(Setup::target_architecture) {
                        Some("riscv") => "Set RISC-V GDB…",
                        Some("cortex-m") => "Set Arm GDB…",
                        _ => "Debugger paths…",
                    };
                    Some((crate::workspace::ToolSection::Debug, label))
                }
                Some(TargetSection::Tools) => Some((crate::workspace::ToolSection::Debug, "Debugger paths…")),
                Some(TargetSection::Toolkit) => Some((crate::workspace::ToolSection::Bkpt, "Toolkit paths…")),
                Some(TargetSection::Simulators) => Some((crate::workspace::ToolSection::Simulators, "Edit simulator…")),
                _ => None,
            };
            if let Some((section, label)) = fix {
                warning = warning.child(crate::workspace::button("fix-missing-tool", label, p)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if section == crate::workspace::ToolSection::Simulators {
                            this.open_simulators(cx);
                        } else {
                            this.open_tool_section(section, cx);
                        }
                    })));
            } else if !check.hint.is_empty() {
                warning = warning.child(div().text_color(p.text_dim).child(check.hint));
            }
            list = list.child(warning);
        }
        let simulated = self.live.setup.as_ref().is_some_and(Setup::uses_simulator);
        let mut tabs = div().flex().flex_wrap().gap(sp(4.));
        for section in TargetSection::ALL {
            if matches!(section, TargetSection::Simulators | TargetSection::Tools) { continue; }
            if simulated && section == TargetSection::Discovery { continue; }
            let attention = missing.is_some_and(|check| check.section.is_some_and(|step| step.visible() == section))
                && !section_complete(section, checks, simulated, self.live.setup.as_ref().is_some_and(|setup| setup.target_scan_unavailable().is_some()));
            let selector = format!("target-section-{}", section.id());
            let label = match section {
                TargetSection::Probe if simulated => "Simulator",
                TargetSection::Discovery => "Target",
                TargetSection::Recorder => "Recording",
                _ => section.label(),
            };
            tabs = tabs.child(div().id(SharedString::from(selector.clone())).debug_selector(move || selector.clone())
                .px(sp(8.)).py(sp(5.)).rounded(sp(3.)).cursor_pointer()
                .when(selected == section, |tab| tab.bg(p.accent_soft))
                .when(attention, |tab| tab.text_color(p.warn))
                .hover(|style| style.bg(p.surface_hover)).child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.live.target_section = Some(section);
                    cx.notify();
                })));
        }
        list.child(tabs)
    }

    /// Whether debug sessions drain the firmware's ViewAlyzer recorder ring.
    pub fn recorder_enabled(&self) -> bool {
        self.live.setup.as_ref().is_none_or(Setup::recorder_enabled)
    }

    /// Persist the recorder switch in the project's session settings.
    pub fn set_recorder_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.recordings.active() { return; }
        if self.live.saving {
            return;
        }
        let Some(setup) = self.live.setup.as_mut() else {
            return;
        };
        if setup.recorder_enabled() == enabled {
            return;
        }
        setup.set_recorder_enabled(enabled);
        let setup = setup.clone();
        self.live.saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
    }

    /// Files can change without any change to the project settings.
    pub fn refresh_agent_files(&self, cx: &mut Context<Self>) -> Task<()> {
        let generation = self.live.file_readiness.generation;
        let setup = self.discovery_setup();
        cx.spawn(async move |this, cx| {
            let Some(setup) = setup else { return };
            let found = cx.background_spawn(async move { inspect_files(&setup) }).await;
            let _ = this.update(cx, |view, cx| {
                let files = &mut view.live.file_readiness;
                if files.generation == generation && files.found != found {
                    files.found = found;
                    cx.notify();
                }
            });
        })
    }

    /// Setup's checklist, the flash command and the prepared build, each with
    /// the agent's next step in place of the view's button hint.
    pub fn agent_setup_status(&self) -> serde_json::Value {
        let Some(setup) = &self.live.setup else {
            return serde_json::json!({"ready_to_debug": false, "ready_to_flash": false,
                "next": "Open Setup for this project folder in Studio"});
        };
        let simulated = setup.uses_simulator();
        let no_scan = setup.uses_jlink_library() || setup.target_scan_unavailable().is_some();
        let draft = setup.has_draft_firmware();
        let mut firmware = Vec::new();
        let projected = self.next_launch_setup().and_then(|next| {
            // A flash command can reference images outside the selected debug core.
            if !draft {
                for core in &next.effective_config()?.cores {
                    for image in &core.images {
                        let built = bkpt_debug_runtime::launch::follows_build(image)
                            || next.launch_artifacts.as_ref()
                                .map(|artifacts| artifacts.selected_image(&core.role, image))
                                .transpose()?.flatten().is_some();
                        let path = (!image.elf.is_empty() && !image.elf.starts_with("bkpt-build:"))
                            .then(|| next.path(&image.elf));
                        firmware.push(serde_json::json!({
                            "core_role": core.role.0, "image_id": image.id.0,
                            "source": if built { "build" } else { "file" },
                            "path": path, "security": image.extra.get("security"),
                        }));
                    }
                }
            }
            next.for_core(self.live.single_core.as_ref())
        });
        let checks = checks(projected.as_ref().unwrap_or(setup), &self.live.snapshot, self.live.single_core.as_ref(), &self.live.file_readiness);
        let attached = self.attached_serials(&setup.local.hardware.probe_kind).len();
        let missing = |section| for_section(&checks, section).is_some_and(|check| !check.done);
        // A restored scan with no available CPUs can be refreshed. Once a live
        // scan returns, unresolved roles need the engineer's input.
        let snapshot = &self.live.snapshot;
        let scanned = snapshot.connection.is_some() || (snapshot.scan.is_some()
            && !(snapshot.scan_restored && missing(TargetSection::Discovery)));
        let needs_probe = !simulated && setup.local.hardware.serial.trim().is_empty();
        let next_debug_operation = if simulated || draft || projected.is_err() || self.live.file_readiness.pending {
            None
        } else if needs_probe {
            Some("probes")
        } else if !no_scan && !scanned && missing(TargetSection::Cores) {
            Some("scan")
        } else {
            None
        };
        let items: Vec<_> = checks.iter().map(|check| {
            let next = match check.section {
                _ if check.done => "",
                Some(TargetSection::Probe) if simulated => "Choose the simulator and MCU under Setup > Debug > Simulator",
                Some(TargetSection::Probe) if !needs_probe && setup.uses_jlink_library() && setup.local.hardware.device.trim().is_empty() =>
                    "Ask for the exact SEGGER device name and use bkpt_setup select_probe with that device and the selected serial",
                Some(TargetSection::Probe) if !needs_probe && setup.uses_jlink_library() => check.hint,
                Some(TargetSection::Cores) if setup.uses_jlink_library() => check.hint,
                Some(TargetSection::Simulators) if !simulated => "",
                Some(TargetSection::Discovery) if !missing(TargetSection::Cores) => "",
                Some(TargetSection::Discovery) if !no_scan && scanned =>
                    "Check the Device Scan result in Setup > Debug > Target before retrying",
                Some(TargetSection::Cores) if !no_scan && scanned =>
                    "Ask the engineer to choose the CPU for each firmware in Setup > Debug > CPUs & firmware",
                section => agent_next_step(section, simulated, no_scan),
            };
            let mut item = serde_json::json!({
                "item": check.label, "ready": check.done,
                "required_for_debug": check.required || check.section == Some(TargetSection::Probe),
                "detail": check.detail,
                "next": next,
            });
            if check.section == Some(TargetSection::Probe) && !simulated {
                item["attached_of_this_kind"] = attached.into();
                item["probe_kind"] = setup.local.hardware.probe_kind.clone().into();
                item["device"] = setup.local.hardware.device.clone().into();
            }
            item
        }).collect();
        let flash = self.agent_flash_status();
        let prepared = self.live.next_launch.as_ref().map(|build| {
            build.source().images().iter().map(|image| serde_json::json!({
                "core_role": image.target.core_role.0, "image_id": image.target.image_id.0,
                "path": image.source_path,
            })).collect::<Vec<_>>()
        });
        let mapping = (draft && setup.effective_config().is_ok()).then(|| {
            self.live.next_launch.as_ref().map(|build| build.follow_guidance(setup))
                .unwrap_or_else(|| "Run bkpt_setup build for the configured project, or choose an ELF in Setup > Debug > CPUs & firmware.".into())
        }).map(serde_json::Value::from);
        let next = mapping.or_else(|| projected.as_ref().err().map(|error|
            serde_json::Value::from(format!("Ask the engineer to fix the debug configuration in Setup: {error}"))))
            .or_else(|| items
                .iter()
                .find(|item| item["next"].as_str().is_some_and(|next| !next.is_empty()))
                .map(|item| item["next"].clone()))
            .unwrap_or_else(|| if flash["ready"] == true || simulated {
                "Setup complete".into()
            } else {
                flash["next"].clone()
            });
        serde_json::json!({
            "next": next,
            "next_debug_operation": next_debug_operation,
            "ready_to_debug": !needs_probe && !draft && !self.live.file_readiness.pending && projected.is_ok() && ready(&checks),
            "ready_to_flash": flash["ready"] == true,
            "checks_pending": self.live.file_readiness.pending,
            "items": items,
            "flash": flash,
            "firmware": firmware,
            "prepared_build": prepared,
            "firmware_selection_required": draft,
        })
    }

    /// The checklist as JSON, for automation.
    pub fn readiness_json(&self) -> serde_json::Value {
        let Some(setup) = &self.live.setup else {
            return serde_json::Value::Null;
        };
        let next = self.next_launch_setup();
        let checks = checks(next.as_ref().unwrap_or(setup), &self.live.snapshot, self.live.single_core.as_ref(), &self.live.file_readiness);
        serde_json::json!(checks
            .iter()
            .map(|c| serde_json::json!({"label": c.label, "done": c.done, "detail": c.detail, "hint": c.hint}))
            .collect::<Vec<_>>())
    }
}

#[cfg(test)]
mod tests {
    // Named imports: a glob would bring gpui's `test` attribute along and shadow `#[test]`.
    use super::{blocker, first_missing, ready, Check, Setup, Snapshot};

    fn checks(setup: &Setup, snapshot: &Snapshot, role: Option<&bkpt_debug_model::config::CoreRole>) -> Vec<Check> {
        let files = super::FileReadiness { found: super::inspect_files(setup), ..Default::default() };
        super::checks(setup, snapshot, role, &files)
    }

    fn find<'a>(checks: &'a [Check], label: &str) -> &'a Check {
        checks.iter().find(|c| c.label == label).expect(label)
    }

    #[test]
    fn risc_discovery_is_optional_until_attach_and_connected_cores_are_discovered() {
        use bkpt_debug_model::{CoreState, DebugSession, RunState};
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.architecture = "riscv".into();
        let mut snapshot = Snapshot::default();
        let before = checks(&setup, &snapshot, None);
        let discovery = find(&before, "Target discovered");
        assert!(!discovery.required && !discovery.done);
        assert!(discovery.hint.contains("Use Attach or Start"));
        assert_eq!(first_missing(&before).map(|check| check.label), Some("Firmware image"));
        let mut model = DebugSession::new(setup.session.clone()).unwrap();
        model.connect("risc-session".into(), 0, vec![CoreState {
            role: "application".into(), endpoint: "hart0".into(), state: RunState::Halted,
            state_revision: 1, stop_id: 1, source_revision: 1,
            artifacts: [("app".into(), "test-build".into())].into(), capabilities: Default::default(),
        }]).unwrap();
        snapshot.connection = model.connection().cloned();
        let after = checks(&setup, &snapshot, None);
        assert!(find(&after, "Target discovered").done);
        assert_eq!(find(&after, "Target discovered").detail, setup.session.cores[0].label);
        assert!(!find(&after, "Firmware image").done);
        assert!(blocker(&after).is_some(), "a connection does not satisfy unrelated configuration requirements");
    }

    #[test]
    fn automatic_tools_are_ready_only_after_resolution_succeeds() {
        let setup = Setup::draft(std::env::temp_dir());
        let snapshot = Snapshot::default();
        let mut files = super::FileReadiness {
            tools: Some(Ok(bkpt_debug_runtime::toolchain::Tools { gdb: None, gdbserver: None, probe: None })),
            engine: Some(Err("Toolkit not installed".into())),
            ..Default::default()
        };
        let checks = super::checks(&setup, &snapshot, None, &files);
        assert!(!find(&checks, "Toolkit").done);
        assert!(!find(&checks, "Debug tools").done);
        assert!(find(&checks, "Debug tools").hint.contains("External tools"));
        let executable = std::env::current_exe().unwrap();
        files.engine = Some(Ok(executable.clone()));
        files.tools = Some(Ok(bkpt_debug_runtime::toolchain::Tools { gdb: Some(executable.clone()), gdbserver: Some(executable.clone()), probe: Some(executable) }));
        let checks = super::checks(&setup, &snapshot, None, &files);
        assert!(find(&checks, "Toolkit").done);
        assert!(find(&checks, "Debug tools").done);
    }

    #[test]
    fn steps_follow_the_bindings_and_name_the_next_action() {
        let dir = std::env::temp_dir().join(format!("readiness-{}", std::process::id()));
        let mut setup = Setup::draft(dir);
        let snapshot = Snapshot::default();
        let c = checks(&setup, &snapshot, None);
        assert!(!find(&c, "Probe").done);
        assert!(!find(&c, "CPU selection").done);
        assert!(find(&c, "CPU selection").hint.contains("CPU"));
        assert!(!find(&c, "Firmware image").done, "the draft's build/app.elf does not exist");
        assert!(!find(&c, "Target discovered").done);
        assert!(find(&c, "Toolkit").done, "no explicit engine: left to the session start");

        setup.local.hardware.probe_kind = "stlink".into();
        setup.local.hardware.serial = "0033".into();
        let binding = setup.local.cores.entry("application".into()).or_default();
        binding.endpoint = Some("ap0:0xe000e000".into());
        let c = checks(&setup, &snapshot, None);
        let probe = find(&c, "Probe");
        assert!(probe.done && probe.detail.contains("not checked yet"), "{}", probe.detail);
        assert!(find(&c, "CPU selection").done);
        assert_eq!(first_missing(&c).map(|c| c.label), Some("Firmware image"));
        assert_eq!(blocker(&c).map(|c| c.label), Some("Firmware image"), "the image is required");
        assert!(!find(&c, "Target discovered").required && !find(&c, "Probe").required);
        assert!(!ready(&c));

        setup.local.hardware.engine = "does/not/exist/bkpt".into();
        let c = checks(&setup, &snapshot, None);
        assert!(!find(&c, "Toolkit").done);

        let recording = Snapshot { recorded_mode: true, ..Default::default() };
        let firmware = checks(&setup, &recording, None);
        assert!(find(&firmware, "Firmware image").done, "A recording brings its own images");
    }

    #[test]
    fn each_missing_step_names_an_agent_operation_or_what_to_ask_the_engineer() {
        use super::agent_next_step;
        use crate::live_targets::TargetSection;
        let sections = [
            TargetSection::Toolkit, TargetSection::Probe, TargetSection::Simulators, TargetSection::Tools,
            TargetSection::Firmware, TargetSection::Discovery, TargetSection::Cores,
        ];
        for (simulated, riscv) in [(false, false), (true, false), (false, true)] {
            for section in sections {
                let next = agent_next_step(Some(section), simulated, riscv);
                if section == TargetSection::Discovery && (simulated || riscv) {
                    // Setup refuses a separate scan here; the session start reads the target.
                    assert_eq!(next, "", "{section:?}");
                    continue;
                }
                assert!(
                    next.contains("bkpt_setup") || next.contains("Ask the engineer") || next.contains("simulator"),
                    "{section:?}: {next}"
                );
                assert!(!next.contains('\u{2014}'));
                if simulated || riscv {
                    assert!(!next.contains("bkpt_setup scan"), "{section:?}: {next}");
                }
            }
        }
        assert!(agent_next_step(Some(TargetSection::Probe), false, false).contains("bkpt_setup probes, then bkpt_setup select_probe"));
        assert!(agent_next_step(Some(TargetSection::Probe), true, false).contains("select_probe with probe_kind"));
        assert!(agent_next_step(Some(TargetSection::Firmware), false, false).contains("follow_build"));
        assert!(agent_next_step(Some(TargetSection::Cores), false, false).contains("bkpt_setup scan"));
        assert!(agent_next_step(None, false, false).contains("run status again"));

        let setup = Setup::draft(std::env::temp_dir());
        let missing = checks(&setup, &Snapshot::default(), None);
        let probe = find(&missing, "Probe");
        assert!(!probe.done);
        assert_eq!(agent_next_step(probe.section, setup.uses_simulator(), false), agent_next_step(Some(TargetSection::Probe), false, false));
    }

    /// Setup offers Attach, not a scan, for a RISC-V target with its probe
    /// chosen, and nothing to scan for a simulator: status must not send the
    /// agent to a scan Setup would refuse.
    #[test]
    fn status_never_sends_the_agent_to_a_scan_setup_refuses() {
        for riscv in [true, false] {
            let mut setup = Setup::draft(std::env::temp_dir());
            if riscv {
                setup.local.hardware.architecture = "riscv".into();
                setup.local.hardware.probe_kind = "ftdi".into();
                setup.local.hardware.serial = "riscv-probe".into();
            } else {
                setup.local.hardware.probe_kind = bkpt_debug_runtime::SIMULATOR_KIND.into();
                setup.local.hardware.simulator = "fixture".into();
            }
            let mut view = crate::DebugWorkspace::new();
            view.live.single_core = Some(setup.session.cores[0].role.clone());
            view.live.setup = Some(setup);
            let status = view.agent_setup_status();
            let next = status["next"].as_str().unwrap();
            assert!(!next.contains("scan"), "riscv {riscv}: {status}");
            let items = status["items"].as_array().unwrap();
            let discovery = items.iter().find(|item| item["item"] == "Target discovered");
            assert!(discovery.is_none_or(|item| item["next"] == ""), "riscv {riscv}: {status}");
            let cores = items.iter().find(|item| item["item"] == "CPU selection").unwrap();
            assert_eq!(cores["ready"], true, "the projection binds the one core as Attach does: {status}");
        }
    }

    #[derive(Debug)]
    struct Prepared {
        root: std::path::PathBuf,
        images: Vec<bkpt_debug_runtime::launch::LaunchImage>,
    }

    impl bkpt_debug_runtime::launch::ImageSet for Prepared {
        fn root(&self) -> &std::path::Path { &self.root }
        fn label(&self) -> &str { "Debug" }
        fn images(&self) -> &[bkpt_debug_runtime::launch::LaunchImage] { &self.images }
        fn verify(&self, _: &std::sync::atomic::AtomicBool) -> Result<(), String> { Ok(()) }
        fn editor_path(&self, _: &std::path::Path) -> Option<std::path::PathBuf> { None }
        fn compiled_path(&self, _: &bkpt_debug_model::config::ImageTarget, _: &std::path::Path) -> Result<Option<std::path::PathBuf>, String> { Ok(None) }
    }

    /// The G564 agent run: the image follows the build, prepare handed over the
    /// build output under its canonical path, and the file checks ran on that.
    #[test]
    fn agent_status_reads_the_prepared_images_the_file_checks_saw() {
        let root = std::env::temp_dir().join(format!("agent-status-prepared-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let elf = root.join("TankGuard.elf");
        std::fs::write(&elf, b"\x7fELF").unwrap();
        let mut setup = Setup::draft(root.clone());
        setup.local.hardware.serial = "FIXTURE-PROBE-0001".into();
        setup.session.cores[0].images[0].extra.insert("bkptBuildManaged".into(), true.into());
        let binding = setup.local.cores.entry("application".into()).or_default();
        binding.endpoint = Some("default".into());
        binding.image_paths.insert("app".into(), elf.display().to_string());
        let built = elf.canonicalize().unwrap();
        let prepared = bkpt_debug_runtime::launch::LaunchArtifacts::new(std::sync::Arc::new(Prepared {
            root: root.clone(),
            images: vec![bkpt_debug_runtime::launch::LaunchImage {
                target: bkpt_debug_model::config::ImageTarget { core_role: "application".into(), image_id: "app".into() },
                path: built.clone(), source_path: built, core_label: "Application".into(),
                image_label: "app".into(), security: None,
            }],
        })).unwrap();
        let mut view = crate::DebugWorkspace::new();
        view.live.setup = Some(setup);
        view.live.next_launch = Some(prepared);
        // What refresh_readiness computes on the background executor.
        let launch = view.next_launch_setup().unwrap();
        view.live.file_readiness.found = super::inspect_files(&launch);
        let status = view.agent_setup_status();
        std::fs::remove_dir_all(&root).unwrap();
        let firmware = status["items"].as_array().unwrap().iter()
            .find(|item| item["item"] == "Firmware image").unwrap();
        assert_eq!(firmware["ready"], true, "{status}");
        let rows = view.readiness_json();
        assert!(rows.as_array().unwrap().iter().any(|row| row["label"] == "Firmware image" && row["done"] == true), "{rows}");
        assert!(status["prepared_build"].as_array().is_some_and(|images| images.len() == 1));
        assert!(status["next"].as_str().unwrap().contains("bkpt_setup"), "{status}");
    }

    #[test]
    fn jlink_saved_project_needs_no_scan_for_agent_or_attach() {
        let dir = tempfile::tempdir().unwrap();
        let mut setup = Setup::draft(dir.path().to_owned());
        setup.local.hardware.probe_kind = "jlink".into();
        setup.local.hardware.serial = "123456".into();
        setup.local.hardware.device = "fixture".into();
        setup.session.cores[0].images[0].elf = "firmware.elf".into();
        std::fs::write(dir.path().join("firmware.elf"), b"fixture").unwrap();
        let mut view = crate::DebugWorkspace::new();
        view.live.file_readiness.found = super::inspect_files(&setup);
        view.live.setup = Some(setup);
        let status = view.agent_setup_status();
        assert!(status["next_debug_operation"].is_null(), "{status}");
        assert_eq!(status["ready_to_debug"], true, "{status}");
        for item in status["items"].as_array().unwrap() {
            assert!(!item["next"].as_str().unwrap().contains("scan"), "{item}");
        }
        assert_eq!(view.target_scan_blocker(), None);
        view.live.setup.as_mut().unwrap().local.hardware.serial.clear();
        assert!(view.target_scan_blocker().unwrap().contains("Select a probe"));
        view.live.setup.as_mut().unwrap().local.hardware.serial = "123456".into();
        let launch = view.configured_launch().unwrap();
        assert_eq!(launch.local.cores[&"application".into()].endpoint.as_deref(), Some("default"));
        let mut bad_sdk = launch.clone();
        bad_sdk.app_tools.jlink_directory = Some(dir.path().to_owned());
        view.live.file_readiness.tools = Some(bad_sdk.tools());
        let status = view.agent_setup_status();
        assert_eq!(status["ready_to_debug"], false, "{status}");
        assert!(status.to_string().contains("SEGGER J-Link installation"));
        view.live.file_readiness.tools = None;
        view.live.setup.as_mut().unwrap().local.hardware.device.clear();
        let status = view.agent_setup_status();
        assert_eq!(status["ready_to_debug"], false, "{status}");
        assert!(view.session_blocker().unwrap().contains("device"));
    }

    #[test]
    fn jlink_never_substitutes_the_sdk_cpu_for_an_explicit_access_port() {
        let dir = tempfile::tempdir().unwrap();
        let mut setup = Setup::draft(dir.path().to_owned());
        setup.local.hardware.probe_kind = "jlink".into();
        setup.local.hardware.serial = "123456".into();
        setup.local.hardware.device = "fixture".into();
        setup.session.cores.push(setup.session.cores[0].clone());
        for (core, (role, endpoint)) in setup.session.cores.iter_mut().zip([
            ("west", "ap1:0xe000e000"), ("east", "ap0:0xe000e000"),
        ]) {
            core.role = role.into();
            core.label = role.into();
            core.images[0].elf = format!("{role}.elf");
            std::fs::write(dir.path().join(&core.images[0].elf), b"fixture").unwrap();
            let binding = setup.local.cores.entry(core.role.clone()).or_default();
            binding.cpuid = Some(0x410fc241);
            binding.endpoint = Some(endpoint.into());
        }
        let mut view = crate::DebugWorkspace::new();
        for _ in 0..2 {
            setup.session.cores.reverse();
            view.live.file_readiness.found = super::inspect_files(&setup);
            view.live.setup = Some(setup.clone());
            view.live.single_core = None;
            assert!(view.configured_launch().unwrap_err().contains("one CPU"));
            for role in ["east", "west"] {
                view.live.single_core = Some(role.into());
                assert!(view.configured_launch().unwrap_err().contains("explicit endpoint"));
                assert!(view.agent_setup_status()["next_debug_operation"].is_null());
            }
        }
        for binding in setup.local.cores.values_mut() {
            binding.endpoint = None;
        }
        view.live.setup = Some(setup);
        view.live.single_core = None;
        assert!(view.configured_launch().unwrap_err().contains("one CPU"));
        for role in ["east", "west"] {
            view.live.single_core = Some(role.into());
            assert!(view.configured_launch().unwrap_err().contains("override to default"));
            let setup = view.live.setup.as_mut().unwrap();
            setup.local.cores.get_mut(&role.into()).unwrap().endpoint = Some("default".into());
            let launch = view.configured_launch().unwrap();
            let binding = &launch.local.cores[&role.into()];
            assert_eq!(binding.endpoint.as_deref(), Some("default"));
            assert_eq!(binding.cpuid, Some(0x410fc241));
            assert_eq!(launch.session.cores[0].images[0].elf, format!("{role}.elf"));
            view.live.setup.as_mut().unwrap().local.cores.get_mut(&role.into()).unwrap().endpoint = None;
        }
        for binding in view.live.setup.as_mut().unwrap().local.cores.values_mut() {
            binding.endpoint = Some("default".into());
        }
        for role in ["east", "west"] {
            view.live.single_core = Some(role.into());
            assert!(view.configured_launch().unwrap_err().contains("unique"));
        }
    }

    #[test]
    fn recorder_switch_round_trips_through_the_session_extras() {
        let mut setup = Setup::draft(std::env::temp_dir());
        assert!(setup.recorder_enabled(), "on by default");
        setup.set_recorder_enabled(false);
        assert!(!setup.recorder_enabled());
        let json = serde_json::to_value(&setup.session).unwrap();
        assert_eq!(json["recorder"]["enabled"], serde_json::Value::Bool(false));
        setup.set_recorder_enabled(true);
        assert!(setup.recorder_enabled());
    }

    #[test]
    fn rendering_uses_cached_file_results_and_selected_core_images() {
        let mut setup = Setup::draft(std::env::temp_dir());
        let image = setup.session.cores[0].images[0].clone();
        let mut other = setup.session.cores[0].clone();
        other.role = "radio".into();
        other.images[0].elf = "radio-firmware-missing.elf".into();
        setup.session.cores.push(other);
        let files = super::FileReadiness {
            found: [(setup.path(&image.elf), true)].into_iter().collect(),
            ..Default::default()
        };
        let state = Snapshot::default();
        // The path is deliberately absent on disk: rendering must use the cached
        // answer, not issue a stat (including for another core with the same image ID).
        let selected = super::checks(&setup, &state, Some(&"application".into()), &files);
        assert!(find(&selected, "Firmware image").done);
        let all = super::checks(&setup, &state, None, &files);
        assert!(!find(&all, "Firmware image").done);
        assert!(find(&all, "Firmware image").detail.contains("radio-firmware"));
        let pending = super::FileReadiness { pending: true, ..Default::default() };
        assert!(blocker(&super::checks(&setup, &state, None, &pending)).is_some());
        let refreshed = super::FileReadiness { found: super::inspect_files(&setup), ..Default::default() };
        assert!(!find(&super::checks(&setup, &state, None, &refreshed), "Firmware image").done);
    }

    #[test]
    fn sidebar_checks_include_each_required_item_and_allow_optional_features_off() {
        use crate::live_targets::TargetSection::*;
        let row = |section, done| super::check(section, "item", done, "", "");
        let rows = [row(Firmware, true), row(Cores, false), row(Toolkit, true), row(Tools, false)];
        for section in [Firmware, Tools] {
            assert!(!super::section_complete(section, &rows, false, false));
        }
        for section in [Recorder, Simulators] {
            assert!(super::section_complete(section, &rows, false, false));
        }
        assert!(!super::section_complete(Simulators, &rows, true, false));
        assert!(super::section_complete(Discovery, &rows, false, true));
        assert!(super::section_complete(Firmware, &[row(Firmware, true), row(Cores, true)], false, false));
    }

    #[test]
    fn firmware_section_tracks_all_images_independently_of_display_text() {
        use crate::live_targets::TargetSection;

        for architecture in ["arm", "riscv"] {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.local.hardware.architecture = architecture.into();
            setup.local.cores.entry("application".into()).or_default().endpoint = Some("default".into());
            let primary = setup.session.cores[0].images[0].clone();
            let mut secondary = primary.clone();
            secondary.id = "boot".into();
            secondary.elf = "build/boot.elf".into();
            setup.session.cores[0].images.push(secondary.clone());
            let state = Snapshot::default();
            let mut files = super::FileReadiness {
                found: [(setup.path(&primary.elf), true)].into_iter().collect(),
                ..Default::default()
            };

            let missing = super::checks(&setup, &state, None, &files);
            let firmware = super::for_section(&missing, TargetSection::Firmware).unwrap();
            assert!(firmware.required && !firmware.done);
            assert!(firmware.detail.contains("boot"));
            assert!(!firmware.hint.is_empty());
            assert_eq!(first_missing(&missing).and_then(|check| check.section), Some(TargetSection::Firmware));

            files.found.insert(setup.path(&secondary.elf), true);
            let mut complete = super::checks(&setup, &state, None, &files);
            let firmware = super::for_section(&complete, TargetSection::Firmware).unwrap();
            assert_ne!(firmware.label, TargetSection::Firmware.label());
            assert!(firmware.done && ready(&complete));
            assert!(firmware.detail.contains("2 ELF"));

            for check in &mut complete { check.label = "Renamed display text"; }
            assert!(super::for_section(&complete, TargetSection::Firmware).unwrap().done);
            // Recorder is a management section; Simulators is a step only for a simulated target.
            for section in TargetSection::ALL.into_iter().filter(|section| !matches!(section, TargetSection::Recorder | TargetSection::Simulators)) {
                assert!(super::for_section(&complete, section).is_some());
            }

            files.pending = true;
            let pending = super::checks(&setup, &state, None, &files);
            assert!(super::for_section(&pending, TargetSection::Firmware).is_none());
            assert!(!ready(&pending));
            files.pending = false;
            files.found.insert(setup.path(&primary.elf), false);
            let removed = super::checks(&setup, &state, None, &files);
            assert!(!super::for_section(&removed, TargetSection::Firmware).unwrap().done);
            assert_eq!(blocker(&removed).and_then(|check| check.section), Some(TargetSection::Firmware));
        }
    }

    #[test]
    fn a_simulated_target_checks_its_registration_and_its_mcu_as_separate_steps() {
        use crate::live_targets::TargetSection;
        use bkpt_debug_runtime::app_settings::SimulatorInstance;

        let mut setup = Setup::draft(std::env::temp_dir());
        let registration = SimulatorInstance {
            id: "sim-a".into(),
            provider: "fixture".into(),
            label: "Fixture A".into(),
            executable: std::env::temp_dir().join("readiness-sim"),
            env: Default::default(),
        };
        setup.app_simulators.push(registration.clone());
        setup.select_simulator(&registration, "cortex-m").unwrap();
        let state = Snapshot::default();
        let mut files = super::FileReadiness {
            found: [(setup.path(&setup.session.cores[0].images[0].elf), true)].into_iter().collect(),
            ..Default::default()
        };
        let section = |checks: &[Check], section| super::for_section(checks, section).map(|check| (check.done, check.required));

        let missing = super::checks(&setup, &state, None, &files);
        assert_eq!(section(&missing, TargetSection::Simulators), Some((false, true)), "the executable is not there");
        assert_eq!(first_missing(&missing).and_then(|check| check.section), Some(TargetSection::Simulators));
        assert!(super::for_section(&missing, TargetSection::Simulators).unwrap().hint.contains("Edit"));

        files.found.insert(registration.executable.clone(), true);
        let no_model = super::checks(&setup, &state, None, &files);
        assert_eq!(section(&no_model, TargetSection::Simulators), Some((true, true)));
        assert_eq!(section(&no_model, TargetSection::Probe), Some((false, true)));
        assert_eq!(first_missing(&no_model).and_then(|check| check.section), Some(TargetSection::Probe));

        setup.session.simulator = Some(bkpt_debug_model::config::SimulatorTarget { mcu: "STM32F446RE".into(), board: None });
        let complete = super::checks(&setup, &state, None, &files);
        assert_eq!(section(&complete, TargetSection::Probe), Some((true, true)));
        assert!(super::for_section(&complete, TargetSection::Probe).unwrap().detail.contains("STM32F446RE"));

        setup.app_simulators.clear();
        let unregistered = super::checks(&setup, &state, None, &files);
        assert_eq!(section(&unregistered, TargetSection::Simulators), Some((false, true)));
        assert!(!ready(&unregistered));

        setup.local.hardware.simulator.clear();
        let unchosen = super::checks(&setup, &state, None, &files);
        assert!(super::for_section(&unchosen, TargetSection::Simulators).is_none());
        assert_eq!(section(&unchosen, TargetSection::Probe), Some((false, true)));
    }

    #[test]
    fn registered_simulators_inform_a_probe_target_without_blocking_it() {
        use crate::live_targets::TargetSection;
        use bkpt_debug_runtime::app_settings::SimulatorInstance;

        let mut setup = Setup::draft(std::env::temp_dir());
        let state = Snapshot::default();
        let files = super::FileReadiness::default();
        assert!(super::for_section(&super::checks(&setup, &state, None, &files), TargetSection::Simulators).is_none());

        let registration = SimulatorInstance {
            id: "sim-a".into(),
            provider: "fixture".into(),
            label: "Fixture A".into(),
            executable: std::env::temp_dir().join("readiness-probe-sim"),
            env: Default::default(),
        };
        setup.app_simulators.push(registration.clone());
        let missing = super::checks(&setup, &state, None, &files);
        let row = super::for_section(&missing, TargetSection::Simulators).unwrap();
        assert!(!row.done && !row.required && row.detail.contains("Fixture A"));

        let files = super::FileReadiness { found: [(registration.executable.clone(), true)].into_iter().collect(), ..Default::default() };
        let found = super::checks(&setup, &state, None, &files);
        let row = super::for_section(&found, TargetSection::Simulators).unwrap();
        assert!(row.done && !row.required);
        assert_ne!(first_missing(&found).and_then(|check| check.section), Some(TargetSection::Simulators));
    }
}
