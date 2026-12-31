// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{LiveWatches, SymbolWatch, WatchRow, WatchSource};

fn register() -> r::SvdRegister {
    serde_json::from_value(json!({"peripheral":"GPIOA","register":"IDR","description":"Input data","address":"0x48000010",
        "metadata":{"svd":"chip.svd","svd_identity":"content-1","device":"fixture","peripheral":"GPIOA","register":"IDR","size_bits":32,"access":"read-only","read_actions":[]},
        "requires_consent":false,"fields":[]})).unwrap()
}
fn page(identity: &str, next: Option<u32>) -> Value {
    json!({"svd":"chip.svd","svd_identity":identity,"device":"fixture","total":1,"offset":0,"next_offset":next,"registers":[register()]})
}

#[tokio::test]
async fn mixed_symbol_register_requests_preserve_cadence_and_recheck_svd_before_read_consent() {
    for changed in [false, true] {
        let w = worker().await;
        let context = w.symbol_context(&"control".into()).unwrap();
        let options = w.scoped(&"control".into()).unwrap();
        let mut peripheral = SymbolWatch::from_peripheral(&register()).unwrap();
        peripheral.interval_ms = 20;
        peripheral.event_interval_ms = 5;
        peripheral.source = WatchSource::Halt;
        let mut symbol = peripheral.clone();
        symbol.peripheral = None;
        symbol.image = "secure".into();
        symbol.name = "counter".into();
        symbol.interval_ms = 100;
        symbol.event_interval_ms = 20;
        symbol.source = WatchSource::Poll;
        let (connection, mut peer) = transport(None).await;
        let client = connection.client.clone();
        let task = tokio::spawn(async move {
            watches::replace(
                client,
                vec![symbol, peripheral],
                LiveWatches::default(),
                options,
                &context,
                watches::CaptureRequest { settings:Default::default(), channels:Default::default(), hardware_changed:false },
            )
            .await
        });
        let request = peer.request().await;
        assert_eq!(request["op"], "svd.registers");
        let mut result = page("content-1", None);
        if changed {
            result["registers"][0]["requires_consent"] = json!(true);
            result["registers"][0]["metadata"]["read_actions"] = json!(["clear"]);
        }
        peer.send(json!({"id":request["id"],"ok":true,"result":result}))
            .await;
        if !changed {
            let request = peer.request().await;
            assert_eq!(request["op"], "watch.start");
            let args = &request["args"];
            assert_eq!(args["event_interval_ms"], 5);
            assert_eq!(args["allow_side_effects"], true);
            assert!(args.get("ranges").is_none_or(|r| r == &json!([])));
            assert_eq!(args["symbols"][0]["image_id"], "secure");
            assert_eq!(args["symbols"][0]["interval_ms"], 100);
            assert!(!args["symbols"][0]["halted_only"].as_bool().unwrap_or(false));
            assert_eq!(args["peripherals"][0]["svd_identity"], "content-1");
            assert_eq!(args["peripherals"][0]["interval_ms"], 20);
            assert_eq!(args["peripherals"][0]["halted_only"], true);
            peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"test_complete","message":"wire validated"}})).await;
        }
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        assert!(result.error.unwrap().contains(if changed {
            "metadata changed"
        } else {
            "wire validated"
        }));
        connection.close().await;
    }
}
#[test]
fn register_policy_keeps_hardware_observation_available_without_authorizing_reads() {
    let mut row = register();
    let mut watch = SymbolWatch::from_peripheral(&row).unwrap();
    assert!(watch.validate().is_ok());
    row.requires_consent = true;
    row.metadata.as_mut().unwrap().read_actions = vec!["clear".into()];
    watch = SymbolWatch::from_peripheral(&row).unwrap();
    assert!(watch.validate().is_err());
    watch.source = WatchSource::Halt;
    assert!(watch.validate().is_err());
    watch.source = WatchSource::DataWrite;
    assert!(watch.validate().is_ok());
    row.error = Some(p::Error::new("unsafe_read", "write-only"));
    row.metadata.as_mut().unwrap().access = "write-only".into();
    assert!(!SymbolWatch::from_peripheral(&row).unwrap().read_safe());
}
#[tokio::test]
async fn peripheral_pages_are_per_core_and_closed_lanes_do_not_reappear() {
    let mut w = worker().await;
    for role in ["control", "worker"] {
        w.state.setup.local.cores.get_mut(&role.into()).unwrap().svd = Some(format!("{role}.svd"));
    }
    let (connection, mut peer) = transport(None).await;
    w.test_client = Some(connection.client.clone());
    for (panel, role) in [(m::PanelId(1200), "control"), (m::PanelId(1201), "worker")] {
        w.read_peripherals(panel, role.into(), String::new())
            .await
            .unwrap();
        let request = peer.request().await;
        assert_eq!(request["op"], "svd.registers");
        assert!(request["args"]["svd"]
            .as_str()
            .unwrap()
            .ends_with(&format!("{role}.svd")));
        assert!(request.get("scope").is_none_or(Value::is_null));
        if role == "worker" {
            w.command(Command::ClosePanel(panel)).await.unwrap();
        }
        peer.send(json!({"id":request["id"],"ok":true,"result":page("content-1",None)}))
            .await;
        finish(&mut w).await;
    }
    assert_eq!(w.state.view.peripherals.len(), 1);
    assert_eq!(
        w.state.view.peripherals[&m::PanelId(1200)].role.0,
        "control"
    );
    connection.close().await;
}
#[tokio::test]
async fn changing_svd_during_pagination_discards_partial_tree() {
    let mut w = worker().await;
    w.state
        .setup
        .local
        .cores
        .get_mut(&"control".into())
        .unwrap()
        .svd = Some("chip.svd".into());
    let (connection, mut peer) = transport(None).await;
    w.test_client = Some(connection.client.clone());
    w.read_peripherals(m::PanelId(1200), "control".into(), String::new())
        .await
        .unwrap();
    for (identity, next) in [("content-1", Some(1)), ("content-2", None)] {
        let request = peer.request().await;
        peer.send(json!({"id":request["id"],"ok":true,"result":page(identity,next)}))
            .await;
    }
    finish(&mut w).await;
    let catalog = &w.state.view.peripherals[&m::PanelId(1200)];
    assert!(catalog.error.as_ref().unwrap().contains("changed"));
    assert!(catalog.registers.is_empty());
    connection.close().await;
}
#[tokio::test]
async fn register_samples_require_core_activity_and_svd_identity_and_feed_the_same_trace_ring() {
    let w = worker().await;
    let mut intent = SymbolWatch::from_peripheral(&register()).unwrap();
    intent.graph = true;
    let mut watches=LiveWatches {context:Some(w.symbol_context(&"control".into()).unwrap()),rows:vec![WatchRow{intent,value:None,hardware_value:None,series:Default::default()}],
        activity:Some(serde_json::from_value(json!({"activity_id":"watch-1","session_id":"session","core_id":"ap0","kind":"live_memory","state":"running","samples":1,"retained":1,"history_limit":128,"evicted":0,"discarded":0})).unwrap()),..Default::default()};
    let mut sample:r::Sample=serde_json::from_value(json!({"sequence":1,"session_id":"session","core_id":"ap3","state_revision":7,"source_revision":2,
        "elf":"app.elf","core_state":"halted","provenance":"probe-sampled","clock":"host_monotonic","host_begin_us":10,"host_end_us":20,"atomic":false,
        "values":[{"entry_index":0,"interval_ms":100,"host_begin_us":10,"host_end_us":20,"address":"0x48000010","length":4,"contents":"2a000000","peripheral":register().metadata,
            "scalar":{"type":"u32","value":42.0},"read_effects":"none-described"}]})).unwrap();
    watches.sample("watch-1", &sample, w.state.model.connection());
    assert!(watches.rows[0].value.is_none());
    sample.core_id = "ap0".into();
    watches.sample("old-watch", &sample, w.state.model.connection());
    assert!(watches.rows[0].value.is_none());
    sample.values[0].peripheral.as_mut().unwrap().svd_identity = "content-2".into();
    watches.sample("watch-1", &sample, w.state.model.connection());
    assert!(watches.rows[0].value.is_none());
    sample.sequence = 2;
    sample.values[0].peripheral.as_mut().unwrap().svd_identity = "content-1".into();
    watches.sample("watch-1", &sample, w.state.model.connection());
    assert_eq!(watches.rows[0].series.total, 1);
    assert_eq!(
        watches.rows[0]
            .value
            .as_ref()
            .unwrap()
            .value
            .scalar
            .as_ref()
            .unwrap()
            .value,
        42.0
    );
    watches.disconnected();
    assert!(watches.rows[0].value.is_none());
}

#[tokio::test]
async fn dwt_wire_keeps_register_mode_and_tells_the_trace_clock_for_every_core() {
    for endpoint in ["default", "ap0"] {
        let worker=worker().await;
        let context=worker.symbol_context(&"control".into()).unwrap();
        let mut options=worker.scoped(&"control".into()).unwrap();
        options.scope.as_mut().unwrap().core_id=endpoint.into();
        let mut intent=SymbolWatch::from_peripheral(&register()).unwrap();
        intent.source=WatchSource::DataRead;
        let (connection,mut peer)=transport(None).await;
        let client=connection.client.clone();
        let task=tokio::spawn(async move {
            super::super::trace::start(&client,&[intent],&context,&crate::TraceSettings{cpu_hz:170_000_000,trace_hz:170_000_000,swo_hz:10_000_000},&crate::TraceChannels::default(),options).await
        });
        let request=peer.request().await;
        assert_eq!(request["op"],"svd.registers");
        peer.send(json!({"id":request["id"],"ok":true,"result":page("content-1",None)})).await;
        let request=peer.request().await;
        assert_eq!(request["op"],"trace.start");
        assert_eq!(request["args"]["adopt_itm"],false);
        assert_eq!(request["args"]["trace_hz"],170_000_000);
        assert_eq!(request["args"]["swo_hz"],10_000_000);
        assert_eq!(request["args"]["watches"][0]["function"],"data-r");
        assert_eq!(request["args"]["watches"][0]["addr"],"0x48000010");
        peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"test_complete","message":"wire validated"}})).await;
        assert!(task.await.unwrap().unwrap_err().to_string().contains("wire validated"));
        connection.close().await;
    }
}

fn watch_activity(id: &str) -> r::ActivityStatus {
    serde_json::from_value(json!({"activity_id":id,"session_id":"session","core_id":"ap0","kind":"live_memory","state":"running",
        "samples":1,"retained":1,"history_limit":128,"evicted":0,"discarded":0})).unwrap()
}

#[tokio::test]
async fn svd_path_alias_reapply_and_symbol_addition_preserve_register_history() {
    let directory = std::env::temp_dir().join(format!("bkpt-svd-reapply-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("chip.svd");
    std::fs::write(&path, "fixture").unwrap();
    std::fs::write(directory.join("app.elf"), "fixture").unwrap();
    let canonical = std::fs::canonicalize(&path).unwrap();
    let mut register = register();
    register.metadata.as_mut().unwrap().svd = canonical.clone();
    let mut intent = SymbolWatch::from_peripheral(&register).unwrap();
    intent.graph = true;
    let mut w = worker().await;
    let role = "control".into();
    w.state.setup.root = directory.clone();
    w.state.setup.local.cores.get_mut(&role).unwrap().svd = Some(path.to_string_lossy().into_owned());
    let mut series = crate::TraceSeries::default();
    series.push(10, 41.0);
    w.state.view.live_watches.insert(role.clone(), LiveWatches {
        context: Some(w.symbol_context(&role).unwrap()),
        rows: vec![WatchRow { intent: intent.clone(), value: None, hardware_value: None, series }],
        activity: Some(watch_activity("watch-old")),
        last_sequence: 20,
        ..Default::default()
    });
    let (connection, mut peer) = transport(None).await;
    w.test_client = Some(connection.client.clone());
    intent.elf = path.clone();
    w.set_watches(role.clone(), vec![intent.clone()]).unwrap();
    assert!(w.tasks.is_empty(), "A path spelling change must not restart polling");
    assert_eq!(w.state.view.live_watches[&role].rows[0].series.total, 1);
    assert_eq!(w.state.view.live_watches[&role].watch_status(&intent, w.state.model.connection()), "Polling");

    let mut symbol = intent.clone();
    symbol.peripheral = None;
    symbol.image = "app".into();
    symbol.name = "counter".into();
    symbol.elf = directory.join("app.elf");
    symbol.graph = false;
    w.set_watches(role.clone(), vec![intent, symbol]).unwrap();
    assert_eq!(w.state.view.live_watches[&role].rows.len(), 1);
    let request = peer.request().await;
    assert_eq!(request["op"], "svd.registers");
    peer.send(json!({"id":request["id"],"ok":true,"result":{"svd":canonical,"svd_identity":"content-1","device":"fixture",
        "total":1,"offset":0,"next_offset":null,"registers":[register.clone()]}})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.stop");
    assert_eq!(request["args"]["activity_id"], "watch-old");
    let mut stopped = watch_activity("watch-old");
    stopped.state = "stopped".into();
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":stopped})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "watch.start");
    assert_eq!(request["args"]["peripherals"][0]["svd"].as_str(), canonical.to_str());
    assert_eq!(request["args"]["symbols"][0]["image_id"], "app");
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":watch_activity("watch-new")})).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "activity.read");
    register.metadata.as_mut().unwrap().svd = path.clone();
    let sample = json!({"sequence":1,"session_id":"session","core_id":"ap0","state_revision":7,"source_revision":2,
        "elf":"app.elf","core_state":"halted","provenance":"probe-sampled","clock":"host_monotonic","host_begin_us":20,"host_end_us":30,"atomic":false,
        "values":[{"entry_index":0,"interval_ms":100,"host_begin_us":20,"host_end_us":30,"address":"0x48000010","length":4,
            "contents":"2a000000","peripheral":register.metadata,"scalar":{"type":"u32","value":42.0},"read_effects":"none-described"}]});
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","result":{"activity":watch_activity("watch-new"),"samples":[sample],"oldest_sequence":1,"lost_before_cursor":0}})).await;
    finish(&mut w).await;
    let watches = &w.state.view.live_watches[&role];
    assert!(watches.error.is_none(), "{:?}", watches.error);
    assert_eq!(watches.rows.len(), 2);
    assert_eq!(watches.rows[0].intent.elf, canonical);
    assert_eq!(watches.rows[0].series.total, 2);
    assert_eq!(watches.rows[0].value.as_ref().unwrap().value.scalar.as_ref().unwrap().value, 42.0);
    connection.close().await;
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(directory.join("app.elf")).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn register_samples_accept_windows_path_aliases_without_relaxing_svd_identity() {
    let worker = worker().await;
    for (saved, displayed) in [
        (r"\\?\C:\Fixtures\Chip.svd", r"c:/fixtures/chip.SVD"),
        (r"\\?\UNC\SERVER\Fixtures\Chip.svd", r"\\server\fixtures\chip.SVD"),
    ] {
        let mut register = register();
        register.metadata.as_mut().unwrap().svd = saved.into();
        let mut intent = SymbolWatch::from_peripheral(&register).unwrap();
        intent.graph = true;
        let mut display_intent = intent.clone();
        display_intent.elf = displayed.into();
        let mut watches = LiveWatches {
            context: Some(worker.symbol_context(&"control".into()).unwrap()),
            rows: vec![WatchRow { intent, value: None, hardware_value: None, series: Default::default() }],
            activity: Some(watch_activity("watch-1")),
            ..Default::default()
        };
        assert_eq!(watches.watch_status(&display_intent, worker.state.model.connection()), "Polling");
        register.metadata.as_mut().unwrap().svd = displayed.into();
        let mut sample: r::Sample = serde_json::from_value(json!({"sequence":1,"session_id":"session","core_id":"ap0","state_revision":7,"source_revision":2,
            "elf":"app.elf","core_state":"halted","provenance":"probe-sampled","clock":"host_monotonic","host_begin_us":10,"host_end_us":20,"atomic":false,
            "values":[{"entry_index":0,"interval_ms":100,"host_begin_us":10,"host_end_us":20,"address":"0x48000010","length":4,
                "contents":"2a000000","peripheral":register.metadata,"scalar":{"type":"u32","value":42.0},"read_effects":"none-described"}]})).unwrap();
        watches.sample("watch-1", &sample, worker.state.model.connection());
        assert_eq!(watches.rows[0].series.total, 1);
        assert_eq!(watches.rows[0].value.as_ref().unwrap().value.scalar.as_ref().unwrap().value, 42.0);
        let shown = watches.row(&display_intent).expect("the view finds the register it asked for");
        assert_eq!(shown.value.as_ref().unwrap().value.contents, "2a000000");
        sample.sequence += 1;
        sample.values[0].peripheral.as_mut().unwrap().svd_identity = "changed-content".into();
        watches.sample("watch-1", &sample, worker.state.model.connection());
        assert_eq!(watches.rows[0].series.total, 1);
        sample.sequence += 1;
        let metadata = sample.values[0].peripheral.as_mut().unwrap();
        metadata.svd_identity = "content-1".into();
        metadata.svd = r"C:\unrelated\chip.svd".into();
        watches.sample("watch-1", &sample, worker.state.model.connection());
        assert_eq!(watches.rows[0].series.total, 1);
    }
}

#[test]
fn a_watched_register_is_found_through_any_path_to_its_svd() {
    let mut accepted = SymbolWatch::from_peripheral(&register()).unwrap();
    accepted.elf = "project/chip.svd".into();
    let watches = LiveWatches {
        rows: vec![WatchRow { intent: accepted.clone(), value: None, hardware_value: None, series: Default::default() }],
        ..Default::default()
    };
    let mut asked = accepted;
    asked.elf = "project/firmware/../chip.svd".into();
    assert!(watches.row(&asked).is_some(), "the same register of the same SVD");
    let mut changed = asked.clone();
    changed.peripheral.as_mut().unwrap().svd_identity = "content-2".into();
    assert!(watches.row(&changed).is_none(), "an SVD with other content");
    let mut other = asked;
    other.peripheral.as_mut().unwrap().register = "ODR".into();
    assert!(watches.row(&other).is_none(), "another register");
}

#[tokio::test]
async fn rejected_capture_admission_preserves_previous_clock_and_channel_entries() {
    let directory = std::env::temp_dir().join(format!("bkpt-capture-admission-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("chip.svd");
    std::fs::write(&path, "fixture").unwrap();
    for capture in [false, true] {
        for existing in [false, true] {
            let mut w = worker().await;
            let role = "control".into();
            w.state.setup.local.cores.get_mut(&role).unwrap().svd = Some(path.to_string_lossy().into_owned());
            let mut register = register();
            register.metadata.as_mut().unwrap().svd = path.clone();
            let intent = SymbolWatch::from_peripheral(&register).unwrap();
            if existing {
                w.state.view.trace_settings.insert(role.clone(), crate::TraceSettings { cpu_hz:80_000_000, trace_hz:80_000_000, swo_hz:2_000_000 });
                w.state.view.trace_channels.insert(role.clone(), crate::TraceChannels { itm_ports:4, pc_sample_cycles:0, ..Default::default() });
            }
            let prior_settings = w.state.view.trace_settings.clone();
            let prior_channels = w.state.view.trace_channels.clone();
            let settings = crate::TraceSettings { cpu_hz:64_000_000, trace_hz:64_000_000, swo_hz:2_000_000 };
            let command = if capture {
                Command::ConfigureCapture { role:role.clone(), settings, channels:crate::TraceChannels { itm_ports:1, pc_sample_cycles:1024, ..Default::default() }, watches:vec![intent] }
            } else { Command::ConfigureTrace { role:role.clone(), settings, watches:vec![intent] } };
            let (connection, mut peer) = transport(None).await;
            w.test_client = Some(connection.client.clone());
            w.command(command).await.unwrap();
            assert_eq!(w.state.view.trace_settings, prior_settings);
            assert_eq!(w.state.view.trace_channels, prior_channels);
            let request = peer.request().await;
            assert_eq!(request["op"], "svd.registers");
            let mut changed = page("content-2", None);
            changed["registers"][0]["metadata"]["svd_identity"] = json!("content-2");
            peer.send(json!({"id":request["id"],"ok":true,"result":changed})).await;
            finish(&mut w).await;
            assert_eq!(w.state.view.trace_settings, prior_settings);
            assert_eq!(w.state.view.trace_channels, prior_channels);
            let watches = &w.state.view.live_watches[&role];
            assert!(watches.request_error.as_ref().unwrap().contains("metadata changed"));
            assert!(watches.activity.is_none() && watches.hardware.is_none());
            assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err(), "Rejected metadata cannot start or stop acquisition");
            connection.close().await;
        }
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn changed_svd_metadata_rejects_update_before_stopping_existing_activity() {
    let mut w = worker().await;
    let role = "control".into();
    let context = w.symbol_context(&role).unwrap();
    let intent = SymbolWatch::from_peripheral(&register()).unwrap();
    let previous = LiveWatches {
        context: Some(context.clone()),
        rows: vec![WatchRow { intent: intent.clone(), value: None, hardware_value: None, series: Default::default() }],
        activity: Some(watch_activity("watch-old")),
        ..Default::default()
    };
    w.state.view.live_watches.insert(role.clone(), previous.clone());
    w.state.view.live_watches.get_mut(&role).unwrap().pending = true;
    let (connection, mut peer) = transport(None).await;
    let client = connection.client.clone();
    let options = w.scoped(&role).unwrap();
    let captured = context.clone();
    let task = tokio::spawn(async move {
        watches::replace(client, vec![intent], previous, options, &captured,
            watches::CaptureRequest { settings:Default::default(), channels:Default::default(), hardware_changed:false }).await
    });
    let request = peer.request().await;
    assert_eq!(request["op"], "svd.registers");
    let mut changed = page("content-2", None);
    changed["registers"][0]["metadata"]["svd_identity"] = json!("content-2");
    peer.send(json!({"id":request["id"],"ok":true,"result":changed})).await;
    let result = tokio::time::timeout(Duration::from_secs(3), task).await.unwrap().unwrap();
    assert!(result.intents.is_none());
    w.finish_watches(role.clone(), context, result);
    let watches = &w.state.view.live_watches[&role];
    assert_eq!(watches.activity.as_ref().unwrap().activity_id, "watch-old");
    assert_eq!(watches.rows[0].intent.peripheral.as_ref().unwrap().svd_identity, "content-1");
    assert!(watches.error.is_none());
    assert!(watches.request_error.as_ref().unwrap().contains("metadata changed"));
    assert!(!watches.pending);
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err(), "No stop or replacement is sent on rejection");
    connection.close().await;
}
