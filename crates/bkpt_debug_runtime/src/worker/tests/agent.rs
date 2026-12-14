// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use tokio::sync::oneshot;

#[tokio::test]
async fn observer_sampling_cannot_replace_agent_capture_or_bypass_execution_control() {
    for blocked in ["run", "hardware", "capture", "agent-watch", "other-core", "draining", "uncertain", "previous-hardware"] {
        let mut worker = worker().await;
        let (connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let (request, _reply) = super::agent_operations::operation(&mut worker, "registers.read", json!({}));
        drop(request);
        let role: m::config::CoreRole = "control".into();
        let mut intent = crate::SymbolWatch {
            peripheral: None, rtos: None, image: "app".into(), name: "counter".into(), elf: "app.elf".into(),
            scalar: None, interval_ms: 10, event_interval_ms: 50, enabled: true,
            source: crate::WatchSource::Poll, graph: true,
        };
        if blocked == "hardware" { intent.source = crate::WatchSource::DataWrite; }
        if blocked == "capture" {
            worker.state.view.trace_channels.entry(role.clone()).or_default().itm_ports = 1;
        }
        if matches!(blocked, "agent-watch" | "other-core") {
            worker.remember_agent_resource("agent-watch", &if blocked == "other-core" { "worker".into() } else { role.clone() },
                "live_memory", "running", "one", true).unwrap();
        }
        if blocked == "draining" { worker.state.view.control.phase = crate::HandoffPhase::Draining; }
        if blocked == "uncertain" {
            worker.state.view.live_watches.entry(role.clone()).or_default().cleanup_uncertain = true;
        }
        if blocked == "previous-hardware" {
            let mut hardware = intent.clone(); hardware.source = crate::WatchSource::DataRead;
            worker.state.view.live_watches.entry(role.clone()).or_default().rows.push(crate::WatchRow {
                intent: hardware, value: None, hardware_value: None, series: Default::default(),
            });
        }
        let command = if blocked == "run" { Command::Run(role, RunAction::Continue) }
            else { Command::SetSymbolWatches { role, watches: vec![intent] } };
        if blocked == "other-core" {
            assert!(worker.observer_watch_update(&command), "Another core's acquisition cannot block this observer");
        } else {
            let fence = worker.state.control_fence();
            assert!(worker.command(command).await.unwrap_err().contains("Take control"), "{blocked}");
            assert_eq!(worker.state.control_fence(), fence);
            assert!(worker.tasks.is_empty());
            assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        }
        connection.close().await;
    }
}

#[tokio::test]
async fn takeover_between_tool_calls_keeps_human_owner_and_rejects_the_old_conversation() {
    let mut worker = worker().await;
    let (connection, _peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (request, result) = super::agent_operations::operation(&mut worker, "registers.read", json!({}));
    let (revocations, changes) = watch::channel(crate::ControlRevocation::default());
    worker.revocations = changes;
    revocations.send_replace(crate::ControlRevocation {
        generation: 1, epoch: worker.state.view.session_epoch,
        reason: "Human took control while the model was thinking".into(), ..Default::default()
    });
    worker.observe_revocation();
    worker.pump_agent_takeover().await;
    assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
    assert_eq!(worker.state.view.control.phase, crate::HandoffPhase::Ready);
    worker.agent_execute(request).await;
    assert!(result.await.unwrap().unwrap_err().starts_with("not_owner:"));
    assert!(worker.tasks.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn ownership_only_handoff_keeps_running_and_halted_cores_in_their_observed_states() {
    for (conversation, operation, state) in [
        (Some("one"), "run.continue", m::RunState::Running),
        (Some("one"), "run.step", m::RunState::Halted),
        (None, "run.continue", m::RunState::Running),
        (None, "run.step", m::RunState::Halted),
    ] {
        let mut worker = worker().await;
        let (mut connection, mut peer) = transport(None).await;
        worker.test_client = Some(connection.client.clone());
        let (request, result) = super::agent_operations::operation(&mut worker, operation, json!({}));
        worker.agent_execute(request).await;
        let continued = peer.request().await;
        assert_eq!(continued["op"], operation);
        peer.reply(&continued, "ap0", 8).await;
        finish(&mut worker).await;
        let (revocations, changes) = watch::channel(crate::ControlRevocation::default());
        worker.revocations = changes;
        revocations.send_replace(crate::ControlRevocation {
            generation: 1, epoch: worker.state.view.session_epoch,
            conversation: conversation.map(str::to_owned), cancel_turn: conversation.is_none(),
            ..Default::default()
        });
        worker.observe_revocation();
        worker.pump_agent_takeover().await;
        assert!(worker.agent_takeover.is_some(), "wait for the late execution event");
        let event_state = if state == m::RunState::Running { "running" } else { "halted" };
        peer.core(1, "ap0", event_state, 8).await;
        event(&mut worker, &mut connection).await;
        worker.pump_agent_operation();
        finish(&mut worker).await;
        let observation = result.await.unwrap().unwrap();
        assert_ne!(observation.outcome, "completed", "the revoked operation cannot claim success");
        worker.pump_agent_takeover().await;
        assert_eq!(worker.state.view.control.phase, crate::HandoffPhase::Ready);
        assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
        let cores = worker.state.model.connection().unwrap().cores();
        assert_eq!(cores[&"control".into()].state, state);
        assert_eq!(cores[&"worker".into()].state, m::RunState::Halted);
        assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());
        connection.close().await;
    }
}

#[tokio::test]
async fn explicit_pause_retries_after_a_late_running_event_and_leaves_other_cores_alone() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let (unused, _reply) = super::agent_operations::operation(&mut worker, "registers.read", json!({}));
    drop(unused);
    peer.core(1, "ap3", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker.agent_resumed.extend(["control".into(), "worker".into()]);
    worker.start_run(connection.client.clone(), "control".into(), RunAction::Continue).unwrap();
    let continued = peer.request().await;
    peer.reply(&continued, "ap0", 8).await;
    finish(&mut worker).await;
    assert!(worker.state.execution.awaiting.contains_key(&"control".into()));
    worker.defer_agent_takeover(Command::Run("control".into(), RunAction::Pause));
    worker.pump_agent_takeover().await;
    assert!(worker.agent_takeover.is_some());
    assert!(worker.tasks.is_empty());
    peer.core(2, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker.pump_agent_takeover().await;
    let pause = peer.request().await;
    assert_eq!(pause["op"], "run.pause");
    assert_eq!(pause["scope"]["core_id"], "ap0");
    peer.core(3, "ap0", "halted", 9).await;
    peer.reply(&pause, "ap0", 9).await;
    event(&mut worker, &mut connection).await;
    finish(&mut worker).await;
    worker.pump_agent_takeover().await;
    assert!(worker.agent_takeover.is_none());
    assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
    assert_eq!(worker.state.model.connection().unwrap().cores()[&"worker".into()].state, m::RunState::Running);
    assert!(worker.tasks.is_empty());
    connection.close().await;
}

#[tokio::test]
async fn human_can_interrupt_a_long_step_after_a_handoff_times_out() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let role: m::config::CoreRole = "control".into();
    let (request, _result) = super::agent_operations::operation(&mut worker, "run.step", json!({}));
    worker.agent_execute(request).await;
    let step = peer.request().await;
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker.defer_agent_takeover(Command::ReleaseAgent(None));
    worker.pump_agent_takeover().await;
    assert_eq!(worker.state.view.control.phase, crate::HandoffPhase::Draining);
    assert!(worker.state.control_availability(&role, &RunAction::Pause).enabled);
    assert!(tokio::time::timeout(Duration::from_millis(25), peer.lines.next_line()).await.is_err());

    worker.agent_takeover.as_mut().unwrap().deadline = tokio::time::Instant::now();
    worker.pump_agent_takeover().await;
    assert_eq!(worker.state.view.control.phase, crate::HandoffPhase::Blocked);
    assert!(worker.state.control_availability(&role, &RunAction::Pause).enabled);
    worker.defer_agent_takeover(Command::Run(role, RunAction::Pause));
    worker.pump_agent_takeover().await;
    let pause = peer.request().await;
    assert_eq!(pause["op"], "run.pause");
    peer.core(2, "ap0", "halted", 9).await;
    peer.reply(&pause, "ap0", 9).await;
    peer.reply(&step, "ap0", 9).await;
    event(&mut worker, &mut connection).await;
    connection.close().await;
}

#[tokio::test]
async fn explicit_pause_reaches_a_known_running_core_while_another_needs_refresh() {
    let mut worker = worker().await;
    let (mut connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    peer.core(1, "ap0", "running", 8).await;
    event(&mut worker, &mut connection).await;
    worker.state.execution.needs_refresh.insert("worker".into());
    worker.defer_agent_takeover(Command::RunGroup(crate::GroupAction::Pause));
    worker.pump_agent_takeover().await;
    let pause = peer.request().await;
    assert_eq!(pause["op"], "run.pause");
    assert_eq!(pause["scope"]["core_id"], "ap0");
    peer.core(2, "ap0", "halted", 9).await;
    peer.reply(&pause, "ap0", 9).await;
    event(&mut worker, &mut connection).await;
    finish(&mut worker).await;
    worker.pump_agent_takeover().await;
    assert_eq!(worker.state.view.control.phase, crate::HandoffPhase::Blocked);
    connection.close().await;
}

#[tokio::test]
async fn pending_control_prompt_cannot_grant_after_revocation_or_a_human_action() {
    for revoke in [false, true] {
        let mut worker = worker().await;
        let fence = crate::ControlFence::capture(&worker.state.snapshot());
        let pending = worker.state.view.control.request("one".into(), "Inspect".into(), fence).unwrap();
        let (revocations, changes) = watch::channel(crate::ControlRevocation::default());
        worker.revocations = changes;
        if revoke {
            revocations.send_replace(crate::ControlRevocation { generation: 1,
                epoch: worker.state.view.session_epoch, reason: "Human took control".into(), ..Default::default() });
        } else {
            worker.state.view.control.changed_by_human();
        }
        let (reply, result) = oneshot::channel();
        worker.command(Command::Control(crate::ControlCommand::Grant { id: pending.id, by: crate::GrantedBy::Human, reply })).await.unwrap();
        assert!(result.await.unwrap().is_err());
        assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
    }
}

#[tokio::test]
async fn human_can_end_an_agent_session_in_any_control_state() {
    for phase in [crate::HandoffPhase::Ready, crate::HandoffPhase::Draining, crate::HandoffPhase::Blocked] {
        for agent_drives in [false, true] {
            let mut worker = worker().await;
            worker.state.view.control.establish(crate::DebugActor::Agent("creator".into()));
            if !agent_drives {
                worker.state.view.control.revoke(0, "Human took control");
                worker.state.view.control.conversation_closed("creator");
            }
            worker.state.view.control.phase = phase.clone();
            worker.command(Command::Disconnect).await.expect("Human may end any session");
            worker.pump_agent_takeover().await;
            assert!(worker.state.model.connection().is_none());
            assert!(worker.agent_takeover.is_none());
            assert!(worker.state.view.control.creator.is_none());
        }
    }
}
