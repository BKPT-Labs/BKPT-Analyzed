// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Snapshot;
use bkpt_client::protocol::{capabilities::Support, results::OperationDescription};
use bkpt_debug_model::{RunState, config::CoreRole};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const CONTRACT_REVISION: u32 = 3;

pub fn category(name: &str) -> &'static str {
    match name.split('.').next().unwrap_or("") {
        "run" => "execution",
        "stack" | "frame" | "registers" | "variables" | "expression" | "source" => "inspection",
        "memory" | "svd" => "memory_peripherals",
        "breakpoint" | "watchpoint" => "breakpoints_watchpoints",
        "rtos" | "context" => "rtos",
        "watch" | "profile" | "activity" | "domain" => "sampling_profiling",
        "trace" | "etm" | "ntrace" | "recorder" => "trace_recordings",
        "recording" => "recordings",
        "symbol" | "symbols" | "elf" => "symbols_images",
        "fault" | "security" => "faults_security",
        "session" | "core" | "target" | "probe" | "engine" | "initialize" | "capabilities"
        | "license" | "firmware" => "session_configuration",
        _ => "other",
    }
}

pub fn host_constraints(snapshot: &Snapshot, name: &str) -> Value {
    let mut rules = match name {
        "run.continue" | "run.to" => json!({"arguments":{"wait":false}}),
        "breakpoint.add" => json!({"required":["image_id"]}),
        "breakpoint.remove" => json!({"note":"Removing a saved source breakpoint also updates project configuration"}),
        "breakpoint.condition" => json!({"note":"Condition edits also update saved intent for this core/image target"}),
        "recording.mark" => json!({"note":"Requires session recording chosen at attach; author is bound to this conversation"}),
        "watch.start" => json!({"event_interval_ms_min":50,"note":"Delivery is batched; sampling interval remains the requested cadence"}),
        _ => json!({}),
    };
    if let Some(Ok(contract)) = snapshot.agent_policy.get(name) {
        if contract.wait { rules["arguments"]["wait"] = json!(false); }
        if contract.batch { rules["event_interval_ms_min"] = json!(50); }
        if contract.family == crate::agent_policy::Family::Marker {
            rules["note"] = json!("Requires session recording chosen at attach; author is bound to this conversation");
        }
        if contract.family == crate::agent_policy::Family::RtosTasks {
            rules["arguments"]["limit"] = json!(256);
            rules["note"] = json!("Keep the shared RTOS inventory complete; the observation can still be truncated");
        }
        if contract.family == crate::agent_policy::Family::Activity && contract.mutates() {
            rules["capture_conflicts"] = json!("Explicitly stop the reported conflicting activity before starting a replacement; existing captures are never silently displaced");
        }
        if contract.family == crate::agent_policy::Family::Trace && contract.mutates() {
            rules["output"] = json!("If present, use a new absolute path. Stop an owned capture before replacing it. Agent-specified output stays externally managed; it is not marked for automatic deletion by the IDE recording store");
        }
    }
    rules
}

fn host_access(snapshot: &Snapshot, operation: &OperationDescription) -> &'static str {
    if snapshot.agent_policy.get(&operation.name).is_some_and(Result::is_ok) { "execute" } else { "not_exposed" }
}

fn host_alternative(name: &str) -> Value {
    match name {
        "session.open" => {
            json!({"action":"attach","restriction":"Human approval; attach and halt configured target only; optional record at attach"})
        }
        "session.close" => {
            json!({"action":"end","restriction":"Only the creator agent while it owns control; human may end any session"})
        }
        "session.status" | "core.list" => {
            json!({"action":"status","restriction":"Shared runtime snapshot, not a raw Toolkit call"})
        }
        _ => Value::Null,
    }
}

fn selected_core<'a>(
    snapshot: &'a Snapshot,
    role: Option<&str>,
) -> Option<&'a bkpt_debug_model::CoreState> {
    let connection = snapshot.connection.as_ref()?;
    match role {
        Some(role) => connection.cores().get(&CoreRole::from(role)),
        None if connection.cores().len() == 1 => connection.cores().values().next(),
        _ => None,
    }
}

fn availability(
    snapshot: &Snapshot,
    operation: &OperationDescription,
    conversation: &str,
    role: Option<&str>,
) -> Value {
    let core = selected_core(snapshot, role);
    let mut target_support = "unknown";
    let mut target_reasons = Vec::new();
    if let Some(report) = &snapshot.target_capabilities {
        let features = report.target.values().chain(
            report
                .cores
                .iter()
                .filter(|entry| core.is_some_and(|core| core.endpoint == entry.core_id))
                .flat_map(|entry| entry.features.values()),
        );
        let matched = features
            .filter(|feature| feature.operations.contains(&operation.name))
            .collect::<Vec<_>>();
        if matched
            .iter()
            .any(|feature| feature.state == Support::Unsupported)
        {
            target_support = "unsupported";
        } else if !matched.is_empty()
            && matched
                .iter()
                .all(|feature| feature.state == Support::Supported)
        {
            target_support = "supported";
        }
        target_reasons.extend(matched.iter().map(
            |feature| json!({"code":feature.code,"reason":feature.reason,"state":feature.state}),
        ));
    }
    let mut blocked = Vec::new();
    if host_access(snapshot, operation) != "execute" {
        blocked.push("not_available_through_execute");
    }
    if operation.requires_session && snapshot.connection.is_none() {
        blocked.push("no_live_session");
    }
    if operation.scope == "core" && core.is_none() {
        blocked.push("choose_connected_core_role");
    }
    if target_support == "unsupported" {
        blocked.push("unsupported_on_target");
    }
    if host_access(snapshot, operation) == "execute" {
        if operation.requires_session && !snapshot.control.owned_by(conversation) {
            blocked.push("human_control_grant_required");
        }
        if operation.requires_session && snapshot.recorded_mode {
            blocked.push("recorded_mode");
        }
        if snapshot.busy.is_some() {
            blocked.push("runtime_busy");
        }
        if operation.requires_session && (snapshot.needs_refresh
            || snapshot
                .connection
                .as_ref()
                .is_some_and(|connection| !connection.synchronized()))
        {
            blocked.push("refresh_session_status");
        }
        if operation.requires_halt && core.is_some_and(|core| core.state != RunState::Halted
            && !snapshot.runs_without_halt(&core.endpoint, &operation.name))
        {
            blocked.push("requires_halt");
        }
    }
    json!({"host_access":host_access(snapshot, operation),"target_support":target_support,
        "target_reasons":target_reasons,"blocked_by":blocked})
}

fn words(text: &str) -> BTreeSet<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| word.len() > 1)
        .map(str::to_lowercase)
        .filter(|word| {
            !matches!(
                word.as_str(),
                "the"
                    | "and"
                    | "for"
                    | "with"
                    | "this"
                    | "that"
                    | "from"
                    | "can"
                    | "you"
                    | "how"
                    | "what"
                    | "does"
                    | "please"
                    | "into"
                    | "one"
                    | "its"
                    | "while"
            )
        })
        .collect()
}

fn search_score(operation: &OperationDescription, query: &str) -> usize {
    if operation.name.eq_ignore_ascii_case(query.trim()) {
        return 10000;
    }
    let terms = words(query);
    let names = words(&operation.name);
    let description = words(&operation.description);
    let categories = words(category(&operation.name));
    terms
        .iter()
        .map(|term| {
            usize::from(names.contains(term)) * 6
                + usize::from(description.contains(term)) * 2
                + usize::from(categories.contains(term))
        })
        .sum()
}

fn card(
    snapshot: &Snapshot,
    operation: &OperationDescription,
    conversation: &str,
    role: Option<&str>,
) -> Value {
    json!({"name":operation.name,"category":category(&operation.name),"description":operation.description,
        "effect":operation.effect,"scope":operation.scope,"requires_session":operation.requires_session,
        "requires_halt":operation.requires_halt,"availability":availability(snapshot,operation,conversation,role)})
}

pub fn catalog(
    snapshot: &Snapshot,
    conversation: &str,
    role: Option<&str>,
    family: Option<&str>,
    query: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<Value, String> {
    if snapshot.toolkit_operations.is_empty() {
        return Err("catalog_not_loaded: No Toolkit directory has been negotiated. Do not attach hardware just to look up commands.".into());
    }
    if !(1..=128).contains(&limit) || offset > 100000 {
        return Err("Discovery requires limit 1..128 and offset 0..100000".into());
    }
    if query.is_some_and(|query| query.trim().is_empty() || query.len() > 512) {
        return Err("Search requires query of 1..512 bytes".into());
    }
    let mut categories = BTreeMap::<&str, usize>::new();
    for operation in snapshot.toolkit_operations.iter() {
        *categories.entry(category(&operation.name)).or_default() += 1;
    }
    if family.is_some_and(|family| !categories.contains_key(family)) {
        return Err("Unknown category; use catalog without a category to list every family".into());
    }
    let mut candidates = snapshot
        .toolkit_operations
        .iter()
        .filter(|operation| family.is_none_or(|family| category(&operation.name) == family))
        .map(|operation| {
            (
                query.map_or(0, |query| search_score(operation, query)),
                operation,
            )
        })
        .filter(|(score, _)| query.is_none() || *score > 0)
        .collect::<Vec<_>>();
    candidates.sort_by(|(left_score, left), (right_score, right)| {
        right_score.cmp(left_score).then(left.name.cmp(&right.name))
    });
    let total = candidates.len();
    let entries = candidates
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(_, operation)| card(snapshot, operation, conversation, role))
        .collect::<Vec<_>>();
    let next = offset.saturating_add(entries.len());
    Ok(
        json!({"contract_revision":CONTRACT_REVISION,"toolkit_identity":snapshot.toolkit_identity,
        "session_epoch":snapshot.session_epoch,"catalog_scope":"last_negotiated_toolkit_directory",
        "total_operations":snapshot.toolkit_operations.len(),"categories":categories,"matched":total,
        "offset":offset,"next_offset":if next<total {Some(next)} else {None},"operations":entries,
        "instruction":"Discovery grants no control; runtime admission is rechecked on every execution. Only host_access:execute uses execute; inspect blocked_by and request current status. A search miss is not proof of absence: browse the complete catalog. Describe the selected operation for its exact contract."}),
    )
}

pub fn describe(
    snapshot: &Snapshot,
    conversation: &str,
    role: Option<&str>,
    name: &str,
) -> Result<Value, String> {
    let operation = snapshot
        .toolkit_operations
        .iter()
        .find(|operation| operation.name == name)
        .ok_or("unknown_operation: Not present in the negotiated Toolkit directory")?;
    let mut value = card(snapshot, operation, conversation, role);
    value["arguments"] = json!(operation.arguments);
    value["host_constraints"] = host_constraints(snapshot, name);
    value["host_contract_error"] = snapshot.agent_policy.get(name).and_then(|result| result.as_ref().err()).map_or(Value::Null, |error| json!(error));
    value["result_keys"] = json!(
        operation
            .result
            .get("properties")
            .and_then(Value::as_object)
            .map(|properties| properties.keys().collect::<Vec<_>>())
            .unwrap_or_default()
    );
    value["calling_convention"] = if host_access(snapshot, operation) == "execute" {
        json!({"tool":"bkpt_debug","action":"execute","operation":name,
        "scope":"Core scope: use core_role from status and optional context_id from a saved context. Engine and target scope: omit core_role. Group core_ids are connected endpoints from status",
        "observations":"Bounded shared observations; inspect truncation and outcome. No automatic retry on unknown outcome."})
    } else {
        Value::Null
    };
    value["host_alternative"] = host_alternative(name);
    value["toolkit_identity"] = json!(snapshot.toolkit_identity);
    value["contract_revision"] = json!(CONTRACT_REVISION);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalog_is_complete_paginated_and_does_not_expand_execution() {
        let state = crate::tests::state().await;
        let snapshot = state.snapshot();
        let original_adapters = snapshot.agent_operations.len();
        let mut found = BTreeSet::new();
        let mut offset = 0;
        loop {
            let page = catalog(&snapshot, "agent", Some("control"), None, None, offset, 7).unwrap();
            for operation in page["operations"].as_array().unwrap() {
                assert!(found.insert(operation["name"].as_str().unwrap().to_string()));
            }
            match page["next_offset"].as_u64() {
                Some(next) => offset = next as usize,
                None => break,
            }
        }
        let expected = snapshot
            .toolkit_operations
            .iter()
            .map(|operation| operation.name.clone())
            .collect();
        assert_eq!(found, expected);
        assert!(found.contains("rtos.tasks"));
        assert_eq!(snapshot.agent_operations.len(), original_adapters);
        let task = describe(&snapshot, "agent", Some("control"), "rtos.tasks").unwrap();
        assert_eq!(task["availability"]["host_access"], "execute");
        assert!(!task["calling_convention"].is_null());
        let attach = describe(&snapshot, "agent", None, "session.open").unwrap();
        assert_eq!(attach["host_alternative"]["action"], "attach");
        assert!(attach["calling_convention"].is_null());
        assert!(catalog(&snapshot, "agent", None, Some("invented"), None, 0, 5).is_err());
    }

    #[tokio::test]
    async fn what_toolkit_says_about_a_core_decides_whether_it_must_halt() {
        let mut state = crate::tests::state().await;
        let mut status = crate::tests::status(0);
        status.result.cores = ["ap0", "ap3"].map(|core| serde_json::from_value(crate::tests::core(core, true)).unwrap()).into();
        status.result.capabilities.report = serde_json::from_value(json!({"target":{},"cores":[{
            "core_id":"ap3","features":{"etm":{"state":"supported","code":"available","reason":"",
            "evidence":"native_scan","operations":["etm.arm"],"while_running":true}}}]})).unwrap();
        state.status(status).unwrap();
        let snapshot = state.snapshot();
        let must_halt = |role| describe(&snapshot, "agent", Some(role), "etm.arm").unwrap()["availability"]["blocked_by"]
            .as_array().unwrap().contains(&json!("requires_halt"));
        assert!(must_halt("control"), "Toolkit says nothing about this one, so the directory counts");
        assert!(!must_halt("worker"));
    }

    #[tokio::test]
    async fn current_core_and_human_control_are_not_cached_with_the_directory() {
        let mut state = crate::tests::state().await;
        let mut status = crate::tests::status(0);
        status.result.capabilities.report = serde_json::from_value(json!({"target":{},"cores":[{
            "core_id":"ap0","features":{"debug":{"state":"unsupported","code":"locked",
            "reason":"Debug access is locked","evidence":"native_readiness","operations":["run.step"]}}}]})).unwrap();
        state.status(status).unwrap();
        let mut snapshot = state.snapshot();
        let first = describe(&snapshot, "agent", Some("control"), "run.step").unwrap();
        assert_eq!(first["availability"]["target_support"], "unsupported");
        let peer = describe(&snapshot, "agent", Some("worker"), "run.step").unwrap();
        assert_eq!(peer["availability"]["target_support"], "unknown");
        assert!(
            peer["availability"]["blocked_by"]
                .as_array()
                .unwrap()
                .contains(&json!("human_control_grant_required"))
        );
        let directory = snapshot.toolkit_operations.clone();
        snapshot.control.driver = crate::DebugActor::Agent("agent".into());
        let granted = describe(&snapshot, "agent", Some("worker"), "run.step").unwrap();
        assert!(
            !granted["availability"]["blocked_by"]
                .as_array()
                .unwrap()
                .contains(&json!("human_control_grant_required"))
        );
        snapshot.control.driver = crate::DebugActor::Human;
        let revoked = describe(&snapshot, "agent", Some("worker"), "run.step").unwrap();
        assert!(
            revoked["availability"]["blocked_by"]
                .as_array()
                .unwrap()
                .contains(&json!("human_control_grant_required"))
        );
        assert!(std::sync::Arc::ptr_eq(
            &directory,
            &snapshot.toolkit_operations
        ));
        assert!(
            describe(&snapshot, "agent", None, "run.step").unwrap()["availability"]["blocked_by"]
                .as_array()
                .unwrap()
                .contains(&json!("choose_connected_core_role"))
        );
    }

    #[tokio::test]
    async fn new_transport_replaces_catalog_and_unknown_names_remain_discoverable() {
        let mut state = crate::tests::state().await;
        let mut extra = state.view.toolkit_operations[0].clone();
        extra.name = "future.analysis".into();
        let mut snapshot = state.snapshot();
        std::sync::Arc::make_mut(&mut snapshot.toolkit_operations).push(extra);
        let found = catalog(
            &snapshot,
            "agent",
            None,
            None,
            Some("future.analysis"),
            0,
            5,
        )
        .unwrap();
        assert_eq!(found["operations"][0]["name"], "future.analysis");
        assert_eq!(found["operations"][0]["category"], "other");
        assert_eq!(
            found["operations"][0]["availability"]["host_access"],
            "not_exposed"
        );
        state.view.toolkit_operations = snapshot.toolkit_operations;
        state.view.toolkit_identity = Some(
            serde_json::from_value(json!({"package_version":"old","build_id":"old-build",
            "protocol":{"major":1,"minor":0},"schema_version":1,"schema_id":"old-schema"}))
            .unwrap(),
        );
        state.new_transport(state.capabilities.clone().unwrap());
        assert!(
            !state
                .view
                .toolkit_operations
                .iter()
                .any(|operation| operation.name == "future.analysis")
        );
        assert!(state.view.target_capabilities.is_none());
        assert!(state.view.toolkit_identity.is_none());
        let current = state.snapshot();
        let description = describe(&current, "agent", Some("control"), "run.to").unwrap();
        assert_eq!(description["host_constraints"]["arguments"]["wait"], false);
        assert!(description.get("result").is_none());
    }
}
