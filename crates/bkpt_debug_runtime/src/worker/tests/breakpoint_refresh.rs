// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[tokio::test]
async fn history_busy_keeps_latest_inspection_and_cancels_hidden_views() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.state.view.busy = Some("Configuring instruction history".into());
    for generation in [1, 2] {
        for id in [1, 2] {
            worker.command(Command::InspectAt {
                panel: m::PanelId(id), selection: m::Selection {
                    core_role: "control".into(), image_id: Some("app".into()),
                    frame: 0, saved_context: None,
                }, query: m::InspectionQuery::Breakpoints, generation,
            }).await.unwrap();
        }
    }
    worker.command(Command::ClosePanel(m::PanelId(2))).await.unwrap();
    worker.pump_deferred_inspections().await;
    assert!(worker.tasks.is_empty());
    assert_eq!(worker.deferred_inspections.len(), 1);
    worker.publish();
    assert_eq!(worker.updates.borrow().waiting_inspections, [m::PanelId(1)].into());
    assert_eq!(worker.updates.borrow().inspection_generations[&m::PanelId(1)], 2);
    worker.state.view.busy = None;
    worker.pump_deferred_inspections().await;
    let wire = peer.request().await;
    assert_eq!(wire["op"], "breakpoint.list");
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoints":[{"number":"4","addr":"0x08000312","enabled":"y","verified":true,"is_pending":false}]}})).await;
    let watch = peer.request().await;
    assert_eq!(watch["op"], "watchpoint.list");
    peer.send(json!({"id":watch["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"watchpoints":[]}})).await;
    finish(&mut worker).await;
    assert_eq!(worker.state.view.inspection_generations[&m::PanelId(1)], 2);
    assert!(matches!(worker.state.model.panel(m::PanelId(1)).unwrap().status(),
        m::PanelStatus::Ready { data: m::InspectionData::Breakpoints(points), .. } if points.len() == 1), "{:?}", worker.state.model.panel(m::PanelId(1)).unwrap().status());
    assert!(worker.state.model.panel(m::PanelId(2)).is_none());
    assert!(worker.deferred_inspections.is_empty());
    worker.publish();
    assert!(worker.updates.borrow().waiting_inspections.is_empty());
    assert!(worker.tasks.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn deferred_inspection_is_fenced_by_session_and_source_context() {
    let mut worker = worker().await;
    let context = source_request(&worker, 1).context;
    worker.state.view.busy = Some("Configuring instruction history".into());
    worker.command(Command::InspectAt {
        panel: m::PanelId(1), selection: m::Selection {
            core_role: "control".into(), image_id: Some("app".into()), frame: 0, saved_context: None,
        }, query: m::InspectionQuery::Registers, generation: 1,
    }).await.unwrap();
    worker.read_source_breakpoints(context).unwrap();
    assert_eq!(worker.deferred_source_reads.len(), 1);
    worker.state.view.session_epoch += 1;
    worker.state.view.busy = None;
    worker.pump_deferred_inspections().await;
    assert!(worker.tasks.is_empty());
    assert!(worker.deferred_inspections.is_empty());
    assert!(worker.deferred_source_reads.is_empty());
}

#[tokio::test]
async fn deferred_source_read_waits_for_pause_and_resynchronization_without_false_errors() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let context = source_request(&worker, 1).context;
    worker.deferred_source_reads.insert(context.role.clone(), (worker.state.view.session_epoch, context.clone()));
    let ticket = worker.state.execution.begin(std::slice::from_ref(&context.role), &RunAction::Pause);
    worker.pump_deferred_inspections().await;
    assert!(worker.state.view.error.is_none());
    assert_eq!(worker.deferred_source_reads.len(), 1);
    assert!(worker.tasks.is_empty());
    worker.state.execution.end(&context.role, ticket).unwrap();
    worker.state.view.needs_refresh = true;
    worker.pump_deferred_inspections().await;
    assert!(worker.state.view.error.is_none());
    assert_eq!(worker.deferred_source_reads.len(), 1);
    worker.state.view.needs_refresh = false;
    worker.pump_deferred_inspections().await;
    let list = peer.request().await;
    assert_eq!(list["op"], "breakpoint.list");
    peer.send(json!({"id":list["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"breakpoints":[]}})).await;
    finish(&mut worker).await;
    assert!(worker.deferred_source_reads.is_empty());
    assert!(worker.state.view.error.is_none());
    connection.close().await;
}

#[tokio::test]
async fn deferred_expansion_publishes_its_current_intent_and_close_cancels_it() {
    let mut worker = worker().await;
    let panel = m::PanelId(1);
    let selection = m::Selection { core_role: "control".into(), image_id: Some("app".into()), frame: 0, saved_context: None };
    worker.state.model.pin(panel, selection).unwrap();
    let effects = worker.state.model.inspect(panel, m::InspectionQuery::Locals).unwrap();
    let m::Effect::Inspect(request) = &effects[0] else { panic!("Expected inspection") };
    let expansion = m::Expansion { context: request.context.clone(), expression: "sample".into(), page_from: None };
    worker.state.view.busy = Some("Configuring instruction history".into());
    worker.command(Command::ExpandAt { panel, expansion, generation: 3 }).await.unwrap();
    worker.publish();
    assert!(worker.updates.borrow().waiting_inspections.contains(&panel));
    assert_eq!(worker.updates.borrow().inspection_generations[&panel], 3);
    worker.command(Command::ClosePanel(panel)).await.unwrap();
    worker.state.view.busy = None;
    worker.pump_deferred_inspections().await;
    assert!(worker.deferred_inspections.is_empty());
    assert!(worker.tasks.is_empty());
}

#[tokio::test]
async fn breakpoint_edits_notify_only_resource_subscribers_and_preserve_inspections() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut before = Vec::new();
    for (index, role) in ["control", "worker"].into_iter().enumerate() {
        let panel = m::PanelId(index as u64 + 1);
        worker.state.model.pin(panel, m::Selection {
            core_role: role.into(), image_id: Some("app".into()),
            frame: 1, saved_context: None,
        }).unwrap();
        let effects = worker.state.model.inspect(panel, m::InspectionQuery::Locals).unwrap();
        let m::Effect::Inspect(request) = &effects[0] else { panic!("Expected inspection") };
        assert!(worker.state.model.complete(m::InspectionReply {
            request: request.id, context: request.context.clone(),
            result: Ok(m::InspectionData::Variables(vec![m::Variable { presentation: None,
                name: "sample".into(), expression: Some("sample".into()),
                value: "42".into(), type_name: Some("int".into()),
                argument: false, child_expression: None,
            }])),
        }));
        before.push((panel, worker.state.model.panel(panel).unwrap().status().clone()));
    }
    let cores = worker.state.model.connection().unwrap().cores().clone();
    for (number, operation) in [("5", "breakpoint.remove"), ("watch:6", "watchpoint.remove")] {
        worker.command(Command::RemoveBreakpoint {
            role: "control".into(), number: number.into(),
        }).await.unwrap();
        let wire = peer.request().await;
        assert_eq!(wire["op"], operation);
        assert_eq!(wire["scope"]["core_id"], "ap0");
        peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session",
            "scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
            "result":{"removed":number.trim_start_matches("watch:")}})).await;
        finish(&mut worker).await;
        assert!(worker.state.view.error.is_none(), "{:?}", worker.state.view.error);
        for (panel, status) in &before {
            assert_eq!(worker.state.model.panel(*panel).unwrap().status(), status);
        }
        assert_eq!(worker.state.model.connection().unwrap().cores(), &cores);
    }
    assert_eq!(worker.state.view.breakpoint_revisions[&"control".into()], 2);
    assert!(!worker.state.view.breakpoint_revisions.contains_key(&"worker".into()));

    // A known rejection changes no data; an uncertain reply fences only its core.
    for outcome in [Outcome::NotSent, Outcome::Unknown] {
        worker.finish(Job::Mutation("control".into(), Err(bkpt_client::Error {
            code: "test".into(), message: "Cannot confirm removal".into(),
            outcome: outcome.clone(), remote: None,
        })));
        assert_eq!(worker.state.model.panel(before[1].0).unwrap().status(), &before[1].1);
        assert_eq!(worker.state.view.breakpoint_revisions[&"control".into()], 2);
        if outcome == Outcome::NotSent {
            assert_eq!(worker.state.model.panel(before[0].0).unwrap().status(), &before[0].1);
            assert!(worker.state.execution.needs_refresh.is_empty());
        } else {
            assert!(worker.state.execution.needs_refresh.contains(&"control".into()));
            assert!(!worker.state.execution.needs_refresh.contains(&"worker".into()));
            assert!(matches!(worker.state.model.panel(before[0].0).unwrap().status(), m::PanelStatus::Unavailable(_)));
        }
    }
    connection.close().await;
}
