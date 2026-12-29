// SPDX-License-Identifier: GPL-3.0-or-later
//! Clock planning uses observed per-core policy, never a guessed firmware frequency.
use crate::{config::Setup, discovery::scan_core, TraceSettings};
use bkpt_client::protocol::discovery::ScanResult;
use bkpt_debug_model::config::CoreRole;

impl TraceSettings {
    /// A trace clock of 0 stays when nobody has said what it is. The Toolkit chooses it then.
    pub fn resolve(
        &self,
        scan: Option<&ScanResult>,
        endpoint: &str,
        cpuid: Option<u32>,
    ) -> Result<Self, String> {
        if self.cpu_hz == 0 {
            return Err(
                "Set the firmware's actual core clock in Hardware Trace, then press Apply."
                    .into(),
            );
        }
        let mut resolved = self.clone();
        if resolved.trace_hz == 0 {
            let policy = scan
                .and_then(|s| {
                    scan_core(s, endpoint, cpuid)
                        .and_then(|id| s.hardware.cores.iter().find(|c| c.core_id == id))
                })
                .map(|c| &c.trace_policy);
            let ratio = policy.and_then(|p| p.swo_clock_multiplier.zip(p.swo_clock_divisor));
            if let Some((mul, div)) = ratio.filter(|(_, div)| *div != 0) {
                let hz = u64::from(self.cpu_hz) * u64::from(mul) / u64::from(div);
                resolved.trace_hz =
                    u32::try_from(hz).map_err(|_| "Trace clock exceeds the supported range")?;
            }
        }
        let ceiling = scan.and_then(|s| s.hardware.probe_swo_max_hz);
        if resolved.swo_hz == 0 {
            let cap = ceiling.unwrap_or(2_000_000).min(10_000_000);
            let clock = if resolved.trace_hz == 0 { self.cpu_hz } else { resolved.trace_hz };
            resolved.swo_hz = auto_swo(clock, cap)
                .ok_or("This clock is too slow for a trace. Check the core clock in Hardware Trace.")?;
        }
        if ceiling.is_some_and(|limit| resolved.swo_hz > limit) {
            return Err(format!(
                "SWO rate exceeds this probe's {} Hz receiver limit.",
                ceiling.unwrap()
            ));
        }
        resolved.validate()?;
        Ok(resolved)
    }
}

/// A rate that divides the clock evenly when there is one, and otherwise the fastest one.
fn auto_swo(trace_hz: u32, ceiling: u32) -> Option<u32> {
    if trace_hz == 0 || ceiling == 0 {
        return None;
    }
    let first = trace_hz.div_ceil(ceiling).max(1);
    let even = (first..=8192).find(|d| trace_hz % d == 0);
    Some(trace_hz / even.unwrap_or(first)).filter(|rate| *rate != 0)
}

pub fn trace_setup(
    settings: &TraceSettings,
    setup: &Setup,
    scan: Option<&ScanResult>,
    role: &CoreRole,
) -> Result<TraceSettings, String> {
    let binding = setup
        .local
        .cores
        .get(role)
        .ok_or("Configure this core in Setup")?;
    // A simulator's SWO is a byte stream, not a pin clocked from a trace
    // source: no divider applies and the rate only labels throughput. The
    // core clock still dates the ITM text.
    if setup.uses_simulator() {
        let mut resolved = settings.clone();
        if resolved.swo_hz == 0 {
            resolved.swo_hz = 2_000_000;
        }
        resolved.validate()?;
        return Ok(resolved);
    }
    let scan = scan.filter(|s| {
        s.probe.kind == setup.local.hardware.probe_kind
            && s.probe.serial == setup.local.hardware.serial
    });
    if settings.trace_hz == 0 {
        if let Some(scan) = scan {
            if let Some(profile) = &scan.debug_profile {
                let source = usize::try_from(profile.swo.clock_core)
                    .ok()
                    .and_then(|i| profile.cores.get(i));
                let selected = scan_core(
                    scan,
                    binding.endpoint.as_deref().unwrap_or("default"),
                    binding.cpuid,
                );
                if let Some(source) = source {
                    let source_path = usize::try_from(source.discovered)
                        .ok()
                        .and_then(|i| scan.topology.cores.get(i));
                    if source_path.is_some_and(|c| Some(c.id.as_str()) != selected) {
                        return Err(format!(
                            "SWO uses {} as its clock source. Enter that source's actual Trace Hz.",
                            source.label
                        ));
                    }
                }
            }
        }
    }
    settings.resolve(
        scan,
        binding.endpoint.as_deref().unwrap_or("default"),
        binding.cpuid,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rates_are_achievable_and_bounded_by_the_receiver() {
        assert_eq!(
            auto_swo(170_000_000, 24_000_000.min(10_000_000)),
            Some(10_000_000)
        );
        assert_eq!(auto_swo(170_000_000, 6_000_000), Some(5_312_500));
        assert_eq!(auto_swo(170_000_000, 2_000_000), Some(2_000_000));
        assert_eq!(auto_swo(0, 10_000_000), None);
        // No divider fits evenly, and the Toolkit takes the next rate that the chip can send.
        assert_eq!(auto_swo(63_999_979, 2_000_000), Some(1_999_999));
        assert!(TraceSettings::default()
            .resolve(None, "default", None)
            .unwrap_err()
            .contains("actual core clock"));
        let unknown = TraceSettings { cpu_hz: 170_000_000, ..Default::default() }
            .resolve(None, "default", None)
            .unwrap();
        assert_eq!((unknown.trace_hz, unknown.swo_hz), (0, 2_000_000), "The Toolkit chooses the trace clock");
        let uneven = TraceSettings { cpu_hz: 170_000_000, trace_hz: 170_000_000, swo_hz: 3_000_000 };
        assert_eq!(uneven.resolve(None, "default", None).unwrap().swo_hz, 3_000_000);
        let resolved = TraceSettings {
            cpu_hz: 170_000_000,
            trace_hz: 170_000_000,
            swo_hz: 0,
        }
        .resolve(None, "default", None)
        .unwrap();
        assert_eq!(resolved.swo_hz, 2_000_000);
    }

    #[test]
    fn a_simulator_needs_only_the_core_clock() {
        let mut setup = Setup::draft(std::env::temp_dir());
        let simulator = crate::app_settings::SimulatorInstance {
            id: "sim-a".into(),
            provider: "fixture".into(),
            label: "Fixture".into(),
            executable: std::env::temp_dir().join("sim"),
            env: Default::default(),
        };
        let role = setup.session.cores[0].role.clone();
        setup.local.cores.entry(role.clone()).or_default();
        setup.app_simulators.push(simulator.clone());
        setup.select_simulator(&simulator, "cortex-m").unwrap();
        assert!(trace_setup(&TraceSettings::default(), &setup, None, &role)
            .unwrap_err()
            .contains("actual core clock"));
        let resolved = trace_setup(
            &TraceSettings { cpu_hz: 16_000_000, ..Default::default() },
            &setup,
            None,
            &role,
        )
        .unwrap();
        assert_eq!((resolved.cpu_hz, resolved.trace_hz, resolved.swo_hz), (16_000_000, 0, 2_000_000));
        // No physical divider: a rate the core clock does not divide is fine.
        let resolved = trace_setup(
            &TraceSettings { cpu_hz: 16_000_000, swo_hz: 3_000_000, ..Default::default() },
            &setup,
            None,
            &role,
        )
        .unwrap();
        assert_eq!(resolved.swo_hz, 3_000_000);
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    #[test]
    fn auto_clocks_use_the_selected_core_and_reject_receiver_overflow() {
        let mut scan = crate::discovery::scan_fixture();
        let settings = TraceSettings {
            cpu_hz: 170_000_000,
            ..Default::default()
        };
        assert_eq!(
            settings
                .resolve(Some(&scan), "default", Some(1091551809))
                .unwrap()
                .swo_hz,
            10_000_000
        );
        scan.hardware.cores[0].trace_policy.swo_clock_divisor = Some(2);
        let clocks = settings
            .resolve(Some(&scan), "ap0:0xe000e000", None)
            .unwrap();
        assert_eq!(clocks.trace_hz, 85_000_000);
        assert_eq!(clocks.swo_hz, 8_500_000);
        assert_eq!(settings.resolve(Some(&scan), "other-core", None).unwrap().trace_hz, 0, "Nothing is known about that core");
        let invalid = TraceSettings {
            cpu_hz: 170_000_000,
            trace_hz: 170_000_000,
            swo_hz: 34_000_000,
        };
        assert!(invalid
            .resolve(Some(&scan), "default", None)
            .unwrap_err()
            .contains("receiver limit"));
    }
}
