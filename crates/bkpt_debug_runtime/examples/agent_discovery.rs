// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_client::protocol::results::OperationDescription;
use bkpt_debug_runtime::{Snapshot, agent_discovery};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::Arc;

// Historical control condition: adding future adapters must not change this baseline.
const BASELINE: &[(&str, &str)] = &[
    ("run.continue", "execute"), ("run.pause", "halt"), ("run.step", "execute"),
    ("run.to", "execute"), ("registers.read", "inspect"), ("stack.list", "inspect"),
    ("variables.locals", "inspect"), ("expression.read", "inspect"),
    ("breakpoint.list", "none"), ("breakpoint.add", "debug_resource"), ("breakpoint.remove", "debug_resource"),
];

#[derive(Deserialize)]
struct Manifest {
    operations: Vec<OperationDescription>,
    identity: Option<bkpt_client::protocol::identity::Identity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    core_role: Option<String>,
    category: Option<String>,
    query: Option<String>,
    operation: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

fn lookup(snapshot: &Snapshot, line: &str) -> Result<Value, String> {
    let request: Request = serde_json::from_str(line).map_err(|error| error.to_string())?;
    if request
        .core_role
        .as_ref()
        .is_some_and(|role| role.is_empty() || role.len() > 128)
        || request
            .category
            .as_ref()
            .is_some_and(|category| category.is_empty() || category.len() > 64)
    {
        return Err("Invalid category or core role".into());
    }
    match request.action.as_str() {
        "baseline" if request.category.is_none() && request.query.is_none() && request.operation.is_none()
            && request.offset.is_none() && request.limit.is_none() && request.core_role.is_none() => {
            // Frozen pre-discovery baseline, intentionally not the growing host allowlist.
            Ok(json!({"operations":snapshot.toolkit_operations.iter()
                .filter(|operation| BASELINE.iter().any(|(name,effect)| operation.name == *name && operation.effect == *effect))
                .map(|operation| json!({"name":operation.name,"description":operation.description,"effect":operation.effect})).collect::<Vec<_>>()}))
        }
        "catalog" | "discover" => {
            if request.operation.is_some() || (request.action == "catalog" && request.query.is_some())
                || (request.action == "discover" && request.query.as_ref().is_none_or(|query| query.trim().is_empty())) {
                return Err("catalog has no query; discover requires query; neither accepts operation".into());
            }
            agent_discovery::catalog(snapshot,"evaluation",request.core_role.as_deref(),request.category.as_deref(),request.query.as_deref(),
                request.offset.unwrap_or(0),request.limit.unwrap_or(if request.action == "discover" {5} else {128}))
        }
        "describe" if request.category.is_none() && request.query.is_none() && request.offset.is_none() && request.limit.is_none() => {
            let name = request.operation.as_deref().filter(|name| !name.is_empty() && name.len() <= 128).ok_or("operation is required")?;
            agent_discovery::describe(snapshot,"evaluation",request.core_role.as_deref(),name)
        }
        _ => Err("This evaluation entry point accepts only valid discovery requests; it cannot execute operations".into()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_path = std::env::args().nth(1).ok_or("Usage: agent_discovery CAPABILITIES_JSON | --engine TOOLKIT_PATH; JSONL requests on stdin. No hardware is opened.")?;
    let snapshot = if manifest_path == "--engine" {
        let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::current_dir()?);
        setup.app_toolkit = Some(
            std::env::args()
                .nth(2)
                .ok_or("Missing Toolkit path")?
                .into(),
        );
        let runtime = bkpt_debug_runtime::Runtime::new(setup)?;
        let result = runtime.load_agent_catalog()?.blocking_recv()?;
        let snapshot = runtime.snapshots().borrow().clone();
        let cleanup = runtime.shutdown_before_exit();
        result?;
        if !cleanup.processes_released {
            return Err(cleanup.message.into());
        }
        if snapshot.connection.is_some() {
            return Err("Discovery unexpectedly opened a session".into());
        }
        snapshot
    } else {
        let manifest: Manifest = serde_json::from_reader(std::fs::File::open(manifest_path)?)?;
        Snapshot {
            agent_policy: bkpt_debug_runtime::AgentPolicy::from_operations(&manifest.operations),
            toolkit_operations: Arc::new(manifest.operations),
            toolkit_identity: manifest.identity,
            ..Default::default()
        }
    };
    let mut output = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let result = lookup(&snapshot, &line?);
        writeln!(
            output,
            "{}",
            match result {
                Ok(value) => json!({"ok":true,"result":value}),
                Err(error) => json!({"ok":false,"error":error}),
            }
        )?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_discovery_does_not_silently_broaden_into_a_catalog() {
        let snapshot = Snapshot::default();
        for value in [
            json!({"action":"discover","category":"execution"}),
            json!({"action":"catalog","query":"step"}),
            json!({"action":"catalog","offset":-1}),
            json!({"action":"catalog","limit":"5"}),
            json!({"action":"describe","operation":"run.step","arguments":{}}),
            json!({"action":"execute","operation":"run.continue"}),
        ] {
            let error = lookup(&snapshot, &value.to_string()).unwrap_err();
            assert!(!error.contains("catalog_not_loaded"), "{value}: {error}");
        }
    }
}
