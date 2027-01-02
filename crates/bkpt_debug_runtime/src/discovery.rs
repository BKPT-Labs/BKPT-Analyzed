// SPDX-License-Identifier: GPL-3.0-or-later
//! Match observed hardware to project CPUs without creating firmware or roles.
use crate::config::{CoreBinding, Setup};
use bkpt_client::protocol::discovery::{AttachCandidate, ScanResult};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedDiscovery {
    schema_version: u32,
    scanned_at_unix_ms: Option<u64>,
    architecture: String,
    board: String,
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
            result: scan.clone(),
        };
        self.local.extra.remove("targetDiscovery");
        self.session.extra.insert("targetDiscovery".into(),
            serde_json::to_value(saved).map_err(|error| error.to_string())?);
        Ok(())
    }

    pub fn restored_discovery(&self) -> Option<ScanResult> {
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

/// `default` means the only core. It has a place as soon as a complete scan shows one core.
pub fn scan_core<'a>(scan: &'a ScanResult, endpoint: &str, cpuid: Option<u32>) -> Option<&'a str> {
    if endpoint != "default" {
        return scan.attach_candidates.iter().find(|c| c.core_id == endpoint).map(|c| c.core_id.as_str());
    }
    let [candidate] = scan.attach_candidates.as_slice() else { return None };
    (scan.topology.complete_within_bounds && candidate.available
        && cpuid.is_none_or(|id| candidate.cpuid == Some(id)))
        .then_some(candidate.core_id.as_str())
}

#[derive(Clone, Debug, PartialEq)]
pub enum CpuAnswer {
    Ready,
    /// Toolkit found the CPU and says why a session cannot have it.
    Unavailable(String),
    /// Toolkit knows that the chip has this CPU, and the scan got no answer from it.
    NotReached,
}

/// One CPU of a scanned target, with the identity that Toolkit gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct TargetCpu {
    pub core_id: String,
    pub name: String,
    pub cpuid: Option<u32>,
    pub answer: CpuAnswer,
}

impl TargetCpu {
    /// Two CPUs of one chip can have the same name, so the place is always part of it.
    pub fn title(&self) -> String {
        format!("{} · {}", self.name, self.core_id)
    }
}

/// Every CPU that Toolkit reports for the target, also those that did not answer the scan.
pub fn target_cpus(scan: &ScanResult) -> Vec<TargetCpu> {
    let mut cpus: Vec<_> = scan.attach_candidates.iter().map(|candidate| TargetCpu {
        core_id: candidate.core_id.clone(),
        name: candidate.name.clone(),
        cpuid: candidate.cpuid,
        answer: if candidate.available { CpuAnswer::Ready } else {
            CpuAnswer::Unavailable(candidate.reason.clone().unwrap_or_else(|| "Toolkit gave no reason".into()))
        },
    }).collect();
    for core in scan.debug_profile.iter().flat_map(|profile| &profile.cores) {
        // The profile has no finished core id. This is the one spelling that
        // `Topology::validate` accepts for an access port and its base.
        let core_id = format!("ap{}:{}", core.ap, core.scs_base.to_ascii_lowercase());
        if cpus.iter().all(|cpu| cpu.core_id != core_id) {
            cpus.push(TargetCpu { core_id, name: core.label.clone(), cpuid: None, answer: CpuAnswer::NotReached });
        }
    }
    cpus
}

/// The CPU of the scanned target that a core of the project is bound to.
pub fn bound_cpu(scan: &ScanResult, binding: &CoreBinding) -> Option<TargetCpu> {
    let endpoint = binding.endpoint.as_deref()?;
    let core_id = if endpoint == "default" { scan_core(scan, endpoint, binding.cpuid)? } else { endpoint };
    target_cpus(scan).into_iter().find(|cpu| cpu.core_id == core_id)
}

/// The CPUs of the scanned target that no core of the project is bound to.
pub fn unassigned_cpus(setup: &Setup, scan: &ScanResult) -> Vec<TargetCpu> {
    if setup.uses_simulator()
        || scan.probe.serial != setup.local.hardware.serial
        || scan.probe.kind != setup.local.hardware.probe_kind
    {
        return Vec::new();
    }
    let bound: Vec<_> = setup.local.cores.values().filter_map(|binding| bound_cpu(scan, binding)).collect();
    target_cpus(scan).into_iter().filter(|cpu| bound.iter().all(|used| used.core_id != cpu.core_id)).collect()
}

pub fn probe_selected_candidate<'a>(setup: &Setup, scan: &'a ScanResult) -> Option<&'a AttachCandidate> {
    if setup.uses_simulator()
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
            binding.endpoint = Some(candidate.core_id.clone());
            binding.cpuid = candidate.cpuid;
        }
    }

    let place = setup.local.cores.values().find(|binding| binding.endpoint.as_deref() == Some("default"))
        .and_then(|binding| scan_core(scan, "default", binding.cpuid));
    if let Some(place) = place {
        if setup.local.cores.values().any(|binding| binding.endpoint.as_deref() == Some(place)) {
            return Err("The default core and another configured role refer to the same discovered access path. Remove the duplicate core in Setup before attaching.".into());
        }
        for binding in setup.local.cores.values_mut().filter(|binding| binding.endpoint.as_deref() == Some("default")) {
            binding.endpoint = Some(place.to_owned());
        }
    }
    configure_candidates(&setup, &scan.attach_candidates)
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
    fn a_cpu_that_did_not_answer_keeps_the_identity_toolkit_gives_it() {
        let mut scan = scan_fixture();
        let found = &scan.topology.cores[0];
        scan.debug_profile = Some(serde_json::from_value(serde_json::json!({
            "id":"chip","label":"Chip","confirmed":false,
            "cores":[{"id":"first","label":"First","ap":found.ap,"scsBase":found.scs_base,"discovered":0},
                {"id":"second","label":"Second","ap":3,"scsBase":"0xE000E000","discovered":-1}],
            "reset":{"available":true,"scope":"target","reason":""},
            "swo":{"available":false,"mode":"single-source","clockCore":-1,"reason":""}
        })).unwrap());
        let cpus = target_cpus(&scan);
        assert_eq!(cpus.iter().map(|cpu| (cpu.core_id.as_str(), cpu.name.as_str(), &cpu.answer)).collect::<Vec<_>>(),
            [(found.id.as_str(), "Cortex-M4", &CpuAnswer::Ready), ("ap3:0xe000e000", "Second", &CpuAnswer::NotReached)]);

        let mut setup = Setup::draft(std::env::temp_dir());
        assert!(unassigned_cpus(&setup, &scan).is_empty(), "the scan of another probe says nothing about this target");
        setup.local.hardware.serial = scan.probe.serial.clone();
        assert_eq!(unassigned_cpus(&setup, &scan), cpus);
        let binding = setup.local.cores.entry("application".into()).or_default();
        binding.endpoint = Some("ap3:0xe000e000".into());
        assert_eq!(bound_cpu(&scan, binding).as_ref(), Some(&cpus[1]));
        assert_eq!(unassigned_cpus(&setup, &scan), cpus[..1]);
        scan.attach_candidates[0].available = false;
        scan.attach_candidates[0].reason = Some("nobody could read it".into());
        assert_eq!(target_cpus(&scan)[0].answer, CpuAnswer::Unavailable("nobody could read it".into()));
    }

    #[test]
    fn saved_discovery_rejects_changed_hardware_and_invalid_cache_without_breaking_setup() {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.serial = "fixture".into();
        setup.remember_discovery(&scan_fixture()).unwrap();
        for field in ["serial", "probeKind", "architecture", "board"] {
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
    fn the_only_core_gets_its_place_and_a_saved_place_stays() {
        let scan = scan_fixture();
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.probe_kind = "stlink".into();
        setup.local.hardware.serial = "fixture".into();
        let mapped = configure_discovered(&setup, &scan).unwrap();
        assert_eq!(mapped.local.cores.values().next().unwrap().endpoint.as_deref(), Some("ap0:0xe000e000"));
        assert_eq!(mapped.session, setup.session);
        let mut recorder_edit = setup.clone();
        recorder_edit.set_recorder_enabled(false);
        let mapped_recorder = configure_discovered(&recorder_edit, &scan).unwrap();
        assert_eq!(mapped_recorder.local.cores, mapped.local.cores);
        assert!(!mapped_recorder.recorder_enabled());
        assert_eq!(configure_discovered(&mapped, &scan).unwrap(), mapped);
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
    }

    #[test]
    fn a_saved_default_core_gets_its_place_and_keeps_role_images_and_svd() {
        let scan=scan_fixture();
        let mut setup=Setup::draft(std::env::temp_dir());
        setup.local.hardware.probe_kind="stlink".into();setup.local.hardware.serial="fixture".into();
        let role=setup.session.cores[0].role.clone();
        setup.local.cores.insert(role.clone(),CoreBinding{endpoint:Some("default".into()),cpuid:scan.attach_candidates[0].cpuid,svd:Some("fixture.svd".into()),..Default::default()});
        let mapped=configure_discovered(&setup,&scan).unwrap();
        assert_eq!(mapped.session,setup.session);
        assert_eq!(mapped.local.cores[&role].svd,setup.local.cores[&role].svd);
        assert_eq!(mapped.local.cores[&role].endpoint.as_deref(),Some("ap0:0xe000e000"));
        let mut ambiguous=scan.clone();ambiguous.attach_candidates.push(scan.attach_candidates[0].clone());
        ambiguous.attach_candidates[1].core_id="ap1:0xe000e000".into();
        assert_eq!(scan_core(&ambiguous,"default",scan.attach_candidates[0].cpuid),None);
        assert_eq!(configure_discovered(&setup,&ambiguous).unwrap(),setup,"Toolkit says what it cannot tell apart, and the saved file stays");
        let mut twin=setup.session.cores[0].clone();twin.role="radio".into();
        setup.session.cores.push(twin);
        setup.local.cores.insert("radio".into(),CoreBinding{endpoint:Some("ap0:0xe000e000".into()),..Default::default()});
        assert!(configure_discovered(&setup,&scan).unwrap_err().contains("same discovered access path"));
    }

    #[test]
    fn a_scanned_hart_becomes_the_place_of_the_only_core() {
        let mut scan = scan_fixture();
        let hart = "jtag:0/dtm/dm:0/hart:0";
        scan.probe.kind = "jlink".into();
        (scan.attach_candidates[0].core_id, scan.attach_candidates[0].cpuid) = (hart.into(), None);
        for saved in [None, Some("default")] {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.select_target("riscv", "jlink").unwrap();
            setup.local.hardware.serial = "fixture".into();
            if let Some(saved) = saved {
                setup.local.cores.entry("application".into()).or_default().endpoint = Some(saved.into());
            }
            let mapped = configure_discovered(&setup, &scan).unwrap();
            let binding = &mapped.local.cores[&"application".into()];
            assert_eq!((binding.endpoint.as_deref(), binding.cpuid), (Some(hart), None));
        }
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
        assert_eq!(mapped.local.cores[&role].endpoint.as_deref(), Some("ap0:0xe000e000"));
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
