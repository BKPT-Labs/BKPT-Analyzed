// SPDX-License-Identifier: GPL-3.0-or-later
//! Route each core's Toolkit recorder activity to its capture owner.
use super::*;
use crate::{RecorderEvent, RecorderStatus};

// Opening inspection panels can fill every reply slot during attach. A local
// admission refusal is safe to retry because no command reached Toolkit.
async fn recorder_call<O: op::Operation>(
    client: &Client,
    args: O::Arguments,
    options: CallOptions,
) -> bkpt_client::Result<bkpt_client::Reply<O::Output>>
where
    O::Arguments: Clone,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let result = client.call::<O>(args.clone(), options.clone()).await;
        if !result.as_ref().is_err_and(|error| {
            error.code == "busy" && error.outcome == bkpt_client::Outcome::NotSent
        }) || tokio::time::Instant::now() >= deadline
        {
            return result;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Worker {
    /// This core has not started yet, so nothing in it can be asked or set.
    pub(super) fn waits_to_start(&self, role: &m::config::CoreRole) -> bool {
        self.state.execution.observed.get(role).is_some_and(|status| crate::controls::waits_to_start(status))
    }

    pub(super) async fn pump_deferred_recorder_starts(&mut self) {
        if self.deferred_recorder_starts.is_empty() || self.can_read().is_err() { return; }
        while let Some(role) = self.deferred_recorder_starts.keys()
            .find(|role| !self.waits_to_start(role)).cloned() {
            let Some((epoch, command)) = self.deferred_recorder_starts.remove(&role) else { break };
            if let Err(reason) = self.command_at(epoch, command).await {
                self.state.view.record_error(reason);
            }
        }
    }

    pub(super) async fn recorder_start(
        &mut self,
        role: m::config::CoreRole,
        symbol: String,
        skip_backlog: bool,
        halt_only: bool,
        metadata_checkpoints: bool,
        image_id: Option<String>,
        owner: String,
        sink: std::sync::mpsc::Sender<RecorderEvent>,
    ) -> std::result::Result<(), String> {
        self.can_read()?;
        if self.state.recorders.values().any(|link| link.role == role) {
            return Err(format!("A recorder is already attached to {}", role.0));
        }
        self.state.require_operation(&role, "recorder.start")?;
        let client = self.client()?;
        let mut options = self.scoped(&role)?;
        options.expected_state_revision = None;
        let supports_checkpoints = client
            .capabilities()
            .supports_argument("recorder.start", "metadata_checkpoints");
        let args = p::recorder::Start {
            symbol,
            image_id,
            control_block: None,
            halt_only: halt_only || !supports_checkpoints,
            metadata_checkpoints: metadata_checkpoints && supports_checkpoints,
            poll_ms: 5,
            chunk_bytes: 4096,
            skip_backlog,
            event_interval_ms: 50,
        };
        match recorder_call::<op::RecorderStart>(&client, args, options).await {
            Ok(reply) => {
                let status = crate::state::recorder_status(&reply.result);
                let _ = sink.send(RecorderEvent::Status(status.clone()));
                self.state.recorders.insert(
                    reply.result.activity_id.clone(),
                    crate::state::RecorderLink {
                        role: role.clone(),
                        sink,
                        owner,
                        delivered: 0,
                        stop_retry: None,
                    },
                );
                self.state.view.recorders.insert(role, status);
            }
            Err(error) => {
                let status = RecorderStatus {
                    error: Some(error.to_string()),
                    ..Default::default()
                };
                let _ = sink.send(RecorderEvent::Status(status.clone()));
                let _ = sink.send(RecorderEvent::Ended);
                self.state.view.recorders.insert(role, status);
            }
        }
        self.publish();
        Ok(())
    }

    pub(super) fn next_recorder_stop(&self) -> impl std::future::Future<Output = String> + use<> {
        let next = self.state.recorders.iter()
            .filter_map(|(id, link)| Some((link.stop_retry.as_ref()?.next, id)))
            .min_by_key(|(at, _)| *at)
            .map(|(at, id)| (at, id.clone()));
        async move {
            match next {
                Some((at, id)) => {
                    tokio::time::sleep_until(at).await;
                    id
                }
                None => std::future::pending().await,
            }
        }
    }

    pub(super) async fn finish_recorder_before_close(&mut self) {
        if self.state.recorders.is_empty() {
            return;
        }
        // Disconnect has its own drain budget, even if a view already requested a stop.
        for link in self.state.recorders.values_mut() {
            link.stop_retry = None;
        }
        let drained = async {
            let activities: Vec<_> = self.state.recorders.keys().cloned().collect();
            for activity in activities {
                self.recorder_stop(activity).await?;
            }
            while !self.state.recorders.is_empty() {
                tokio::select! {
                    id = self.next_recorder_stop() => self.recorder_stop(id).await?,
                    event = super::event(&mut self.process) => {
                        self.state.event(event.ok_or("Toolkit recorder event stream closed")?)?;
                    }
                }
            }
            Ok::<_, String>(())
        };
        match tokio::time::timeout(Duration::from_secs(10), drained).await {
            Ok(Ok(())) => (),
            Ok(Err(error)) => self.state.interrupt_recorder(error),
            Err(_) => self
                .state
                .interrupt_recorder("Timed out waiting for the recorder's final bytes".into()),
        }
    }

    pub(super) async fn recorder_stop(
        &mut self,
        activity: String,
    ) -> std::result::Result<(), String> {
        // The link stays attached while the engine stops the drain: what an
        // in-flight read still publishes was acknowledged to the firmware and
        // belongs in the recording.
        let stopped = match self.client() {
            Ok(client) => match client.call::<op::ActivityStop>(
                a::ActivityId {
                    activity_id: activity.clone(),
                },
                CallOptions::default(),
            )
            .await
            {
                Err(error)
                    if error.code == "busy" && error.outcome == bkpt_client::Outcome::NotSent =>
                {
                    if let Some(link) = self.state.recorders.get_mut(&activity) {
                        let now = tokio::time::Instant::now();
                        let retry = link.stop_retry.get_or_insert(crate::state::StopRetry {
                            next: now, deadline: now + Duration::from_secs(10),
                        });
                        if now < retry.deadline {
                            retry.next = now + Duration::from_millis(50);
                        } else {
                            // Toolkit still owns the activity. Keep the link for session close.
                            link.stop_retry = None;
                            let status = self.state.view.recorders.entry(link.role.clone()).or_default();
                            status.error = Some("Toolkit could not accept the recorder stop. Disconnect the debugger to release it.".into());
                            let _ = link.sink.send(RecorderEvent::Status(status.clone()));
                        }
                    }
                    return Ok(());
                }
                result => result.map(|_| ()).map_err(|error| error.to_string()),
            },
            Err(error) => Err(error),
        };
        match stopped {
            // The activity's terminal status event, ordered behind its last bytes on
            // the event stream, ends the link (state.rs): nothing queued is cut off.
            Ok(()) => {
                if let Some(link) = self.state.recorders.get_mut(&activity) {
                    link.stop_retry = None;
                }
            }
            Err(error) => {
                let Some(link) = self.state.recorders.get(&activity) else {
                    return Ok(());
                };
                let status = RecorderStatus {
                    state: "failed".into(),
                    error: Some(format!("The recorder drain did not stop cleanly: {error}")),
                    ..Default::default()
                };
                let _ = link.sink.send(RecorderEvent::Status(status.clone()));
                self.state.view.recorders.insert(link.role.clone(), status);
                self.state.end_recorder_link(&activity);
            }
        }
        self.publish();
        Ok(())
    }
}
