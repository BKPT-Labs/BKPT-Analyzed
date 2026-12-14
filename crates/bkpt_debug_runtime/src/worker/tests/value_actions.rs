// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{ValueAction, ValueRequest};

#[tokio::test]
async fn unknown_value_outcome_fences_only_its_core() {
    let mut worker = worker().await;
    let peer = worker.state.model.connection().unwrap().cores()[&"worker".into()].clone();
    worker.finish_value(
        request(&worker),
        Err(bkpt_client::Error {
            code: "timeout".into(),
            message: "Reply timed out".into(),
            outcome: Outcome::Unknown,
            remote: None,
        }),
    );
    assert!(worker
        .state
        .execution
        .needs_refresh
        .contains(&"control".into()));
    assert!(!worker
        .state
        .execution
        .needs_refresh
        .contains(&"worker".into()));
    assert_eq!(
        peer,
        worker.state.model.connection().unwrap().cores()[&"worker".into()]
    );
    assert!(worker.state.view.busy.is_none());
}

#[tokio::test]
async fn bit_edit_preserves_adjacent_bits_and_rejects_a_stale_read() {
    for stale in [false, true] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let mut request = request(&worker);
        let stop = request.context.stop_id;
        let revision = request.context.state_revision;
        request.action = ValueAction::WriteByte { address: 0x20000003, value: 1, bit: Some(3), allow_side_effects: true };
        worker.value_action(request);
        let read = peer.request().await;
        assert_eq!(read["op"], "memory.read");
        assert_eq!(read["args"]["address"], "0x20000003");
        assert_eq!(read["args"]["length"], 1);
        let block = |contents: &str| json!({"begin":"0x20000003","end":"0x20000004","offset":"0x0","contents":contents});
        peer.send(json!({"id":read["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":revision,"stop_id":stop + u64::from(stale),"result":{"memory":[block("A5")]}})).await;
        if !stale {
            let write = peer.request().await;
            assert_eq!(write["op"], "memory.write");
            assert_eq!(write["args"],json!({"address":"0x20000003","data":"ad"}));
            assert_eq!(write["scope"]["core_id"],"ap0");
            peer.send(json!({"id":write["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
                "state_revision":revision,"stop_id":stop,"result":{"address":0x20000003u32,"length":1,"verified":true,"memory":[block("ad")]}})).await;
        }
        finish(&mut worker).await;
        let outcome = worker.state.view.value_outcome.as_ref().unwrap();
        assert_eq!(outcome.values_changed, !stale);
        assert_eq!(outcome.result.is_ok(), !stale);
        if stale {
            assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        }
        connection.close().await;
    }
}

fn request(worker: &Worker) -> ValueRequest {
    let connection = worker.state.model.connection().unwrap();
    let core = &connection.cores()[&"control".into()];
    ValueRequest {
        ticket: 1,
        context: m::InspectionContext {
            session_id: connection.session_id().into(),
            incarnation: connection.incarnation(),
            endpoint: core.endpoint.clone(),
            stop_id: core.stop_id,
            state_revision: core.state_revision,
            source_revision: core.source_revision,
            artifacts: core.artifacts.clone(),
            selection: m::Selection {
                core_role: "control".into(),
                image_id: Some("app".into()),
                frame: 1,
                saved_context: None,
            },
        },
        expression: "packet.header.sequence".into(),
        action: ValueAction::Write("42".into()),
    }
}

#[tokio::test]
async fn stale_value_edit_never_dispatches_or_changes_the_peer() {
    let mut worker = worker().await;
    let peer_before = worker.state.model.connection().unwrap().cores()[&"worker".into()].clone();
    for field in ["stop", "revision", "source", "session", "artifact", "saved"] {
        let mut request = request(&worker);
        match field {
            "stop" => request.context.stop_id += 1,
            "revision" => request.context.state_revision += 1,
            "source" => request.context.source_revision += 1,
            "session" => request.context.session_id = "old".into(),
            "artifact" => request.context.artifacts.clear(),
            _ => request.context.selection.saved_context = Some("task".into()),
        }
        worker.value_action(request);
        assert!(
            worker
                .state
                .view
                .value_outcome
                .as_ref()
                .unwrap()
                .result
                .is_err(),
            "{field}"
        );
        assert!(worker.tasks.is_empty());
        assert!(worker.state.view.busy.is_none());
    }
    assert_eq!(
        &peer_before,
        &worker.state.model.connection().unwrap().cores()[&"worker".into()]
    );
}

#[tokio::test]
async fn value_write_keeps_frame_image_and_local_rejection_recoverable() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.value_action(request(&worker));
    let wire = peer.request().await;
    assert_eq!(wire["op"], "expression.write");
    assert_eq!(wire["scope"]["core_id"], "ap0");
    assert_eq!(wire["args"]["frame"], 1);
    assert_eq!(wire["args"]["image_id"], "app");
    assert_eq!(wire["args"]["expression"], "packet.header.sequence");
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"bad_arguments","message":"Not an editable lvalue"}})).await;
    finish(&mut worker).await;
    assert!(worker
        .state
        .view
        .value_outcome
        .as_ref()
        .unwrap()
        .result
        .is_err());
    assert!(!worker.state.view.needs_refresh);
    assert!(worker.state.view.busy.is_none());
    connection.close().await;
}

#[tokio::test]
async fn watchpoint_rejects_an_address_from_another_frame_before_installing() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut request = request(&worker);
    request.action = ValueAction::Watch("write".into());
    worker.value_action(request);
    let wire = peer.request().await;
    assert_eq!(wire["op"], "memory.resolve");
    assert_eq!(wire["args"]["frame"], 1);
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"address":536871040,"size":4,"image_id":null,"symbol":null,"source_revision":2,
            "inspection":{"frame":0,"thread_id":"1","source_revision":2}}})).await;
    finish(&mut worker).await;
    assert!(worker
        .state
        .view
        .value_outcome
        .as_ref()
        .unwrap()
        .result
        .is_err());
    assert!(!worker.state.view.needs_refresh);
    assert!(worker.state.view.busy.is_none());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), peer.lines.next_line())
            .await
            .is_err()
    );
    connection.close().await;
}
