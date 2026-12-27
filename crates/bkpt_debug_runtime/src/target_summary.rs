// SPDX-License-Identifier: GPL-3.0-or-later
//! Presentation of native observations. Capture admission remains in Toolkit.
use bkpt_client::protocol::{
    capabilities::{CapabilityReport, Evidence, Support},
    discovery::ScanResult,
};
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct CaptureOperations {
    pub profile: bool,
    pub trace: bool,
    pub etm: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct TargetFeature {
    pub label: String,
    pub state: Support,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct TargetCoreSummary {
    pub id: String,
    pub name: String,
    pub ap: u32,
    pub cpuid: Option<String>,
    pub capacities: String,
    pub features: Vec<TargetFeature>,
    pub clock_policy: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct TargetComponentSummary {
    pub id: String,
    pub name: String,
    pub ap: u32,
    pub base: String,
    pub detail: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct TargetSummary {
    pub cores: Vec<TargetCoreSummary>,
    pub components: Vec<TargetComponentSummary>,
    pub sink: String,
    pub limitations: Vec<String>,
}

fn scan_limitations(scan: &ScanResult) -> Vec<String> {
    let topology = &scan.topology;
    let mut rows = Vec::new();
    let mut located = 0;
    let mut record = |mask: u32, location: std::fmt::Arguments<'_>| {
        if mask != 0 {
            located |= mask;
            rows.push(format!("{location} · {}", issue_description(mask)));
        }
    };
    for ap in &topology.access_ports {
        record(ap.issues, format_args!("AP{}", ap.ap));
    }
    for table in &topology.tables {
        let component = &table.component;
        record(table.issues | component.issues, format_args!("AP{} table {}", component.ap, component.base));
    }
    for component in &topology.components {
        record(component.issues, format_args!("AP{} component {}", component.ap, component.base));
    }
    for core in &topology.cores {
        record(core.issues, format_args!("{} ({})", core.name, core.id));
    }
    let unlocated = topology.issues & !located;
    if unlocated != 0 {
        rows.push(issue_description(unlocated));
    }
    rows
}

// Values from the Toolkit target.scan topology contract. Preserve future bits.
fn issue_description(mask: u32) -> String {
    let mut reasons = Vec::new();
    let mut remaining = mask;
    for (flag, reason) in [
        (1, "Read failed"),
        (2, "Invalid component identity"),
        (4, "Scan limit reached"),
        (8, "Unsupported ROM table format"),
        (16, "Probe transport state could not be restored"),
        (32, "Cycle in ROM tables"),
        (64, "Scan deferred because an access prerequisite was unmet"),
    ] {
        if mask & flag != 0 {
            reasons.push(reason.to_owned());
            remaining &= !flag;
        }
    }
    if remaining != 0 {
        reasons.push(format!("Unrecognized scanner flags 0x{remaining:X}"));
    }
    reasons.join(", ")
}

pub fn target_summary(
    scan: &ScanResult,
    current: Option<&CapabilityReport>,
    operations: &CaptureOperations,
) -> TargetSummary {
    summarize_scan(scan, current, operations, ScanUse::Capture)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanUse {
    Capture,
    Device,
    RestoredBeforeNegotiation,
}

fn summarize_scan(scan: &ScanResult, current: Option<&CapabilityReport>, operations: &CaptureOperations, usage: ScanUse) -> TargetSummary {
    let components: Vec<_> = scan.topology.components.iter().map(|c| {
        let hardware=scan.hardware.components.iter().find(|h| h.component_id == c.id);
        let mut name=hardware.map(|h|h.kind.clone()).filter(|s| !s.is_empty()).unwrap_or(c.id.clone());
        // Legacy SCS part IDs are shared by M4 and M7. Use the core identity
        // observed on this exact access path instead of treating the IP label as a CPU.
        if name.starts_with("SCS") {
            if let Some(core)=scan.topology.cores.iter().find(|core|core.ap==c.ap && core.scs_base==c.base) {
                name=format!("SCS ({})",core.name);
            }
        }
        if name.starts_with("ETM") && hardware.is_some_and(|h| h.etm_idr0.is_some()) {
            name.push_str(" (v4)");
        }
        TargetComponentSummary { id:c.id.clone(), name, ap:c.ap, base:c.base.clone(),
            detail:format!("Class {} · designer 0x{:03X} · part 0x{:03X}\nDEVARCH {} · DEVTYPE 0x{:02X} · DEVID {}\nAffinity {} · issues 0x{:X}{}",c.class,c.designer,c.part,c.devarch,c.devtype,c.devid,c.affinity.as_deref().unwrap_or("unobserved"),c.issues,hardware.map(|h|format!("\nObservation: {:?}{}{}",h.reason,h.capacity_bytes.map(|n|format!(" · {n} bytes")).unwrap_or_default(),h.address_comparator_pairs.map(|n|format!(" · {n} ETM address comparator pairs")).unwrap_or_default())).unwrap_or_default()) }
    }).collect();
    let sink_names: Vec<_> = components
        .iter()
        .filter(|c| c.name.contains("ETF") || c.name.contains("ETR") || c.name.contains("ETB"))
        .map(|c| c.name.clone())
        .collect();
    let sink = if !sink_names.is_empty() {
        sink_names.join(" / ")
    } else if scan.topology.complete_within_bounds {
        "none".into()
    } else {
        "unobserved (scan incomplete)".into()
    };
    let cores=scan.topology.cores.iter().map(|core| {
        let hardware=scan.hardware.cores.iter().find(|h|h.core_id == core.id);
        let shared_ap = scan.topology.cores.iter().filter(|c| c.ap == core.ap).count() > 1;
        let present=|kind:&str| components.iter().any(|c| c.ap==core.ap && c.name.starts_with(kind));
        let scoped_itm = if !present("ITM") {
            scan.topology.complete_within_bounds.then_some(false)
        } else if !shared_ap { Some(true) } else { None };
        let itm_seen = if usage == ScanUse::Capture { present("ITM").then_some(true) } else { scoped_itm };
        let facts=hardware.map(|h| &h.dwt);
        let caps=current.and_then(|r|r.cores.iter().find(|c|c.core_id==core.id || (scan.topology.cores.len()==1 && c.core_id=="default")))
            .or_else(||scan.capabilities.cores.iter().find(|c|c.core_id==core.id));
        let observed=|label:&str,key:&str,seen:Option<bool>,reason:&str| {
            let operation = match key { "pc_sampling" => Some((operations.profile, "profile.start")),
                "hardware_trace" | "swo_itm" => Some((operations.trace, "trace.start")),
                "etm" => Some((operations.etm, "ETM discovery, capture and history operations")), _ => None };
            if let Some((false, name)) = operation {
                if usage == ScanUse::RestoredBeforeNegotiation {
                    return TargetFeature { label:label.into(),state:Support::Unknown,reason:"Saved hardware scan. Toolkit operation support has not been checked yet.".into() };
                }
                return TargetFeature {label:label.into(),state:Support::Unsupported,reason:format!("Toolkit does not advertise {name}; select a compatible Toolkit build.")};
            }
            if key == "etm" {
                // Never promote a source component to capture support. Scan's
                // capability includes receiver/backend/route qualification.
                // A limit of Toolkit itself says nothing about the chip.
                let cap = caps.and_then(|c| c.features.get(key))
                    .filter(|c| c.state != Support::Unknown && !(c.state == Support::Unsupported && matches!(c.evidence, Evidence::Toolkit)))
                    .or_else(|| scan.capabilities.cores.iter().find(|c| c.core_id == core.id).and_then(|c| c.features.get(key)));
                return TargetFeature { label: label.into(), state: cap.map_or(Support::Unknown, |c| c.state.clone()), reason: cap.map_or_else(|| reason.into(), |c| c.reason.clone()) };
            }
            let scoped_feature = usage == ScanUse::Capture || label == "DWT data watch" || key == "pc_sampling";
            if let Some(cap)=caps.and_then(|c|c.features.get(key)).filter(|c|c.state==Support::Unsupported || (scoped_feature && c.state==Support::Supported && seen!=Some(false))) {
                return TargetFeature {label:label.into(),state:cap.state.clone(),reason:cap.reason.clone()};
            }
            TargetFeature {label:label.into(),state:match seen {Some(true)=>Support::Supported,Some(false)=>Support::Unsupported,None=>Support::Unknown},reason:reason.into()}
        };
        let packets=facts.and_then(|d|d.trace_packets);
        let receiver = scan.hardware.probe_swo_max_hz.map(|hz| hz > 0);
        let swo = |requirements: &[Option<bool>]| {
            let route = if usage == ScanUse::Capture {
                // Keep the capture preflight on DWT feature bits. Toolkit checks the route at start.
                [Some(true), Some(true)]
            } else {
                [receiver, scoped_itm]
            };
            let mut values = route.into_iter().chain(requirements.iter().copied());
            if values.clone().any(|value| value == Some(false)) { Some(false) }
            else if values.all(|value| value == Some(true)) { Some(true) }
            else { None }
        };
        let comparators=facts.and_then(|d|d.comparators);
        let features=vec![
            observed("PC sampling (probe)","pc_sampling",(present("DWT") && (!shared_ap || usage == ScanUse::Capture || facts.is_some_and(|d|d.ctrl.is_some()))).then_some(true),"Probe PC sampling uses DWT. Capture state and retained samples are shown in PC Sampling."),
            observed("DWT data watch","hardware_trace",comparators.and_then(|n| if n==0 {Some(false)} else {(itm_seen == Some(true) || !sink_names.is_empty()).then_some(true)}),"Comparator capacity and trace transport; allocation is checked at capture start."),
            observed("PC sampling on-chip (SWO)","hardware_trace",swo(&[packets,facts.and_then(|d|d.cycle_counter)]),"Requires a probe SWO receiver, ITM, DWT trace packets and a cycle counter."),
            observed("Exception trace","hardware_trace",swo(&[packets]),"Requires a probe SWO receiver, ITM and DWT trace packets."),
            observed("Data trace (comparators)","hardware_trace",swo(&[packets,comparators.map(|n|n>0)]),"Requires a probe SWO receiver, ITM, DWT trace packets and a comparator."),
            observed("Event counters","hardware_trace",swo(&[packets,facts.and_then(|d|d.profiling_counters)]),"Requires a probe SWO receiver, ITM, DWT trace packets and profiling counters."),
            observed("ITM console","swo_itm",if usage == ScanUse::Capture {itm_seen} else {swo(&[])},"Requires a probe SWO receiver and an observed ITM source."),
            observed("ETM trace","etm",None,"ETM capture qualification is unreported; source presence alone does not prove a supported receiver and route."),
        ];
        let capacities=hardware.map(|h|format!("FPB{} · {} code / {} literal slots · DWT {} slots", h.fpb.revision.map(|n|format!("v{}",n+1)).unwrap_or_default(),h.fpb.code_comparators.map(|n|n.to_string()).unwrap_or("?".into()),h.fpb.literal_comparators.map(|n|n.to_string()).unwrap_or("?".into()),h.dwt.comparators.map(|n|n.to_string()).unwrap_or("?".into()))).unwrap_or("Hardware capacity unobserved".into());
        let clock_policy=hardware.map(|h|format!("{} · {}{}",h.trace_policy.row.as_deref().unwrap_or("No catalog clock policy"),h.trace_policy.reason,h.trace_policy.swo_clock_multiplier.zip(h.trace_policy.swo_clock_divisor).map(|(m,d)|format!(" · trace clock = core × {m}/{d}")).unwrap_or_default())).unwrap_or_default();
        TargetCoreSummary{id:core.id.clone(),name:core.name.clone(),ap:core.ap,cpuid:core.cpuid.clone(),capacities,features,clock_policy}
    }).collect();
    TargetSummary {
        cores,
        components,
        sink,
        limitations: scan_limitations(scan),
    }
}

impl crate::Snapshot {
    /// Shared Targets/capture/automation presentation. This does not alter
    /// admission capabilities or prevent a later explicit hardware discovery.
    pub fn target_summary(
        &self,
        setup: Option<&crate::config::Setup>,
        selected: Option<&bkpt_debug_model::config::CoreRole>,
    ) -> Option<TargetSummary> {
        let scan = self.scan.as_ref()?;
        let usage = if self.scan_restored && self.toolkit_identity.is_none() {
            ScanUse::RestoredBeforeNegotiation
        } else { ScanUse::Device };
        let mut summary = summarize_scan(
            scan,
            self.target_capabilities
                .as_ref()
                .filter(|_| self.connection.is_some()),
            &self.capture_operations,
            usage,
        );
        for core in &mut summary.cores {
            let feature = core
                .features
                .iter_mut()
                .find(|f| f.label == "ETM trace")
                .unwrap();
            let unknown = |feature: &mut TargetFeature, reason: String| {
                feature.state = Support::Unknown;
                feature.reason = reason;
            };
            let Some(setup) = setup.filter(|s| {
                s.local.hardware.serial == scan.probe.serial
                    && s.local.hardware.probe_kind == scan.probe.kind
            }) else {
                // Implementation availability applies to every probe. Hardware
                // evidence from another probe does not.
                if self.capture_operations.etm {
                    unknown(feature, "Select the scanned probe to qualify this ETM capture path; these component observations belong to a different or unbound probe.".into());
                }
                continue;
            };
            // With a Toolkit that can name every core, each one has a recorder of its own.
            let names_cores = setup.probe_support().is_some_and(|probe| probe.explicit_cores);
            let connected = self.connection.as_ref().and_then(|c| {
                if names_cores {
                    c.cores().values().find(|connected| connected.endpoint == core.id
                        || connected.endpoint == "default" && scan.topology.cores.len() == 1)
                } else {
                    (c.cores().len() == 1)
                        .then(|| c.cores().values().next())
                        .flatten()
                }
            });
            // The user still has to hear why this core records nothing.
            let refusal = connected.and_then(|connected| self.target_capabilities.as_ref()?.cores.iter()
                    .find(|core| core.core_id == connected.endpoint)?.features.get("etm"))
                .filter(|etm| etm.state == bkpt_client::protocol::capabilities::Support::Unsupported
                    && matches!(etm.evidence, Evidence::Toolkit));
            if let Some(refusal) = refusal {
                if feature.state != Support::Unsupported { unknown(feature, refusal.reason.clone()); }
                continue;
            }
            if !names_cores {
                // An older Toolkit takes one core, which the probe picks, with one ELF.
                let configured: Vec<_> = setup
                    .session
                    .cores
                    .iter()
                    .filter(|c| selected.is_none_or(|r| r == &c.role))
                    .collect();
                let applicable = if let Some(connected) = connected {
                    connected.endpoint == "default" && connected.artifacts.len() == 1
                } else if self.connection.is_none() && configured.len() == 1 {
                    configured[0].images.len() == 1
                        && setup
                            .local
                            .cores
                            .get(&configured[0].role)
                            .is_some_and(|b| b.endpoint.as_deref() == Some("default"))
                } else {
                    false
                };
                if !applicable || scan.topology.cores.len() != 1 {
                    if feature.state != Support::Unsupported {
                        unknown(feature, "This Toolkit records the instructions of one core that the probe picks, with one ELF. This is an endpoint/image configuration limit, not evidence that the ETM hardware is absent.".into());
                    }
                    continue;
                }
            }
            // Operation support and source qualification do not depend on
            // capture totals, ownership, armed state or retained recordings.
            if !self.capture_operations.etm {
                continue;
            }
            let capture = connected.and_then(|connected| self.history.captures.get(&connected.role));
            let context = capture.and_then(|capture| capture.status_context.as_ref()).filter(|context| {
                context.session.is_some()
                    && context.current(self.connection.as_ref())
                    && connected.is_some_and(|c| c.role == context.role)
            });
            let Some(status) = context.and(capture).and_then(|capture| capture.status.as_ref()) else {
                continue;
            };
            let source = &status.native.source;
            // A current discovery can fail before locating a source (ROM walk
            // or access preparation). That cannot preserve an earlier green;
            // it also cannot prove the hardware is absent.
            if source.ap < 0
                || bkpt_client::protocol::operations::address(&source.base).ok() == Some(0)
            {
                if feature.state != Support::Unsupported {
                    unknown(
                        feature,
                        format!(
                            "Current ETM discovery could not identify this core's source: {}",
                            status
                                .native
                                .error
                                .as_deref()
                                .unwrap_or("source identity is unavailable")
                        ),
                    );
                }
                continue;
            }
            let matching_source = scan.topology.components.iter().any(|c| {
                c.ap as i32 == source.ap
                    && bkpt_client::protocol::operations::address(&c.base).ok()
                        == bkpt_client::protocol::operations::address(&source.base).ok()
                    && scan
                        .hardware
                        .components
                        .iter()
                        .any(|h| h.component_id == c.id && h.kind.starts_with("ETM"))
            });
            if !matching_source {
                continue;
            }
            if status.native.available {
                feature.state = Support::Supported;
                feature.reason = "ETM discovery qualified this core's source, receiver and route for the current ELF context; capture may be off or have no observations yet.".into();
            } else if feature.state != Support::Unsupported {
                unknown(
                    feature,
                    format!(
                        "Current ETM discovery did not qualify this source: {}",
                        status
                            .native
                            .error
                            .as_deref()
                            .unwrap_or("receiver or route is unavailable")
                    ),
                );
            }
        }
        Some(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn etm_feature(snapshot: &crate::Snapshot, setup: &crate::config::Setup) -> TargetFeature {
        snapshot
            .target_summary(Some(setup), None)
            .unwrap()
            .cores
            .remove(0)
            .features
            .remove(7)
    }

    #[test]
    fn partial_scan_locates_deferred_tables_and_preserves_other_flags() {
        let mut scan = crate::discovery::scan_fixture();
        assert!(scan_limitations(&scan).is_empty());
        scan.topology.complete_within_bounds = false;
        scan.topology.issues = 64 | 1 | 0x100;
        let mut component = scan.topology.components[0].clone();
        component.ap = 5;
        component.base = "0x12340000".into();
        scan.topology.tables = vec![bkpt_client::protocol::discovery::Table {
            source: "rom".into(), component, issues: 64,
        }];
        scan.topology.access_ports[3].issues = 1;
        let summary = target_summary(&scan, None, &CaptureOperations::default());
        assert_eq!(summary.limitations, [
            "AP3 · Read failed",
            "AP5 table 0x12340000 · Scan deferred because an access prerequisite was unmet",
            "Unrecognized scanner flags 0x100",
        ]);
        assert!(summary.sink.starts_with("unobserved"));
    }

    #[test]
    fn swo_features_require_receiver_and_core_evidence() {
        let mut scan = crate::discovery::scan_fixture();
        let operations = CaptureOperations { trace: true, ..Default::default() };
        let exception_state = |scan: &ScanResult| {
            summarize_scan(scan, None, &operations, ScanUse::Device).cores.remove(0).features.into_iter()
                .find(|feature| feature.label == "Exception trace").unwrap().state
        };
        assert_eq!(exception_state(&scan), Support::Unsupported);
        scan.topology.complete_within_bounds = false;
        assert_eq!(exception_state(&scan), Support::Unknown);
        let mut component = scan.topology.components[0].clone();
        component.id = "ap0:0xe0000000".into();
        component.base = "0xe0000000".into();
        let mut hw = scan.hardware.components[0].clone();
        hw.component_id = component.id.clone();
        hw.kind = "ITM".into();
        scan.hardware.components.push(hw);
        scan.topology.components.push(component);
        assert_eq!(exception_state(&scan), Support::Supported);
        scan.hardware.probe_swo_max_hz = None;
        assert_eq!(exception_state(&scan), Support::Unknown);
        scan.hardware.probe_swo_max_hz = Some(24_000_000);
        let mut peer = scan.topology.cores[0].clone();
        peer.id = "ap0:0xe100e000".into();
        peer.scs_base = "0xe100e000".into();
        scan.topology.cores.push(peer);
        assert_eq!(exception_state(&scan), Support::Unknown);
        let capture_pc = target_summary(&scan, None, &operations).cores.remove(0).features.remove(2);
        assert_eq!(capture_pc.state, Support::Supported);
    }

    #[test]
    fn saved_scan_waits_for_toolkit_before_reporting_missing_operations() {
        let (mut snapshot, setup) = etm_fixture();
        snapshot.scan_restored = true;
        snapshot.capture_operations = CaptureOperations::default();
        let report = snapshot.target_summary(Some(&setup), None).unwrap();
        assert!(report.cores[0].features.iter().all(|feature| feature.state == Support::Unknown));
        snapshot.scan_restored = false;
        let report = snapshot.target_summary(Some(&setup), None).unwrap();
        assert!(report.cores[0].features.iter().all(|feature| feature.state == Support::Unsupported));
    }

    fn etm_fixture() -> (crate::Snapshot, crate::config::Setup) {
        let mut scan = crate::discovery::scan_fixture();
        let mut component = scan.topology.components[0].clone();
        component.id = "ap0:0xe0041000".into();
        component.base = "0xe0041000".into();
        scan.topology.components.push(component);
        let mut hardware = scan.hardware.components[0].clone();
        hardware.component_id = "ap0:0xe0041000".into();
        hardware.kind = "ETM".into();
        scan.hardware.components.push(hardware);
        scan.capabilities = serde_json::from_value(serde_json::json!({"target":{},"cores":[{
            "core_id":"ap0:0xe000e000","features":{"etm":{"state":"supported","code":"etm_scan_qualified",
                "reason":"Readable source, receiver and catalog route","evidence":"native_scan","operations":["etm.discover","etm.arm"]}}}]})).unwrap();
        let mut setup = crate::config::Setup::draft(std::env::temp_dir());
        setup.local.hardware.serial = "fixture".into();
        setup.local.cores.insert(
            setup.session.cores[0].role.clone(),
            crate::config::CoreBinding {
                endpoint: Some("default".into()),
                ..Default::default()
            },
        );
        let snapshot = crate::Snapshot {
            scan: Some(scan),
            capture_operations: CaptureOperations {
                profile: true,
                trace: true,
                etm: true,
            },
            ..Default::default()
        };
        (snapshot, setup)
    }

    fn capture(snapshot: &mut crate::Snapshot) -> &mut crate::HistoryCapture {
        snapshot.history.captures.entry("application".into()).or_default()
    }

    fn live_etm(snapshot: &mut crate::Snapshot, setup: &crate::config::Setup) {
        use bkpt_debug_model::{CoreState, DebugSession, RunState};
        let role = setup.session.cores[0].role.clone();
        let identities: std::collections::BTreeMap<bkpt_debug_model::config::ImageId, String> =
            [("app".into(), "build-identity".into())].into();
        let mut model = DebugSession::new(setup.session.clone()).unwrap();
        model
            .connect(
                "session".into(),
                0,
                vec![CoreState {
                    role: role.clone(),
                    endpoint: "default".into(),
                    state: RunState::Halted,
                    state_revision: 1,
                    stop_id: 1,
                    source_revision: 1,
                    artifacts: identities.clone(),
                    capabilities: Default::default(),
                }],
            )
            .unwrap();
        snapshot.connection = model.connection().cloned();
        capture(snapshot).context = Some(crate::SymbolContext {
            role,
            session: Some("session".into()),
            source_revision: Some(1),
            identities,
        });
        let context = capture(snapshot).context.clone();
        capture(snapshot).status_context = context;
        capture(snapshot).status = Some(serde_json::from_value(serde_json::json!({
            "native":{"schema":1,"owned_cleanup":1,"state":"off","frozen":false,"available":true,"cleanup_pending":false,"error":null,
                "sinks":{"etf":true,"etr":false},"catalog":{"rev":17,"row":"fixture","backend":"coresight-tmc"},
                "source":{"architecture":"ETMv4","ap":0,"base":"0xe0041000","idr0":"0x080006e1","idr1":"0","idr2":"0"},
                "sink":{"kind":"none","ap":0,"base":"0"},"route":{"funnel_input":0,"replicator_block_port":-1,"verification":"qualified"},
                "buffer":{"base":"0","capacity":0,"bytes_used":0,"rwp":"0","wrapped":false,"status":"0","mem_error":false},
                "policies":{"requires_elf_reservation":false,"advanced_override":false,"buffer_symbols":{"start":null,"end":null},"allowed_buffer_regions":[]}},
            "owned":false,"output":null,"decode":{"on":[]},"last_auto":null
        })).unwrap());
    }

    #[test]
    fn two_cores_of_the_same_type_each_have_their_own_recorder() {
        use bkpt_debug_model::{CoreState, DebugSession, RunState};
        let (mut snapshot, mut setup) = etm_fixture();
        let scan = snapshot.scan.as_mut().unwrap();
        let mut twin = scan.topology.cores[0].clone();
        (twin.id, twin.ap) = ("ap3:0xe000e000".into(), 3);
        scan.topology.cores.push(twin);
        let mut twin = scan.capabilities.cores[0].clone();
        twin.core_id = "ap3:0xe000e000".into();
        scan.capabilities.cores.push(twin);
        let mut twin = scan.hardware.cores[0].clone();
        twin.core_id = "ap3:0xe000e000".into();
        scan.hardware.cores.push(twin);
        let mut twin = setup.session.cores[0].clone();
        twin.role = "radio".into();
        live_etm(&mut snapshot, &setup);
        let live = capture(&mut snapshot).clone();
        setup.session.cores.push(twin);
        for reversed in [false, true] {
            if reversed { setup.session.cores.reverse(); }
            let mut model = DebugSession::new(setup.session.clone()).unwrap();
            model.connect("session".into(), 0, [("application", "ap3:0xe000e000"), ("radio", "ap0:0xe000e000")].map(|(role, endpoint)| CoreState {
                role: role.into(), endpoint: endpoint.into(), state: RunState::Running, state_revision: 1, stop_id: 1, source_revision: 1,
                artifacts: live.context.as_ref().unwrap().identities.clone(), capabilities: Default::default(),
            }).into()).unwrap();
            snapshot.connection = model.connection().cloned();
            for (role, ap, works) in [("application", 3, true), ("radio", 0, false)] {
                let mut capture = live.clone();
                capture.context.as_mut().unwrap().role = role.into();
                capture.status_context = capture.context.clone();
                let native = &mut capture.status.as_mut().unwrap().native;
                native.source.ap = ap;
                native.available = works;
                native.error = (!works).then(|| "no trace memory left".to_owned());
                snapshot.history.captures.insert(role.into(), capture);
            }
            setup.probes = crate::ProbeFacts::new(vec![bkpt_client::protocol::capabilities::ProbeSupport {
                kind: "stlink".into(), architectures: vec!["cortex-m".into()], scan: true, trace_scan: true, explicit_cores: true, vendor_library: false,
            }]);
            let etm = |snapshot: &crate::Snapshot, setup: &crate::config::Setup, index: usize| {
                snapshot.target_summary(Some(setup), None).unwrap().cores.remove(index).features.remove(7)
            };
            assert_eq!(etm(&snapshot, &setup, 1).state, Support::Supported, "ap3 is the core 'application'");
            let refused = etm(&snapshot, &setup, 0);
            assert!(refused.state != Support::Supported && refused.reason.contains("no trace memory left"), "{refused:?}");
            // A limit of Toolkit itself keeps its own words and is no fact about the chip.
            snapshot.target_capabilities = Some(serde_json::from_value(serde_json::json!({"target":{},"cores":[{"core_id":"ap3:0xe000e000",
                "features":{"etm":{"state":"unsupported","code":"several_images","reason":"one ELF for now","evidence":"toolkit","operations":[]}}}]})).unwrap());
            let limited = etm(&snapshot, &setup, 1);
            assert!(limited.state == Support::Unknown && limited.reason == "one ELF for now", "{limited:?}");
            snapshot.target_capabilities = None;
            // An older Toolkit records the one core that the probe picks.
            setup.probes = Default::default();
            assert_eq!(etm(&snapshot, &setup, 1).state, Support::Unknown);
        }
    }

    #[test]
    fn etm_requires_qualification_and_implementation_not_just_a_source() {
        let (mut snapshot, setup) = etm_fixture();
        assert_eq!(etm_feature(&snapshot, &setup).state, Support::Supported);
        assert!(
            capture(&mut snapshot).status.is_none(),
            "qualification needs no capture"
        );
        snapshot.capture_operations.etm = false;
        let feature = etm_feature(&snapshot, &setup);
        assert_eq!(feature.state, Support::Unsupported);
        assert!(feature.reason.contains("does not advertise"));
        snapshot.capture_operations.etm = true;
        let cap = snapshot.scan.as_mut().unwrap().capabilities.cores[0]
            .features
            .get_mut("etm")
            .unwrap();
        cap.state = Support::Unsupported;
        cap.reason =
            "No supported on-chip receiver backend; detected ETM-M4 source alone is insufficient"
                .into();
        let summary = snapshot.target_summary(Some(&setup), None).unwrap();
        assert_eq!(summary.cores[0].features[7].state, Support::Unsupported);
        assert!(summary.components.iter().any(|c| c.name == "ETM"));
        snapshot.scan.as_mut().unwrap().capabilities.cores.clear();
        assert_eq!(
            etm_feature(&snapshot, &setup).state,
            Support::Unknown,
            "older Toolkit source-only evidence must not turn green"
        );
    }

    #[test]
    fn unavailable_discovery_preserves_a_known_missing_backend() {
        let (mut snapshot, setup) = etm_fixture();
        let cap = snapshot.scan.as_mut().unwrap().capabilities.cores[0]
            .features
            .get_mut("etm")
            .unwrap();
        cap.state = Support::Unsupported;
        cap.reason = "No supported receiver backend in the matched catalog".into();
        live_etm(&mut snapshot, &setup);
        for source_ap in [0, -1] {
            let native = &mut capture(&mut snapshot).status.as_mut().unwrap().native;
            native.available = false;
            native.source.ap = source_ap;
            native.error = Some("The matched catalog row has no ETM History policy".into());
            let feature = etm_feature(&snapshot, &setup);
            assert_eq!(feature.state, Support::Unsupported);
            assert!(feature.reason.contains("receiver backend"));
        }
    }

    #[test]
    fn etm_selection_limits_are_not_misreported_as_missing_hardware() {
        let (snapshot, setup) = etm_fixture();
        for scenario in 0..4 {
            let mut setup = setup.clone();
            match scenario {
                0 => {
                    setup.local.cores.values_mut().next().unwrap().endpoint =
                        Some("ap0:0xe000e000".into())
                }
                1 => {
                    let mut image = setup.session.cores[0].images[0].clone();
                    image.id = "secure".into();
                    setup.session.cores[0].images.push(image);
                }
                2 => {
                    let mut core = setup.session.cores[0].clone();
                    core.role = "other".into();
                    setup.session.cores.push(core);
                }
                3 => setup.local.hardware.serial = "different-probe".into(),
                _ => unreachable!(),
            }
            let feature = etm_feature(&snapshot, &setup);
            assert_eq!(feature.state, Support::Unknown, "scenario {scenario}");
            assert!(feature.reason.contains(if scenario == 3 {
                "different or unbound probe"
            } else {
                "configuration limit"
            }));
        }
    }

    #[test]
    fn refusal_reasons_keep_their_probe_and_implementation_scope() {
        let (mut snapshot, mut setup) = etm_fixture();
        let cap = snapshot.scan.as_mut().unwrap().capabilities.cores[0]
            .features
            .get_mut("etm")
            .unwrap();
        cap.state = Support::Unsupported;
        cap.reason = "No supported receiver backend".into();
        setup.local.cores.values_mut().next().unwrap().endpoint = Some("ap0:0xe000e000".into());
        assert_eq!(etm_feature(&snapshot, &setup).state, Support::Unsupported);
        assert!(
            etm_feature(&snapshot, &setup)
                .reason
                .contains("receiver backend")
        );
        setup.local.hardware.serial = "different-probe".into();
        assert_eq!(
            etm_feature(&snapshot, &setup).state,
            Support::Unknown,
            "another probe cannot inherit this hardware refusal"
        );
        snapshot.capture_operations.etm = false;
        assert_eq!(
            etm_feature(&snapshot, &setup).state,
            Support::Unsupported,
            "missing Toolkit operations apply to every probe"
        );
        assert!(
            etm_feature(&snapshot, &setup)
                .reason
                .contains("does not advertise")
        );
    }

    #[test]
    fn current_discovery_removes_stale_green_without_borrowing_another_source_context() {
        let (mut snapshot, setup) = etm_fixture();
        live_etm(&mut snapshot, &setup);
        assert_eq!(etm_feature(&snapshot, &setup).state, Support::Supported);
        let native = &mut capture(&mut snapshot).status.as_mut().unwrap().native;
        native.available = false;
        native.error = Some("Sink access failed".into());
        let feature = etm_feature(&snapshot, &setup);
        assert_eq!(feature.state, Support::Unknown);
        assert!(feature.reason.contains("Sink access failed"));
        let mut unavailable_source = snapshot.clone();
        let native = &mut capture(&mut unavailable_source).status.as_mut().unwrap().native;
        native.source.ap = -1;
        native.source.base = "0x00000000".into();
        native.error = Some("CoreSight ROM walk failed".into());
        let feature = etm_feature(&unavailable_source, &setup);
        assert_eq!(feature.state, Support::Unknown);
        assert!(feature.reason.contains("CoreSight ROM walk failed"));
        // Only a current same-source result can override scan qualification.
        for scenario in 0..5 {
            let mut stale = snapshot.clone();
            match scenario {
                0 => {
                    capture(&mut stale).status_context.as_mut().unwrap().session =
                        Some("old-session".into())
                }
                1 => {
                    capture(&mut stale).status_context
                        .as_mut()
                        .unwrap()
                        .source_revision = Some(2)
                }
                2 => {
                    capture(&mut stale).status_context
                        .as_mut()
                        .unwrap()
                        .identities
                        .insert("app".into(), "other-build".into());
                }
                3 => capture(&mut stale).status_context.as_mut().unwrap().role = "other-core".into(),
                4 => capture(&mut stale).status.as_mut().unwrap().native.source.ap = 3,
                _ => unreachable!(),
            }
            assert_eq!(
                etm_feature(&stale, &setup).state,
                Support::Supported,
                "scenario {scenario}: retained foreign status cannot override this scan"
            );
        }
        snapshot.scan.as_mut().unwrap().capabilities.cores.clear();
        capture(&mut snapshot).status.as_mut().unwrap().native.available = true;
        assert_eq!(
            etm_feature(&snapshot, &setup).state,
            Support::Supported,
            "current explicit discovery can qualify previously unknown evidence while off"
        );
        capture(&mut snapshot).status_context
            .as_mut()
            .unwrap()
            .source_revision = Some(2);
        let context = capture(&mut snapshot).status_context.clone();
        capture(&mut snapshot).context = context;
        capture(&mut snapshot).context.as_mut().unwrap().source_revision = Some(1);
        assert_eq!(
            etm_feature(&snapshot, &setup).state,
            Support::Unknown,
            "a later image revision cannot borrow earlier discovery support"
        );
    }

    #[tokio::test]
    async fn negotiated_transport_publishes_etm_operation_support() {
        use bkpt_client::{Options, connect, protocol};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut state = crate::tests::state().await;
        assert!(state.snapshot().capture_operations.etm);
        for missing in ["etm.discover", "etm.arm", "etm.read"] {
            let (ours, peer) = tokio::io::duplex(protocol::MAX_MESSAGE_BYTES * 2);
            let (read, write) = tokio::io::split(ours);
            let connecting = tokio::spawn(connect(read, write, Options::default()));
            let (read, mut write) = tokio::io::split(peer);
            let mut lines = BufReader::new(read).lines();
            write
                .write_all(format!("{}\n", protocol::hello()).as_bytes())
                .await
                .unwrap();
            let init: serde_json::Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let operations: Vec<_> = protocol::operations()
                .into_iter()
                .filter(|op| op["name"] != missing)
                .collect();
            write.write_all(format!("{}\n", serde_json::json!({"id":init["id"],"ok":true,"result":{"initialized":true,"capabilities":operations}})).as_bytes()).await.unwrap();
            let connection = connecting.await.unwrap().unwrap();
            state.new_transport(connection.client.capabilities().clone());
            assert!(
                !state.snapshot().capture_operations.etm,
                "missing {missing}"
            );
            assert!(state.snapshot().capture_operations.profile);
            assert!(state.snapshot().capture_operations.trace);
            connection.close().await;
        }
    }
    #[test]
    fn probe_support_is_independent_of_capture_history_but_requires_implementation() {
        let mut scan = crate::discovery::scan_fixture();
        let mut component = scan.topology.components[0].clone();
        component.id = "dwt".into();
        scan.topology.components.push(component);
        let mut hardware = scan.hardware.components[0].clone();
        hardware.component_id = "dwt".into();
        hardware.kind = "DWT".into();
        scan.hardware.components.push(hardware);
        let mut current: CapabilityReport = serde_json::from_value(serde_json::json!({"target":{},"cores":[{
            "core_id":"ap0:0xe000e000","features":{"pc_sampling":{"state":"unknown","code":"samples_not_observed",
                "reason":"No samples observed yet","evidence":"unobserved","operations":["profile.start"]}}}]})).unwrap();
        let feature = |current: &CapabilityReport, profile| {
            target_summary(
                &scan,
                Some(current),
                &CaptureOperations {
                    profile,
                    trace: true,
                    etm: true,
                },
            )
            .cores
            .remove(0)
            .features
            .remove(0)
        };
        assert_eq!(feature(&current, true).state, Support::Supported);
        assert!(feature(&current, true).reason.contains("Capture state"));
        assert_eq!(feature(&current, false).state, Support::Unsupported);
        current.cores[0]
            .features
            .get_mut("pc_sampling")
            .unwrap()
            .state = Support::Unsupported;
        current.cores[0]
            .features
            .get_mut("pc_sampling")
            .unwrap()
            .reason = "Native profile channel is missing".into();
        assert_eq!(feature(&current, true).state, Support::Unsupported);
        assert!(
            feature(&current, true)
                .reason
                .contains("channel is missing")
        );
    }
    #[test]
    fn observations_keep_capacity_component_identity_and_incomplete_evidence() {
        let mut scan = crate::discovery::scan_fixture();
        let summary = target_summary(
            &scan,
            None,
            &CaptureOperations {
                profile: true,
                trace: true,
                etm: true,
            },
        );
        assert!(
            summary.cores[0]
                .capacities
                .contains("FPBv1 · 6 code / 2 literal slots · DWT 4 slots")
        );
        assert_eq!(summary.components[0].name, "SCS (Cortex-M4)");
        assert_eq!(summary.components[0].base, "0xe000e000");
        assert_eq!(summary.sink, "none");
        scan.topology.complete_within_bounds = false;
        assert!(
            target_summary(
                &scan,
                None,
                &CaptureOperations {
                    profile: true,
                    trace: true,
                    etm: true
                }
            )
            .sink
            .starts_with("unobserved")
        );
        scan.hardware.cores[0].dwt.trace_packets = Some(false);
        let summary = target_summary(
            &scan,
            None,
            &CaptureOperations {
                profile: true,
                trace: true,
                etm: true,
            },
        );
        assert_eq!(
            summary.cores[0]
                .features
                .iter()
                .find(|f| f.label == "Data trace (comparators)")
                .unwrap()
                .state,
            Support::Unsupported
        );
        assert_eq!(
            summary.cores[0]
                .features
                .iter()
                .find(|f| f.label == "ETM trace")
                .unwrap()
                .state,
            Support::Unknown
        );
    }

    #[test]
    fn shared_scs_part_id_uses_the_observed_core_on_the_same_ap() {
        let mut scan = crate::discovery::scan_fixture();
        scan.topology.cores[0].name = "Cortex-M7".into();
        assert_eq!(
            target_summary(
                &scan,
                None,
                &CaptureOperations {
                    profile: true,
                    trace: true,
                    etm: true
                }
            )
            .components[0]
                .name,
            "SCS (Cortex-M7)"
        );
        scan.topology.cores[0].ap = 3;
        assert_eq!(
            target_summary(
                &scan,
                None,
                &CaptureOperations {
                    profile: true,
                    trace: true,
                    etm: true
                }
            )
            .components[0]
                .name,
            "SCS-M4"
        );
    }
}
