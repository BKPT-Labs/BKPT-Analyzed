// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::HaltContext;

#[tokio::test]
async fn confirmed_catches_survive_relaunch_per_endpoint_and_clearing() {
    let mut original = worker().await;
    let (connection, mut peer) = transport(None).await;
    original.test_client = Some(connection.client.clone());
    let halt = HaltContext::capture(original.state.model.connection().unwrap(), &"worker".into()).unwrap();
    let select = || crate::FaultCommand::Configure(vec!["bus".into()]);
    original.request_fault(halt.clone(), select(), true).unwrap();
    let request = peer.request().await;
    assert_eq!(request["scope"]["core_id"], halt.endpoint);
    assert_eq!(request["args"]["classes"], json!(["bus"]));
    assert!(original.state.view.fault_preferences.classes(&original.state.setup, &halt.endpoint).is_empty());
    let response = |request: &Value, classes: Value| json!({
        "id":request["id"],"ok":true,"session_id":"session","scope":request["scope"],
        "state_revision":7,"stop_id":3,"result":{"requested":classes,"enabled":classes,"supported":["bus"],
        "enabled_classes":classes,"supported_classes":["bus"]}
    });
    peer.send(response(&request, json!(["bus"]))).await;
    finish(&mut original).await;
    let before = original.state.snapshot().fault_preferences;
    assert_eq!(before.classes(&original.state.setup, &halt.endpoint), ["bus"]);
    let mut other = original.state.setup.clone();
    other.local.hardware.board.push_str("-other");
    assert!(before.classes(&other, &halt.endpoint).is_empty());
    let mut other = original.state.setup.clone();
    other.root.push("other-project");
    assert!(before.classes(&other, &halt.endpoint).is_empty());
    let mut other = original.state.setup.clone();
    other.local.hardware.architecture.push_str("-other");
    assert!(before.classes(&other, &halt.endpoint).is_empty());
    let mut other = original.state.setup.clone();
    other.local.hardware.simulator.push_str("-other");
    assert!(before.classes(&other, &halt.endpoint).is_empty());
    let mut renamed = original.state.setup.clone();
    renamed.session.cores.reverse();
    for (i, core) in renamed.session.cores.iter_mut().enumerate() {
        core.role = m::config::CoreRole(format!("renamed-{i}"));
    }
    assert_eq!(before.classes(&renamed, &halt.endpoint), ["bus"]);

    original.request_fault(halt.clone(), crate::FaultCommand::Configure(Vec::new()), true).unwrap();
    let request = peer.request().await;
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"invalid_state","message":"already resumed"}})).await;
    finish(&mut original).await;
    assert_eq!(before, original.state.view.fault_preferences);
    let saved = serde_json::to_vec(before.as_ref()).unwrap();
    let mut next = worker().await;
    next.state.setup.root = original.state.setup.root.clone();
    next.test_client = Some(connection.client.clone());
    next.state.view.fault_preferences = std::sync::Arc::new(serde_json::from_slice(&saved).unwrap());
    next.observe_faults();
    for _ in 0..2 {
        let request = peer.request().await;
        let classes = if request["scope"]["core_id"] == halt.endpoint { json!(["bus"]) } else { json!([]) };
        assert_eq!(request["args"]["classes"], classes);
        peer.send(response(&request, classes)).await;
        finish(&mut next).await;
    }
    let current = HaltContext::capture(next.state.model.connection().unwrap(), &halt.role).unwrap();
    next.request_fault(current, crate::FaultCommand::Configure(Vec::new()), true).unwrap();
    let request = peer.request().await;
    peer.send(response(&request, json!([]))).await;
    finish(&mut next).await;
    assert_eq!(next.state.view.fault_preferences.as_ref(), &crate::FaultPreferences::default());
    connection.close().await;
}

#[tokio::test]
async fn fault_catches_are_scoped_and_analyzed_once_across_status_refresh() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.observe_faults();
    worker.observe_faults();
    assert_eq!(worker.tasks.len(), 2);
    let mut endpoints = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let request = peer.request().await;
        assert_eq!(request["op"], "fault.configure");
        assert_eq!(request["args"]["classes"], json!([]));
        endpoints.insert(request["scope"]["core_id"].as_str().unwrap().to_owned());
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":request["scope"],
            "state_revision":7,"stop_id":3,"result":{"requested":[],"enabled":[],"supported":["bus"],
            "enabled_classes":[],"supported_classes":["bus"]}})).await;
        finish(&mut worker).await;
    }
    assert_eq!(endpoints, std::collections::BTreeSet::from(["ap0".to_owned(), "ap3".to_owned()]));
    for role in ["control", "worker"] {
        let configuration = worker.state.view.faults[&role.into()].configuration.as_ref().unwrap();
        assert!(configuration.enabled_classes.is_empty());
        assert_eq!(configuration.supported_classes, ["bus"]);
    }
    let mut status = fixture::status(worker.state.sequence);
    status.result.cores[0].stopped = Some(serde_json::from_value(json!({"reason":"fault","source":{}})).unwrap());
    worker.state.status(status).unwrap();
    worker.observe_faults();
    let request = peer.request().await;
    assert_eq!(request["op"], "fault.analyze");
    assert_eq!(request["scope"]["core_id"], "ap0");
    assert_eq!(request["args"]["fresh"], false);
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":request["scope"],"state_revision":7,"stop_id":3,
        "result":{"fault_evidence":true,"provenance":"halt-snapshot","report":{
        "caught":"vector-catch","exception":{"number":3,"name":"HardFault"},"escalated":true,"root_cause":"Escalated UsageFault",
        "frame":{"trust":"none","note":"Stack unavailable"},"faults":[],"fault_address":{"valid":false},"raw":{}}}})).await;
    finish(&mut worker).await;
    let role = "control".into();
    let state = &worker.state.view.faults[&role];
    assert!(state.capture.as_ref().unwrap().current(worker.state.model.connection()));
    assert!(worker.state.view.faults[&"worker".into()].capture.is_none());
    let mut refresh = fixture::status(worker.state.sequence);
    refresh.result.cores[0].stopped = Some(serde_json::from_value(json!({"reason":"fault","source":{}})).unwrap());
    worker.state.status(refresh).unwrap();
    worker.observe_faults();
    assert!(worker.tasks.is_empty());
    let halt = HaltContext::capture(worker.state.model.connection().unwrap(), &role).unwrap();
    worker.request_fault(halt, crate::FaultCommand::Analyze, true).unwrap();
    let manual = peer.request().await;
    assert_eq!(manual["args"]["fresh"], true);
    peer.send(json!({"id":manual["id"],"ok":false,"error":{"code":"invalid_state","message":"already resumed"}})).await;
    finish(&mut worker).await;
    assert!(worker.state.view.faults[&role].error.is_some());
    connection.close().await;
}

#[tokio::test]
async fn split_register_burst_waits_for_capacity_and_keeps_the_latest_lane_intent() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let inspect = |panel, generation, query| Command::InspectAt {
        panel: m::PanelId(panel),
        selection: m::Selection {core_role: "worker".into(), image_id: None, frame: 0, saved_context: None},
        query, generation,
    };
    for id in 1..=Worker::MAX_ACTIVE_READS as u64 {
        worker.command(inspect(id, 1, m::InspectionQuery::Registers)).await.unwrap();
    }
    let extra = Worker::MAX_ACTIVE_READS as u64 + 1;
    for generation in 2..=3 {
        worker.command(inspect(extra, generation, m::InspectionQuery::SystemRegisters)).await.unwrap();
    }
    assert_eq!(worker.deferred_inspections.len(), 1);
    worker.command(Command::ClosePanel(m::PanelId(1))).await.unwrap();
    worker.pump_deferred_inspections().await;
    assert!(worker.deferred_inspections.is_empty());
    assert_eq!(worker.state.view.inspection_generations[&m::PanelId(extra)], 3);
    let request = loop {
        let request = peer.request().await;
        if request["op"] == "registers.system" {break request;}
        assert_eq!(request["op"], "registers.read");
    };
    assert_eq!(request["scope"]["core_id"], "ap3");
    connection.close().await;
}
