// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_client::{
    operations as op,
    protocol::{operations as a, results as r},
    *,
};
use bkpt_debug_model as m;

pub(crate) struct ReadReply {
    pub sequence: u64,
    pub session: Option<String>,
    pub scope: Option<protocol::Scope>,
    pub revision: Option<u64>,
    pub stop: Option<u64>,
    pub inspection: Option<r::InspectionFrame>,
    pub data: m::InspectionData,
}
pub(crate) fn converted<T>(
    reply: Reply<T>,
    inspection: Option<r::InspectionFrame>,
    data: m::InspectionData,
) -> ReadReply {
    ReadReply {
        sequence: reply.event_sequence,
        session: reply.session_id,
        scope: reply.scope,
        revision: reply.state_revision,
        stop: reply.stop_id,
        inspection,
        data,
    }
}
fn source(path: Option<String>, line: Option<String>) -> Option<m::SourceLocation> {
    Some(m::SourceLocation {
        path: path?,
        line: line?.parse().ok()?,
    })
}
fn display_value(value: Option<&str>, expandable: bool) -> String {
    value.unwrap_or(if expandable { "{…}" } else { "Unavailable" }).into()
}
pub(crate) fn variable_presentation(hint: &r::VariablePresentation) -> Box<m::VariablePresentation> {
    let display_type = hint.display_type.as_deref().zip(hint.type_provenance.as_deref())
        .filter(|(name, source)| !name.is_empty() && name.len() <= 4096 && !name.chars().any(char::is_control)
            && matches!(*source, "dwarf_type" | "dwarf_shared_location" | "dwarf_slice_shape"));
    Box::new(m::VariablePresentation {
        display_type: display_type.map(|(name, _)| name.to_owned()),
        type_provenance: display_type.map(|(_, source)| source.to_owned()),
        role: hint.role.clone(),
        preview: None,
        availability: hint.availability.clone(),
        provenance: hint.provenance.clone(),
        display_value: hint.display_value.clone().or_else(|| match hint.availability.as_str() {
            "optimized_out" => Some("Optimized out".into()),
            "unavailable" => Some("Unavailable".into()),
            _ => None,
        }),
    })
}

pub(crate) fn local_variables(result: &r::Locals) -> Vec<m::Variable> {
    let mut rows: Vec<_> = result.variables.iter().map(local_variable).collect();
    if let Some(supplement) = &result.scope_variables {
        let remaining = m::VARIABLE_TREE_LIMIT.saturating_sub(rows.len());
        let mut names: std::collections::BTreeSet<_> = result.variables.iter().map(|row| row.name.as_str()).collect();
        rows.extend(supplement.iter().filter(|row| names.insert(row.name.as_str())).take(remaining).map(local_variable));
    }
    rows
}

pub(crate) fn child_variable(child: &r::Child) -> m::Variable {
    let mut value = child_value(child);
    if let (Some(preview), Some(hint)) = (&child.preview_children, &mut value.presentation) {
        // These fields came from a live varobj. GDB's displayed variant projection
        // can be invalid when evaluated as a standalone expression.
        hint.preview = Some(m::VariablePreview {
            fields: preview.iter().take(8).map(child_value).collect(),
            reported: child.numchild.parse::<u32>().ok().or_else(|| u32::try_from(preview.len()).ok().filter(|_| preview.len() > 8)),
        });
        if hint.role == "active_variant" {
            value.expression = None;
            value.child_expression = None;
        }
    }
    value
}

fn child_value(child: &r::Child) -> m::Variable {
    let path = child.path_expression.clone().filter(|_| child.path_error.is_none());
    let expandable = child.presentation.as_ref().and_then(|hint| hint.expandable)
        .unwrap_or(child.numchild != "0");
    m::Variable {
        presentation: child.presentation.as_ref().map(variable_presentation),
        name: child.exp.clone(),
        expression: path.clone(),
        value: display_value(child.value.as_deref(), expandable),
        type_name: child.type_name.clone(),
        argument: false,
        child_expression: path.filter(|_| expandable),
    }
}

pub(crate) fn local_variable(variable: &r::Variable) -> m::Variable {
    // Toolkit locals use GDB's simple-values mode: aggregate values are omitted.
    // Match BKPT-Debug's seed presentation without probing every scalar on expand.
    let ty = variable.type_name.as_deref().unwrap_or_default();
    let composite = variable.value.is_none()
        || ty.contains(['*', '['])
        || ty.split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|word| matches!(word, "struct" | "union"));
    let composite = variable.presentation.as_ref().and_then(|hint| hint.expandable).unwrap_or(composite);
    m::Variable { presentation: variable.presentation.as_ref().map(variable_presentation), expression: Some(variable.name.clone()),
        name: variable.name.clone(),
        value: display_value(variable.value.as_deref(), composite),
        type_name: variable.type_name.clone(),
        argument: variable.arg.as_deref() == Some("1"),
        child_expression: composite.then(|| variable.name.clone()),
    }
}
pub(crate) fn breakpoint(r: &r::DebugPoint) -> m::Breakpoint {
    m::Breakpoint {
        locations: r.locations.iter().flatten().map(|location| m::BreakpointLocation {
            number: location.number.clone(),
            source: source(location.fullname.clone().or_else(|| location.file.clone()), location.line.clone()),
            address: location.addr.clone(),
            function: location.func.clone(),
            image_id: location.image_id.clone(),
            enabled: match location.enabled.as_deref() { Some("y") => Some(true), Some("n") => Some(false), _ => None },
        }).collect(),
        kind: r.kind.clone(),
        address: r.addr.clone(), number: r.number.clone(),
        location: r.original_location.clone().or_else(|| r.func.clone()).or_else(|| r.addr.clone()).unwrap_or_default(),
        enabled: r.enabled.as_deref() == Some("y"), verified: r.verified, pending: r.is_pending,
        condition: r.cond.clone(), image_id: None, message: r.message.clone(),
        source: source(r.fullname.clone().or_else(|| r.file.clone()), r.line.clone()),
    }
}
pub(crate) fn expression_variable(expression: &str, result: &r::Children) -> m::Variable {
    let expandable = result.total.parse::<u32>().is_ok_and(|count| count > 0)
        || result.has_more.as_deref() == Some("1");
    let expandable = result.presentation.as_ref().and_then(|hint| hint.expandable).unwrap_or(expandable);
    m::Variable { presentation: result.presentation.as_ref().map(variable_presentation), expression: Some(expression.into()),
        name: expression.into(),
        value: display_value(result.value.as_deref(), expandable),
        type_name: result.type_name.clone(),
        argument: false,
        child_expression: expandable.then(|| expression.into()),
    }
}

pub fn register_word(raw: &str) -> Option<u64> {
    crate::parse_address(raw)
        .or_else(|| raw.parse::<u64>().ok())
        .or_else(|| raw.parse::<i64>().ok().map(|v| v as u64))
}

pub(crate) fn registers(bank: &r::Registers) -> Vec<m::Register> {
    bank.registers.iter().map(|register| {
        let word = (!register.fields.is_empty()).then(|| register_word(&register.value)).flatten();
        let fields = register.fields.iter().filter_map(|f| {
            // Recorded hints must agree with the original observation.
            if f.bits == 0 || f.low >= 64 || f.bits > 64 - f.low {
                return None;
            }
            let mask = u64::MAX >> (64 - f.bits);
            if (word? >> f.low) & mask != f.value {
                return None;
            }
            Some(m::RegisterField {
                name: f.name.clone(),
                low: f.low,
                bits: f.bits,
                value: f.value,
                text: f.text.clone(),
            })
        }).collect();
        m::Register {
            name: register.name.clone().unwrap_or_else(|| register.number.clone()),
            value: register.value.clone(),
            fields,
        }
    }).collect()
}

pub(crate) fn system_registers(bank: r::SystemRegisters) -> m::SystemRegisters {
    m::SystemRegisters {
        profile: bank.profile,
        core: bank.core,
        security: bank.security,
        fpu: bank.fpu,
        registers: bank.registers.into_iter().map(|word| m::SystemRegister {
            name: word.name, group: word.group, address: word.address, value: word.value,
        }).collect(),
    }
}

pub(crate) async fn inspect(client: Client, request: &m::InspectionRequest, expression_children: bool) -> Result<ReadReply> {
    let s = &request.context.selection;
    let options = CallOptions {
        scope: Some(protocol::Scope {
            core_id: request.context.endpoint.clone(),
            context_id: s.saved_context.clone(),
        }),
        expected_state_revision: Some(request.context.state_revision),
        timeout_ms: Some(10_000),
    };
    use m::{InspectionData as D, InspectionQuery as Q};
    Ok(match &request.query {
        Q::Disassembly => return crate::disassembly::read(client, request, options).await,
        Q::MemoryExpression { expression,length,allow_side_effects } => {
            let resolved=client.call::<op::MemoryResolve>(protocol::inspection::ResolveAddress {
                expression:expression.clone(),frame:None,image_id:s.image_id.as_ref().map(|i|i.0.clone()),
                mode:protocol::inspection::AddressMode::Auto,
            },options.clone()).await?;
            if resolved.session_id.as_deref()!=Some(&request.context.session_id)
                || resolved.scope.as_ref().is_none_or(|scope|scope.core_id!=request.context.endpoint)
                || resolved.result.source_revision!=request.context.source_revision
                || s.image_id.as_ref().is_some_and(|i|resolved.result.image_id.as_deref().is_some_and(|actual|actual!=i.0)) {
                return Err(Error{code:"stale_context".into(),message:"The memory symbol's core or ELF changed. Read again.".into(),outcome:Outcome::Rejected,remote:None});
            }
            let reply=client.call::<op::Memory>(a::Memory {address:format!("0x{:x}",resolved.result.address),length:*length,allow_side_effects:*allow_side_effects},options).await?;
            let data=D::Memory(reply.result.memory.iter().map(|r|m::MemoryBlock{address:r.begin.clone(),contents:r.contents.clone(),
                image_id:resolved.result.image_id.clone(),symbol:resolved.result.symbol.as_ref().map(|s|s.name.clone())}).collect());
            converted(reply,None,data)
        },
        Q::Globals(filter) => {
            let reply = client.call::<op::Globals>(a::Globals { filter: filter.clone(), limit: 50,
                image_id: s.image_id.as_ref().map(|i| i.0.clone()) }, options).await?;
            let data = D::Globals(reply.result.globals.iter().map(|v| m::GlobalVariable {
                name:v.name.clone(), expression:v.expression.clone(), image_id:v.image_id.clone(),
                type_name:v.kind.clone(), is_static:v.is_static,
            }).collect(), reply.result.complete);
            converted(reply, None, data)
        }
        Q::ValueInfo(expression) => {
            let reply = client.call::<op::SymbolInfo>(protocol::inspection::SymbolInfo {
                name:expression.clone(), frame:Some(s.frame), image_id:s.image_id.as_ref().map(|i|i.0.clone()),
            }, options).await?;
            let data=D::ValueInfo(m::ValueInfo {value:reply.result.value.clone(), type_name:reply.result.r#type.clone(),
                address:reply.result.address.map(u64::from), size:reply.result.size, image_id:reply.result.image_id.clone()});
            let frame=reply.result.inspection.clone(); converted(reply,frame,data)
        }
        Q::Formatted { expression, format } => {
            let format=serde_json::from_value(serde_json::Value::String(format.clone())).expect("model validates format");
            let reply=client.call::<op::Expression>(a::Expression { expression:expression.clone(), format:Some(format),
                frame:Some(s.frame), image_id:s.image_id.as_ref().map(|i|i.0.clone()) },options).await?;
            let data=D::Variables(vec![m::Variable { presentation: None, name:expression.clone(), expression:Some(expression.clone()),
                value:reply.result.value.clone(), type_name:None, argument:false, child_expression:None }]);
            let frame=reply.result.inspection.clone();converted(reply,frame,data)
        }
        Q::Locals => {
            let reply = client
                .call::<op::Locals>(
                    a::Locals {
                        frame: Some(s.frame),
                    },
                    options,
                )
                .await?;
            let data = D::Variables(local_variables(&reply.result));
            let frame = reply.result.inspection.clone();
            converted(reply, frame, data)
        }
        Q::Expression(expression) if expression_children => {
            // Like BKPT-Debug, read the root's type and child count with one bounded
            // child probe. A displayed value alone does not imply expandability.
            let reply = client.call::<op::Children>(a::Children {
                expression: expression.clone(),
                frame: Some(s.frame),
                image_id: s.image_id.as_ref().map(|i| i.0.clone()),
                from: 0,
                limit: 1,
            }, options).await?;
            let data = D::Variables(vec![expression_variable(expression, &reply.result)]);
            let frame = reply.result.inspection.clone();
            converted(reply, frame, data)
        }
        Q::Expression(expression) => {
            let reply = client
                .call::<op::Expression>(
                    a::Expression { format: None,
                        expression: expression.clone(),
                        frame: Some(s.frame),
                        image_id: s.image_id.as_ref().map(|i| i.0.clone()),
                    },
                    options,
                )
                .await?;
            let data = D::Variables(vec![m::Variable { presentation: None, expression: None,
                name: expression.clone(),
                value: reply.result.value.clone(),
                type_name: None,
                argument: false,
                child_expression: None,
            }]);
            let frame = reply.result.inspection.clone();
            converted(reply, frame, data)
        }
        Q::Children(expression) | Q::ChildrenPage { expression, .. } => {
            let page_from = match &request.query { Q::ChildrenPage { from, .. } => Some(*from), _ => None };
            let reply = client
                .call::<op::Children>(
                    a::Children {
                        expression: expression.clone(),
                        frame: Some(s.frame),
                        image_id: s.image_id.as_ref().map(|i| i.0.clone()),
                        from: page_from.unwrap_or(0),
                        limit: if page_from.is_some() { 32 } else { 128 },
                    },
                    options,
                )
                .await?;
            let variables: Vec<_> =
                reply
                    .result
                    .children
                    .iter()
                    .map(child_variable)
                    .collect();
            let data = if page_from.is_some() {
                let end = reply.result.from.saturating_add(variables.len() as u32);
                let has_more = reply.result.has_more.as_deref() == Some("1")
                    || reply.result.total.parse::<u32>().is_ok_and(|total| end < total);
                D::Children(m::VariableChildren {
                    presentation: reply.result.presentation.as_ref().map(variable_presentation),
                    variables, from: reply.result.from, has_more,
                })
            } else { D::Variables(variables) };
            let frame = reply.result.inspection.clone();
            converted(reply, frame, data)
        }
        Q::Stack => {
            let reply = client
                .call::<op::Stack>(a::Stack { limit: 128 }, options)
                .await?;
            let data = D::Stack(
                reply
                    .result
                    .frames
                    .iter()
                    .map(crate::replay::stack_frame)
                    .collect(),
            );
            converted(reply, None, data)
        }
        Q::SystemRegisters => {
            let reply = client.call::<op::SystemRegisters>(a::Empty {}, options).await?;
            let data = D::SystemRegisters(system_registers(reply.result.clone()));
            converted(reply, None, data)
        }
        Q::Registers => {
            let reply = client.call::<op::Registers>(a::Empty {}, options).await?;
            let data = D::Registers(registers(&reply.result));
            converted(reply, None, data)
        }
        Q::Memory {
            address,
            length,
            allow_side_effects,
        } => {
            let reply = client
                .call::<op::Memory>(
                    a::Memory {
                        address: format!("0x{address:x}"),
                        length: *length,
                        allow_side_effects: *allow_side_effects,
                    },
                    options,
                )
                .await?;
            let data = D::Memory(
                reply
                    .result
                    .memory
                    .iter()
                    .map(|r| m::MemoryBlock {
                        address: r.begin.clone(),
                        contents: r.contents.clone(),
                        image_id: None,
                        symbol: None,
                    })
                    .collect(),
            );
            converted(reply, None, data)
        }
        Q::Breakpoints => {
            let mut reply = client.call::<op::Breakpoints>(a::Empty {}, options.clone()).await?;
            let mut points=reply.result.breakpoints.iter().map(breakpoint).collect::<Vec<_>>();
            if client.capabilities().supports("watchpoint.list") {
                let watch=client.call::<op::Watchpoints>(a::Empty {},options).await?;
                if watch.session_id != reply.session_id || watch.scope.as_ref().map(|s|(&s.core_id,&s.context_id)) != reply.scope.as_ref().map(|s|(&s.core_id,&s.context_id)) || watch.state_revision != reply.state_revision || watch.stop_id != reply.stop_id {
                    return Err(bkpt_client::Error {code:"stale_context".into(),message:"Core changed while reading breakpoints".into(),outcome:Outcome::Rejected,remote:None});
                }
                reply.event_sequence=reply.event_sequence.max(watch.event_sequence);
                for raw in &watch.result.watchpoints {
                    let mut point=breakpoint(raw);point.number=format!("watch:{}",point.number);
                    point.location=format!("{} · {}",raw.kind.as_deref().unwrap_or("Data breakpoint"),raw.what.as_deref().or(raw.exp.as_deref()).unwrap_or("Memory"));
                    points.push(point);
                }
            }
            converted(reply,None,D::Breakpoints(points))
        }
    })
}

#[cfg(test)]
mod local_tests {
    use super::*;

    #[test]
    fn register_hints_are_optional_and_keep_zero_values() {
        let bank: r::Registers = serde_json::from_value(serde_json::json!({"registers": [
            {"number":"0", "name":"r0", "value":"0x0"},
            {"number":"25", "name":"xpsr", "value":"0x69000000", "fields":[
                {"name":"N", "low":31, "bits":1, "value":0, "text":"Negative flag"},
                {"name":"Z", "low":30, "bits":1, "value":0, "text":"Inconsistent"},
                {"name":"invalid", "low":0, "bits":0, "value":0, "text":""}
            ]}
        ]})).unwrap();
        let rows = registers(&bank);
        assert!(rows[0].fields.is_empty());
        assert_eq!(rows[1].value, "0x69000000");
        assert_eq!(rows[1].fields.len(), 1);
        assert_eq!(rows[1].fields[0].value, 0);
        assert_eq!(rows[1].fields[0].text, "Negative flag");
    }

    #[test]
    fn breakpoint_retains_resolved_and_pending_locations_under_the_parent() {
        let raw: r::DebugPoint = serde_json::from_value(serde_json::json!({
            "number":"7","enabled":"y","verified":true,"is_pending":false,"addr":"<MULTIPLE>",
            "locations":[{"number":"7.1","addr":"0x08000000","file":"main.rs","line":"21","enabled":"y"},
                         {"number":"7.2","addr":"<PENDING>"}]
        })).unwrap();
        let bound = breakpoint(&raw);
        assert_eq!(bound.number, "7");
        assert_eq!(bound.locations.len(), 2);
        assert!(bound.locations[0].resolved());
        assert!(!bound.locations[1].resolved());
        assert_eq!(bound.locations[0].source.as_ref().unwrap().line, 21);
    }

    #[test]
    fn watchpoint_access_survives_friendly_location_replacement() {
        for kind in ["hw watchpoint", "read watchpoint", "acc watchpoint"] {
            let raw: r::DebugPoint = serde_json::from_value(serde_json::json!({
                "number":"5", "type":kind, "enabled":"y", "verified":true,
                "is_pending":false, "what":"*(unsigned int *)0x20000000"
            })).unwrap();
            let mut point = breakpoint(&raw);
            point.location = "sample".into();
            assert_eq!(point.kind.as_deref(), Some(kind));
        }
    }

    #[test]
    fn omitted_aggregate_summaries_are_not_reported_as_unavailable() {
        assert_eq!(display_value(None, true), "{…}");
        assert_eq!(display_value(None, false), "Unavailable");
        assert_eq!(display_value(Some("<optimized out>"), true), "<optimized out>");
        assert_eq!(display_value(Some("42"), false), "42");
    }

    #[test]
    fn expression_arrows_follow_child_metadata_not_the_display_value() {
        for (ty, value, total, expandable) in [
            ("uint32_t", "107", "0", false),
            ("char *", "0x20000000", "0", false),
            ("struct Packet", "{...}", "2", true),
            ("Packet", "{...}", "2", true),
            ("uint32_t [4]", "[4]", "4", true),
        ] {
            let result: r::Children = serde_json::from_value(serde_json::json!({
                "expression": "input", "type": ty, "value": value, "total": total,
                "from": 0, "children": [], "has_more": "0"
            })).unwrap();
            let row = expression_variable("input", &result);
            assert_eq!(row.child_expression.is_some(), expandable, "{ty}");
            assert_eq!(row.value, value);
            assert_eq!(row.type_name.as_deref(), Some(ty));
        }
    }

    #[test]
    fn scalar_locals_and_arguments_have_no_expansion_arrow() {
        for (name, ty, value, argument) in [
            ("spin", "volatile uint32_t", "0", false),
            ("input", "uint32_t", "107", true),
            ("sample", "volatile uint32_t", "149", false),
            ("union_count", "unsigned int", "5", false),
        ] {
            let seed: r::Variable = serde_json::from_value(serde_json::json!({
                "name": name, "type": ty, "value": value, "arg": if argument { "1" } else { "0" }
            })).unwrap();
            let row = local_variable(&seed);
            assert!(row.child_expression.is_none(), "{name}");
            assert_eq!(row.value, value);
            assert_eq!(row.argument, argument);
        }
    }

    #[test]
    fn raw_locals_and_supplemental_scope_keep_distinct_evidence() {
        let result: r::Locals = serde_json::from_value(serde_json::json!({
            "variables":[{"name":"_task_context","type":"core::future::ResumeTy","arg":"1",
                "presentation":{"role":"compiler_internal","availability":"not_reported","provenance":"gdb_mi"}}],
            "scope_variables":[{"name":"led",
                "presentation":{"role":"unknown","availability":"optimized_out","provenance":"gdb_scope","expandable":false}}]
        })).unwrap();
        let rows = super::local_variables(&result);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].presentation.as_ref().unwrap().role, "compiler_internal");
        assert_eq!(rows[0].child_expression.as_deref(), Some("_task_context"));
        assert_eq!(rows[1].name, "led");
        assert_eq!(rows[1].presentation.as_ref().unwrap().display_value.as_deref(), Some("Optimized out"));
        assert!(rows[1].child_expression.is_none());
    }

    #[test]
    fn rust_display_type_keeps_the_raw_type_and_requires_evidence() {
        let mut wire = serde_json::json!({
            "name":"raw", "type":"*mut u16", "value":"0x20001000",
            "presentation":{"role":"unknown", "availability":"available", "provenance":"gdb_mi",
                "display_type":"pointer to u16", "type_provenance":"dwarf_shared_location"}
        });
        let decode = |v: &serde_json::Value| super::local_variable(&serde_json::from_value(v.clone()).unwrap());
        let row = decode(&wire);
        assert_eq!(row.type_name.as_deref(), Some("*mut u16"));
        let shown = row.presentation.unwrap();
        assert_eq!(shown.display_type.as_deref(), Some("pointer to u16"));
        assert_eq!(shown.type_provenance.as_deref(), Some("dwarf_shared_location"));
        wire["presentation"]["display_type"] = "slice of u16".into();
        wire["presentation"]["type_provenance"] = "dwarf_slice_shape".into();
        assert_eq!(decode(&wire).presentation.unwrap().display_type.as_deref(), Some("slice of u16"));
        for unsupported in [serde_json::Value::Null, "unknown".into()] {
            wire["presentation"]["type_provenance"] = unsupported;
            let row = decode(&wire);
            assert_eq!(row.type_name.as_deref(), Some("*mut u16"));
            assert!(row.presentation.unwrap().display_type.is_none());
        }
    }

    #[test]
    fn captured_fields_are_bounded_and_only_confirmed_paths_remain_usable() {
        let hint = serde_json::json!({"role":"source","availability":"available","provenance":"gdb_mi"});
        let field = serde_json::json!({"exp":"field","name":"var.1","numchild":"1","path_expression":"v.field",
            "presentation":hint,"preview_children":[{"exp":"extra","name":"var.1.0","numchild":"0"}]});
        let mut wire = serde_json::json!({"exp":"v","name":"var","numchild":"12","path_expression":"v",
            "presentation":hint,"preview_children":vec![field;10]});
        let row = super::child_variable(&serde_json::from_value(wire.clone()).unwrap());
        assert_eq!(row.expression.as_deref(), Some("v"));
        let preview = row.presentation.unwrap().preview.unwrap();
        assert_eq!((preview.reported, preview.fields.len()), (Some(12), 8));
        assert_eq!(preview.fields[0].child_expression.as_deref(), Some("v.field"));
        assert!(preview.fields[0].presentation.as_ref().unwrap().preview.is_none());
        wire["presentation"]["role"] = "active_variant".into();
        let row = super::child_variable(&serde_json::from_value(wire).unwrap());
        assert!(row.expression.is_none() && row.child_expression.is_none());
    }

    #[test]
    fn same_address_frames_and_legacy_symbols_keep_their_identity() {
        let result: r::Stack = serde_json::from_value(serde_json::json!({"frames":[
            {"level":"0","addr":"0x42","func":"example::main::{async_fn#0}","line":"21","file":"main.rs",
                "presentation":{"display_name":"main [async]","classification":"application","language":"rust","provenance":"heuristic"}},
            {"level":"1","addr":"0x42","func":"executor::poll",
                "presentation":{"display_name":"poll","classification":"runtime","language":"rust","provenance":"heuristic"}},
            {"level":"2","addr":"0x40","func":"c_entry"},
            {"level":"3","addr":"0x3c"}
        ]})).unwrap();
        let frames: Vec<_> = result.frames.iter().map(crate::replay::stack_frame).collect();
        assert_eq!(frames[0].display_name(), "main [async]");
        assert_eq!(frames[0].function, "example::main::{async_fn#0}");
        assert_eq!(frames[0].address, frames[1].address);
        assert_ne!(frames[0].level, frames[1].level);
        assert_eq!(frames[1].group_label(), Some("Runtime frames"));
        assert_eq!(frames[2].display_name(), "c_entry");
        assert!(frames[2].group_label().is_none());
        assert_eq!(frames[3].display_name(), "??");
    }

    #[test]
    fn aggregate_and_pointer_locals_keep_their_expansion_identity() {
        for (ty, value) in [
            ("Packet", None), // Aggregate behind a typedef: simple-values omits it.
            ("struct Packet", Some("{...}")),
            ("union Payload", Some("{...}")),
            ("uint32_t [4]", None),
            ("const uint32_t *", Some("0x20000000")),
        ] {
            let seed: r::Variable = serde_json::from_value(serde_json::json!({
                "name": "payload", "type": ty, "value": value
            })).unwrap();
            let row = local_variable(&seed);
            assert_eq!(row.child_expression.as_deref(), Some("payload"));
            assert_eq!(row.value, value.unwrap_or("{…}"));
        }
    }
}
