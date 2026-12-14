// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_client::{
    operations as op,
    protocol::{self, operations as a},
    *,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf},
    task::JoinHandle,
    time::timeout,
};

#[tokio::test]
async fn frame_write_preserves_frame_metadata_and_mutation_revision() {
    let (connection, mut peer) = ready(Options::default()).await;
    let client = connection.client.clone();
    let task = tokio::spawn(async move {
        client
            .call::<op::ExpressionWrite>(
                a::ExpressionWrite {
                    frame: Some(1),
                    image_id: Some("application".into()),
                    expression: "input".into(),
                    value: "9".into(),
                },
                scoped("opaque-core-2"),
            )
            .await
    });
    let request = peer.recv().await;
    assert_eq!(request["op"], "expression.write");
    assert_eq!(request["args"]["frame"], 1);
    assert_eq!(request["args"]["image_id"], "application");
    peer.reply(
        &request,
        json!({"value":"9", "inspection":{"frame":1,"thread_id":"7","source_revision":3}}),
    )
    .await;
    let reply = task.await.unwrap().unwrap();
    assert_eq!(reply.scope.unwrap().core_id, "opaque-core-2");
    assert_eq!(reply.state_revision, Some(17));
    assert_eq!(reply.result.value, "9");
    assert_eq!(reply.result.inspection.unwrap().frame, 1);
    connection.close().await;
}

#[tokio::test]
async fn disassembly_preserves_core_identity_and_source_locations() {
    let (connection, mut peer) = ready(Options::default()).await;
    let client = connection.client.clone();
    let task = tokio::spawn(async move {
        client
            .call::<op::Disassemble>(
                a::Disassemble {
                    start: "0x1000".into(),
                    end: "0x1100".into(),
                },
                scoped("opaque-core-2"),
            )
            .await
    });
    let request = peer.recv().await;
    assert_eq!(request["op"], "memory.disassemble");
    assert_eq!(request["scope"]["core_id"], "opaque-core-2");
    peer.reply(
        &request,
        json!({"instructions":[{
            "address":"0x1000", "func-name":"entry", "offset":"0", "inst":"nop",
            "opcodes":"00", "file":"worker/main.c", "line":12
        }]}),
    )
    .await;
    let reply = task.await.unwrap().unwrap();
    assert_eq!(reply.scope.unwrap().core_id, "opaque-core-2");
    assert_eq!(reply.state_revision, Some(17));
    assert_eq!(reply.stop_id, Some(8));
    assert_eq!(
        reply.result.instructions[0].file.as_deref(),
        Some("worker/main.c")
    );
    assert_eq!(reply.result.instructions[0].line, Some(12));
    connection.close().await;
}

struct Peer {
    read: tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
}

#[tokio::test]
async fn long_lived_connection_keeps_accepting_requests_after_one_hundred_thousand() {
    let (connection, mut peer) = ready(Options::default()).await;
    let responder = tokio::spawn(async move {
        for expected in 2..=100_010u64 {
            let request = peer.recv().await;
            assert_eq!(request["id"], expected.to_string());
            peer.send(json!({"id":request["id"],"ok":false,
                "error":{"code":"no_session","message":"No session is open"}}))
                .await;
        }
    });
    for _ in 2..=100_010u64 {
        let error = connection
            .client
            .call::<op::SessionStatus>(a::Empty {}, CallOptions::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.code, "no_session",
            "A drained request must not permanently exhaust the connection"
        );
    }
    responder.await.unwrap();
    connection.close().await;
}
impl Peer {
    async fn recv(&mut self) -> Value {
        let line = timeout(Duration::from_secs(3), self.read.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn send(&mut self, value: Value) {
        let mut bytes = serde_json::to_vec(&value).unwrap();
        bytes.push(b'\n');
        self.write.write_all(&bytes).await.unwrap();
    }
    async fn reply(&mut self, request: &Value, result: Value) {
        let mut reply = json!({"id":request["id"], "ok":true, "result":result});
        if !request["scope"].is_null() {
            reply["scope"] = request["scope"].clone();
            reply["session_id"] = json!("session-one");
            reply["state_revision"] = json!(17);
            reply["stop_id"] = json!(8);
        }
        self.send(reply).await;
    }
}
async fn beginning(options: Options) -> (Peer, JoinHandle<Result<Connection>>) {
    let (ours, theirs) = tokio::io::duplex(2 * protocol::MAX_MESSAGE_BYTES);
    let (read, write) = tokio::io::split(ours);
    let task = tokio::spawn(connect(read, write, options));
    let (read, write) = tokio::io::split(theirs);
    (
        Peer {
            read: BufReader::new(read).lines(),
            write,
        },
        task,
    )
}
async fn ready(options: Options) -> (Connection, Peer) {
    ready_with_directory(options, serde_json::to_value(protocol::operations()).unwrap()).await
}

async fn ready_with_directory(options: Options, directory: Value) -> (Connection, Peer) {
    let (mut peer, task) = beginning(options).await;
    peer.send(protocol::hello()).await;
    let init = peer.recv().await;
    assert_eq!(init["op"], "initialize");
    peer.reply(
        &init,
        json!({"initialized":true,"capabilities":directory}),
    )
    .await;
    (task.await.unwrap().unwrap(), peer)
}

#[tokio::test]
async fn negotiated_future_operation_uses_the_same_driver_and_ordered_reply() {
    let mut directory = serde_json::to_value(protocol::operations()).unwrap();
    let mut future = directory.as_array().unwrap().iter()
        .find(|operation| operation["name"] == "registers.read").unwrap().clone();
    future["name"] = json!("future.registers");
    directory.as_array_mut().unwrap().push(future);
    let (mut connection, mut peer) = ready_with_directory(Options::default(), directory).await;
    assert!(protocol::Operation::parse("future.registers", &json!({})).is_err());
    let client = connection.client.clone();
    let call = tokio::spawn(async move {
        client.call_dynamic("future.registers", json!({}), scoped("hart-2")).await
    });
    let request = peer.recv().await;
    assert_eq!(request["op"], "future.registers");
    assert_eq!(request["scope"]["core_id"], "hart-2");
    peer.send(diagnostic(1)).await;
    peer.reply(&request, json!({"registers":[{"name":"pc","value":"0x1000"}]})).await;
    let event = connection.events.recv().await.unwrap();
    let reply = call.await.unwrap().unwrap();
    assert!(event.order < reply.order);
    assert_eq!(reply.event_sequence, 1);
    assert_eq!(reply.scope.unwrap().core_id, "hart-2");
    assert_eq!(reply.result["registers"][0]["value"], "0x1000");
    assert!(reply.wire_bytes > 0);
    connection.close().await;
}

#[tokio::test]
async fn dynamic_admission_checks_negotiation_scope_and_argument_support_before_sending() {
    let (connection, mut peer) = ready(Options::default()).await;
    for (name, arguments, options, code) in [
        ("missing.operation", json!({}), CallOptions::default(), "unsupported"),
        ("registers.read", json!([]), scoped("core"), "arguments"),
        ("registers.read", json!({}), CallOptions::default(), "scope"),
        ("run.pause", json!({"image_id":"wrong"}), scoped("core"), "unsupported"),
        ("run.pause", json!({"frame":1}), scoped("core"), "unsupported"),
    ] {
        let error = connection.client.call_dynamic(name, arguments, options).await.unwrap_err();
        assert_eq!(error.code, code, "{name}");
        assert_eq!(error.outcome, Outcome::NotSent);
    }
    let client = connection.client.clone();
    let call = tokio::spawn(async move {
        client.call_dynamic("run.pause", json!({}), scoped("core")).await
    });
    let request = peer.recv().await;
    assert_eq!(request["id"], "2", "No rejected request entered the driver");
    peer.send(json!({"id":request["id"],"ok":false,
        "error":{"code":"no_session","message":"No session"}})).await;
    let error = call.await.unwrap().unwrap_err();
    assert_eq!(error.outcome, Outcome::Rejected);
    assert_eq!(error.code, "no_session");
    connection.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn maximum_dynamic_reply_preserves_interleaved_events_and_received_size() {
    let (mut connection, mut peer) = ready(Options::default()).await;
    let client = connection.client.clone();
    let call = tokio::spawn(async move {
        client.call_dynamic("registers.read", json!({}), scoped("core")).await
    });
    let request = peer.recv().await;
    let mut response = json!({"id":request["id"],"ok":true,"scope":request["scope"],
        "session_id":"session-one","state_revision":17,"stop_id":8,"result":{"data":""}});
    let envelope = serde_json::to_vec(&response).unwrap().len();
    response["result"]["data"] = json!("x".repeat(protocol::MAX_MESSAGE_BYTES - envelope));
    peer.send(diagnostic(1)).await;
    peer.send(response).await;
    peer.send(diagnostic(2)).await;
    let reply = call.await.unwrap().unwrap();
    assert_eq!(reply.wire_bytes, protocol::MAX_MESSAGE_BYTES);
    assert_eq!(reply.event_sequence, 1);
    let first = connection.events.recv().await.unwrap();
    let second = connection.events.recv().await.unwrap();
    assert!(first.order < reply.order && reply.order < second.order);
    assert_eq!(*connection.samples.lost.borrow(), 0);
    assert!(matches!(*connection.client.state.borrow(), ConnectionState::Connected));
    connection.close().await;
}

#[tokio::test]
async fn abandoned_dynamic_reply_drains_before_following_typed_call() {
    let (connection, mut peer) = ready(Options::default()).await;
    let client = connection.client.clone();
    let call = tokio::spawn(async move {
        client.call_dynamic("registers.read", json!({}), scoped("core")).await
    });
    let request = peer.recv().await;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    peer.reply(&request, json!({"registers":[]})).await;
    let next = locals(connection.client.clone(), "core", 0);
    let request = peer.recv().await;
    peer.reply(&request, json!({"variables":[]})).await;
    assert!(next.await.unwrap().is_ok());
    assert!(matches!(*connection.client.state.borrow(), ConnectionState::Connected));
    connection.close().await;
}
fn scoped(core: &str) -> CallOptions {
    CallOptions {
        scope: Some(protocol::Scope {
            core_id: core.into(),
            context_id: None,
        }),
        expected_state_revision: Some(17),
        timeout_ms: None,
    }
}
fn locals(
    client: Client,
    core: &str,
    frame: u32,
) -> JoinHandle<Result<Reply<protocol::results::Locals>>> {
    let options = scoped(core);
    tokio::spawn(async move {
        client
            .call::<op::Locals>(a::Locals { frame: Some(frame) }, options)
            .await
    })
}
fn diagnostic(sequence: u64) -> Value {
    json!({"type":"event","event":"diagnostic","seq":sequence.to_string(),"session_id":"session-one","scope":null,"source":"test","message":"observed"})
}
async fn failed(connection: &Connection) {
    let mut state = connection.client.state.clone();
    timeout(Duration::from_secs(3), async {
        loop {
            if matches!(*state.borrow(), ConnectionState::Failed(_)) {
                break;
            }
            state.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn two_cores_and_frames_correlate_reversed_replies_without_selecting_a_frame() {
    let (connection, mut peer) = ready(Options::default()).await;
    let first = locals(connection.client.clone(), "m7", 0);
    let a = peer.recv().await;
    let second = locals(connection.client.clone(), "m7", 2);
    let b = peer.recv().await;
    let third = locals(connection.client.clone(), "m4", 1);
    let c = peer.recv().await;
    for (request, value) in [(&c, "m4-frame1"), (&b, "m7-frame2"), (&a, "m7-frame0")] {
        assert_eq!(request["op"], "variables.locals");
        assert_eq!(request["expected_state_revision"], 17);
        peer.reply(request, json!({"variables":[{"name":"value","value":value}],"inspection":{"frame":request["args"]["frame"],"thread_id":"1","source_revision":9}})).await;
    }
    let a = first.await.unwrap().unwrap();
    let b = second.await.unwrap().unwrap();
    let c = third.await.unwrap().unwrap();
    assert_eq!(a.result.variables[0].value.as_deref(), Some("m7-frame0"));
    assert_eq!(b.result.inspection.unwrap().frame, 2);
    assert_eq!(c.scope.unwrap().core_id, "m4");
    assert!(c.order < b.order && b.order < a.order);
    connection.close().await;
}

#[tokio::test]
async fn event_before_reply_keeps_wire_order_and_snapshot_watermark() {
    let (mut connection, mut peer) = ready(Options::default()).await;
    let read = locals(connection.client.clone(), "m7", 0);
    let request = peer.recv().await;
    peer.send(diagnostic(1)).await;
    peer.reply(&request, json!({"variables":[]})).await;
    let reply = read.await.unwrap().unwrap();
    let event = connection.events.recv().await.unwrap();
    assert!(event.order < reply.order);
    assert_eq!(reply.event_sequence, 1);
    connection.close().await;
}

#[tokio::test]
async fn cancelled_read_drains_late_reply_and_does_not_send_an_interrupt() {
    let (connection, mut peer) = ready(Options::default()).await;
    let read = locals(connection.client.clone(), "m7", 0);
    let request = peer.recv().await;
    read.abort();
    let _ = read.await;
    peer.reply(&request, json!({"variables":[]})).await;
    let next = locals(connection.client.clone(), "m4", 3);
    let next_request = peer.recv().await;
    assert_eq!(next_request["op"], "variables.locals");
    assert_ne!(request["id"], next_request["id"]);
    peer.reply(&next_request, json!({"variables":[]})).await;
    next.await.unwrap().unwrap();
    connection.close().await;
}

#[tokio::test]
async fn timed_out_mutation_is_unknown_never_replayed_and_retains_its_wire_slot() {
    let (connection, mut peer) = ready(Options {
        max_in_flight: 1,
        reply_grace: Duration::from_millis(5),
        ..Default::default()
    })
    .await;
    let client = connection.client.clone();
    let call = tokio::spawn(async move {
        let mut options = scoped("m7");
        options.timeout_ms = Some(1);
        client
            .call::<op::Continue>(a::Continue { wait: false }, options)
            .await
    });
    let request = peer.recv().await;
    let error = call.await.unwrap().unwrap_err();
    assert_eq!(error.outcome, Outcome::Unknown);
    assert_eq!(error.code, "deadline");
    let busy = connection
        .client
        .call::<op::Pause>(a::Empty {}, scoped("m4"))
        .await
        .unwrap_err();
    assert_eq!(busy.outcome, Outcome::NotSent);
    peer.reply(&request, json!({"state":"running"})).await;
    // Observe the peer reply before submitting more work, using a reliable event barrier.
    peer.send(diagnostic(1)).await;
    let mut connection = connection;
    connection.events.recv().await.unwrap();
    let read = locals(connection.client.clone(), "m4", 0);
    let next = peer.recv().await;
    assert_eq!(next["op"], "variables.locals");
    peer.reply(&next, json!({"variables":[]})).await;
    read.await.unwrap().unwrap();
    connection.close().await;
}

#[tokio::test]
async fn missing_frame_capability_rejects_before_sending() {
    let (mut peer, task) = beginning(Options::default()).await;
    peer.send(protocol::hello()).await;
    let init = peer.recv().await;
    let mut capabilities = protocol::operations();
    for operation in &mut capabilities {
        if operation["name"] == "variables.locals" {
            operation["arguments"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("frame");
        }
    }
    peer.reply(
        &init,
        json!({"initialized":true,"capabilities":capabilities}),
    )
    .await;
    let connection = task.await.unwrap().unwrap();
    let error = connection
        .client
        .call::<op::Locals>(a::Locals { frame: Some(0) }, scoped("m7"))
        .await
        .unwrap_err();
    assert_eq!(error.outcome, Outcome::NotSent);
    assert!(!connection
        .client
        .capabilities()
        .supports_argument("variables.locals", "frame"));
    connection.close().await;
}

#[tokio::test]
async fn rejects_bad_hello_and_stalled_handshake() {
    let (mut peer, task) = beginning(Options::default()).await;
    let mut hello = protocol::hello();
    hello["protocol"]["major"] = json!(999);
    peer.send(hello).await;
    assert!(task.await.unwrap().is_err());
    let (_peer, task) = beginning(Options {
        handshake_timeout: Duration::from_millis(5),
        ..Default::default()
    })
    .await;
    assert!(matches!(
        task.await.unwrap(),
        Err(Error {
            outcome: Outcome::NotSent,
            ..
        })
    ));
}

#[tokio::test]
async fn event_gap_fails_connection_and_completes_pending_calls() {
    let (connection, mut peer) = ready(Options::default()).await;
    let call = locals(connection.client.clone(), "m7", 0);
    peer.recv().await;
    peer.send(diagnostic(2)).await;
    failed(&connection).await;
    assert_eq!(call.await.unwrap().unwrap_err().outcome, Outcome::Unknown);
    connection.close().await;
}

#[tokio::test]
async fn reliable_event_overflow_is_reported_outside_the_full_queue() {
    let (connection, mut peer) = ready(Options {
        event_capacity: 1,
        ..Default::default()
    })
    .await;
    peer.send(diagnostic(1)).await;
    peer.send(diagnostic(2)).await;
    failed(&connection).await;
    connection.close().await;
}

#[tokio::test]
async fn bulk_overflow_reports_loss_without_starving_replies_or_control() {
    let (mut connection, mut peer) = ready(Options {
        sample_capacity: 1,
        ..Default::default()
    })
    .await;
    let call = locals(connection.client.clone(), "m7", 0);
    let request = peer.recv().await;
    for seq in 1..=5 {
        peer.send(json!({"type":"event","event":"activity_samples","seq":seq.to_string(),"session_id":"session-one","activity_id":"a","samples":[]})).await;
    }
    peer.send(diagnostic(6)).await;
    peer.reply(&request, json!({"variables":[]})).await;
    assert_eq!(call.await.unwrap().unwrap().event_sequence, 6);
    assert_eq!(*connection.samples.lost.borrow(), 4);
    assert_eq!(connection.events.recv().await.unwrap().sequence, 6);
    assert!(matches!(
        *connection.client.state.borrow(),
        ConnectionState::Connected
    ));
    connection.close().await;
}

fn bench_sample(sequence: u64) -> Value {
    json!({"sample_id":format!("7f3a91c2:{sequence}"),"sequence":sequence,"source":"watch","watch_id":"w1",
        "watch_revision":1,"instrument":"scope/a/b/1","resource":"TCPIP0::scope::INSTR","channel":"CH1",
        "quantity":"vpp","status":"measured","value":0.5,"unit":"V","observed_at":"2026-12-01T00:00:00Z",
        "time_basis":"host_read_time","acquisition_state":"RUNNING","clock":"engine_monotonic",
        "host_begin_us":10,"host_end_us":40,"elapsed_ms":0,"period_ms":100.0,"placement_tag":"p1",
        "requester":{"kind":"human","id":"engineer"},"error":null,"provider":null})
}

fn bench_watch() -> Value {
    json!({"watch_id":"w1","revision":1,"instrument":"scope/a/b/1","resource":"TCPIP0::scope::INSTR",
        "channel":"CH1","quantity":"vpp","interval_ms":100,"state":"scheduled","placement_tag":"p1",
        "requester":null,"samples":3,"last_sequence":3,"consecutive_failures":0,"failure_limit":3,
        "last_error":null,"reached_period_ms":101.5,"behind":false,"next_due_in_ms":50})
}

#[tokio::test]
async fn bench_events_decode_and_watch_samples_use_the_lossy_sample_queue() {
    let (mut connection, mut peer) = ready(Options::default()).await;
    let epoch = "7f3a91c2";
    peer.send(json!({"type":"event","event":"bench_samples","seq":"1","bench_epoch":epoch,
        "samples":[bench_sample(1), bench_sample(2)]})).await;
    peer.send(json!({"type":"event","event":"bench_reading","seq":"2","bench_epoch":epoch,"sample":bench_sample(3)})).await;
    peer.send(json!({"type":"event","event":"bench_watch","seq":"3","bench_epoch":epoch,"change":"started","watch":bench_watch()})).await;
    peer.send(json!({"type":"event","event":"bench_helper","seq":"4","bench_epoch":epoch,
        "helper":{"state":"ready","path":"C:/bkpt-fw.exe","session_schema":"bkpt.bench-session/1","restarts":0,"last_error":null}})).await;
    let samples = connection.samples.recv().await.unwrap();
    let EventBody::BenchSamples(samples) = samples.body else { panic!("bench_samples is bulk") };
    assert_eq!(samples.samples.len(), 2);
    assert_eq!(samples.samples[1].placement_tag.as_deref(), Some("p1"));
    let reading = connection.events.recv().await.unwrap();
    assert!(matches!(reading.body, EventBody::BenchReading(_)));
    let watch = connection.events.recv().await.unwrap();
    let EventBody::BenchWatch(watch) = watch.body else { panic!("bench_watch is reliable") };
    assert_eq!(watch.watch.reached_period_ms, Some(101.5));
    let helper = connection.events.recv().await.unwrap();
    assert!(matches!(helper.body, EventBody::BenchHelper(_)));
    connection.close().await;
}
#[tokio::test]
async fn wrong_core_reply_fails_instead_of_relabeling_it() {
    let (connection, mut peer) = ready(Options::default()).await;
    let call = locals(connection.client.clone(), "m7", 0);
    let mut request = peer.recv().await;
    request["scope"]["core_id"] = json!("m4");
    peer.reply(&request, json!({"variables":[]})).await;
    assert!(call.await.unwrap().is_err());
    failed(&connection).await;
    connection.close().await;
}

#[tokio::test]
async fn remote_errors_keep_details_and_do_not_claim_rollback() {
    let (connection, mut peer) = ready(Options::default()).await;
    let call = locals(connection.client.clone(), "m7", 0);
    let request = peer.recv().await;
    peer.send(json!({"id":request["id"],"ok":false,"error":{"code":"stale_state","message":"resumed","details":{"state_revision":18}}})).await;
    let error = call.await.unwrap().unwrap_err();
    assert_eq!(error.outcome, Outcome::Rejected);
    assert_eq!(error.remote.unwrap().details.unwrap()["state_revision"], 18);
    connection.close().await;
}

#[tokio::test]
async fn truncated_oversized_and_malformed_frames_fail_boundedly() {
    for bytes in [
        b"{\"id\":\"2\"".to_vec(),
        vec![b'x'; protocol::MAX_MESSAGE_BYTES + 1],
        b"garbage\n".to_vec(),
    ] {
        let (connection, mut peer) = ready(Options::default()).await;
        peer.write.write_all(&bytes).await.unwrap();
        drop(peer);
        failed(&connection).await;
        connection.close().await;
    }
}

#[tokio::test]
async fn partial_frame_survives_an_interleaved_request() {
    let (mut connection, mut peer) = ready(Options::default()).await;
    let bytes = serde_json::to_vec(&diagnostic(1)).unwrap();
    peer.write.write_all(&bytes[..12]).await.unwrap();
    let call = locals(connection.client.clone(), "m7", 0);
    let request = peer.recv().await;
    peer.write.write_all(&bytes[12..]).await.unwrap();
    peer.write.write_all(b"\n").await.unwrap();
    peer.reply(&request, json!({"variables":[]})).await;
    assert_eq!(call.await.unwrap().unwrap().event_sequence, 1);
    connection.events.recv().await.unwrap();
    connection.close().await;
}

#[tokio::test]
async fn owner_drop_closes_transport_even_if_client_handles_survive() {
    let (connection, mut peer) = ready(Options::default()).await;
    let client = connection.client.clone();
    drop(connection);
    assert!(timeout(Duration::from_secs(2), peer.read.next_line())
        .await
        .unwrap()
        .unwrap()
        .is_none());
    assert!(client
        .call::<op::Capabilities>(a::Empty {}, CallOptions::default())
        .await
        .is_err());
}

#[tokio::test]
async fn reconnect_is_a_new_owner_and_does_not_replay_old_requests() {
    let (old, mut old_peer) = ready(Options::default()).await;
    let old_client = old.client.clone();
    let pending = locals(old_client.clone(), "m7", 0);
    let prior = old_peer.recv().await;
    old.close().await;
    assert_eq!(
        pending.await.unwrap().unwrap_err().outcome,
        Outcome::Unknown
    );
    let (next, mut peer) = ready(Options::default()).await;
    assert_eq!(
        old_client
            .call::<op::Locals>(a::Locals { frame: Some(1) }, scoped("m7"))
            .await
            .unwrap_err()
            .outcome,
        Outcome::NotSent
    );
    let current = locals(next.client.clone(), "m7", 2);
    let request = peer.recv().await;
    assert_eq!(prior["id"], request["id"]);
    assert_eq!(request["args"]["frame"], 2);
    peer.reply(&request, json!({"variables":[]})).await;
    current.await.unwrap().unwrap();
    next.close().await;
}

#[tokio::test]
async fn exact_maximum_payload_allows_the_servers_trailing_newline() {
    let (mut connection, mut peer) = ready(Options::default()).await;
    let mut event = diagnostic(1);
    event["message"] = json!("");
    let overhead = serde_json::to_vec(&event).unwrap().len();
    event["message"] = json!("x".repeat(protocol::MAX_MESSAGE_BYTES - overhead));
    assert_eq!(
        serde_json::to_vec(&event).unwrap().len(),
        protocol::MAX_MESSAGE_BYTES
    );
    peer.send(event).await;
    assert_eq!(connection.events.recv().await.unwrap().sequence, 1);
    connection.close().await;
}

#[tokio::test]
async fn malformed_typed_result_never_becomes_a_successful_partial_value() {
    let (connection, mut peer) = ready(Options::default()).await;
    let call = locals(connection.client.clone(), "m7", 0);
    let request = peer.recv().await;
    peer.reply(
        &request,
        json!({"variables":[{"value":"missing required name"}]}),
    )
    .await;
    assert_eq!(call.await.unwrap().unwrap_err().code, "protocol");
    connection.close().await;
}

#[tokio::test]
async fn instruction_history_arm_preserves_ntrace_options_and_early_stop_event() {
    let (mut connection, mut peer) = ready(Options::default()).await;
    let client = connection.client.clone();
    let arm = tokio::spawn(async move {
        client
            .call::<op::EtmArm>(
                serde_json::from_value(json!({
                    "output":"project/.bkpt/ntrace/new-session", "cpu_hz":225000000,
                    "decode":{"on":["pause","breakpoint","fault"]},
                    "timestamps":true, "stop_on_wrap":false, "stream":false, "live":false
                }))
                .unwrap(),
                scoped("hart-0"),
            )
            .await
    });
    let request = peer.recv().await;
    assert_eq!(request["op"], "etm.arm");
    assert_eq!(request["scope"]["core_id"], "hart-0");
    assert_eq!(request["expected_state_revision"], 17);
    assert_eq!(
        request["args"]["decode"]["on"],
        json!(["pause", "breakpoint", "fault"])
    );
    assert_eq!(request["args"]["timestamps"], true);
    assert_eq!(request["args"]["stream"], false);
    assert_eq!(request["args"]["live"], false);
    peer.send(json!({"type":"event","event":"etm_history","seq":"1",
        "session_id":"session-one","scope":{"core_id":"hart-0"},
        "result":{"stop_id":9,"stage":"captured","capture":"project/.bkpt/ntrace/new-session/snapshot-000001",
            "recording":null,"capture_ms":12,"error":null}})).await;
    peer.reply(&request, json!({
        "owned":true,"output":"project/.bkpt/ntrace/new-session",
        "decode":{"on":["pause","breakpoint","fault"]},"last_auto":null,
        "native":{"schema":1,"owned_cleanup":1,"state":"armed","frozen":false,
            "available":true,"cleanup_pending":true,"error":null,
            "sinks":{"etf":false,"etr":false},
            "catalog":{"rev":0,"row":null,"backend":"riscv-ntrace"},
            "source":{"architecture":"riscv-ntrace","ap":-1,"base":"0x1000","idr0":"0x1","idr1":"0x0","idr2":"0x2"},
            "sink":{"kind":"ram","ap":-1,"base":"0x2000"},
            "route":{"funnel_input":-1,"replicator_block_port":-1,"verification":null},
            "buffer":{"base":"0x0","capacity":65536,"bytes_used":0,"rwp":"0x0","wrapped":false,"status":"0x0","mem_error":false},
            "policies":{"requires_elf_reservation":false,"advanced_override":false,
                "buffer_symbols":{"start":null,"end":null},"allowed_buffer_regions":[]},
            "ntrace":{"mode":"htm","timestamps":true,"filters":0}}
    })).await;
    let reply = arm.await.unwrap().unwrap();
    let event = connection.events.recv().await.unwrap();
    assert!(event.order < reply.order);
    assert_eq!(reply.event_sequence, 1);
    let EventBody::Etm(history) = event.body else {
        panic!("Missing typed history event")
    };
    assert_eq!(history.scope.core_id, "hart-0");
    assert_eq!(history.result.stop_id, 9);
    assert_eq!(history.result.stage, "captured");
    assert!(reply.result.owned && reply.result.native.cleanup_pending);
    assert_eq!(reply.result.native.state, "armed");
    assert_eq!(reply.result.native.ntrace.unwrap()["mode"], "htm");
    connection.close().await;
}

#[tokio::test]
async fn offline_history_window_and_catalog_keep_provenance_gaps_and_failures() {
    let (connection, mut peer) = ready(Options::default()).await;
    let client = connection.client.clone();
    let query = tokio::spawn(async move {
        client
            .call::<op::EtmQuery>(
                serde_json::from_value(json!({
                    "recording":"project/.bkpt/etm/saved/snapshot-000001/decoded",
                    "part":"nodes-window","start":0,"end":100,"pixels":400,"max_depth":32
                }))
                .unwrap(),
                CallOptions::default(),
            )
            .await
    });
    let request = peer.recv().await;
    assert_eq!(request["op"], "etm.query");
    assert!(request["scope"].is_null());
    assert!(request["expected_state_revision"].is_null());
    peer.reply(&request, json!({
        "part":"nodes-window","supported":true,"reason":null,
        "source":{"schema_version":1,"core_id":"core-main","capture_id":"capture-old","source_revision":3,
            "image_set":{"primary_image":"application","images":[{"id":"application","elf":"image.elf","security":"non_secure"}]},
            "image_identities":{"application":"frozen-hash"},"load_ranges":{"application":[[4096,8192]]}},
        "metadata":{"unit":"instructions"},"health":[{"stage":"decode","key":"gaps","value":1}],
        "meta":null,"summary":null,"rows":[],"value":null,
        "nodes":{"id":[0],"fn":[0],"parent":[-1],"depth":[0],"t0":[0],"t1":[50],"kind":[0],"weight":[2]},
        "window":{"start":0,"end":100,"pixels":400,"sourceCount":2,"returned":1,"decimated":true,"gaps":[50]},"page":null
    })).await;
    let reply = query.await.unwrap().unwrap();
    assert!(reply.scope.is_none());
    assert_eq!(reply.result.source.capture_id, "capture-old");
    assert_eq!(
        reply.result.source.image_identities["application"],
        "frozen-hash"
    );
    assert_eq!(reply.result.nodes.unwrap().id, [0]);
    let window = reply.result.window.unwrap();
    assert!(window.decimated);
    assert_eq!(window.gaps.unwrap(), [50]);
    assert_eq!(reply.result.health[0].value, 1);

    let client = connection.client.clone();
    let catalog = tokio::spawn(async move {
        client
            .call::<op::EtmRecordings>(
                protocol::etm_catalog::Request {
                    roots: vec!["project/.bkpt/etm".into(), "project/.bkpt/ntrace".into()],
                    limit: 100,
                    max_entries: 4096,
                    max_depth: 4,
                },
                CallOptions::default(),
            )
            .await
    });
    let request = peer.recv().await;
    assert_eq!(request["op"], "etm.recordings");
    assert!(request["scope"].is_null());
    assert_eq!(
        request["args"]["roots"],
        json!(["project/.bkpt/etm", "project/.bkpt/ntrace"])
    );
    peer.reply(&request, json!({"recordings":[{
        "path":"project/.bkpt/ntrace/invalid","name":"invalid","mtime_ms":null,
        "size_bytes":4096,"has_etmcap":false,"has_va":null,"status":"invalid",
        "error":{"code":"invalid_recording","message":"Frozen ELF is missing"}}],
        "truncated":true,"visited_entries":4096,
        "errors":[{"path":"project/.bkpt/etm","error":{"code":"io_error","message":"Access denied"}}]
    })).await;
    let reply = catalog.await.unwrap().unwrap();
    assert!(reply.result.truncated);
    assert!(matches!(
        reply.result.recordings[0].status,
        protocol::etm_catalog::Status::Invalid
    ));
    assert_eq!(
        reply.result.recordings[0].error.as_ref().unwrap().message,
        "Frozen ELF is missing"
    );
    assert_eq!(reply.result.errors[0].error.code, "io_error");
    connection.close().await;
}
