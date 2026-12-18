// SPDX-License-Identifier: GPL-3.0-or-later
//! Match observed hardware to project CPUs without creating firmware or roles.
use crate::config::Setup;
#[cfg(test)]
use crate::config::CoreBinding;
use bkpt_client::protocol::discovery::{AttachCandidate, ScanResult};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedDiscovery {
    schema_version: u32,
    scanned_at_unix_ms: Option<u64>,
    architecture: String,
    board: String,
    device: String,
    result: ScanResult,
}

impl Setup {
    pub fn remember_discovery(&mut self, scan: &ScanResult) -> Result<(), String> {
        let hardware = &self.local.hardware;
        if hardware.serial.is_empty()
            || scan.probe.serial != hardware.serial
            || scan.probe.kind != hardware.probe_kind
        {
            return Err("Cannot save discovery for a different probe".into());
        }
        let saved = SavedDiscovery {
            schema_version: 1,
            scanned_at_unix_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .ok().and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok()),
            architecture: hardware.architecture.clone(),
            board: hardware.board.clone(),
            device: hardware.device.clone(),
            result: scan.clone(),
        };
        self.local.extra.remove("targetDiscovery");
        self.session.extra.insert("targetDiscovery".into(),
            serde_json::to_value(saved).map_err(|error| error.to_string())?);
        Ok(())
    }

    pub fn restored_discovery(&self) -> Option<ScanResult> {
        if self.uses_jlink() {
            return None;
        }
        let value = self.session.extra.get("targetDiscovery")
            .or_else(|| self.local.extra.get("targetDiscovery"))?;
        let saved: SavedDiscovery = match serde_json::from_value(value.clone()) {
            Ok(saved) => saved,
            Err(error) => {
                log::warn!("Ignoring unreadable saved target discovery: {error}");
                return None;
            }
        };
        let hardware = &self.local.hardware;
        if saved.schema_version != 1
            || hardware.serial.is_empty()
            || saved.result.probe.serial != hardware.serial
            || saved.result.probe.kind != hardware.probe_kind
            || saved.architecture != hardware.architecture
            || saved.board != hardware.board
            || saved.device != hardware.device
        {
            return None;
        }
        if let Err(error) = saved.result.topology.validate()
            .and_then(|()| saved.result.hardware.validate(&saved.result.topology))
        {
            log::warn!("Ignoring invalid saved target discovery: {error}");
            return None;
        }
        Some(saved.result)
    }
}

pub(crate) fn jlink_inventory(setup: &Setup, scan: ScanResult) -> Result<ScanResult, String> {
    if !setup.uses_jlink() || scan.probe.kind != "jlink"
        || scan.probe.serial != setup.local.hardware.serial
        || scan.effects.target_writes || scan.effects.halt || scan.effects.reset
        || scan.configuration.is_some() || scan.attach_candidates.iter().any(|core| core.available)
    {
        return Err("J-Link inventory does not match the selected probe or read-only scan.".into());
    }
    scan.topology.validate().and_then(|()| scan.hardware.validate(&scan.topology))
        .map_err(|error| error.to_string())?;
    Ok(scan)
}

/// Resolve the legacy single-core alias only when the observed path is unambiguous.
pub fn scan_core<'a>(scan: &'a ScanResult, endpoint: &str, cpuid: Option<u32>) -> Option<&'a str> {
    if endpoint != "default" {
        return scan.attach_candidates.iter().find(|c| c.core_id == endpoint).map(|c| c.core_id.as_str());
    }
    let [candidate] = scan.attach_candidates.as_slice() else { return None };
    (scan.topology.complete_within_bounds && candidate.available
        && cpuid.is_none_or(|id| candidate.cpuid == Some(id)))
        .then_some(candidate.core_id.as_str())
}

pub fn probe_selected_candidate<'a>(setup: &Setup, scan: &'a ScanResult) -> Option<&'a AttachCandidate> {
    if !matches!(setup.local.hardware.architecture.as_str(), "" | "cortex-m")
        || scan.probe.serial != setup.local.hardware.serial
        || scan.probe.kind != setup.local.hardware.probe_kind
        || !scan.topology.complete_within_bounds
        || scan.attach_candidates.len() != 1
    {
        return None;
    }
    scan.attach_candidates.first().filter(|candidate| candidate.available)
}

pub fn configure_discovered(setup: &Setup, scan: &ScanResult) -> Result<Setup, String> {
    if scan.probe.serial != setup.local.hardware.serial
        || scan.probe.kind != setup.local.hardware.probe_kind
    {
        return Err(
            "Discarded scan for a different probe; connect the selected probe again".into(),
        );
    }
    let mut setup = setup.clone();
    // Only a complete one-to-one observation can choose a route for the user.
    // A scan with other CPUs still belongs in Device, not in the project model.
    if let ([core], Some(candidate)) = (
        setup.session.cores.as_slice(),
        probe_selected_candidate(&setup, scan),
    ) {
        let binding = setup.local.cores.entry(core.role.clone()).or_default();
        if binding.endpoint.is_none() {
            binding.endpoint = Some("default".into());
            binding.cpuid = candidate.cpuid;
        }
    }

    let mut candidates = scan.attach_candidates.clone();
    if let Some(binding) = setup.local.cores.values().find(|b| b.endpoint.as_deref() == Some("default")) {
        if let Some(id) = scan_core(scan, "default", binding.cpuid) {
            if setup.local.cores.values().any(|b| b.endpoint.as_deref() == Some(id)) {
                return Err("The default core and another configured role refer to the same discovered access path. Remove the duplicate core in Setup before attaching.".into());
            }
            if let Some(candidate) = candidates.iter_mut().find(|candidate| candidate.core_id == id) {
                candidate.core_id = "default".into();
            }
        }
    }
    configure_candidates(&setup, &candidates)
}

fn configure_candidates(setup: &Setup, candidates: &[AttachCandidate]) -> Result<Setup, String> {
    if !candidates.iter().any(|candidate| candidate.available)
        && setup.local.cores.is_empty()
        && setup.session.breakpoints.is_empty()
        && setup.session.cores == Setup::draft(setup.root.clone()).session.cores
    {
        return Err("Toolkit found no accessible cores. Review the scan warnings and probe connection".into());
    }
    let mut next = setup.clone();
    for binding in next.local.cores.values_mut() {
        let Some(endpoint) = &binding.endpoint else { continue };
        if let Some(candidate) = candidates.iter().find(|c| c.available && c.core_id == *endpoint) {
            binding.cpuid = candidate.cpuid;
        }
    }
    next.effective_config()?;
    Ok(next)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[test]
    fn jlink_inventory_requires_a_matching_read_only_observation_and_never_grants_access() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.select_target("cortex-m", "jlink").unwrap();
        setup.local.hardware.serial = "12345".into();
        let mut scan = scan_fixture();
        scan.probe.kind = "jlink".into();
        scan.probe.serial = "12345".into();
        assert!(jlink_inventory(&setup, scan.clone()).is_err());
        scan.effects.target_writes = false;
        scan.attach_candidates[0].available = false;
        let scan = jlink_inventory(&setup, scan).unwrap();
        assert!(scan_core(&scan, "default", None).is_none());
        for field in ["halt", "reset", "write", "route", "serial"] {
            let mut other = scan.clone();
            match field {
                "halt" => other.effects.halt = true,
                "reset" => other.effects.reset = true,
                "write" => other.effects.target_writes = true,
                "route" => other.attach_candidates[0].available = true,
                _ => other.probe.serial = "23456".into(),
            }
            assert!(jlink_inventory(&setup, other).is_err(), "{field}");
        }
    }

    #[test]
    fn scanning_two_identical_cpus_never_assigns_project_roles_by_position_or_label() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        let mut scan = crate::discovery::scan_fixture();
        let mut other = scan.attach_candidates[0].clone();
        other.core_id = "ap3:0xe000e000".into();
        scan.attach_candidates.push(other);
        setup.local.hardware.serial = scan.probe.serial.clone();
        let mut peer = setup.session.cores[0].clone();
        peer.role = "radio".into();
        peer.label = scan.attach_candidates[0].name.clone();
        setup.session.cores.push(peer);
        assert_eq!(crate::configure_discovered(&setup, &scan).unwrap(), setup);
        for (role, index) in [("application", 1), ("radio", 0)] {
            setup.local.cores.entry(role.into()).or_default().endpoint = Some(scan.attach_candidates[index].core_id.clone());
        }
        let mut mapped = crate::configure_discovered(&setup, &scan).unwrap();
        mapped.session.cores[0].label = "Control".into();
        mapped.session.cores[1].label = "Radio".into();
        mapped.session.cores.reverse();
        assert_eq!(crate::configure_discovered(&mapped, &scan).unwrap(), mapped);
        scan.attach_candidates.reverse();
        assert_eq!(crate::configure_discovered(&mapped, &scan).unwrap(), mapped);
        assert_eq!(mapped.local.cores[&bkpt_debug_model::config::CoreRole::from("radio")].endpoint.as_deref(), Some("ap0:0xe000e000"));
        assert_eq!(mapped.local.cores[&bkpt_debug_model::config::CoreRole::from("application")].endpoint.as_deref(), Some("ap3:0xe000e000"));
    }

    fn candidate(id: &str) -> AttachCandidate {
        AttachCandidate {
            core_id: id.into(),
            name: "RV64 application hart".into(),
            cpuid: None,
            available: true,
            reason: None,
        }
    }
    #[test]
    fn discovery_preserves_identity_and_images_when_core_order_changes() {
        let setup = Setup::draft(std::env::temp_dir());
        let candidates = [candidate("riscv:dm7/hart3"), candidate("riscv:dm7/hart42")];
        let mut setup = setup;
        let mut other = setup.session.cores[0].clone();
        other.role = "peer".into();
        setup.session.cores.push(other);
        for (role, candidate) in [("application", &candidates[1]), ("peer", &candidates[0])] {
            setup.local.cores.entry(role.into()).or_default().endpoint = Some(candidate.core_id.clone());
        }
        let mut first = configure_candidates(&setup, &candidates).unwrap();
        let role = first.session.cores[0].role.clone();
        first
            .local
            .cores
            .get_mut(&role)
            .unwrap()
            .image_paths
            .insert("app".into(), "build/windows/app.elf".into());
        let again =
            configure_candidates(&first, &[candidates[1].clone(), candidates[0].clone()]).unwrap();
        assert_eq!(first, again);
        let partial = configure_candidates(&first, &[candidates[1].clone()]).unwrap();
        assert_eq!(
            first, partial,
            "A partial scan cannot delete an existing core or its firmware"
        );
    }
    #[test]
    fn saved_unbound_roles_are_never_assigned_by_array_order() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.session.cores[0].role = "safety-controller".into();
        let next = configure_candidates(&setup, &[candidate("arbitrary-core-7")]).unwrap();
        assert_eq!(next, setup);
    }
    #[test]
    fn unavailable_cores_do_not_become_attachable() {
        let mut unavailable = candidate("power-gated-hart");
        unavailable.available = false;
        assert!(configure_candidates(&Setup::draft(std::env::temp_dir()), &[unavailable]).is_err());
    }
}

#[cfg(test)]
pub(crate) fn scan_fixture() -> ScanResult {
    let mut scan: ScanResult = serde_json::from_value(serde_json::json!({
        "probe":{"kind":"stlink","serial":"fixture","version":"test"},
        "effects":{"target_writes":true,"halt":false,"reset":false},
        "topology":{"schema":1,"apStart":0,"apLimit":8,"completeWithinBounds":true,"issues":0,"accessPorts":[],"tables":[],
            "components":[{"id":"ap0:0xe000e000","ap":0,"base":"0xe000e000","parentTable":0,"class":9,"designer":571,"part":0,"devarch":"0x00000000","devtype":0,"devid":"0x00000000","issues":0}],
            "cores":[{"id":"ap0:0xe000e000","ap":0,"scsBase":"0xe000e000","name":"Cortex-M4","component":0,"cpuid":"0x410fc241","issues":0,"identity":"access-path"}]},
        "attach_candidates":[{"core_id":"ap0:0xe000e000","name":"Cortex-M4","cpuid":1091551809u32,"available":true,"reason":null}],
        "capabilities":{"target":{},"cores":[]},
        "hardware":{"schema":1,"probe_swo_max_hz":24000000,"cores":[{"core_id":"ap0:0xe000e000",
            "dwt":{"reason":"observed","ctrl":1073741824,"comparators":4,"cycle_counter":true,"profiling_counters":true,"trace_packets":true,"external_trigger":false},
            "fpb":{"reason":"observed","ctrl":96,"revision":0,"code_comparators":6,"literal_comparators":2},
            "trace_policy":{"row":"fixture","reason":"matched","swo_clock_multiplier":1,"swo_clock_divisor":1}}],
            "components":[{"component_id":"ap0:0xe000e000","kind":"SCS-M4","reason":"observed"}]},
        "debug_profile":null,"debug_profile_status":"unmatched","configuration":null,"warnings":[]
    })).unwrap();
    scan.topology.access_ports = (0..8).map(|ap| bkpt_client::protocol::discovery::AccessPort {
        ap, state: if ap == 0 { "mem-ap" } else { "absent" }.into(),
        idr: "0x00000000".into(), base: "0x00000000".into(), issues: 0,
    }).collect();
    let mut component = scan.topology.components[0].clone();
    component.id = "ap0:0xe00ff000".into();
    component.base = "0xe00ff000".into();
    component.parent_table = -1;
    scan.topology.tables.push(bkpt_client::protocol::discovery::Table {
        source: "rom".into(), issues: 0, component,
    });
    scan
}

#[cfg(test)]
mod scan_regressions {
    use super::*;
    #[test]
    fn discovery_survives_serialization_and_new_runtime_without_live_authority() {
        let scan = scan_fixture();
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.serial = "fixture".into();
        let mut setup = configure_discovered(&setup, &scan).unwrap();
        setup.remember_discovery(&scan).unwrap();
        setup.local = serde_json::from_slice(&serde_json::to_vec(&setup.local).unwrap()).unwrap();
        let state = crate::state::State::new(setup.clone()).unwrap();
        assert!(state.view.scan_restored);
        assert!(state.model.connection().is_none());
        assert!(state.view.probes.is_empty());
        assert!(state.view.target_capabilities.is_none());
        assert_eq!(serde_json::to_value(state.view.scan).unwrap(), serde_json::to_value(&scan).unwrap());
        let role = &setup.session.cores[0].role;
        let clocks = crate::trace_setup(&crate::TraceSettings { cpu_hz: 170_000_000, ..Default::default() },
            &setup, setup.restored_discovery().as_ref(), role).unwrap();
        assert_eq!(clocks.trace_hz, 170_000_000);
        assert_eq!(clocks.swo_hz, 10_000_000);
    }

    #[test]
    fn saved_discovery_rejects_changed_hardware_and_invalid_cache_without_breaking_setup() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.serial = "fixture".into();
        setup.remember_discovery(&scan_fixture()).unwrap();
        for field in ["serial", "probeKind", "architecture", "board", "device"] {
            let mut changed = setup.clone();
            let mut hardware = serde_json::to_value(&changed.local.hardware).unwrap();
            hardware[field] = "different".into();
            changed.local.hardware = serde_json::from_value(hardware).unwrap();
            assert!(changed.restored_discovery().is_none(), "{field}");
        }
        for invalid in [serde_json::json!({}), serde_json::json!("broken"), {
            let mut saved = setup.session.extra["targetDiscovery"].clone();
            saved["schemaVersion"] = 99.into(); saved
        }, {
            let mut saved = setup.session.extra["targetDiscovery"].clone();
            saved["result"]["hardware"]["schema"] = 99.into(); saved
        }] {
            let mut changed = setup.clone();
            changed.session.extra.insert("targetDiscovery".into(), invalid);
            let state = crate::state::State::new(changed).unwrap();
            assert!(state.view.scan.is_none());
            assert!(!state.view.scan_restored);
        }
        let mut replacement = scan_fixture();
        replacement.hardware.probe_swo_max_hz = Some(6_000_000);
        setup.remember_discovery(&replacement).unwrap();
        assert_eq!(setup.restored_discovery().unwrap().hardware.probe_swo_max_hz, Some(6_000_000));
    }
    #[test]
    fn new_single_core_draft_uses_the_probe_route_without_rewriting_saved_endpoints() {
        let scan = scan_fixture();
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.probe_kind = "stlink".into();
        setup.local.hardware.serial = "fixture".into();
        let mapped = configure_discovered(&setup, &scan).unwrap();
        assert_eq!(mapped.local.cores.values().next().unwrap().endpoint.as_deref(), Some("default"));
        assert_eq!(mapped.session, setup.session);
        let mut recorder_edit = setup.clone();
        recorder_edit.set_recorder_enabled(false);
        let mapped_recorder = configure_discovered(&recorder_edit, &scan).unwrap();
        assert_eq!(mapped_recorder.local.cores, mapped.local.cores);
        assert!(!mapped_recorder.recorder_enabled());
        let mut saved = mapped;
        saved.local.cores.values_mut().next().unwrap().endpoint = Some(scan.attach_candidates[0].core_id.clone());
        assert_eq!(configure_discovered(&saved, &scan).unwrap(), saved);
        let mut partial = scan.clone();
        partial.topology.complete_within_bounds = false;
        assert!(probe_selected_candidate(&setup, &partial).is_none());
        assert_eq!(configure_discovered(&setup, &partial).unwrap(), setup);
        assert_eq!(scan_core(&partial, "default", None), None);
        let mut multiple = scan.clone();
        multiple.attach_candidates.push(scan.attach_candidates[0].clone());
        multiple.attach_candidates[1].core_id = "ap3:0xe000e000".into();
        let mapped = configure_discovered(&setup, &multiple).unwrap();
        assert_eq!(mapped, setup, "two observed CPUs need an explicit project mapping");
        assert_eq!(scan_core(&multiple, "default", None), None);
        multiple.attach_candidates[1].cpuid = Some(42);
        assert_eq!(scan_core(&multiple, "default", scan.attach_candidates[0].cpuid), None);
        setup.local.hardware.architecture = "riscv".into();
        assert!(probe_selected_candidate(&setup, &scan).is_none());
    }

    #[test]
    fn default_binding_preserves_role_images_and_svd_after_scan() {
        let scan=scan_fixture();
        let mut setup=Setup::draft(std::env::temp_dir());
        setup.local.hardware.probe_kind="stlink".into();setup.local.hardware.serial="fixture".into();
        let role=setup.session.cores[0].role.clone();
        setup.local.cores.insert(role.clone(),CoreBinding{endpoint:Some("default".into()),cpuid:scan.attach_candidates[0].cpuid,svd:Some("fixture.svd".into()),..Default::default()});
        let mapped=configure_discovered(&setup,&scan).unwrap();
        assert_eq!(mapped.session,setup.session);
        assert_eq!(mapped.local.cores[&role].svd,setup.local.cores[&role].svd);
        assert_eq!(mapped.local.cores[&role].endpoint.as_deref(),Some("default"));
        let mut ambiguous=scan.clone();ambiguous.attach_candidates.push(scan.attach_candidates[0].clone());
        ambiguous.attach_candidates[1].core_id="ap1:0xe000e000".into();
        assert_eq!(scan_core(&ambiguous,"default",scan.attach_candidates[0].cpuid),None);
    }

    #[test]
    fn single_cpu_assignment_preserves_firmware_chosen_before_discovery() {
        let scan = scan_fixture();
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.serial = "fixture".into();
        let role = setup.session.cores[0].role.clone();
        setup.session.cores[0].images[0].elf = "firmware/application.elf".into();
        setup.local.cores.entry(role.clone()).or_default().svd = Some("device.svd".into());
        let mapped = configure_discovered(&setup, &scan).unwrap();
        assert_eq!(mapped.session, setup.session);
        assert_eq!(mapped.local.cores[&role].endpoint.as_deref(), Some("default"));
        assert_eq!(mapped.local.cores[&role].svd.as_deref(), Some("device.svd"));

        let mut partial = scan.clone();
        partial.topology.complete_within_bounds = false;
        assert_eq!(configure_discovered(&setup, &partial).unwrap(), setup);
        let mut second = setup.session.cores[0].clone();
        second.role = "worker".into();
        setup.session.cores.push(second);
        assert_eq!(configure_discovered(&setup, &scan).unwrap(), setup);
    }
}
