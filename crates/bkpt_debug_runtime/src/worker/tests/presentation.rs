// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[tokio::test]
async fn identical_core_errors_have_distinct_occurrences_after_coalesced_samples() {
    let mut w = worker().await;
    let mut previous = 0;
    for sequence in [1, 2] {
        let event = Event { order: sequence, sequence, body: EventBody::CoreError(Box::new(
            serde_json::from_value(json!({"type":"event", "event":"core_error",
                "seq":sequence.to_string(), "session_id":"session", "scope":{"core_id":"ap0"},
                "error":{"code":"invalid_state", "message":"Refresh the core"}})).unwrap()
        )) };
        w.state.event(event).unwrap();
        w.publish();
        w.publish_update(true);
        let delivered = w.updates.borrow().clone();
        assert!(delivered.error.as_ref().unwrap().contains("Refresh the core"));
        assert!(delivered.error_revision > previous);
        previous = delivered.error_revision;
    }
}

fn sample(sequence: u64) -> Event {
    Event { order: sequence, sequence, body: EventBody::Samples(Box::new(
        serde_json::from_value(json!({"type":"event", "event":"activity_samples",
            "seq":sequence.to_string(), "session_id":"session", "activity_id":"watch-1", "samples":[]})).unwrap()
    )) }
}

#[tokio::test]
async fn presentation_revision_preserves_coalesced_non_trace_changes() {
    let mut w = worker().await;
    w.publish();
    let observed = w.updates.borrow().clone();
    let e = sample(1);
    assert!(w.state.is_stream_update(&e));
    assert!(w.state.event(e).unwrap().is_empty());
    w.publish_update(true);
    assert!(w.updates.borrow().is_live_update_from(&observed));

    // A command result/status update followed by samples may be coalesced into
    // one delivery; the consumer must still refresh all dependent panels.
    w.state.view.error = Some("Refresh required".into());
    w.state.view.completed_actions += 1;
    w.publish();
    w.state.event(sample(2)).unwrap();
    w.publish_update(true);
    let delivered = w.updates.borrow().clone();
    assert!(!delivered.is_live_update_from(&observed));
    assert_eq!(delivered.error.as_deref(), Some("Refresh required"));
    w.publish_update(true);
    assert!(w.updates.borrow().is_live_update_from(&delivered));
    assert!(!Snapshot::default().is_live_update_from(&Snapshot::default()));
}

#[tokio::test]
async fn presentation_routes_gaps_and_unsynchronized_sessions_conservatively() {
    let mut w = worker().await;
    assert!(!w.state.is_stream_update(&sample(2)));
    w.state.event(sample(2)).unwrap();
    // Applying the missing sample can now drain other buffered event kinds.
    assert!(!w.state.is_stream_update(&sample(1)));
    w.state.event(sample(1)).unwrap();
    assert!(w.state.is_stream_update(&sample(3)));
    w.state.view.needs_refresh = true;
    assert!(!w.state.is_stream_update(&sample(3)));
    w.state.view.needs_refresh = false;
    w.state.view.phase = Phase::Closing;
    assert!(!w.state.is_stream_update(&sample(3)));
}

#[tokio::test]
async fn presentation_keeps_core_transitions_when_followed_by_samples() {
    let mut w = worker().await;
    w.publish();
    let observed = w.updates.borrow().clone();
    let event = Event {
        order: 1,
        sequence: 1,
        body: EventBody::Core(Box::new(
            serde_json::from_value(json!({
                "type":"event", "event":"running", "seq":"1", "session_id":"session",
                "core":fixture::core("ap0", true)
            }))
            .unwrap(),
        )),
    };
    assert!(!w.state.is_stream_update(&event));
    w.state.event(event).unwrap();
    w.publish();
    assert!(w.state.is_stream_update(&sample(2)));
    w.state.event(sample(2)).unwrap();
    w.publish_update(true);
    let delivered = w.updates.borrow().clone();
    assert!(!delivered.is_live_update_from(&observed));
    let cores = delivered.connection.as_ref().unwrap().cores();
    assert_eq!(cores[&"control".into()].state, m::RunState::Running);
    assert_eq!(cores[&"worker".into()].state, m::RunState::Halted);
    assert!(delivered.controls.cores[&"control".into()].pause.enabled);
    assert!(delivered.controls.cores[&"worker".into()].continue_.enabled);
}

#[tokio::test]
async fn presentation_keeps_activity_errors_in_live_views() {
    let mut w = worker().await;
    let role = "control".into();
    let activity: r::ActivityStatus = serde_json::from_value(json!({"activity_id":"watch-1",
        "session_id":"session", "core_id":"ap0", "kind":"live_memory", "state":"running",
        "samples":1, "retained":1, "history_limit":128, "evicted":0, "discarded":0}))
    .unwrap();
    w.state.view.live_watches.insert(
        role,
        crate::LiveWatches {
            activity: Some(activity.clone()),
            ..Default::default()
        },
    );
    let mut failed = serde_json::to_value(activity).unwrap();
    failed["state"] = json!("failed");
    failed["cleanup_error"] = json!({"code":"native_error", "message":"cleanup unconfirmed"});
    let e = Event {
        order: 1,
        sequence: 1,
        body: EventBody::Activity(Box::new(
            serde_json::from_value(json!({"type":"event", "event":"activity_status", "seq":"1",
            "session_id":"session", "result":failed}))
            .unwrap(),
        )),
    };
    assert!(w.state.is_stream_update(&e));
    w.state.event(e).unwrap();
    let watch = &w.state.view.live_watches[&"control".into()];
    assert!(watch.cleanup_uncertain);
    assert!(watch
        .error
        .as_ref()
        .unwrap()
        .contains("cleanup unconfirmed"));
}
