// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep hardware and simulator drafts independent while exposing one active setup.
use crate::config::{CoreBinding, Hardware, Setup};
use bkpt_debug_model::config::{CoreConfig, CoreRole, SourceBreakpoint};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedTarget {
    cores: Vec<CoreConfig>,
    breakpoints: Vec<SourceBreakpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_discovery: Option<serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
struct LocalTarget {
    hardware: Hardware,
    cores: BTreeMap<CoreRole, CoreBinding>,
}

impl Setup {
    /// A different OS can have selected the other mode. Reconcile the shared
    /// active projection with this computer's selection without changing its USB
    /// bindings, tools, or image paths.
    pub fn restore_target_profile(&mut self) -> Result<(), String> {
        let selected = if self.uses_simulator() {
            "simulator"
        } else {
            "hardware"
        };
        let Some(active) = self
            .session
            .extra
            .get("targetMode")
            .and_then(|value| value.as_str())
        else {
            return Ok(());
        };
        if active == selected {
            return Ok(());
        }
        let active = active.to_owned();
        let mut profiles: BTreeMap<String, SharedTarget> = self
            .session
            .extra
            .get("targetProfiles")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| format!("Cannot restore saved target settings: {error}"))?
            .unwrap_or_default();
        if let Some(saved) = profiles.remove(selected) {
            profiles.insert(
                active,
                SharedTarget {
                    cores: std::mem::replace(&mut self.session.cores, saved.cores),
                    breakpoints: std::mem::replace(
                        &mut self.session.breakpoints,
                        saved.breakpoints,
                    ),
                    target_discovery: self.session.extra.remove("targetDiscovery"),
                },
            );
            if let Some(discovery) = saved.target_discovery {
                self.session
                    .extra
                    .insert("targetDiscovery".into(), discovery);
            }
            self.session.extra.insert(
                "targetProfiles".into(),
                serde_json::to_value(profiles).map_err(|e| e.to_string())?,
            );
            self.session
                .extra
                .insert("targetMode".into(), selected.into());
        }
        Ok(())
    }

    /// Swap only target-specific settings. Recorder preferences and simulator
    /// MCU intent remain shared; machine paths never enter the shared profile.
    pub(crate) fn switch_target_profile(&mut self, simulator: bool) -> Result<(), String> {
        if self.uses_simulator() == simulator {
            return Ok(());
        }
        let current = if self.uses_simulator() {
            "simulator"
        } else {
            "hardware"
        };
        let next = if simulator { "simulator" } else { "hardware" };
        let mut shared: BTreeMap<String, SharedTarget> = self
            .session
            .extra
            .get("targetProfiles")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| format!("Cannot restore saved target settings: {error}"))?
            .unwrap_or_default();
        let mut local: BTreeMap<String, LocalTarget> = self
            .local
            .extra
            .get("targetProfiles")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| format!("Cannot restore local target settings: {error}"))?
            .unwrap_or_default();
        shared.insert(
            current.into(),
            SharedTarget {
                cores: self.session.cores.clone(),
                breakpoints: self.session.breakpoints.clone(),
                target_discovery: self
                    .session
                    .extra
                    .remove("targetDiscovery")
                    .or_else(|| self.local.extra.remove("targetDiscovery")),
            },
        );
        local.insert(
            current.into(),
            LocalTarget {
                hardware: self.local.hardware.clone(),
                cores: self.local.cores.clone(),
            },
        );
        if let Some(saved) = shared.remove(next) {
            self.session.cores = saved.cores;
            self.session.breakpoints = saved.breakpoints;
            if let Some(discovery) = saved.target_discovery {
                self.session
                    .extra
                    .insert("targetDiscovery".into(), discovery);
            }
        }
        if let Some(saved) = local.remove(next) {
            self.local.hardware = saved.hardware;
            self.local.cores = saved.cores;
        } else {
            // A shared profile may come from another computer. It supplies CPU
            // roles and images, never another computer's probe or ELF bindings.
            self.local
                .cores
                .retain(|role, _| self.session.cores.iter().any(|core| &core.role == role));
        }
        self.session.extra.insert(
            "targetProfiles".into(),
            serde_json::to_value(shared).map_err(|e| e.to_string())?,
        );
        self.local.extra.insert(
            "targetProfiles".into(),
            serde_json::to_value(local).map_err(|e| e.to_string())?,
        );
        self.session.extra.insert("targetMode".into(), next.into());
        self.launch_artifacts = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn target_round_trip_preserves_independent_cores_firmware_and_discovery_after_reload() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.architecture = "cortex-m".into();
        setup.local.hardware.serial = "hardware-probe".into();
        setup.local.hardware.device = "hardware-device".into();
        let mut peer = setup.session.cores[0].clone();
        peer.role = "radio".into();
        setup.session.cores.push(peer);
        for core in &setup.session.cores {
            let binding = setup.local.cores.entry(core.role.clone()).or_default();
            binding.endpoint = Some(format!("ap-{}", core.role.0));
            binding.cpuid = Some(123);
            binding
                .image_paths
                .insert("app".into(), format!("hardware/{}.elf", core.role.0));
        }
        setup.session.extra.insert(
            "targetDiscovery".into(),
            serde_json::json!({"rom":"hardware ROM"}),
        );
        let hardware = setup.clone();
        let simulator = crate::app_settings::SimulatorInstance {
            id: "sim".into(),
            label: "Renode".into(),
            provider: "renode".into(),
            executable: std::env::temp_dir().join("renode.exe"),
            env: Default::default(),
        };
        setup.select_simulator(&simulator, "cortex-m").unwrap();
        setup.session.cores.truncate(1);
        setup.local.cores.remove(&"radio".into());
        setup.bind_default_endpoint();
        setup.session.cores[0].images[0].elf = "sim/app.elf".into();
        setup
            .local
            .cores
            .get_mut(&"application".into())
            .unwrap()
            .image_paths
            .insert("app".into(), "local/sim.elf".into());
        let sim_cores = setup.session.cores.clone();
        let sim_bindings = setup.local.cores.clone();
        // Loading persisted state must not depend on an in-memory UI backup.
        setup.session =
            serde_json::from_value(serde_json::to_value(&setup.session).unwrap()).unwrap();
        setup.local = serde_json::from_value(serde_json::to_value(&setup.local).unwrap()).unwrap();
        setup.select_target("cortex-m", "stlink").unwrap();
        assert_eq!(setup.local.hardware, hardware.local.hardware);
        assert_eq!(setup.local.cores, hardware.local.cores);
        assert_eq!(setup.session.cores, hardware.session.cores);
        assert_eq!(
            setup.session.extra["targetDiscovery"],
            hardware.session.extra["targetDiscovery"]
        );
        assert!(
            !serde_json::to_string(&setup.local)
                .unwrap()
                .contains("hardware ROM")
        );
        setup.select_simulator(&simulator, "cortex-m").unwrap();
        assert_eq!(setup.session.cores, sim_cores);
        assert_eq!(setup.local.cores, sim_bindings);
        // Another OS still has hardware selected and keeps its own paths.
        setup.local = hardware.local.clone();
        setup.restore_target_profile().unwrap();
        assert_eq!(setup.session.cores, hardware.session.cores);
        assert_eq!(setup.local, hardware.local);
    }
}
