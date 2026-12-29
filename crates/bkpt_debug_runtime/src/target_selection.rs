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

/// What can be chosen before a Toolkit has answered: what is behind a probe does not depend
/// on the kind of the probe, so it is every architecture with every kind.
pub const TARGET_CHOICES: &[(&str, &str, &str)] = &[
    ("cortex-m", "stlink", "Arm Cortex-M · ST-LINK"),
    ("cortex-m", "jlink", "Arm Cortex-M · SEGGER J-Link"),
    ("cortex-m", "cmsisdap", "Arm Cortex-M · CMSIS-DAP"),
    ("cortex-m", "ftdi", "Arm Cortex-M · FTDI"),
    ("riscv", "stlink", "RISC-V · ST-LINK"),
    ("riscv", "jlink", "RISC-V · SEGGER J-Link"),
    ("riscv", "cmsisdap", "RISC-V · CMSIS-DAP"),
    ("riscv", "ftdi", "RISC-V · FTDI"),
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
    let probe_name = known.clone().find(|(_, kind, _)| *kind == probe_kind).map_or(probe_kind, |(_, _, (_, name))| name);
    format!("{architecture_name} · {probe_name}")
}

impl Setup {
    /// The known choices, and what the running Toolkit lists beside them. Toolkit itself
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
        Ok(())
    }

    pub fn target_scan_unavailable(&self) -> Option<&'static str> {
        self.uses_simulator().then_some("A simulated target needs no scan: Start or Attach begins the simulation.")
    }

    /// The one CPU of a simulator is `default`. Several roles are never paired by index.
    pub(crate) fn bind_simulated_core(&mut self) {
        let [core] = self.session.cores.as_slice() else { return };
        let binding = self.local.cores.entry(core.role.clone()).or_default();
        if binding.endpoint.is_none() {
            binding.endpoint = Some("default".into());
            binding.cpuid = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jlink_is_scanned_and_opened_core_by_core_like_every_other_probe() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["one.elf", "two.elf"] { std::fs::write(directory.path().join(name), b"fixture").unwrap(); }
        for kind in ["stlink", "jlink", "cmsisdap", "ftdi"] {
            let mut setup = Setup::draft(directory.path().to_owned());
            setup.select_target("cortex-m", kind).unwrap();
            assert!(setup.scan_request().unwrap_err().contains("probe by serial"));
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
            let places = |setup: &Setup| setup.attach_config().unwrap().cores.iter()
                .map(|core| (core.id.clone(), core.images[0].elf.file_name().unwrap().to_str().unwrap().to_owned()))
                .collect::<std::collections::BTreeMap<_, _>>();
            let expected = [("ap0:0xe000e000".to_owned(), "two.elf".to_owned()), ("ap3:0xe000e000".to_owned(), "one.elf".to_owned())].into();
            assert_eq!(places(&setup), expected);
            setup.session.cores.reverse();
            assert_eq!(places(&setup), expected);
            for core in &mut setup.session.cores {
                let renamed: bkpt_debug_model::config::CoreRole = format!("new-{}", core.role.0).as_str().into();
                let binding = setup.local.cores.remove(&core.role).unwrap();
                setup.local.cores.insert(renamed.clone(), binding);
                core.role = renamed;
            }
            assert_eq!(places(&setup), expected);

            let probe = setup.attach_config().unwrap().probe;
            assert!(probe.device.is_none() && probe.jlink_dir.is_none() && probe.speed_khz.is_none());
            let scan = setup.scan_request().unwrap();
            assert!(scan.trace_features && scan.probe.speed_khz.is_none() && scan.probe.protocol.is_none());
            let one = setup.for_core(Some(&"new-radio".into())).unwrap();
            assert_eq!(one.attach_config().unwrap().cores[0].id, "ap0:0xe000e000");
            setup.local.hardware.speed_khz = Some(8000);
            assert_eq!(setup.scan_request().unwrap().probe.speed_khz, Some(8000));
            assert_eq!(setup.attach_config().unwrap().probe.speed_khz, Some(8000));
        }
    }

    #[test]
    fn a_scan_tells_toolkit_that_the_target_is_risc_v_with_every_probe() {
        for kind in ["ftdi", "jlink", "cmsisdap", "stlink"] {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.select_target("riscv", kind).unwrap();
            setup.local.hardware.serial = "12345".into();
            assert!(setup.target_scan_unavailable().is_none());
            let scan = setup.scan_request().unwrap();
            assert!(scan.trace_features);
            assert_eq!(scan.arch, Some(bkpt_client::protocol::Arch::Riscv));
            assert_eq!(scan.probe.protocol, None, "Toolkit knows the wires of a probe and of a board");
            assert!(setup.local.cores.values().all(|binding| binding.endpoint.is_none()), "The scan tells which hart it is");
        }
    }

    #[test]
    fn the_segger_folder_is_optional_and_belongs_to_a_jlink() {
        let directory = tempfile::tempdir().unwrap();
        let mut setup = Setup::draft(directory.path().to_owned());
        setup.select_target("cortex-m", "jlink").unwrap();
        setup.local.hardware.serial = "12345".into();
        assert!(setup.resolved_tools().is_ok());
        setup.local.hardware.jlink_dir = "uninstalled".into();
        assert!(setup.resolved_tools().is_ok());
        assert!(setup.scan_request().unwrap().probe.jlink_dir.is_none(), "Toolkit then looks in the usual places");
        setup.app_tools.jlink_directory = Some(directory.path().to_owned());
        assert_eq!(setup.scan_request().unwrap().probe.jlink_dir.as_deref(), Some(directory.path()));
        setup.select_target("cortex-m", "stlink").unwrap();
        setup.local.hardware.serial = "12345".into();
        assert!(setup.scan_request().unwrap().probe.jlink_dir.is_none());
    }

    #[test]
    fn a_target_can_be_everything_that_toolkit_lists() {
        let mut setup = Setup::draft(std::env::temp_dir());
        let known = setup.target_choices();
        assert_eq!(known.len(), TARGET_CHOICES.len());
        for (choice, (architecture, kind, label)) in known.iter().zip(TARGET_CHOICES) {
            assert_eq!((choice.architecture.as_str(), choice.probe_kind.as_str(), choice.label.as_str()), (*architecture, *kind, *label));
            setup.select_target(architecture, kind).unwrap();
            assert_eq!(setup.target_label(), *label);
        }
        assert!(setup.select_target("new-core", "tomorrow").is_err(), "Nobody has listed it");
        let lists = |kind: &str, architecture: &str| ProbeSupport { kind: kind.into(), architectures: vec![architecture.into()] };
        setup.probes = ProbeFacts::new(vec![lists("stlink", "cortex-m"), lists("tomorrow", "new-core")]);
        assert_eq!(setup.probes, ProbeFacts::default(), "A report is no change of the setup");
        let added: Vec<_> = setup.target_choices().into_iter().skip(known.len()).map(|choice| choice.label).collect();
        assert_eq!(added, ["new-core · tomorrow"]);
        setup.select_target("new-core", "tomorrow").unwrap();
        assert!(setup.target_scan_unavailable().is_none());
        assert!(setup.local.cores.values().all(|binding| binding.endpoint.is_none()), "The scan tells which core it is");
        assert_eq!(setup.target_label(), "new-core · tomorrow");
    }

    #[test]
    fn architecture_switch_clears_arm_bindings_and_tools_but_preserves_images() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.serial = "arm-probe".into();
        setup.local.hardware.gdb = "arm-none-eabi-gdb".into();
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
        assert!(setup.local.hardware.serial.is_empty());
        let binding = &setup.local.cores[&"application".into()];
        assert_eq!(binding.endpoint, None);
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
