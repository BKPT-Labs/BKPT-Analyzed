// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless acceptance of the native apps' runtime, driven by the HIL rack owner.
//! The caller supplies project settings and owns all probe/power reservations.
use bkpt_debug_model::{self as m, config::SessionConfig};
use bkpt_debug_runtime::{config::*, *};
use serde_json::json;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::watch;

async fn until(rx: &mut watch::Receiver<Snapshot>, test: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            let snapshot = rx.borrow_and_update().clone();
            if test(&snapshot) {
                return snapshot;
            }
            rx.changed()
                .await
                .expect("runtime stopped before acceptance completed");
        }
    })
    .await
    .unwrap_or_else(|_| {
        let s = rx.borrow();
        panic!(
            "runtime timed out: phase={:?}, busy={:?}, error={:?}, cleanup={:?}, actions={}",
            s.phase, s.busy, s.error, s.cleanup, s.completed_actions
        )
    })
}

fn milestone(root: &Path, name: &str, detail: serde_json::Value) {
    let path = root.join(format!("{name}.json"));
    let pending = path.with_extension("tmp");
    std::fs::write(&pending, serde_json::to_vec_pretty(&detail).unwrap()).unwrap();
    std::fs::rename(pending, path).unwrap();
    println!("{name}: {detail}");
}

async fn attached(runtime: &Runtime, rx: &mut watch::Receiver<Snapshot>, setup: Setup) -> Snapshot {
    runtime.send(Command::Attach(setup)).unwrap();
    let snapshot = until(rx, |s| s.phase == Phase::Attached && s.busy.is_none()).await;
    assert_eq!(snapshot.phase, Phase::Attached, "{:?}", snapshot.error);
    assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
    assert!(
        snapshot.cleanup.is_none(),
        "new session retained stale cleanup"
    );
    assert!(snapshot
        .controls
        .cores
        .values()
        .all(|c| c.pending.is_none() && c.continue_.enabled));
    for (index, role) in snapshot
        .connection
        .as_ref()
        .unwrap()
        .cores()
        .keys()
        .enumerate()
    {
        let panel = m::PanelId(100 + index as u64);
        runtime
            .send(Command::Pin(
                panel,
                m::Selection {
                    core_role: role.clone(),
                    image_id: None,
                    frame: 0,
                    saved_context: None,
                },
            ))
            .unwrap();
        runtime
            .send(Command::Inspect(panel, m::InspectionQuery::Registers))
            .unwrap();
        let read = until(rx, |s| {
            s.panels.get(&panel).is_some_and(|p| {
                matches!(
                    p.status(),
                    m::PanelStatus::Ready { .. } | m::PanelStatus::Failed(_)
                )
            })
        })
        .await;
        assert!(
            matches!(read.panels[&panel].status(),
            m::PanelStatus::Ready { data: m::InspectionData::Registers(registers), .. } if !registers.is_empty()),
            "register inspection failed: {:?}",
            read.panels[&panel].status()
        );
    }
    snapshot
}

async fn disconnected(runtime: &Runtime, rx: &mut watch::Receiver<Snapshot>) {
    let epoch = rx.borrow().session_epoch;
    runtime.send(Command::Disconnect).unwrap();
    let snapshot = until(rx, |s| s.session_epoch > epoch && s.busy.is_none()).await;
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.connection.is_none());
    let cleanup = snapshot.cleanup.unwrap();
    assert!(
        cleanup.confirmed && cleanup.processes_released && !cleanup.forced,
        "{cleanup:?}"
    );
}

async fn exercise(runtime: &Runtime, setup: Setup, root: &Path, loss: bool) {
    let mut rx = runtime.snapshots();
    let mut wrong = setup.clone();
    let first = wrong.local.cores.values_mut().next().unwrap();
    first.cpuid = Some(first.cpuid.unwrap() ^ 0x10);
    runtime.send(Command::Attach(wrong)).unwrap();
    let failed = until(&mut rx, |s| {
        s.busy.is_none()
            && (s.phase == Phase::Attached
                || s.error.is_some() && s.cleanup.as_ref().is_some_and(|c| c.processes_released))
    })
    .await;
    assert_eq!(
        failed.phase,
        Phase::Idle,
        "failed attach must permit explicit retry"
    );
    assert!(failed.connection.is_none());
    assert!(
        failed
            .error
            .as_ref()
            .unwrap()
            .to_lowercase()
            .contains("cpuid"),
        "{:?}",
        failed.error
    );
    milestone(
        root,
        "failed-attach",
        json!({"error":failed.error,"cleanup":failed.cleanup}),
    );

    let mut identities = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let opened = attached(runtime, &mut rx, setup.clone()).await;
        assert!(
            identities.insert(opened.connection.as_ref().unwrap().session_id().to_owned()),
            "session identity repeated across runtime reconnects"
        );
        disconnected(runtime, &mut rx).await;
    }
    milestone(root, "reconnected", json!({"sessions":identities}));
    if !loss {
        return;
    }
    let opened = attached(runtime, &mut rx, setup.clone()).await;
    let old_epoch = opened.session_epoch;
    let old_session = opened.connection.as_ref().unwrap().session_id().to_owned();
    runtime
        .send(Command::RunGroup(GroupAction::Continue))
        .unwrap();
    until(&mut rx, |s| {
        s.connection
            .as_ref()
            .is_some_and(|c| c.cores().values().all(|c| c.state == m::RunState::Running))
            && s.controls.cores.values().all(|c| c.pending.is_none())
    })
    .await;
    milestone(root, "ready-for-loss", json!({"session":old_session}));
    let failed = until(&mut rx, |s| {
        s.session_epoch > old_epoch
            && s.busy.is_none()
            && s.cleanup.as_ref().is_some_and(|c| c.processes_released)
    })
    .await;
    assert_eq!(
        failed.phase,
        Phase::Idle,
        "released host resources must permit retry"
    );
    assert!(failed.connection.is_none());
    assert!(
        !failed.cleanup.as_ref().unwrap().confirmed,
        "absent probe cannot confirm target cleanup"
    );
    let error = failed
        .error
        .as_ref()
        .expect("lost target needs a visible error");
    assert!(
        error.contains("Connect again") && error.contains("could not be verified"),
        "{error}"
    );
    assert!(failed
        .controls
        .cores
        .values()
        .all(|c| !c.continue_.enabled && !c.pause.enabled && c.pending.is_none()));
    assert!(
        failed
            .panels
            .values()
            .all(|p| !matches!(p.status(), m::PanelStatus::Ready { .. })),
        "lost target retained stale inspection values"
    );
    milestone(
        root,
        "probe-lost",
        json!({"error":error,"cleanup":failed.cleanup,"epoch":failed.session_epoch}),
    );
    tokio::time::timeout(Duration::from_secs(60), async {
        while !root.join("power-restored.json").is_file() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("rack owner did not confirm probe return");
    let restored = attached(runtime, &mut rx, setup).await;
    assert_ne!(
        restored.connection.as_ref().unwrap().session_id(),
        old_session
    );
    disconnected(runtime, &mut rx).await;
    milestone(
        root,
        "recovered",
        json!({"session":restored.connection.as_ref().unwrap().session_id()}),
    );
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    assert!(
        args.len() == 3 || (args.len() == 4 && args[3] == "probe-loss"),
        "usage: recovery_acceptance PROJECT_SETTINGS_DIR EVIDENCE_DIR [probe-loss]"
    );
    let settings = Path::new(&args[1]);
    let session: SessionConfig =
        serde_json::from_slice(&std::fs::read(settings.join("session.json")).unwrap()).unwrap();
    let local: LocalBindings =
        serde_json::from_slice(&std::fs::read(settings.join("local.json")).unwrap()).unwrap();
    let setup = Setup {
        launch_artifacts: None,
        app_toolkit: None,
        app_tools: Default::default(),
        app_simulators: Vec::new(),
        probes: Default::default(),
        record_sessions: false,
        record_full_stack_frames: false,
        record_rtos_tasks: false,
        record_instruction_trace: false,
        root: settings.to_path_buf(),
        session,
        local,
    };
    let evidence = std::path::PathBuf::from(&args[2]);
    std::fs::create_dir_all(&evidence).unwrap();
    for name in [
        "failed-attach",
        "reconnected",
        "ready-for-loss",
        "probe-lost",
        "power-restored",
        "recovered",
        "finished",
    ] {
        assert!(
            !evidence.join(format!("{name}.json")).exists(),
            "use a fresh evidence directory"
        );
    }
    let loss = args.get(3).is_some_and(|v| v == "probe-loss");
    let runtime = Arc::new(Runtime::new(setup.clone()).unwrap());
    let owner = runtime.clone();
    let root = evidence.clone();
    let mut task = tokio::spawn(async move { exercise(&owner, setup, &root, loss).await });
    let exercised = tokio::select! {
        result = &mut task => result.map_err(|e| e.to_string()),
        _ = async {
            let end = tokio::time::Instant::now() + Duration::from_secs(300);
            while !evidence.join("cancel.json").is_file() && tokio::time::Instant::now() < end {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => {
            task.abort();
            let _ = task.await;
            Err("rack owner cancelled or overall deadline expired".into())
        }
    };
    let cleanup = runtime.shutdown().await;
    milestone(
        &evidence,
        "finished",
        json!({"passed":exercised.is_ok(),"cleanup":cleanup}),
    );
    assert!(cleanup.processes_released, "{cleanup:?}");
    exercised.expect("native runtime recovery acceptance failed; shutdown completed");
    assert!(cleanup.confirmed && !cleanup.forced, "{cleanup:?}");
}
