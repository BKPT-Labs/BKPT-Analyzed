// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{config::*, reads::ReadReply, state::State};
use bkpt_client::{
    protocol::{self as p, results as r},
    *,
};
use bkpt_debug_model::{self as m, config::*};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn setup() -> Setup {
    Setup { launch_artifacts: None, app_toolkit: None, app_tools: Default::default(), app_simulators: Vec::new(), probes: Default::default(), record_sessions: false, record_full_stack_frames: false, record_rtos_tasks: false, record_instruction_trace: false, root: std::env::temp_dir(), session: serde_json::from_value(json!({"schemaVersion":1,"cores":[
        {"role":"control","label":"Control","primaryImage":"app","images":[{"id":"boot","elf":"boot.elf"},{"id":"app","elf":"app.elf"}]},
        {"role":"worker","label":"Worker","primaryImage":"app","images":[{"id":"boot","elf":"peer/boot.elf"},{"id":"app","elf":"peer/app.elf"}]}]})).unwrap(),
        local: serde_json::from_value(json!({"schemaVersion":1,"cores":{"control":{"endpoint":"ap0"},"worker":{"endpoint":"ap3"}}})).unwrap() }
}

#[test]
fn secure_and_nonsecure_images_keep_domains_and_artifact_overrides_on_one_core() {
    let mut setup = setup();
    setup.session.cores.truncate(1);
    setup.local.cores.remove(&"worker".into());
    setup.local.hardware.serial = "fixture".into();
    let dir = std::env::temp_dir().join(format!("bkpt-security-images-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    setup.root = dir.clone();
    for (index, security) in ["secure", "non_secure"].into_iter().enumerate() {
        let image = &mut setup.session.cores[0].images[index];
        image.extra.insert("security".into(), json!(security));
        let path = dir.join(format!("{security}.elf"));
        std::fs::write(&path, b"fixture").unwrap();
        setup.local.cores.get_mut(&"control".into()).unwrap().image_paths
            .insert(image.id.clone(), path.to_string_lossy().into_owned());
    }
    let config = serde_json::to_value(setup.attach_config().unwrap()).unwrap();
    let images = config["cores"][0]["images"].as_array().unwrap();
    assert_eq!(images[0]["security"], "secure");
    assert_eq!(images[1]["security"], "non_secure");
    assert_eq!(images[0]["id"], "boot");
    assert_eq!(images[1]["id"], "app");
    assert!(images[0]["elf"].as_str().unwrap().ends_with("secure.elf"));
    assert!(images[1]["elf"].as_str().unwrap().ends_with("non_secure.elf"));
    for name in ["secure.elf", "non_secure.elf"] { std::fs::remove_file(dir.join(name)).unwrap(); }
    std::fs::remove_dir(dir).unwrap();
}
pub(crate) fn core(endpoint: &str, running: bool) -> Value {
    json!({"core_id":endpoint,"state":if running {"running"} else {"halted"},"state_revision":if running {8} else {7},"stop_id":3,
        "elf":"app.elf","source_revision":2,"symbols_loaded":true,
        "image_set":{"primary_image":"app","images":[{"id":"boot","elf":"boot.elf"},{"id":"app","elf":"app.elf"}]},
        "image_identities":{"boot":format!("{endpoint}-boot-build"),"app":format!("{endpoint}-app-build")}})
}
pub(crate) fn status(sequence: u64) -> Reply<r::SessionStatus> {
    Reply { order: 0, event_sequence: sequence, wire_bytes: 0, session_id: None, scope: None, state_revision: None, stop_id: None,
        result: serde_json::from_value(json!({"session_id":"session","state":"open","probe":{"kind":"stlink","serial":"fixture"},
            "cores":[core("ap0",false),core("ap3",false)],"launch":{"state":"idle"},
            "capabilities":{"target_reset_reason":"","after":["halt"],"report":{"target":{},"cores":[]}}})).unwrap() }
}

#[test]
fn start_and_attach_keep_multi_image_launch_and_cleanup_policies_separate() {
    use crate::SessionMode;
    let mut setup = setup();
    let dir = std::env::temp_dir().join(format!("bkpt-start-policy-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("peer")).unwrap();
    setup.root = dir.clone();
    setup.local.hardware.serial = "fixture".into();
    setup.local.hardware.leave_halted = true;
    setup.session.cores[1].run_to = Some(RunTo {
        image_id: "boot".into(),
        symbol: "boot_entry".into(),
        extra: Default::default(),
    });
    for core in &setup.session.cores {
        for image in &core.images {
            std::fs::write(dir.join(&image.elf), b"fixture").unwrap();
        }
    }
    let start = serde_json::to_value(setup.open_config(SessionMode::Start).unwrap()).unwrap();
    assert_eq!(start["mode"], "launch");
    assert_eq!(start["cores"][0]["launch"]["mode"], "reset");
    assert_eq!(
        start["cores"][1]["launch"],
        json!({"mode":"run_to","symbol":"boot_entry","image_id":"boot"})
    );
    assert_eq!(start["cores"][1]["images"].as_array().unwrap().len(), 2);
    let attach = serde_json::to_value(setup.open_config(SessionMode::Attach).unwrap()).unwrap();
    assert_eq!(attach["mode"], "attach");
    assert_eq!(attach["after"], "halt");
    assert_eq!(attach["on_attach"], "halt");
    assert!(attach.get("recording").is_none());
    setup.record_sessions = true;
    let recorded = serde_json::to_value(setup.open_config(SessionMode::Attach).unwrap()).unwrap();
    assert_eq!(recorded["recording"]["directory"], json!(dir.join(".bkpt/sessions")));
    for core in &setup.session.cores {
        for image in &core.images {
            std::fs::remove_file(dir.join(&image.elf)).unwrap();
        }
    }
    std::fs::remove_dir(dir.join("peer")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
pub(crate) async fn state() -> State {
    // Negotiate the production capability schema, rather than copying a fake one.
    let (ours, peer) = tokio::io::duplex(p::MAX_MESSAGE_BYTES * 2);
    let (read, write) = tokio::io::split(ours);
    let connecting = tokio::spawn(connect(read, write, Options::default()));
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read).lines();
    write
        .write_all(format!("{}\n", p::hello()).as_bytes())
        .await
        .unwrap();
    let init: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    write.write_all(format!("{}\n", json!({"id":init["id"],"ok":true,"result":{"initialized":true,"capabilities":p::operations()}})).as_bytes()).await.unwrap();
    let connection = connecting.await.unwrap().unwrap();
    let mut state = State::new(setup()).unwrap();
    state.new_transport(connection.client.capabilities().clone());
    state.status(status(0)).unwrap();
    connection.close().await;
    state
}
fn diagnostic(sequence: u64) -> Event {
    Event { order: sequence, sequence, body: EventBody::Diagnostic(Box::new(serde_json::from_value(json!({
        "type":"event","event":"diagnostic","seq":sequence.to_string(),"session_id":"session","source":"test","message":"observed"})).unwrap())) }
}

#[tokio::test]
async fn interleaved_recorder_bytes_stay_with_their_activity() {
    let mut state = state().await;
    let receiver = |state: &mut State, role: &str, id: &str| {
        let (sink, receiver) = std::sync::mpsc::channel();
        state.recorders.insert(id.into(), crate::state::RecorderLink {
            role: role.into(), owner: role.into(), sink, delivered: 0, stop_retry: None,
        });
        receiver
    };
    let first = receiver(&mut state, "control", "rec-a");
    let second = receiver(&mut state, "worker", "rec-b");
    for (seq, activity, core, byte) in [(1_u64, "rec-a", "ap0", "aa"), (2, "rec-b", "ap3", "bb")] {
        let body = serde_json::from_value(json!({
            "type":"event", "event":"recorder_bytes", "seq":seq.to_string(), "session_id":"session",
            "activity_id":activity, "sequence":1, "core_id":core, "core_state":"halted",
            "state_revision":1, "stop_id":7, "offset":0, "data":byte, "dropped_packets":0
        })).unwrap();
        let event = Event { order: seq, sequence: seq, body: EventBody::Recorder(Box::new(body)) };
        state.event(event.clone()).unwrap();
        assert_eq!(state.event(event).unwrap_err(), "Repeated Toolkit event sequence");
    }
    for (rx, expected) in [(first, 0xaa), (second, 0xbb)] {
        assert!(matches!(rx.try_recv(), Ok(crate::RecorderEvent::Bytes { data, stop_id: 7, .. }) if data == [expected]));
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn stop_image_follows_source_and_is_cleared_on_run_and_reconnect() {
    let mut state = state().await;
    let role: CoreRole = "control".into();
    let mut stopped = status(0);
    stopped.result.cores[0].stopped = Some(serde_json::from_value(json!({
        "reason":"breakpoint", "pc":"0x8000020", "function":"main",
        "source":{"file":"boot.c","line":"12"}, "image_id":"boot"
    })).unwrap());
    state.status(stopped.clone()).unwrap();
    assert_eq!(state.view.stopped_images[&role], "boot");
    assert_eq!(state.view.locations[&role].path, "boot.c");
    state.event(running(1)).unwrap();
    assert!(!state.view.stopped_images.contains_key(&role));
    assert!(!state.view.locations.contains_key(&role));
    stopped.event_sequence = 1;
    stopped.result.cores[0].state_revision = 9;
    stopped.result.cores[0].stop_id = 4;
    stopped.result.cores[0].stopped.as_mut().unwrap().image_id = Some("app".into());
    stopped.result.cores[0].stopped.as_mut().unwrap().source.file = Some("app.c".into());
    state.status(stopped).unwrap();
    assert_eq!(state.view.stopped_images[&role], "app");
    state.status(status(1)).unwrap();
    assert!(state.view.stopped_images.is_empty());
}
fn running(sequence: u64) -> Event {
    Event { order: sequence, sequence, body: EventBody::Core(Box::new(serde_json::from_value(json!({
        "type":"event","event":"running","seq":sequence.to_string(),"session_id":"session","core":core("ap0",true)})).unwrap())) }
}
pub(crate) fn request(
    state: &mut State,
    panel: u64,
    role: &str,
    frame: u32,
) -> m::InspectionRequest {
    state
        .model
        .pin(
            m::PanelId(panel),
            m::Selection {
                core_role: role.into(),
                image_id: None,
                frame,
                saved_context: None,
            },
        )
        .unwrap();
    let effects = state
        .model
        .inspect(m::PanelId(panel), m::InspectionQuery::Locals)
        .unwrap();
    effects
        .into_iter()
        .find_map(|e| {
            if let m::Effect::Inspect(r) = e {
                Some(*r)
            } else {
                None
            }
        })
        .unwrap()
}
pub(crate) fn reply(request: &m::InspectionRequest, sequence: u64, frame: u32) -> ReadReply {
    ReadReply {
        sequence,
        session: Some("session".into()),
        scope: Some(p::Scope {
            core_id: request.context.endpoint.clone(),
            context_id: None,
        }),
        revision: Some(7),
        stop: Some(3),
        inspection: Some(r::InspectionFrame {
            frame,
            thread_id: "1".into(),
            source_revision: 2,
        }),
        data: m::InspectionData::Variables(vec![m::Variable { presentation: None, expression: None,
            name: "x".into(),
            value: format!("frame-{frame}"),
            type_name: Some("int".into()),
            argument: false,
            child_expression: Some("x".into()),
        }]),
    }
}
pub(crate) fn ready(state: &State, id: u64) -> bool {
    matches!(
        state.model.panel(m::PanelId(id)).unwrap().status(),
        m::PanelStatus::Ready { .. }
    )
}

#[tokio::test]
async fn actual_reply_frames_and_watermarks_fence_independent_panels() {
    let mut state = state().await;
    let a = request(&mut state, 1, "control", 0);
    let b = request(&mut state, 2, "control", 1);
    assert!(state.read(&a, reply(&a, 1, 0)).is_err());
    state.event(diagnostic(1)).unwrap();
    assert!(state.read(&b, reply(&b, 1, 1)).unwrap());
    assert!(state.read(&a, reply(&a, 1, 0)).unwrap());
    assert!(ready(&state, 1) && ready(&state, 2));
    let next = request(&mut state, 1, "control", 0);
    assert!(!state.read(&next, reply(&next, 1, 1)).unwrap());
    assert!(!ready(&state, 1) && ready(&state, 2));
}

#[tokio::test]
async fn reordered_delivery_and_late_snapshots_replay_the_real_event_sequence() {
    let mut state = state().await;
    state.event(running(2)).unwrap();
    assert_eq!(state.sequence, 0);
    state.event(diagnostic(1)).unwrap();
    assert_eq!(state.sequence, 2);
    state.status(status(1)).unwrap();
    let connection = state.model.connection().unwrap();
    assert_eq!(connection.sequence(), 2);
    assert!(connection.synchronized());
    assert_eq!(
        connection.cores()[&"control".into()].state,
        m::RunState::Running
    );
    assert_eq!(
        connection.cores()[&"worker".into()].state,
        m::RunState::Halted
    );
}

#[tokio::test]
async fn resume_and_reconnect_discard_old_reads_without_disturbing_the_peer() {
    let mut state = state().await;
    let a = request(&mut state, 1, "control", 0);
    let b = request(&mut state, 2, "worker", 1);
    assert!(state.read(&b, reply(&b, 0, 1)).unwrap());
    state.event(running(1)).unwrap();
    assert!(!state.read(&a, reply(&a, 1, 0)).unwrap());
    assert!(ready(&state, 2));
    state.model.disconnect();
    state.status(status(1)).unwrap();
    assert!(!state.read(&a, reply(&a, 1, 0)).unwrap());
    assert!(!ready(&state, 2));
}

#[tokio::test]
async fn malformed_success_and_late_failure_cannot_repaint_a_new_request() {
    let mut state = state().await;
    let old = request(&mut state, 1, "control", 0);
    let new = request(&mut state, 1, "control", 1);
    assert!(!state.model.fail_read(old.id, "late error".into()));
    let mut bad = reply(&new, 0, 1);
    bad.inspection.as_mut().unwrap().source_revision = 9;
    assert!(state.read(&new, bad).is_err());
    let mut bad = reply(&new, 0, 1);
    bad.inspection = None;
    assert!(state.read(&new, bad).is_err());
    assert!(state.read(&new, reply(&new, 0, 1)).unwrap());
}

#[test]
fn saved_settings_that_nothing_uses_any_more_are_read_kept_and_never_sent() {
    let mut setup = setup();
    let mut saved = serde_json::to_value(&setup.local).unwrap();
    for (key, value) in [("probeKind", "jlink"), ("serial", "chosen"), ("device", "STM32H755ZI_M7"), ("gdbserver", "old-server")] {
        saved["hardware"][key] = value.into();
    }
    setup.local = serde_json::from_value(saved.clone()).unwrap();
    setup.effective_config().unwrap();
    let probe = setup.probe().unwrap();
    assert_eq!((probe.serial.as_str(), probe.device), ("chosen", None));
    let again = serde_json::to_value(&setup.local).unwrap();
    assert_eq!(again["hardware"]["device"], "STM32H755ZI_M7");
    assert_eq!(again["hardware"]["gdbserver"], "old-server");
}

#[test]
fn bindings_reject_ambiguous_endpoints() {
    let mut setup = setup();
    setup
        .local
        .cores
        .get_mut(&CoreRole("worker".into()))
        .unwrap()
        .endpoint = Some("ap0".into());
    assert!(setup.effective_config().is_err());
}

#[test]
fn newer_architecture_settings_round_trip_without_becoming_cortex_m() {
    let mut setup = setup();
    setup.local.hardware.architecture = "riscv".into();
    setup.local.hardware.probe_kind = "ftdi".into();
    setup.local.hardware.board = "fpga-board".into();
    setup
        .local
        .cores
        .get_mut(&CoreRole("control".into()))
        .unwrap()
        .endpoint = Some("hart:0".into());
    setup
        .local
        .cores
        .get_mut(&CoreRole("worker".into()))
        .unwrap()
        .endpoint = Some("hart:1".into());
    setup.effective_config().unwrap();
    let restored: LocalBindings =
        serde_json::from_value(serde_json::to_value(&setup.local).unwrap()).unwrap();
    assert_eq!(restored, setup.local);
    let dir =
        std::env::temp_dir().join(format!("bkpt-architecture-contract-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("peer")).unwrap();
    setup.root = dir.clone();
    setup.local.hardware.serial = "fixture-ftdi".into();
    for core in &setup.session.cores {
        for image in &core.images {
            std::fs::write(dir.join(&image.elf), b"fixture").unwrap();
        }
    }
    let wire = serde_json::to_value(setup.attach_config().unwrap()).unwrap();
    assert_eq!(wire["arch"], "riscv");
    assert_eq!(wire["probe"]["kind"], "ftdi");
    assert_eq!(wire["probe"]["board"], "fpga-board");
    assert_eq!(wire["cores"][0]["id"], "hart:0");
    assert_eq!(wire["cores"][1]["images"].as_array().unwrap().len(), 2);
    setup.local.hardware.architecture = "future-arch".into();
    assert!(setup.attach_config().unwrap_err().contains("future-arch"));
    setup.local.hardware.architecture = "riscv".into();
    setup.local.hardware.probe_kind = "cmsis-dap".into();
    assert!(setup.attach_config().unwrap_err().contains("cmsis-dap"));
    for core in &setup.session.cores {
        for image in &core.images {
            std::fs::remove_file(dir.join(&image.elf)).unwrap();
        }
    }
    std::fs::remove_dir(dir.join("peer")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn single_core_session_keeps_images_and_filters_only_breakpoint_targets() {
    let mut setup = setup();
    setup.session.breakpoints = serde_json::from_value(json!([
        {"id":"both", "source":"main.c", "line":8, "targets":[
            {"coreRole":"control", "imageId":"boot"}, {"coreRole":"worker", "imageId":"app"}]},
        {"id":"peer", "source":"main.c", "line":9, "targets":[{"coreRole":"worker", "imageId":"boot"}]}
    ])).unwrap();
    let original = setup.clone();
    let one = setup.for_core(Some(&"control".into())).unwrap();
    assert_eq!(one.session.cores.len(), 1);
    assert_eq!(one.session.cores[0], setup.session.cores[0]);
    assert_eq!(one.local.cores.len(), 1);
    assert_eq!(one.session.breakpoints.len(), 1);
    assert_eq!(one.session.breakpoints[0].targets.len(), 1);
    assert_eq!(one.session.breakpoints[0].targets[0].image_id.0, "boot");
    assert_eq!(setup, original);
    assert_eq!(setup.for_core(None).unwrap(), original);
    assert!(setup.for_core(Some(&"unknown".into())).is_err());
}
