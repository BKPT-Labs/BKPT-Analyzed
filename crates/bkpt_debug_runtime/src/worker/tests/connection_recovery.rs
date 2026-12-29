// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::SessionMode;

#[tokio::test]
async fn failed_open_can_retry_without_disconnect_after_probe_becomes_available() {
    for mode in [
        SessionMode::Start,
        SessionMode::AttachHalted,
        SessionMode::Attach,
    ] {
        let mut worker = worker().await;
        worker.state.model.disconnect();
        worker.state.view.phase = Phase::Idle;
        let dir = std::env::temp_dir().join(format!("bkpt-retry-{}-{mode:?}", std::process::id()));
        std::fs::create_dir_all(dir.join("peer")).unwrap();
        worker.state.setup.root = dir.clone();
        worker.state.setup.local.hardware.serial = "fixture".into();
        for core in &worker.state.setup.session.cores {
            for image in &core.images {
                std::fs::write(dir.join(&image.elf), b"fixture").unwrap();
            }
        }
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let setup = worker.state.setup.clone();
        worker
            .command(Command::Open {
                setup: setup.clone(),
                mode,
            })
            .await
            .unwrap();
        let first = peer.request().await;
        assert_eq!(first["op"], "session.open");
        peer.send(json!({"id":first["id"],"ok":false,"error":{
            "code":"invalid_argument","message":"No ST-Link with the selected serial number"
        }}))
        .await;
        finish(&mut worker).await;
        assert_eq!(worker.state.view.phase, Phase::Failed);
        assert!(worker.state.model.connection().is_none());
        assert!(worker.state.view.busy.is_none());
        worker.recover_failed_connection().await.unwrap();
        assert_eq!(worker.state.view.phase, Phase::Idle);
        assert!(worker
            .state
            .view
            .error
            .as_ref()
            .unwrap()
            .contains("No ST-Link"));

        worker
            .command(Command::Open { setup, mode })
            .await
            .expect("Retry should recover the failed transport");
        assert!(worker.state.view.cleanup.as_ref().unwrap().confirmed);
        assert!(worker.state.view.error.is_none());
        assert!(!worker.state.view.needs_refresh);
        let retry = peer.request().await;
        assert_eq!(retry["op"], "session.open");
        peer.send(json!({"id":retry["id"],"ok":true,"session_id":"session",
            "result":fixture::status(0).result}))
            .await;
        finish(&mut worker).await;
        assert_eq!(worker.state.view.phase, Phase::Attached);
        assert!(worker.state.model.connection().is_some());
        assert!(worker.state.view.cleanup.is_none());
        worker.tasks.abort_all();
        connection.close().await;
        for core in &worker.state.setup.session.cores {
            for image in &core.images {
                std::fs::remove_file(dir.join(&image.elf)).unwrap();
            }
        }
        std::fs::remove_dir(dir.join("peer")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}

#[tokio::test]
async fn failed_transport_recovery_keeps_live_busy_and_uncertain_cleanup_fences() {
    let mut worker = worker().await;
    let setup = worker.state.setup.clone();
    worker.state.view.phase = Phase::Failed;
    assert!(worker.prepare(setup.clone()).await.is_err());
    assert!(
        worker.state.model.connection().is_some(),
        "Do not close a live session"
    );

    worker.state.model.disconnect();
    worker.state.view.busy = Some("Attaching".into());
    assert!(worker.prepare(setup.clone()).await.is_err());
    assert_eq!(worker.state.view.busy.as_deref(), Some("Attaching"));

    worker.state.view.busy = None;
    worker.state.view.cleanup = Some(CleanupReport {
        confirmed: false,
        processes_released: false,
        forced: true,
        message: "Cleanup was not confirmed".into(),
    });
    assert_eq!(
        worker.prepare(setup).await.err().as_deref(),
        Some("Cleanup was not confirmed")
    );
    assert_eq!(worker.state.view.phase, Phase::Failed);
    assert!(!worker.state.view.cleanup.as_ref().unwrap().confirmed);
}

#[tokio::test]
async fn terminal_core_loss_cancels_jobs_and_rejects_old_session_commands() {
    let mut worker = worker().await;
    let original_setup = worker.state.setup.clone();
    let role: m::config::CoreRole = "control".into();
    worker.state.view.live_watches.insert(
        role.clone(),
        crate::LiveWatches {
            context: Some(worker.symbol_context(&role).unwrap()),
            pending: true,
            activity: Some(
                serde_json::from_value(json!({"activity_id":"watch-1","session_id":"session",
            "core_id":"ap0","kind":"live_memory","state":"running","samples":1,
            "retained":1,"history_limit":128,"evicted":0,"discarded":0}))
                .unwrap(),
            ),
            ..Default::default()
        },
    );
    let request = fixture::request(&mut worker.state, 71, "control", 0);
    worker
        .reads
        .insert(request.id, worker.tasks.spawn(std::future::pending()));
    worker.waiting.push(Job::Status(Ok(fixture::status(0))));
    worker
        .state
        .execution
        .begin(&[role.clone()], &RunAction::Continue);
    let epoch = worker.state.view.session_epoch;
    let event = Event {
        order: 1,
        sequence: 1,
        body: EventBody::CoreError(Box::new(
            serde_json::from_value(json!({"type":"event","event":"core_error","seq":"1",
            "session_id":"session","scope":{"core_id":"ap0"},
            "error":{"code":"target_lost","message":"USB connection lost"}}))
            .unwrap(),
        )),
    };
    let reason = worker.state.event(event).unwrap_err();
    worker.lost(reason).await;
    assert_eq!(worker.state.view.phase, Phase::Idle);
    assert!(worker.state.model.connection().is_none());
    assert!(worker.state.view.busy.is_none());
    assert!(worker.tasks.is_empty() && worker.reads.is_empty() && worker.waiting.is_empty());
    assert!(worker
        .state
        .snapshot()
        .controls
        .cores
        .values()
        .all(|core| core.status == "disconnected"
            && core.pending.is_none()
            && core.error.is_none()
            && !core.continue_.enabled
            && !core.pause.enabled));
    let watch = &worker.state.view.live_watches[&role];
    assert!(watch.activity.is_none() && watch.hardware.is_none() && !watch.pending);
    assert_eq!(worker.state.setup, original_setup);
    assert!(worker
        .state
        .view
        .error
        .as_ref()
        .unwrap()
        .contains("USB connection lost"));
    assert_eq!(worker.state.view.session_epoch, epoch + 1);
    let report = worker.close().await;
    assert!(report.processes_released);
    assert_eq!(
        worker.state.view.session_epoch,
        epoch + 1,
        "Disconnect is idempotent"
    );

    // A new session may reuse backend IDs. Commands queued before teardown must
    // neither control it nor overwrite the causal disconnect error.
    let error = worker.state.view.error.clone();
    worker
        .command_at(epoch, Command::RefreshStatus)
        .await
        .unwrap();
    assert_eq!(worker.state.view.error, error);
    assert!(worker.tasks.is_empty());
}

#[tokio::test]
async fn simulator_inventory_does_not_contact_a_probe_or_publish_a_gating_error() {
    let mut worker = worker().await;
    worker.state.setup.local.hardware.probe_kind = crate::simulator::SIMULATOR_KIND.into();
    let role: m::config::CoreRole = "control".into();
    worker.command(Command::ReadResources(role.clone())).await.unwrap();
    assert!(worker.tasks.is_empty());
    assert!(worker.state.view.error.is_none());
    assert!(!worker.state.view.resources.contains_key(&role));
}

#[tokio::test]
async fn automatic_resources_defer_during_attach_continue_without_global_error() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    worker
        .state
        .execution
        .begin(&[role.clone()], &RunAction::Continue);
    worker
        .command(Command::ReadResources(role.clone()))
        .await
        .unwrap();
    assert!(worker.state.view.error.is_none());
    assert!(worker.tasks.is_empty());
    assert!(!worker.state.view.resources.contains_key(&role));
}

#[tokio::test]
async fn released_processes_allow_explicit_retry_with_unconfirmed_target_cleanup() {
    let mut worker = worker().await;
    worker.state.model.disconnect();
    worker.state.view.phase = Phase::Failed;
    worker.state.view.cleanup = Some(CleanupReport {
        confirmed: false,
        processes_released: true,
        forced: true,
        message: "USB absent; register cleanup unconfirmed".into(),
    });
    worker.recover_failed_connection().await.unwrap();
    assert!(!worker.state.view.cleanup.as_ref().unwrap().confirmed);
    assert!(
        worker
            .state
            .view
            .cleanup
            .as_ref()
            .unwrap()
            .processes_released
    );
    let original = worker.state.view.cleanup.as_ref().unwrap().message.clone();
    let rejected = worker.finish_open(Err(Error {
        code: "invalid_argument".into(),
        message: "Probe still absent".into(),
        outcome: Outcome::Rejected,
        remote: None,
    }), SessionMode::AttachHalted);
    assert!(rejected.is_err());
    assert_eq!(worker.state.view.cleanup.as_ref().unwrap().message, original);
    worker.finish_open(Ok(fixture::status(0)), SessionMode::AttachHalted).unwrap();
    assert!(worker.state.model.connection().is_some());
    assert!(worker.state.view.cleanup.is_none(), "A successful new session retires the old warning");
}

#[test]
fn a_probe_that_cannot_be_opened_is_reported_in_the_words_of_toolkit() {
    let reason = "ST-LINK 0033 cannot be opened: this user may not open /dev/bus/usb/001/004, a udev rule can allow it";
    let message = crate::toolkit::connection_error(Error {
        code: "probe_open_failed".into(),
        message: reason.into(),
        outcome: Outcome::Rejected,
        remote: None,
    });
    assert!(message.contains(reason), "{message}");
    for guess in ["busy", "another debugger", "Connect the probe"] {
        assert!(!message.contains(guess), "Studio does not add a cause of its own: {message}");
    }
}

#[tokio::test]
async fn recorded_h755_exit_explains_which_core_could_not_detach() {
    let mut setup = worker().await.state.setup;
    setup.local.cores = serde_json::from_value(json!({
        "CM7":{"endpoint":"ap0:0xe000e000"}, "CM4":{"endpoint":"ap3:0xe000e000"}
    })).unwrap();
    let (connection, mut peer) = transport(None).await;
    let client = connection.client.clone();
    let request = tokio::spawn(async move {
        client.call::<op::EngineExit>(p::operations::Close { after: None }, Default::default()).await
    });
    let id = peer.request().await["id"].clone();
    peer.send(json!({"id":id,"ok":false,"error":{"code":"cleanup_incomplete","message":"Session cleanup could not be confirmed","details":{
        "activity_error":null,"complete":false,"confirmed_after":null,"cores":[
            {"confirmed_after":"halt","core_id":"ap0:0xe000e000","error":null,"observed_before":"halted","requested_after":"halt"},
            {"confirmed_after":null,"core_id":"ap3:0xe000e000","error":{"code":"native_tool_failed","details":{"msg":"Can't detach process."},"message":"Can't detach process."},"observed_before":"waiting-for-boot","requested_after":"halt"}
        ],"instruction_trace_error":null,"native_error":{"code":"cleanup_incomplete","message":"Child exited with exit code: 1"},
        "requested_after":"halt","simulator_terminated":null
    }}})).await;
    let report = crate::toolkit::cleanup_report(crate::process::ProcessExit {
        cleanup: request.await.unwrap(), processes_released: true, forced: false, exit_code: Some(0), stderr_tail: String::new(),
    }, &setup);
    assert!(!report.confirmed && report.processes_released && !report.forced);
    assert!(report.message.contains("CM4 was waiting for boot before disconnect. Requested halt could not be confirmed. Can't detach process."));
    assert!(report.message.contains("CM7 confirmed halt.") && report.message.contains("Child exited with exit code: 1"));
    assert!(report.message.contains("Debugger processes were released."));
    assert!(!report.message.contains("Some(") && !report.message.contains("native_tool_failed"));
}

#[tokio::test]
async fn recorded_reset_refusal_reports_retained_session_and_core_state() {
    let mut worker = worker().await;
    let reason = "No reset was issued: Configure every core in the target reset scope before requesting reset.";
    let error = Error { code: "reset_refused".into(), message: reason.into(), outcome: Outcome::Rejected,
        remote: Some(Box::new(p::Error::new("reset_refused", reason).detail(json!({
            "cause":{"issued":false,"state":"failed"}, "session_retained":true,
            "session":{"state":"active","cores":[{"core_id":"ap0","state":"halted"},{"core_id":"unmapped","state":"waiting-for-boot"}]}
        })))) };
    let message = worker.finish_open(Err(error), SessionMode::Start).unwrap_err();
    assert_eq!(message, format!("{reason} Toolkit retained the debug session. control reported halted. unmapped reported waiting for boot."));
}

#[tokio::test]
async fn unknown_cleanup_error_keeps_process_uncertainty_and_bounds_backend_text() {
    let setup = worker().await.state.setup;
    let error = Error { code: "transport".into(), message: format!("Probe unavailable {}", "界".repeat(3000)),
        outcome: Outcome::Unknown, remote: None };
    let report = crate::toolkit::cleanup_report(crate::process::ProcessExit {
        cleanup: Err(error), processes_released: false, forced: true, exit_code: None, stderr_tail: String::new(),
    }, &setup);
    assert!(!report.confirmed && !report.processes_released && report.forced);
    assert!(report.message.contains("process release could not be confirmed") && report.message.contains("Forced shutdown"));
    assert!(report.message.contains("no exit code") && report.message.contains("Probe unavailable"));
    assert!(report.message.len() <= 2048 && report.message.ends_with('…'));
}
