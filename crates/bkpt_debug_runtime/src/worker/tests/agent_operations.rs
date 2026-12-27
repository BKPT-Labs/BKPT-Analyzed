// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use tokio::sync::oneshot;

fn activity(id: &str, state: &str) -> Value {
    json!({"activity_id":id,"session_id":"session","core_id":"ap0","kind":"live_memory","state":state,
        "samples":1,"retained":1,"history_limit":128,"evicted":0,"discarded":0})
}

#[tokio::test]
async fn capture_start_requires_an_explicit_stop_before_replacing_a_view_owner() {
    for (existing, requested) in [
        ("live_memory", "watch.start"),
        ("pc_profile", "profile.start"),
        ("hardware_trace", "trace.start"),
        ("hardware_trace", "profile.start"),
        ("pc_profile", "trace.start"),
    ] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let mut status = activity("human-capture", "running");
        status["kind"] = json!(existing);
        let watch = worker.state.view.live_watches.entry("control".into()).or_default();
        let owner = match existing {
            "live_memory" => &mut watch.activity,
            "pc_profile" => &mut watch.profile,
            _ => &mut watch.hardware,
        };
        *owner = Some(serde_json::from_value(status).unwrap());
        let (request, result) = operation(&mut worker, requested, json!({}));
        worker.agent_execute(request).await;
        assert!(result.await.unwrap().unwrap_err().contains("activity.stop human-capture"));
        assert!(worker.tasks.is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        connection.close().await;
    }
}

#[tokio::test]
async fn capture_starts_wait_for_human_updates_and_hold_admission_until_reply() {
    for operation_name in ["watch.start", "profile.start", "trace.start"] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.state.view.live_watches.entry("control".into()).or_default().pending = true;
        let (request, result) = operation(&mut worker, operation_name, json!({}));
        worker.agent_execute(request).await;
        assert!(result.await.unwrap().unwrap_err().contains("capture update"));
        assert!(worker.tasks.is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        worker.state.view.live_watches.get_mut(&"control".into()).unwrap().pending = false;
        let (request, result) = operation(&mut worker, operation_name, json!({}));
        worker.agent_execute(request).await;
        let watch = &worker.state.view.live_watches[&"control".into()];
        assert!(watch.pending);
        assert_eq!(watch.capture_pending, operation_name != "watch.start");
        assert!(worker.set_watches("control".into(), vec![]).unwrap_err().contains("live-watch update"));
        let wire = peer.request().await;
        peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"unsupported","message":"Fixture has no capture"}})).await;
        finish(&mut worker).await;
        assert_eq!(result.await.unwrap().unwrap().outcome, "failed");
        let watch = &worker.state.view.live_watches[&"control".into()];
        assert!(!watch.pending && !watch.capture_pending && !watch.cleanup_uncertain);
        connection.close().await;
    }
}

#[tokio::test]
async fn failed_capture_creation_reconciles_partial_receipts_and_fences_uncertainty() {
    for receipt in ["valid", "wrong-core", "malformed", "oversized"] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let (request, result) = operation(&mut worker, "trace.start", json!({}));
        worker.agent_execute(request).await;
        let wire = peer.request().await;
        let mut status = activity("partial-capture", "failed");
        status["kind"] = json!("hardware_trace");
        status["cleanup_error"] = json!({"code":"native_error","message":"Release failed"});
        if receipt == "wrong-core" { status["core_id"] = json!("other"); }
        if receipt == "malformed" { status = json!({"activity_id":"partial-capture"}); }
        if receipt == "oversized" { status["extra"] = json!("x".repeat(13 * 1024)); }
        peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"native_error","message":"Capture failed","details":{"activity":status}}})).await;
        finish(&mut worker).await;
        assert_eq!(result.await.unwrap().unwrap().outcome, "failed");
        let watch = &worker.state.view.live_watches[&"control".into()];
        assert!(!watch.pending && !watch.capture_pending && watch.cleanup_uncertain);
        assert_eq!(watch.hardware.is_some(), receipt == "valid");
        if receipt == "valid" {
            assert_eq!(watch.hardware.as_ref().unwrap().activity_id, "partial-capture");
            assert_eq!(worker.state.view.agent_resources["partial-capture"].created_by.as_deref(), Some("one"));
        } else {
            assert!(!worker.state.view.agent_resources.contains_key("partial-capture"));
        }
        let (request, result) = operation(&mut worker, "trace.start", json!({}));
        worker.agent_execute(request).await;
        assert!(result.await.unwrap().unwrap_err().contains("cleanup is uncertain"));
        connection.close().await;
    }
}

#[tokio::test]
async fn uncertain_history_requires_reconciliation_before_rearming() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    history_capture(&mut worker).cleanup_uncertain = true;
    let (request, result) = operation(&mut worker, "etm.arm", json!({"output":std::env::temp_dir().join("agent-history-fixture")}));
    worker.agent_execute(request).await;
    assert!(result.await.unwrap().unwrap_err().contains("cleanup is uncertain"));
    assert!(worker.tasks.is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn inventory_reads_still_work_when_the_resource_ledger_is_full() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    for index in 0..64 {
        worker.remember_agent_resource(&format!("capture-{index}"), &"control".into(), "live_memory", "running", "one", true).unwrap();
    }
    worker.state.view.live_watches.entry("control".into()).or_default().activity = Some(serde_json::from_value(activity("human-watch", "running")).unwrap());
    let (mut request, result) = operation(&mut worker, "activity.list", json!({}));
    request.role = None;
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","result":{"activities":[activity("human-watch","stopped")]}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "completed");
    assert_eq!(worker.state.view.agent_resources.len(), 64);
    assert_eq!(worker.state.view.live_watches[&"control".into()].activity.as_ref().unwrap().state, "stopped");
    connection.close().await;
}

#[tokio::test]
async fn paused_core_rejects_redundant_pause_without_invalidating_views() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "run.pause", json!({}));
    worker.agent_execute(request).await;
    assert!(result.await.unwrap().unwrap_err().contains("not running"));
    assert!(worker.state.execution.needs_refresh.is_empty());
    assert!(worker.tasks.is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn agent_task_queries_preserve_the_shared_inventory_limit() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "rtos.tasks", json!({"limit":1}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    assert_eq!(wire["args"]["limit"], 256);
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"unsupported","message":"No RTOS"}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "failed");
    connection.close().await;
}

#[tokio::test]
async fn agent_history_start_binds_early_events_before_its_reply() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let output = std::env::temp_dir().join("agent-history-event-fixture");
    let (request, result) = operation(&mut worker, "etm.arm", json!({"output":output,"cpu_hz":1000000}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"type":"event","event":"etm_history","seq":"1","session_id":"session","scope":{"core_id":"ap0"},
        "result":{"stop_id":3,"stage":"captured","capture":output.join("snapshot-3"),"recording":null,"capture_ms":10,"error":null}})).await;
    event(&mut worker, &mut connection).await;
    assert_eq!(history_capture(&mut worker).events.len(), 1);
    assert_eq!(history_capture(&mut worker).events[0].stop_id, 3);
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"capture_failed","message":"Fixture captured evidence then failed"}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "failed");
    connection.close().await;
}

#[tokio::test]
async fn resource_and_instruction_history_reads_update_the_shared_models() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request,result) = operation(&mut worker,"core.resources",json!({}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
        "result":{"schema":1,"generation":1,"fpb":{"revision":1,"total":6,"used":0,"free":6,"slots":[]},
        "dwt":{"total":4,"used":0,"free":4,"halt_used":0,"trace_used":0,"trace_addressable":4,"slots":[]}}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome,"completed");
    assert!(worker.state.view.resources[&"control".into()].resources.is_some());
    let (request,result) = operation(&mut worker,"etm.status",json!({}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    let status = json!({"owned":true,"output":"test-history","decode":{},"native":{
        "schema":1,"owned_cleanup":0,"state":"armed","frozen":false,"available":true,"cleanup_pending":false,
        "sinks":{"etf":true,"etr":false},"catalog":{"rev":1,"backend":"fixture"},
        "source":{"architecture":"fixture","ap":0,"base":"0","idr0":"0","idr1":"0","idr2":"0"},
        "sink":{"kind":"etf","ap":0,"base":"0"},"route":{"funnel_input":0,"replicator_block_port":0},
        "buffer":{"base":"0","capacity":4096,"bytes_used":0,"rwp":"0","wrapped":false,"status":"armed","mem_error":false},
        "policies":{"requires_elf_reservation":false,"advanced_override":false,"buffer_symbols":{},"allowed_buffer_regions":[]}}});
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":status})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome,"completed");
    assert!(history_capture(&mut worker).status.as_ref().unwrap().owned);
    assert_eq!(history_capture(&mut worker).context.as_ref().unwrap().role.0,"control");
    assert!(worker.state.view.agent_resources["etm:control"].retained);
    assert!(worker.state.view.agent_resources["etm:control"].created_by.is_none());
    connection.close().await;
}

#[tokio::test]
async fn future_capture_adopts_early_samples_and_survives_human_takeover() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    let image = worker.state.model.config().core(&role).unwrap().images.iter()
        .find(|image| image.id.0 == "app").unwrap().clone();
    worker.state.setup.session.cores.iter_mut().find(|core| core.role == role).unwrap()
        .images.iter_mut().find(|configured| configured.id == image.id).unwrap().elf = "other-machine/app.elf".into();
    let effective_elf = "local/app.elf";
    worker.state.setup.local.cores.entry(role.clone()).or_default().image_paths
        .insert(image.id.clone(), effective_elf.into());
    // Closing a launch can leave the disconnected model's old overlay behind.
    // Human and agent rows must both use the current effective setup instead.
    assert_ne!(worker.state.setup.effective_config().unwrap(), *worker.state.model.config());
    let mut directory = p::operations();
    let mut future = directory.iter().find(|operation| operation["name"] == "watch.start").unwrap().clone();
    future["name"] = json!("future.sample_symbols");
    directory.push(future);
    let (mut connection, mut peer) = transport_directory(directory).await;
    worker.state.new_transport(connection.client.capabilities().clone());
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "future.sample_symbols", json!({"symbols":[{"name":"counter","image_id":"app"}],"interval_ms":10,"event_interval_ms":0}));
    worker.agent_execute(request).await;
    assert!(worker.state.view.live_watches[&"control".into()].pending);
    let wire = peer.request().await;
    assert_eq!(wire["args"]["interval_ms"],10);
    assert_eq!(wire["args"]["event_interval_ms"],50);
    let sample = json!({"sequence":1,"session_id":"session","core_id":"ap0","state_revision":7,
        "source_revision":2,"elf":worker.state.setup.path(effective_elf),"core_state":"halted","provenance":"probe-sampled","clock":"host_monotonic",
        "host_begin_us":10,"host_end_us":20,"atomic":false,"values":[{"entry_index":0,"interval_ms":10,"host_begin_us":10,"host_end_us":20,
        "address":"0x20000010","length":4,"contents":"2a000000","symbol":{"name":"counter","image_id":"app","byte_size":4},"read_effects":"unknown"}]});
    peer.send(json!({"type":"event","event":"activity_sample","seq":"1","session_id":"session","activity_id":"agent-watch","sample":sample})).await;
    let sample = tokio::time::timeout(Duration::from_secs(3),connection.samples.recv()).await.unwrap().unwrap();
    let effects = worker.state.event(sample).unwrap();
    worker.effects(effects);
    worker.defer_agent_takeover(Command::ReleaseAgent(None));
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":activity("agent-watch","running")})).await;
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome,"cancelled_by_human");
    let acknowledgement = observation.engine_reply.unwrap();
    assert_eq!((acknowledgement.state_revision, acknowledgement.stop_id), (Some(7), Some(3)));
    assert_eq!((observation.state_revision, observation.stop_id, observation.source_revision), (None, None, None));
    assert!(observation.source.is_none());
    let watch = &worker.state.view.live_watches[&"control".into()];
    assert!(!watch.pending && !watch.capture_pending);
    assert_eq!(watch.activity.as_ref().unwrap().activity_id,"agent-watch");
    assert_eq!(watch.rows[0].value.as_ref().unwrap().value.contents,"2a000000");
    assert_eq!(watch.rows[0].intent.elf, worker.state.setup.path(effective_elf));
    assert_eq!(worker.state.view.agent_resources["agent-watch"].created_by.as_deref(),Some("one"));
    assert!(worker.state.view.agent_resources["agent-watch"].retained);
    worker.pump_agent_takeover().await;
    assert_eq!(worker.state.view.control.driver,crate::DebugActor::Human);
    assert!(tokio::time::timeout(Duration::from_millis(25),peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn current_grant_can_stop_existing_capture_and_shared_status_is_updated() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.state.view.live_watches.entry("control".into()).or_default().activity = Some(serde_json::from_value(activity("human-watch","running")).unwrap());
    let (mut request, result) = operation(&mut worker,"activity.stop",json!({"activity_id":"human-watch"}));
    request.role = None;
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","result":activity("human-watch","stopped")})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome,"completed");
    assert_eq!(worker.state.view.live_watches[&"control".into()].activity.as_ref().unwrap().state,"stopped");
    assert!(worker.state.view.agent_resources["human-watch"].created_by.is_none());
    connection.close().await;
}

#[tokio::test]
async fn failed_capture_stop_preserves_uncertainty_in_shared_capture_state() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.state.view.live_watches.entry("control".into()).or_default().activity = Some(serde_json::from_value(activity("human-watch","running")).unwrap());
    let (mut request,result) = operation(&mut worker,"activity.stop",json!({"activity_id":"human-watch"}));
    request.role = None;
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"cleanup_incomplete","message":"Release is unconfirmed"}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome,"failed");
    assert!(worker.state.view.live_watches[&"control".into()].cleanup_uncertain);
    assert_eq!(worker.state.view.live_watches[&"control".into()].activity.as_ref().unwrap().state,"running");
    let (request,result) = operation(&mut worker,"profile.start",json!({}));
    worker.agent_execute(request).await;
    assert!(result.await.unwrap().unwrap_err().contains("cleanup"));
    connection.close().await;
}

#[tokio::test]
async fn recording_marker_is_bound_to_the_conversation_and_requires_recording() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (mut request,result) = operation(&mut worker,"recording.mark",json!({"title":"Stopped here","author":"human"}));
    request.role = None;
    worker.agent_execute(request).await;
    assert!(result.await.unwrap().unwrap_err().contains("attach"));
    worker.state.view.recording_directory = Some("recording".into());
    let (mut request,result) = operation(&mut worker,"recording.mark",json!({"title":"Stopped here","author":"human"}));
    request.role = None;
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    assert_eq!(wire["args"]["author"],"agent:one");
    let response = json!({"id":wire["id"],"ok":true,"result":{"schema_version":1,"marker":{
        "id":"m1","recording_id":"recording","elapsed_ns":"1","record_seq":1,"title":"Stopped here","note":"","author":"agent:one","revision":1,"created_unix_ns":"1","updated_unix_ns":"1"}}});
    peer.send(response.clone()).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome,"completed");
    let (mut request, result) = operation(&mut worker, "recording.mark", json!({"title":"Another marker"}));
    request.role = None;
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    let mut foreign = response;
    foreign["id"] = wire["id"].clone();
    foreign["session_id"] = json!("foreign-session");
    peer.send(foreign).await;
    finish(&mut worker).await;
    let refused = result.await.unwrap().unwrap();
    assert_eq!(refused.outcome, "failed");
    assert!(refused.engine_reply.is_none());
    assert_eq!(refused.data["outcome"], "Unknown");
    assert!(refused.data["error"].as_str().unwrap().contains("another session"));
    connection.close().await;
}

pub(super) fn operation(
    worker: &mut Worker,
    name: &str,
    arguments: Value,
) -> (
    crate::AgentOperationRequest,
    oneshot::Receiver<std::result::Result<crate::AgentObservation, String>>,
) {
    if worker.state.view.control.driver == crate::DebugActor::Human {
        let fence = crate::ControlFence::capture(&worker.state.snapshot());
        let request = worker
            .state
            .view
            .control
            .request(
                "one".into(),
                "Test debugger collaboration".into(),
                fence.clone(),
            )
            .unwrap();
        worker.state.view.control.grant(request.id, &fence).unwrap();
    }
    let (reply, result) = oneshot::channel();
    (
        crate::AgentOperationRequest {
            conversation: "one".into(),
            fence: crate::ControlFence::capture(&worker.state.snapshot()),
            role: Some("control".into()),
            context_id: None,
            name: name.into(),
            arguments,
            reply,
        },
        result,
    )
}

#[tokio::test]
async fn agent_step_timeout_preserves_the_observed_running_core() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "run.step", json!({"kind":"into"}));
    worker.command(Command::AgentExecute(request)).await.unwrap();
    let wire = peer.request().await;
    assert_eq!(worker.state.execution.pending(&"control".into()), Some(RunAction::StepInto));
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"timeout","message":"Step timed out",
        "details":{"phase":"wait_stop"}}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "failed");
    assert!(!worker.state.execution.needs_refresh.contains(&"control".into()));
    connection.close().await;
}

#[tokio::test]
async fn primitive_step_uses_shared_execution_and_waits_for_the_observed_revision() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, mut result) = operation(&mut worker, "run.step", json!({"kind":"over"}));
    worker
        .command(Command::AgentExecute(request))
        .await
        .unwrap();
    let wire = peer.request().await;
    assert_eq!(wire["op"], "run.step");
    assert!(worker.state.execution.pending(&"control".into()).is_some());
    peer.reply(&wire, "ap0", 8).await;
    finish(&mut worker).await;
    assert!(matches!(
        result.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    peer.core(1, "ap0", "halted", 8).await;
    event(&mut worker, &mut connection).await;
    worker.pump_agent_operation();
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "completed");
    assert_eq!(observation.state_revision, Some(8));
    let acknowledgement = observation.engine_reply.unwrap();
    assert!(acknowledgement.receive_order > 0);
    assert_eq!(acknowledgement.event_watermark, 0);
    assert_eq!((acknowledgement.state_revision, acknowledgement.stop_id), (Some(8), Some(4)));
    assert_eq!(worker.state.view.completed_actions, 1);
    assert_eq!(
        serde_json::to_value(&observation).unwrap(),
        serde_json::to_value(
            worker
                .updates
                .borrow()
                .agent_observations
                .back()
                .unwrap()
                .as_ref()
        )
        .unwrap()
    );
    connection.close().await;
}

#[tokio::test]
async fn a_step_acknowledgement_does_not_confirm_a_new_image_or_an_unreconciled_stop() {
    for (needs_refresh, observed_revision, observed_stop, source_revision) in
        [(false, 8, 4, 3), (true, 8, 4, 2), (false, 9, 5, 2)]
    {
        let mut worker = worker().await;
        let (mut connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let (request, mut result) = operation(&mut worker, "run.step", json!({}));
        worker.agent_execute(request).await;
        let wire = peer.request().await;
        peer.reply(&wire, "ap0", 8).await;
        finish(&mut worker).await;
        assert!(matches!(result.try_recv(), Err(oneshot::error::TryRecvError::Empty)));

        let role: m::config::CoreRole = "control".into();
        let mut halted = fixture::core("ap0", false);
        halted["state_revision"] = json!(observed_revision);
        halted["stop_id"] = json!(observed_stop);
        halted["source_revision"] = json!(source_revision);
        peer.send(json!({"type":"event","event":"halted","seq":"1","session_id":"session","core":halted})).await;
        event(&mut worker, &mut connection).await;
        worker.state.view.locations.insert(role.clone(), m::SourceLocation { path: "new-image.c".into(), line: 1 });
        if needs_refresh {
            worker.state.execution.needs_refresh.insert(role);
        }
        worker.pump_agent_operation();
        finish(&mut worker).await;
        let observation = result.await.unwrap().unwrap();
        assert_eq!(observation.engine_reply.unwrap().stop_id, Some(4));
        assert!(observation.source.is_none());
        assert_eq!(observation.outcome, if needs_refresh { "failed" } else { "completed" });
        assert_eq!((observation.state_revision, observation.stop_id, observation.source_revision), (None, None, None));
        connection.close().await;
    }
}

#[tokio::test]
async fn dynamic_inspection_accepts_a_negotiated_future_name_and_preserves_raw_results() {
    let mut worker = worker().await;
    let mut directory = p::operations();
    let mut future = directory.iter().find(|operation| operation["name"] == "variables.locals").unwrap().clone();
    future["name"] = json!("future.frame_values");
    directory.push(future);
    let (connection, mut peer) = transport_directory(directory).await;
    worker.state.new_transport(connection.client.capabilities().clone());
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "future.frame_values", json!({"frame":4}));
    worker.command(Command::AgentExecute(request)).await.unwrap();
    let wire = peer.request().await;
    assert_eq!(wire["op"], "future.frame_values");
    assert_eq!(wire["args"]["frame"], 4);
    assert_eq!(wire["scope"]["core_id"], "ap0");
    let expected = json!({"variables":[{"name":"future","value":"17"}],
        "inspection":{"frame":4,"thread_id":"1","source_revision":2}});
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":expected})).await;
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "completed");
    assert_eq!(observation.data, expected);
    assert_eq!(serde_json::from_str::<Value>(&observation.encoded).unwrap()["data"], expected);
    assert_eq!(worker.state.view.agent_observations.back().unwrap().encoded, observation.encoded);
    connection.close().await;
}

#[tokio::test]
async fn agent_fault_configuration_updates_only_the_addressed_fault_panel() {
    verify_agent_fault_configuration(false).await;
}

#[tokio::test]
async fn confirmed_agent_fault_settings_survive_a_run_event_before_delivery() {
    verify_agent_fault_configuration(true).await;
}

async fn verify_agent_fault_configuration(core_resumed: bool) {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "fault.configure", json!({"classes":["all"]}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    assert_eq!(wire["scope"]["core_id"], "ap0");
    if core_resumed {
        peer.core(1, "ap0", "running", 8).await;
        event(&mut worker, &mut connection).await;
    }
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"requested":["all"],"enabled":["bus"],
        "supported":["bus"],"enabled_classes":["bus"],"supported_classes":["bus"]}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "completed");
    let config = worker.state.view.faults[&"control".into()].configuration.as_ref().unwrap();
    assert_eq!(config.enabled_classes, ["bus"]);
    assert!(worker.state.view.faults.get(&"worker".into()).is_none_or(|f| f.configuration.is_none()));
    connection.close().await;
}

#[tokio::test]
async fn agent_fault_configuration_waits_for_an_earlier_panel_request() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let role = "control".into();
    let halt = crate::HaltContext::capture(worker.state.model.connection().unwrap(), &role).unwrap();
    worker.state.view.faults.entry(role).or_default().pending = Some(halt);
    let (request, result) = operation(&mut worker, "fault.configure", json!({"classes":["bus"]}));
    worker.agent_execute(request).await;
    assert!(result.await.unwrap().unwrap_err().contains("current fault request"));
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn failed_agent_fault_readback_invalidates_only_the_addressed_panel() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let config: bkpt_client::protocol::results::FaultConfiguration = serde_json::from_value(json!({
        "requested":["all"],"enabled":["hard"],"supported":["hard"],"enabled_classes":["hard"],"supported_classes":["hard"]
    })).unwrap();
    for role in ["control", "worker"] {
        worker.state.view.faults.entry(role.into()).or_default().configuration = Some(std::sync::Arc::new(config.clone()));
    }
    let (request, result) = operation(&mut worker, "fault.configure", json!({"classes":["all"]}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"invalid":true}})).await;
    finish(&mut worker).await;
    assert_ne!(result.await.unwrap().unwrap().outcome, "completed");
    let affected = &worker.state.view.faults[&"control".into()];
    assert!(affected.configuration.is_none() && affected.error.is_some());
    assert!(worker.state.view.faults[&"worker".into()].configuration.is_some());
    connection.close().await;
}

#[tokio::test]
async fn wait_reconciles_a_reply_before_its_halt_event() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    let (request, mut result) = operation(&mut worker, "run.wait", json!({}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.reply(&wire, "ap0", 9).await;
    finish(&mut worker).await;
    assert!(matches!(result.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
    peer.core(2, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    worker.pump_agent_operation();
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!((observation.state_revision, observation.stop_id), (Some(9), Some(4)));
    assert_eq!(observation.outcome, "completed");
    assert!(worker.agent_resumed.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn group_partial_failure_keeps_per_core_outcomes_and_waits_for_success() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (mut request, mut result) = operation(&mut worker, "run.group", json!({"action":"continue"}));
    request.role = None;
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    assert_eq!(wire["args"]["core_ids"], json!(["ap0","ap3"]));
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"partial_failure","message":"One core refused", "details":{
        "session_id":"session","action":"continue","complete":false,"cores":[
        {"core_id":"ap0","ok":true,"response":{"session_id":"session","scope":{"core_id":"ap0"},"state_revision":8,"stop_id":3,"result":{"state":"running"}}},
        {"core_id":"ap3","ok":false,"error":{"code":"timeout","message":"Continue did not settle"}}]}}})).await;
    finish(&mut worker).await;
    assert!(worker.state.execution.awaiting.contains_key(&"control".into()));
    assert!(!worker.state.execution.needs_refresh.contains(&"control".into()));
    assert!(worker.state.execution.needs_refresh.contains(&"worker".into()));
    assert!(matches!(result.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker.pump_agent_operation();
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "failed");
    assert_eq!(observation.data["code"], "partial_failure");
    assert_eq!(observation.data["details"]["cores"].as_array().unwrap().len(), 2);
    connection.close().await;
}

#[tokio::test]
async fn read_only_wait_keeps_halted_views_and_does_not_fence_a_timeout() {
    for timeout in [false, true] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let role: m::config::CoreRole = "control".into();
        let location = m::SourceLocation {path:"shared.c".into(),line:42};
        worker.state.view.locations.insert(role.clone(), location.clone());
        worker.state.view.stopped_images.insert(role.clone(), "app".into());
        let human = fixture::request(&mut worker.state, 11, "control", 0);
        assert!(worker.state.read(&human, fixture::reply(&human, 0, 0)).unwrap());
        let (request, result) = operation(&mut worker, "run.wait", json!({}));
        worker.agent_execute(request).await;
        let wire = peer.request().await;
        assert!(fixture::ready(&worker.state,11));
        if timeout {
            peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"timeout","message":"No halt observed"}})).await;
        } else {
            peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":{"state":"halted"}})).await;
        }
        finish(&mut worker).await;
        let observation = result.await.unwrap().unwrap();
        assert_eq!(observation.outcome, if timeout {"failed"} else {"completed"});
        if timeout {
            assert!(observation.engine_reply.is_none());
            assert_eq!((observation.state_revision, observation.stop_id, observation.source_revision), (None, None, None));
        } else {
            assert_eq!((observation.state_revision, observation.stop_id), (Some(7), Some(3)));
        }
        assert_eq!(worker.state.view.locations.get(&role),Some(&location));
        assert_eq!(worker.state.view.stopped_images.get(&role).map(String::as_str),Some("app"));
        assert!(fixture::ready(&worker.state,11));
        assert!(worker.state.execution.needs_refresh.is_empty());
        assert!(worker.state.execution.errors.is_empty());
        assert!(worker.state.execution.pending(&role).is_none());
        connection.close().await;
    }
}

#[tokio::test]
async fn agent_task_open_preserves_human_saved_task_and_shares_busy_state() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let role = "control".into();
    let halt = worker.rtos_halt(&role).unwrap();
    let task = json!({"address":"0x20000000","name":"human task","state":"blocked","current":false,"notifications":[],"warnings":[]});
    let registers = json!({"layout":"test-port","core":[null,null,null,null,null,null,null,null,null,null,null,null,null,null,null,null,null],"fp":[]});
    worker.state.view.rtos.entry(role.clone()).or_default().saved = Some(crate::SavedTask {
        halt, context_id:"human-task".into(), task:serde_json::from_value(task.clone()).unwrap(),
        registers:std::sync::Arc::new(serde_json::from_value(registers.clone()).unwrap()), frames:0 });
    let (request, result) = operation(&mut worker, "rtos.task.open", json!({"task":"0x20000100","frames":16}));
    worker.agent_execute(request).await;
    assert!(worker.state.view.rtos[&role].busy.is_some());
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
        "result":{"context_id":"agent-task","label":"other task","task":task,"registers":registers,"frames":[]}})).await;
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "completed");
    assert_eq!(observation.context_id.as_deref(), Some("agent-task"));
    assert_eq!(worker.state.view.rtos[&role].saved.as_ref().unwrap().context_id, "human-task");
    assert!(worker.state.view.agent_contexts.contains_key("agent-task"));
    assert!(worker.state.view.rtos[&role].busy.is_none());
    connection.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn revocation_after_worker_admission_but_before_first_poll_sends_nothing() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (revocations, changes) = watch::channel(crate::ControlRevocation::default());
    worker.revocations = changes;
    let (request, result) = operation(&mut worker, "run.step", json!({}));
    worker.agent_execute(request).await;
    revocations.send_modify(|revocation| revocation.generation += 1);
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "cancelled_by_human");
    assert!(observation.data["error"].as_str().unwrap().contains("NotSent"));
    assert!(observation.engine_reply.is_none());
    assert_eq!((observation.state_revision, observation.stop_id, observation.source_revision), (None, None, None));
    assert!(worker.state.execution.needs_refresh.is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn engine_queries_need_neither_a_session_nor_a_driver_grant() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.state.model.disconnect();
    worker.state.view.control.clear();
    let (reply, result) = oneshot::channel();
    let request = crate::AgentOperationRequest { conversation: "one".into(),
        fence: worker.state.control_fence(), role: None, context_id: None,
        name: "elf.symbols".into(), arguments: json!({"elf":"firmware.elf","limit":16}), reply };
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    assert!(wire.get("scope").is_none_or(Value::is_null));
    peer.send(json!({"id":wire["id"],"ok":true,"result":{"symbols":[],"total":0}})).await;
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "completed");
    assert!(observation.core.is_none());
    assert!(observation.session.is_none());
    assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
    connection.close().await;
}

#[tokio::test]
async fn target_reads_are_roleless_and_resources_reuse_shared_reducers() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (mut request, result) = operation(&mut worker, "activity.list", json!({}));
    request.role = None;
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    assert!(wire.get("scope").is_none_or(Value::is_null));
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","result":{"activities":[]}})).await;
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome,"completed");
    assert!(observation.core.is_none());
    let (request, result) = operation(&mut worker, "breakpoint.add", json!({"location":"shared.c:42","image_id":"app"}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    worker.state.view.busy = Some("Refresh session".into());
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
        "result":{"breakpoint":{"number":"7","verified":true,"is_pending":false,"enabled":"y","fullname":"shared.c","line":"42"}}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome,"completed");
    assert_eq!(worker.state.view.busy.as_deref(),Some("Refresh session"));
    assert_eq!(worker.state.view.breakpoint_revisions[&"control".into()],1);
    worker.state.view.busy = None;
    let (request, result) = operation(&mut worker, "watchpoint.remove", json!({"number":"7"}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":{"removed":true}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome,"completed");
    assert_eq!(worker.state.view.breakpoint_revisions[&"control".into()],2);
    connection.close().await;
}

#[tokio::test]
async fn saved_context_reads_are_bound_and_close_preserves_a_newer_context() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let halt = worker.rtos_halt(&"control".into()).unwrap();
    for id in ["old", "new"] {
        worker.state.view.agent_contexts.insert(id.into(), crate::AgentContext { conversation: "human".into(),
            role: "control".into(), context_id: id.into(), halt: halt.clone(), label: None });
    }
    let (mut request, result) = operation(&mut worker, "variables.locals", json!({"frame":1}));
    request.context_id = Some("old".into());
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    assert_eq!(wire["scope"]["context_id"], "old");
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0","context_id":"old"},
        "state_revision":7,"stop_id":3,"result":{"variables":[],"inspection":{"frame":1,"thread_id":"1","source_revision":2}}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().context_id.as_deref(), Some("old"));
    let (request, result) = operation(&mut worker, "context.close", json!({"context_id":"old"}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"context_id":"old","closed":false}})).await;
    finish(&mut worker).await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "completed");
    assert!(!worker.state.view.agent_contexts.contains_key("old"));
    assert!(worker.state.view.agent_contexts.contains_key("new"));
    connection.close().await;
}

#[tokio::test]
async fn oversized_inspection_is_explicitly_truncated_and_keeps_event_watermark() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "memory.read", json!({"address":"0x20000000","length":4096,"allow_side_effects":true}));
    worker.agent_execute(request).await;
    let wire = peer.request().await;
    peer.core(1, "ap3", "halted", 8).await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"bytes":"a".repeat(500_000)}})).await;
    event(&mut worker, &mut connection).await;
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "completed");
    assert_eq!(observation.data["truncated"], true);
    assert!(observation.encoded.len() <= 16 * 1024);
    assert_eq!(worker.state.sequence, 1);
    connection.close().await;
}

#[tokio::test]
async fn primitive_local_read_preserves_human_panel_and_returns_the_exact_frame() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let human = fixture::request(&mut worker.state, 11, "control", 0);
    worker
        .state
        .read(&human, fixture::reply(&human, 0, 1))
        .unwrap();
    let before = worker
        .state
        .model
        .panel(m::PanelId(11))
        .unwrap()
        .selection()
        .clone();
    let (request, result) = operation(&mut worker, "variables.locals", json!({"frame":2}));
    worker
        .command(Command::AgentExecute(request))
        .await
        .unwrap();
    let wire = peer.request().await;
    assert_eq!(wire["args"]["frame"], 2);
    peer.send(
        json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"variables":[{"name":"counter","value":"42"}],
        "inspection":{"frame":2,"thread_id":"1","source_revision":2}}}),
    )
    .await;
    finish(&mut worker).await;
    let observation = result.await.unwrap().unwrap();
    assert_eq!(observation.outcome, "completed");
    assert_eq!(observation.frame, 2);
    assert_eq!(observation.data["inspection"]["frame"], 2);
    assert_eq!(
        worker
            .state
            .model
            .panel(m::PanelId(11))
            .unwrap()
            .selection(),
        &before
    );

    connection.close().await;
}

#[tokio::test]
async fn primitive_takeover_drains_step_and_refuses_a_queued_old_grant() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, result) = operation(&mut worker, "run.step", json!({}));
    let (queued, queued_result) = operation(&mut worker, "run.step", json!({}));
    worker
        .command(Command::AgentExecute(request))
        .await
        .unwrap();
    let wire = peer.request().await;
    worker.defer_agent_takeover(Command::ReleaseAgent(None));
    worker.command(Command::AgentExecute(queued)).await.unwrap();
    assert!(
        queued_result
            .await
            .unwrap()
            .unwrap_err()
            .starts_with("not_owner")
    );
    worker.pump_agent_takeover().await;
    assert_eq!(
        worker.state.view.control.phase,
        crate::HandoffPhase::Draining
    );
    peer.core(1, "ap0", "halted", 8).await;
    peer.reply(&wire, "ap0", 8).await;
    event(&mut worker, &mut connection).await;
    finish(&mut worker).await;
    worker.pump_agent_takeover().await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "cancelled_by_human");
    assert_eq!(worker.state.view.control.phase, crate::HandoffPhase::Ready);
    assert!(worker.state.model.connection().is_some());
    connection.close().await;
}

#[tokio::test]
async fn unsupported_or_parallel_operations_never_bypass_the_host_adapter() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    for name in ["session.open", "session.close", "engine.exit"] {
        let (request, result) = operation(&mut worker, name, json!({}));
        worker
            .command(Command::AgentExecute(request))
            .await
            .unwrap();
        assert!(result.await.unwrap().is_err());
        assert!(worker.tasks.is_empty());
    }
    let (request, result) = operation(&mut worker, "run.step", json!({}));
    worker
        .command(Command::AgentExecute(request))
        .await
        .unwrap();
    let wire = peer.request().await;
    let (second, second_result) = operation(&mut worker, "run.step", json!({}));
    worker.command(Command::AgentExecute(second)).await.unwrap();
    assert!(
        second_result
            .await
            .unwrap()
            .unwrap_err()
            .starts_with("busy:")
    );
    peer.reply(&wire, "ap0", 7).await;
    finish(&mut worker).await;
    assert!(result.await.unwrap().is_ok());
    connection.close().await;
}

#[tokio::test]
async fn agent_attach_sets_creator_but_cancellation_never_restores_a_driver_grant() {
    for cancelled in [false, true] {
        let mut worker = worker().await;
        worker.state.model.disconnect();
        worker.state.view.control.clear();
        let (reply, result) = oneshot::channel();
        worker.agent_opening = Some(crate::agent::AgentAttach {
            conversation: "creator".into(),
            fence: crate::ControlFence::capture(&worker.state.snapshot()),
            setup: std::sync::Arc::new(worker.state.setup.clone()),
            launch: None,
            record: Some(true),
            available: true,
            allowed_by: crate::GrantedBy::Human,
            reply,
        });
        let (revocation, changes) = watch::channel(crate::ControlRevocation::default());
        worker.revocations = changes;
        if cancelled {
            revocation.send_modify(|signal| signal.generation += 1);
        }
        worker
            .finish_open(Ok(fixture::status(0)), crate::SessionMode::AttachHalted)
            .unwrap();
        worker.pump_agent_opening();
        assert!(
            result.await.unwrap().unwrap()["attached"]
                .as_bool()
                .unwrap()
        );
        assert_eq!(
            worker.state.view.control.creator,
            Some(crate::DebugActor::Agent("creator".into()))
        );
        assert_eq!(worker.state.view.control.owned_by("creator"), !cancelled);
        assert!(
            worker
                .state
                .view
                .control
                .can_end(&crate::DebugActor::Human)
                .is_ok()
        );
    }
}

#[tokio::test]
async fn human_end_drains_an_agent_created_session_before_disconnect() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker
        .state
        .view
        .control
        .establish(crate::DebugActor::Agent("one".into()));
    let (request, result) = operation(&mut worker, "run.step", json!({}));
    worker
        .command(Command::AgentExecute(request))
        .await
        .unwrap();
    let wire = peer.request().await;

    worker
        .command(Command::Disconnect)
        .await
        .expect("Human overrides agent ownership");
    worker.pump_agent_takeover().await;
    assert!(
        worker.state.model.connection().is_some(),
        "drain before closing"
    );
    assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);

    peer.core(1, "ap0", "halted", 8).await;
    peer.reply(&wire, "ap0", 8).await;
    event(&mut worker, &mut connection).await;
    finish(&mut worker).await;
    worker.pump_agent_takeover().await;
    assert_eq!(result.await.unwrap().unwrap().outcome, "cancelled_by_human");
    assert!(worker.state.model.connection().is_none());
    assert!(worker.agent_takeover.is_none());
    connection.close().await;
}

#[tokio::test]
async fn agent_cannot_end_a_human_created_session_even_with_control() {
    let mut worker = worker().await;
    worker
        .state
        .view
        .control
        .establish(crate::DebugActor::Human);
    let (_, _unused_result) = operation(&mut worker, "stack.list", json!({}));
    assert!(worker.state.view.control.owned_by("one"));
    let (reply, result) = oneshot::channel();
    worker
        .command(Command::AgentEnd(crate::agent::AgentEnd {
            conversation: "one".into(),
            fence: crate::ControlFence::capture(&worker.state.snapshot()),
            reply,
        }))
        .await
        .unwrap();
    assert!(result.await.unwrap().unwrap_err().contains("it started"));
    assert!(worker.state.model.connection().is_some());
}

#[tokio::test]
async fn only_the_exact_agent_creator_with_current_control_can_end() {
    let mut worker = worker().await;
    worker
        .state
        .view
        .control
        .establish(crate::DebugActor::Agent("creator".into()));
    for conversation in ["other", "creator"] {
        if conversation == "creator" {
            worker.state.view.control.revoke(0, "Human took control");
        }
        let (reply, result) = oneshot::channel();
        worker
            .command(Command::AgentEnd(crate::agent::AgentEnd {
                conversation: conversation.into(),
                fence: crate::ControlFence::capture(&worker.state.snapshot()),
                reply,
            }))
            .await
            .unwrap();
        assert!(result.await.unwrap().is_err());
        assert!(worker.state.model.connection().is_some());
    }
    worker.state.view.control.phase = crate::HandoffPhase::Ready;
    let fence = crate::ControlFence::capture(&worker.state.snapshot());
    let request = worker
        .state
        .view
        .control
        .request("creator".into(), "End my session".into(), fence.clone())
        .unwrap();
    worker.state.view.control.grant(request.id, &fence).unwrap();
    let (reply, result) = oneshot::channel();
    let interruption = worker.state.view.control.interruption.clone();
    worker
        .command(Command::AgentEnd(crate::agent::AgentEnd {
            conversation: "creator".into(),
            fence: crate::ControlFence::capture(&worker.state.snapshot()),
            reply,
        }))
        .await
        .unwrap();
    assert!(result.await.unwrap().unwrap().confirmed);
    assert_eq!(worker.state.view.control.interruption, interruption);
    assert!(worker.state.model.connection().is_none());
}

#[tokio::test]
async fn blocked_handoff_can_grant_only_its_creator_cleanup_control() {
    let mut worker = worker().await;
    worker
        .state
        .view
        .control
        .establish(crate::DebugActor::Agent("creator".into()));
    worker.state.view.control.revoke(0, "Human took control");
    worker.state.view.control.phase = crate::HandoffPhase::Blocked;
    worker.state.view.needs_refresh = true;
    let fence = crate::ControlFence::capture(&worker.state.snapshot());
    assert!(
        worker
            .state
            .view
            .control
            .request("other".into(), "End".into(), fence.clone())
            .is_err()
    );
    let pending = worker
        .state
        .view
        .control
        .request("creator".into(), "End my session".into(), fence)
        .unwrap();
    assert!(pending.cleanup_only);
    let (reply, result) = oneshot::channel();
    worker
        .command(Command::Control(crate::ControlCommand::Grant {
            id: pending.id,
            by: crate::GrantedBy::Human,
            reply,
        }))
        .await
        .unwrap();
    result.await.unwrap().unwrap();
    assert!(worker.state.view.control.driven_by("creator"));
    assert!(!worker.state.view.control.owned_by("creator"));
    let (reply, result) = oneshot::channel();
    worker
        .command(Command::AgentEnd(crate::agent::AgentEnd {
            conversation: "creator".into(),
            fence: crate::ControlFence::capture(&worker.state.snapshot()),
            reply,
        }))
        .await
        .unwrap();
    assert!(result.await.unwrap().is_ok());
    assert!(worker.state.model.connection().is_none());
}

#[tokio::test]
async fn denial_is_not_a_takeover_and_duplicate_grants_are_idempotent() {
    let mut worker = worker().await;
    let fence = crate::ControlFence::capture(&worker.state.snapshot());
    let request = worker
        .state
        .view
        .control
        .request("one".into(), "Inspect".into(), fence)
        .unwrap();
    worker
        .command(Command::Control(crate::ControlCommand::Deny(request.id)))
        .await
        .unwrap();
    assert!(worker.state.view.control.pending.is_none());
    assert!(worker.state.view.control.interruption.is_none());
    assert!(worker.agent_takeover.is_none());
    let fence = crate::ControlFence::capture(&worker.state.snapshot());
    let request = worker
        .state
        .view
        .control
        .request("one".into(), "Inspect".into(), fence)
        .unwrap();
    for _ in 0..2 {
        let (reply, result) = oneshot::channel();
        worker
            .command(Command::Control(crate::ControlCommand::Grant {
                id: request.id,
                by: crate::GrantedBy::Settings,
                reply,
            }))
            .await
            .unwrap();
        result.await.unwrap().unwrap();
    }
    assert!(worker.state.view.control.owned_by("one"));
    assert_eq!(
        worker.state.view.control.reason.as_deref(),
        Some("Allowed by tool permission settings"),
        "settings, not a human, granted it"
    );
    worker
        .command(Command::Control(crate::ControlCommand::Deny(request.id)))
        .await
        .unwrap();
    assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
    assert_eq!(
        worker
            .state
            .view
            .control
            .interruption
            .as_ref()
            .map(|(_, id)| id.as_str()),
        Some("one")
    );
}

#[tokio::test]
async fn blocked_handoff_accepts_status_refresh_and_recovers_without_disconnect() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker
        .state
        .view
        .control
        .establish(crate::DebugActor::Agent("one".into()));
    worker.defer_agent_takeover(Command::ReleaseAgent(None));
    worker.state.view.needs_refresh = true;
    worker.pump_agent_takeover().await;
    assert_eq!(
        worker.state.view.control.phase,
        crate::HandoffPhase::Blocked
    );
    worker.command(Command::RefreshStatus).await.unwrap();
    let wire = peer.request().await;
    assert_eq!(wire["op"], "session.status");
    // Feed the existing validated status fixture through the shared completion path.
    worker.tasks.abort_all();
    worker.finish(Job::Status(Ok(fixture::status(0))));
    worker.pump_agent_takeover().await;
    assert_eq!(worker.state.view.control.phase, crate::HandoffPhase::Ready);
    assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
    assert!(worker.state.model.connection().is_some());
    connection.close().await;
}
