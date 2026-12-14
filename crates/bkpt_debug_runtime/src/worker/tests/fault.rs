// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::HaltContext;

#[tokio::test]
async fn fault_catches_are_scoped_and_analyzed_once_across_status_refresh() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.observe_faults();
    worker.observe_faults();
    assert_eq!(worker.tasks.len(), 2);
    for _ in 0..2 {
        let request = peer.request().await;
        assert_eq!(request["op"], "fault.configure");
        assert_eq!(request["args"]["classes"], json!(["all"]));
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":request["scope"],
            "state_revision":7,"stop_id":3,"result":{"requested":["all"],"enabled":["bus"],"supported":["bus"],
            "enabled_classes":["bus"],"supported_classes":["bus"]}})).await;
        finish(&mut worker).await;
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
