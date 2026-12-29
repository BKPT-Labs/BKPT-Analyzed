// SPDX-License-Identifier: GPL-3.0-or-later
//! Discovery preserves access paths and incomplete evidence, not guessed CPUs.
use crate::{Arch, DebugConfig, Error, ProbeConfig, Result, Tools};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListProbes {
    #[serde(default)]
    pub tools: Tools,
    pub jlink_dir: Option<PathBuf>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ElfBinding {
    pub core_id: Option<String>,
    pub path: PathBuf,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scan {
    pub probe: ProbeConfig,
    #[serde(default)]
    pub tools: Tools,
    /// What the chip has, when somebody knows it. Every core that shows itself is found
    /// without it. `riscv` prefers JTAG, and it lets the scan ask the only device on the chain
    /// for a debug module when no catalog knows that device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<Arch>,
    #[serde(default)]
    #[schemars(length(max = 16))]
    pub elfs: Vec<ElfBinding>,
    /// Also read the DWT features of a core whose trace access is disabled
    /// (DEMCR.TRCENA clear). The scan enables it for that one read and
    /// writes the exact prior DEMCR back, verified by readback: the only
    /// target write a scan can make, reported in `effects.target_writes`.
    #[serde(default)]
    pub trace_features: bool,
}
impl Scan {
    pub fn validate(&self) -> Result<()> {
        self.probe.check_wires()?;
        if !self.probe.is_pinned()
            || self.probe.speed_khz.is_some_and(|n| n == 0 || n > 50_000)
            || self.elfs.len() > 16
        {
            return Err(Error::new(
                "bad_arguments",
                "Scan requires a pinned serial, valid speed and at most 16 ELF bindings",
            ));
        }
        let mut ids = BTreeSet::new();
        for elf in &self.elfs {
            if elf.path.as_os_str().is_empty()
                || !ids.insert(&elf.core_id)
                || elf
                    .core_id
                    .as_ref()
                    .is_some_and(|s| s.is_empty() || s.len() > 128)
            {
                return Err(Error::new(
                    "bad_arguments",
                    "ELF bindings require distinct core identities and nonempty paths",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProbeInfo {
    pub kind: String,
    /// Empty when the probe has none. Then `location` names it.
    pub serial: String,
    /// The USB port, for `probe.location`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub version: String,
    pub vid: Option<String>,
    pub pid: Option<String>,
    /// Why it cannot be opened, when that shows without trying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}
/// A probe family the engine could not enumerate on this host, with the reason
/// (the tool is not packaged, its driver is not installed). The listed probes
/// of the other families are complete.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProbeSourceUnavailable {
    pub kind: String,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProbeList {
    pub probes: Vec<ProbeInfo>,
    /// Native enumeration has a fixed capacity; reaching it may truncate results.
    pub possibly_truncated: bool,
    /// Families that could not be enumerated; `kind` is a probe kind (`ftdi`).
    #[serde(default)]
    pub unavailable: Vec<ProbeSourceUnavailable>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Component {
    pub id: String,
    pub ap: u32,
    pub base: String,
    pub parent_table: i32,
    pub class: u32,
    pub designer: u32,
    pub part: u32,
    pub devarch: String,
    pub devtype: u32,
    pub devid: String,
    pub affinity: Option<String>,
    pub issues: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AccessPort {
    pub ap: u32,
    pub state: String,
    pub idr: String,
    pub base: String,
    pub issues: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Table {
    pub source: String,
    pub issues: u32,
    pub component: Component,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CorePath {
    pub id: String,
    pub ap: u32,
    pub scs_base: String,
    pub name: String,
    pub component: usize,
    pub cpuid: Option<String>,
    pub issues: u32,
    pub identity: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Topology {
    pub schema: u32,
    pub ap_start: u32,
    pub ap_limit: u32,
    pub complete_within_bounds: bool,
    pub issues: u32,
    pub access_ports: Vec<AccessPort>,
    pub tables: Vec<Table>,
    pub components: Vec<Component>,
    pub cores: Vec<CorePath>,
}

fn word(s: &str) -> bool {
    s.len() == 10 && crate::operations::address(s).is_ok()
}
fn path(ap: u32, base: &str, id: &str) -> bool {
    word(base) && id == format!("ap{ap}:{}", base.to_ascii_lowercase())
}
fn unique<'a>(items: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = BTreeSet::new();
    items.into_iter().all(|s| seen.insert(s))
}
impl Topology {
    pub fn validate(&self) -> Result<()> {
        let bad = || {
            Error::new(
                "native_protocol_error",
                "Malformed or inconsistent core topology",
            )
        };
        if self.schema != 1
            || self.ap_start != 0
            || !(1..=256).contains(&self.ap_limit)
            || self.access_ports.len() != self.ap_limit as usize
            || self.tables.len() > 32
            || self.components.len() > 128
            || self.cores.len() > 16
            || (self.complete_within_bounds && self.issues != 0)
        {
            return Err(bad());
        }
        let mut aps = BTreeSet::new();
        for p in &self.access_ports {
            if p.ap >= self.ap_limit
                || !aps.insert(p.ap)
                || !word(&p.idr)
                || !word(&p.base)
                || !["absent", "unavailable", "other", "mem-ap"].contains(&p.state.as_str())
            {
                return Err(bad());
            }
        }
        let valid_component = |c: &Component, parent_limit: usize, root: bool| {
            c.ap < self.ap_limit
                && path(c.ap, &c.base, &c.id)
                && c.class <= 15
                && c.designer <= 0x7ff
                && c.part <= 0xfff
                && c.devtype <= 255
                && word(&c.devarch)
                && word(&c.devid)
                && c.affinity.as_ref().is_none_or(|s| {
                    s.len() == 18
                        && s.starts_with("0x")
                        && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
                })
                && ((root && c.parent_table == -1)
                    || (c.parent_table >= 0
                        && (c.parent_table as usize) < parent_limit
                        && self.tables[c.parent_table as usize].component.ap == c.ap))
        };
        for (i, t) in self.tables.iter().enumerate() {
            if !["rom", "catalog"].contains(&t.source.as_str())
                || !valid_component(&t.component, i, true)
            {
                return Err(bad());
            }
        }
        if !self
            .components
            .iter()
            .all(|c| valid_component(c, self.tables.len(), false))
            || !unique(self.components.iter().map(|c| c.id.as_str()))
            || !unique(self.tables.iter().map(|t| t.component.id.as_str()))
            || !unique(self.cores.iter().map(|c| c.id.as_str()))
        {
            return Err(bad());
        }
        for c in &self.cores {
            if c.ap >= self.ap_limit
                || !path(c.ap, &c.scs_base, &c.id)
                || c.identity != "access-path"
                || c.name.is_empty()
                || c.name.len() > 128
                || c.cpuid.as_ref().is_some_and(|s| !word(s))
                || self
                    .components
                    .get(c.component)
                    .is_none_or(|p| p.id != c.id)
            {
                return Err(bad());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AttachCandidate {
    pub core_id: String,
    pub name: String,
    pub cpuid: Option<u32>,
    pub available: bool,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ScanEffects {
    pub target_writes: bool,
    pub halt: bool,
    pub reset: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ScanResult {
    pub probe: ProbeInfo,
    pub effects: ScanEffects,
    pub topology: Topology,
    pub attach_candidates: Vec<AttachCandidate>,
    pub capabilities: crate::capabilities::CapabilityReport,
    pub hardware: crate::hardware::HardwareDiscovery,
    pub debug_profile: Option<crate::hardware::DebugProfile>,
    pub debug_profile_status: crate::hardware::ProfileStatus,
    pub configuration: Option<DebugConfig>,
    pub warnings: Vec<String>,
}
pub fn result_schemas() -> Value {
    json!({"probe.list":schema_for!(ProbeList),"target.scan":schema_for!(ScanResult)})
}
