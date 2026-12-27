// SPDX-License-Identifier: GPL-3.0-or-later
//! Choices supported by this Toolkit adapter; hardware behavior stays in Toolkit.
use crate::config::Setup;
use bkpt_client::protocol::capabilities::ProbeSupport;
use std::sync::Arc;

/// What the running Toolkit says about the kinds of probes. This is no choice of the user, so
/// it does not count when two setups are compared, and it is never saved.
#[derive(Clone, Debug, Default)]
pub struct ProbeFacts(pub(crate) Option<Arc<Vec<ProbeSupport>>>);
impl ProbeFacts {
    pub fn new(probes: Vec<ProbeSupport>) -> Self {
        Self((!probes.is_empty()).then(|| Arc::new(probes)))
    }
    /// An older Toolkit lists no probes and always needs it.
    pub(crate) fn need_jlink_library(&self) -> bool {
        self.0.iter().flat_map(|all| all.iter()).find(|probe| probe.kind == "jlink").is_none_or(|probe| probe.vendor_library)
    }
    /// `==` ignores them on purpose. This one does not.
    pub fn says_the_same(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl PartialEq for ProbeFacts {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

pub const TARGET_CHOICES: &[(&str, &str, &str)] = &[
    ("cortex-m", "stlink", "Arm Cortex-M · ST-LINK"),
    ("cortex-m", "jlink", "Arm Cortex-M · SEGGER J-Link"),
    ("riscv", "ftdi", "RISC-V · FTDI JTAG"),
];

/// An architecture with a kind of probe, as somebody can choose them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetChoice {
    pub architecture: String,
    pub probe_kind: String,
    pub label: String,
}

/// The names in the known choices, and the plain word of Toolkit for something newer.
fn choice_label(architecture: &str, probe_kind: &str) -> String {
    let known = TARGET_CHOICES.iter().filter_map(|(arch, kind, label)| Some((*arch, *kind, label.split_once(" · ")?)));
    let architecture_name = known.clone().find(|(arch, ..)| *arch == architecture).map_or(architecture, |(_, _, (name, _))| name);
    let probe_name = known.clone().find(|(_, kind, _)| *kind == probe_kind).map(|(_, _, (_, name))| name)
        .or((probe_kind == "cmsisdap").then_some("CMSIS-DAP")).unwrap_or(probe_kind);
    format!("{architecture_name} · {probe_name}")
}

impl Setup {
    /// What every Toolkit has, and what the running one lists beside that. Toolkit itself
    /// refuses what it cannot do, and says why.
    pub fn target_choices(&self) -> Vec<TargetChoice> {
        let known = TARGET_CHOICES.iter().map(|(architecture, probe_kind, _)| (*architecture, *probe_kind));
        let listed = self.probes.0.iter().flat_map(|all| all.iter())
            .flat_map(|probe| probe.architectures.iter().map(|architecture| (architecture.as_str(), probe.kind.as_str())));
        let mut choices: Vec<TargetChoice> = Vec::new();
        for (architecture, probe_kind) in known.chain(listed) {
            if !choices.iter().any(|choice| choice.architecture == architecture && choice.probe_kind == probe_kind) {
                choices.push(TargetChoice { architecture: architecture.into(), probe_kind: probe_kind.into(), label: choice_label(architecture, probe_kind) });
            }
        }
        choices
    }

    pub fn target_architecture(&self) -> &str {
        match self.local.hardware.architecture.as_str() {
            "" => "cortex-m",
            arch => arch,
        }
    }

    pub fn target_label(&self) -> String {
        let h = &self.local.hardware;
        if self.uses_simulator() {
            return format!("Simulator · {}", self.simulator_label());
        }
        choice_label(self.target_architecture(), &h.probe_kind)
    }

    pub fn select_target(&mut self, arch: &str, probe: &str) -> Result<(), String> {
        if !self.target_choices().iter().any(|choice| choice.architecture == arch && choice.probe_kind == probe) {
            return Err(format!("This Toolkit does not list {} as a target", choice_label(arch, probe)));
        }
        self.switch_target_profile(false)?;
        let changed_arch = self.target_architecture() != arch;
        let h = &mut self.local.hardware;
        if changed_arch || h.probe_kind != probe {
            h.serial.clear();
            h.simulator.clear();
            h.simulator_options.clear();
            h.speed_khz = None;
            h.board.clear();
            h.gdbserver.clear();
            h.probe_tool.clear();
            if changed_arch {
                h.gdb.clear();
            }
            for binding in self.local.cores.values_mut() {
                binding.endpoint = None;
                binding.cpuid = None;
            }
        }
        h.architecture = arch.into();
        h.probe_kind = probe.into();
        self.bind_default_endpoint();
        Ok(())
    }

    /// What the running Toolkit can do with the selected kind of probe. None before it has
    /// started, for a kind that it does not name, and with an older Toolkit.
    pub fn probe_support(&self) -> Option<&ProbeSupport> {
        if self.uses_simulator() { return None; }
        self.probes.0.iter().flat_map(|all| all.iter()).find(|probe| probe.kind == self.local.hardware.probe_kind)
    }

    pub(crate) fn rules_depend_on_toolkit(&self) -> bool {
        self.local.hardware.probe_kind == "jlink" && !self.uses_simulator()
    }

    /// A J-Link that Toolkit drives through the library of SEGGER. That needs the library and
    /// its device name, and it serves the one CPU that the library picks. An older Toolkit
    /// always works this way.
    pub fn uses_jlink_library(&self) -> bool {
        self.rules_depend_on_toolkit() && self.probe_support().is_none_or(|probe| probe.vendor_library)
    }

    /// Whether the cores can be found before the session starts. An older Toolkit does not say
    /// it, and has no scan for RISC-V.
    pub fn scans_target(&self) -> bool {
        !self.uses_simulator() && self.probe_support().map_or(self.target_architecture() != "riscv", |probe| probe.scan)
    }

    pub fn target_scan_unavailable(&self) -> Option<&'static str> {
        if self.uses_simulator() {
            Some("A simulated target needs no scan: Start or Attach begins the simulation.")
        } else if self.uses_jlink_library() && self.target_architecture() != "cortex-m" {
            Some("J-Link discovery requires Arm Cortex-M")
        } else if !self.scans_target() {
            Some("The target information is read when you Attach or Start. Toolkit has no separate target scan for it yet.")
        } else {
            None
        }
    }

    pub fn jlink_probe_blocker(&self) -> Option<&'static str> {
        let hardware = &self.local.hardware;
        if !self.uses_jlink_library() {
            None
        } else if self.target_architecture() != "cortex-m" {
            Some("Select Arm Cortex-M for J-Link in Setup > Debug > Probe")
        } else if !(1..=63).contains(&hardware.device.trim().len()) {
            Some("Enter the SEGGER device name (1 to 63 bytes) in Probe > Advanced probe settings")
        } else if hardware.speed_khz.is_some_and(|speed| !(1..=50_000).contains(&speed)) {
            Some("Enter a speed from 1 to 50000 kHz or leave it blank in Probe > Advanced probe settings")
        } else {
            None
        }
    }

    /// The library of SEGGER serves only the CPU that it selects. Never turn a saved AP
    /// override into a different physical connection.
    pub fn jlink_endpoint_blocker(&self, selected: Option<&bkpt_debug_model::config::CoreRole>) -> Option<&'static str> {
        if !self.uses_jlink_library() {
            return None;
        }
        let role = match (selected, self.session.cores.as_slice()) {
            (Some(role), _) => role,
            (None, [core]) => &core.role,
            _ => return Some("Choose one CPU for this J-Link session under CPUs & firmware"),
        };
        match self.local.cores.get(role).and_then(|binding| binding.endpoint.as_deref()) {
            Some("default") => None,
            Some(_) => Some("J-Link requires the SEGGER-selected CPU. Review the explicit endpoint under Edit firmware & peripherals or choose another probe"),
            None if self.session.cores.len() > 1 || self.local.has_inactive_cores => Some("Set the debug connection override to default for the SEGGER-selected CPU under Edit firmware & peripherals"),
            None => None,
        }
    }

    /// Single-endpoint adapters can bind one project role. Multiple roles
    /// must be selected explicitly, never paired by index.
    pub fn bind_default_endpoint(&mut self) {
        let jlink = self.uses_jlink_library() && self.target_architecture() == "cortex-m";
        if jlink && self.local.has_inactive_cores {
            return;
        }
        if !jlink && self.scans_target() {
            return;
        }
        let [core] = self.session.cores.as_slice() else { return };
        let binding = self.local.cores.entry(core.role.clone()).or_default();
        if binding.endpoint.is_none() {
            binding.endpoint = Some("default".into());
            if !jlink {
                binding.cpuid = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jlink_scan_needs_a_serial_but_no_device_and_cannot_enable_trace() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.select_target("cortex-m", "jlink").unwrap();
        assert!(setup.scan_request().is_err());
        setup.local.hardware.serial = "12345".into();
        let args = setup.scan_request().unwrap();
        assert!(!args.trace_features);
        assert_eq!(args.probe.speed_khz, Some(2000));
        assert!(args.probe.device.is_none());
        assert!(setup.probe().is_err());
        setup.local.hardware.device = "fixture".into();
        setup.local.hardware.speed_khz = Some(8000);
        let args = setup.scan_request().unwrap();
        assert_eq!(args.probe.speed_khz, Some(8000));
        assert!(args.probe.device.is_none());
        assert_eq!(setup.probe().unwrap().device.as_deref(), Some("fixture"));
        setup.select_target("cortex-m", "stlink").unwrap();
        setup.local.hardware.serial = "stlink".into();
        assert!(setup.scan_request().unwrap().trace_features);
    }

    #[test]
    fn jlink_binds_the_single_sdk_endpoint_and_respects_explicit_speed() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.select_target("cortex-m", "jlink").unwrap();
        setup.local.hardware.serial = "123456".into();
        setup.local.hardware.device = "fixture".into();
        let core = &setup.local.cores[&"application".into()];
        assert_eq!(core.endpoint.as_deref(), Some("default"));
        assert_eq!(core.cpuid, None);
        assert_eq!(setup.probe().unwrap().speed_khz, Some(2000));
        setup.local.hardware.speed_khz = Some(8000);
        assert_eq!(setup.probe().unwrap().speed_khz, Some(8000));
        setup.select_target("cortex-m", "stlink").unwrap();
        setup.local.hardware.serial = "second".into();
        assert_eq!(setup.probe().unwrap().speed_khz, None);
        assert!(setup.local.cores[&"application".into()].endpoint.is_none());
    }

    fn jlink_says(vendor_library: bool) -> ProbeFacts {
        ProbeFacts::new(vec![ProbeSupport {
            kind: "jlink".into(), architectures: vec!["cortex-m".into()], scan: true, trace_scan: !vendor_library,
            explicit_cores: !vendor_library, vendor_library,
        }])
    }

    #[test]
    fn a_jlink_without_the_vendor_library_opens_every_chosen_core_and_needs_no_device() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["one.elf", "two.elf"] { std::fs::write(directory.path().join(name), b"fixture").unwrap(); }
        let mut setup = Setup::draft(directory.path().to_owned());
        setup.probes = jlink_says(false);
        setup.select_target("cortex-m", "jlink").unwrap();
        setup.local.hardware.serial = "12345".into();
        assert!(!setup.local.cores.values().any(|binding| binding.endpoint.is_some()), "The scan tells which core it is");
        setup.session.cores[0].images[0].elf = "one.elf".into();
        let mut twin = setup.session.cores[0].clone();
        twin.role = "radio".into();
        twin.images[0].elf = "two.elf".into();
        setup.session.cores.push(twin);
        // Two cores of the same type: only the address tells them apart.
        for (role, endpoint) in [("application", "ap3:0xe000e000"), ("radio", "ap0:0xe000e000")] {
            let binding = setup.local.cores.entry(role.into()).or_default();
            binding.endpoint = Some(endpoint.into());
            binding.cpuid = Some(0x411fc271);
        }
        for reversed in [false, true] {
            if reversed { setup.session.cores.reverse(); }
            let config = setup.attach_config().unwrap();
            let found: std::collections::BTreeMap<_, _> = config.cores.iter()
                .map(|core| (core.id.as_str(), core.images[0].elf.file_name().unwrap().to_str().unwrap())).collect();
            assert_eq!(found, [("ap0:0xe000e000", "two.elf"), ("ap3:0xe000e000", "one.elf")].into());
            assert!(config.probe.device.is_none() && config.probe.jlink_dir.is_none() && config.probe.speed_khz.is_none());
        }
        assert!(setup.jlink_probe_blocker().is_none());
        assert!(setup.resolved_tools().is_ok(), "It looks for no library");
        assert!(setup.scan_request().unwrap().trace_features);
        let one = setup.for_core(Some(&"radio".into())).unwrap();
        assert_eq!(one.attach_config().unwrap().cores[0].id, "ap0:0xe000e000");

        // With the library, and with an older Toolkit, everything stays as it was.
        for facts in [jlink_says(true), ProbeFacts::default(), ProbeFacts::new(vec![])] {
            setup.probes = facts;
            assert!(setup.uses_jlink_library());
            assert!(setup.attach_config().is_err() && setup.jlink_endpoint_blocker(None).is_some());
            assert!(setup.jlink_probe_blocker().unwrap().contains("SEGGER device name"));
            assert!(!setup.scan_request().unwrap().trace_features);
        }
    }

    #[test]
    fn a_target_can_be_everything_that_toolkit_lists() {
        let mut setup = Setup::draft(std::env::temp_dir());
        let known = setup.target_choices();
        assert_eq!(known.iter().map(|choice| choice.label.as_str()).collect::<Vec<_>>(), TARGET_CHOICES.iter().map(|(_, _, label)| *label).collect::<Vec<_>>());
        assert!(setup.select_target("cortex-m", "cmsisdap").is_err(), "An older Toolkit does not have it");
        let lists = |kind: &str, architecture: &str, scan| ProbeSupport {
            kind: kind.into(), architectures: vec![architecture.into()], scan, trace_scan: scan, explicit_cores: scan, vendor_library: false,
        };
        setup.probes = ProbeFacts::new(vec![lists("stlink", "cortex-m", true), lists("cmsisdap", "cortex-m", true),
            lists("tomorrow", "new-core", true), lists("ftdi", "riscv", true)]);
        let added: Vec<_> = setup.target_choices().into_iter().skip(known.len()).map(|choice| choice.label).collect();
        assert_eq!(added, ["Arm Cortex-M · CMSIS-DAP", "new-core · tomorrow"]);
        for (architecture, kind) in [("cortex-m", "cmsisdap"), ("new-core", "tomorrow")] {
            setup.select_target(architecture, kind).unwrap();
            assert!(setup.target_scan_unavailable().is_none());
            assert!(setup.local.cores.values().all(|binding| binding.endpoint.is_none()), "The scan tells which core it is");
        }
        assert_eq!(setup.target_label(), "new-core · tomorrow");
        // A scan for RISC-V counts as soon as Toolkit has one.
        setup.select_target("riscv", "ftdi").unwrap();
        assert!(setup.scans_target() && setup.target_scan_unavailable().is_none());
        setup.probes = ProbeFacts::new(vec![lists("ftdi", "riscv", false)]);
        assert!(!setup.scans_target() && setup.target_scan_unavailable().is_some());
    }

    #[test]
    fn a_report_about_one_kind_of_probe_says_nothing_about_another() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.probes = jlink_says(false);
        assert!(setup.probe_support().is_none() && !setup.uses_jlink_library());
        setup.local.hardware.probe_kind = "jlink".into();
        assert!(setup.probe_support().is_some_and(|probe| probe.explicit_cores));
        assert_eq!(setup.probes, ProbeFacts::default(), "A report is no change of the setup");
    }

    #[test]
    fn jlink_checks_the_selected_library_without_changing_other_probes() {
        let directory = tempfile::tempdir().unwrap();
        let mut setup = Setup::draft(directory.path().to_owned());
        setup.select_target("cortex-m", "jlink").unwrap();
        setup.local.hardware.jlink_dir = "old".into();
        let missing = setup.resolved_tools().unwrap_err();
        assert!(missing.contains(Setup::JLINK_LIBRARY) && missing.contains("SEGGER J-Link installation"));
        setup.app_tools.jlink_directory = Some(directory.path().to_owned());
        std::fs::write(directory.path().join(Setup::JLINK_LIBRARY), b"fixture").unwrap();
        assert!(setup.resolved_tools().is_ok());
        setup.select_target("cortex-m", "stlink").unwrap();
        setup.app_tools.jlink_directory = None;
        assert!(setup.resolved_tools().is_ok());
    }

    #[test]
    fn architecture_switch_clears_arm_bindings_and_tools_but_preserves_images() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.serial = "arm-probe".into();
        setup.local.hardware.gdb = "arm-none-eabi-gdb".into();
        setup.local.hardware.gdbserver = "bkpt-gdbserver".into();
        let binding = setup.local.cores.entry("application".into()).or_default();
        binding.endpoint = Some("ap0:0xe000e000".into());
        binding.cpuid = Some(0x410fc241);
        binding
            .image_paths
            .insert("app".into(), "build/demo.elf".into());
        let session = setup.session.clone();
        setup.select_target("riscv", "ftdi").unwrap();
        assert_eq!(setup.session, session);
        assert!(setup.local.hardware.gdb.is_empty());
        assert!(setup.local.hardware.gdbserver.is_empty());
        assert!(setup.local.hardware.serial.is_empty());
        let binding = &setup.local.cores[&"application".into()];
        assert_eq!(binding.endpoint.as_deref(), Some("default"));
        assert_eq!(binding.cpuid, None);
        assert_eq!(binding.image_paths[&"app".into()], "build/demo.elf");
        setup.select_target("cortex-m", "stlink").unwrap();
        assert!(setup.local.cores[&"application".into()].endpoint.is_none());
    }

    #[test]
    fn reselecting_a_target_preserves_explicit_tools_and_serial() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.select_target("riscv", "ftdi").unwrap();
        setup.local.hardware.serial = "selected".into();
        setup.local.hardware.gdb = "riscv-gdb".into();
        setup.local.hardware.board = "amd-scu35".into();
        let original = setup.clone();
        setup.select_target("riscv", "ftdi").unwrap();
        assert_eq!(setup, original);
        assert!(setup.select_target("unknown", "ftdi").is_err());
        assert_eq!(setup, original);
    }
}
