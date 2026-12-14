// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[tokio::test]
async fn recorded_admission_is_ordered_and_blocks_every_target_command_until_leave() {
    let mut worker = worker().await;
    let (reply, receiver) = tokio::sync::oneshot::channel();
    worker
        .command(Command::SetRecordedMode(true, reply))
        .await
        .unwrap();
    assert!(
        receiver.await.unwrap().is_err(),
        "An attached target cannot become recorded state"
    );
    assert!(!worker.state.view.recorded_mode);
    worker.state = State::new(worker.state.setup.clone()).unwrap();
    let (reply, receiver) = tokio::sync::oneshot::channel();
    worker
        .command(Command::SetRecordedMode(true, reply))
        .await
        .unwrap();
    receiver.await.unwrap().unwrap();
    assert!(worker.state.view.recorded_mode);
    assert!(
        worker
            .command(Command::Open {
                setup: worker.state.setup.clone(),
                mode: crate::SessionMode::Start
            })
            .await
            .unwrap_err()
            .contains("Recorded")
    );
    assert!(
        worker
            .command(Command::Run("control".into(), RunAction::Continue))
            .await
            .unwrap_err()
            .contains("Recorded")
    );
    assert!(
        worker
            .command(Command::RefreshStatus)
            .await
            .unwrap_err()
            .contains("Recorded")
    );
    worker.command(Command::ClearEvents).await.unwrap();
    worker
        .command(Command::ClosePanel(bkpt_debug_model::PanelId(991)))
        .await
        .unwrap();
    assert!(worker.process.is_none() && worker.tasks.is_empty());
    let (reply, receiver) = tokio::sync::oneshot::channel();
    worker
        .command_at(
            worker.state.view.session_epoch.wrapping_add(1),
            Command::SetRecordedMode(false, reply),
        )
        .await
        .unwrap();
    receiver.await.unwrap().unwrap();
    assert!(!worker.state.view.recorded_mode);
    worker.command(Command::ClearEvents).await.unwrap();
}

#[tokio::test]
async fn admission_refuses_pending_actions_and_abandoned_admission_does_not_lock_runtime() {
    let mut worker = worker().await;
    worker.state = State::new(worker.state.setup.clone()).unwrap();
    worker.state.view.busy = Some("Opening".into());
    let (reply, receiver) = tokio::sync::oneshot::channel();
    worker
        .command(Command::SetRecordedMode(true, reply))
        .await
        .unwrap();
    assert!(receiver.await.unwrap().is_err());
    worker.state.view.busy = None;
    let (reply, receiver) = tokio::sync::oneshot::channel();
    drop(receiver);
    worker
        .command(Command::SetRecordedMode(true, reply))
        .await
        .unwrap();
    assert!(!worker.state.view.recorded_mode);
}
