// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{LiveWatches, SymbolWatch, WatchRow};

#[tokio::test]
async fn changing_watch_history_is_local_to_the_core_and_preserves_acquisition() {
    let mut worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    let context = worker.symbol_context(&role).unwrap();
    let mut series = crate::TraceSeries::default();
    for sample in 0..8192 {
        series.push(sample, sample as f64);
    }
    let intent = SymbolWatch {
        peripheral: None, rtos: None, image: "app".into(), name: "counter".into(), elf: "app.elf".into(),
        scalar: None, interval_ms: 1, event_interval_ms: 0, enabled: true, source: crate::WatchSource::Poll, graph: true,
    };
    worker.state.view.live_watches.insert(role.clone(), LiveWatches {
        context: Some(context), activity: Some(activity()), last_sequence: 8192,
        rows: vec![WatchRow { intent, value: None, hardware_value: None, series }], ..Default::default()
    });
    let (request, _reply) = super::agent_operations::operation(&mut worker, "registers.read", json!({}));
    drop(request);
    let fence = worker.state.control_fence();
    let limit = crate::WatchHistoryLimit::try_from(1024).unwrap();
    worker.command(Command::SetWatchHistory { role: role.clone(), limit }).await.unwrap();
    let watch = &worker.state.view.live_watches[&role];
    assert_eq!(watch.history_limit, limit);
    assert_eq!(watch.rows[0].series.len(), 1024);
    assert_eq!(watch.rows[0].series.total, 8192);
    assert_eq!(watch.rows[0].series.segment, 0);
    assert_eq!(watch.last_sequence, 8192);
    assert_eq!(watch.activity.as_ref().unwrap().activity_id, "watch-1");
    assert!(!watch.pending);
    assert_eq!(worker.state.control_fence(), fence);
    assert!(worker.command(Command::SetWatchHistory { role: "missing".into(), limit }).await.is_err());
    assert!(!worker.state.view.live_watches.contains_key(&"missing".into()));
    worker.state.model.disconnect();
    let larger = crate::WatchHistoryLimit::try_from(32768).unwrap();
    worker.command(Command::SetWatchHistory { role: role.clone(), limit: larger }).await.unwrap();
    let retained = &worker.state.view.live_watches[&role];
    assert_eq!(retained.history_limit, larger);
    assert_eq!(retained.rows[0].series.len(), 1024);
}

#[tokio::test]
async fn adding_poll_watches_with_capture_off_updates_a_live_session_and_coalesces_pending_edits() {
    let directory = std::env::temp_dir().join(format!("bkpt-live-watch-edits-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let elf = directory.join("app.elf");
    std::fs::write(&elf, "fixture").unwrap();
    for (running, agent_drives) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut w = worker().await;
        w.state.setup.root = directory.clone();
        let role: m::config::CoreRole = "control".into();
        let (mut connection, mut peer) = transport(None).await;
        w.test_client = Some(connection.client.clone());
        if running {
            peer.core(1, "ap0", "running", 8).await;
            event(&mut w, &mut connection).await;
        }
        let context = w.symbol_context(&role).unwrap();
        let channels = crate::TraceChannels { mode: crate::CaptureMode::Off, ..Default::default() };
        w.state.view.trace_channels.insert(role.clone(), channels.clone());
        w.state.view.live_watches.insert(role.clone(), LiveWatches { context: Some(context), channels, ..Default::default() });
        if agent_drives {
            let (request, _reply) = super::agent_operations::operation(&mut w, "registers.read", json!({}));
            drop(request);
        }
        let fence = w.state.control_fence();
        let watch = |name: &str| SymbolWatch { peripheral: None, rtos: None, image: "app".into(), name: name.into(), elf: elf.clone(),
            scalar: None, interval_ms: 100, event_interval_ms: 50, enabled: true, source: crate::WatchSource::Poll, graph: true };
        w.command(Command::SetSymbolWatches { role: role.clone(), watches: vec![watch("first")] }).await.unwrap();
        w.command(Command::SetSymbolWatches { role: role.clone(), watches: vec![watch("first"), watch("second")] }).await.unwrap();
        assert_eq!(w.deferred_watches.len(), 1);
        for index in 0..2 {
            if index == 1 {
                w.pump_deferred_watches();
                let request = peer.request().await;
                assert_eq!(request["op"], "activity.stop");
                let mut stopped = activity(); stopped.state = "stopped".into();
                peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stopped})).await;
            }
            let request = peer.request().await;
            assert_eq!(request["op"], "watch.start");
            let mut started = activity(); started.activity_id = format!("watch-{index}");
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
                "state_revision":if running {8} else {7},"stop_id":3,"result":started})).await;
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.read");
            let mut reading = sample("app", 1);
            reading.values[0].symbol.as_mut().unwrap().name = "first".into();
            reading.values[0].scalar = Some(serde_json::from_value(json!({"type":"u32","value":42.0})).unwrap());
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
                "result":{"activity":started,"samples":[reading],"oldest_sequence":0,"lost_before_cursor":0}})).await;
            finish(&mut w).await;
            let accepted = &w.state.view.live_watches[&role];
            assert!(accepted.error.is_none(), "{:?}", accepted.error);
            assert_eq!(accepted.rows.len(), index + 1);
            assert!(accepted.rows[0].series.len() > 0, "An enabled graph must receive actual samples");
        }
        assert!(w.deferred_watches.is_empty());
        assert_eq!(w.state.model.connection().unwrap().cores()[&role].state, if running {m::RunState::Running} else {m::RunState::Halted});
        if agent_drives {
            assert_eq!(w.state.control_fence(), fence, "View sampling must not revoke or invalidate the agent's grant");
            assert_eq!(w.state.view.control.driver, crate::DebugActor::Agent("one".into()));
        }
        connection.close().await;
    }
    std::fs::remove_file(elf).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn symbols_added_during_a_session_have_values_and_keep_them_when_another_is_added() {
    let name = format!("bkpt-live-watch-paths-{}", std::process::id());
    let directory = std::env::temp_dir().join(&name);
    std::fs::create_dir_all(&directory).unwrap();
    let elf = directory.join("app.elf");
    std::fs::write(&elf, "fixture").unwrap();
    let mut w = worker().await;
    w.state.setup.root = directory.join("..").join(&name);
    let configured = w.state.setup.path("app.elf");
    let resolved = std::fs::canonicalize(&elf).unwrap();
    assert_ne!(configured, resolved);
    let role: m::config::CoreRole = "control".into();
    let (connection, mut peer) = transport(None).await;
    w.test_client = Some(connection.client.clone());
    let watch = |name: &str, elf: &std::path::Path| SymbolWatch { peripheral: None, rtos: None, image: "app".into(), name: name.into(), elf: elf.into(),
        scalar: None, interval_ms: 10, event_interval_ms: 50, enabled: true, source: crate::WatchSource::Poll, graph: true };
    // The symbol list names the resolved file. The view asks for the configured one.
    let requests = [vec![watch("first", &resolved)], vec![watch("first", &configured), watch("second", &resolved)]];
    for (index, request) in requests.into_iter().enumerate() {
        w.set_watches(role.clone(), request).unwrap();
        if index == 1 {
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.stop");
            let mut stopped = activity(); stopped.state = "stopped".into();
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stopped})).await;
        }
        let request = peer.request().await;
        assert_eq!(request["op"], "watch.start");
        let mut started = activity(); started.activity_id = format!("watch-{index}");
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":started})).await;
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.read");
        let mut reading = sample("app", 1);
        let value = |name: &str| {
            let mut value = reading.values[0].clone();
            value.symbol.as_mut().unwrap().name = name.into();
            value.scalar = Some(serde_json::from_value(json!({"type":"u32","value":42.0})).unwrap());
            value
        };
        reading.values = ["first", "second"].into_iter().take(index + 1).map(value).collect();
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
            "result":{"activity":started,"samples":[reading],"oldest_sequence":0,"lost_before_cursor":0}})).await;
        finish(&mut w).await;
        let accepted = &w.state.view.live_watches[&role];
        assert!(accepted.error.is_none(), "{:?}", accepted.error);
        for name in ["first", "second"].into_iter().take(index + 1) {
            let shown = watch(name, &configured);
            let row = accepted.row(&shown).unwrap_or_else(|| panic!("{name} has no value to show"));
            assert_eq!(row.value.as_ref().unwrap().value.contents, "2a000000");
            assert_eq!(accepted.watch_status(&shown, w.state.model.connection()), "Polling");
        }
        assert_eq!(accepted.rows[0].series.total, index as u64 + 1, "Adding a watch must keep the history of the others");
    }
    connection.close().await;
    std::fs::remove_file(elf).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn new_session_clears_pc_totals_and_line_hits_but_close_and_refresh_preserve_them() {
    let mut w = worker().await;
    let mut sample = crate::JournalEvent::new(crate::EventKind::Pc, "main", "PC sample", Default::default());
    sample.pc = Some(serde_json::from_value(json!({"pc":"0x8000000","count":7,"source":{"file":"main.c","line":12}})).unwrap());
    w.state.view.pc_profiles.record(sample);
    w.state.status(fixture::status(0)).unwrap();
    assert_eq!(w.state.view.pc_profiles.rows().next().unwrap().samples, 7);
    assert_eq!(w.state.view.pc_profiles.lines().count(), 1);
    let caps = w.state.capabilities.clone();
    w.close().await;
    assert_eq!(w.state.view.pc_profiles.rows().next().unwrap().samples, 7);
    w.state.capabilities = caps;
    let generation = w.state.view.pc_profiles.generation;
    w.finish_open(Ok(fixture::status(0)), crate::SessionMode::AttachHalted).unwrap();
    assert_eq!(w.state.view.pc_profiles.rows().count(), 0);
    assert_eq!(w.state.view.pc_profiles.lines().count(), 0);
    assert!(w.state.view.pc_profiles.generation > generation);
}

#[tokio::test]
async fn itm_and_pc_share_one_core_capture_without_requiring_memory_watch_support() {
    let mut w = worker().await;
    let (connection, mut peer) = transport(Some("watch.start")).await;
    w.state.capabilities = Some(connection.client.capabilities().clone());
    w.test_client = Some(connection.client.clone());
    let role: m::config::CoreRole = "control".into();
    let clocks = crate::TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 };
    let status = |id: &str, state: &str| json!({"activity_id":id,"session_id":"session","core_id":"ap0","kind":"hardware_trace","state":state,
        "samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0});
    for (index, ports) in [3, 0].into_iter().enumerate() {
        let channels = crate::TraceChannels { itm_ports:ports, pc_sample_cycles:1024, ..Default::default() };
        w.command(Command::ConfigureCapture { role:role.clone(), settings:clocks.clone(), channels:channels.clone(), watches:vec![] }).await.unwrap();
        if index > 0 {
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.stop");
            assert_eq!(request["args"]["activity_id"], "trace-0");
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":status("trace-0", "stopped")})).await;
        }
        let request = peer.request().await;
        assert_eq!(request["op"], "trace.start");
        assert_eq!(request["scope"]["core_id"], "ap0");
        assert_eq!(request["args"]["itm_enabled"], ports != 0);
        assert_eq!(request["args"]["pc_sample_cycles"], 1024);
        assert_eq!(request["args"]["adopt_itm"], ports != 0);
        assert_eq!(request["args"]["watches"], json!([]));
        if ports != 0 { assert_eq!(request["args"]["itm_ports"], ports); }
        let id = format!("trace-{index}");
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":status(&id, "running")})).await;
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.read");
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":{"activity":status(&id,"running"),"samples":[],"oldest_sequence":0,"lost_before_cursor":0}})).await;
        finish(&mut w).await;
        let watch = &w.state.view.live_watches[&role];
        assert!(watch.error.is_none(), "{:?}", watch.error);
        assert_eq!(watch.channels, channels);
        assert_eq!(w.state.view.trace_channels.get(&role), Some(&channels));
        assert_eq!(w.state.view.trace_settings.get(&role), Some(&clocks));
        assert_eq!(watch.hardware.as_ref().unwrap().activity_id, id);
        assert!(watch.activity.is_none());
        assert!(!w.state.view.live_watches.contains_key(&"worker".into()));
    }
    w.command(Command::ConfigureCapture { role:role.clone(), settings:clocks, channels:Default::default(), watches:vec![] }).await.unwrap();
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.stop");
    assert_eq!(request["args"]["activity_id"], "trace-1");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":status("trace-1","stopped")})).await;
    finish(&mut w).await;
    assert!(w.state.view.live_watches[&role].hardware.is_none());
    assert!(!w.state.view.trace_channels[&role].enabled());
    connection.close().await;
}

#[tokio::test]
async fn capture_changes_and_failures_preserve_poll_activity_values_and_graph_segment() {
    for success in [true, false] {
        let mut w = worker().await;
        let role: m::config::CoreRole = "control".into();
        let context = w.symbol_context(&role).unwrap();
        let intent = SymbolWatch { peripheral:None, rtos:None, image:"app".into(), name:"counter".into(), elf:"app.elf".into(),
            scalar:None, interval_ms:100, event_interval_ms:50, enabled:true, source:crate::WatchSource::Poll, graph:true };
        let status = |id: &str, state: &str| json!({"activity_id":id,"session_id":"session","core_id":"ap0","kind":"hardware_trace","state":state,
            "samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0});
        let mut previous = LiveWatches { context:Some(context.clone()), activity:Some(activity()),
            rows:vec![WatchRow { intent:intent.clone(), value:None, hardware_value:None, series:Default::default() }], ..Default::default() };
        let reading = |sequence| {
            let mut reading = sample("app", sequence);
            reading.host_end_us = sequence * 20;
            reading.values[0].host_end_us = sequence * 20;
            reading.values[0].scalar = Some(serde_json::from_value(json!({"type":"u32","value":sequence as f64})).unwrap());
            reading
        };
        previous.sample("watch-1", &reading(1), w.state.model.connection());
        let segment = previous.rows[0].series.segment;
        if !success { previous.hardware = Some(serde_json::from_value(status("trace-old", "running")).unwrap()); }
        w.state.view.live_watches.insert(role.clone(), previous.clone());
        let (connection, mut peer) = transport(None).await;
        let client = connection.client.clone();
        let options = w.scoped(&role).unwrap();
        let captured = context.clone();
        let task = tokio::spawn(async move {
            watches::replace(client, vec![intent], previous, options, &captured,
                watches::CaptureRequest {
                    settings:crate::TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 },
                    channels:crate::TraceChannels { itm_ports:1, pc_sample_cycles:1024, ..Default::default() }, hardware_changed:true }).await
        });
        if !success {
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.stop");
            assert_eq!(request["args"]["activity_id"], "trace-old");
            peer.send(json!({"id":request["id"],"ok":true,"result":status("trace-old","stopped")})).await;
        }
        let request = peer.request().await;
        assert_eq!(request["op"], "trace.start");
        // The accepted poller can publish while the capture reply is pending.
        let connection_state = w.state.model.connection();
        let watch = w.state.view.live_watches.get_mut(&role).unwrap();
        watch.pending = true;
        watch.sample("watch-1", &reading(2), connection_state);
        assert_eq!(watch.last_sequence, 2);
        if success {
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":status("trace-new","running")})).await;
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.read");
            assert_eq!(request["args"]["activity_id"], "trace-new");
            peer.send(json!({"id":request["id"],"ok":true,"result":{"activity":status("trace-new","running"),"samples":[],"oldest_sequence":0,"lost_before_cursor":0}})).await;
        } else {
            peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"native_error","message":"Trace setup rejected"}})).await;
        }
        let update = tokio::time::timeout(Duration::from_secs(3), task).await.unwrap().unwrap();
        w.finish_watches(role.clone(), context, update);
        let connection_state = w.state.model.connection();
        let watch = w.state.view.live_watches.get_mut(&role).unwrap();
        assert_eq!(watch.activity.as_ref().unwrap().activity_id, "watch-1");
        assert!(watch.rows[0].value.is_some());
        assert_eq!(watch.rows[0].series.total, 2);
        assert_eq!(watch.rows[0].series.segment, segment);
        assert_eq!(watch.last_sequence, 2);
        assert_eq!(watch.watch_status(&watch.rows[0].intent, connection_state), "Polling");
        // A capture failure is the capture's own; the poller reports none.
        assert!(watch.error.is_none(), "{:?}", watch.error);
        assert_eq!(watch.capture_error.is_none(), success);
        watch.sample("watch-1", &reading(3), connection_state);
        assert_eq!(watch.last_sequence, 3);
        assert_eq!(watch.rows[0].value.as_ref().unwrap().sample.sequence, 3);
        assert_eq!(watch.rows[0].series.total, 3);
        assert_eq!(watch.rows[0].series.segment, segment);
        watch.activity.as_mut().unwrap().error = Some(serde_json::from_value(json!({"code":"native_error","message":"Poller failed"})).unwrap());
        watch.sample("watch-1", &reading(4), connection_state);
        assert_eq!(watch.last_sequence, 3, "A failure of the poll activity itself still rejects later samples");
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err(), "No polling stop or restart was sent");
        connection.close().await;
    }
}

#[tokio::test]
async fn a_refused_capture_still_starts_the_memory_watch_and_is_reported_apart() {
    let mut w = worker().await;
    let role: m::config::CoreRole = "control".into();
    let context = w.symbol_context(&role).unwrap();
    let intent = SymbolWatch { peripheral:None, rtos:None, image:"app".into(), name:"counter".into(), elf:"app.elf".into(),
        scalar:None, interval_ms:100, event_interval_ms:50, enabled:true, source:crate::WatchSource::Poll, graph:false };
    let status = |id: &str, kind: &str| json!({"activity_id":id,"session_id":"session","core_id":"ap0","kind":kind,"state":"running",
        "samples":0,"retained":0,"history_limit":128,"evicted":0,"discarded":0});
    let previous = LiveWatches::default();
    w.state.view.live_watches.insert(role.clone(), previous.clone());
    let (connection, mut peer) = transport(None).await;
    let client = connection.client.clone();
    let options = w.scoped(&role).unwrap();
    let captured = context.clone();
    let task = tokio::spawn(async move {
        watches::replace(client, vec![intent], previous, options, &captured,
            watches::CaptureRequest {
                settings:crate::TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 },
                channels:crate::TraceChannels { itm_ports:1, pc_sample_cycles:1024, ..Default::default() }, hardware_changed:true }).await
    });
    let request = peer.request().await;
    assert_eq!(request["op"], "trace.start");
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"capability_unavailable","message":"PC sampling is not available on this target"}})).await;
    // The refusal is the capture's alone: the memory watch in the same update still starts.
    let request = peer.request().await;
    assert_eq!(request["op"], "watch.start");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":status("watch-1","live_memory")})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.read");
    peer.send(json!({"id":request["id"],"ok":true,"result":{"activity":status("watch-1","live_memory"),"samples":[],"oldest_sequence":0,"lost_before_cursor":0}})).await;
    let update = tokio::time::timeout(Duration::from_secs(3), task).await.unwrap().unwrap();
    w.finish_watches(role.clone(), context, update);
    let connection_state = w.state.model.connection();
    let watch = w.state.view.live_watches.get(&role).unwrap();
    assert_eq!(watch.activity.as_ref().unwrap().activity_id, "watch-1");
    assert!(watch.error.is_none(), "{:?}", watch.error);
    assert!(watch.capture_error.as_deref().is_some_and(|error| error.contains("PC sampling is not available")), "{:?}", watch.capture_error);
    assert!(!watch.cleanup_uncertain);
    assert_eq!(watch.watch_status(&watch.rows[0].intent, connection_state), "Polling");
    connection.close().await;
}

#[tokio::test]
async fn a_capture_the_target_lacks_never_blocks_watch_changes_while_running() {
    let directory = std::env::temp_dir().join(format!("bkpt-refused-capture-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let elf = directory.join("app.elf");
    std::fs::write(&elf, "fixture").unwrap();
    let mut w = worker().await;
    w.state.setup.root = directory.clone();
    let role = m::config::CoreRole("control".into());
    let (mut connection, mut peer) = transport(Some("trace.start")).await;
    w.state.capabilities = Some(connection.client.capabilities().clone());
    w.test_client = Some(connection.client.clone());
    // Capture channels saved from another target, now without on-chip trace.
    w.state.view.trace_channels.insert(role.clone(), crate::TraceChannels { itm_ports:1, ..Default::default() });
    w.state.view.trace_settings.insert(role.clone(), crate::TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 });
    let intent = SymbolWatch { peripheral:None, rtos:None, image:"app".into(), name:"counter".into(), elf:elf.clone(),
        scalar:None, interval_ms:100, event_interval_ms:50, enabled:true, source:crate::WatchSource::Poll, graph:true };
    w.set_watches(role.clone(), vec![intent.clone()]).unwrap();
    let request = peer.request().await;
    assert_eq!(request["op"], "watch.start", "The refused capture is skipped, not attempted");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":activity()})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.read");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
        "result":{"activity":activity(),"samples":[],"oldest_sequence":0,"lost_before_cursor":0}})).await;
    finish(&mut w).await;
    let watch = &w.state.view.live_watches[&role];
    assert!(watch.error.is_none(), "{:?}", watch.error);
    assert!(watch.capture_error.as_deref().is_some_and(|error| error.contains("On-chip capture is not available")), "{:?}", watch.capture_error);
    assert_eq!(watch.watch_status(&intent, w.state.model.connection()), "Polling");

    peer.core(1, "ap0", "running", 8).await;
    event(&mut w, &mut connection).await;
    let mut changed = intent.clone();
    changed.interval_ms = 50;
    w.set_watches(role.clone(), vec![changed]).expect("A settled refusal must not ask for a halt");
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.stop");
    let mut stopped = activity();
    stopped.state = "stopped".into();
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stopped.clone()})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "watch.start");
    let mut started = activity();
    started.activity_id = "watch-2".into();
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":8,"stop_id":3,"result":started})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.read");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
        "result":{"activity":started,"samples":[],"oldest_sequence":0,"lost_before_cursor":0}})).await;
    finish(&mut w).await;
    let watch = &w.state.view.live_watches[&role];
    assert_eq!(watch.activity.as_ref().unwrap().activity_id, "watch-2");
    assert!(watch.capture_error.is_some(), "The refusal stays reported until capture changes");

    // The poller fails on its own; retrying it while running still needs no halt.
    {
        let watch = w.state.view.live_watches.get_mut(&role).unwrap();
        watch.error = Some("Poller failed".into());
        watch.activity.as_mut().unwrap().state = "failed".into();
    }
    let mut retried = intent.clone();
    retried.interval_ms = 50;
    w.set_watches(role.clone(), vec![retried]).expect("A poller retry must not ask for a halt");
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.stop");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stopped})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "watch.start");
    let mut restarted = activity();
    restarted.activity_id = "watch-3".into();
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":8,"stop_id":3,"result":restarted})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.read");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
        "result":{"activity":restarted,"samples":[],"oldest_sequence":0,"lost_before_cursor":0}})).await;
    finish(&mut w).await;
    let watch = &w.state.view.live_watches[&role];
    assert_eq!(watch.activity.as_ref().unwrap().activity_id, "watch-3");
    assert!(watch.error.is_none() && watch.capture_error.is_some());

    // Asked for directly, the same capture is refused with no change at all.
    w.state.view.live_watches.get_mut(&role).unwrap().capture_error = None;
    peer.core(2, "ap0", "halted", 9).await;
    event(&mut w, &mut connection).await;
    let error = w.command(Command::ConfigureCapture { role:role.clone(), settings:crate::TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 },
        channels:crate::TraceChannels { itm_ports:1, ..Default::default() }, watches:vec![] }).await.unwrap_err();
    assert!(error.contains("does not advertise trace.start"), "{error}");
    assert!(w.tasks.is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
    std::fs::remove_file(elf).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn same_watch_reapply_restarts_unhealthy_poll_activity() {
    let directory = std::env::temp_dir().join(format!("bkpt-poll-reapply-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let elf = directory.join("app.elf");
    std::fs::write(&elf, "fixture").unwrap();
    for failure in ["failed", "stopped", "error", "cleanup_error"] {
        let mut w = worker().await;
        w.state.setup.root = directory.clone();
        let role = m::config::CoreRole("control".into());
        let intent = SymbolWatch { peripheral:None, rtos:None, image:"app".into(), name:"counter".into(), elf:elf.clone(),
            scalar:None, interval_ms:100, event_interval_ms:50, enabled:true, source:crate::WatchSource::Poll, graph:true };
        let mut old = activity();
        if matches!(failure, "failed" | "stopped") { old.state = failure.into(); }
        else {
            let error = Some(serde_json::from_value(json!({"code":"native_error","message":"Poller failed"})).unwrap());
            if failure == "error" { old.error = error; } else { old.cleanup_error = error; }
        }
        let mut series = crate::TraceSeries::default();
        series.push(20, 41.);
        let segment = series.segment;
        w.state.view.live_watches.insert(role.clone(), LiveWatches {
            context:Some(w.symbol_context(&role).unwrap()), activity:Some(old), last_sequence:20,
            rows:vec![WatchRow { intent:intent.clone(), value:None, hardware_value:None, series }],
            ..Default::default()
        });
        let (connection, mut peer) = transport(None).await;
        w.test_client = Some(connection.client.clone());
        w.set_watches(role.clone(), vec![intent.clone()]).unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.stop", "{failure}");
        assert_eq!(request["args"]["activity_id"], "watch-1");
        let mut stopped = activity();
        stopped.state = "stopped".into();
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stopped})).await;
        let request = peer.request().await;
        assert_eq!(request["op"], "watch.start");
        let mut started = activity();
        started.activity_id = "watch-new".into();
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":started})).await;
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.read");
        let mut initial = sample("app", 1);
        initial.values[0].host_end_us = 30;
        initial.values[0].scalar = Some(serde_json::from_value(json!({"type":"u32","value":42.})).unwrap());
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
            "result":{"activity":started,"samples":[initial],"oldest_sequence":1,"lost_before_cursor":0}})).await;
        finish(&mut w).await;
        let watches = &w.state.view.live_watches[&role];
        assert_eq!(watches.activity.as_ref().unwrap().activity_id, "watch-new");
        assert!(watches.error.is_none());
        assert_eq!(watches.last_sequence, 1);
        assert_eq!(watches.rows[0].value.as_ref().unwrap().value.scalar.as_ref().unwrap().value, 42.);
        assert_eq!(watches.rows[0].series.total, 2);
        assert_eq!(watches.rows[0].series.segment, segment + 1);
        assert_eq!(watches.watch_status(&intent, w.state.model.connection()), "Polling");
        w.set_watches(role.clone(), vec![intent]).unwrap();
        assert!(w.tasks.is_empty(), "A healthy replacement remains running on reapply");
        connection.close().await;
    }
    std::fs::remove_file(elf).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn failed_poll_stop_retains_accepted_rows_and_fences_only_uncertain_cleanup() {
    let directory = std::env::temp_dir().join(format!("bkpt-poll-stop-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let elf = directory.join("app.elf");
    std::fs::write(&elf, "fixture").unwrap();
    for failure in ["rejected", "unknown", "cleanup_error", "cleanup_error_newer"] {
        let mut w = worker().await;
        w.state.setup.root = directory.clone();
        let role = m::config::CoreRole("control".into());
        let first = SymbolWatch { peripheral:None, rtos:None, image:"app".into(), name:"counter".into(), elf:elf.clone(),
            scalar:None, interval_ms:100, event_interval_ms:50, enabled:true, source:crate::WatchSource::Poll, graph:true };
        let mut second = first.clone();
        second.name = "counter_b".into();
        let desired = vec![first.clone(), second.clone()];
        let mut previous = LiveWatches { context:Some(w.symbol_context(&role).unwrap()), activity:Some(activity()),
            rows:vec![WatchRow { intent:first.clone(), value:None, hardware_value:None, series:Default::default() }],
            ..Default::default() };
        previous.sample("watch-1", &sample("app", 20), w.state.model.connection());
        previous.rows[0].series.push(20, 42.);
        let segment = previous.rows[0].series.segment;
        w.state.view.live_watches.insert(role.clone(), previous);
        let (mut connection, mut peer) = transport(None).await;
        w.test_client = Some(connection.client.clone());
        w.set_watches(role.clone(), desired.clone()).unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "activity.stop");
        assert_eq!(request["args"]["activity_id"], "watch-1");
        if failure == "rejected" {
            peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"denied","message":"Stop denied"}})).await;
        } else if failure == "unknown" {
            // An undecodable successful reply leaves the stop outcome unknown.
            peer.send(json!({"id":request["id"],"ok":true,"result":{}})).await;
        } else {
            let mut failed = activity();
            failed.state = "failed".into();
            failed.cleanup_error = Some(serde_json::from_value(json!({"code":"native_error","message":"Cleanup failed"})).unwrap());
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":failed})).await;
        }
        if matches!(failure, "rejected" | "cleanup_error_newer") {
            let mut newer = activity();
            newer.samples = 9;
            if failure == "cleanup_error_newer" { newer.state = "stopped".into(); }
            peer.send(json!({"type":"event","event":"activity_state","seq":"1","session_id":"session","result":newer})).await;
            let accepted = tokio::time::timeout(Duration::from_secs(3), connection.events.recv()).await.unwrap().unwrap();
            assert!(matches!(&accepted.body, EventBody::Activity(event) if event.session_id == "session"
                && event.result.core_id == "ap0" && event.result.activity_id == "watch-1"));
            let order = accepted.order;
            let effects = w.state.event(accepted).unwrap();
            w.effects(effects);
            assert_eq!(w.state.view.live_watches[&role].activity.as_ref().unwrap().samples, 9);
            assert_eq!(w.state.view.live_watches[&role].poll_status_order, order);
        }
        finish(&mut w).await;
        let watch = &w.state.view.live_watches[&role];
        assert_eq!(watch.rows.len(), 1, "{failure}");
        assert_eq!(watch.rows[0].intent.name, "counter");
        assert_eq!(watch.rows[0].value.as_ref().unwrap().sample.sequence, 20);
        assert_eq!(watch.last_sequence, 20);
        assert_eq!(watch.rows[0].series.total, 1);
        assert_eq!(watch.rows[0].series.segment, segment);
        assert!(watch.request_error.is_some());
        assert_eq!(watch.watch_status(&second, w.state.model.connection()), "Not applied");
        assert_eq!(watch.cleanup_uncertain, failure != "rejected");
        assert_eq!(watch.watch_status(&first, w.state.model.connection()), if failure == "rejected" { "Polling" } else { "Cleanup uncertain" });
        let status = watch.activity.as_ref().unwrap();
        assert_eq!(status.activity_id, "watch-1");
        if failure == "cleanup_error" {
            assert_eq!(status.state, "failed");
            assert!(status.cleanup_error.as_ref().unwrap().message.contains("Cleanup failed"));
        } else if matches!(failure, "rejected" | "cleanup_error_newer") {
            assert_eq!(status.samples, 9, "A later accepted status must survive the rejected update");
            assert_eq!(status.state, if failure == "rejected" { "running" } else { "stopped" });
            assert!(status.cleanup_error.is_none());
        }
        if failure == "rejected" {
            w.set_watches(role.clone(), desired).unwrap();
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.stop");
            assert_eq!(request["args"]["activity_id"], "watch-1");
            let mut stopped = activity(); stopped.state = "stopped".into();
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stopped})).await;
            let request = peer.request().await;
            assert_eq!(request["op"], "watch.start");
            assert_eq!(request["args"]["symbols"].as_array().unwrap().len(), 2);
            let mut started = activity(); started.activity_id = "watch-new".into();
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
                "state_revision":7,"stop_id":3,"result":started})).await;
            let request = peer.request().await;
            assert_eq!(request["op"], "activity.read");
            let mut reading = sample("app", 1);
            let mut value = reading.values[0].clone();
            value.entry_index = 1;
            value.symbol.as_mut().unwrap().name = "counter_b".into();
            reading.values.push(value);
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
                "result":{"activity":started,"samples":[reading],"oldest_sequence":1,"lost_before_cursor":0}})).await;
            finish(&mut w).await;
            let watch = &w.state.view.live_watches[&role];
            assert_eq!(watch.rows.len(), 2);
            assert!(watch.rows.iter().all(|row| row.value.is_some()));
            assert_eq!(watch.activity.as_ref().unwrap().activity_id, "watch-new");
            assert!(watch.request_error.is_none() && watch.error.is_none());
            assert_eq!(watch.watch_status(&second, w.state.model.connection()), "Polling");
        } else {
            assert!(w.set_watches(role.clone(), desired).unwrap_err().contains("Disconnect"));
            assert!(w.tasks.is_empty());
            assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err(), "Uncertain cleanup must block another stop or start");
        }
        connection.close().await;
    }
    std::fs::remove_file(elf).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn capture_rejects_running_core_and_missing_contract_without_changing_requested_sources() {
    for running in [false, true] {
        let mut w = worker().await;
        let (mut connection, mut peer) = transport((!running).then_some("trace.start")).await;
        w.state.capabilities = Some(connection.client.capabilities().clone());
        w.test_client = Some(connection.client.clone());
        if running {
            peer.core(1, "ap0", "running", 8).await;
            event(&mut w, &mut connection).await;
        }
        let error = w.command(Command::ConfigureCapture { role:"control".into(),
            settings:crate::TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 },
            channels:crate::TraceChannels { itm_ports:1, pc_sample_cycles:0, ..Default::default() }, watches:vec![] }).await.unwrap_err();
        assert!(error.contains(if running { "Pause this core" } else { "does not advertise trace.start" }), "{error}");
        assert!(w.state.view.trace_channels.is_empty());
        assert!(w.tasks.is_empty());
        connection.close().await;
    }
}

#[tokio::test]
async fn local_history_rejection_does_not_make_hardware_cleanup_uncertain() {
    let mut w = worker().await;
    w.state.view.history.pending = Some("Configuring capture".into());
    w.state.view.history.pending_core = Some("control".into());
    w.finish_history(w.state.view.history.generation, Err(Error { code:"arguments".into(), message:"Invalid local arguments".into(),
        outcome:Outcome::NotSent, remote:None }));
    assert!(!history_capture(&mut w).cleanup_uncertain);
    assert!(!w.state.view.history.refresh_due);
    w.state.view.history.pending = Some("Configuring capture".into());
    w.state.view.history.pending_core = Some("control".into());
    w.finish_history(w.state.view.history.generation, Err(Error { code:"transport".into(), message:"Reply lost".into(),
        outcome:Outcome::Unknown, remote:None }));
    assert!(history_capture(&mut w).cleanup_uncertain);
    assert!(w.state.view.history.refresh_due);
}

#[tokio::test]
async fn failed_history_mutation_reconciles_once_without_retrying_failed_status() {
    let mut w = worker().await;
    let (connection, mut peer) = transport(None).await;
    w.test_client = Some(connection.client.clone());
    w.command(Command::History(crate::CaptureCommand::Disarm.on("control"))).await.unwrap();
    let request = peer.request().await;
    assert_eq!(request["op"], "etm.disarm");
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"native_error","message":"Cleanup needs reconciliation"}})).await;
    finish(&mut w).await;
    assert!(history_capture(&mut w).cleanup_uncertain);
    assert!(history_capture(&mut w).status_due);
    assert!(!history_capture(&mut w).reconcile_on_error);
    w.pump_history().await;
    let request = peer.request().await;
    assert_eq!(request["op"], "etm.status");
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"native_error","message":"Status unavailable"}})).await;
    finish(&mut w).await;
    assert!(history_capture(&mut w).cleanup_uncertain);
    assert!(!history_capture(&mut w).status_due);
    assert!(w.tasks.is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
    connection.close().await;
}

#[tokio::test]
async fn first_target_scan_keeps_the_project_symbol_identity() {
    let mut worker = worker().await;
    let mut setup = Setup::draft(std::env::temp_dir());
    setup.local.hardware.serial = "fixture".into();
    worker.state = State::new(setup).unwrap();
    worker.apply_scan(crate::discovery::scan_fixture()).unwrap();
    let discovered = worker.state.view.discovered_setup.as_ref().unwrap();
    let role = discovered.session.cores[0].role.clone();
    assert_eq!(role.0, "application");
    assert_eq!(worker.symbol_context(&role).unwrap().role, role);
    assert_eq!(&worker.state.setup, discovered);
    assert!(discovered.restored_discovery().is_some());
    assert!(!worker.state.view.scan_restored);
    assert!(worker.symbol_context(&"core-1".into()).is_err());
}

#[tokio::test]
async fn disconnect_retains_elf_catalog_without_retaining_live_command_authority() {
    let mut w = worker().await;
    let panel = m::PanelId(90);
    let context = w.symbol_context(&"control".into()).unwrap();
    let catalog = crate::SymbolCatalog {
        context: context.clone(), filter: "counter".into(), image: Some("app".into()),
        generation: 7, loading: false, symbols: std::sync::Arc::new(vec![]),
        truncated: false, error: None,
    };
    w.state.view.symbols.insert(panel, catalog.clone());
    w.close().await;
    let retained = &w.state.view.symbols[&panel];
    assert!(std::sync::Arc::ptr_eq(&retained.symbols, &catalog.symbols));
    assert_eq!(retained.context.identities, context.identities);
    assert_eq!(retained.filter, catalog.filter);
    assert_eq!(retained.image, catalog.image);
    assert!(retained.context.session.is_none());
    assert!(retained.context.source_revision.is_none());
    assert!(retained.context.current(None));
    assert!(!context.current(None));
    let mut late = catalog.clone();
    late.error = Some("late reply".into());
    w.finish_symbols(panel, catalog, Ok((1, late)));
    assert!(w.state.view.symbols[&panel].error.is_none());
}

#[tokio::test]
async fn symbol_catalog_retries_one_launch_race_but_does_not_loop_or_change_images() {
    let mut w = worker().await;
    let (connection, mut peer) = transport(None).await;
    w.test_client = Some(connection.client.clone());
    let panel = m::PanelId(90);
    w.read_symbols(panel, "control".into(), "counter".into(), Some("app".into())).await.unwrap();
    let first = peer.request().await;
    peer.send(json!({"id":first["id"],"ok":false,"error":{"code":"stale_state","message":"Core changed"}})).await;
    let second = peer.request().await;
    assert_eq!(first["args"], second["args"]);
    assert_eq!(second["scope"]["core_id"], "ap0");
    peer.send(json!({"id":second["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
        "result":{"source_revision":2,"symbols":[],"total":0,"offset":0,"next_offset":null}})).await;
    finish(&mut w).await;
    assert!(w.state.view.symbols[&panel].error.is_none(), "{:?}", w.state.view.symbols[&panel].error);
    assert!(!w.state.view.symbols[&panel].loading);
    w.read_symbols(panel, "control".into(), "counter".into(), Some("app".into())).await.unwrap();
    for _ in 0..2 {
        let request = peer.request().await;
        peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"stale_state","message":"Core changed"}})).await;
    }
    finish(&mut w).await;
    assert!(w.state.view.symbols[&panel].error.as_ref().unwrap().contains("stale_state"));
    assert!(w.tasks.is_empty());
    connection.close().await;
}

fn activity() -> r::ActivityStatus {
    serde_json::from_value(json!({"activity_id":"watch-1","session_id":"session","core_id":"ap0","kind":"live_memory","state":"running",
        "samples":1,"retained":1,"history_limit":128,"evicted":0,"discarded":0})).unwrap()
}
fn sample(image: &str, sequence: u64) -> r::Sample {
    serde_json::from_value(json!({"sequence":sequence,"session_id":"session","core_id":"ap0","state_revision":7,
        "source_revision":2,"elf":"app.elf","core_state":"halted","provenance":"probe-sampled","clock":"host_monotonic",
        "host_begin_us":10,"host_end_us":20,"atomic":false,"values":[{"entry_index":0,"interval_ms":100,"host_begin_us":10,"host_end_us":20,
        "address":"0x20000010","length":4,"contents":"2a000000","symbol":{"name":"counter","image_id":image,"byte_size":4},"read_effects":"unknown"}]})).unwrap()
}

#[tokio::test]
async fn stale_close_does_not_clear_watches_before_session_validation() {
    let mut w = worker().await;
    let role = "control".into();
    let context = w.symbol_context(&role).unwrap();
    w.state.view.live_watches.insert(
        role.clone(),
        LiveWatches {
            context: Some(context),
            activity: Some(activity()),
            ..Default::default()
        },
    );
    let event = Event { order: 1, sequence: 1, body: EventBody::Closed(
        serde_json::from_value(json!({"type":"event", "event":"session_closed", "seq":"1", "session_id":"old-session",
            "cleanup":{"complete":true,"requested_after":"run","confirmed_after":"run","cores":[]}})).unwrap()
    )};
    assert!(w
        .state
        .event(event)
        .unwrap_err()
        .contains("another session"));
    assert!(w.state.view.live_watches[&role].activity.is_some());
}

#[tokio::test]
async fn initial_watch_status_reports_failure_even_when_event_precedes_ownership() {
    let mut w = worker().await;
    let role = "control".into();
    let context = w.symbol_context(&role).unwrap();
    w.state.view.live_watches.insert(
        role.clone(),
        LiveWatches {
            context: Some(context.clone()),
            pending: true,
            ..Default::default()
        },
    );
    let mut status = activity();
    status.state = "failed".into();
    status.error = Some(
        serde_json::from_value(json!({"code":"native_error", "message":"Probe read failed"}))
            .unwrap(),
    );
    status.cleanup_error = Some(
        serde_json::from_value(json!({"code":"native_error", "message":"Cleanup unconfirmed"}))
            .unwrap(),
    );
    w.finish_watches(
        role.clone(),
        context,
        watches::WatchUpdate {
            publish_capture: false,
            poll_stop: None,
            capture_stops: vec![],
            capture_stop_failures: vec![],
            capture_generation: None,
            channels: Default::default(), trace_settings: Default::default(),
            sequence: 1,
            intents: Some(vec![]),
            activity: Some(status),
            samples: vec![], hardware:None, hardware_status_order:0, profile:None, profile_status_order:0, capture_reason:None, bindings:vec![], hardware_samples:vec![],
            error: None,
            capture_error: None,
            uncertain: false,
        },
    );
    let watch = &w.state.view.live_watches[&role];
    assert!(watch
        .error
        .as_ref()
        .unwrap()
        .contains("Cleanup unconfirmed"));
    assert!(watch.cleanup_uncertain);
    assert!(!watch.pending);
}
#[tokio::test]
async fn live_watch_samples_are_core_image_source_and_activity_scoped_and_replay_initial_halt() {
    let mut w = worker().await;
    let role = "control".into();
    let context = w.symbol_context(&role).unwrap();
    let rows = ["app", "boot"]
        .into_iter()
        .map(|image| WatchRow {
            intent: SymbolWatch {
            peripheral: None, rtos: None,
                name: "counter".into(),
                image: image.into(),
                elf: "app.elf".into(),
                scalar: None,
                interval_ms: 100, event_interval_ms: 50,
                enabled: true, source:crate::WatchSource::Poll, graph:false,
            },
            value: None, series:Default::default(), hardware_value:None,
        })
        .collect();
    w.state.view.live_watches.insert(
        role.clone(),
        LiveWatches {
            context: Some(context.clone()),
            rows,
            pending: true,
            ..Default::default()
        },
    );
    let initial = sample("app", 1);
    let event=Event {order:1,sequence:1,body:EventBody::Sample(Box::new(serde_json::from_value(json!({"type":"event","event":"activity_sample","seq":"1","session_id":"session","activity_id":"watch-1","sample":initial})).unwrap()))};
    w.state.event(event).unwrap();
    assert!(w.state.view.live_watches[&role].rows[0].value.is_none());
    let intents = w.state.view.live_watches[&role].rows.iter().map(|row| row.intent.clone()).collect();
    w.finish_watches(
        role.clone(),
        context.clone(),
        watches::WatchUpdate {
            publish_capture: false,
            poll_stop: None,
            capture_stops: vec![],
            capture_stop_failures: vec![],
            capture_generation: None,
            channels: Default::default(), trace_settings: Default::default(),
            sequence: 1,
            intents: Some(intents),
            activity: Some(activity()),
            samples: vec![], hardware:None, hardware_status_order:0, profile:None, profile_status_order:0, capture_reason:None, bindings:vec![], hardware_samples:vec![],
            error: None,
            capture_error: None,
            uncertain: false,
        },
    );
    let connection = w.state.model.connection();
    let watch = w.state.view.live_watches.get_mut(&role).unwrap();
    assert!(watch.rows[0].value.is_some());
    assert!(watch.rows[1].value.is_none());
    let mut wrong = sample("boot", 2);
    wrong.core_id = "ap3".into();
    watch.sample("watch-1", &wrong, connection);
    wrong.core_id = "ap0".into();
    wrong.source_revision = 3;
    watch.sample("watch-1", &wrong, connection);
    wrong.source_revision = 2;
    wrong.session_id = "old-session".into();
    watch.sample("watch-1", &wrong, connection);
    watch.sample("old-activity", &sample("boot", 2), connection);
    assert!(watch.rows[1].value.is_none());
    watch.sample("watch-1", &sample("boot", 2), connection);
    assert_eq!(
        watch.rows[0]
            .value
            .as_ref()
            .unwrap()
            .value
            .symbol
            .as_ref()
            .unwrap()
            .image_id,
        "app"
    );
    assert_eq!(
        watch.rows[1]
            .value
            .as_ref()
            .unwrap()
            .value
            .symbol
            .as_ref()
            .unwrap()
            .image_id,
        "boot"
    );
    watch.disconnected();
    assert!(watch.rows.iter().all(|r| r.value.is_none()));
    assert!(watch.activity.is_none());
}

#[tokio::test]
async fn memory_symbol_resolution_uses_requested_elf_without_selecting_a_frame() {
    let mut w = worker().await;
    let (connection, mut peer) = transport(None).await;
    w.test_client = Some(connection.client.clone());
    let panel = m::PanelId(100);
    w.command(Command::InspectAt {
        panel,
        selection: m::Selection {
            core_role: "control".into(),
            image_id: Some("boot".into()),
            frame: 7,
            saved_context: None,
        },
        query: m::InspectionQuery::MemoryExpression {
            expression: "counter".into(),
            length: 16,
            allow_side_effects: true,
        },
        generation: 1,
    })
    .await
    .unwrap();
    let resolve = peer.request().await;
    assert_eq!(resolve["op"], "memory.resolve");
    assert_eq!(resolve["scope"]["core_id"], "ap0");
    assert_eq!(resolve["args"]["image_id"], "boot");
    assert!(resolve["args"]["frame"].is_null());
    peer.send(json!({"id":resolve["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
        "result":{"address":536870928,"size":4,"image_id":"boot","source_revision":2}})).await;
    let read = peer.request().await;
    assert_eq!(read["op"], "memory.read");
    assert_eq!(read["args"]["address"], "0x20000010");
    peer.send(json!({"id":read["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
        "result":{"memory":[{"begin":"0x20000010","offset":"0","end":"0x20000020","contents":"2a000000"}]}})).await;
    finish(&mut w).await;
    let m::PanelStatus::Ready {
        data: m::InspectionData::Memory(blocks),
        context,
    } = w.state.model.panel(panel).unwrap().status()
    else {
        panic!("{:?}", w.state.model.panel(panel));
    };
    assert_eq!(blocks[0].image_id.as_deref(), Some("boot"));
    assert_eq!(context.selection.frame, 7);
    connection.close().await;
}

#[tokio::test]
async fn rtos_activity_uses_backend_address_and_fences_cached_discovery() {
    let mut worker = worker().await;
    let role = "control".into();
    let connection = worker.state.model.connection().unwrap();
    let core = &connection.cores()[&role];
    let mut inventory = crate::RtosInventory {
        role: role.clone(),
        halt: crate::RtosHalt { session_id: connection.session_id().into(), incarnation: connection.incarnation(),
            stop_id: core.stop_id, source_revision: core.source_revision },
        identities: core.artifacts.clone(), stack_usage: false, generation: 1,
        result: std::sync::Arc::new(serde_json::from_value(json!({
            "kernel":"zephyr", "layout":"cortex-m", "scheduler_running":true, "scheduler_suspended":false,
            "tasks":[], "truncated":false, "stack_fill":false, "stack_fill_reason":"", "notes":[],
            "pointer_address":"0x20000010", "roster_changes_on_write":true,
            "switch_expression":"_kernel.cpus[0].current", "reads":1,"bytes":4,"elapsed_ms":1
        })).unwrap()),
    };
    let binding = inventory.activity_binding(Some(connection), &role).unwrap();
    assert!(inventory.activity_binding(Some(connection), &"worker".into()).is_none());
    assert!(binding.current(Some(connection), &role));
    assert!(!binding.current(Some(connection), &"worker".into()));
    assert_eq!(binding.range(10).address, "0x20000010");
    assert_eq!(binding.range(10).length, 4);
    // The same image's pointer location survives another halt; inventories do not.
    inventory.halt.stop_id += 1;
    assert!(!inventory.halt.current(Some(connection), &role));
    assert_eq!(inventory.activity_binding(Some(connection), &role), Some(binding.clone()));
    inventory.identities.insert("app".into(), "changed-content".into());
    assert!(inventory.activity_binding(Some(connection), &role).is_none());
    inventory.identities = core.artifacts.clone();
    inventory.halt.source_revision += 1;
    assert!(inventory.activity_binding(Some(connection), &role).is_none());
    inventory.halt.source_revision -= 1;
    inventory.halt.incarnation += 1;
    assert!(inventory.activity_binding(Some(connection), &role).is_none());
    worker.state.model.disconnect();
    assert!(!binding.current(worker.state.model.connection(), &role));
    worker.state.status(fixture::status(0)).unwrap();
    assert!(!binding.current(worker.state.model.connection(), &role));
}

#[tokio::test]
async fn embassy_slots_use_distinct_validated_probe_ranges_and_exact_state_words() {
    let worker = worker().await;
    let role: m::config::CoreRole = "control".into();
    let connection = worker.state.model.connection().unwrap();
    let core = &connection.cores()[&role];
    let image = core.artifacts.keys().next().unwrap().0.clone();
    let task = |name: &str, owner: &str, address: &str| json!({
        "address":"0x20000020", "name":name, "state":"unknown", "current":false, "notifications":[], "warnings":[],
        "slot_watch":{"image_id":owner,"address":address,"spawned_mask":1,"queued_mask":256}
    });
    let mut inventory = crate::RtosInventory {
        role: role.clone(), identities: core.artifacts.clone(), stack_usage: false, generation: 1,
        halt: crate::RtosHalt { session_id: connection.session_id().into(), incarnation: connection.incarnation(),
            stop_id: core.stop_id, source_revision: core.source_revision },
        result: std::sync::Arc::new(serde_json::from_value(json!({
            "kernel":"embassy", "layout":"task-pool", "scheduler_running":false, "scheduler_suspended":false,
            "tasks":[task("blink[0]", &image, "0x20000038"), task("blink[1]", &image, "0x20000058"),
                     task("other", "unloaded", "0x20000078"), task("misaligned", &image, "0x20000099")],
            "truncated":false, "stack_fill":false, "stack_fill_reason":"", "notes":[], "pointer_address":"0x00000000",
            "roster_changes_on_write":false, "switch_expression":"", "reads":4,"bytes":16,"elapsed_ms":1
        })).unwrap()),
    };
    assert!(inventory.activity_binding(Some(connection), &role).is_none());
    let bindings = inventory.activity_bindings(Some(connection), &role);
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].range(17).address, "0x20000038");
    assert_eq!(bindings[1].range(17).interval_ms, Some(17));
    assert_eq!(bindings[1].range(17).label.as_deref(), Some("blink[1]"));
    let slot = bindings[1].slot.as_ref().unwrap();
    for (raw, label) in [(0, "Free"), (1, "Spawned"), (256, "Free (queued)"), (257, "Queued"),
                         (2, "Unknown"), (0x200, "Unknown"), (0x10001, "Unknown")] {
        assert_eq!(slot.label(raw), label);
    }
    inventory.halt.incarnation += 1;
    assert!(inventory.activity_bindings(Some(connection), &role).is_empty());
}

#[tokio::test]
async fn rtos_raw_samples_feed_enum_series_without_stealing_symbol_values() {
    let worker = worker().await;
    let role = "control".into();
    let connection = worker.state.model.connection().unwrap();
    let context = worker.symbol_context(&role).unwrap();
    let binding = crate::rtos::RtosActivityBinding { slot: None, context: context.clone(),
        incarnation: connection.incarnation(), address: 0x2000_0010 };
    let intent = SymbolWatch { rtos: Some(binding), peripheral: None,
        image: "app".into(), elf: "app.elf".into(), name: "RTOS activity".into(),
        scalar: Some(crate::ScalarType::U32), interval_ms: 10, event_interval_ms: 50,
        enabled: true, source: crate::WatchSource::Poll, graph: true };
    let mut watches = LiveWatches { context: Some(context), activity: Some(activity()),
        rows: vec![WatchRow { intent, value: None, series: Default::default(), hardware_value: None }],
        ..Default::default() };
    let mut reading = sample("app", 1);
    watches.sample("watch-1", &reading, Some(connection));
    assert!(watches.rows[0].value.is_none());
    reading.sequence = 2;
    reading.values[0].symbol = None;
    reading.values[0].contents = "00100020".into();
    watches.sample("watch-1", &reading, Some(connection));
    assert_eq!(watches.rows[0].value.as_ref().unwrap().value.scalar.as_ref().unwrap().value, 0x2000_1000u32 as f64);
    reading.sequence = 3;
    reading.values[0].address = "0x20000014".into();
    watches.sample("watch-1", &reading, Some(connection));
    assert_eq!(watches.rows[0].value.as_ref().unwrap().sample.sequence, 2);
    reading.sequence = 4;
    reading.values[0].address = "0x20000010".into();
    reading.values[0].contents = "bad".into();
    watches.sample("watch-1", &reading, Some(connection));
    assert!(watches.rows[0].value.as_ref().unwrap().value.scalar.is_none());
}

#[tokio::test]
async fn a_changed_setup_tells_the_views_that_their_symbol_lists_are_gone() {
    let mut worker = worker().await;
    worker.state.model.disconnect();
    let revision = worker.state.view.symbols_revision;
    let mut setup = worker.state.setup.clone();
    worker.prepare_configuration(setup.clone()).await.unwrap();
    assert_eq!(worker.state.view.symbols_revision, revision, "nothing changed");

    setup.session.cores[0].images[0].elf = "another.elf".into();
    worker.prepare_configuration(setup).await.unwrap();
    assert!(worker.state.view.symbols.is_empty());
    assert_ne!(worker.state.view.symbols_revision, revision);
}
