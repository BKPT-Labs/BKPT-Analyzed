// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::SessionMode;

impl Worker {
    pub(super) async fn open(
        &mut self,
        setup: Setup,
        mode: SessionMode,
    ) -> std::result::Result<(), String> {
        if self.state.model.connection().is_some() || self.state.view.busy.is_some() {
            return Err("Disconnect or wait before starting another session".into());
        }
        if self.state.view.phase == Phase::Failed { self.recover_failed_connection().await?; }
        if let Some(artifacts) = setup.launch_artifacts.clone() {
            self.launch_setup = Some(std::sync::Arc::new(setup.clone()));
            self.launch_pending = true;
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.launch_cancel = Some(cancel.clone());
            self.state.view.busy = Some("Verifying built images and source files".into());
            self.tasks.spawn_blocking(move || {
                let result = artifacts.source().verify(&cancel)
                    .and_then(|()| setup.open_config(mode)).map(Box::new);
                Job::LaunchPrepared(Box::new(setup), mode, cancel, result)
            });
            return Ok(());
        }
        let args = setup.open_config(mode)?;
        self.launch_setup = Some(std::sync::Arc::new(setup.clone()));
        self.launch_pending = true;
        let result = self.open_ready(setup, mode, args).await;
        if result.is_err() { self.launch_setup = None; self.launch_pending = false; }
        result
    }

    pub(super) async fn finish_launch_job(&mut self, job: Job) {
        let Job::LaunchPrepared(setup, mode, cancel, result) = job else {
            self.finish(job);
            return;
        };
        if !self.launch_cancel.as_ref().is_some_and(|current| std::sync::Arc::ptr_eq(current, &cancel)) {
            return;
        }
        self.launch_cancel = None;
        self.state.view.busy = None;
        let result = if cancel.load(std::sync::atomic::Ordering::Acquire) || *self.stop.borrow() {
            Err("Build verification cancelled".into())
        } else {
            match result {
                Ok(args) => self.open_ready(*setup, mode, *args).await,
                Err(error) => Err(format!("Build cannot be used: {error}. Build for debug again.")),
            }
        };
        if let Err(error) = result {
            self.launch_setup = None;
            self.launch_pending = false;
            self.state.view.busy = None;
            self.state.view.completed_actions = self.state.view.completed_actions.saturating_add(1);
            self.state.view.record_error(error);
        }
    }

    async fn open_ready(&mut self, setup: Setup, mode: SessionMode, args: p::DebugConfig) -> std::result::Result<(), String> {
        // Recording is chosen for this connection; it must not rewrite saved defaults.
        let setup = self.agent_opening.as_ref().map(|request| request.launch.as_ref().unwrap_or(&request.setup).clone()).unwrap_or(setup);
        let probe = if setup.uses_simulator() { None } else {
            Some(crate::flash::reserve_streaming_probe(&setup.local.hardware.probe_kind, &setup.local.hardware.serial, crate::flash::ProbeClient::Debug)?)
        };
        let client = self.prepare(setup).await?;
        crate::capabilities::require_open(client.capabilities(), &args)?;
        if let Some(request) = &self.agent_opening {
            if request.reply.is_closed() || !request.available || request.fence.revocation != self.revocations.borrow().generation {
                return Err("Debug launch cancelled before opening the target".into());
            }
        }
        self.debug_probe = probe;
        self.state.view.phase = Phase::Opening;
        self.state.view.busy = Some(
            match mode {
                SessionMode::Start => "Starting configured cores",
                SessionMode::Attach => "Attaching to configured cores",
                SessionMode::AttachHalted => "Attaching and halting configured cores",
            }
            .into(),
        );
        self.tasks.spawn(async move {
            Job::Opened(
                client
                    .call::<op::SessionOpen>(
                        args,
                        CallOptions {
                            timeout_ms: Some(60_000),
                            ..Default::default()
                        },
                    )
                    .await,
                mode,
            )
        });
        Ok(())
    }
    pub(super) fn finish_open(
        &mut self,
        result: Result<Reply<r::SessionStatus>>,
        mode: SessionMode,
    ) -> std::result::Result<(), String> {
        self.launch_pending = false;
        let result = match result.map_err(|error| crate::toolkit::open_error(error, &self.state.setup)) {
            Ok(result) => result, Err(error) => { self.launch_setup = None; return Err(error); }
        };
        let installed = result.result.breakpoints.clone();
        let effects = self.state.status(result)?;
        if self.state.model.connection().is_none() {
            return Err("Session ended while the connection was being established".into());
        }
        // End preserves the last capture for inspection. Only an accepted new
        // session clears both function totals and the source gutter's line hits.
        // RefreshStatus also calls State::status, so this belongs to Open alone.
        self.state.view.pc_profiles.clear();
        self.state.prune_capture_health();
        if self.state.view.control.creator.is_none() {
            let creator = self.agent_opening.as_ref().map(|request| crate::DebugActor::Agent(request.conversation.clone()))
                .unwrap_or(crate::DebugActor::Human);
            self.state.view.control.establish(creator);
        }
        if let Some(request) = &self.agent_opening {
                self.state.view.control.creator_available = request.available;
                if request.reply.is_closed() || !request.available || request.fence.revocation != self.revocations.borrow().generation {
                    self.state.view.control.revoke(self.revocations.borrow().generation, "Agent attach was interrupted; human has control");
                    self.state.view.control.phase = crate::HandoffPhase::Ready;
                }
        }
        // The old teardown report is not a warning about this new connection.
        self.state.view.cleanup = None;
        self.adopt_saved_breakpoints(installed, None);
        self.effects(effects);
        // Toolkit prepares symbols/breakpoints at a halt. Attach then continues via
        // the same capability-gated, per-core outcome handling as Continue All.
        if mode == SessionMode::Attach {
            self.start_group(self.client()?, crate::GroupAction::Continue)?;
        }
        Ok(())
    }

    pub(super) fn event(&mut self, event: bkpt_client::Event) -> std::result::Result<Vec<m::Effect>, String> {
        let joined = match &event.body {
            bkpt_client::EventBody::Joined(own) => Some((own.core.core_id.clone(), own.breakpoints.clone())),
            _ => None,
        };
        let is_new = self.state.model.connection().is_some_and(|connection| event.sequence > connection.sequence());
        let effects = self.state.event(event)?;
        // Toolkit sets the saved breakpoints of a CPU that was off at the open when it starts.
        if let Some((endpoint, rows)) = joined.filter(|_| is_new) {
            self.adopt_saved_breakpoints([(endpoint.clone(), rows)].into(), Some(&endpoint));
        }
        Ok(effects)
    }

    /// With `joined`, only the breakpoints of this CPU, which has come after the open.
    fn adopt_saved_breakpoints(&mut self, installed: BTreeMap<String, Vec<r::PresetBreakpoint>>, joined: Option<&str>) {
        use crate::{SavedBreakpointResult, SourceBreakpointBinding, SourceContext};
        let is_other = |endpoint: &str| joined.is_some_and(|joined| joined != endpoint);
        self.state.view.saved_breakpoints.retain(|row| is_other(&row.context.endpoint));
        let Some(connection) = self.state.model.connection() else {
            return;
        };
        // Match order AND request identity. Identical source locations can belong
        // to different images; neither a line nor a debugger number proves ownership.
        for core in &self.state.setup.session.cores {
            let mut index = 0;
            for saved in &self.state.setup.session.breakpoints {
                for target in saved.targets.iter().filter(|t| t.core_role == core.role) {
                    let Some(context) =
                        SourceContext::capture(connection, &core.role, &target.image_id.0)
                    else {
                        continue;
                    };
                    if is_other(&context.endpoint) {
                        continue;
                    }
                    let requested = m::SourceLocation {
                        path: self
                            .state
                            .setup
                            .path(&saved.source)
                            .to_string_lossy()
                            .into_owned(),
                        line: saved.line,
                    };
                    let location = self.state.setup.breakpoint_path(target, &saved.source)
                        .map(|path| format!("{}:{}", path.display(), requested.line));
                    let is_it = |r: &&r::PresetBreakpoint| {
                        location.as_ref().is_ok_and(|location| &r.location == location) && r.image_id.as_deref() == Some(&context.image)
                    };
                    let rows = installed.get(&context.endpoint);
                    // Somebody can have changed the list while the CPU was off.
                    let row = match joined {
                        Some(_) => rows.and_then(|rows| rows.iter().find(is_it)),
                        None => rows.and_then(|rows| rows.get(index)).filter(is_it),
                    };
                    index += 1;
                    let point = row
                        .and_then(|r| r.breakpoint.as_ref())
                        .filter(|p| !p.number.is_empty())
                        .map(|p| {
                            let mut point = reads::breakpoint(p);
                            point.image_id = Some(context.image.clone());
                            if point.source.is_none() {
                                point.source = Some(requested.clone());
                            }
                            point
                        });
                    let error = row.and_then(|r| r.error.as_ref()).map(ToString::to_string)
                        .or_else(|| point.is_none().then(|| "Toolkit did not confirm this saved breakpoint; no breakpoint was inferred".into()));
                    if let Some(point) = &point {
                        let state = self
                            .state
                            .view
                            .source_breakpoints
                            .entry(core.role.clone())
                            .or_default();
                        state.context.get_or_insert_with(|| context.clone());
                        state.bindings.insert(
                            point.number.clone(),
                            SourceBreakpointBinding {
                                context: context.clone(),
                                point: point.clone(),
                                source_ticket: None,
                            },
                        );
                        state.points.push(point.clone());
                    }
                    self.state
                        .view
                        .saved_breakpoints
                        .push(SavedBreakpointResult {
                            id: saved.id.clone(),
                            context,
                            requested,
                            point,
                            error,
                        });
                }
            }
        }
    }
}
