// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{ExecutionWorld, SecurityContext};

fn security_reply(context: &SecurityContext, world: &str) -> Reply<r::Security> {
    Reply { order: 0, event_sequence: 0, wire_bytes: 0, session_id: Some(context.session.clone()),
        scope: Some(p::Scope { core_id: context.endpoint.clone(), context_id: None }),
        state_revision: Some(context.state_revision), stop_id: Some(context.stop_id),
        result: serde_json::from_value(json!({"schema":1,"implemented":world != "not_implemented",
            "enabled":"unknown","state":world,"secure_debug":if world == "not_implemented" {"not_implemented"} else {"enabled"},
            "dscsr":"0x00010000","banks":null})).unwrap() }
}
fn observe(worker: &mut Worker, endpoint: &str, running: bool, revision: u64, stop: u64) {
    let mut core = fixture::core(endpoint, running);
    core["state_revision"] = json!(revision);
    core["stop_id"] = json!(stop);
    let sequence = worker.state.sequence + 1;
    worker.state.event(Event { order: sequence, sequence, body: EventBody::Core(Box::new(
        serde_json::from_value(json!({"type":"event","event":if running {"running"} else {"halted"},
            "seq":sequence.to_string(),"session_id":"session","core":core})).unwrap())) }).unwrap();
}
#[tokio::test]
async fn automatic_security_reads_each_halted_core_once_and_caches_unsupported_per_session() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.read_security();
    worker.read_security();
    assert_eq!(worker.tasks.len(), 2);
    for _ in 0..2 {
        let request = peer.request().await;
        assert_eq!(request["op"], "security.read");
        let endpoint = request["scope"]["core_id"].as_str().unwrap();
        let role: m::config::CoreRole = if endpoint == "ap0" { "control" } else { "worker" }.into();
        let context = &worker.state.security_reads.attempted[&role];
        let reply = security_reply(context, if endpoint == "ap0" { "secure" } else { "not_implemented" });
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":endpoint},
            "state_revision":7,"stop_id":3,"result":reply.result})).await;
        finish(&mut worker).await;
    }
    assert_eq!(worker.state.view.security[&"control".into()].world, ExecutionWorld::Secure);
    assert!(!worker.state.view.security.contains_key(&"worker".into()));
    worker.read_security();
    assert!(worker.tasks.is_empty());
    observe(&mut worker, "ap0", false, 9, 4);
    observe(&mut worker, "ap3", false, 9, 4);
    worker.read_security();
    assert_eq!(worker.tasks.len(), 1); // unsupported peer is remembered across halts
    let request = peer.request().await;
    assert_eq!(request["scope"]["core_id"], "ap0");
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"invalid_state","message":"core resumed"}})).await;
    finish(&mut worker).await;
    worker.read_security();
    assert!(worker.tasks.is_empty()); // no tight retry loop on a refusal
    assert!(!worker.state.view.security[&"control".into()].context.current(worker.state.model.connection()));
    connection.close().await;
}

#[tokio::test]
async fn security_world_rejects_old_halt_wrong_scope_and_previous_session() {
    let mut worker = worker().await;
    let role = "control".into();
    let old = SecurityContext::capture(worker.state.model.connection().unwrap(), &role).unwrap();
    worker.finish_security(old.clone(), Ok(security_reply(&old, "secure")));
    assert!(worker.state.snapshot().security[&role].context.current(worker.state.model.connection()));
    observe(&mut worker, "ap0", true, 8, 3);
    assert!(!worker.state.snapshot().security[&role].context.current(worker.state.model.connection()));
    worker.finish_security(old.clone(), Ok(security_reply(&old, "nonsecure")));
    assert_eq!(worker.state.view.security[&role].world, ExecutionWorld::Secure);
    observe(&mut worker, "ap0", false, 9, 4);
    let current = SecurityContext::capture(worker.state.model.connection().unwrap(), &role).unwrap();
    worker.finish_security(old.clone(), Ok(security_reply(&old, "nonsecure")));
    let mut wrong = security_reply(&current, "nonsecure");
    wrong.scope.as_mut().unwrap().core_id = "ap3".into();
    worker.finish_security(current.clone(), Ok(wrong));
    assert_eq!(worker.state.view.security[&role].world, ExecutionWorld::Secure);
    worker.finish_security(current.clone(), Ok(security_reply(&current, "nonsecure")));
    assert_eq!(worker.state.view.security[&role].world, ExecutionWorld::NonSecure);
    worker.state.model.disconnect();
    assert!(worker.state.snapshot().security.is_empty());
    worker.state.status(fixture::status(worker.state.sequence)).unwrap();
    worker.finish_security(old.clone(), Ok(security_reply(&old, "secure")));
    assert!(worker.state.snapshot().security.is_empty());
}

#[tokio::test]
async fn missing_security_contract_does_not_issue_reads() {
    let mut worker = worker().await;
    let (connection, _) = transport(Some("security.read")).await;
    worker.state.capabilities = Some(connection.client.capabilities().clone());
    worker.test_client = Some(connection.client.clone());
    worker.read_security();
    assert!(worker.tasks.is_empty());
    assert!(worker.state.snapshot().security.is_empty());
    connection.close().await;
}
