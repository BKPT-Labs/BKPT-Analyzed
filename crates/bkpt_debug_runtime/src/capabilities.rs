// SPDX-License-Identifier: GPL-3.0-or-later
//! Wire compatibility and target refusals are Toolkit policy, shared by both hosts.
use crate::state::State;
use bkpt_client::{protocol as p, Capabilities};
use bkpt_debug_model::{config::CoreRole, InspectionQuery};
use serde_json::Value;
#[cfg(test)]
mod tests;

// Follow only local schema references, with a bound for malformed/cyclic schemas.
fn resolved<'a>(root: &'a Value, mut schema: &'a Value) -> Option<&'a Value> {
    for _ in 0..16 {
        match schema.get("$ref").and_then(Value::as_str) {
            Some(reference) => schema = root.pointer(reference.strip_prefix('#')?)?,
            None => return Some(schema),
        }
    }
    None
}

fn property<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut schema = root;
    for part in path {
        schema = resolved(root, schema)?.get("properties")?.get(*part)?;
    }
    resolved(root, schema)
}

fn advertised_choice(root: &Value, schema: &Value, value: &str, depth: u8) -> bool {
    if depth == 0 {
        return false;
    }
    let Some(schema) = resolved(root, schema) else {
        return false;
    };
    schema.get("const").and_then(Value::as_str) == Some(value)
        || schema
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.iter().any(|v| v.as_str() == Some(value)))
        || schema
            .get("oneOf")
            .and_then(Value::as_array)
            .is_some_and(|choices| {
                choices
                    .iter()
                    .any(|choice| advertised_choice(root, choice, value, depth - 1))
            })
}

fn require_choice(
    caps: &Capabilities,
    operation: &str,
    path: &[&str],
    value: &str,
) -> Result<(), String> {
    let accepted = caps.operation(operation).is_some_and(|op| {
        let root = serde_json::json!(op.arguments);
        property(&root, path).is_some_and(|schema| advertised_choice(&root, schema, value, 16))
    });
    if accepted {
        Ok(())
    } else {
        Err(format!("Toolkit does not advertise {operation} {}='{value}'; update the Toolkit executable to a compatible version", path.join(".")))
    }
}

pub(crate) fn require_probe(
    caps: &Capabilities,
    operation: &str,
    probe: &p::ProbeConfig,
) -> Result<(), String> {
    require_choice(caps, operation, &["probe", "kind"], probe.kind.as_str())?;
    if probe.board.is_some()
        && !caps.operation(operation).is_some_and(|op| {
            property(&serde_json::json!(op.arguments), &["probe", "board"]).is_some()
        })
    {
        return Err(format!("Toolkit does not advertise board adapters for {operation}; update the Toolkit executable"));
    }
    Ok(())
}

pub(crate) fn require_open(caps: &Capabilities, config: &p::DebugConfig) -> Result<(), String> {
    require_choice(caps, "session.open", &["arch"], config.arch.as_str())?;
    if config.recording.as_ref().is_some_and(|recording| recording.instruction_trace) {
        let supported = caps.operation("session.open").is_some_and(|operation| {
            let root = serde_json::json!(operation.arguments);
            let recording = property(&root, &["recording"]);
            recording.is_some_and(|schema| {
                schema.get("properties").and_then(|value| value.get("instruction_trace")).is_some()
                    || schema.get("anyOf").and_then(Value::as_array).is_some_and(|choices| choices.iter().any(|choice| {
                        resolved(&root, choice).and_then(|value| value.get("properties")).and_then(|value| value.get("instruction_trace")).is_some()
                    }))
            })
        });
        if !supported { return Err("This Toolkit does not support instruction trace session recording. Update the Toolkit component or choose a compatible Toolkit under Setup > Tools > BKPT Tools > Override Toolkit paths, or disable instruction history recording before connecting.".into()); }
    }
    require_probe(caps, "session.open", &config.probe)
}

/// The pinned Toolkit contract still accepts only 32-bit address ranges. Preserve
/// the caller's u64 and explain the limit instead of truncating or changing it.
pub(crate) fn address_range(operation: &str, address: u64, length: u64) -> Result<(), String> {
    let last = address.checked_add(length.saturating_sub(1));
    if length == 0 || last.is_none_or(|last| last > u32::MAX as u64) {
        return Err(format!("Toolkit's current {operation} contract supports only 32-bit address ranges; requested 0x{address:x} + {length} bytes"));
    }
    Ok(())
}

const CAPTURE_FEATURES: [&str; 3] = ["hardware_trace", "swo_itm", "pc_sampling"];

impl crate::Snapshot {
    /// Whether Toolkit says that the operations of this feature need no halt of this core.
    pub fn works_while_running(&self, endpoint: &str, feature: &str) -> bool {
        self.target_capabilities.as_ref()
            .and_then(|report| report.cores.iter().find(|core| core.core_id == endpoint))
            .and_then(|core| core.features.get(feature))
            .is_some_and(|feature| feature.while_running == Some(true))
    }
    /// The same for one operation. The directory of operations only knows the usual case.
    pub fn runs_without_halt(&self, endpoint: &str, operation: &str) -> bool {
        let core = self.target_capabilities.as_ref()
            .and_then(|report| report.cores.iter().find(|core| core.core_id == endpoint));
        let mut features = core.into_iter().flat_map(|core| core.features.values())
            .filter(|feature| feature.operations.iter().any(|name| name == operation)).peekable();
        features.peek().is_some() && features.all(|feature| feature.while_running == Some(true))
    }
    /// The same for every way to trace data and program counters.
    pub fn captures_while_running(&self, role: &bkpt_debug_model::config::CoreRole) -> bool {
        self.connection.as_ref().and_then(|connection| connection.cores().get(role)).is_some_and(|core|
            CAPTURE_FEATURES.iter().all(|feature| self.works_while_running(&core.endpoint, feature)))
    }
}

impl State {
    pub(crate) fn works_while_running(&self, role: &CoreRole, feature: &str) -> bool {
        self.endpoint(role).is_ok_and(|endpoint| self.view.works_while_running(&endpoint, feature))
    }
    pub(crate) fn captures_while_running(&self, role: &CoreRole) -> bool {
        CAPTURE_FEATURES.iter().all(|feature| self.works_while_running(role, feature))
    }
    pub(crate) fn require_operation(&self, role: &CoreRole, operation: &str) -> Result<(), String> {
        if !self
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps.supports(operation))
        {
            return Err(format!("Toolkit does not advertise {operation}"));
        }
        let endpoint = self.endpoint(role)?;
        if let Some(report) = &self.view.target_capabilities {
            let features = report.target.values().chain(
                report
                    .cores
                    .iter()
                    .filter(|core| core.core_id == endpoint)
                    .flat_map(|core| core.features.values()),
            );
            for feature in features {
                if feature.state == p::capabilities::Support::Unsupported
                    && feature.operations.iter().any(|op| op == operation)
                {
                    return Err(format!(
                        "{operation}: {} ({})",
                        feature.reason, feature.code
                    ));
                }
            }
        }
        // Unknown hardware support remains request-checked by Toolkit. An operation
        // directory entry alone is never presented as observed target support.
        Ok(())
    }

    pub(crate) fn require_inspection(
        &self,
        role: &CoreRole,
        query: &InspectionQuery,
    ) -> Result<(), String> {
        let operation = match query {
            InspectionQuery::Globals(_) => "variables.globals",
            InspectionQuery::ValueInfo(_) => "symbol.info",
            InspectionQuery::Formatted { .. } => "expression.read",
            InspectionQuery::Locals => "variables.locals",
            InspectionQuery::Expression(_) => "expression.read",
            InspectionQuery::Children(_) | InspectionQuery::ChildrenPage { .. } => "variables.children",
            InspectionQuery::Stack => "stack.list",
            InspectionQuery::SystemRegisters => "registers.system",
            InspectionQuery::Registers => "registers.read",
            InspectionQuery::Disassembly => {
                self.require_operation(role, "stack.list")?;
                "memory.disassemble"
            }
            InspectionQuery::Memory {
                address, length, ..
            } => {
                address_range("memory.read", *address, u64::from(*length))?;
                "memory.read"
            }
            InspectionQuery::Breakpoints => "breakpoint.list",
            InspectionQuery::MemoryExpression { .. } => {
                self.require_operation(role,"memory.resolve")?;
                "memory.read"
            },
        };
        self.require_operation(role, operation)
    }
}
