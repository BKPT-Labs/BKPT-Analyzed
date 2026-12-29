// SPDX-License-Identifier: GPL-3.0-or-later
//! Real runtime/client/engine acceptance against Toolkit's portable native fixture.
use bkpt_client::protocol;
use bkpt_debug_model::{self as m, config::*};
use bkpt_debug_runtime::{config::*, *};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use tokio::sync::watch;

async fn until(rx: &mut watch::Receiver<Snapshot>, test: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            let value = rx.borrow_and_update().clone();
            assert!(value.error.is_none(), "runtime error: {:?}", value.error);
            for (id, panel) in &value.panels {
                assert!(
                    !matches!(panel.status(), m::PanelStatus::Failed(_)),
                    "panel {id:?}: {:?}",
                    panel.status()
                );
            }
            if test(&value) {
                return value;
            }
            rx.changed().await.expect("runtime ended");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("runtime operation timed out: {:?}", *rx.borrow()))
}
fn ready(s: &Snapshot, id: u64) -> bool {
    s.panels
        .get(&m::PanelId(id))
        .is_some_and(|p| matches!(p.status(), m::PanelStatus::Ready { .. }))
}
fn pin(runtime: &Runtime, id: u64, role: &str, frame: u32) {
    runtime
        .send(Command::Pin(
            m::PanelId(id),
            m::Selection {
                core_role: role.into(),
                image_id: None,
                frame,
                saved_context: None,
            },
        ))
        .unwrap();
}
async fn exercise(runtime: &Runtime, setup: Setup) {
    let mut rx = runtime.snapshots();
    runtime.send(Command::Attach(setup.clone())).unwrap();
    let attached = until(&mut rx, |s| s.phase == Phase::Attached && s.busy.is_none()).await;
    assert_eq!(attached.connection.as_ref().unwrap().cores().len(), 2);
    assert!(attached
        .connection
        .as_ref()
        .unwrap()
        .cores()
        .values()
        .all(|c| c.artifacts.len() == 2));
    for role in ["control", "worker"] {
        for image in ["boot", "app"] {
            let before = rx.borrow().completed_actions;
            runtime
                .send(Command::AddBreakpoint {
                    role: role.into(),
                    image: Some(image.into()),
                    location: "main".into(),
                })
                .unwrap();
            until(&mut rx, |s| {
                s.completed_actions > before && s.busy.is_none()
            })
            .await;
        }
        pin(runtime, 6, role, 0);
        runtime
            .send(Command::Inspect(
                m::PanelId(6),
                m::InspectionQuery::Breakpoints,
            ))
            .unwrap();
        let listed = until(&mut rx, |s| ready(s, 6)).await;
        let m::PanelStatus::Ready {
            data: m::InspectionData::Breakpoints(points),
            ..
        } = listed.panels[&m::PanelId(6)].status()
        else {
            panic!("missing points");
        };
        assert_eq!(points.len(), 2);
        assert!(points.iter().all(|p| p.verified));
        assert_ne!(points[0].address, points[1].address);
        for point in points {
            let before = rx.borrow().completed_actions;
            runtime
                .send(Command::RemoveBreakpoint {
                    role: role.into(),
                    number: point.number.clone(),
                })
                .unwrap();
            until(&mut rx, |s| {
                s.completed_actions > before && s.busy.is_none()
            })
            .await;
        }
    }
    pin(runtime, 20, "control", 0);
    pin(runtime, 21, "worker", 1);
    for id in [20, 21] {
        runtime
            .send(Command::Inspect(
                m::PanelId(id),
                m::InspectionQuery::Disassembly,
            ))
            .unwrap();
    }
    let decoded = until(&mut rx, |s| ready(s, 20) && ready(s, 21)).await;
    for id in [20, 21] {
        assert!(matches!(decoded.panels[&m::PanelId(id)].status(),
            m::PanelStatus::Ready { data: m::InspectionData::Disassembly(rows), .. } if !rows.is_empty()));
    }
    runtime
        .send(Command::Run("worker".into(), RunAction::Continue))
        .unwrap();
    until(&mut rx, |s| {
        s.busy.is_none()
            && s.connection.as_ref().unwrap().cores()[&"worker".into()].state
                == m::RunState::Running
    })
    .await;
    assert!(
        ready(&rx.borrow(), 20),
        "Peer resume must retain control disassembly"
    );
    assert!(
        !ready(&rx.borrow(), 21),
        "Resume must clear worker disassembly"
    );
    for (id, frame) in [(1, 0), (2, 1)] {
        pin(runtime, id, "control", frame);
        runtime
            .send(Command::Inspect(m::PanelId(id), m::InspectionQuery::Locals))
            .unwrap();
    }
    let frames = until(&mut rx, |s| ready(s, 1) && ready(s, 2)).await;
    for (id, frame, name) in [(1, 0, "raw"), (2, 1, "led_state")] {
        match frames.panels[&m::PanelId(id)].status() {
            m::PanelStatus::Ready {
                context,
                data: m::InspectionData::Variables(values),
            } => {
                assert_eq!(context.selection.frame, frame);
                assert!(values.iter().any(|v| v.name == name), "{values:?}");
            }
            other => panic!("{other:?}"),
        }
    }
    for (id, query) in [
        (3, m::InspectionQuery::Stack),
        (4, m::InspectionQuery::Registers),
        (
            5,
            m::InspectionQuery::Memory {
                address: 0x20000000,
                length: 32,
                allow_side_effects: true,
            },
        ),
        (6, m::InspectionQuery::Breakpoints),
    ] {
        pin(runtime, id, "control", 0);
        runtime
            .send(Command::Inspect(m::PanelId(id), query))
            .unwrap();
    }
    until(&mut rx, |s| (3..=6).all(|id| ready(s, id))).await;
    pin(runtime, 7, "control", 1);
    runtime
        .send(Command::Inspect(
            m::PanelId(7),
            m::InspectionQuery::Expression("frame_local".into()),
        ))
        .unwrap();
    let expression = until(&mut rx, |s| ready(s, 7)).await;
    assert!(
        matches!(expression.panels[&m::PanelId(7)].status(), m::PanelStatus::Ready { context, data: m::InspectionData::Variables(v) }
            if context.selection.frame == 1 && v.len() == 1 && v[0].value == "{...}"
                && v[0].type_name.as_deref() == Some("struct sample")
                && v[0].child_expression.as_deref() == Some("frame_local")),
        "Typed expression root: {:?}", expression.panels[&m::PanelId(7)].status()
    );
    // Expressions now use a child probe when advertised. Check the typed scalar
    // root separately from the aggregate, plus the formatted read path.
    for (id, query, expected, expected_type) in [
        (8, m::InspectionQuery::Expression("$r0".into()), "12", Some("unsigned int")),
        (9, m::InspectionQuery::Formatted {
            expression: "led_state".into(), format: "hexadecimal".into(),
        }, "0x2a", None),
    ] {
        pin(runtime, id, "control", 1);
        runtime.send(Command::Inspect(m::PanelId(id), query)).unwrap();
        let scalar = until(&mut rx, |s| ready(s, id)).await;
        assert!(matches!(scalar.panels[&m::PanelId(id)].status(),
            m::PanelStatus::Ready { context, data: m::InspectionData::Variables(v) }
                if context.selection.frame == 1 && v.len() == 1 && v[0].value == expected
                    && v[0].type_name.as_deref() == expected_type),
            "Scalar expression: {:?}", scalar.panels[&m::PanelId(id)].status());
    }
    runtime
        .send(Command::Inspect(
            m::PanelId(7),
            m::InspectionQuery::Children("frame_local".into()),
        ))
        .unwrap();
    until(&mut rx, |s| matches!(s.panels.get(&m::PanelId(7)).map(|p| p.status()), Some(m::PanelStatus::Ready { data: m::InspectionData::Variables(v), .. }) if v.iter().any(|v| v.name == "value" && v.value == "7"))).await;
    // A newer core event invalidates every earlier snapshot on that core only.
    runtime
        .send(Command::Run("control".into(), RunAction::Continue))
        .unwrap();
    until(&mut rx, |s| {
        s.busy.is_none()
            && s.connection.as_ref().unwrap().cores()[&"control".into()].state
                == m::RunState::Running
    })
    .await;
    assert!(!ready(&rx.borrow(), 1) && !ready(&rx.borrow(), 2));
    assert!(!ready(&rx.borrow(), 20));
    runtime.send(Command::Disconnect).unwrap();
    until(&mut rx, |s| {
        s.phase == Phase::Idle && s.cleanup.as_ref().is_some_and(|c| c.confirmed)
    })
    .await;
    runtime.send(Command::Attach(setup)).unwrap();
    let again = until(&mut rx, |s| s.phase == Phase::Attached && s.busy.is_none()).await;
    assert!(!ready(&again, 1));
    pin(runtime, 1, "control", 1);
    runtime
        .send(Command::Inspect(m::PanelId(1), m::InspectionQuery::Locals))
        .unwrap();
    until(&mut rx, |s| ready(s, 1)).await;
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let config: protocol::DebugConfig =
        serde_json::from_slice(&std::fs::read(&args[2]).unwrap()).unwrap();
    assert_eq!(
        config.probe.serial, "fixture",
        "Only simulated fixture tools are allowed"
    );
    assert_eq!(config.cores.len(), 2);
    let roles = ["control", "worker"];
    let session = SessionConfig {
        schema_version: 1,
        cores: config
            .cores
            .iter()
            .zip(roles)
            .map(|(c, role)| CoreConfig {
                role: role.into(),
                label: role.into(),
                primary_image: ImageId(c.primary_image.clone().unwrap()),
                run_to: None,
                images: c
                    .images
                    .iter()
                    .map(|i| ImageConfig {
                        id: ImageId(i.id.clone()),
                        elf: i.elf.to_string_lossy().into(),
                        extra: Extra::new(),
                    })
                    .collect(),
                extra: Extra::new(),
            })
            .collect(),
        breakpoints: vec![],
        simulator: None,
        extra: Extra::new(),
    };
    let mut cores = BTreeMap::new();
    for (c, role) in config.cores.iter().zip(roles) {
        cores.insert(
            role.into(),
            CoreBinding {
                endpoint: Some(c.id.clone()),
                cpuid: Some(c.cpuid),
                ..Default::default()
            },
        );
    }
    let string = |p: Option<PathBuf>| {
        p.map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let local = LocalBindings {
        cores,
        hardware: Hardware {
            engine: PathBuf::from(&args[1]).to_string_lossy().into(),
            gdb: string(config.tools.gdb),
            serial: "fixture".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let setup = Setup {
        launch_artifacts: None,
        app_toolkit: None,
        app_tools: bkpt_debug_runtime::toolchain::ToolPaths {
            native_directory: config.tools.probe_host.and_then(|host| Some(host.parent()?.to_owned())),
            ..Default::default()
        },
        app_simulators: Vec::new(),
        probes: Default::default(),
        record_sessions: false,
        record_full_stack_frames: false,
        record_rtos_tasks: false,
        record_instruction_trace: false,
        root: std::env::current_dir().unwrap(),
        session,
        local,
    };
    let runtime = std::sync::Arc::new(Runtime::new(setup.clone()).unwrap());
    let owner = runtime.clone();
    let exercised = tokio::spawn(async move {
        exercise(&owner, setup.clone()).await;
        let mut rx = owner.snapshots();
        owner.send(Command::Disconnect).unwrap();
        until(&mut rx, |s| {
            s.phase == Phase::Idle && s.cleanup.as_ref().is_some_and(|c| c.confirmed)
        })
        .await;
        owner
            .send(Command::Open {
                setup: setup.clone(),
                mode: SessionMode::Attach,
            })
            .unwrap();
        until(&mut rx, |s| {
            s.phase == Phase::Attached
                && s.busy.is_none()
                && s.connection
                    .as_ref()
                    .is_some_and(|c| c.cores().values().all(|c| c.state == m::RunState::Running))
                && s.controls.cores.values().all(|c| c.pending.is_none())
        })
        .await;
        owner.send(Command::Disconnect).unwrap();
        until(&mut rx, |s| {
            s.phase == Phase::Idle && s.cleanup.as_ref().is_some_and(|c| c.confirmed)
        })
        .await;
        owner
            .send(Command::Open {
                setup,
                mode: SessionMode::Start,
            })
            .unwrap();
        until(&mut rx, |s| {
            s.phase == Phase::Attached
                && s.busy.is_none()
                && s.connection
                    .as_ref()
                    .is_some_and(|c| c.cores().values().all(|c| c.state == m::RunState::Halted))
        })
        .await;
    })
    .await;
    let report = runtime.shutdown().await;
    assert!(report.confirmed, "{}", report.message);
    exercised.expect("acceptance failed; cleanup has completed");
    println!("two cores, four ELFs, independent frames, mixed execution, typed views, Start/Attach policies, reconnect and cleanup passed");
}
