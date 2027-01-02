// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use bkpt_build::execution::{CommandSpec, RunControl};
use bkpt_debug_runtime::flash::{FlashPlan, ProbeClient, reserve_streaming_probe};

pub(super) struct Programming {
    pub reload_after_exit: Option<Option<PathBuf>>,
}

const FAILURE_OUTPUT_TAIL_BYTES: usize = 4096;

/// How a flash command ended: `None` on success, else the error and the end
/// of the programmer's output.
pub(crate) type FlashOutcome = Option<(String, String)>;

impl BuildView {
    /// Reveal a blocked Setup check once. Other errors still go to the debugger.
    pub(crate) fn prepare_from_toolbar(
        &mut self,
        root: &Path,
        after: AfterBuild,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if self.start_preparation(root, after, window, cx)? {
            return Ok(());
        }
        let debugger = self.debugger.upgrade().context("Debug workspace closed")?;
        let blocker = self.validation.issues.iter().find(|issue| Some(&issue.message) == self.error.as_ref());
        match blocker.map(|issue| (issue.stage, issue.field.as_str())) {
            Some((Stage::Tools, "cube")) => {
                self.error = None;
                self.vendor_scroll.set_offset(point(px(0.), px(0.)));
                self.open_vendor_tools(cx);
            }
            _ => debugger.update(cx, |view, cx| view.show_build_workflow(cx)),
        }
        Ok(())
    }

    pub(crate) fn prepare_images(
        &mut self,
        root: &Path,
        after: AfterBuild,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(self.start_preparation(root, after, window, cx)?, "{}",
            self.error.as_deref().unwrap_or("Complete Build setup first"));
        Ok(())
    }

    fn start_preparation(
        &mut self,
        root: &Path,
        after: AfterBuild,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool> {
        ensure!(
            !self.busy
                && self
                    .root
                    .as_ref()
                    .is_some_and(|owner| same_setup_path(owner, root)),
            "Open the project and wait for the current command"
        );
        if let AfterBuild::Follow(_, target) = &after {
            if let Some(ready) = self.latest_prepared.as_ref().filter(|offer| {
                !self.outputs_stale && !self.dirty && offer.source().configuration_id() == Some(self.configuration.as_str())
                    && offer.source().images().iter().any(|image| &image.target == target)
            }) {
                cx.emit(PreparedDebug(ready.clone(), Some(after)));
                return Ok(true);
            }
        }
        self.build_images(None, window, cx);
        if !self.busy { return Ok(false); }
        self.review_after_build = Some((self.generation, after));
        Ok(true)
    }

    pub(crate) fn flash(
        &mut self,
        plan: FlashPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<futures::channel::oneshot::Receiver<FlashOutcome>> {
        ensure!(
            !self.busy,
            "Wait for the current build or flash command to finish"
        );
        ensure!(
            self.project.read(cx).is_local()
                && self.owner_available(cx)
                && self
                    .root
                    .as_ref()
                    .is_some_and(|root| same_setup_path(root, &plan.root))
                && self.trusted(cx),
            "Open and trust the selected local project before running its flash command"
        );
        if let Some(build) = &plan.build {
            ensure!(
                self.latest_prepared.as_ref() == Some(build)
                    && !self.dirty
                    && !self.outputs_stale
                    && build.source().configuration_id() == Some(self.configuration.as_str()),
                "Build firmware for the current configuration first."
            );
        }

        let output = Arc::new(Mutex::new(OutputBuffer::new(1024 * 1024)?));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = std::env::current_exe()?;
        self.cancel = cancel.clone();
        self.active_build = Some(cancel.clone());
        self.output = Some(output.clone());
        self.error = None;
        self.busy = true;
        self.begin_operation_terminal("Flash", window, cx);
        let generation = self.generation;
        let (sender, operation) = futures::channel::oneshot::channel();
        let (outcome_sender, outcome) = futures::channel::oneshot::channel();
        if let Err(error) = std::thread::Builder::new()
            .name("bkpt-flash".into())
            .spawn(move || {
                let tail_source = output.clone();
                let result = run_flash(plan, &worker, cancel, output)
                    .map_err(|error| (error, output_tail(&tail_source, FAILURE_OUTPUT_TAIL_BYTES)));
                if sender.send(result).is_err() {
                    log::debug!("Flash output window closed");
                }
            })
        {
            self.active_build = None;
            self.busy = false;
            return Err(error.into());
        }
        self.programming = Some(Programming {
            reload_after_exit: None,
        });
        cx.emit(FlashActivity(Some(self.cancel.clone())));
        cx.spawn_in(window, async move |this, cx| {
            let result = operation.await.unwrap_or_else(|_| {
                Err((anyhow::anyhow!("Flash worker stopped unexpectedly"), String::new()))
            });
            let failure = result
                .err()
                .map(|(error, tail)| (format!("{error:#}"), tail));
            if outcome_sender.send(failure.clone()).is_err() {
                log::debug!("Nobody is waiting for the flash outcome");
            }
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.active_build = None;
                this.busy = false;
                cx.emit(FlashActivity(None));
                this.error = failure.map(|(error, _)| error);
                this.message = this
                    .error
                    .is_none()
                    .then(|| "Flash command finished".into());
                this.finish_build_terminal(cx);
                if let Some(root) = this.programming.take().and_then(|p| p.reload_after_exit) {
                    if this.root == root {
                        this.reload(root, window, cx);
                    } else {
                        this.set_root(root, window, cx);
                    }
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        self.poll_terminal(generation, cx);
        cx.notify();
        Ok(outcome)
    }
}

fn output_tail(output: &Mutex<OutputBuffer>, limit: usize) -> String {
    let output = output.lock().unwrap_or_else(|error| error.into_inner());
    let mut retained = 0;
    let newest = output
        .chunks()
        .iter()
        .rev()
        .take_while(|chunk| {
            let needed = retained < limit;
            retained += chunk.bytes.len();
            needed
        })
        .collect::<Vec<_>>();
    let tail: Vec<u8> = newest
        .into_iter()
        .rev()
        .flat_map(|chunk| chunk.bytes.iter().copied())
        .collect();
    let start = tail.len().saturating_sub(limit);
    String::from_utf8_lossy(tail.get(start..).unwrap_or_default()).into_owned()
}

fn run_flash(
    plan: FlashPlan,
    worker: &Path,
    cancel: Arc<AtomicBool>,
    output: Arc<Mutex<OutputBuffer>>,
) -> Result<()> {
    let probe = reserve_streaming_probe(&plan.kind, &plan.serial, ProbeClient::Flash).map_err(anyhow::Error::msg)?;
    let saved = bkpt_toolkit_client::configuration::load_workspace(&plan.root, None)?;
    let profiles = bkpt_debug_runtime::flash::profiles(&saved).map_err(anyhow::Error::msg)?;
    ensure!(!profiles.is_empty(), "This project has no saved flash command. Open Setup > Tools > Flash commands to add one.");
    ensure!(
        profiles.contains(&plan.profile),
        "Flash settings changed on disk. Reload Setup and review the command again"
    );
    let current = plan
        .profile
        .plan(&saved, plan.build.as_ref())
        .map_err(anyhow::Error::msg)?;
    ensure!(
        current == plan,
        "Firmware or probe settings changed on disk. Reload Setup before flashing"
    );
    plan.verify(&cancel).map_err(anyhow::Error::msg)?;
    let mut environment = bkpt_build::execution::base_environment();
    if let Some(path) = std::env::var_os("PATH") {
        environment.insert("PATH".into(), path.to_string_lossy().into_owned());
    }
    environment.insert("BKPT_ROOT".into(), plan.root.to_string_lossy().into_owned());
    environment.insert("BKPT_PROBE_SERIAL".into(), plan.serial.clone());
    environment.insert("BKPT_PROBE_KIND".into(), plan.kind.clone());
    environment.insert(
        "BKPT_FLASH_IMAGES".into(),
        serde_json::to_string(&plan.images)?,
    );
    if let [image] = plan.images.as_slice() {
        environment.insert("BKPT_ELF".into(), image.path.to_string_lossy().into_owned());
    }
    let spec = CommandSpec {
        executable: plan.program().map_err(anyhow::Error::msg)?,
        arguments: plan.arguments.clone(),
        directory: plan.root.clone(),
        environment,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(bkpt_build::execution::run(
        worker,
        spec,
        RunControl {
            cancelled: cancel,
            output,
            // Interrupting a vendor program mid-write can damage the target image.
            // The programmer owns its timeout; the user can explicitly cancel.
            timeout: Duration::MAX,
        },
    ))?;
    if result.cleanup == bkpt_build::execution::Cleanup::Failed {
        probe.into_iter().for_each(bkpt_debug_runtime::flash::retain_unconfirmed_probe);
        anyhow::bail!(
            "Programmer cleanup could not be confirmed. Check the programmer process before restarting Studio."
        );
    }
    ensure!(
        result.succeeded(),
        "Flash command did not finish successfully: {result:?}"
    );
    Ok(())
}
