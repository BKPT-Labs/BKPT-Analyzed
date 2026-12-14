// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

const SOURCE: &str = r"D:\Workspace\example\tests\dual-core-support\integration-tests\projects\debug-demo\firmware\multicore\four-image\app.c";

#[tokio::test]
async fn history_capture_defers_source_removal_without_losing_it_or_adding_a_duplicate() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut request = add(&mut worker, &mut peer).await;
    let role = request.context.role.clone();
    request.ticket = 2;
    request.saved_id = Some("saved-main-50".into());
    request.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
    worker.state.view.busy = Some("Configuring instruction history".into());
    worker.command(Command::SourceBreakpoint(request.clone())).await.unwrap();
    assert!(matches!(&worker.state.view.source_breakpoints[&role].outcome,
        Some(crate::SourceBreakpointOutcome::Pending(pending)) if pending.ticket == 2));
    assert!(worker.command(Command::SourceBreakpoint(request)).await.is_err());
    worker.pump_breakpoint_edits().await;
    assert!(worker.tasks.is_empty());
    worker.state.view.busy = None;
    worker.pump_breakpoint_edits().await;
    let wire = peer.request().await;
    assert_eq!(wire["op"], "breakpoint.remove");
    assert_eq!(wire["args"]["number"], "5");
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"removed":"5"}})).await;
    finish(&mut worker).await;
    assert!(worker.state.view.source_breakpoints[&role].points.is_empty());
    assert!(worker.state.view.source_breakpoints[&role].outcome.is_none());
    worker.pump_breakpoint_edits().await;
    assert!(worker.tasks.is_empty());
    assert!(worker.deferred_breakpoints.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn deferred_breakpoint_removal_never_crosses_a_session_epoch() {
    let mut worker = worker().await;
    worker.state.view.busy = Some("Configuring instruction history".into());
    for _ in 0..2 {
        worker.command(Command::RemoveBreakpoint { role: "control".into(), number: "5".into() }).await.unwrap();
    }
    assert_eq!(worker.deferred_breakpoints.len(), 1);
    worker.state.view.session_epoch += 1;
    worker.state.view.busy = None;
    worker.pump_breakpoint_edits().await;
    assert!(worker.deferred_breakpoints.is_empty());
    assert!(worker.tasks.is_empty());
}

#[tokio::test]
async fn owned_source_breakpoint_remains_removable_after_a_failed_list() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut request = add(&mut worker, &mut peer).await;
    worker.read_source_breakpoints(request.context.clone()).unwrap();
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"not_halted","message":"Core was running"}})).await;
    finish(&mut worker).await;
    assert!(worker.state.view.source_breakpoints[&request.context.role].points.is_empty());
    request.ticket = 2;
    request.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
    worker.source_breakpoint(request.clone());
    let wire = peer.request().await;
    assert_eq!(wire["op"], "breakpoint.remove");
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"removed":"5"}})).await;
    finish(&mut worker).await;
    assert!(worker.state.view.source_breakpoints[&request.context.role].bindings.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn queued_removal_is_cancelled_if_the_core_or_image_changes() {
    for change in ["source", "artifact", "incarnation", "stop"] {
        let mut worker = worker().await;
        worker.state.view.busy = Some("Configuring instruction history".into());
        worker.command(Command::RemoveBreakpoint { role: "control".into(), number: "5".into() }).await.unwrap();
        let mut status = fixture::status(0);
        match change {
            "source" => status.result.cores[0].source_revision += 1,
            "artifact" => { status.result.cores[0].image_identities.insert("app".into(), "new-build".into()); }
            "incarnation" => { worker.state.model.disconnect(); }
            "stop" => status.result.cores[0].stop_id += 1,
            _ => unreachable!(),
        }
        worker.state.status(status).unwrap();
        worker.state.view.busy = None;
        worker.pump_breakpoint_edits().await;
        assert!(worker.deferred_breakpoints.is_empty());
        assert!(worker.tasks.is_empty());
        assert!(worker.state.view.error.as_deref().unwrap().contains("changed"));
    }
}

#[tokio::test]
async fn deferred_source_list_survives_a_rejected_mutation() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut request = add(&mut worker, &mut peer).await;
    request.ticket = 2;
    request.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
    worker.state.view.busy = Some("Configuring instruction history".into());
    worker.command(Command::SourceBreakpoint(request.clone())).await.unwrap();
    worker.read_source_breakpoints(request.context.clone()).unwrap();
    worker.state.view.busy = None;
    worker.pump_breakpoint_edits().await;
    worker.pump_deferred_inspections().await;
    let remove = peer.request().await;
    assert_eq!(remove["op"], "breakpoint.remove");
    assert!(!worker.deferred_source_reads.is_empty());
    peer.send(json!({"id":remove["id"],"ok":false,"error":{"code":"busy","message":"try again"}})).await;
    finish(&mut worker).await;
    worker.pump_deferred_inspections().await;
    let list = peer.request().await;
    assert_eq!(list["op"], "breakpoint.list");
    peer.send(json!({"id":list["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoints":[point()]}})).await;
    finish(&mut worker).await;
    assert_eq!(worker.state.view.source_breakpoints[&request.context.role].points.len(), 1);
    assert!(worker.deferred_source_reads.is_empty());
    connection.close().await;
}

fn point() -> Value {
    json!({"number":"5","verified":true,"is_pending":false,"enabled":"y",
        "addr":"0x080800d2","fullname":SOURCE,"line":"36",
        "original-location":format!("{SOURCE}:36")})
}

#[tokio::test]
async fn generic_breakpoint_add_retains_authoritative_image_for_shared_source_and_function_locations() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut points = Vec::new();
    for (image, number, address) in [("boot", "5", "0x080000d2"), ("app", "6", "0x080800d2")] {
        worker.command(Command::AddBreakpoint {
            role: "control".into(), image: Some(image.into()), location: "HAL_Delay".into(),
        }).await.unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "breakpoint.add");
        assert_eq!(request["args"]["image_id"], image);
        let mut point = point();
        point["number"] = json!(number);
        point["addr"] = json!(address);
        point["original-location"] = json!("HAL_Delay");
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":{"breakpoint":point}})).await;
        finish(&mut worker).await;
        points.push(point);
    }
    let context = source_request(&worker, 1).context;
    list(&mut worker, &mut peer, &context, json!(points), 7).await;
    let state = &worker.state.view.source_breakpoints[&context.role];
    for (point, image) in state.points.iter().zip(["boot", "app"]) {
        assert_eq!(point.image_id.as_deref(), Some(image));
        let mut wire_point = point.clone();
        wire_point.image_id = None;
        assert_eq!(state.confirmed_image(worker.state.model.connection(), &wire_point), Some(image));
        wire_point.address = Some("0x09000000".into());
        assert_eq!(state.confirmed_image(worker.state.model.connection(), &wire_point), None);
    }
    assert!(!worker.state.view.source_breakpoints.contains_key(&"worker".into()));
    connection.close().await;
}

#[tokio::test]
async fn generic_breakpoint_receipts_reject_changed_source_artifact_and_session() {
    for change in ["source", "artifact", "incarnation"] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.command(Command::AddBreakpoint {
            role: "control".into(), image: Some("app".into()), location: "HAL_Delay".into(),
        }).await.unwrap();
        let request = peer.request().await;
        let mut status = fixture::status(0);
        match change {
            "source" => status.result.cores[0].source_revision += 1,
            "artifact" => { status.result.cores[0].image_identities.insert("app".into(), "new-build".into()); }
            "incarnation" => { worker.state.model.disconnect(); }
            _ => {}
        }
        worker.state.status(status).unwrap();
        let point = point();
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":{"breakpoint":point}})).await;
        finish(&mut worker).await;
        assert!(worker.state.view.source_breakpoints.get(&"control".into()).is_none_or(|state| state.bindings.is_empty()));
        assert!(worker.state.execution.needs_refresh.contains(&"control".into()));
        connection.close().await;
    }
}

#[tokio::test]
async fn rejected_generic_add_preserves_displayed_image_markers_and_pending_list() {
    for image in ["app", "boot"] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let context = add(&mut worker, &mut peer).await.context;
        let role = context.role.clone();
        worker.read_source_breakpoints(context.clone()).unwrap();
        let list_request = peer.request().await;
        let ticket = worker.state.view.source_breakpoints[&role].read_ticket;
        let revision = worker.state.view.breakpoint_revisions[&role];
        worker.command(Command::AddBreakpoint {
            role: role.clone(), image: Some(image.into()), location: "HAL_Delay".into(),
        }).await.unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "breakpoint.add");
        assert_eq!(request["args"]["image_id"], image);
        let state = &worker.state.view.source_breakpoints[&role];
        assert_eq!(state.context.as_ref(), Some(&context));
        assert_eq!(state.read_ticket, ticket);
        assert!(state.pending_read);
        assert_eq!(state.points[0].image_id.as_deref(), Some("app"));
        peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"resource_exhausted","message":"No hardware comparators available"}})).await;
        finish(&mut worker).await;
        let state = &worker.state.view.source_breakpoints[&role];
        assert_eq!(state.context.as_ref(), Some(&context));
        assert_eq!(state.read_ticket, ticket);
        assert!(state.pending_read);
        assert!(state.confirmed_point(&context, "5").is_some());
        assert_eq!(worker.state.view.breakpoint_revisions[&role], revision);
        assert!(!worker.state.execution.needs_refresh.contains(&role));
        peer.send(json!({"id":list_request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":{"breakpoints":[point()]}})).await;
        finish(&mut worker).await;
        assert!(!worker.state.view.source_breakpoints[&role].pending_read);
        assert!(worker.state.view.source_breakpoints[&role].confirmed_point(&context, "5").is_some());
        list(&mut worker, &mut peer, &context, json!([point()]), 7).await;
        assert!(worker.state.view.source_breakpoints[&role].read_ticket > ticket);
        connection.close().await;
    }
}

#[tokio::test]
async fn confirmed_generic_add_fences_older_lists_and_keeps_the_displayed_image() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let context = add(&mut worker, &mut peer).await.context;
    let role = context.role.clone();
    worker.read_source_breakpoints(context.clone()).unwrap();
    let old_list = peer.request().await;
    let ticket = worker.state.view.source_breakpoints[&role].read_ticket;
    let revision = worker.state.view.breakpoint_revisions[&role];
    worker.command(Command::AddBreakpoint {
        role: role.clone(), image: Some("boot".into()), location: "HAL_Delay".into(),
    }).await.unwrap();
    let request = peer.request().await;
    let mut added = point();
    added["number"] = json!("6");
    added["addr"] = json!("0x080000d2");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoint":added}})).await;
    finish(&mut worker).await;
    let state = &worker.state.view.source_breakpoints[&role];
    assert_eq!(state.context.as_ref(), Some(&context));
    assert!(state.read_ticket > ticket);
    assert!(!state.pending_read);
    assert_eq!(worker.state.view.breakpoint_revisions[&role], revision + 1);
    peer.send(json!({"id":old_list["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoints":[]}})).await;
    finish(&mut worker).await;
    assert_eq!(worker.state.view.source_breakpoints[&role].points.len(), 2);
    list(&mut worker, &mut peer, &context, json!([point(), added]), 7).await;
    let state = &worker.state.view.source_breakpoints[&role];
    assert_eq!(state.points[0].image_id.as_deref(), Some("app"));
    assert_eq!(state.points[1].image_id.as_deref(), Some("boot"));
    connection.close().await;
}

async fn add(worker: &mut Worker, peer: &mut Peer) -> crate::SourceBreakpointRequest {
    add_point(worker, peer, point()).await
}

#[tokio::test]
async fn saved_live_additions_keep_distinct_intents_when_addresses_converge() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut requests = Vec::new();
    for (id, line, number) in [("a", 215, "5"), ("b", 217, "6")] {
        let mut request = source_request(&worker, line as u64);
        request.saved_id = Some(id.into());
        request.source = m::SourceLocation { path: SOURCE.into(), line };
        request.action = crate::SourceBreakpointAction::Add { condition: None };
        worker.source_breakpoint(request.clone());
        let wire = peer.request().await;
        assert_eq!(wire["args"]["location"], format!("{SOURCE}:{line}"));
        let mut landed = point();
        landed["number"] = json!(number);
        landed["line"] = json!("219");
        peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":{"breakpoint":landed}})).await;
        finish(&mut worker).await;
        requests.push(request);
    }
    let rows = &worker.state.view.saved_breakpoints;
    assert_eq!(rows.iter().map(|row| row.requested.line).collect::<Vec<_>>(), vec![215, 217]);
    assert!(rows.iter().all(|row| row.point.as_ref().and_then(|point| point.source.as_ref()).is_some_and(|source| source.line == 219)));
    let mut remove = requests[0].clone();
    remove.ticket += 100;
    remove.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
    worker.source_breakpoint(remove);
    let wire = peer.request().await;
    assert_eq!(wire["args"]["number"], "5");
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"removed":"5"}})).await;
    finish(&mut worker).await;
    let state = &worker.state.view.source_breakpoints[&"control".into()];
    assert_eq!(state.points.len(), 1);
    assert_eq!(state.points[0].number, "6");
    assert!(state.confirmed_point(&requests[1].context, "6").is_some());
    assert!(state.confirmed_point(&requests[0].context, "5").is_none());
    connection.close().await;
}

#[tokio::test]
async fn failed_saved_addition_retains_its_request_and_explains_the_bind_error() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut request = source_request(&worker, 1);
    request.saved_id = Some("saved".into());
    worker.source_breakpoint(request.clone());
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"invalid_argument","message":"No executable code"}})).await;
    finish(&mut worker).await;
    let saved = &worker.state.view.saved_breakpoints[0];
    assert_eq!(saved.id, "saved");
    assert_eq!(saved.requested, request.source);
    assert!(saved.point.is_none());
    assert!(saved.error.as_ref().is_some_and(|error| error.contains("No executable code")));
    connection.close().await;
}

async fn add_point(
    worker: &mut Worker,
    peer: &mut Peer,
    point: Value,
) -> crate::SourceBreakpointRequest {
    let mut request = source_request(worker, 1);
    request.source = m::SourceLocation {
        path: SOURCE.into(),
        line: 36,
    };
    request.action = crate::SourceBreakpointAction::Add { condition: None };
    worker.source_breakpoint(request.clone());
    let wire = peer.request().await;
    assert_eq!(wire["op"], "breakpoint.add");
    assert_eq!(wire["args"]["image_id"], "app");
    peer.send(
        json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoint":point}}),
    )
    .await;
    finish(worker).await;
    assert_eq!(
        worker.state.view.source_breakpoints[&request.context.role].points[0]
            .image_id
            .as_deref(),
        Some("app")
    );
    request
}

async fn list(
    worker: &mut Worker,
    peer: &mut Peer,
    context: &crate::SourceContext,
    points: Value,
    revision: u64,
) {
    worker.read_source_breakpoints(context.clone()).unwrap();
    let wire = peer.request().await;
    assert_eq!(wire["op"], "breakpoint.list");
    peer.send(
        json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":revision,"stop_id":4,"result":{"breakpoints":points}}),
    )
    .await;
    finish(worker).await;
}

#[tokio::test]
async fn confirmed_ownership_survives_stale_list_between_continue_and_breakpoint_hit() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut request = add(&mut worker, &mut peer).await;
    let context = request.context.clone();
    worker.read_source_breakpoints(context.clone()).unwrap();
    let stale = peer.request().await;
    // Hardware candidate 2: add confirmed, automatic list races continue/hit,
    // visible rows clear, then a current list returns the exact same point.
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    peer.core(2, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    peer.send(
        json!({"id":stale["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoints":[point()]}}),
    )
    .await;
    finish(&mut worker).await;
    let state = &worker.state.view.source_breakpoints[&context.role];
    assert!(state.points.is_empty());
    assert!(state.error.is_some());
    list(&mut worker, &mut peer, &context, json!([point()]), 9).await;
    assert_eq!(
        worker.state.view.source_breakpoints[&context.role].points[0]
            .image_id
            .as_deref(),
        Some("app")
    );
    request.ticket = 2;
    request.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
    worker.source_breakpoint(request);
    let remove = peer.request().await;
    assert_eq!(remove["op"], "breakpoint.remove");
    assert_eq!(remove["args"]["number"], "5");
    peer.send(
        json!({"id":remove["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":9,"stop_id":4,"result":{"removed":"5"}}),
    )
    .await;
    finish(&mut worker).await;
    assert!(worker.state.view.source_breakpoints[&context.role]
        .points
        .is_empty());
    assert!(worker.state.view.source_breakpoints[&context.role]
        .bindings
        .is_empty());
    list(&mut worker, &mut peer, &context, json!([point()]), 9).await;
    assert!(
        worker.state.view.source_breakpoints[&context.role].points[0]
            .image_id
            .is_none()
    );
    connection.close().await;
}

#[tokio::test]
async fn confirmed_identity_recovers_after_errors_but_does_not_follow_selected_image() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let request = add(&mut worker, &mut peer).await;
    let context = request.context.clone();
    for invalid in [
        json!({"ok":false,"error":{"code":"stale_state","message":"Core continued"}}),
        json!({"ok":true,"session_id":"other-session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
            "result":{"breakpoints":[]}}),
    ] {
        worker.read_source_breakpoints(context.clone()).unwrap();
        let wire = peer.request().await;
        let mut invalid = invalid;
        invalid["id"] = wire["id"].clone();
        peer.send(invalid).await;
        finish(&mut worker).await;
        assert!(worker.state.view.source_breakpoints[&context.role]
            .points
            .is_empty());
        let mut normalized = point();
        normalized["original-location"] = json!("app.c:36");
        normalized["addr"] = json!("0X80800D2");
        normalized["enabled"] = json!("n");
        normalized.as_object_mut().unwrap().remove("fullname");
        list(&mut worker, &mut peer, &context, json!([normalized]), 7).await;
        let actual = &worker.state.view.source_breakpoints[&context.role].points[0];
        assert_eq!(actual.image_id.as_deref(), Some("app"));
        assert_eq!(actual.source, Some(request.source.clone()));
        assert_eq!(actual.status(), m::BreakpointStatus::Disabled);
    }
    let mut remove = request;
    remove.context = crate::SourceContext::capture(
        worker.state.model.connection().unwrap(),
        &context.role,
        "boot",
    )
    .unwrap();
    list(&mut worker, &mut peer, &remove.context, json!([point()]), 7).await;
    remove.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
    worker.source_breakpoint(remove);
    assert!(worker.tasks.is_empty());
    assert!(matches!(
        worker.state.view.source_breakpoints[&context.role].outcome,
        Some(crate::SourceBreakpointOutcome::Rejected { .. })
    ));
    assert_eq!(
        worker.state.view.source_breakpoints[&context.role].points[0]
            .image_id
            .as_deref(),
        Some("app")
    );
    connection.close().await;
}

#[tokio::test]
async fn absence_or_changed_address_revokes_ownership_even_if_number_reappears() {
    for changed_address in [None, Some("0x080800d4")] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let mut request = add(&mut worker, &mut peer).await;
        let mut changed = point();
        changed["addr"] = json!(changed_address);
        let rows = if changed_address.is_some() {
            json!([changed])
        } else {
            json!([])
        };
        list(&mut worker, &mut peer, &request.context, rows, 7).await;
        assert!(worker.state.view.source_breakpoints[&request.context.role]
            .bindings
            .is_empty());
        // A number reused by an external breakpoint cannot reacquire old ownership,
        // even if its address later happens to equal the deleted point's address.
        list(
            &mut worker,
            &mut peer,
            &request.context,
            json!([point()]),
            7,
        )
        .await;
        assert!(
            worker.state.view.source_breakpoints[&request.context.role].points[0]
                .image_id
                .is_none()
        );
        request.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
        worker.source_breakpoint(request);
        assert!(worker.tasks.is_empty());
        connection.close().await;
    }
}

#[tokio::test]
async fn pending_resolution_requires_new_image_evidence_and_addresses_are_not_narrowed() {
    for address in [None, Some("0x00000001080800d2")] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let mut original = point();
        original["addr"] = json!(address);
        original["is_pending"] = json!(address.is_none());
        original["verified"] = json!(address.is_some());
        let request = add_point(&mut worker, &mut peer, original.clone()).await;
        list(
            &mut worker,
            &mut peer,
            &request.context,
            json!([original]),
            7,
        )
        .await;
        assert_eq!(
            worker.state.view.source_breakpoints[&request.context.role].points[0]
                .image_id
                .as_deref(),
            Some("app")
        );
        if address.is_some() {
            let mut normalized = point();
            normalized["addr"] = json!("0x1080800D2");
            list(
                &mut worker,
                &mut peer,
                &request.context,
                json!([normalized]),
                7,
            )
            .await;
            assert_eq!(
                worker.state.view.source_breakpoints[&request.context.role].points[0]
                    .image_id
                    .as_deref(),
                Some("app")
            );
        }
        // No-address -> resolved is not proof of which ELF resolved the request.
        // A 64-bit point sharing only the low 32 bits is a different point too.
        list(
            &mut worker,
            &mut peer,
            &request.context,
            json!([point()]),
            7,
        )
        .await;
        assert!(
            worker.state.view.source_breakpoints[&request.context.role].points[0]
                .image_id
                .is_none()
        );
        assert!(worker.state.view.source_breakpoints[&request.context.role]
            .bindings
            .is_empty());
        connection.close().await;
    }
}

#[tokio::test]
async fn remove_reply_must_confirm_requested_number() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut request = add(&mut worker, &mut peer).await;
    let role = request.context.role.clone();
    request.ticket = 2;
    request.action = crate::SourceBreakpointAction::Remove { number: "5".into() };
    worker.source_breakpoint(request);
    let wire = peer.request().await;
    peer.send(
        json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"result":{"removed":"6"}}),
    )
    .await;
    finish(&mut worker).await;
    let state = &worker.state.view.source_breakpoints[&role];
    assert_eq!(state.points.len(), 1);
    assert_eq!(state.bindings.len(), 1);
    assert!(matches!(
        state.outcome,
        Some(crate::SourceBreakpointOutcome::Unknown { .. })
    ));
    assert!(worker.state.execution.needs_refresh.contains(&role));
    connection.close().await;
}

#[tokio::test]
async fn source_revision_or_artifact_change_discards_old_bindings_and_pending_reads() {
    for change in ["artifact", "source", "incarnation"] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let request = add(&mut worker, &mut peer).await;
        worker
            .read_source_breakpoints(request.context.clone())
            .unwrap();
        let old = peer.request().await;
        let mut status = fixture::status(0);
        match change {
            "source" => status.result.cores[0].source_revision += 1,
            "artifact" => {
                status.result.cores[0]
                    .image_identities
                    .insert("app".into(), "new-build".into());
            }
            _ => {
                worker.state.model.disconnect();
            }
        }
        worker.state.status(status).unwrap();
        assert!(!request.context.matches(worker.state.model.connection()));
        let context = source_request(&worker, 2).context;
        worker.read_source_breakpoints(context.clone()).unwrap();
        let current = peer.request().await;
        peer.send(
            json!({"id":old["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":{"breakpoints":[point()]}}),
        )
        .await;
        finish(&mut worker).await;
        assert!(worker.state.view.source_breakpoints[&context.role].pending_read);
        peer.send(
            json!({"id":current["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":{"breakpoints":[point()]}}),
        )
        .await;
        finish(&mut worker).await;
        let state = &worker.state.view.source_breakpoints[&context.role];
        assert!(state.points[0].image_id.is_none());
        assert!(state.bindings.is_empty());
        connection.close().await;
    }
}

#[tokio::test]
async fn pending_list_from_previous_image_does_not_block_current_selection() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let request = add(&mut worker, &mut peer).await;
    worker
        .read_source_breakpoints(request.context.clone())
        .unwrap();
    let old = peer.request().await;
    let context = crate::SourceContext::capture(
        worker.state.model.connection().unwrap(),
        &request.context.role,
        "boot",
    )
    .unwrap();
    worker.read_source_breakpoints(context.clone()).unwrap();
    let current = peer.request().await;
    peer.send(
        json!({"id":current["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoints":[point()]}}),
    )
    .await;
    finish(&mut worker).await;
    peer.send(
        json!({"id":old["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoints":[]}}),
    )
    .await;
    finish(&mut worker).await;
    let state = &worker.state.view.source_breakpoints[&context.role];
    assert_eq!(state.context.as_ref(), Some(&context));
    assert_eq!(state.points[0].image_id.as_deref(), Some("app"));
    assert!(!state.pending_read);
    connection.close().await;
}

#[tokio::test]
async fn late_add_from_previous_source_context_does_not_block_or_own_current_point() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let request = source_request(&worker, 1);
    worker.source_breakpoint(request.clone());
    let old = peer.request().await;
    let mut status = fixture::status(0);
    status.result.cores[0].source_revision += 1;
    worker.state.status(status).unwrap();
    let request = source_request(&worker, 2);
    worker.source_breakpoint(request.clone());
    let current = peer.request().await;
    peer.send(
        json!({"id":old["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoint":point()}}),
    )
    .await;
    finish(&mut worker).await;
    let state = &worker.state.view.source_breakpoints[&request.context.role];
    assert!(state.points.is_empty());
    assert!(
        matches!(&state.outcome, Some(crate::SourceBreakpointOutcome::Pending(p)) if p.ticket == 2)
    );
    peer.send(json!({"id":current["id"],"ok":false,"error":{"code":"invalid_argument","message":"Changed source has no executable code at that line"}})).await;
    finish(&mut worker).await;
    let state = &worker.state.view.source_breakpoints[&request.context.role];
    assert!(state.points.is_empty());
    assert!(state.bindings.is_empty());
    assert!(matches!(
        state.outcome,
        Some(crate::SourceBreakpointOutcome::Rejected { .. })
    ));
    connection.close().await;
}

#[tokio::test]
async fn binding_limit_survives_hidden_rows_and_another_image_selection() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let request = add(&mut worker, &mut peer).await;
    let other = crate::SourceContext::capture(
        worker.state.model.connection().unwrap(),
        &request.context.role,
        "boot",
    )
    .unwrap();
    let state = worker
        .state
        .view
        .source_breakpoints
        .get_mut(&request.context.role)
        .unwrap();
    let template = state.bindings["5"].clone();
    // Fill the documented limit without issuing 512 identical protocol calls.
    state.bindings.clear();
    for number in 1..=512 {
        let mut binding = template.clone();
        binding.point.number = number.to_string();
        state.bindings.insert(number.to_string(), binding);
    }
    state.points.clear();
    state.context = Some(other);
    let mut request = source_request(&worker, 2);
    request.context = crate::SourceContext::capture(
        worker.state.model.connection().unwrap(),
        &request.context.role,
        "boot",
    )
    .unwrap();
    worker.source_breakpoint(request.clone());
    assert!(worker.tasks.is_empty());
    let state = &worker.state.view.source_breakpoints[&request.context.role];
    assert_eq!(state.bindings.len(), 512);
    assert!(
        matches!(&state.outcome, Some(crate::SourceBreakpointOutcome::Rejected { reason, .. }) if reason.contains("limit"))
    );
    connection.close().await;
}

#[tokio::test]
async fn running_core_queues_two_breakpoints_and_binds_only_after_its_own_halt() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    let first = source_request(&worker, 31);
    let mut second = source_request(&worker, 32);
    second.source.line += 1;
    for request in [first.clone(), second.clone()] {
        worker.command(Command::SourceBreakpoint(request)).await.unwrap();
    }
    peer.core(2, "ap3", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    worker.pump_breakpoint_edits().await;
    assert_eq!(worker.state.view.waiting_breakpoints.len(), 2);
    assert!(worker.tasks.is_empty());
    peer.core(3, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    for request in [first, second] {
        worker.pump_breakpoint_edits().await;
        let wire = peer.request().await;
        assert_eq!(wire["op"], "breakpoint.add");
        assert_eq!(wire["scope"]["core_id"], "ap0");
        assert_eq!(wire["args"]["location"], format!("shared.c:{}", request.source.line));
        let mut point = point();
        point["number"] = json!(request.ticket.to_string());
        peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":9,"stop_id":4,"result":{"breakpoint":point}})).await;
        finish(&mut worker).await;
    }
    worker.pump_breakpoint_edits().await;
    assert!(worker.tasks.is_empty());
    assert!(worker.state.view.waiting_breakpoints.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn send_now_resumes_only_after_its_interrupt_and_confirmed_install() {
    async fn halt(peer: &mut Peer, observed_reason: Option<&str>) {
        let mut core = fixture::core("ap0", false);
        core["state_revision"] = json!(9);
        core["stop_id"] = json!(4);
        if let Some(reason) = observed_reason {
            core["stopped"] = json!({"reason":reason,"source":{"file":"shared.c","line":"42"}});
        }
        peer.send(json!({"type":"event","event":"halted","seq":"2","session_id":"session","core":core})).await;
    }
    for (reason, signal, observed, resume) in [
        ("signal-received", "SIGINT", None, true),
        ("breakpoint-hit", "", None, false),
        ("signal-received", "SIGSEGV", None, false),
        ("signal-received", "SIGINT", Some("breakpoint"), false),
        ("signal-received", "SIGINT", Some("fault"), false),
    ] {
        for event_first in [false, true] {
            let mut worker = worker().await;
            let (mut connection, mut peer) = transport(None).await;
            worker.test_client = Some(connection.client.clone());
            peer.core(1, "ap0", "running", 8).await;
            event(&mut worker, &mut connection).await;
            let request = source_request(&worker, 2);
            worker.command(Command::SourceBreakpoint(request.clone())).await.unwrap();
            worker.command(Command::SendWaitingBreakpoint(request)).await.unwrap();
            let pause = peer.request().await;
            assert_eq!(pause["op"], "run.pause");
            assert_eq!(pause["scope"]["core_id"], "ap0");
            if event_first {
                halt(&mut peer, observed).await;
                event(&mut worker, &mut connection).await;
            }
            peer.send(json!({"id":pause["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":9,"stop_id":4,
                "result":{"reason":if reason=="breakpoint-hit" {"breakpoint"} else {"signal"},"native_reason":reason,
                          "signal":signal,"pc":"0x08000010","source":{"file":"shared.c","line":"42"}}})).await;
            finish(&mut worker).await;
            if !event_first {
                worker.pump_breakpoint_edits().await;
                assert!(worker.tasks.is_empty());
                halt(&mut peer, observed).await;
                event(&mut worker, &mut connection).await;
            }
            worker.pump_breakpoint_edits().await;
            let wire = peer.request().await;
            assert_eq!(wire["op"], "breakpoint.add");
            assert_eq!(wire["scope"]["core_id"], "ap0");
            peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":9,"stop_id":4,
                "result":{"breakpoint":point()}})).await;
            finish(&mut worker).await;
            worker.pump_breakpoint_edits().await;
            if resume {
                let wire = peer.request().await;
                assert_eq!(wire["op"], "run.continue");
                assert_eq!(wire["scope"]["core_id"], "ap0");
                assert_eq!(wire["expected_state_revision"], 9);
            } else { assert!(worker.tasks.is_empty()); }
            connection.close().await;
        }
    }
}

#[tokio::test]
async fn concurrent_send_now_preserves_a_manual_pause_on_only_its_core() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut interrupts = Vec::new();
    for (sequence, role, endpoint) in [(1, "control", "ap0"), (2, "worker", "ap3")] {
        peer.core(sequence, endpoint, "running", 8).await;
        event(&mut worker, &mut connection).await;
        let mut request = source_request(&worker, sequence);
        request.context = crate::SourceContext::capture(worker.state.model.connection().unwrap(), &role.into(), "app").unwrap();
        worker.command(Command::SourceBreakpoint(request.clone())).await.unwrap();
        worker.command(Command::SendWaitingBreakpoint(request)).await.unwrap();
        let wire = peer.request().await;
        assert_eq!(wire["op"], "run.pause");
        assert_eq!(wire["scope"]["core_id"], endpoint);
        interrupts.push((sequence + 2, endpoint, wire["id"].clone()));
    }
    // The pending Pause already owns the wire command. The manual intent must
    // still keep this core halted once the requested breakpoint has installed.
    let _ = worker.command(Command::Run("control".into(), RunAction::Pause)).await;
    for (sequence, endpoint, id) in interrupts {
        peer.core(sequence, endpoint, "halted", 9).await;
        event(&mut worker, &mut connection).await;
        peer.send(json!({"id":id,"ok":true,"session_id":"session","scope":{"core_id":endpoint},
            "state_revision":9,"stop_id":4,"result":{"reason":"signal","native_reason":"signal-received",
                "signal":"SIGINT","pc":"0x08000010","source":{"file":"shared.c","line":"42"}}})).await;
        finish(&mut worker).await;
        worker.pump_breakpoint_edits().await;
        let insert = peer.request().await;
        assert_eq!(insert["op"], "breakpoint.add");
        assert_eq!(insert["scope"]["core_id"], endpoint);
        peer.send(json!({"id":insert["id"],"ok":true,"session_id":"session","scope":{"core_id":endpoint},
            "state_revision":9,"stop_id":4,"result":{"breakpoint":point()}})).await;
        finish(&mut worker).await;
        worker.pump_breakpoint_edits().await;
        if endpoint == "ap3" {
            let resume = peer.request().await;
            assert_eq!(resume["op"], "run.continue");
            assert_eq!(resume["scope"]["core_id"], endpoint);
        } else {
            assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        }
    }
    connection.close().await;
}

#[tokio::test]
async fn send_now_preserves_run_to_and_step_even_after_the_running_reply() {
    for action in [RunAction::RunTo { image: "app".into(), symbol: "later".into() }, RunAction::StepOver] {
        let mut worker = worker().await;
        let (mut connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.command(Command::Run("control".into(), action)).await.unwrap();
        let run = peer.request().await;
        peer.core(1, "ap0", "running", 8).await;
        event(&mut worker, &mut connection).await;
        peer.send(json!({"id":run["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":8,"stop_id":3,"result":{"state":"running"}})).await;
        finish(&mut worker).await;
        let request = source_request(&worker, 12);
        worker.command(Command::SourceBreakpoint(request.clone())).await.unwrap();
        assert!(worker.command(Command::SendWaitingBreakpoint(request)).await.unwrap_err().contains("next halt"));
        assert!(worker.tasks.is_empty());
        peer.core(2, "ap0", "halted", 9).await;
        event(&mut worker, &mut connection).await;
        worker.pump_breakpoint_edits().await;
        assert_eq!(peer.request().await["op"], "breakpoint.add");
        connection.close().await;
    }
}

#[tokio::test]
async fn cancelling_a_session_only_add_removes_its_exact_receipt_on_either_side_of_the_reply() {
    for cancel_early in [true, false] {
        let mut worker = worker().await;
        let (mut connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        peer.core(1, "ap0", "running", 8).await;
        event(&mut worker, &mut connection).await;
        let request = source_request(&worker, 71);
        worker.command(Command::SourceBreakpoint(request.clone())).await.unwrap();
        peer.core(2, "ap0", "halted", 9).await;
        event(&mut worker, &mut connection).await;
        worker.pump_breakpoint_edits().await;
        let insert = peer.request().await;
        if cancel_early { worker.command(Command::CancelWaitingBreakpoint(request.clone())).await.unwrap(); }
        peer.send(json!({"id":insert["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":9,"stop_id":4,"result":{"breakpoint":point()}})).await;
        finish(&mut worker).await;
        if !cancel_early { worker.command(Command::CancelWaitingBreakpoint(request)).await.unwrap(); }
        let remove = peer.request().await;
        assert_eq!(remove["op"], "breakpoint.remove");
        assert_eq!(remove["scope"]["core_id"], "ap0");
        assert_eq!(remove["args"]["number"], "5");
        connection.close().await;
    }
}

#[tokio::test]
async fn queued_human_edit_waits_for_control_without_blocking_agent_execution() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    let request = source_request(&worker, 11);
    worker.command(Command::SourceBreakpoint(request)).await.unwrap();
    worker.state.view.control.driver = crate::DebugActor::Agent("one".into());
    peer.core(2, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    worker.pump_breakpoint_edits().await;
    assert!(worker.tasks.is_empty());
    assert!(worker.state.execution_availability(&"control".into(), &RunAction::Continue).enabled);
    worker.state.view.control.driver = crate::DebugActor::Human;
    worker.pump_breakpoint_edits().await;
    assert_eq!(peer.request().await["op"], "breakpoint.add");
    connection.close().await;
}

#[tokio::test]
async fn history_setup_does_not_drop_a_running_edit_when_the_core_halts() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker.state.view.busy = Some("Configuring instruction history".into());
    worker.command(Command::SourceBreakpoint(source_request(&worker, 12))).await.unwrap();
    peer.core(2, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    worker.pump_breakpoint_edits().await;
    assert!(worker.tasks.is_empty());
    worker.state.view.busy = None;
    worker.pump_breakpoint_edits().await;
    let request = peer.request().await;
    assert_eq!(request["op"], "breakpoint.add");
    assert_eq!(request["expected_state_revision"], 9);
    connection.close().await;
}

#[tokio::test]
async fn send_now_keeps_the_core_halted_if_an_earlier_edit_fails_admission() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    let mut removal = source_request(&worker, 1);
    removal.action = crate::SourceBreakpointAction::Remove { number: "expired".into() };
    worker.command(Command::SourceBreakpoint(removal)).await.unwrap();
    let addition = source_request(&worker, 2);
    worker.command(Command::SourceBreakpoint(addition.clone())).await.unwrap();
    worker.command(Command::SendWaitingBreakpoint(addition)).await.unwrap();
    let pause = peer.request().await;
    peer.core(2, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    peer.send(json!({"id":pause["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":9,"stop_id":4,"result":{"reason":"signal","native_reason":"signal-received",
            "signal":"SIGINT","source":{}}})).await;
    finish(&mut worker).await;
    worker.pump_breakpoint_edits().await;
    let insert = peer.request().await;
    assert_eq!(insert["op"], "breakpoint.add");
    peer.send(json!({"id":insert["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":9,"stop_id":4,"result":{"breakpoint":point()}})).await;
    finish(&mut worker).await;
    worker.pump_breakpoint_edits().await;
    assert!(worker.tasks.is_empty());
    connection.close().await;
}
