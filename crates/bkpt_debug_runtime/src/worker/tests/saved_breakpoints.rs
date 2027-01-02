// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[tokio::test]
async fn preset_receipts_keep_requested_and_landed_lines_scoped_to_core_and_image() {
    let mut worker = worker().await;
    worker.state.setup.session.breakpoints = serde_json::from_value(json!([
        {"id":"a","source":"shared.c","line":10,"targets":[{"coreRole":"control","imageId":"app"}]},
        {"id":"b","source":"shared.c","line":10,"targets":[{"coreRole":"control","imageId":"boot"}]},
        {"id":"c","source":"shared.c","line":10,"targets":[{"coreRole":"worker","imageId":"app"}]}
    ])).unwrap();
    let file = worker
        .state
        .setup
        .path("shared.c")
        .to_string_lossy()
        .into_owned();
    let location = format!("{file}:10");
    let point = |line: &str| json!({"number":"1","fullname":file,"line":line,"addr":"0x08000020","enabled":"y","verified":true,"is_pending":false});
    let mut opened = fixture::status(0);
    opened.result.breakpoints = serde_json::from_value(json!({
        "ap0":[{"location":location,"image_id":"app","breakpoint":point("12")},
            {"location":location,"image_id":"boot","error":{"code":"not_found","message":"No executable source"}}],
        "ap3":[{"location":location,"image_id":"app","breakpoint":point("10")}]
    })).unwrap();
    worker
        .finish_open(Ok(opened), crate::SessionMode::AttachHalted)
        .unwrap();
    let rows = &worker.state.view.saved_breakpoints;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].requested.line, 10);
    assert_eq!(
        rows[0]
            .point
            .as_ref()
            .unwrap()
            .source
            .as_ref()
            .unwrap()
            .line,
        12
    );
    assert_eq!(rows[0].context.image, "app");
    assert!(rows[1].point.is_none());
    assert!(rows[1]
        .error
        .as_ref()
        .unwrap()
        .contains("No executable source"));
    assert_eq!(
        rows[2]
            .point
            .as_ref()
            .unwrap()
            .source
            .as_ref()
            .unwrap()
            .line,
        10
    );
    assert_eq!(rows[2].context.role.0, "worker");
    assert_eq!(
        worker.state.view.source_breakpoints[&"control".into()].bindings["1"]
            .context
            .endpoint,
        "ap0"
    );
    assert_eq!(
        worker.state.view.source_breakpoints[&"worker".into()].bindings["1"]
            .context
            .endpoint,
        "ap3"
    );
    worker.close().await;
    assert!(worker.state.view.saved_breakpoints.is_empty());
    assert_eq!(worker.state.setup.session.breakpoints.len(), 3);
}

/// The second CPU of some chips is off until the program of the first one starts it. Toolkit
/// sets its saved breakpoints then, and says so with `core_joined`.
#[tokio::test]
async fn saved_breakpoints_of_a_cpu_that_starts_later_are_adopted_when_it_joins() {
    let mut worker = worker().await;
    worker.state.setup.session.breakpoints = serde_json::from_value(json!([
        {"id":"a","source":"shared.c","line":10,"targets":[{"coreRole":"control","imageId":"app"},{"coreRole":"worker","imageId":"app"}]},
        {"id":"b","source":"shared.c","line":20,"targets":[{"coreRole":"worker","imageId":"app"}]}
    ])).unwrap();
    let file = worker.state.setup.path("shared.c").to_string_lossy().into_owned();
    let point = |line: u32| json!({"number":"1","fullname":file,"line":line.to_string(),"addr":"0x08000020","enabled":"y","verified":true,"is_pending":false});
    let at = |line: u32| format!("{file}:{line}");
    let waits = json!({"code":"not_halted","message":"ap3 has not started yet"});
    let mut opened = fixture::status(0);
    opened.result.breakpoints = serde_json::from_value(json!({
        "ap0":[{"location":at(10),"image_id":"app","breakpoint":point(10)}],
        "ap3":[{"location":at(10),"image_id":"app","error":waits},{"location":at(20),"image_id":"app","error":waits}]
    })).unwrap();
    worker.finish_open(Ok(opened), crate::SessionMode::AttachHalted).unwrap();
    let shown = |worker: &Worker| -> Vec<_> {
        let rows = worker.state.view.saved_breakpoints.iter();
        let mut rows: Vec<_> = rows.map(|row| (row.context.endpoint.clone(), row.requested.line, row.point.is_some(), row.error.is_some())).collect();
        rows.sort();
        rows
    };
    assert_eq!(shown(&worker), [("ap0".into(), 10, true, false), ("ap3".into(), 10, false, true), ("ap3".into(), 20, false, true)]);
    // Somebody takes the first one out of the setup before the CPU starts.
    worker.state.setup.session.breakpoints[0].targets.pop();
    let (mut connection, mut peer) = transport(None).await;
    let mut core = fixture::core("ap3", true);
    core["state_revision"] = json!(9);
    peer.send(json!({"type":"event","event":"core_joined","seq":"1","session_id":"session","core":core,
        "breakpoints":[{"location":at(10),"image_id":"app","breakpoint":point(10)},{"location":at(20),"image_id":"app","breakpoint":point(20)}],
        "firmware":null,"error":null,"note":null})).await;
    let event = connection.events.recv().await.unwrap();
    worker.event(event).unwrap();
    assert_eq!(shown(&worker), [("ap0".into(), 10, true, false), ("ap3".into(), 20, true, false)]);
    assert_eq!(worker.state.snapshot().controls.cores[&"worker".into()].status, "running");
    assert!(!worker.state.view.needs_refresh);
    connection.close().await;
}

#[tokio::test]
async fn preset_receipt_with_wrong_image_cannot_claim_a_debugger_handle() {
    let mut worker = worker().await;
    worker.state.setup.session.breakpoints = serde_json::from_value(json!([
        {"id":"a","source":"main.c","line":10,"targets":[{"coreRole":"control","imageId":"app"}]}
    ]))
    .unwrap();
    let mut opened = fixture::status(0);
    opened.result.breakpoints = serde_json::from_value(json!({"ap0":[{
        "location":format!("{}:10", worker.state.setup.path("main.c").display()),"image_id":"boot",
        "breakpoint":{"number":"1","verified":true,"is_pending":false}
    }]}))
    .unwrap();
    worker
        .finish_open(Ok(opened), crate::SessionMode::AttachHalted)
        .unwrap();
    assert!(worker.state.view.saved_breakpoints[0].point.is_none());
    assert!(worker.state.view.saved_breakpoints[0].error.is_some());
    assert!(worker.state.view.source_breakpoints.is_empty());
}
