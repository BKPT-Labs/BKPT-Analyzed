// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_client::protocol::{self as p, results::OperationDescription};
use serde_json::Value;
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    Read,
    Run,
    Group,
    Frame,
    RtosDetect,
    RtosTasks,
    RtosOpen,
    ContextOpen,
    ContextClose,
    Breakpoint,
    FaultConfiguration,
    Resource,
    Resources,
    Write,
    Activity,
    Activities,
    ActivityRead,
    Trace,
    TraceSnapshot,
    Marker,
}

#[derive(Clone, Debug)]
pub(crate) struct Contract {
    pub family: Family,
    pub scope: String,
    pub effect: String,
    pub requires_halt: bool,
    pub requires_session: bool,
    pub frame: bool,
    pub wait: bool,
    pub batch: bool,
}

impl Contract {
    pub fn offline(&self) -> bool {
        self.scope == "engine" && self.effect == "none" && !self.requires_session
    }

    pub fn mutates(&self) -> bool {
        !matches!(self.effect.as_str(), "none" | "inspect" | "read_memory")
            || matches!(
                self.family,
                Family::ContextOpen | Family::ContextClose | Family::RtosOpen
            )
    }
}

pub(crate) type Directory = BTreeMap<String, Result<Contract, String>>;

#[derive(Clone, Debug, Default)]
pub struct AgentPolicy(std::sync::Arc<Directory>);

#[derive(Clone, Debug)]
pub enum AgentBreakpointEdit {
    Remove {
        number: String,
    },
    Condition {
        number: String,
        condition: Option<String>,
    },
}
impl AgentBreakpointEdit {
    pub fn number(&self) -> &str {
        match self {
            Self::Remove { number } | Self::Condition { number, .. } => number,
        }
    }
}

impl AgentPolicy {
    /// Compile once per negotiated catalog, outside the UI/event-draining thread.
    pub fn from_operations(operations: &[OperationDescription]) -> Self {
        compile(operations.iter().cloned())
    }
    pub(crate) fn get(&self, name: &str) -> Option<&Result<Contract, String>> {
        self.0.get(name)
    }
    pub fn breakpoint_edit(
        &self,
        name: &str,
        arguments: &Value,
    ) -> Result<Option<AgentBreakpointEdit>, String> {
        let Some(Ok(contract)) = self.get(name) else {
            return Ok(None);
        };
        let Some(number) = arguments.get("number") else {
            return Ok(None);
        };
        let (canonical, fields) = match contract.family {
            Family::Breakpoint => (
                "breakpoint.condition",
                serde_json::json!({"number":number,"condition":arguments.get("condition")}),
            ),
            Family::Resource => ("breakpoint.remove", serde_json::json!({"number":number})),
            _ => return Ok(None),
        };
        // Validate only the host-owned persistence bindings; future unbound
        // arguments still belong to the negotiated engine contract.
        match p::Operation::parse(canonical, &fields).map_err(|error| error.to_string())? {
            p::Operation::RemoveBreakpoint(edit) => Ok(Some(AgentBreakpointEdit::Remove {
                number: edit.number,
            })),
            p::Operation::BreakpointCondition(edit) => Ok(Some(AgentBreakpointEdit::Condition {
                number: edit.number,
                condition: edit.condition,
            })),
            _ => Err("Invalid persistent breakpoint contract".into()),
        }
    }
}

// These are result families, not executable operation names. A future name
// with the same contract uses the same reducer without a new dispatch arm.
fn family(operation: &OperationDescription, result: &Value) -> Option<Family> {
    use Family::*;
    static FAMILIES: OnceLock<Vec<(Value, Family)>> = OnceLock::new();
    let families = FAMILIES.get_or_init(|| {
        [
            ("run.step", Run),
            ("run.group", Group),
            ("frame.select", Frame),
            ("rtos.detect", RtosDetect),
            ("rtos.tasks", RtosTasks),
            ("rtos.task.open", RtosOpen),
            ("context.open", ContextOpen),
            ("context.close", ContextClose),
            ("breakpoint.add", Breakpoint),
            ("watchpoint.add", Resource),
            ("breakpoint.remove", Resource),
            ("fault.configure", FaultConfiguration),
            ("core.resources", Resources),
            ("activity.stop", Activity),
            ("activity.list", Activities),
            ("activity.read", ActivityRead),
            ("etm.status", Trace),
            ("etm.snapshot", TraceSnapshot),
            ("recording.mark", Marker),
        ]
        .into_iter()
        .filter_map(|(name, family)| {
            p::results::result_schema(name).map(|schema| (normalize(schema), family))
        })
        .collect()
    });
    if let Some((_, family)) = families.iter().find(|(schema, _)| schema == result) {
        return Some(*family);
    }
    match operation.effect.as_str() {
        "none" | "inspect" | "read_memory" => Some(Read),
        "write_value" | "write_memory" => Some(Write),
        _ => None,
    }
}

fn lifecycle(name: &str) -> bool {
    matches!(
        name,
        "initialize"
            | "capabilities"
            | "session.open"
            | "session.close"
            | "session.status"
            | "core.list"
            | "core.detach"
            | "engine.exit"
            | "session.recover"
            | "session.restore"
            | "target.restart"
            | "source.refresh"
    )
}

fn normalize(mut value: Value) -> Value {
    match &mut value {
        Value::Object(object) => {
            // Documentation changes do not change a wire contract. Keep types,
            // required fields, bounds, refs and all other validation keywords.
            for key in ["title", "description", "$schema", "examples"] {
                object.remove(key);
            }
            for (key, child) in object.iter_mut() {
                match key.as_str() {
                    "properties" | "patternProperties" | "$defs" | "definitions"
                    | "dependentSchemas" => {
                        if let Some(schemas) = child.as_object_mut() {
                            for schema in schemas.values_mut() {
                                *schema = normalize(std::mem::take(schema));
                            }
                        }
                    }
                    "items"
                    | "additionalProperties"
                    | "unevaluatedProperties"
                    | "contains"
                    | "propertyNames"
                    | "allOf"
                    | "anyOf"
                    | "oneOf"
                    | "prefixItems"
                    | "not"
                    | "if"
                    | "then"
                    | "else" => {
                        *child = normalize(std::mem::take(child));
                    }
                    _ => {}
                }
            }
        }
        Value::Array(array) => {
            for child in array {
                *child = normalize(std::mem::take(child));
            }
        }
        _ => {}
    }
    value
}

struct Known {
    description: OperationDescription,
    result: Value,
    arguments: Value,
    family: Family,
}

fn known() -> &'static [Known] {
    static KNOWN: OnceLock<Vec<Known>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        p::operations()
            .into_iter()
            .filter_map(|value| {
                let description: OperationDescription = serde_json::from_value(value).ok()?;
                if lifecycle(&description.name)
                    || bench(&description.name)
                    || (description.scope == "engine" && description.effect != "none")
                {
                    return None;
                }
                let result = normalize(serde_json::json!(description.result));
                let family = family(&description, &result)?;
                let arguments = normalize(serde_json::json!(description.arguments));
                Some(Known {
                    description,
                    result,
                    arguments,
                    family,
                })
            })
            .collect()
    })
}

fn bindings_match(arguments: &Value, reference: &Value) -> bool {
    // Only bindings used by host policy/reducers are constrained here. The
    // engine validates all remaining arguments, including newly added ones.
    const BINDINGS: &[&str] = &[
        "frame",
        "image_id",
        "wait",
        "core_ids",
        "action",
        "context_id",
        "number",
        "location",
        "condition",
        "event_interval_ms",
        "activity_id",
        "symbols",
        "interval_ms",
        "burst_ms",
        "author",
        "level",
        "stack_usage",
        "limit",
        "output",
    ];
    BINDINGS.iter().all(|key| {
        arguments.pointer(&format!("/properties/{key}"))
            == reference.pointer(&format!("/properties/{key}"))
    }) && arguments.get("$defs") == reference.get("$defs")
}

/// Bench instruments belong to Studio's bench owner and its own engine, never
/// to the debug session's engine: a helper started there would fight the
/// bench owner's helper for the same instrument leases.
fn bench(name: &str) -> bool {
    name.starts_with("bench.")
}

pub(crate) fn classify(operation: &OperationDescription) -> Result<Contract, String> {
    if bench(&operation.name) {
        return Err("bench_instruments: Use the bkpt_bench tool for bench instruments".into());
    }
    if lifecycle(&operation.name) {
        return Err("lifecycle: Use the shared attach, status, control or end action".into());
    }
    if operation.scope == "engine" && (operation.effect != "none" || operation.requires_session) {
        return Err(
            "exclusive_engine_operation: This command cannot use the shared live session".into(),
        );
    }
    let result = normalize(serde_json::json!(operation.result));
    let arguments = normalize(serde_json::json!(operation.arguments));
    let reference = known().iter().find(|known| {
        let reference = &known.description;
        reference.scope == operation.scope && reference.effect == operation.effect
            && reference.requires_session == operation.requires_session
            && reference.requires_halt == operation.requires_halt
            && known.result == result && bindings_match(&arguments, &known.arguments)
    }).ok_or_else(|| "unsupported_contract: Unknown effect, scope, result family or policy binding; inspect describe".to_string())?;
    if operation.effect == "drain_recorder" {
        return Err("host_sink_required: Start the ViewAlyzer recorder through its host view so acknowledged bytes have a receiver; session recording is selected at attach".into());
    }
    let has = |key: &str| {
        operation
            .arguments
            .get("properties")
            .is_some_and(|properties| properties.get(key).is_some())
    };
    Ok(Contract {
        family: reference.family,
        scope: operation.scope.clone(),
        effect: operation.effect.clone(),
        requires_halt: operation.requires_halt,
        requires_session: operation.requires_session,
        frame: has("frame"),
        wait: has("wait"),
        batch: has("event_interval_ms"),
    })
}

pub(crate) fn compile(operations: impl Iterator<Item = OperationDescription>) -> AgentPolicy {
    AgentPolicy(std::sync::Arc::new(
        operations
            .map(|operation| (operation.name.clone(), classify(&operation)))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn description(name: &str) -> OperationDescription {
        serde_json::from_value(
            p::operations()
                .into_iter()
                .find(|value| value["name"] == name)
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_new_name_with_a_known_contract_needs_no_adapter() {
        let mut operation = description("registers.read");
        operation.name = "future.registers".into();
        operation
            .result
            .insert("title".into(), json!("FutureRegisters"));
        assert_eq!(classify(&operation).unwrap().family, Family::Read);
        operation.arguments.get_mut("properties").unwrap()["format"] = json!({"type":"string"});
        assert!(classify(&operation).is_ok());
        operation.arguments.get_mut("properties").unwrap()["frame"] = json!({"type":"string"});
        assert!(classify(&operation).is_err());
    }

    #[test]
    fn matching_names_or_titles_do_not_override_incompatible_contracts() {
        let mut operation = description("registers.read");
        operation.result.get_mut("properties").unwrap()["registers"] = json!({"type":"string"});
        assert!(classify(&operation).is_err());
        let mut operation = description("run.step");
        operation.effect = "erase_flash".into();
        assert!(classify(&operation).is_err());
        assert!(classify(&description("session.close")).is_err());
        assert!(classify(&description("ntrace.capture")).is_err());
        assert!(classify(&description("elf.symbols")).unwrap().offline());
        assert_eq!(
            classify(&description("rtos.task.open")).unwrap().family,
            Family::RtosOpen
        );
    }

    #[test]
    fn compatible_resource_aliases_keep_persistence_hooks_and_sink_constraints() {
        let mut remove = description("breakpoint.remove");
        remove.name = "future.remove_point".into();
        let mut condition = description("breakpoint.condition");
        condition.name = "future.point_condition".into();
        let policy = compile([remove, condition].into_iter());
        assert!(matches!(
            policy
                .breakpoint_edit(
                    "future.remove_point",
                    &json!({"number":"7","future_flag":true})
                )
                .unwrap(),
            Some(AgentBreakpointEdit::Remove { .. })
        ));
        assert!(matches!(
            policy
                .breakpoint_edit(
                    "future.point_condition",
                    &json!({"number":"7","condition":"counter > 4"})
                )
                .unwrap(),
            Some(AgentBreakpointEdit::Condition { .. })
        ));
        assert!(
            policy
                .breakpoint_edit(
                    "future.point_condition",
                    &json!({"number":"7","condition":"counter = 4"})
                )
                .is_err()
        );
        assert!(
            classify(&description("recorder.start"))
                .unwrap_err()
                .contains("sink")
        );
        assert!(classify(&description("profile.start")).is_ok());
        assert!(classify(&description("recording.mark")).is_ok());
    }

    #[test]
    fn every_bench_operation_is_refused_with_a_pointer_to_the_bench_tool() {
        let names = [
            "bench.status",
            "bench.history",
            "bench.discover",
            "bench.measure",
            "bench.watch.start",
            "bench.watch.stop",
            "bench.release",
        ];
        for name in names {
            let refusal = classify(&description(name)).unwrap_err();
            assert!(refusal.contains("bkpt_bench"), "{name}: {refusal}");
        }
        // A read-only bench operation of a later engine is refused too.
        let mut later = description("bench.status");
        later.name = "bench.future".into();
        assert!(classify(&later).unwrap_err().contains("bkpt_bench"));
    }
}
