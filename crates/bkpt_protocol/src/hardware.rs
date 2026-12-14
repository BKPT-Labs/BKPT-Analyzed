// SPDX-License-Identifier: GPL-3.0-or-later
//! Native hardware observations, distinct from Toolkit operation availability.
use crate::{discovery::Topology, Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ObservationReason {
    Observed,
    CoreUnavailable,
    ComponentUnobserved,
    AccessUnreadable,
    TraceDisabled,
    RegisterUnreadable,
    DiscoveryIncomplete,
    IdentityObserved,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Dwt {
    pub reason: ObservationReason,
    pub ctrl: Option<u32>,
    pub comparators: Option<u32>,
    pub cycle_counter: Option<bool>,
    pub profiling_counters: Option<bool>,
    pub trace_packets: Option<bool>,
    pub external_trigger: Option<bool>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Fpb {
    pub reason: ObservationReason,
    pub ctrl: Option<u32>,
    pub revision: Option<u32>,
    pub code_comparators: Option<u32>,
    pub literal_comparators: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HardwareCore {
    pub core_id: String,
    pub dwt: Dwt,
    pub fpb: Fpb,
    pub trace_policy: TracePolicy,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TracePolicy {
    /// Target catalog matched by reading through this core path; not ETM ownership.
    pub row: Option<String>,
    pub reason: String,
    pub catalog_revision: Option<u32>,
    pub swo_clock_multiplier: Option<u32>,
    pub swo_clock_divisor: Option<u32>,
    pub etm_backend: Option<String>,
    /// Catalog route qualification, not live route or capture verification.
    pub etm_route_verified: Option<bool>,
    pub etm_funnel_input: Option<u32>,
    pub etm_requires_elf_reservation: Option<bool>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HardwareComponent {
    pub component_id: String,
    pub kind: String,
    pub reason: ObservationReason,
    pub capacity_bytes: Option<u32>,
    pub swo_nrz: Option<bool>,
    pub swo_manchester: Option<bool>,
    pub etm_idr0: Option<u32>,
    pub etm_idr4: Option<u32>,
    pub address_comparator_pairs: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HardwareDiscovery {
    pub schema: u32,
    /// Receiver ceiling reported by the probe; not a measured target SWO rate.
    pub probe_swo_max_hz: Option<u32>,
    pub cores: Vec<HardwareCore>,
    pub components: Vec<HardwareComponent>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileStatus {
    Matched,
    Unmatched,
    InvalidCatalog,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCore {
    pub id: String,
    pub label: String,
    pub ap: u32,
    pub scs_base: String,
    /// Index into topology.cores; -1 means this catalog core was not observed.
    pub discovered: i32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ResetPolicy {
    pub available: bool,
    pub scope: String,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SwoPolicy {
    pub available: bool,
    pub mode: String,
    /// Index into this profile's cores, not topology.cores.
    pub clock_core: i32,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DebugProfile {
    pub id: String,
    pub label: String,
    pub confirmed: bool,
    pub cores: Vec<ProfileCore>,
    pub reset: ResetPolicy,
    pub swo: SwoPolicy,
}

impl HardwareDiscovery {
    pub fn validate(&self, topology: &Topology) -> Result<()> {
        let bad = || {
            Error::new(
                "native_protocol_error",
                "Inconsistent native hardware evidence",
            )
        };
        let mut ids = BTreeSet::new();
        if self.schema != 1
            || self.cores.len() != topology.cores.len()
            || self.components.len() != topology.components.len()
            || self.probe_swo_max_hz == Some(0)
        {
            return Err(bad());
        }
        for c in &self.cores {
            let policy = &c.trace_policy;
            if !ids.insert(&c.core_id)
                || !topology.cores.iter().any(|t| t.id == c.core_id)
                || c.dwt.comparators.is_some_and(|v| v > 15)
                || c.fpb.code_comparators.is_some_and(|v| v > 127)
                || c.fpb.literal_comparators.is_some_and(|v| v > 15)
                || c.fpb.revision.is_some_and(|v| v > 15)
                || (c.dwt.reason == ObservationReason::Observed) != c.dwt.ctrl.is_some()
                || (c.fpb.reason == ObservationReason::Observed) != c.fpb.ctrl.is_some()
                || c.dwt.ctrl.is_some() != c.dwt.comparators.is_some()
                || c.fpb.ctrl.is_some() != c.fpb.revision.is_some()
                || (c.dwt.ctrl.is_none()
                    && [
                        c.dwt.cycle_counter,
                        c.dwt.profiling_counters,
                        c.dwt.trace_packets,
                        c.dwt.external_trigger,
                    ]
                    .iter()
                    .any(Option::is_some))
                || (c.fpb.ctrl.is_none()
                    && (c.fpb.code_comparators.is_some() || c.fpb.literal_comparators.is_some()))
                || policy.swo_clock_multiplier == Some(0)
                || policy.swo_clock_divisor == Some(0)
                || policy.swo_clock_multiplier.is_some() != policy.swo_clock_divisor.is_some()
                || policy.etm_funnel_input.is_some_and(|v| v > 31)
                || (policy.etm_funnel_input.is_some() && policy.etm_route_verified != Some(true))
                || (policy.row.is_none()
                    && (policy.swo_clock_divisor.is_some()
                        || policy.etm_backend.is_some()
                        || policy.etm_route_verified.is_some()))
            {
                return Err(bad());
            }
        }
        ids.clear();
        for c in &self.components {
            if !ids.insert(&c.component_id)
                || !topology.components.iter().any(|t| t.id == c.component_id)
                || c.kind.is_empty()
                || c.kind.len() > 64
                || c.address_comparator_pairs.is_some_and(|v| v > 15)
                || c.etm_idr4.is_some() != c.address_comparator_pairs.is_some()
                || c.capacity_bytes.is_some_and(|v| v == 0 || v % 4 != 0)
            {
                return Err(bad());
            }
        }
        Ok(())
    }
}
pub fn validate_profile(
    profile: Option<&DebugProfile>,
    status: &ProfileStatus,
    topology: &Topology,
) -> Result<()> {
    let bad = || {
        Error::new(
            "native_protocol_error",
            "Inconsistent native catalog profile",
        )
    };
    if (*status == ProfileStatus::Matched) != profile.is_some() {
        return Err(bad());
    }
    if let Some(p) = profile {
        if p.id.is_empty()
            || p.cores.is_empty()
            || p.cores.len() > 16
            || p.reset.scope != "target"
            || p.swo.mode != "single-source"
            || p.swo.clock_core < -1
            || p.swo.clock_core >= p.cores.len() as i32
        {
            return Err(bad());
        }
        let mut ids = BTreeSet::new();
        for c in &p.cores {
            if !ids.insert(&c.id)
                || c.id.is_empty()
                || c.ap >= topology.ap_limit
                || c.discovered < -1
                || c.discovered >= topology.cores.len() as i32
                || (c.discovered >= 0 && {
                    let t = &topology.cores[c.discovered as usize];
                    t.ap != c.ap || t.scs_base != c.scs_base
                })
            {
                return Err(bad());
            }
        }
        if p.confirmed && p.cores.iter().any(|c| c.discovered < 0) {
            return Err(bad());
        }
    }
    Ok(())
}
