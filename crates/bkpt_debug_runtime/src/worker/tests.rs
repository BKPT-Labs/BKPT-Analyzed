// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{tests as fixture, GroupAction};
use serde_json::{json, Value};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};

mod source_breakpoints;
mod connection_recovery;
mod build_launch;
mod saved_breakpoints;
mod value_actions;
mod breakpoint_refresh;
mod symbols;
mod capture;
mod peripherals;
mod presentation;
mod security;
mod fault;
mod recordings;
mod agent;
mod agent_operations;

fn history_capture(worker: &mut Worker) -> &mut crate::HistoryCapture {
    worker.state.view.history.capture_mut(&"control".into())
}

#[tokio::test]
async fn agent_catalog_reuses_connected_transport_without_target_commands_or_control_changes() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let previous_control = format!("{:?}", worker.state.view.control);
    let previous_session = worker.state.view.session_epoch;
    let directory = worker.state.view.toolkit_operations.clone();
    let (reply, result) = tokio::sync::oneshot::channel();
    worker.command(Command::LoadAgentCatalog(reply)).await.unwrap();
    result.await.unwrap().unwrap();
    assert_eq!(format!("{:?}",worker.state.view.control),previous_control);
    assert_eq!(worker.state.view.session_epoch,previous_session);
    assert!(std::sync::Arc::ptr_eq(&directory,&worker.state.view.toolkit_operations));
    assert!(tokio::time::timeout(Duration::from_millis(25),peer.lines.next_line()).await.is_err());
}

#[tokio::test]
async fn agent_catalog_does_not_start_a_transport_while_busy_or_after_cancellation() {
    let mut worker = worker().await;
    worker.state.view.toolkit_operations = Default::default();
    worker.state.view.busy = Some("Opening session".into());
    let (reply, result) = tokio::sync::oneshot::channel();
    worker.command(Command::LoadAgentCatalog(reply)).await.unwrap();
    assert!(result.await.unwrap().unwrap_err().contains("busy"));
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.state.view.busy = None;
    worker.state.view.phase = Phase::Idle;
    let revision = worker.updates.borrow().presentation_revision;
    let (reply, result) = tokio::sync::oneshot::channel();
    drop(result);
    worker.command(Command::LoadAgentCatalog(reply)).await.unwrap();
    assert!(worker.process.is_none());
    assert!(worker.state.view.toolkit_operations.is_empty());
    assert_eq!(worker.updates.borrow().presentation_revision,revision);
    assert!(worker.state.view.busy.is_none());
    assert!(tokio::time::timeout(Duration::from_millis(25),peer.lines.next_line()).await.is_err());
}

#[tokio::test]
async fn discovery_survives_an_epoch_change_but_debug_commands_remain_fenced() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let previous_epoch = worker.state.view.session_epoch;
    worker.state.view.session_epoch += 1;
    let (reply, result) = tokio::sync::oneshot::channel();
    worker.command_at(previous_epoch,Command::LoadAgentCatalog(reply)).await.unwrap();
    result.await.unwrap().unwrap();
    assert_eq!(worker.updates.borrow().session_epoch,previous_epoch+1);
    worker.command_at(previous_epoch,Command::RefreshStatus).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(25),peer.lines.next_line()).await.is_err());
}

struct Peer {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
}
impl Peer {
    async fn send(&mut self, value: Value) {
        self.write
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn request(&mut self) -> Value {
        serde_json::from_str(
            &tokio::time::timeout(Duration::from_secs(3), self.lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .unwrap()
    }
    async fn core(&mut self, sequence: u64, endpoint: &str, state: &str, revision: u64) {
        let mut core = fixture::core(endpoint, state == "running");
        core["state"] = json!(state);
        core["state_revision"] = json!(revision);
        core["stop_id"] = json!(if state == "halted" { 4 } else { 3 });
        self.send(json!({"type":"event","event":state,"seq":sequence.to_string(),"session_id":"session","core":core})).await;
    }
    async fn reply(&mut self, request: &Value, endpoint: &str, revision: u64) {
        self.send(
            json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":endpoint},
            "state_revision":revision,"stop_id":4,"result":{"state":"halted"}}),
        )
        .await;
    }
}
async fn transport(exclude: Option<&str>) -> (Connection, Peer) {
    let operations = p::operations().into_iter().filter(|operation| exclude.is_none_or(|exclude| operation["name"] != exclude)).collect();
    transport_directory(operations).await
}
async fn transport_directory(operations: Vec<Value>) -> (Connection, Peer) {
    transport_with(operations, Options::default()).await
}
async fn transport_with(operations: Vec<Value>, options: Options) -> (Connection, Peer) {
    let (ours, peer) = tokio::io::duplex(p::MAX_MESSAGE_BYTES * 2);
    let (read, write) = tokio::io::split(ours);
    let connecting = tokio::spawn(connect(read, write, options));
    let (read, write) = tokio::io::split(peer);
    let mut peer = Peer {
        lines: BufReader::new(read).lines(),
        write,
    };
    peer.send(p::hello()).await;
    let request = peer.request().await;
    peer.send(json!({"id":request["id"],"ok":true,"result":{"initialized":true,"capabilities":operations}})).await;
    (connecting.await.unwrap().unwrap(), peer)
}
#[tokio::test]
async fn the_samples_of_a_starting_trace_fit_while_the_worker_is_busy() {
    let (mut connection, mut peer) = transport_with(p::operations(), super::client_options()).await;
    for sequence in 1..=200 {
        peer.send(json!({"type":"event","event":"activity_samples","seq":sequence.to_string(),"session_id":"session","activity_id":"trace-1","samples":[]})).await;
    }
    peer.send(json!({"type":"event","event":"diagnostic","seq":"201","session_id":"session","source":"etm","message":"after them"})).await;
    let after = tokio::time::timeout(Duration::from_secs(3), connection.events.recv()).await.unwrap().unwrap();
    assert_eq!(after.sequence, 201);
    assert_eq!(*connection.samples.lost.borrow(), 0);
    for sequence in 1..=200 { assert_eq!(connection.samples.try_recv().unwrap().sequence, sequence); }
}
async fn worker() -> Worker {
    let mut state = fixture::state().await;
    state.view.control.establish(crate::DebugActor::Human);
    let (updates, _) = watch::channel(state.snapshot());
    let (_, stop) = watch::channel(false);
    let (_, revocations) = watch::channel(crate::ControlRevocation::default());
    Worker {
        agent_opening: None,
        agent_operation: None,
        revocations,
        agent_resumed: Default::default(),
        agent_takeover: None,
        state,
        launch_setup: None,
        launch_pending: false,
        debug_probe: None,
        symbol_generation: 0,
        transport_generation: 0,
        process: None,
        tasks: JoinSet::new(),
        listings: JoinSet::new(),
        launch_cancel: None,
        reads: BTreeMap::new(),
        waiting: vec![],
        deferred_breakpoints: Default::default(),
        deferred_watches: Default::default(),
        deferred_inspections: Default::default(),
        deferred_recorder_starts: Default::default(),
        deferred_source_reads: Default::default(),
        history_tools: Default::default(),
        updates,
        stop,
        test_client: None,
    }
}
async fn event(worker: &mut Worker, connection: &mut Connection) {
    let event = tokio::time::timeout(Duration::from_secs(3), connection.events.recv())
        .await
        .unwrap()
        .unwrap();
    let effects = worker.state.event(event).unwrap();
    worker.effects(effects);
}
async fn finish(worker: &mut Worker) {
    let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(job.sequence() <= worker.state.sequence);
    worker.finish(job);
    if worker.agent_operation.as_ref().is_some_and(|pending| pending.encoding) {
        let job = tokio::time::timeout(Duration::from_secs(3), worker.tasks.join_next()).await.unwrap().unwrap().unwrap();
        assert!(matches!(job, Job::AgentObservation(..)));
        worker.finish(job);
    }
}

fn source_request(worker: &Worker, ticket: u64) -> crate::SourceBreakpointRequest {
    crate::SourceBreakpointRequest {
        ticket,
        saved_id: None,
        context: crate::SourceContext::capture(worker.state.model.connection().unwrap(), &"control".into(), "app").unwrap(),
        source: m::SourceLocation { path: "shared.c".into(), line: 42 },
        action: crate::SourceBreakpointAction::Add { condition: Some("count > 4".into()) },
    }
}

#[tokio::test]
async fn source_breakpoint_waits_for_engine_and_rejection_is_core_scoped() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let request = source_request(&worker, 1);
    let role = request.context.role.clone();
    worker.source_breakpoint(request);
    assert!(worker.state.view.source_breakpoints[&role].points.is_empty());
    assert!(matches!(worker.state.view.source_breakpoints[&role].outcome, Some(crate::SourceBreakpointOutcome::Pending(_))));
    let wire = peer.request().await;
    assert_eq!(wire["op"], "breakpoint.add");
    assert_eq!(wire["scope"]["core_id"], "ap0");
    assert_eq!(wire["args"], json!({"image_id":"app","location":"shared.c:42","condition":"count > 4"}));
    peer.send(json!({"id":wire["id"],"ok":false,"error":{"code":"invalid_argument","message":"No executable code at that line"}})).await;
    finish(&mut worker).await;
    assert!(worker.state.view.source_breakpoints[&role].points.is_empty());
    assert!(matches!(worker.state.view.source_breakpoints[&role].outcome, Some(crate::SourceBreakpointOutcome::Rejected { .. })));
    assert!(!worker.state.view.needs_refresh);
    assert!(!worker.state.view.source_breakpoints.contains_key(&"worker".into()));
    assert!(worker.state.snapshot().controls.cores[&"worker".into()].continue_.enabled);
    connection.close().await;
}

#[tokio::test]
async fn source_breakpoint_confirmed_binding_cannot_cross_image_or_session() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let request = source_request(&worker, 1);
    let role = request.context.role.clone();
    worker.source_breakpoint(request.clone());
    let wire = peer.request().await;
    peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,
        "result":{"breakpoint":{"number":"7","verified":true,"is_pending":false,"enabled":"y","addr":"0x8000100","fullname":"shared.c","line":"42","cond":"count > 4","original-location":"shared.c:42"}}})).await;
    finish(&mut worker).await;
    let point = &worker.state.view.source_breakpoints[&role].points[0];
    assert_eq!(point.image_id.as_deref(), Some("app"));
    assert_eq!(point.status(), m::BreakpointStatus::Conditional);
    let mut wrong_image = request.clone();
    wrong_image.context.image = "boot".into();
    assert!(!wrong_image.context.matches(worker.state.model.connection()));
    worker.state.model.disconnect();
    worker.state.status(fixture::status(0)).unwrap();
    assert!(!request.context.matches(worker.state.model.connection()));
    assert!(worker.state.snapshot().source_breakpoints.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn source_breakpoint_external_list_retains_unknown_image_and_rejects_wrong_reply() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let context = source_request(&worker, 1).context;
    for endpoint in ["ap0", "ap3"] {
        worker.read_source_breakpoints(context.clone()).unwrap();
        let wire = peer.request().await;
        peer.send(json!({"id":wire["id"],"ok":true,"session_id":"session","scope":{"core_id":endpoint},"state_revision":7,"stop_id":3,
            "result":{"breakpoints":[{"number":"9","verified":true,"is_pending":false,"enabled":"n","addr":"0x8000200","fullname":"shared.c","line":"55"}]}})).await;
        finish(&mut worker).await;
        let state = &worker.state.view.source_breakpoints[&context.role];
        if endpoint == "ap0" {
            assert_eq!(state.points[0].status(), m::BreakpointStatus::Disabled);
            assert!(state.points[0].image_id.is_none());
        } else { assert!(state.points.is_empty()); assert!(state.error.is_some()); }
    }
    connection.close().await;
}

#[tokio::test]
async fn source_breakpoint_old_list_cannot_erase_confirmed_mutation_or_image_binding() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let request = source_request(&worker, 1);
    let context = request.context.clone();
    worker.read_source_breakpoints(context.clone()).unwrap();
    let old_list = peer.request().await;
    worker.source_breakpoint(request);
    let add = peer.request().await;
    let point = json!({"number":"7","verified":true,"is_pending":false,"enabled":"y","addr":"0x8000100","fullname":"shared.c","line":"42","original-location":"shared.c:42"});
    peer.send(json!({"id":add["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":{"breakpoint":point}})).await;
    finish(&mut worker).await;
    peer.send(json!({"id":old_list["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":{"breakpoints":[]}})).await;
    finish(&mut worker).await;
    assert_eq!(worker.state.view.source_breakpoints[&context.role].points.len(), 1);
    for image in ["boot", "app"] {
        let next = crate::SourceContext::capture(worker.state.model.connection().unwrap(), &context.role, image).unwrap();
        worker.read_source_breakpoints(next).unwrap();
        let list = peer.request().await;
        peer.send(json!({"id":list["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},"state_revision":7,"stop_id":3,"result":{"breakpoints":[point]}})).await;
        finish(&mut worker).await;
        assert_eq!(worker.state.view.source_breakpoints[&context.role].points[0].image_id.as_deref(), Some("app"), "Switching selection must not relabel or discard confirmed ownership");
    }
    connection.close().await;
}

#[tokio::test]
async fn attach_continues_all_prepared_cores_but_start_keeps_launch_policy() {
    use crate::SessionMode;
    for mode in [
        SessionMode::Start,
        SessionMode::AttachHalted,
        SessionMode::Attach,
    ] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        worker.finish_open(Ok(fixture::status(0)), mode).unwrap();
        if mode == SessionMode::Attach {
            let request = peer.request().await;
            assert_eq!(request["op"], "run.group");
            assert_eq!(request["args"]["action"], "continue");
            assert_eq!(request["args"]["core_ids"], json!(["ap0", "ap3"]));
            assert_eq!(worker.state.execution.active.len(), 2);
        } else {
            assert!(worker.tasks.is_empty());
        }
        worker.tasks.abort_all();
        connection.close().await;
    }
}

#[tokio::test]
async fn delayed_step_keeps_peer_pause_and_same_core_pause_available() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    peer.core(1, "ap3", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker
        .start_run(
            connection.client.clone(),
            "control".into(),
            RunAction::StepInstruction,
        )
        .unwrap();
    let step = peer.request().await;
    assert_eq!(step["op"], "run.step");
    assert_eq!(step["args"]["kind"], "insn");
    assert_eq!(step["scope"]["core_id"], "ap0");
    assert_eq!(step["expected_state_revision"], 7);
    peer.core(2, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    let controls = worker.state.snapshot().controls;
    assert!(worker.state.view.busy.is_none());
    assert!(controls.cores[&"control".into()].pause.enabled);
    assert!(controls.cores[&"worker".into()].pause.enabled);
    assert!(!controls.cores[&"control".into()].step_over.enabled);
    worker
        .start_run(connection.client.clone(), "worker".into(), RunAction::Pause)
        .unwrap();
    let pause = peer.request().await;
    assert_eq!(pause["op"], "run.pause");
    assert_eq!(pause["scope"]["core_id"], "ap3");
    peer.core(3, "ap3", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    peer.reply(&pause, "ap3", 9).await;
    finish(&mut worker).await;
    let controls = worker.state.snapshot().controls;
    assert!(controls.cores[&"worker".into()].continue_.enabled);
    assert_eq!(
        controls.cores[&"control".into()].pending,
        Some(RunAction::StepInstruction)
    );
    peer.core(4, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    peer.reply(&step, "ap0", 9).await;
    finish(&mut worker).await;
    assert!(worker.state.execution.active.is_empty());
    assert!(worker.state.execution.errors.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn execution_replies_and_core_events_can_arrive_in_either_order() {
    for action in [
        RunAction::Continue,
        RunAction::Pause,
        RunAction::StepOver,
        RunAction::StepInto,
        RunAction::StepOut,
        RunAction::StepInstruction,
        RunAction::RunTo {
            image: "app".into(),
            symbol: "main".into(),
        },
    ] {
        for event_first in [false, true] {
            let mut worker = worker().await;
            let (mut connection, mut peer) = transport(None).await;
            let role = "control".into();
            if action == RunAction::Pause {
                peer.core(1, "ap0", "running", 8).await;
                event(&mut worker, &mut connection).await;
            }
            let peer_read = fixture::request(&mut worker.state, 1, "worker", 1);
            assert!(worker
                .state
                .read(
                    &peer_read,
                    fixture::reply(&peer_read, worker.state.sequence, 1)
                )
                .unwrap());
            let before = worker.state.model.connection().unwrap().cores()[&role].clone();
            let sequence = worker.state.sequence + 1;
            let revision = before.state_revision + 1;
            let observed = if matches!(action, RunAction::Continue | RunAction::RunTo { .. }) {
                "running"
            } else {
                "halted"
            };
            worker
                .start_run(connection.client.clone(), role.clone(), action.clone())
                .unwrap();
            let request = peer.request().await;
            if event_first {
                peer.core(sequence, "ap0", observed, revision).await;
                event(&mut worker, &mut connection).await;
            }
            peer.send(json!({"id":request["id"],"ok":true,"session_id":"session",
                "scope":{"core_id":"ap0"},"state_revision":revision,"stop_id":4,
                "result":{"state":observed}}))
                .await;
            finish(&mut worker).await;
            assert!(
                worker.state.view.error.is_none(),
                "{action:?}: {:?}",
                worker.state.view.error
            );
            if !event_first {
                // A valid reply acknowledges the command, but cannot fabricate
                // an observed core state or allow reads at the old revision.
                assert_eq!(worker.state.execution.pending(&role), Some(action.clone()));
                let core = &worker.state.model.connection().unwrap().cores()[&role];
                assert_eq!(core.state_revision, before.state_revision);
                assert_eq!(core.state, before.state);
                assert!(worker.can_read_core(&role).is_err());
                let controls = worker.state.snapshot().controls;
                assert!(!controls.cores[&role].continue_.enabled);
                assert!(!controls.cores[&role].pause.enabled);
                assert!(controls.cores[&"worker".into()].continue_.enabled);
                assert!(fixture::ready(&worker.state, 1));
                peer.core(sequence, "ap0", observed, revision).await;
                event(&mut worker, &mut connection).await;
            }
            assert!(worker.state.execution.pending(&role).is_none());
            assert!(worker.state.execution.needs_refresh.is_empty());
            assert!(worker.can_read_core(&role).is_ok());
            assert_eq!(
                worker.state.snapshot().controls.cores[&role].status,
                observed
            );
            assert!(fixture::ready(&worker.state, 1));
            connection.close().await;
        }
    }
}

#[tokio::test]
async fn source_step_timeout_keeps_pause_only_with_an_observed_running_core() {
    for (running_endpoint, phase, can_pause) in [
        ("ap0", "wait_stop", true),
        ("ap3", "wait_stop", false),
        ("ap0", "gdb_command", false),
    ] {
        let mut worker = worker().await;
        let (mut connection, mut peer) = transport(None).await;
        let role = "control".into();
        worker.start_run(connection.client.clone(), role, RunAction::StepOver).unwrap();
        let request = peer.request().await;
        peer.core(1, running_endpoint, "running", 8).await;
        event(&mut worker, &mut connection).await;
        peer.send(json!({"id":request["id"], "ok":false,
            "error":{"code":"timeout","message":"Step timed out","details":{"phase":phase}}})).await;
        finish(&mut worker).await;
        let controls = worker.state.snapshot().controls;
        let core = &controls.cores[&"control".into()];
        assert_eq!(core.pause.enabled, can_pause);
        assert_eq!(core.needs_refresh, phase != "wait_stop");
        assert!(!core.step_over.enabled);
        if running_endpoint == "ap3" {
            peer.core(2, "ap0", "running", 8).await;
            event(&mut worker, &mut connection).await;
            assert!(worker.state.snapshot().controls.cores[&"control".into()].pause.enabled);
        }
        connection.close().await;
    }
}

#[tokio::test]
async fn step_timeout_after_a_successful_pause_preserves_the_new_halt() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    let role: m::config::CoreRole = "control".into();
    worker.start_run(connection.client.clone(), role.clone(), RunAction::StepOver).unwrap();
    let step = peer.request().await;
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker.start_run(connection.client.clone(), role.clone(), RunAction::Pause).unwrap();
    let pause = peer.request().await;
    peer.core(2, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    peer.reply(&pause, "ap0", 9).await;
    finish(&mut worker).await;
    peer.send(json!({"id":step["id"],"ok":false,"error":{"code":"timeout",
        "message":"Timed out","details":{"phase":"wait_stop"}}})).await;
    finish(&mut worker).await;
    assert!(worker.state.snapshot().controls.cores[&role].step_over.enabled);
    connection.close().await;
}

#[tokio::test]
async fn late_step_reply_cannot_release_a_newer_pause_revision() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    let role: m::config::CoreRole = "control".into();
    worker
        .start_run(connection.client.clone(), role.clone(), RunAction::StepOver)
        .unwrap();
    let step = peer.request().await;
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker
        .start_run(connection.client.clone(), role.clone(), RunAction::Pause)
        .unwrap();
    let pause = peer.request().await;
    // Both replies precede their state events. The older Step completes last.
    peer.reply(&pause, "ap0", 10).await;
    finish(&mut worker).await;
    peer.reply(&step, "ap0", 9).await;
    finish(&mut worker).await;
    assert!(worker.state.view.error.is_none());
    assert_eq!(
        worker.state.execution.awaiting[&role],
        (10, RunAction::Pause)
    );
    // Neither a peer event nor an intermediate revision settles this command.
    peer.core(2, "ap3", "running", 8).await;
    event(&mut worker, &mut connection).await;
    peer.core(3, "ap0", "halted", 9).await;
    event(&mut worker, &mut connection).await;
    assert!(worker.can_read_core(&role).is_err());
    assert_eq!(
        worker.state.execution.pending(&role),
        Some(RunAction::Pause)
    );
    peer.core(4, "ap0", "halted", 10).await;
    event(&mut worker, &mut connection).await;
    assert!(worker.state.execution.pending(&role).is_none());
    assert!(
        worker.state.snapshot().controls.cores[&role]
            .continue_
            .enabled
    );
    connection.close().await;
}

#[tokio::test]
async fn execution_reconciliation_rejects_invalid_reply_identity() {
    for invalid in ["session", "core", "context", "revision"] {
        let mut worker = worker().await;
        let role = "control".into();
        let ticket = worker
            .state
            .execution
            .begin(std::slice::from_ref(&role), &RunAction::Continue);
        let mut reply = Reply {
            wire_bytes: 0,
            order: 1,
            event_sequence: 0,
            session_id: Some("session".into()),
            scope: Some(p::Scope {
                core_id: "ap0".into(),
                context_id: None,
            }),
            state_revision: Some(8),
            stop_id: Some(3),
            result: serde_json::from_value(json!({"state":"running"})).unwrap(),
        };
        match invalid {
            "session" => reply.session_id = Some("another-session".into()),
            "core" => reply.scope.as_mut().unwrap().core_id = "ap3".into(),
            "context" => reply.scope.as_mut().unwrap().context_id = Some("saved".into()),
            "revision" => reply.state_revision = None,
            _ => unreachable!(),
        }
        worker.finish_run(ticket, role.clone(), Some(7), Ok(reply));
        assert!(worker.state.view.error.is_some(), "{invalid}");
        assert!(worker.state.execution.needs_refresh.contains(&role));
        assert!(worker.state.execution.awaiting.is_empty());
        assert!(
            worker.state.snapshot().controls.cores[&"worker".into()]
                .continue_
                .enabled
        );
    }
}

#[tokio::test]
async fn groups_filter_actual_states_and_keep_partial_failures_scoped() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    peer.core(1, "ap3", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker
        .start_group(connection.client.clone(), GroupAction::Continue)
        .unwrap();
    let request = peer.request().await;
    assert_eq!(request["op"], "run.group");
    assert_eq!(request["args"]["core_ids"], json!(["ap0"]));
    assert!(request["scope"].is_null());
    peer.core(2, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    let success = |endpoint: &str, revision: u64| {
        json!({"core_id":endpoint,"ok":true,"response":{
        "session_id":"session","scope":{"core_id":endpoint},"state_revision":revision,"stop_id":3,"result":{"state":"running"}}})
    };
    peer.send(json!({"id":request["id"],"ok":true,"result":{"session_id":"session","action":"continue","complete":true,"cores":[success("ap0",8)]}})).await;
    finish(&mut worker).await;
    worker
        .start_group(connection.client.clone(), GroupAction::Pause)
        .unwrap();
    let request = peer.request().await;
    assert_eq!(request["args"]["core_ids"], json!(["ap0", "ap3"]));
    // The typed client's error envelope has no watermark. Deliver the error
    // before the UI worker consumes the successful peer's queued core event.
    peer.core(3, "ap0", "halted", 9).await;
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"partial_failure","message":"One core refused", "details":{
        "session_id":"session","action":"pause","complete":false,"cores":[success("ap0",9),
        {"core_id":"ap3","ok":false,"error":{"code":"timeout","message":"Pause did not settle"}}]}}})).await;
    finish(&mut worker).await;
    assert!(worker
        .state
        .execution
        .awaiting
        .contains_key(&"control".into()));
    assert!(
        !worker.state.snapshot().controls.cores[&"control".into()]
            .continue_
            .enabled
    );
    event(&mut worker, &mut connection).await;
    let controls = worker.state.snapshot().controls;
    assert!(!worker.state.view.needs_refresh);
    assert!(controls.cores[&"control".into()].continue_.enabled);
    assert!(controls.cores[&"control".into()].error.is_none());
    assert!(controls.cores[&"worker".into()].needs_refresh);
    assert!(controls.cores[&"worker".into()]
        .error
        .as_ref()
        .unwrap()
        .contains("Pause did not settle"));
    assert!(worker.can_read_core(&"control".into()).is_ok());
    assert!(worker.can_read_core(&"worker".into()).is_err());
    let request = fixture::request(&mut worker.state, 1, "control", 0);
    let mut reply = fixture::reply(&request, 3, 0);
    reply.revision = Some(9);
    reply.stop = Some(4);
    assert!(worker.state.read(&request, reply).unwrap());
    assert!(fixture::ready(&worker.state, 1));
    connection.close().await;
}

#[tokio::test]
async fn core_error_preserves_peer_values_and_disabled_controls_explain_why() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(Some("run.step")).await;
    worker
        .state
        .new_transport(connection.client.capabilities().clone());
    let request = fixture::request(&mut worker.state, 1, "worker", 1);
    assert!(worker
        .state
        .read(&request, fixture::reply(&request, 0, 1))
        .unwrap());
    peer.send(json!({"type":"event","event":"core_error","seq":"1","session_id":"session","scope":{"core_id":"ap0"},
        "error":{"code":"timeout","message":"Control core did not answer"}})).await;
    event(&mut worker, &mut connection).await;
    assert!(fixture::ready(&worker.state, 1));
    let controls = worker.state.snapshot().controls;
    assert!(controls.cores[&"control".into()].needs_refresh);
    assert!(!worker.state.view.needs_refresh);
    let peer_controls = &controls.cores[&"worker".into()];
    assert!(peer_controls.continue_.enabled);
    assert!(!peer_controls.step_instruction.enabled);
    assert!(peer_controls
        .step_instruction
        .reason
        .as_ref()
        .unwrap()
        .contains("run.step"));
    assert!(!controls.restart.enabled);
    connection.close().await;
}

#[tokio::test]
async fn waiting_for_boot_is_shown_and_excluded_from_group_commands() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    peer.core(1, "ap3", "waiting-for-boot", 8).await;
    event(&mut worker, &mut connection).await;
    let controls = worker.state.snapshot().controls;
    assert_eq!(controls.cores[&"worker".into()].status, "waiting-for-boot");
    assert!(!controls.cores[&"worker".into()].continue_.enabled);
    assert_eq!(
        worker.state.group_roles(GroupAction::Continue).unwrap(),
        vec![m::config::CoreRole("control".into())]
    );
    assert!(!controls.pause_all.enabled);
    connection.close().await;
}

#[tokio::test]
async fn coalesced_ready_snapshots_keep_the_exact_intent_across_frame_query_and_close() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (updates, mut snapshots) = watch::channel(worker.state.snapshot());
    worker.updates = updates;
    let panel = m::PanelId(11);
    let selection = |frame| m::Selection {
        core_role: "control".into(),
        image_id: None,
        frame,
        saved_context: None,
    };
    for (frame, generation) in [(0, 100), (1, 101)] {
        worker
            .command(Command::InspectAt {
                panel,
                selection: selection(frame),
                query: m::InspectionQuery::Locals,
                generation,
            })
            .await
            .unwrap();
        worker.publish();
        let request = peer.request().await;
        assert_eq!(request["args"]["frame"], frame);
        peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
            "state_revision":7,"stop_id":3,"result":{"variables":[{"name":"x","value":format!("frame-{frame}")}],
                "inspection":{"frame":frame,"thread_id":"1","source_revision":2}}})).await;
        finish(&mut worker).await;
        worker.publish();
        // No receive between Pending and Ready: watch is permitted to deliver
        // only Ready, so observing Pending cannot serve as an intent fence.
        let snapshot = snapshots.borrow_and_update().clone();
        assert_eq!(snapshot.inspection_generations[&panel], generation);
        assert_eq!(snapshot.panels[&panel].selection().frame, frame);
        assert!(matches!(
            snapshot.panels[&panel].status(),
            m::PanelStatus::Ready { .. }
        ));
    }
    let before_close = snapshots.borrow().clone();
    worker.command(Command::ClosePanel(panel)).await.unwrap();
    worker.publish();
    assert!(!worker
        .state
        .view
        .inspection_generations
        .contains_key(&panel));
    worker
        .command(Command::InspectAt {
            panel,
            selection: selection(1),
            query: m::InspectionQuery::Expression("different_query".into()),
            generation: 102,
        })
        .await
        .unwrap();
    worker.publish();
    let request = peer.request().await;
    assert_eq!(request["op"], "variables.children");
    assert_eq!(request["args"]["expression"], "different_query");
    assert_eq!(request["args"]["frame"], 1);
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"expression":"different_query","value":"new query", "total":"1", "from":0,"children":[],
            "inspection":{"frame":1,"thread_id":"1","source_revision":2}}})).await;
    finish(&mut worker).await;
    worker.publish();
    let after_close = snapshots.borrow_and_update().clone();
    assert_eq!(
        before_close.panels[&panel].selection(),
        after_close.panels[&panel].selection()
    );
    assert_ne!(
        before_close.inspection_generations[&panel],
        after_close.inspection_generations[&panel]
    );
    assert_eq!(after_close.inspection_generations[&panel], 102);
    let mut obsolete = after_close.panels[&panel].expansion(0).unwrap();
    obsolete.context.stop_id += 1;
    assert!(worker
        .command(Command::ExpandAt {
            panel,
            expansion: obsolete,
            generation: 103
        })
        .await
        .is_err());
    worker.publish();
    let rejected = snapshots.borrow_and_update().clone();
    assert_eq!(rejected.inspection_generations[&panel], 103);
    assert!(!matches!(
        rejected.panels[&panel].status(),
        m::PanelStatus::Ready { .. }
    ));
    worker
        .command(Command::Pin(panel, selection(1)))
        .await
        .unwrap();
    assert!(!worker
        .state
        .view
        .inspection_generations
        .contains_key(&panel));
    connection.close().await;
}

#[tokio::test]
async fn locals_preserve_argument_and_type_metadata_for_the_requested_frame() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let panel = m::PanelId(42);
    worker.command(Command::InspectAt {
        panel,
        selection: m::Selection {
            core_role: "control".into(), image_id: None, frame: 1, saved_context: None,
        },
        query: m::InspectionQuery::Locals,
        generation: 1,
    }).await.unwrap();
    let request = peer.request().await;
    assert_eq!(request["args"]["frame"], 1);
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"variables":[{"name":"input","value":"107","type":"uint32_t","arg":"1"}],
            "inspection":{"frame":1,"thread_id":"1","source_revision":2}}})).await;
    finish(&mut worker).await;
    let m::PanelStatus::Ready { context, data: m::InspectionData::Variables(values) } =
        worker.state.model.panel(panel).unwrap().status() else { panic!("Expected locals reply") };
    assert_eq!(context.selection.frame, 1);
    assert_eq!(values[0].type_name.as_deref(), Some("uint32_t"));
    assert!(values[0].argument);
    assert_eq!(values[0].value, "107");
}

#[tokio::test]
async fn variable_pages_preserve_offset_metadata_and_selected_frame() {
    let mut worker = worker().await;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let panel = m::PanelId(43);
    worker.command(Command::InspectAt {
        panel,
        selection: m::Selection {
            core_role: "control".into(), image_id: None, frame: 1, saved_context: None,
        },
        query: m::InspectionQuery::ChildrenPage { expression: "array".into(), from: 32 },
        generation: 1,
    }).await.unwrap();
    let request = peer.request().await;
    assert_eq!(request["args"]["frame"], 1);
    assert_eq!(request["args"]["from"], 32);
    assert_eq!(request["args"]["limit"], 32);
    peer.send(json!({"id":request["id"],"ok":true,"session_id":"session","scope":{"core_id":"ap0"},
        "state_revision":7,"stop_id":3,"result":{"expression":"array","total":"34","from":32,"has_more":"0",
            "children":[{"name":"var1.32","exp":"32","numchild":"1","type":"Item","value":"{...}","path_expression":"array[32]"}],
            "inspection":{"frame":1,"thread_id":"1","source_revision":2}}})).await;
    finish(&mut worker).await;
    let m::PanelStatus::Ready { context, data: m::InspectionData::Children(page) } =
        worker.state.model.panel(panel).unwrap().status() else { panic!("Expected child page") };
    assert_eq!(context.selection.frame, 1);
    assert_eq!(page.from, 32);
    assert!(page.has_more);
    assert_eq!(page.variables[0].type_name.as_deref(), Some("Item"));
    assert_eq!(page.variables[0].child_expression.as_deref(), Some("array[32]"));
}
