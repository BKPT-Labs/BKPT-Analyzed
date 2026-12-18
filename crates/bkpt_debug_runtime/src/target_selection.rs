// SPDX-License-Identifier: GPL-3.0-or-later
//! Choices supported by this Toolkit adapter; hardware behavior stays in Toolkit.
use crate::config::Setup;

pub const TARGET_CHOICES: &[(&str, &str, &str)] = &[
    ("cortex-m", "stlink", "Arm Cortex-M · ST-LINK"),
    ("cortex-m", "jlink", "Arm Cortex-M · SEGGER J-Link"),
    ("riscv", "ftdi", "RISC-V · FTDI JTAG"),
];

impl Setup {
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
        let arch = self.target_architecture();
        TARGET_CHOICES
            .iter()
            .find(|(a, p, _)| *a == arch && *p == h.probe_kind)
            .map(|(_, _, label)| (*label).to_owned())
            .unwrap_or_else(|| format!("{arch} · {}", h.probe_kind))
    }

    pub fn select_target(&mut self, arch: &str, probe: &str) -> Result<(), String> {
        if !TARGET_CHOICES
            .iter()
            .any(|(a, p, _)| *a == arch && *p == probe)
        {
            return Err("Choose a supported architecture and probe".into());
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

    pub fn uses_jlink(&self) -> bool {
        self.local.hardware.probe_kind == "jlink" && !self.uses_simulator()
    }

    pub fn target_scan_unavailable(&self) -> Option<&'static str> {
        if self.uses_simulator() {
            Some("A simulated target needs no scan: Start or Attach begins the simulation.")
        } else if self.uses_jlink() && self.target_architecture() != "cortex-m" {
            Some("J-Link discovery requires Arm Cortex-M")
        } else if self.local.hardware.architecture == "riscv" {
            Some("RISC-V target information is read when you Attach or Start. A separate target scan is not supported by Toolkit.")
        } else {
            None
        }
    }

    pub fn jlink_probe_blocker(&self) -> Option<&'static str> {
        let hardware = &self.local.hardware;
        if !self.uses_jlink() {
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

    /// J-Link serves only the SDK-selected CPU. Never turn a saved AP
    /// override into a different physical connection.
    pub fn jlink_endpoint_blocker(&self, selected: Option<&bkpt_debug_model::config::CoreRole>) -> Option<&'static str> {
        if !self.uses_jlink() {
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
        let jlink = self.uses_jlink() && self.target_architecture() == "cortex-m";
        if jlink && self.local.has_inactive_cores {
            return;
        }
        if !jlink && self.local.hardware.architecture != "riscv" && !self.uses_simulator() {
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
        setup.local.hardware.gdbserver = "bkpt_gdbserver".into();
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
