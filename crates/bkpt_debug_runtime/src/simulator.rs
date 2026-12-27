// SPDX-License-Identifier: GPL-3.0-or-later
//! Simulator targets: a registered simulator stands in for the probe. How a
//! simulator is started and spoken to is Toolkit's business (its provider
//! descriptors); this adapter only decides what the project asks for.
use crate::app_settings::SimulatorInstance;
use crate::config::Setup;
use bkpt_client::protocol as p;
pub use bkpt_client::protocol::simulator::{Inspection, Provider, ProviderList};

/// The `probe_kind` of a simulated target, as Toolkit names it.
pub const SIMULATOR_KIND: &str = "simulator";

impl Setup {
    pub fn uses_simulator(&self) -> bool {
        self.local.hardware.probe_kind == SIMULATOR_KIND
    }

    /// The registered simulator this project's per-computer bindings name.
    pub fn simulator_instance(&self) -> Result<&SimulatorInstance, String> {
        let id = self.local.hardware.simulator.trim();
        if id.is_empty() {
            return Err("Choose a simulator under Setup > Debug > Connection".into());
        }
        self.app_simulators
            .iter()
            .find(|simulator| simulator.id == id)
            .ok_or_else(|| {
                format!(
                    "The simulator '{id}' is no longer registered on this computer; add it again under Setup > Tools > Simulators or choose another target"
                )
            })
    }

    pub fn simulator_label(&self) -> String {
        match self.simulator_instance() {
            Ok(simulator) => simulator.label.clone(),
            Err(_) => self.local.hardware.simulator.clone(),
        }
    }

    /// The registration page chooses an instance, not a new architecture.
    /// Restore the simulator profile before taking the architecture default.
    pub fn use_registered_simulator(&mut self, instance: &SimulatorInstance) -> Result<(), String> {
        self.switch_target_profile(true)?;
        let arch = self.target_architecture().to_owned();
        self.bind_simulator(instance, &arch);
        Ok(())
    }

    /// Make a registered simulator the target. Bindings that only a probe has
    /// go; the simulator's one core is its default endpoint.
    pub fn select_simulator(&mut self, instance: &SimulatorInstance, arch: &str) -> Result<(), String> {
        if !self.target_choices().iter().any(|choice| choice.architecture == arch) {
            return Err(format!("Unsupported architecture '{arch}'"));
        }
        self.switch_target_profile(true)?;
        self.bind_simulator(instance, arch);
        Ok(())
    }

    fn bind_simulator(&mut self, instance: &SimulatorInstance, arch: &str) {
        let changed_arch = self.target_architecture() != arch;
        let h = &mut self.local.hardware;
        let same = h.probe_kind == SIMULATOR_KIND && h.simulator == instance.id && !changed_arch;
        if h.simulator != instance.id {
            // Options belong to the provider of the registration that was chosen.
            h.simulator_options.clear();
        }
        if !same {
            h.serial.clear();
            h.speed_khz = None;
            h.board.clear();
            h.device.clear();
            h.gdbserver.clear();
            h.probe_tool.clear();
            if changed_arch {
                self.session.simulator = None;
                h.gdb.clear();
            }
            h.architecture = arch.into();
            h.probe_kind = SIMULATOR_KIND.into();
            h.simulator = instance.id.clone();
            for binding in self.local.cores.values_mut() {
                binding.endpoint = None;
                binding.cpuid = None;
            }
        }
        self.bind_default_endpoint();
    }

    /// The simulated MCU, or nothing while the project has not chosen one.
    pub fn simulator_mcu(&self) -> Option<&str> {
        self.session
            .simulator
            .as_ref()
            .map(|target| target.mcu.trim())
            .filter(|mcu| !mcu.is_empty())
    }

    /// The `simulator` block of `session.open`; nothing for a hardware probe.
    pub fn simulator_config(&self) -> Result<Option<p::SimulatorConfig>, String> {
        if !self.uses_simulator() {
            return Ok(None);
        }
        let instance = self.simulator_instance()?;
        let mcu = self
            .simulator_mcu()
            .ok_or("Choose the simulated MCU under Setup > Debug > Simulator")?;
        let board = self
            .session
            .simulator
            .as_ref()
            .and_then(|target| target.board.as_deref())
            .filter(|board| !board.trim().is_empty())
            .map(|board| self.path(board));
        Ok(Some(p::SimulatorConfig {
            provider: instance.provider.clone(),
            executable: instance.executable.clone(),
            mcu: mcu.to_owned(),
            board,
            env: instance.env.clone(),
            timeout_seconds: None,
            vector_table: None,
            options: self.local.hardware.simulator_options.clone(),
        }))
    }

    /// Whether a launch option of the chosen simulator is on: the project's
    /// choice, else the provider's default.
    pub fn simulator_option(&self, option: &p::simulator::ProviderOption) -> bool {
        self.local
            .hardware
            .simulator_options
            .get(&option.id)
            .copied()
            .unwrap_or(option.default)
    }

    /// Turn a launch option on or off. Choices for ids the provider no longer
    /// declares are dropped, so a session never names an option Toolkit refuses.
    pub fn set_simulator_option(
        &mut self,
        declared: &[p::simulator::ProviderOption],
        id: &str,
        on: bool,
    ) {
        let options = &mut self.local.hardware.simulator_options;
        options.retain(|known, _| declared.iter().any(|option| option.id == *known));
        if declared.iter().any(|option| option.id == id) {
            options.insert(id.to_owned(), on);
        }
    }

    /// Stored choices the provider does not declare (a simulator update dropped
    /// them); Toolkit refuses a session that names one.
    pub fn undeclared_simulator_options<'a>(
        &'a self,
        declared: &'a [p::simulator::ProviderOption],
    ) -> impl Iterator<Item = &'a str> + 'a {
        self.local
            .hardware
            .simulator_options
            .keys()
            .filter(|id| !declared.iter().any(|option| option.id == **id))
            .map(String::as_str)
    }

    /// `simulator.inspect` arguments for a registration: Toolkit runs the
    /// simulator's own version and model queries and never opens a session.
    pub fn inspect_arguments(instance: &SimulatorInstance) -> p::simulator::Inspect {
        p::simulator::Inspect {
            provider: instance.provider.clone(),
            executable: instance.executable.clone(),
            env: instance.env.clone(),
            include_incomplete: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn registration() -> SimulatorInstance {
        SimulatorInstance {
            id: "sim-a".into(),
            provider: "fixture".into(),
            label: "Fixture A".into(),
            executable: std::env::temp_dir().join("sim"),
            env: BTreeMap::from([("SIM_LIB".to_owned(), "/lib".to_owned())]),
        }
    }

    #[test]
    fn selecting_a_simulator_replaces_the_probe_and_binds_the_default_endpoint() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.app_simulators.push(registration());
        setup.local.hardware.serial = "arm-probe".into();
        setup.local.hardware.gdbserver = "bkpt-gdbserver".into();
        setup.local.hardware.gdb = "arm-none-eabi-gdb".into();
        let binding = setup.local.cores.entry("application".into()).or_default();
        binding.endpoint = Some("ap0:0xe000e000".into());
        binding.cpuid = Some(0x410fc241);
        setup.select_simulator(&registration(), "cortex-m").unwrap();
        assert!(setup.uses_simulator());
        assert_eq!(setup.target_label(), "Simulator · Fixture A");
        let h = &setup.local.hardware;
        assert!(h.serial.is_empty() && h.gdbserver.is_empty());
        assert_eq!(h.gdb, "arm-none-eabi-gdb", "GDB is per architecture, not per probe");
        let binding = &setup.local.cores[&"application".into()];
        assert_eq!(binding.endpoint.as_deref(), Some("default"));
        assert_eq!(binding.cpuid, None);
        assert!(setup.probe().unwrap().serial.is_empty());
        let tools = setup.tools().unwrap();
        assert!(tools.gdbserver.is_none() && tools.probe.is_none());
        assert_eq!(
            setup.simulator_config().unwrap_err(),
            "Choose the simulated MCU under Setup > Debug > Simulator"
        );
        setup.session.simulator = Some(bkpt_debug_model::config::SimulatorTarget {
            mcu: " STM32F446RE ".into(),
            board: None,
        });
        let config = setup.simulator_config().unwrap().unwrap();
        assert_eq!((config.provider.as_str(), config.mcu.as_str()), ("fixture", "STM32F446RE"));
        assert_eq!(config.env["SIM_LIB"], "/lib");
        // Back to hardware: restore the original probe and CPU assignment.
        setup.select_target("cortex-m", "stlink").unwrap();
        assert!(setup.local.hardware.simulator.is_empty());
        assert_eq!(setup.local.hardware.serial, "arm-probe");
        assert_eq!(setup.local.cores[&"application".into()].endpoint.as_deref(), Some("ap0:0xe000e000"));
        assert_eq!(setup.local.cores[&"application".into()].cpuid, Some(0x410fc241));
        assert!(setup.simulator_config().unwrap().is_none());
    }

    #[test]
    fn simulated_mcu_and_gdb_belong_to_the_selected_architecture() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.app_simulators.push(registration());
        setup.select_simulator(&registration(), "cortex-m").unwrap();
        setup.session.simulator = Some(bkpt_debug_model::config::SimulatorTarget {
            mcu: "simulated-arm".into(),
            board: None,
        });
        setup.local.hardware.gdb = "arm-gdb".into();
        let before = setup.clone();
        assert!(setup.select_simulator(&registration(), "unknown").is_err());
        assert_eq!(setup, before);
        setup.select_simulator(&registration(), "riscv").unwrap();
        assert_eq!(setup.target_architecture(), "riscv");
        assert!(setup.simulator_mcu().is_none());
        assert!(setup.local.hardware.gdb.is_empty());
    }

    #[test]
    fn a_missing_registration_is_named_not_guessed() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.select_simulator(&registration(), "cortex-m").unwrap();
        assert_eq!(setup.simulator_label(), "sim-a");
        assert!(setup.simulator_instance().unwrap_err().contains("sim-a"));
        assert!(setup.select_simulator(&registration(), "mips").is_err());
    }

    #[test]
    fn launch_options_follow_the_chosen_registration() {
        let option = |id: &str, default: bool| p::simulator::ProviderOption {
            id: id.into(),
            label: id.into(),
            description: String::new(),
            default,
        };
        let declared = [option("real-time", false), option("fast", true)];
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.app_simulators.push(registration());
        setup.select_simulator(&registration(), "cortex-m").unwrap();
        setup.session.simulator = Some(bkpt_debug_model::config::SimulatorTarget {
            mcu: "STM32F446RE".into(),
            board: None,
        });
        assert!(!setup.simulator_option(&declared[0]) && setup.simulator_option(&declared[1]));
        assert!(setup.simulator_config().unwrap().unwrap().options.is_empty(), "defaults are Toolkit's");
        setup.set_simulator_option(&declared, "real-time", true);
        setup.set_simulator_option(&declared, "fast", false);
        assert!(setup.simulator_option(&declared[0]) && !setup.simulator_option(&declared[1]));
        let options = setup.simulator_config().unwrap().unwrap().options;
        assert_eq!(options, BTreeMap::from([("fast".into(), false), ("real-time".into(), true)]));
        // A simulator update that drops an option: it is reported, then pruned
        // by the next change, and an unknown id is never stored.
        let updated = [option("real-time", false)];
        assert_eq!(setup.undeclared_simulator_options(&updated).collect::<Vec<_>>(), ["fast"]);
        setup.set_simulator_option(&updated, "gone", true);
        assert_eq!(setup.local.hardware.simulator_options, BTreeMap::from([("real-time".into(), true)]));
        // Choosing the same registration again keeps them; another one or a
        // hardware probe does not.
        setup.select_simulator(&registration(), "cortex-m").unwrap();
        assert_eq!(setup.local.hardware.simulator_options.len(), 1);
        let mut other = registration();
        other.id = "sim-b".into();
        setup.select_simulator(&other, "cortex-m").unwrap();
        assert!(setup.local.hardware.simulator_options.is_empty());
        setup.set_simulator_option(&updated, "real-time", true);
        setup.select_target("cortex-m", "stlink").unwrap();
        assert!(setup.local.hardware.simulator_options.is_empty());
    }
}
