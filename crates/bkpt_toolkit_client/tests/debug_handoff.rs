// SPDX-License-Identifier: GPL-3.0-or-later
//! Exercise the shipping debugger and saved Studio bindings on an explicitly reserved probe.
use bkpt_debug_model::RunState;
use bkpt_debug_runtime::{app_settings::AppSettings, Command, DebugActor, GrantedBy, HandoffPhase, Runtime, Snapshot};
use futures::FutureExt as _;
use serde_json::json;
use std::{env, path::PathBuf, time::Duration};

#[test]
#[ignore = "requires a reserved probe, project, installed Toolkit and application settings"]
fn live_agent_handoff_preserves_run_state() {
    let required = |key| env::var(key).unwrap_or_else(|_| panic!("Set {key}"));
    let root = PathBuf::from(required("BKPT_HANDOFF_PROJECT"));
    let toolkit = PathBuf::from(required("BKPT_TOOLKIT"));
    let settings = AppSettings::load(&PathBuf::from(required("BKPT_HANDOFF_SETTINGS"))).unwrap();
    let mut setup = bkpt_toolkit_client::configuration::load_project(&root, toolkit).unwrap();
    assert_eq!(setup.local.hardware.serial, required("BKPT_HANDOFF_PROBE_SERIAL"));
    assert!(!setup.local.hardware.serial.trim().is_empty());
    assert_ne!(setup.local.hardware.serial.to_ascii_lowercase(), "auto");
    assert_eq!(setup.session.cores.len(), 1);
    let role = setup.session.cores[0].role.clone();
    setup.app_tools = settings.tools;
    setup.record_sessions = false;
    let watch = env::var("BKPT_HANDOFF_COUNTER").ok().map(|name| {
        let config = setup.effective_config().unwrap();
        let image = &config.cores[0].images[0];
        bkpt_debug_runtime::SymbolWatch {
            rtos: None, peripheral: None, image: image.id.0.clone(), name,
            elf: setup.path(&image.elf), scalar: Some(bkpt_debug_runtime::ScalarType::U32),
            interval_ms: 25, event_interval_ms: 50, enabled: true,
            source: bkpt_debug_runtime::WatchSource::Poll, graph: true,
        }
    });
    let runtime = Runtime::new(setup.clone()).unwrap();
    let observed = |snapshot: &Snapshot| snapshot.connection.as_ref().unwrap().cores()[&role].state.clone();
    let conversation = "handoff-acceptance";
    let observation_time = env::var("BKPT_HANDOFF_OBSERVE_MS").ok()
        .map(|value| Duration::from_millis(value.parse().unwrap())).unwrap_or_default();
    let exercise = async {
        let mut snapshots = runtime.snapshots();
        runtime.send(Command::UpdateConfiguration(setup)).unwrap();
        let initial = loop {
            let state = snapshots.borrow_and_update().agent_view();
            if state.configuration.is_some() && state.busy.is_none() { break state; }
            snapshots.changed().await.unwrap();
        };
        runtime.agent_attach_at(conversation.into(), Some(false), GrantedBy::Human, &initial)
            .unwrap().await.unwrap().unwrap();
        if let Some(watch) = &watch {
            runtime.send(Command::SetSymbolWatches { role: role.clone(), watches: vec![watch.clone()] }).unwrap();
            loop {
                let ready = {
                    let state = snapshots.borrow_and_update();
                    assert!(state.error.is_none(), "{:?}", state.error);
                    state.live_watches.get(&role).is_some_and(|list| list.activity.is_some() && !list.pending)
                };
                if ready { break; }
                snapshots.changed().await.unwrap();
            }
        }
        for (operation, expected, human_takeover) in [
            ("run.continue", RunState::Running, false),
            ("run.pause", RunState::Halted, false),
            ("run.continue", RunState::Running, true),
            ("run.pause", RunState::Halted, true),
        ] {
            let mut state = snapshots.borrow().agent_view();
            if !state.control.owned_by(conversation) {
                let request = runtime.request_agent_control_at(conversation.into(), "Verify handoff".into(), &state)
                    .unwrap().await.unwrap().unwrap();
                runtime.grant_agent_control(request.id).unwrap().await.unwrap().unwrap();
                state = snapshots.borrow().agent_view();
            }
            let args = if operation == "run.continue" { json!({"wait":false}) } else { json!({}) };
            let result = runtime.agent_execute_at(conversation.into(), role.clone(), operation.into(), args, &state)
                .unwrap().await.unwrap().unwrap();
            assert_eq!(result.outcome, "completed", "{result:?}");
            let released = if human_takeover {
                runtime.take_control("Human took control");
                loop {
                    let snapshot = snapshots.borrow_and_update().agent_view();
                    if snapshot.control.driver == DebugActor::Human && snapshot.control.phase == HandoffPhase::Ready {
                        break snapshot;
                    }
                    snapshots.changed().await.unwrap();
                }
            } else {
                runtime.release_agent_confirmed(conversation.into()).await.unwrap()
            };
            assert_eq!(released.control.driver, DebugActor::Human);
            assert_eq!(released.control.phase, HandoffPhase::Ready);
            assert_eq!(observed(&released), expected);
            if expected == RunState::Running && watch.is_some() {
                let mut first = None;
                let release_time = std::time::Instant::now();
                loop {
                    let sample = snapshots.borrow_and_update().live_watches.get(&role)
                        .and_then(|watches| watches.rows.first())
                        .and_then(|row| row.series.last()).copied();
                    if let Some(sample) = sample {
                        let start = first.get_or_insert(sample);
                        if sample.time_us > start.time_us && sample.value != start.value
                            && release_time.elapsed() >= Duration::from_millis(500) {
                            println!("post-handoff RAM counter: {} -> {}", start.value, sample.value);
                            break;
                        }
                    }
                    snapshots.changed().await.unwrap();
                }
            }
            if expected == RunState::Halted && let Some(counter) = &watch {
                use bkpt_debug_model::{InspectionData, InspectionQuery, PanelId, PanelStatus, Selection};
                let mut values = Vec::new();
                for id in [1, 2] {
                    runtime.send(Command::Pin(PanelId(id), Selection {
                        core_role: role.clone(), image_id: Some(counter.image.as_str().into()), frame: 0,
                        saved_context: None,
                    })).unwrap();
                    runtime.send(Command::Inspect(PanelId(id), InspectionQuery::Expression(counter.name.clone()))).unwrap();
                    loop {
                        let value = {
                            let current = snapshots.borrow_and_update();
                            match current.panels.get(&PanelId(id)).map(|panel| panel.status()) {
                                Some(PanelStatus::Ready { data: InspectionData::Variables(rows), .. }) => Some(rows[0].value.clone()),
                                Some(PanelStatus::Failed(reason)) => panic!("Halted counter read failed: {reason:?}"),
                                _ => None,
                            }
                        };
                        if let Some(value) = value {
                            let number = match value.strip_prefix("0x") {
                                Some(hex) => u32::from_str_radix(hex, 16),
                                None => value.parse::<u32>(),
                            }.expect("counter must be a readable integer");
                            values.push(number);
                            break;
                        }
                        snapshots.changed().await.unwrap();
                    }
                    runtime.send(Command::ClosePanel(PanelId(id))).unwrap();
                    smol::Timer::after(Duration::from_millis(250)).await;
                }
                assert_eq!(values[0], values[1], "firmware counter advanced while halted");
                println!("post-handoff halted counter: {} -> {}", values[0], values[1]);
            }
            let before = snapshots.borrow().completed_actions;
            runtime.send(Command::RefreshStatus).unwrap();
            loop {
                let current = snapshots.borrow_and_update().clone();
                assert!(current.error.is_none(), "{:?}", current.error);
                if current.completed_actions > before && current.busy.is_none() {
                    assert_eq!(current.control.driver, DebugActor::Human);
                    assert_eq!(observed(&current), expected);
                    println!("{}: {expected:?}, confirmed by live session.status",
                        if human_takeover { "human takeover" } else { "agent release" });
                    smol::Timer::after(observation_time).await;
                    break;
                }
                snapshots.changed().await.unwrap();
            }
        }
    };
    let outcome = futures::executor::block_on(std::panic::AssertUnwindSafe(smol::future::or(
        exercise, async { smol::Timer::after(Duration::from_secs(120)).await; panic!("Live handoff timed out") },
    )).catch_unwind());
    let cleanup = runtime.shutdown_before_exit();
    assert!(cleanup.confirmed, "{}", cleanup.message);
    outcome.unwrap();
}
