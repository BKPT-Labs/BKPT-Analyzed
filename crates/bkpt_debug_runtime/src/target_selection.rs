// SPDX-License-Identifier: GPL-3.0-or-later
//! Choices supported by this Toolkit adapter; hardware behavior stays in Toolkit.
use crate::config::Setup;

pub const TARGET_CHOICES: &[(&str, &str, &str)] = &[
    ("cortex-m", "stlink", "Arm Cortex-M · ST-LINK"),
    ("cortex-m", "jlink", "Arm Cortex-M · SEGGER J-Link"),
    ("riscv", "ftdi", "RISC-V · FTDI JTAG"),
];

impl Setup {
    pub fn target_label(&self) -> String {
        let h = &self.local.hardware;
        if self.uses_simulator() {
            return format!("Simulator · {}", self.simulator_label());
        }
        let arch = if h.architecture.is_empty() {
            "cortex-m"
        } else {
            &h.architecture
        };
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
        let h = &mut self.local.hardware;
        let old_arch = if h.architecture.is_empty() {
            "cortex-m"
        } else {
            &h.architecture
        };
        let changed_arch = old_arch != arch;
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

    /// One configured core on a target without discoverable endpoints is its
    /// default one: the current RISC-V backend exposes one hart without an Arm
    /// CPUID, and a simulator serves exactly its one core. Multiple configured
    /// roles must be selected explicitly, never paired by index.
    pub fn bind_default_endpoint(&mut self) {
        let single_endpoint = self.local.hardware.architecture == "riscv" || self.uses_simulator();
        if single_endpoint && self.session.cores.len() == 1 {
            let binding = self
                .local
                .cores
                .entry(self.session.cores[0].role.clone())
                .or_default();
            if binding.endpoint.is_none() {
                binding.endpoint = Some("default".into());
                binding.cpuid = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
