// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{config::*, simulation::SimulatedTransport, *};
use serde_json::json;

fn config() -> SessionConfig {
    serde_json::from_value(json!({
        "schemaVersion": 1,
        "cores": [
            {"role":"control", "label":"Control", "primaryImage":"app", "runTo":{"imageId":"boot", "symbol":"main"},
             "images":[{"id":"boot","elf":"control/boot.elf"},{"id":"app","elf":"control/app.elf"}]},
            {"role":"worker", "label":"Worker", "primaryImage":"app",
             "images":[{"id":"boot","elf":"worker/boot.elf"},{"id":"app","elf":"worker/app.elf"}]}
        ],
        "breakpoints":[{"id":"entry", "source":"src/main.c", "line":20,
            "targets":[{"coreRole":"control","imageId":"boot"},{"coreRole":"control","imageId":"app"},
                       {"coreRole":"worker","imageId":"boot"},{"coreRole":"worker","imageId":"app"}]}]
    })).unwrap()
}

#[test]
fn disconnected_reconfiguration_preserves_local_identity_counters() {
    let mut model = session();
    let before = model.connection().unwrap().incarnation();
    let request_id = |effects: Vec<Effect>| effects.into_iter().find_map(|effect| match effect {
        Effect::Inspect(request) => Some(request.id), _ => None,
    }).unwrap();
    let first = request_id(model.inspect(PanelId(1), InspectionQuery::Registers).unwrap());
    assert!(model.reconfigure(config()).is_err());
    assert_eq!(model.connection().unwrap().incarnation(), before);
    model.disconnect();
    let mut invalid = config();
    invalid.cores.clear();
    assert!(model.reconfigure(invalid).is_err());
    assert!(model.panel(PanelId(1)).is_some());
    model.reconfigure(config()).unwrap();
    assert!(model.panels().is_empty());
    model.connect("wire-session".into(), 0, cores(&config())).unwrap();
    assert!(model.connection().unwrap().incarnation() > before);
    model.pin(PanelId(1), selection(0)).unwrap();
    let second = request_id(model.inspect(PanelId(1), InspectionQuery::Registers).unwrap());
    assert!(second.0 > first.0);
}

#[test]
fn non_arm_endpoints_registers_and_wide_addresses_need_no_ui_model_branch() {
    let config = config();
    let mut states = cores(&config);
    states[0].endpoint = "hart:0".into();
    states[1].endpoint = "hart:1".into();
    let mut model = DebugSession::new(config).unwrap();
    model.connect("riscv-session".into(), 0, states).unwrap();
    model.pin(PanelId(99), selection(0)).unwrap();
    let effects = model
        .inspect(
            PanelId(99),
            InspectionQuery::Memory {
                address: 0xffff_ffff_8000_0000,
                length: 32,
                allow_side_effects: true,
            },
        )
        .unwrap();
    let Effect::Inspect(request) = &effects[0] else {
        panic!("expected read");
    };
    assert_eq!(request.context.endpoint, "hart:0");
    assert!(matches!(
        request.query,
        InspectionQuery::Memory {
            address: 0xffff_ffff_8000_0000,
            ..
        }
    ));
    let effects = model
        .inspect(PanelId(99), InspectionQuery::Registers)
        .unwrap();
    let request = effects
        .into_iter()
        .find_map(|e| {
            if let Effect::Inspect(r) = e {
                Some(r)
            } else {
                None
            }
        })
        .unwrap();
    assert!(model.complete(InspectionReply {
        request: request.id,
        context: request.context,
        result: Ok(InspectionData::Registers(vec![Register {
            name: "mstatus".into(),
            value: "0x8000000a00001800".into(),
            fields: vec![],
        }]))
    }));
    assert!(matches!(
        model.panel(PanelId(99)).unwrap().status(),
        PanelStatus::Ready { .. }
    ));
}

fn cores(config: &SessionConfig) -> Vec<CoreState> {
    config
        .cores
        .iter()
        .enumerate()
        .map(|(i, core)| CoreState {
            role: core.role.clone(),
            endpoint: format!("endpoint-{i}"),
            state: if i == 0 {
                RunState::Halted
            } else {
                RunState::Running
            },
            state_revision: 1,
            stop_id: 1,
            source_revision: 1,
            artifacts: core
                .images
                .iter()
                .map(|image| {
                    (
                        image.id.clone(),
                        format!("{}-{}-build-1", core.role.0, image.id.0),
                    )
                })
                .collect(),
            capabilities: InspectionCapabilities {
                explicit_frames: true,
                saved_contexts: true,
                locals: true,
                expressions: true,
                children: true,
                stack: true,
                registers: true,
                disassembly: true,
                memory: true,
                breakpoints: true,
            },
        })
        .collect()
}

fn session() -> DebugSession {
    let config = config();
    let states = cores(&config);
    let mut session = DebugSession::new(config).unwrap();
    session.connect("wire-session".into(), 0, states).unwrap();
    session.pin(PanelId(1), selection(0)).unwrap();
    session.pin(PanelId(2), selection(1)).unwrap();
    session
}

fn selection(frame: u32) -> Selection {
    Selection {
        core_role: "control".into(),
        image_id: Some("app".into()),
        frame,
        saved_context: None,
    }
}

fn send(model: &mut DebugSession, transport: &mut SimulatedTransport, panel: u64) -> RequestId {
    transport
        .execute(
            model
                .inspect(PanelId(panel), InspectionQuery::Locals)
                .unwrap(),
        )
        .unwrap();
    *transport.requests().keys().next_back().unwrap()
}

fn values(value: &str) -> Vec<Variable> {
    vec![Variable { presentation: None, expression: None,
        name: "frame_local".into(),
        value: value.into(),
        type_name: Some("int".into()),
        argument: false,
        child_expression: Some("frame_local.child".into()),
    }]
}

fn ready(model: &DebugSession, panel: u64) -> &str {
    match model.panel(PanelId(panel)).unwrap().status() {
        PanelStatus::Ready {
            data: InspectionData::Variables(variables),
            ..
        } => &variables[0].value,
        other => panic!("expected current values, got {other:?}"),
    }
}

#[test]
fn two_cores_four_images_two_frames_out_of_order() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let first = send(&mut model, &mut transport, 1);
    let second = send(&mut model, &mut transport, 2);
    assert_eq!(transport.requests()[&first].context.selection.frame, 0);
    assert_eq!(transport.requests()[&second].context.selection.frame, 1);
    assert!(model.complete(transport.reply(second, values("caller-42"))));
    assert!(model.complete(transport.reply(first, values("leaf-7"))));
    assert_eq!(ready(&model, 1), "leaf-7");
    assert_eq!(ready(&model, 2), "caller-42");
    assert_eq!(
        model.connection().unwrap().cores()[&"worker".into()].state,
        RunState::Running
    );
    let mut running = selection(0);
    running.core_role = "worker".into();
    model.pin(PanelId(3), running).unwrap();
    assert!(model.inspect(PanelId(3), InspectionQuery::Locals).is_err());
}

#[test]
fn repinning_one_panel_cancels_only_its_read_even_after_close_and_reopen() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let old = send(&mut model, &mut transport, 1);
    let other = send(&mut model, &mut transport, 2);
    transport
        .execute(model.pin(PanelId(1), selection(2)).unwrap())
        .unwrap();
    assert!(transport.was_cancelled(old));
    assert!(!transport.was_cancelled(other));
    assert!(!model.complete(transport.reply(old, values("stale"))));
    assert!(model.complete(transport.reply(other, values("independent"))));
    let closed = send(&mut model, &mut transport, 1);
    transport.execute(model.close_panel(PanelId(1))).unwrap();
    model.pin(PanelId(1), selection(0)).unwrap();
    let new = send(&mut model, &mut transport, 1);
    assert!(!model.complete(transport.reply(closed, values("closed"))));
    assert!(model.complete(transport.reply(new, values("reopened"))));
    assert_eq!(ready(&model, 2), "independent");
}

#[test]
fn resume_clears_values_and_cancels_expansion_without_interrupting_other_core() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let id = send(&mut model, &mut transport, 1);
    model.complete(transport.reply(id, values("aggregate")));
    let child = model.panel(PanelId(1)).unwrap().expansion(0).unwrap();
    transport
        .execute(model.expand(PanelId(1), child.clone()).unwrap())
        .unwrap();
    let child_id = *transport.requests().keys().next_back().unwrap();
    let mut core = model.connection().unwrap().cores()[&"control".into()].clone();
    core.state = RunState::Running;
    core.state_revision += 1;
    let effects = model.observe(1, 1, core).unwrap();
    assert_eq!(effects, vec![Effect::CancelRead(child_id)]);
    transport.execute(effects).unwrap();
    assert!(!model.complete(transport.reply(child_id, values("late child"))));
    assert!(model.expand(PanelId(1), child).is_err());
    assert!(matches!(
        model.panel(PanelId(1)).unwrap().status(),
        PanelStatus::Unavailable(_)
    ));
}

#[test]
fn a_different_cores_stop_does_not_invalidate_the_halted_cores_panel() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let id = send(&mut model, &mut transport, 1);
    model.complete(transport.reply(id, values("retained")));
    let mut worker = model.connection().unwrap().cores()[&"worker".into()].clone();
    worker.state = RunState::Halted;
    worker.state_revision += 1;
    worker.stop_id += 1;
    assert!(model.observe(1, 1, worker).unwrap().is_empty());
    assert_eq!(ready(&model, 1), "retained");
}

#[test]
fn rebuild_rejects_old_variables_and_preserves_logical_ids() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let old = send(&mut model, &mut transport, 1);
    let mut core = model.connection().unwrap().cores()[&"control".into()].clone();
    core.source_revision += 1;
    core.artifacts
        .insert("app".into(), "control-app-build-2".into());
    transport
        .execute(model.observe(1, 1, core).unwrap())
        .unwrap();
    assert!(!model.complete(transport.reply(old, values("wrong build"))));
    let fresh = send(&mut model, &mut transport, 1);
    assert_eq!(
        transport.requests()[&fresh].context.artifacts[&"app".into()],
        "control-app-build-2"
    );
    assert_eq!(
        transport.requests()[&fresh].context.selection.image_id,
        Some("app".into())
    );
}

#[test]
fn reconnect_reusing_backend_ids_rejects_old_replies_and_events() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let old = send(&mut model, &mut transport, 1);
    transport.execute(model.disconnect()).unwrap();
    model
        .connect("wire-session".into(), 0, cores(model.config()))
        .unwrap();
    let fresh = send(&mut model, &mut transport, 1);
    let mut late = cores(model.config()).remove(0);
    late.state = RunState::Running;
    late.state_revision = 2;
    assert!(model.observe(1, 1, late).unwrap().is_empty());
    assert!(!model.complete(transport.reply(old, values("prior connection"))));
    assert!(model.complete(transport.reply(fresh, values("new connection"))));
    assert_eq!(ready(&model, 1), "new connection");
}

#[test]
fn wrong_effective_frame_or_revision_is_not_accepted() {
    for field in 0..4 {
        let mut model = session();
        let mut transport = SimulatedTransport::default();
        let id = send(&mut model, &mut transport, 1);
        let mut reply = transport.reply(id, values("mismatched"));
        match field {
            0 => reply.context.selection.frame += 1,
            1 => reply.context.state_revision += 1,
            2 => reply.context.source_revision += 1,
            _ => reply.context.stop_id += 1,
        }
        assert!(!model.complete(reply));
        assert!(matches!(
            model.panel(PanelId(1)).unwrap().status(),
            PanelStatus::Unavailable(_)
        ));
    }
}

#[test]
fn event_gap_makes_all_values_unknown_until_a_complete_snapshot() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let id = send(&mut model, &mut transport, 1);
    model.complete(transport.reply(id, values("before gap")));
    model
        .observe(1, 2, cores(model.config()).remove(1))
        .unwrap();
    assert!(!model.connection().unwrap().synchronized());
    assert!(model
        .connection()
        .unwrap()
        .cores()
        .values()
        .all(|c| c.state == RunState::Unknown));
    assert!(model.inspect(PanelId(1), InspectionQuery::Locals).is_err());
    model
        .connect("wire-session".into(), 3, cores(model.config()))
        .unwrap();
    assert!(model.inspect(PanelId(1), InspectionQuery::Locals).is_ok());
}

#[test]
fn expansion_is_bound_to_saved_context_image_and_frame() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let mut pin = selection(1);
    pin.saved_context = Some("saved-task-1".into());
    model.pin(PanelId(1), pin).unwrap();
    let id = send(&mut model, &mut transport, 1);
    model.complete(transport.reply(id, values("saved")));
    let expansion = model.panel(PanelId(1)).unwrap().expansion(0).unwrap();
    assert!(model.expand(PanelId(2), expansion.clone()).is_err());
    model.pin(PanelId(1), selection(1)).unwrap();
    assert!(model.expand(PanelId(1), expansion).is_err());
}

#[test]
fn capability_absence_never_falls_back_to_global_frame_selection() {
    let mut model = session();
    let mut states = cores(model.config());
    states[0].capabilities.explicit_frames = false;
    model.connect("older-toolkit".into(), 0, states).unwrap();
    assert!(model
        .inspect(PanelId(1), InspectionQuery::Locals)
        .unwrap_err()
        .contains("frame-safe"));
    assert_eq!(model.pending_reads().count(), 0);
}

#[test]
fn reorder_and_rename_preserve_source_intent_and_launch_target() {
    let mut config = config();
    let breakpoint = config.breakpoints[0].clone();
    config.cores.reverse();
    config.cores[1].images.reverse();
    config.cores[1].images[0].elf = "renamed/new-app.elf".into();
    config.cores[1].primary_image = "boot".into();
    config.validate().unwrap();
    assert_eq!(config.breakpoints[0], breakpoint);
    assert_eq!(
        config
            .core(&"control".into())
            .unwrap()
            .run_to
            .as_ref()
            .unwrap()
            .image_id,
        ImageId::from("boot")
    );
    assert_eq!(
        breakpoint
            .targets
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4
    );
}

#[test]
fn duplicate_ids_unknown_targets_and_future_versions_fail_explicitly() {
    let mut cfg = config();
    cfg.cores[1].role = "control".into();
    assert!(cfg.validate().is_err());
    let mut cfg = config();
    cfg.cores[0].images[1].id = "boot".into();
    assert!(cfg.validate().is_err());
    let mut cfg = config();
    cfg.breakpoints[0].targets[0].image_id = "missing".into();
    assert!(cfg.validate().is_err());
    let mut cfg = config();
    cfg.schema_version = 2;
    assert!(cfg.validate().is_err());
}

#[test]
fn pending_requests_and_panels_are_bounded_and_replacement_cancels_the_old_read() {
    let mut model = session();
    for id in 3..=128 {
        model.pin(PanelId(id), selection(0)).unwrap();
    }
    assert!(model.pin(PanelId(129), selection(0)).is_err());
    for _ in 0..1000 {
        let effects = model
            .inspect(
                PanelId(1),
                InspectionQuery::Expression("frame_local".into()),
            )
            .unwrap();
        assert!(effects.len() <= 2);
        assert_eq!(model.pending_reads().count(), 1);
    }
}

#[test]
fn cancelled_and_failed_reads_do_not_keep_old_values_or_retry() {
    let mut model = session();
    let mut transport = SimulatedTransport::default();
    let cancelled = send(&mut model, &mut transport, 1);
    let effects = model.cancel(PanelId(1));
    assert_eq!(effects, vec![Effect::CancelRead(cancelled)]);
    transport.execute(effects).unwrap();
    assert!(!model.complete(transport.reply(cancelled, values("after cancellation"))));
    let failure = send(&mut model, &mut transport, 1);
    let mut reply = transport.reply(failure, vec![]);
    reply.result = Err("read timed out".into());
    assert!(model.complete(reply));
    assert!(matches!(
        model.panel(PanelId(1)).unwrap().status(),
        PanelStatus::Failed(_)
    ));
    assert_eq!(model.pending_reads().count(), 0);
}

#[test]
fn malformed_core_events_and_unannounced_artifact_changes_invalidate_inspection() {
    for malformed in [true, false] {
        let mut model = session();
        let mut transport = SimulatedTransport::default();
        let id = send(&mut model, &mut transport, 1);
        let mut core = cores(model.config()).remove(0);
        if malformed {
            core.artifacts.clear();
        } else {
            core.artifacts
                .insert("app".into(), "unannounced-build".into());
        }
        transport
            .execute(model.observe(1, 1, core).unwrap())
            .unwrap();
        assert!(!model.connection().unwrap().synchronized());
        assert!(transport.was_cancelled(id));
        assert!(!model.complete(transport.reply(id, values("obsolete"))));
    }
}
