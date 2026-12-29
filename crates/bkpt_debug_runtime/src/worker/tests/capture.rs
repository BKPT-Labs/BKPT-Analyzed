// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{CaptureMode, CounterName, LiveWatches, TraceChannels, TraceSettings};

fn status(id: &str, kind: &str, state: &str) -> Value {
    json!({"activity_id":id,"session_id":"session","core_id":"ap0","kind":kind,"state":state,
        "samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0,"cleanup_error":null})
}
fn clocks() -> TraceSettings { TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 } }

async fn occupy_reply_slots(connection: &Connection, peer: &mut Peer) -> Vec<(Value, tokio::task::JoinHandle<()>)> {
    let mut requests = Vec::new();
    for _ in 0..Options::default().max_in_flight {
        let client = connection.client.clone();
        let reply = tokio::spawn(async move {
            client.call::<op::SimulatorProviders>(a::Empty {}, CallOptions::default()).await.unwrap();
        });
        requests.push((peer.request().await, reply));
    }
    requests
}

async fn release_reply_slots(peer: &mut Peer, requests: Vec<(Value, tokio::task::JoinHandle<()>)>) {
    for (request, reply) in requests {
        peer.send(json!({"id":request["id"],"ok":true,"result":{"providers":[]}})).await;
        reply.await.unwrap();
    }
}

#[tokio::test]
async fn recorder_feed_waits_for_an_in_flight_action_and_can_be_disarmed() {
    verify_recorder_feed(crate::DebugActor::Human).await;
}

#[tokio::test]
async fn recorder_feed_follows_halts_under_agent_control() {
    verify_recorder_feed(crate::DebugActor::Agent("agent".into())).await;
}

async fn verify_recorder_feed(driver: crate::DebugActor) {
    let mut worker = worker().await;
    worker.state.view.control.establish(driver);
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.state.view.busy = Some("Continuing cores".into());
    let start = |role: &str| {
        let (sink, events) = std::sync::mpsc::channel();
        (Command::RecorderStart {
            role: role.into(), symbol: "_VA_RAMBUF".into(), skip_backlog: false,
            halt_only: false, metadata_checkpoints: true, image_id: Some("app".into()),
            owner: role.into(), sink,
        }, events)
    };
    let (first, events) = start("worker");
    let (second, cancelled) = start("control");
    worker.command(first).await.unwrap();
    worker.command(second).await.unwrap();
    worker.pump_deferred_recorder_starts().await;
    worker.command(Command::RecorderStop("control".into())).await.unwrap();
    assert!(matches!(cancelled.try_recv(), Ok(crate::RecorderEvent::Ended)));
    assert!(events.try_recv().is_err());
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());

    peer.core(1, "ap3", "waiting-for-boot", 8).await;
    event(&mut worker, &mut connection).await;
    worker.state.view.busy = None;
    worker.pump_deferred_recorder_starts().await;
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());

    peer.core(2, "ap3", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    let acknowledge = async {
        let request = peer.request().await;
        assert_eq!(request["op"], "recorder.start");
        assert_eq!(request["scope"]["core_id"], "ap3");
        let mut reply = status("worker-rec", "recorder", "running");
        reply["core_id"] = json!("ap3");
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":request["scope"],
            "state_revision":9,"stop_id":4,"result":reply})).await;
    };
    tokio::join!(worker.pump_deferred_recorder_starts(), acknowledge);
    let event = events.try_recv().unwrap();
    assert!(matches!(&event, crate::RecorderEvent::Status(s) if s.state == "running"), "{event:?}");
    worker.pump_deferred_recorder_starts().await;
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn disconnect_retries_stop_after_the_view_retry_deadline() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let now = tokio::time::Instant::now();
    let (sink, receiver) = std::sync::mpsc::channel();
    worker.state.recorders.insert("first".into(), crate::state::RecorderLink {
        role: "control".into(), owner: "owner".into(), sink, delivered: 0,
        stop_retry: Some(crate::state::StopRetry { next: now, deadline: now }),
    });
    let occupied = occupy_reply_slots(&connection, &mut peer).await;
    let engine = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        release_reply_slots(&mut peer, occupied).await;
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.stop");
        assert_eq!(request["args"]["activity_id"], "first");
        peer.send(json!({"id":request["id"],"ok":false,
            "error":{"code":"test_refusal","message":"engine received the stop"}})).await;
    };
    tokio::join!(worker.finish_recorder_before_close(), engine);
    assert!(matches!(receiver.try_recv(), Ok(crate::RecorderEvent::Status(status))
        if status.error.as_deref().is_some_and(|error| error.contains("engine received the stop"))));
    connection.close().await;
}

#[tokio::test]
async fn recorder_stop_survives_a_full_reply_queue_and_closed_feed() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    for (id, role) in [("first", "control"), ("second", "worker")] {
        let (sink, _closed_feed) = std::sync::mpsc::channel();
        worker.state.recorders.insert(id.into(), crate::state::RecorderLink {
            role: role.into(), owner: role.into(), sink, delivered: 0, stop_retry: None,
        });
    }
    let requests = occupy_reply_slots(&connection, &mut peer).await;
    worker.command(Command::RecorderStop("control".into())).await.unwrap();
    let retry = tokio::time::timeout(Duration::from_secs(1), worker.next_recorder_stop())
        .await.unwrap();
    assert_eq!(retry, "first");
    assert!(worker.state.recorders["second"].stop_retry.is_none());

    worker.state.recorders.get_mut("first").unwrap().stop_retry.as_mut().unwrap().deadline =
        tokio::time::Instant::now();
    worker.recorder_stop(retry.clone()).await.unwrap();
    assert!(worker.state.view.recorders[&"control".into()].error.as_deref()
        .is_some_and(|error| error.contains("Disconnect")));
    assert!(worker.state.recorders["first"].stop_retry.is_none());
    assert!(worker.state.recorders.contains_key("second"));

    release_reply_slots(&mut peer, requests).await;
    let stopped = status("first", "recorder", "stopped");
    let acknowledge = async {
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.stop");
        assert_eq!(request["args"]["activity_id"], "first");
        peer.send(json!({"id":request["id"],"ok":true,"result":stopped})).await;
    };
    let (sent, ()) = tokio::join!(worker.recorder_stop(retry), acknowledge);
    sent.unwrap();
    assert!(worker.state.recorders.contains_key("first"));
    peer.send(json!({"type":"event","event":"activity_state","seq":"1",
        "session_id":"session","result":stopped})).await;
    event(&mut worker, &mut connection).await;
    assert!(!worker.state.recorders.contains_key("first"));
    assert!(worker.state.recorders.contains_key("second"));
    connection.close().await;
}

#[tokio::test]
async fn failed_stop_retains_only_matching_authoritative_receipts() {
    for kind in ["hardware_trace", "pc_profile"] {
        for mismatch in ["none", "missing", "malformed", "capture", "session", "core", "kind", "revision", "artifact", "image-set"] {
            let mut worker = worker().await;
            let role: m::config::CoreRole = "control".into();
            let (connection, mut peer) = transport(None).await;
            worker.test_client = Some(connection.client.clone());
            let mut old = crate::capture_health::tests::activity("capture", "running");
            old.kind = kind.into();
            if kind == "pc_profile" { old.trace = None; }
            if let Some(trace) = old.trace.as_mut() { trace.native_dropped = 3; }
            worker.state.view.live_watches.insert(role.clone(), LiveWatches {
                context:Some(worker.symbol_context(&role).unwrap()),
                hardware:(kind == "hardware_trace").then(|| old.clone()),
                profile:(kind == "pc_profile").then(|| old.clone()), ..Default::default()
            });
            worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
                channels:TraceChannels { mode:CaptureMode::Off, ..Default::default() }, watches:vec![] }).await.unwrap();
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.stop");
            let mut receipt = old.clone();
            receipt.state = "stopped".into();
            receipt.cleanup_error = Some(serde_json::from_value(json!({"code":"native_tool_failed", "message":"Receiver restore failed"})).unwrap());
            if let Some(trace) = receipt.trace.as_mut() {
                trace.finalized = true;
                trace.native_dropped = 7;
                trace.decoder_health.as_mut().unwrap().clipped = 1;
            }
            match mismatch {
                "capture" => receipt.activity_id = "foreign".into(),
                "session" => receipt.session_id = "foreign".into(),
                "core" => receipt.core_id = "ap3".into(),
                "kind" => receipt.kind = "foreign".into(),
                "revision" | "artifact" | "image-set" => {
                    let trace = receipt.trace.get_or_insert_with(|| crate::capture_health::tests::activity("capture", "running").trace.unwrap());
                    match mismatch {
                        "revision" => trace.source_revision += 1,
                        "artifact" => { trace.image_identities.insert("app".into(), "foreign".into()); },
                        _ => trace.image_set.primary_image = "boot".into(),
                    }
                },
                _ => {},
            }
            let details = match mismatch {
                "missing" => Value::Null,
                "malformed" => json!({"activity_id":"capture"}),
                _ => serde_json::to_value(receipt).unwrap(),
            };
            peer.send(json!({"id":request["id"],"ok":false,"error":{
                "code":"cleanup_incomplete","message":"Activity release was not confirmed","details":details}})).await;
            finish(&mut worker).await;
            let health = worker.state.view.capture_health.records().next().unwrap();
            assert_eq!(health.final_status_known, mismatch == "none", "{kind}/{mismatch}");
            assert_eq!(health.native_dropped, if kind == "pc_profile" {0} else if mismatch == "none" {7} else {3});
            assert!(health.cleanup_error.is_some());
            let watch = &worker.state.view.live_watches[&role];
            assert!(watch.cleanup_uncertain && !watch.pending);
            assert!(watch.error.as_ref().unwrap().contains(if mismatch == "none" {
                "Receiver restore failed"
            } else { "Activity release was not confirmed" }));
            worker.close().await;
            let health = worker.state.view.capture_health.records().next().unwrap();
            assert!(health.terminal);
            assert_eq!(health.final_status_known, mismatch == "none");
            connection.close().await;
        }
    }
}

#[tokio::test]
async fn lost_stop_reply_retains_loss_and_unknown_final_with_cleanup_failure() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut old = crate::capture_health::tests::activity("capture", "running");
    old.trace.as_mut().unwrap().native_dropped = 3;
    worker.state.view.live_watches.insert(role.clone(), LiveWatches {
        context:Some(worker.symbol_context(&role).unwrap()), hardware:Some(old), ..Default::default()
    });
    worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
        channels:TraceChannels { mode:CaptureMode::Off, ..Default::default() }, watches:vec![] }).await.unwrap();
    assert_eq!(peer.request().await["op"], "activity.stop");
    drop(peer);
    finish(&mut worker).await;
    let watch = &worker.state.view.live_watches[&role];
    assert!(watch.cleanup_uncertain && !watch.pending);
    let health = worker.state.view.capture_health.records().next().unwrap();
    assert_eq!(health.native_dropped, 3);
    assert!(!health.final_status_known && !health.finalized);
    assert!(health.cleanup_error.is_some());
    worker.close().await;
    let health = worker.state.view.capture_health.records().next().unwrap();
    assert!(health.terminal && !health.final_status_known);
    connection.close().await;
}

#[tokio::test]
async fn disconnect_rescan_reconnect_preserves_rows_when_wire_ids_repeat() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    worker.state.setup.local.hardware.serial = "fixture".into();
    worker.state.setup.local.hardware.probe_kind = "stlink".into();
    let context = worker.symbol_context(&role).unwrap();
    let mut old = crate::capture_health::tests::activity("capture", "running");
    old.trace.as_mut().unwrap().native_dropped = 3;
    worker.state.retain_capture_status(1, &old, Some(&context));
    let old_incarnation = worker.state.model.connection().unwrap().incarnation();
    let old_scope = crate::EventScope { session:Some("session".into()), incarnation:Some(old_incarnation),
        core:Some("control".into()), endpoint:Some("ap0".into()), capture:Some("capture".into()), source_revision:Some(2), ..Default::default() };
    worker.state.view.events.push(crate::JournalEvent::new(crate::EventKind::Itm, "ITM", "old row", old_scope.clone()));
    worker.close().await;
    worker.state.new_transport(worker.state.capabilities.clone().unwrap());
    let mut scan = crate::discovery::scan_fixture();
    scan.attach_candidates[0].core_id = "ap0".into();
    let mut second = scan.attach_candidates[0].clone();
    second.core_id = "ap3".into();
    scan.attach_candidates.push(second);
    worker.apply_scan(scan).unwrap();
    worker.state.status(fixture::status(0)).unwrap();
    let context = worker.symbol_context(&role).unwrap();
    let new_incarnation = worker.state.model.connection().unwrap().incarnation();
    assert!(new_incarnation > old_incarnation);
    let new = crate::capture_health::tests::activity("capture", "running");
    worker.state.retain_capture_status(1, &new, Some(&context));
    let new_scope = crate::EventScope { incarnation:Some(new_incarnation), ..old_scope.clone() };
    worker.state.view.events.push(crate::JournalEvent::new(crate::EventKind::Itm, "ITM", "new row", new_scope.clone()));
    let old = worker.state.view.capture_health.get(&old_scope).unwrap();
    assert!(old.terminal && !old.final_status_known);
    assert_eq!(old.native_dropped, 3);
    let new = worker.state.view.capture_health.get(&new_scope).unwrap();
    assert!(!new.terminal && !new.has_loss());
    assert!(worker.state.view.events.rows().any(|row| row.scope == old_scope));
    assert!(worker.state.view.events.rows().any(|row| row.scope == new_scope));
}

#[tokio::test]
async fn off_retains_final_stop_only_loss_and_separate_cleanup_error() {
    for cleanup_failed in [false, true] {
        let mut worker = worker().await;
        let role: m::config::CoreRole = "control".into();
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.state.view.live_watches.insert(role.clone(), LiveWatches {
            context:Some(worker.symbol_context(&role).unwrap()),
            hardware:Some(crate::capture_health::tests::activity("capture", "running")),
            ..Default::default()
        });
        worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
            channels:TraceChannels { mode:CaptureMode::Off, ..Default::default() }, watches:vec![] }).await.unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.stop");
        let mut final_status = crate::capture_health::tests::activity("capture", "stopped");
        let trace = final_status.trace.as_mut().unwrap();
        trace.native_dropped = 7;
        trace.decoder_health.as_mut().unwrap().clipped = 1;
        trace.decoder_health.as_mut().unwrap().corrupt_bytes = 4;
        if cleanup_failed {
            final_status.cleanup_error = Some(serde_json::from_value(json!({"code":"native_tool_failed", "message":"Receiver restore failed"})).unwrap());
        }
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":final_status})).await;
        finish(&mut worker).await;
        let health = worker.state.view.capture_health.records().next().unwrap();
        assert!(health.final_status_known && health.terminal && health.finalized && health.has_loss());
        assert_eq!(health.native_dropped, 7);
        assert_eq!(health.decoder_health.as_ref().unwrap().clipped, 1);
        assert!(health.acquisition_error.is_none());
        assert_eq!(health.cleanup_error.is_some(), cleanup_failed);
        let watch = &worker.state.view.live_watches[&role];
        assert_eq!(watch.hardware.is_some(), cleanup_failed);
        assert_eq!(watch.cleanup_uncertain, cleanup_failed);
        assert!(!watch.pending);
        connection.close().await;
    }
}

#[tokio::test]
async fn late_previous_transport_stop_cannot_relabel_reused_capture_ids() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let mut old = crate::capture_health::tests::activity("capture", "running");
    old.trace.as_mut().unwrap().native_dropped = 3;
    worker.state.view.live_watches.insert(role.clone(), LiveWatches {
        context:Some(worker.symbol_context(&role).unwrap()), hardware:Some(old), ..Default::default()
    });
    worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
        channels:TraceChannels { mode:CaptureMode::Off, ..Default::default() }, watches:vec![] }).await.unwrap();
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.stop");
    let old_incarnation = worker.state.model.connection().unwrap().incarnation();
    worker.state.begin_capture_transport();
    worker.state.status(fixture::status(0)).unwrap();
    let context = worker.symbol_context(&role).unwrap();
    let new = crate::capture_health::tests::activity("capture", "running");
    worker.state.retain_capture_status(1, &new, Some(&context));
    worker.state.view.live_watches.insert(role.clone(), LiveWatches {
        context:Some(context), hardware:Some(new), ..Default::default()
    });
    let mut stale = crate::capture_health::tests::activity("capture", "stopped");
    stale.trace.as_mut().unwrap().native_dropped = 99;
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stale})).await;
    finish(&mut worker).await;
    assert_eq!(worker.state.view.live_watches[&role].hardware.as_ref().unwrap().state, "running");
    let records: Vec<_> = worker.state.view.capture_health.records().collect();
    assert_eq!(records.len(), 2);
    let old = records.iter().find(|record| record.key.incarnation == old_incarnation).unwrap();
    let new = records.iter().find(|record| record.key.incarnation != old_incarnation).unwrap();
    assert_eq!(old.native_dropped, 3);
    assert!(old.terminal && !old.final_status_known);
    assert_eq!(new.native_dropped, 0);
    assert!(!new.terminal);
    connection.close().await;
}
async fn started(peer: &mut Peer, request: &Value, id: &str, kind: &str) {
    let activity = status(id, kind, "running");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":activity})).await;
    let read = peer.request().await;
    assert_eq!(read["op"], "activity.read");
    assert_eq!(read["args"]["activity_id"], id);
    peer.send(json!({"id":read["id"],"ok":true,"session_id":"session","result":{"activity":activity,"samples":[],"oldest_sequence":0,"lost_before_cursor":0}})).await;
}

#[tokio::test]
async fn capture_modes_switch_exclusive_sources_and_pass_user_settings() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let role: m::config::CoreRole = "control".into();
    let mut previous: Option<(&str, &str)> = None;
    for (mode, id, kind, operation) in [
        (CaptureMode::Probe, "profile", "pc_profile", "profile.start"),
        (CaptureMode::Sampling, "sample", "hardware_trace", "trace.start"),
        (CaptureMode::OnChip, "full", "hardware_trace", "trace.start"),
        (CaptureMode::Off, "", "", ""),
    ] {
        let channels = TraceChannels { mode, pc_sample_cycles:2048, itm_ports:9, exceptions:true,
            counters:vec![CounterName::Cpi, CounterName::Exc], probe_interval_ms:75, probe_burst_ms:3 };
        let channels = if mode == CaptureMode::Off { TraceChannels { pc_sample_cycles:17, probe_burst_ms:99, ..channels } } else { channels };
        worker.command(Command::ConfigureCapture { role:role.clone(), settings:clocks(), channels:channels.clone(), watches:vec![] }).await.unwrap();
        assert!(!worker.state.control_availability(&role, &RunAction::Continue).enabled);
        if let Some((old, old_kind)) = previous {
            let stop = peer.request().await;
            assert_eq!(stop["op"], "activity.stop");
            assert_eq!(stop["args"]["activity_id"], old);
            peer.send(json!({"id":stop["id"],"ok":true,"session_id":"session","result":status(old,old_kind,"stopped")})).await;
        }
        if mode != CaptureMode::Off {
            let request = peer.request().await;
            assert_eq!(request["op"], operation);
            assert_eq!(request["scope"]["core_id"], "ap0");
            assert_eq!(request["expected_state_revision"], 7);
            if mode == CaptureMode::Probe {
                assert_eq!(request["args"]["interval_ms"], 75);
                assert_eq!(request["args"]["burst_ms"], 3);
            } else {
                assert_eq!(request["args"]["pc_sample_cycles"], 2048);
                assert_eq!(request["args"]["itm_enabled"], mode == CaptureMode::OnChip);
                assert_eq!(request["args"]["exceptions"], mode == CaptureMode::OnChip);
                assert_eq!(request["args"]["counters"], if mode == CaptureMode::OnChip { json!(["cpi","exc"]) } else { json!([]) });
            }
            started(&mut peer, &request, id, kind).await;
        }
        finish(&mut worker).await;
        let watch = &worker.state.view.live_watches[&role];
        assert!(watch.error.is_none(), "{:?}", watch.error);
        assert_eq!(watch.channels, channels);
        assert_eq!(watch.profile.is_some(), mode == CaptureMode::Probe);
        assert_eq!(watch.hardware.is_some(), matches!(mode, CaptureMode::OnChip | CaptureMode::Sampling));
        assert!(worker.state.control_availability(&role, &RunAction::Continue).enabled);
        assert!(!worker.state.view.live_watches.contains_key(&"worker".into()));
        previous = (mode != CaptureMode::Off).then_some((id, kind));
    }
    connection.close().await;
}

#[tokio::test]
async fn automatic_sampling_falls_back_with_reason_for_missing_clock_or_clean_refusal() {
    for missing_clock in [true, false] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.command(Command::ConfigureCapture { role:"control".into(), settings:if missing_clock { Default::default() } else { clocks() },
            channels:TraceChannels { mode:CaptureMode::Sampling, probe_interval_ms:200, ..Default::default() }, watches:vec![] }).await.unwrap();
        if !missing_clock {
            let trace = peer.request().await;
            assert_eq!(trace["op"], "trace.start");
            assert_eq!(trace["args"]["pc_sample_cycles"], 16384);
            peer.send(json!({"id":trace["id"],"ok":false,"error":{"code":"trace_refused","message":"No verified SWO access route"}})).await;
        }
        let profile = peer.request().await;
        assert_eq!(profile["op"], "profile.start");
        assert_eq!(profile["args"]["interval_ms"], 200);
        started(&mut peer, &profile, "profile", "pc_profile").await;
        finish(&mut worker).await;
        let watch = &worker.state.view.live_watches[&"control".into()];
        assert!(watch.error.is_none());
        assert!(watch.profile.is_some());
        assert!(watch.hardware.is_none());
        assert_eq!(watch.channels.mode, CaptureMode::Sampling);
        assert!(watch.capture_reason.as_ref().unwrap().contains(if missing_clock { "core clock" } else { "No verified SWO access route" }));
        connection.close().await;
    }
}

#[tokio::test]
async fn uncertain_trace_cleanup_blocks_probe_fallback_and_another_start() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let command = || Command::ConfigureCapture { role:"control".into(), settings:clocks(),
        channels:TraceChannels { mode:CaptureMode::Sampling, ..Default::default() }, watches:vec![] };
    worker.command(command()).await.unwrap();
    let request = peer.request().await;
    let mut failed = status("trace-failed", "hardware_trace", "failed");
    failed["cleanup_error"] = json!({"code":"cleanup_incomplete","message":"DWT cleanup unconfirmed"});
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"native_error","message":"Start failed","details":{"activity":failed}}})).await;
    finish(&mut worker).await;
    let watch = &worker.state.view.live_watches[&"control".into()];
    assert!(watch.cleanup_uncertain);
    assert_eq!(watch.hardware.as_ref().unwrap().activity_id, "trace-failed");
    assert!(watch.profile.is_none());
    assert!(worker.command(command()).await.unwrap_err().contains("Disconnect"));
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn a_running_core_takes_a_new_capture_only_when_toolkit_needs_no_halt() {
    for (without_halt, starts) in [(&["hardware_trace", "swo_itm", "pc_sampling"][..], true), (&["hardware_trace", "pc_sampling"][..], false), (&[][..], false)] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let mut running = fixture::status(0);
        running.result.cores = ["ap0", "ap3"].map(|core| serde_json::from_value(fixture::core(core, true)).unwrap()).into();
        worker.state.status(running).unwrap();
        // The other core is the one that can do it all. That must not count for this one.
        let features = |names: &[&str]| names.iter().map(|name| (name.to_string(), json!({"state":"supported","code":"available","reason":"",
            "evidence":"native_scan","operations":["trace.start"],"while_running":true}))).collect::<serde_json::Map<_, _>>();
        worker.state.view.target_capabilities = Some(serde_json::from_value(json!({"target":{},"cores":[
            {"core_id":"ap3","features":features(&["hardware_trace", "swo_itm", "pc_sampling"])},
            {"core_id":"ap0","features":features(without_halt)}]})).unwrap());
        let asked = worker.command(Command::ConfigureCapture { role:"control".into(), settings:clocks(),
            channels:TraceChannels { mode:CaptureMode::Probe, pc_sample_cycles:1024, ..Default::default() }, watches:vec![] }).await;
        if starts {
            asked.unwrap();
            let request = peer.request().await;
            assert_eq!(request["scope"]["core_id"], "ap0");
        } else {
            assert!(asked.unwrap_err().contains("Pause this core"));
            assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        }
        connection.close().await;
    }
}

#[tokio::test]
async fn profile_stop_cleanup_failure_keeps_owner_and_blocks_trace_start() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    worker.state.view.live_watches.insert(role.clone(), LiveWatches {
        context:Some(worker.symbol_context(&role).unwrap()),
        profile:Some(serde_json::from_value(status("profile", "pc_profile", "running")).unwrap()),
        channels:TraceChannels { mode:CaptureMode::Probe, ..Default::default() }, ..Default::default()
    });
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.command(Command::ConfigureCapture { role:role.clone(), settings:clocks(),
        channels:TraceChannels { pc_sample_cycles:1024, ..Default::default() }, watches:vec![] }).await.unwrap();
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.stop");
    let mut failed = status("profile", "pc_profile", "stopped");
    failed["cleanup_error"] = json!({"code":"cleanup_incomplete","message":"Release unconfirmed"});
    peer.send(json!({"id":request["id"],"ok":true,"result":failed})).await;
    finish(&mut worker).await;
    let watch = &worker.state.view.live_watches[&role];
    assert!(watch.cleanup_uncertain);
    assert!(watch.hardware.is_none());
    assert_eq!(watch.profile.as_ref().unwrap().state, "stopped");
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn terminal_capture_event_before_start_completion_is_not_overwritten() {
    for (mode, kind) in [(CaptureMode::Probe, "pc_profile"), (CaptureMode::OnChip, "hardware_trace")] {
        let mut worker = worker().await;
        let (mut connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.command(Command::ConfigureCapture { role:"control".into(), settings:clocks(),
            channels:TraceChannels { mode, pc_sample_cycles:1024, ..Default::default() }, watches:vec![] }).await.unwrap();
        let request = peer.request().await;
        started(&mut peer, &request, "capture", kind).await;
        let mut failed = status("capture", kind, "failed");
        failed["error"] = json!({"code":"native_error","message":"Capture failed after starting"});
        peer.send(json!({"type":"event","event":"activity_state","seq":"1","session_id":"session","result":failed})).await;
        event(&mut worker, &mut connection).await;
        finish(&mut worker).await;
        let watch = &worker.state.view.live_watches[&"control".into()];
        let activity = if mode == CaptureMode::Probe { watch.profile.as_ref() } else { watch.hardware.as_ref() };
        assert_eq!(activity.unwrap().state, "failed");
        assert!(watch.capture_error.as_ref().unwrap().contains("Capture failed"));
        assert!(watch.error.is_none(), "A failed capture is not a memory-watch failure");
        worker.close().await;
        let watch = &worker.state.view.live_watches[&"control".into()];
        assert!(watch.profile.is_none() && watch.hardware.is_none());
        connection.close().await;
    }
}

#[tokio::test]
async fn structured_capture_refusal_survives_start_and_status_delivery_without_ending_session() {
    let reason = "the cycle event counter shares the POSTCNT timer with PC sampling; turn PC sampling off to use it";
    let refusal = json!({"code":"capability_unavailable",
        "message":"Native hardware did not apply every requested exception, counter or PC sampling source",
        "details":{"refused":[{"feature":"dwt.counters.cyc","reason":reason}],"vendor":[{"value":"hidden raw metadata"}]}});
    for (delivery, running) in ["reply", "early_status", "late_status"].into_iter()
        .flat_map(|delivery| [false, true].map(move |running| (delivery, running))) {
        let mut worker = worker().await;
        let role: m::config::CoreRole = "control".into();
        let (mut connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.command(Command::ConfigureCapture { role:role.clone(), settings:clocks(),
            channels:TraceChannels { pc_sample_cycles:16384, counters:vec![CounterName::Cyc], ..Default::default() },
            watches:vec![] }).await.unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "trace.start");
        let mut failed = status("capture", "hardware_trace", "failed");
        failed["error"] = refusal.clone();
        if delivery == "reply" {
            peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"capability_unavailable",
                "message":"Capture start refused","details":{"activity":failed}}})).await;
        } else {
            started(&mut peer, &request, "capture", "hardware_trace").await;
            if delivery == "late_status" { finish(&mut worker).await; }
            peer.send(json!({"type":"event","event":"activity_state","seq":"1","session_id":"session","result":failed})).await;
            event(&mut worker, &mut connection).await;
        }
        if delivery != "late_status" { finish(&mut worker).await; }
        let watch = &worker.state.view.live_watches[&role];
        let message = watch.capture_error.as_ref().unwrap();
        assert!(watch.error.is_none(), "{delivery}: a refused capture is not a memory-watch failure");
        assert!(message.contains(&format!("dwt.counters.cyc: {reason}")), "{delivery}: {message}");
        assert!(!message.contains("hidden raw metadata"));
        assert_eq!(watch.hardware.as_ref().unwrap().state, "failed");
        assert!(!watch.cleanup_uncertain && !watch.pending);
        assert_eq!(worker.state.view.phase, Phase::Attached);
        assert!(worker.state.view.error.is_none() && !worker.state.view.needs_refresh);
        assert!(worker.state.model.connection().unwrap().synchronized());
        assert!(worker.state.control_availability(&role, &RunAction::Continue).enabled);
        let mut sequence = u64::from(delivery != "reply");
        if running {
            sequence += 1;
            peer.core(sequence, "ap0", "running", 8).await;
            event(&mut worker, &mut connection).await;
        }
        worker.state.view.resources.insert(role.clone(), resource_snapshot(&worker, &role));
        worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
            channels:TraceChannels { mode:CaptureMode::Off, ..Default::default() }, watches:vec![] }).await.unwrap();
        assert!(worker.tasks.is_empty(), "A finished activity needs no stop request or pause");
        let watch = &worker.state.view.live_watches[&role];
        assert!(watch.hardware.is_none() && watch.profile.is_none());
        assert_eq!((watch.hardware_status_order, watch.profile_status_order, watch.hardware_sequence), (0, 0, 0));
        assert!(watch.hardware_bindings.is_empty());
        assert!(watch.error.is_none() && watch.capture_error.is_none() && watch.request_error.is_none());
        assert_eq!(watch.channels.mode, CaptureMode::Off);
        assert!(!worker.state.view.resources.contains_key(&role));
        assert_eq!(worker.state.model.connection().unwrap().cores()[&role].state,
            if running { m::RunState::Running } else { m::RunState::Halted });
        let mut late = status("capture", "hardware_trace", "failed");
        late["error"] = refusal.clone();
        peer.send(json!({"type":"event","event":"activity_state","seq":(sequence + 1).to_string(),
            "session_id":"session","result":late})).await;
        event(&mut worker, &mut connection).await;
        let watch = &worker.state.view.live_watches[&role];
        assert!(watch.hardware.is_none() && watch.error.is_none() && watch.capture_error.is_none(),
            "Off must not revive a finished activity from a late status");
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        connection.close().await;
    }
}

#[tokio::test]
async fn probe_sampling_rejects_running_core_and_missing_operation_without_mutation() {
    for running in [true, false] {
        let mut worker = worker().await;
        let (mut connection, mut peer) = transport((!running).then_some("profile.start")).await;
        worker.state.capabilities = Some(connection.client.capabilities().clone());
        worker.test_client = Some(connection.client.clone());
        if running { peer.core(1, "ap0", "running", 8).await; event(&mut worker, &mut connection).await; }
        let error = worker.command(Command::ConfigureCapture { role:"control".into(), settings:Default::default(),
            channels:TraceChannels { mode:CaptureMode::Probe, ..Default::default() }, watches:vec![] }).await.unwrap_err();
        assert!(error.contains(if running { "Pause this core" } else { "profile.start" }), "{error}");
        assert!(worker.tasks.is_empty());
        assert!(worker.state.view.trace_channels.is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        connection.close().await;
    }
}

#[tokio::test]
async fn profile_start_and_stop_preserve_independent_poll_owner_and_series() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    let context = worker.symbol_context(&role).unwrap();
    let intent = crate::SymbolWatch { peripheral:None, rtos:None, image:"app".into(), name:"counter".into(), elf:"app.elf".into(),
        scalar:None, interval_ms:100, event_interval_ms:50, enabled:true, source:crate::WatchSource::Poll, graph:true };
    let mut series = crate::TraceSeries::default(); series.push(20, 10.);
    let segment = series.segment;
    worker.state.view.live_watches.insert(role.clone(), LiveWatches { context:Some(context.clone()),
        activity:Some(serde_json::from_value(status("poll", "live_memory", "running")).unwrap()),
        rows:vec![crate::WatchRow { intent:intent.clone(), value:None, hardware_value:None, series }], ..Default::default() });
    let (connection, mut peer) = transport(None).await;
    for mode in [CaptureMode::Probe, CaptureMode::Off] {
        let previous = worker.state.view.live_watches[&role].clone();
        let client = connection.client.clone(); let context = context.clone(); let intent = intent.clone();
        let options = worker.scoped(&role).unwrap();
        let task = tokio::spawn(async move { watches::replace(client, vec![intent], previous, options, &context,
            watches::CaptureRequest { settings:TraceSettings::default(), channels:TraceChannels { mode, ..Default::default() }, hardware_changed:true }).await });
        let request = peer.request().await;
        if mode == CaptureMode::Probe {
            assert_eq!(request["op"], "profile.start");
            started(&mut peer, &request, "profile", "pc_profile").await;
        } else {
            assert_eq!(request["op"], "activity.stop");
            assert_eq!(request["args"]["activity_id"], "profile");
            peer.send(json!({"id":request["id"],"ok":true,"result":status("profile", "pc_profile", "stopped")})).await;
        }
        let result = task.await.unwrap();
        worker.finish_watches(role.clone(), worker.symbol_context(&role).unwrap(), result);
        let watch = &worker.state.view.live_watches[&role];
        assert_eq!(watch.activity.as_ref().unwrap().activity_id, "poll");
        assert_eq!(watch.rows[0].series.total, 1);
        assert_eq!(watch.rows[0].series.segment, segment);
        assert!(watch.error.is_none());
        assert_eq!(watch.profile.is_some(), mode == CaptureMode::Probe);
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    }
    connection.close().await;
}

fn poll_intent(path: std::path::PathBuf) -> crate::SymbolWatch {
    crate::SymbolWatch { peripheral:None, rtos:None, image:"app".into(), name:"counter".into(), elf:path,
        scalar:None, interval_ms:100, event_interval_ms:50, enabled:true, source:crate::WatchSource::Poll, graph:true }
}

fn resource_snapshot(worker: &Worker, role: &m::config::CoreRole) -> crate::ResourceSnapshot {
    crate::ResourceSnapshot {
        context:worker.symbol_context(role).unwrap(),
        state_revision:worker.state.model.connection().unwrap().cores()[role].state_revision,
        breakpoint_revision:worker.state.view.breakpoint_revisions.get(role).copied().unwrap_or(0),
        pending:false, error:None,
        resources:Some(serde_json::from_value(json!({"schema":1,"generation":1,
            "fpb":{"revision":1,"total":6,"used":0,"free":6,"slots":[]},
            "dwt":{"total":4,"used":1,"free":3,"halt_used":0,"trace_used":1,"trace_addressable":4,
                "slots":[{"slot":0,"owner":"capture","purpose":"trace","access":"write",
                    "address":"0x20000000","size":4,"priority":50,"lifetime":"session"}]}})).unwrap()),
    }
}

#[tokio::test]
async fn off_stops_accepted_capture_without_metadata_or_poll_replacement() {
    for capture_kind in [None, Some("pc_profile"), Some("hardware_trace")] {
        for (peripheral, source_changed) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut worker = worker().await;
            let role: m::config::CoreRole = "control".into();
            let missing = std::env::temp_dir().join(format!("bkpt-stop-missing-{}", std::process::id())).join("missing.elf");
            assert!(!missing.exists());
            let mut intent = poll_intent(missing);
            if peripheral {
                intent.image = "SVD".into();
                intent.name = "GPIO.IDR".into();
                intent.peripheral = Some(crate::PeripheralWatch { svd_identity:"content-1".into(), peripheral:"GPIO".into(),
                    register:"IDR".into(), address:0x4000_0000, size_bits:32, access:"read-only".into(),
                    read_safe:true, allow_watchpoint_reads:false });
            }
            let mut series = crate::TraceSeries::default();
            series.push(20, 10.);
            let segment = series.segment;
            let capture = capture_kind.map(|kind| serde_json::from_value(status("capture", kind, "running")).unwrap());
            let accepted_context = worker.symbol_context(&role).unwrap();
            worker.state.view.live_watches.insert(role.clone(), LiveWatches {
                context:Some(accepted_context.clone()),
                activity:Some(serde_json::from_value(status("poll", "live_memory", "running")).unwrap()),
                profile:capture.clone().filter(|_| capture_kind == Some("pc_profile")),
                hardware:capture.filter(|_| capture_kind == Some("hardware_trace")),
                rows:vec![crate::WatchRow { intent:intent.clone(), value:None, hardware_value:None, series }],
                last_sequence:20, ..Default::default()
            });
            if source_changed {
                let mut refreshed = fixture::status(0);
                refreshed.result.cores[0].source_revision += 1;
                worker.state.status(refreshed).unwrap();
                assert!(!accepted_context.current(worker.state.model.connection()));
                if capture_kind.is_some() {
                    let resources = resource_snapshot(&worker, &role);
                    assert!(resources.current(worker.state.model.connection(), resources.breakpoint_revision));
                    worker.state.view.resources.insert(role.clone(), resources);
                }
            }
            let (connection, mut peer) = transport(Some("watch.start")).await;
            worker.state.capabilities = Some(connection.client.capabilities().clone());
            worker.test_client = Some(connection.client.clone());
            let mut unaccepted = intent.clone();
            unaccepted.name.clear();
            let channels = TraceChannels { mode:CaptureMode::Off, pc_sample_cycles:17, probe_burst_ms:99, ..Default::default() };
            worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
                channels:channels.clone(), watches:vec![unaccepted] }).await.unwrap();
            if let Some(kind) = capture_kind {
                assert!(worker.state.view.live_watches[&role].capture_pending);
                let request = peer.request().await;
                assert_eq!(request["op"], "activity.stop");
                assert_eq!(request["args"]["activity_id"], "capture");
                peer.send(json!({"id":request["id"],"ok":true,"result":status("capture",kind,"stopped")})).await;
                finish(&mut worker).await;
            } else {
                assert!(worker.tasks.is_empty());
            }
            let watch = &worker.state.view.live_watches[&role];
            assert_eq!(watch.activity.as_ref().unwrap().activity_id, "poll");
            assert_eq!(watch.rows[0].intent, intent);
            assert_eq!(watch.rows[0].series.total, 1);
            assert_eq!(watch.rows[0].series.segment, segment);
            assert_eq!(watch.last_sequence, 20);
            assert!(watch.profile.is_none() && watch.hardware.is_none());
            assert!(!watch.pending && !watch.capture_pending);
            assert!(watch.request_error.is_none());
            assert_eq!(watch.context.as_ref(), Some(&accepted_context));
            if source_changed && capture_kind.is_some() {
                assert!(watch.error.as_ref().unwrap().contains("Restart the watches"));
                assert!(!worker.state.view.resources.contains_key(&role));
            } else {
                assert!(watch.error.is_none());
            }
            assert_eq!(watch.watch_status(&intent, worker.state.model.connection()),
                if source_changed { "Not started" } else { "Polling" });
            assert_eq!(worker.state.view.trace_channels[&role], channels);
            if source_changed {
                let late = serde_json::from_value(json!({"sequence":21,"session_id":"session","core_id":"ap0",
                    "state_revision":7,"source_revision":3,"elf":"app.elf","core_state":"halted",
                    "provenance":"probe-sampled","clock":"host","host_begin_us":30,"host_end_us":40,
                    "atomic":false,"values":[]})).unwrap();
                let connection = worker.state.model.connection();
                let watch = worker.state.view.live_watches.get_mut(&role).unwrap();
                watch.sample("poll", &late, connection);
                assert_eq!(watch.last_sequence, 20, "Off cannot make an old poller current after an ELF reload");
            }
            assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
            connection.close().await;
        }
    }
}

#[tokio::test]
async fn off_after_image_reload_without_watches_clears_resources_without_restart_error() {
    for kind in ["pc_profile", "hardware_trace"] {
        let mut worker = worker().await;
        let role: m::config::CoreRole = "control".into();
        let capture = Some(serde_json::from_value(status("capture", kind, "running")).unwrap());
        worker.state.view.live_watches.insert(role.clone(), LiveWatches {
            context:Some(worker.symbol_context(&role).unwrap()),
            profile:capture.clone().filter(|_| kind == "pc_profile"),
            hardware:capture.filter(|_| kind == "hardware_trace"), ..Default::default()
        });
        let mut refreshed = fixture::status(0);
        refreshed.result.cores[0].source_revision += 1;
        worker.state.status(refreshed).unwrap();
        worker.state.view.resources.insert(role.clone(), resource_snapshot(&worker, &role));
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
            channels:TraceChannels { mode:CaptureMode::Off, ..Default::default() }, watches:vec![] }).await.unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.stop");
        assert_eq!(request["args"]["activity_id"], "capture");
        peer.send(json!({"id":request["id"],"ok":true,"result":status("capture",kind,"stopped")})).await;
        finish(&mut worker).await;
        let watch = &worker.state.view.live_watches[&role];
        assert!(watch.profile.is_none() && watch.hardware.is_none() && watch.activity.is_none());
        assert!(watch.error.is_none() && watch.request_error.is_none());
        assert!(watch.rows.is_empty());
        assert!(!worker.state.view.resources.contains_key(&role));
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        connection.close().await;
    }
}

#[tokio::test]
async fn off_clears_resolved_capture_refusal_but_preserves_watch_errors_and_uncertain_cleanup() {
    for retained in ["refusal", "rows", "poll", "uncertain"] {
        let mut worker = worker().await;
        let role: m::config::CoreRole = "control".into();
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        if retained == "refusal" {
            worker.command(Command::ConfigureCapture { role:role.clone(), settings:clocks(),
                channels:TraceChannels { pc_sample_cycles:1024, ..Default::default() }, watches:vec![] }).await.unwrap();
            let request = peer.request().await;
            assert_eq!(request["op"], "trace.start");
            peer.send(json!({"id":request["id"],"ok":false,
                "error":{"code":"trace_refused","message":"No verified SWO access route"}})).await;
            finish(&mut worker).await;
            let watch = &worker.state.view.live_watches[&role];
            assert!(watch.capture_error.as_ref().unwrap().contains("No verified SWO access route"));
            assert!(watch.error.is_none());
            assert!(watch.activity.is_none() && watch.hardware.is_none() && watch.profile.is_none());
        } else {
            worker.state.view.live_watches.insert(role.clone(), LiveWatches {
                context:Some(worker.symbol_context(&role).unwrap()),
                activity:(retained == "poll").then(|| serde_json::from_value(status("poll", "live_memory", "failed")).unwrap()),
                rows:if retained == "rows" { vec![crate::WatchRow {
                    intent:poll_intent("missing.elf".into()), value:None, hardware_value:None, series:Default::default()
                }] } else { vec![] },
                error:Some("Accepted watch failure".into()), request_error:Some("Previous failed request".into()),
                cleanup_uncertain:retained == "uncertain", ..Default::default()
            });
        }
        let result = worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
            channels:TraceChannels { mode:CaptureMode::Off, ..Default::default() }, watches:vec![] }).await;
        let watch = &worker.state.view.live_watches[&role];
        if retained == "uncertain" {
            assert!(result.unwrap_err().contains("Disconnect"));
            assert!(watch.cleanup_uncertain);
            assert!(watch.request_error.as_ref().unwrap().contains("Disconnect"));
            assert_ne!(watch.channels.mode, CaptureMode::Off);
        } else {
            result.unwrap();
            assert_eq!(watch.channels.mode, CaptureMode::Off);
            assert!(watch.request_error.is_none());
        }
        if retained == "refusal" {
            assert!(watch.error.is_none() && watch.capture_error.is_none());
            assert!(!watch.cleanup_uncertain);
        } else {
            assert_eq!(watch.error.as_deref(), Some("Accepted watch failure"));
            assert_eq!(watch.activity.is_some(), retained == "poll");
            assert_eq!(watch.rows.len(), usize::from(retained == "rows"));
        }
        assert!(worker.tasks.is_empty());
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        connection.close().await;
    }
}

#[tokio::test]
async fn pending_capture_only_blocks_resume_actions_and_never_pause() {
    for capture_pending in [false, true] {
        let mut worker = worker().await;
        let role: m::config::CoreRole = "control".into();
        worker.state.view.live_watches.insert(role.clone(), LiveWatches { pending:true, capture_pending, ..Default::default() });
        for action in [RunAction::Continue, RunAction::StepOver, RunAction::StepInto, RunAction::StepOut,
            RunAction::StepInstruction, RunAction::RunTo { image:"app".into(), symbol:"main".into() }] {
            assert_eq!(worker.state.control_availability(&role, &action).enabled, !capture_pending);
        }
        assert!(worker.state.control_availability(&"worker".into(), &RunAction::Continue).enabled);
        let (mut connection, mut peer) = transport(None).await;
        peer.core(1, "ap0", "running", 8).await;
        event(&mut worker, &mut connection).await;
        assert!(worker.state.control_availability(&role, &RunAction::Pause).enabled);
        assert!(worker.state.group_roles(GroupAction::Pause).unwrap().contains(&role));
        worker.start_run(connection.client.clone(), role.clone(), RunAction::Pause).unwrap();
        let pause = peer.request().await;
        assert_eq!(pause["op"], "run.pause");
        assert_eq!(pause["scope"]["core_id"], "ap0");
        peer.core(2, "ap0", "halted", 9).await;
        event(&mut worker, &mut connection).await;
        peer.reply(&pause, "ap0", 9).await;
        finish(&mut worker).await;
        worker.state.view.live_watches.get_mut(&role).unwrap().disconnected();
        assert!(!worker.state.view.live_watches[&role].capture_pending);
        connection.close().await;
    }
}

#[tokio::test]
async fn first_poll_while_off_has_no_revision_fence_and_capture_keeps_its_fence() {
    let directory = std::env::temp_dir().join(format!("bkpt-poll-revision-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let elf = directory.join("app.elf");
    std::fs::write(&elf, "fixture").unwrap();
    for mode in [CaptureMode::Off, CaptureMode::Probe] {
        let mut worker = worker().await;
        worker.state.setup.root = directory.clone();
        let role: m::config::CoreRole = "control".into();
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let intent = poll_intent(elf.clone());
        let channels = TraceChannels { mode, ..Default::default() };
        if mode == CaptureMode::Off {
            worker.state.view.trace_channels.insert(role.clone(), channels);
            worker.set_watches(role.clone(), vec![intent]).unwrap();
        } else {
            worker.command(Command::ConfigureCapture { role:role.clone(), settings:Default::default(),
                channels, watches:vec![intent] }).await.unwrap();
            let profile = peer.request().await;
            assert_eq!(profile["op"], "profile.start");
            assert_eq!(profile["expected_state_revision"], 7);
            started(&mut peer, &profile, "profile", "pc_profile").await;
        }
        assert_eq!(worker.state.view.live_watches[&role].capture_pending, mode == CaptureMode::Probe);
        assert_eq!(worker.state.control_availability(&role, &RunAction::Continue).enabled, mode == CaptureMode::Off);
        let poll = peer.request().await;
        assert_eq!(poll["op"], "watch.start");
        assert!(poll.get("expected_state_revision").is_none_or(Value::is_null));
        assert_eq!(poll["scope"]["core_id"], "ap0");
        started(&mut peer, &poll, "poll", "live_memory").await;
        finish(&mut worker).await;
        let watch = &worker.state.view.live_watches[&role];
        assert!(watch.error.is_none());
        assert_eq!(watch.activity.as_ref().unwrap().activity_id, "poll");
        assert!(!watch.capture_pending && !watch.pending);
        connection.close().await;
    }
    std::fs::remove_file(elf).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn off_allows_data_watch_removal_and_disable_but_rejects_new_or_changed_intents() {
    let directory = std::env::temp_dir().join(format!("bkpt-off-watch-edits-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let elf = directory.join("app.elf");
    std::fs::write(&elf, "fixture").unwrap();
    for edit in ["remove", "disable", "add", "change"] {
        let mut worker = worker().await;
        worker.state.setup.root = directory.clone();
        let role: m::config::CoreRole = "control".into();
        let first = crate::SymbolWatch { source:crate::WatchSource::DataWrite, ..poll_intent(elf.clone()) };
        let second = crate::SymbolWatch { name:"other".into(), ..first.clone() };
        let channels = TraceChannels { mode:CaptureMode::Off, ..Default::default() };
        worker.state.view.trace_channels.insert(role.clone(), channels.clone());
        worker.state.view.live_watches.insert(role.clone(), LiveWatches {
            context:Some(worker.symbol_context(&role).unwrap()), channels,
            rows:vec![first.clone(), second.clone()].into_iter().map(|intent| crate::WatchRow {
                intent, value:None, hardware_value:None, series:Default::default() }).collect(), ..Default::default()
        });
        let mut requested = vec![first, second];
        match edit {
            "remove" => { requested.pop(); }
            "disable" => requested[1].enabled = false,
            "add" => requested.push(crate::SymbolWatch { name:"third".into(), ..requested[0].clone() }),
            "change" => requested[1].source = crate::WatchSource::DataAccess,
            _ => unreachable!(),
        }
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let result = worker.set_watches(role.clone(), requested.clone());
        if matches!(edit, "remove" | "disable") {
            result.unwrap();
            finish(&mut worker).await;
            let watch = &worker.state.view.live_watches[&role];
            assert_eq!(watch.rows.iter().map(|row| row.intent.clone()).collect::<Vec<_>>(), requested);
            assert!(watch.hardware.is_none());
            assert!(!watch.capture_pending);
        } else {
            assert!(result.unwrap_err().contains("Switch to On-chip"));
            assert!(worker.tasks.is_empty());
            assert_eq!(worker.state.view.live_watches[&role].rows.len(), 2);
        }
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        connection.close().await;
    }
    std::fs::remove_file(elf).unwrap();
    std::fs::remove_dir(directory).unwrap();
}
