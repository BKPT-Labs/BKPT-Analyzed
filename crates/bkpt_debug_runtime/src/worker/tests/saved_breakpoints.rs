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
