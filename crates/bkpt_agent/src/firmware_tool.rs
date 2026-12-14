// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs reviewed `bkpt-fw` commands for Zed's own agent loop. The firmware
//! tooling stays a separate process; only its JSON results cross into Studio.
use agent::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};
use agent_client_protocol::v2::schema as acp;
use bkpt_firmware_client::command::{self, BUILD_TIMEOUT, Effect, QUERY_TIMEOUT};
use bkpt_host::firmware;
use futures::FutureExt as _;
use gpui::{App, AppContext as _, SharedString, Task, WeakEntity};
use project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Run one command of the installed BKPT firmware tool and return its JSON
/// result. Use it to discover hardware capabilities in the installed knowledge
/// packs, allocate peripheral resources for a set of requirements, assemble a
/// firmware project from reviewed components. Read the
/// bkpt-firmware skill first: it gives the command sequence and explains the
/// responses. `arguments` is the argument list that follows `bkpt-fw`, for
/// example ["routes"] or ["architecture","discover","--catalog","ROUTE",
/// "--target","BOARD","--section","capability_summaries","--limit","20"].
/// Catalog and tool locations are configured by Studio: path options such as
/// --config or --db are refused, and file arguments must be relative paths
/// inside the project folder. `--catalog` takes an installed route name from
/// `routes`, never a file. Saving a solution, assembling a project and
/// building ask the engineer first. This tool cannot flash, reset or debug.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FirmwareInput {
    /// The arguments after `bkpt-fw`, one list item per argument.
    pub arguments: Vec<String>,
}

pub(crate) struct FirmwareTool {
    pub project: WeakEntity<Project>,
}

/// Stops the subprocess when the agent turn that started it goes away.
struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn project_root(project: &WeakEntity<Project>, cx: &App) -> Result<PathBuf, String> {
    let project = project
        .upgrade()
        .ok_or("The project for this conversation is closed")?;
    project
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .ok_or_else(|| "Open a project folder before running firmware commands".into())
}

impl AgentTool for FirmwareTool {
    type Input = FirmwareInput;
    type Output = String;
    const NAME: &'static str = "bkpt_firmware";
    fn kind() -> acp::ToolKind {
        acp::ToolKind::Execute
    }
    fn allow_in_restricted_mode() -> bool {
        false
    }
    fn initial_title(
        &self,
        input: Result<Self::Input, serde_json::Value>,
        _: &mut App,
    ) -> SharedString {
        match input {
            Ok(input) => {
                let words: Vec<&str> = input
                    .arguments
                    .iter()
                    .take_while(|argument| !argument.starts_with("--"))
                    .map(String::as_str)
                    .collect();
                format!("bkpt-fw {}", words.join(" ")).into()
            }
            Err(_) => "Run a BKPT firmware command".into(),
        }
    }
    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let input = input.recv().await.map_err(|error| error.to_string())?;
            if input.arguments.first().is_some_and(|word| word == "bench") {
                return Err("Use the bkpt_bench tool for bench instruments: it shares the Instruments panel's session, watches and test points.".into());
            }
            let reviewed =
                command::review(&input.arguments).map_err(|error| format!("{error:#}"))?;
            let root = cx.update(|cx| project_root(&self.project, cx))?;
            let effect = reviewed.effect();
            // A tool the engineer denied in settings stays denied for reads too.
            let context = ToolPermissionContext::new(Self::NAME, input.arguments.clone());
            cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            if effect != Effect::Read && cx.update(|cx| crate::asks_first(&context, cx)) {
                let question = match effect {
                    Effect::WritesFile => format!(
                        "Save the solved resource plan inside {}?",
                        root.display()
                    ),
                    Effect::RunsBuild => format!(
                        "Run `bkpt-fw {}` in {}? This runs the project's CMake build scripts, which can start other programs and write anywhere your account can.",
                        input.arguments.join(" "),
                        root.display()
                    ),
                    Effect::WritesProject | Effect::Read => format!(
                        "Run `bkpt-fw {}` and write firmware project files inside {}?",
                        input.arguments.join(" "),
                        root.display()
                    ),
                };
                let decision = cx.update(|cx| {
                    event_stream.prompt_for_decision(
                        Some(question),
                        None,
                        crate::writer_choices(),
                        cx,
                    )
                });
                if decision.await.map_err(|error| error.to_string())?.0.as_ref() != "allow" {
                    return Err("The engineer declined this firmware command".into());
                }
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            }
            let timeout = if matches!(effect, Effect::WritesProject | Effect::RunsBuild) {
                BUILD_TIMEOUT
            } else {
                QUERY_TIMEOUT
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop_with_turn = CancelOnDrop(cancelled.clone());
            let mut work = cx
                .background_spawn(async move {
                    let settings = firmware::load_settings(&firmware::settings_path())?;
                    let data_directory = firmware::data_directory();
                    let mut firmware =
                        firmware::resolve(&settings, Some(&root), &data_directory, &cancelled)?;
                    // Build tools are started to compare versions only once a
                    // command that configures or builds has passed its checks.
                    let probes = firmware::probes_build_tools(effect);
                    if probes {
                        firmware
                            .tool
                            .preflight(&reviewed, &root)
                            .map_err(|error| format!("{error:#}"))?;
                        firmware = firmware::resolve_for_build(
                            &settings,
                            Some(&root),
                            &data_directory,
                            &cancelled,
                        )?;
                    }
                    firmware
                        .tool
                        .run(&reviewed, &root, timeout, &cancelled)
                        .map(|output| output.value.to_string())
                        .map_err(|error| {
                            if !probes || cancelled.load(Ordering::Relaxed) {
                                return format!("{error:#}");
                            }
                            format!(
                                "{error:#}\n\n{}",
                                firmware::cmake_note(&firmware.build_tools)
                            )
                        })
                })
                .fuse();
            futures::select! {
                result = work => result,
                _ = event_stream.cancelled_by_user().fuse() => {
                    // Stop pressed: end the subprocess now and report only once
                    // it is gone, so nothing keeps writing after the turn ends.
                    drop(stop_with_turn);
                    work.await
                }
            }
        })
    }
}
