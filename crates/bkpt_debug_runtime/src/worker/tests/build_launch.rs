// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::launch::{ImageSet, LaunchArtifacts, LaunchImage};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Debug)]
struct Images {
    root: PathBuf,
    images: Vec<LaunchImage>,
    entered: AtomicBool,
    wait: bool,
    reject: bool,
}
impl ImageSet for Images {
    fn root(&self) -> &Path {
        &self.root
    }
    fn label(&self) -> &str {
        "Dual core"
    }
    fn images(&self) -> &[LaunchImage] {
        &self.images
    }
    fn verify(&self, cancelled: &AtomicBool) -> std::result::Result<(), String> {
        self.entered.store(true, Ordering::Release);
        while self.wait && !cancelled.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        if self.reject {
            return Err("source changed".into());
        }
        Ok(())
    }
    fn editor_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }
    fn compiled_path(
        &self,
        target: &m::config::ImageTarget,
        _: &Path,
    ) -> std::result::Result<Option<PathBuf>, String> {
        Ok(Some(
            self.root
                .join("staged")
                .join(&target.core_role.0)
                .join("main.c"),
        ))
    }
}
impl Drop for Images {
    fn drop(&mut self) {
        for image in &self.images {
            std::fs::remove_file(&image.path).unwrap();
        }
        std::fs::remove_dir(&self.root).unwrap();
    }
}

async fn prepared(wait: bool, reject: bool) -> (Worker, Setup, Arc<Images>) {
    let mut worker = worker().await;
    worker.state.model.disconnect();
    worker.state.view.phase = Phase::Idle;
    let mut setup = worker.state.setup.clone();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    setup.root = std::env::temp_dir().join(format!("bkpt-launch-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&setup.root).unwrap();
    setup.local.hardware.serial = "fixture".into();
    let images = setup
        .session
        .cores
        .iter()
        .flat_map(|core| {
            core.images.iter().map(|image| {
                let path = setup
                    .root
                    .join(format!("frozen-{}-{}.elf", core.role.0, image.id.0));
                std::fs::write(&path, b"fixture").unwrap();
                LaunchImage {
                    target: m::config::ImageTarget {
                        core_role: core.role.clone(),
                        image_id: image.id.clone(),
                    },
                    source_path: path.clone(),
                    core_label: core.label.clone(),
                    image_label: image.id.0.clone(),
                    path,
                    security: None,
                }
            })
        })
        .collect();
    let images = Arc::new(Images {
        root: setup.root.clone(),
        images,
        entered: AtomicBool::new(false),
        wait,
        reject,
    });
    let launch = LaunchArtifacts::new(images.clone())
        .unwrap()
        .apply(&setup)
        .unwrap();
    (worker, launch, images)
}

#[tokio::test]
async fn passive_configuration_updates_roles_without_starting_toolkit() {
    let (mut worker, setup, images) = prepared(false, false).await;
    worker
        .command(Command::UpdateConfiguration(setup.clone()))
        .await
        .unwrap();
    assert_eq!(worker.state.setup, setup);
    assert!(worker.process.is_none());
    assert!(worker.tasks.is_empty());
    assert!(!images.entered.load(Ordering::Acquire));
    assert!(worker.launch_setup.is_none());
    worker
        .open(setup.clone(), crate::SessionMode::Start)
        .await
        .unwrap();
    worker.publish();
    assert!(worker.updates.borrow().launch_setup.is_some());
    worker
        .command(Command::UpdateConfiguration(setup))
        .await
        .unwrap();
    worker.close().await;
    assert!(worker.launch_setup.is_none());
    assert!(worker.updates.borrow().launch_setup.is_none());
}

#[tokio::test]
async fn simulator_discovery_takes_the_configuration_without_listing_probes() {
    let (mut worker, mut setup, _images) = prepared(false, false).await;
    let simulator = crate::app_settings::SimulatorInstance {
        id: "sim-a".into(),
        provider: "fixture".into(),
        label: "Fixture".into(),
        executable: std::env::temp_dir().join("sim"),
        env: Default::default(),
    };
    setup.app_simulators.push(simulator.clone());
    setup.select_simulator(&simulator, "cortex-m").unwrap();
    worker.command(Command::Discover(setup.clone())).await.unwrap();
    assert_eq!(worker.state.setup, setup);
    assert!(worker.process.is_none(), "no Toolkit is started just to list probes");
    assert!(worker.tasks.is_empty());
    assert!(worker.state.view.busy.is_none());
}

#[tokio::test]
async fn a_provider_listing_applies_only_to_the_toolkit_process_that_answered() {
    let (mut worker, _setup, _images) = prepared(false, false).await;
    let listing = |name: &str| -> Result<Reply<p::simulator::ProviderList>> {
        Ok(Reply {
            order: 0,
            event_sequence: 0,
            wire_bytes: 0,
            session_id: None,
            scope: None,
            state_revision: None,
            stop_id: None,
            result: serde_json::from_value(json!({"providers": [{
                "id": "fixture", "name": name, "vendor": "Test", "executable_name": "sim",
                "platforms": {}, "capabilities": [], "source": "embedded"
            }]}))
            .unwrap(),
        })
    };
    worker.transport_generation = 2;
    worker.state.view.busy = Some("Starting configured cores".into());
    worker.finish(Job::ProvidersListed(1, listing("from an earlier process")));
    assert!(worker.state.view.simulator_providers.is_none());
    worker.finish(Job::ProvidersListed(2, listing("current")));
    let providers = worker.state.view.simulator_providers.clone().unwrap();
    assert_eq!(providers.providers[0].name, "current");
    assert_eq!(
        worker.state.view.busy.as_deref(),
        Some("Starting configured cores"),
        "the background listing never ends the operation that started Toolkit"
    );
}

#[tokio::test]
async fn a_background_provider_listing_never_counts_as_the_operation_holding_busy() {
    let (mut worker, mut setup, _images) = prepared(false, false).await;
    let simulator = crate::app_settings::SimulatorInstance {
        id: "sim-a".into(),
        provider: "fixture".into(),
        label: "Fixture".into(),
        executable: std::env::temp_dir().join("sim"),
        env: Default::default(),
    };
    setup.app_simulators.push(simulator.clone());
    setup.select_simulator(&simulator, "cortex-m").unwrap();
    worker.state.setup = setup;
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.transport_generation = 1;
    worker.refresh_simulator_providers();
    // A command that fails after spawning Toolkit clears busy only when no
    // operation is pending; the listing must not look like one.
    assert!(worker.tasks.is_empty());
    assert_eq!(worker.listings.len(), 1);
    let request = peer.request().await;
    assert_eq!(request["op"], "simulator.providers");
    peer.send(json!({"id":request["id"],"ok":true,"result":{"providers":[]}})).await;
    let job = worker.listings.join_next().await.unwrap().unwrap();
    worker.finish(job);
    assert!(worker.state.view.simulator_providers.is_some());
    connection.close().await;
}

#[tokio::test]
async fn passive_preview_preserves_cleanup_failure_and_journal_after_close() {
    let (mut worker, setup, _) = prepared(false, false).await;
    worker
        .command(Command::UpdateConfiguration(setup.clone()))
        .await
        .unwrap();
    worker
        .open(setup.clone(), crate::SessionMode::Start)
        .await
        .unwrap();
    worker.state.view.cleanup = Some(CleanupReport {
        confirmed: false,
        processes_released: true,
        forced: true,
        message: "Target cleanup was not confirmed".into(),
    });
    worker.close().await;
    worker
        .state
        .view
        .record_error("Debug session ended; target register cleanup could not be verified".into());
    worker.state.view.events.push(crate::JournalEvent::new(
        crate::EventKind::Session,
        "Debugger",
        "Preserve this session's evidence",
        Default::default(),
    ));
    let epoch = worker.state.view.session_epoch;
    let events = worker.state.view.events.len();
    let error = worker.state.view.error.clone();
    worker
        .command(Command::UpdateConfiguration(setup.clone()))
        .await
        .unwrap();
    assert_eq!(worker.state.view.session_epoch, epoch);
    assert_eq!(worker.state.view.error, error);
    assert_eq!(worker.state.view.events.len(), events);
    assert!(!worker.state.view.cleanup.as_ref().unwrap().confirmed);
    assert_eq!(worker.state.setup, setup);
    assert!(worker.launch_setup.is_none());
}

#[tokio::test]
async fn preview_changes_preserve_idle_transport_and_busy_updates_are_inert() {
    let (mut worker, setup, _) = prepared(false, false).await;
    worker
        .command(Command::UpdateConfiguration(setup.clone()))
        .await
        .unwrap();
    let epoch = worker.state.view.session_epoch;
    let mut manual = setup.clone();
    manual.launch_artifacts = None;
    worker.prepare_configuration(manual.clone()).await.unwrap();
    assert_eq!(
        worker.state.view.session_epoch, epoch,
        "ELF changes must not close Toolkit"
    );
    worker.prepare_configuration(setup.clone()).await.unwrap();
    assert_eq!(worker.state.view.session_epoch, epoch);
    worker.state.view.busy = Some("Discovering probes".into());
    worker
        .command(Command::UpdateConfiguration(manual.clone()))
        .await
        .unwrap();
    assert_eq!(worker.state.setup, setup);
    assert_eq!(
        worker.state.view.busy.as_deref(),
        Some("Discovering probes")
    );
    worker.state.view.busy = None;
    worker.state.view.phase = Phase::Failed;
    worker.state.view.error = Some("Keep the connection error".into());
    worker
        .command(Command::UpdateConfiguration(manual.clone()))
        .await
        .unwrap();
    assert_eq!(worker.state.view.phase, Phase::Failed);
    assert_eq!(
        worker.state.view.error.as_deref(),
        Some("Keep the connection error")
    );
    worker.state.view.phase = Phase::Idle;
    worker.state.view.recorded_mode = true;
    worker
        .command(Command::UpdateConfiguration(manual.clone()))
        .await
        .unwrap();
    assert_eq!(worker.state.setup, setup);
    worker.state.view.recorded_mode = false;
    worker
        .command(Command::UpdateConfiguration(manual.clone()))
        .await
        .unwrap();
    assert_eq!(worker.state.setup, manual);
}

#[tokio::test]
async fn discovery_preserves_project_roles_and_only_reuses_matching_build_images() {
    let (mut worker, mut setup, mut images) = prepared(false, false).await;
    setup.launch_artifacts = None;
    let mut draft = Setup::draft(setup.root.clone());
    draft.local.hardware.serial = "fixture".into();
    Arc::get_mut(&mut images).unwrap().images[0].target = m::config::ImageTarget {
        core_role: "application".into(),
        image_id: "app".into(),
    };
    let preview = LaunchArtifacts::new(images).unwrap().apply(&draft).unwrap();
    worker.prepare_configuration(preview).await.unwrap();
    worker.apply_scan(crate::discovery::scan_fixture()).unwrap();
    assert!(worker.state.view.scan.is_some());
    assert_eq!(worker.state.setup.session.cores, draft.session.cores);
    assert!(worker.state.setup.launch_artifacts.is_some());
    assert!(worker.state.setup.effective_config().is_ok());
    let mut unmatched = draft;
    unmatched.session.cores[0].role = "another-role".into();
    assert!(worker.state.setup.launch_artifacts.as_ref().unwrap().apply(&unmatched).is_err());
}

#[tokio::test]
async fn stale_symbol_reply_cannot_replace_a_reconfigured_offline_catalog() {
    let (mut worker, setup, _) = prepared(false, false).await;
    worker.prepare_configuration(setup.clone()).await.unwrap();
    let (connection, _peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    let panel = m::PanelId(991);
    worker.read_symbols(panel, "control".into(), String::new(), Some("app".into())).await.unwrap();
    let old = worker.state.view.symbols[&panel].clone();
    let mut manual = setup;
    manual.launch_artifacts = None;
    worker.command(Command::UpdateConfiguration(manual)).await.unwrap();
    worker.read_symbols(panel, "control".into(), String::new(), Some("app".into())).await.unwrap();
    let generation = worker.state.view.symbols[&panel].generation;
    assert!(generation > old.generation);
    worker.finish_symbols(panel, old, Err("stale image result".into()));
    let current = &worker.state.view.symbols[&panel];
    assert_eq!(current.generation, generation);
    assert!(current.loading && current.error.is_none());
    worker.close().await;
    connection.close().await;
}

#[tokio::test]
async fn stale_build_fails_before_toolkit_is_started_and_can_be_cancelled() {
    let (mut worker, setup, images) = prepared(false, true).await;
    worker.open(setup, crate::SessionMode::Start).await.unwrap();
    assert!(worker.process.is_none());
    let job = worker.tasks.join_next().await.unwrap().unwrap();
    worker.finish_launch_job(job).await;
    assert!(images.entered.load(Ordering::Acquire));
    assert!(worker.process.is_none());
    assert!(worker.state.view.busy.is_none());
    assert!(
        worker
            .state
            .view
            .error
            .as_ref()
            .unwrap()
            .contains("source changed")
    );

    let (mut worker, setup, images) = prepared(true, false).await;
    worker.open(setup, crate::SessionMode::Start).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !images.entered.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), worker.close())
        .await
        .unwrap();
    assert!(result.processes_released);
    assert!(worker.launch_cancel.is_none());
    assert!(worker.tasks.is_empty());
    assert!(worker.process.is_none());
}

#[tokio::test]
async fn deferred_agent_attach_failure_does_not_own_the_next_human_session() {
    let (mut worker, setup, images) = prepared(false, true).await;
    worker.command(Command::UpdateConfiguration(setup)).await.unwrap();
    let (reply, result) = tokio::sync::oneshot::channel();
    worker.command(Command::AgentAttach(crate::agent::AgentAttach {
        conversation: "creator".into(),
        fence: crate::ControlFence::capture(&worker.state.snapshot()),
        setup: Arc::new(worker.state.setup.clone()),
        launch: None,
        record: Some(true),
        available: true,
        allowed_by: crate::GrantedBy::Settings,
        reply,
    })).await.unwrap();
    assert!(worker.state.view.control.driven_by("creator"));
    assert_eq!(
        worker.state.view.control.reason.as_deref(),
        Some("Session created; allowed by tool permission settings")
    );
    let job = worker.tasks.join_next().await.unwrap().unwrap();
    assert!(matches!(&job, Job::LaunchPrepared(_, _, _, Err(_))));
    worker.finish_launch_job(job).await;
    worker.pump_agent_opening();
    assert!(result.await.unwrap().unwrap_err().contains("source changed"));
    assert!(images.entered.load(Ordering::Acquire));
    assert!(worker.process.is_none());
    assert_eq!(worker.state.view.control.driver, crate::DebugActor::Human);
    assert!(worker.state.view.control.creator.is_none());
    worker.finish_open(Ok(fixture::status(0)), crate::SessionMode::AttachHalted).unwrap();
    assert_eq!(worker.state.view.control.creator, Some(crate::DebugActor::Human));
    assert!(worker.state.view.control.can_end(&crate::DebugActor::Human).is_ok());
}

#[tokio::test]
async fn verified_multi_image_open_uses_frozen_images_and_image_qualified_staged_breakpoints() {
    let (mut worker, mut setup, images) = prepared(false, false).await;
    setup.session.breakpoints =
        serde_json::from_value(json!([{"id":"main","source":"main.c","line":42,"targets":[
        {"coreRole":"control","imageId":"app"},{"coreRole":"worker","imageId":"app"}]}]))
        .unwrap();
    let (connection, mut peer) = transport(None).await;
    worker.test_client = Some(connection.client.clone());
    worker.open(setup, crate::SessionMode::Start).await.unwrap();
    assert!(!images.entered.load(Ordering::Acquire) || worker.process.is_none());
    let job = worker.tasks.join_next().await.unwrap().unwrap();
    worker.finish_launch_job(job).await;
    let request = peer.request().await;
    assert_eq!(request["op"], "session.open");
    let config = &request["args"]["config"];
    let config = if config.is_null() {
        &request["args"]
    } else {
        config
    };
    let cores = config["cores"]
        .as_array()
        .expect("session.open core payload");
    assert_eq!(cores.len(), 2);
    for (core, role) in cores.iter().zip(["control", "worker"]) {
        assert_eq!(core["images"].as_array().unwrap().len(), 2);
        assert!(
            core["images"][0]["elf"]
                .as_str()
                .unwrap()
                .contains("frozen-")
        );
        assert_eq!(core["breakpoints"][0]["image_id"], "app");
        assert_eq!(
            core["breakpoints"][0]["location"],
            format!(
                "{}:42",
                images
                    .root
                    .join("staged")
                    .join(role)
                    .join("main.c")
                    .display()
            )
        );
    }
    assert!(worker.state.setup.launch_artifacts.is_some());
    worker.close().await;
    assert!(worker.state.setup.launch_artifacts.is_none());
    connection.close().await;
}
