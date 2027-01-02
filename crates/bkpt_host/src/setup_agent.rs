// SPDX-License-Identifier: GPL-3.0-or-later
//! The probe, debug and flash half of the agent's `bkpt_setup`. Each operation
//! goes through the setter and save the Setup view uses for the same choice.

use super::{Hosts, build_view};
use bkpt_debug_runtime::{
    config::Setup,
    flash::{self, FlashProfile},
};
use bkpt_debug_ui::{DebugEvent, DebugWorkspace, FirmwareChoice, PanelKind};
use gpui::*;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(150);
const SETTLE_LIMIT: Duration = Duration::from_secs(120);
const CHANGED_WHILE_CONFIRMING: &str = "Setup changed while this was being confirmed. Nothing was done.";

pub enum AgentSetupRequest {
    Status,
    Probes,
    SelectProbe {
        probe_kind: String,
        serial: Option<String>,
        architecture: Option<String>,
    },
    Scan,
    FollowBuild {
        core_role: String,
        image_id: String,
    },
    FlashCommand(FlashProfile),
    CpuFirmware(FirmwareChoice),
}

/// The resolved values an operation is about to act on, for the tool's
/// permission rules and, when `question` is set, the engineer's confirmation.
pub struct SetupApproval {
    pub values: Vec<String>,
    pub question: Option<String>,
    /// Asks even when the permission settings allow the call without asking.
    pub must_ask: bool,
}

/// Checks the permission rules, asks when required, and checks the rules
/// again after the answer, so a rule changed while the question was open
/// still applies.
pub type ApproveSetup = Box<dyn FnOnce(SetupApproval, &mut App) -> Task<Result<(), String>>>;

struct Owner {
    project: EntityId,
    debugger: WeakEntity<DebugWorkspace>,
    builds: WeakEntity<build_view::BuildView>,
    window: AnyWindowHandle,
    root: PathBuf,
}

fn owner(project: EntityId, root: &Path, cx: &App) -> Result<Owner, String> {
    let hosts = cx.try_global::<Hosts>().ok_or("Open Setup for this project folder first")?;
    let mut owners = hosts.0.values().filter_map(WeakEntity::upgrade).filter(|host| {
        host.read(cx).project.entity_id() == project
            && host
                .read(cx)
                .project_root
                .as_deref()
                .is_some_and(|owner| build_view::same_setup_path(owner, root))
    });
    let host = owners.next().ok_or("Open Setup for this project folder first")?;
    if owners.next().is_some() {
        return Err("Several Studio windows own this project folder; close the extra window".into());
    }
    let host = host.read(cx);
    Ok(Owner {
        project,
        debugger: host.debugger.downgrade(),
        builds: host.builds.downgrade(),
        window: host.window,
        root: root.to_owned(),
    })
}

/// Build's owner guard: a local, trusted project folder selected in Setup.
/// A remote project whose path also exists here never reaches this machine's
/// settings files or probes.
fn local_owner(owner: &Owner, cx: &mut App) -> Result<(), String> {
    owner
        .builds
        .update(cx, |view, cx| view.ensure_agent_owner(&owner.root, cx))
        .map_err(|_| "Studio closed the project".to_owned())?
        .map_err(|error| format!("{error:#}"))
}

/// Whether Setup must reload the settings files before an agent operation, so
/// that a change written to disk reaches the debugger. As with a saved app
/// setting, a change waits while `blocker` (a session, recording, flash or
/// open draft) would be lost to the reload.
fn reload_needed(cached: Option<&Setup>, disk: &Setup, blocker: Option<String>) -> Result<bool, String> {
    if cached.is_some_and(|cached| cached.session == disk.session && cached.local == disk.local) {
        return Ok(false);
    }
    if let Some(blocker) = blocker {
        return Err(format!(
            "The project's debug settings changed on disk. Studio applies them after this finishes: {blocker}. Nothing was reloaded or changed; ask the engineer to finish it, then run this again"
        ));
    }
    Ok(true)
}

/// Waits until no Setup save, discovery or file check is in flight and, with
/// `after`, until a discovery action finished since `after` was read.
async fn settle(
    debugger: &WeakEntity<DebugWorkspace>,
    after: Option<(u64, u64)>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    settle_until(debugger, after, true, cx).await
}

async fn settle_until(
    debugger: &WeakEntity<DebugWorkspace>,
    after: Option<(u64, u64)>,
    require_setup: bool,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let deadline = Instant::now() + SETTLE_LIMIT;
    loop {
        let (settled, pending) = debugger
            .read_with(cx, |view, _| {
                let settled = (view.setup().is_some() || !require_setup)
                    && view.setup_settled()
                    && after.is_none_or(|marker| view.discovery_marker() != marker);
                (settled, view.setup_pending())
            })
            .map_err(|_| "Studio closed the project")?;
        if settled {
            return Ok(());
        }
        if Instant::now() > deadline {
            let pending = if pending.is_empty() { "the requested probe listing or scan".to_owned() } else { pending.join(", ") };
            return Err(format!(
                "Studio did not finish within two minutes; still pending: {pending}. It keeps running in Studio and this call started nothing more. Run bkpt_setup status once it finishes; an operation started meanwhile first waits for it"
            ));
        }
        cx.background_executor().timer(POLL).await;
    }
}

/// Setup's Reload when the settings files differ from what the debugger holds.
/// A reload drops the debugger's prepared build, so a still-current one from
/// Build for debug is handed over again, as Follow build does, unless the
/// engineer had dismissed it.
pub(crate) async fn sync_with_disk(
    debugger: &WeakEntity<DebugWorkspace>,
    builds: &WeakEntity<build_view::BuildView>,
    root: &Path,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    settle_until(debugger, None, false, cx).await?;
    let folder = root.to_owned();
    let disk = cx
        .background_spawn(async move { bkpt_toolkit_client::configuration::load_workspace(&folder, None) })
        .await
        .map_err(|error| format!("Studio cannot read this project's debug settings: {error:#}"))?;
    let (reload, offered) = debugger
        .read_with(cx, |view, cx| {
            reload_needed(view.setup(), &disk, view.reload_blocker(cx))
                .map(|reload| (reload, view.setup().is_none() || view.prepared_build().is_some()))
        })
        .map_err(|_| "Studio closed the project")??;
    if reload {
        debugger
            .update(cx, |_, cx| cx.emit(DebugEvent::ReloadSetup))
            .map_err(|_| "Studio closed the project")?;
        settle(debugger, None, cx).await?;
        if offered && closed(builds.update(cx, |view, cx| view.reoffer_prepared(cx)))? {
            settle(debugger, None, cx).await?;
        }
    }
    Ok(())
}

fn status(debugger: &WeakEntity<DebugWorkspace>, cx: &mut AsyncApp) -> Result<serde_json::Value, String> {
    debugger
        .read_with(cx, |view, _| view.agent_setup_status())
        .map_err(|_| "Studio closed the project".into())
}

fn closed<T>(result: anyhow::Result<T>) -> Result<T, String> {
    result.map_err(|_| "Studio closed the project".to_owned())
}

/// What the engineer was shown a question about.
#[derive(PartialEq)]
struct Shown {
    generation: u64,
    setup: Option<Setup>,
}

fn shown(debugger: &WeakEntity<DebugWorkspace>, cx: &mut AsyncApp) -> Result<Shown, String> {
    closed(debugger.read_with(cx, |view, _| Shown { generation: view.setup_generation(), setup: view.setup().cloned() }))
}

/// Runs the approval, then refuses when the project folder, the loaded Setup
/// or its contents changed while the question was open, so the approval
/// never applies to something the engineer was not shown.
async fn confirm(bound: &Owner, approval: SetupApproval, approve: ApproveSetup, cx: &mut AsyncApp) -> Result<(), String> {
    let before = shown(&bound.debugger, cx)?;
    cx.update(|cx| approve(approval, cx)).await?;
    let same_owner = cx.update(|cx| {
        owner(bound.project, &bound.root, cx).is_ok_and(|current| current.debugger.entity_id() == bound.debugger.entity_id())
    });
    if !same_owner || shown(&bound.debugger, cx)? != before {
        return Err(CHANGED_WHILE_CONFIRMING.into());
    }
    Ok(())
}

/// Confirms a save reached the settings files: an in-memory Setup can hold a
/// change whose write failed.
async fn saved_on_disk(owner: &Owner, cx: &mut AsyncApp) -> Result<Setup, String> {
    let folder = owner.root.clone();
    let disk = cx
        .background_spawn(async move { bkpt_toolkit_client::configuration::load_workspace(&folder, None) })
        .await
        .map_err(|error| format!("Studio cannot read this project's debug settings back: {error:#}"))?;
    let (current, error) = closed(owner.debugger.read_with(cx, |view, _| (view.setup().cloned(), view.snapshot().error.clone())))?;
    if current.is_some_and(|current| current.session == disk.session && current.local == disk.local) {
        return Ok(disk);
    }
    Err(format!(
        "Studio could not save this Setup change: {}",
        error.unwrap_or_else(|| "the settings files differ from what Setup shows".into())
    ))
}

/// Shows the Setup view once an operation was authorized and succeeded.
fn reveal(debugger: &WeakEntity<DebugWorkspace>, operation: &str, cx: &mut AsyncApp) -> Result<(), String> {
    closed(debugger.update(cx, |view, cx| {
        view.agent_updated_views(&[PanelKind::Targets], operation, Some(PanelKind::Targets), cx)
    }))
}

/// Stops the build a cancelled call started, so it does not run on unseen.
struct CancelBuild(Option<Arc<AtomicBool>>);
impl Drop for CancelBuild {
    fn drop(&mut self) {
        if let Some(cancel) = &self.0 {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// Runs one debug or flash setup operation. `approve` sees the resolved probe,
/// image or command before anything changes.
pub fn agent_setup(
    project: EntityId,
    root: &Path,
    request: AgentSetupRequest,
    approve: ApproveSetup,
    cx: &mut App,
) -> Result<Task<Result<String, String>>, String> {
    let owner = owner(project, root, cx)?;
    local_owner(&owner, cx)?;
    Ok(cx.spawn(async move |cx| {
        sync_with_disk(&owner.debugger, &owner.builds, &owner.root, cx).await?;
        let debugger = &owner.debugger;
        let operation = match &request {
            AgentSetupRequest::Status => {
                closed(debugger.update(cx, |view, cx| view.refresh_agent_files(cx)))?.await;
                return Ok(status(debugger, cx)?.to_string());
            }
            AgentSetupRequest::Probes => "setup probes",
            AgentSetupRequest::SelectProbe { .. } => "setup select_probe",
            AgentSetupRequest::Scan => "setup scan",
            AgentSetupRequest::FollowBuild { .. } => "setup follow_build",
            AgentSetupRequest::FlashCommand(_) => "setup flash_command",
            AgentSetupRequest::CpuFirmware(_) => "setup cpu_firmware",
        };
        let reply = match request {
            AgentSetupRequest::Status => status(debugger, cx)?,
            AgentSetupRequest::Probes => {
                confirm(&owner, SetupApproval { values: vec!["probes".into()], question: None, must_ask: false }, approve, cx).await?;
                let (marker, refreshed) = closed(debugger.update(cx, |view, cx| (view.discovery_marker(), view.refresh_probes(cx))))?;
                let note = match refreshed {
                    Ok(()) => {
                        settle(debugger, Some(marker), cx).await?;
                        None
                    }
                    Err(reason) => Some(reason),
                };
                let mut reply = closed(debugger.read_with(cx, |view, _| view.agent_probes()))?;
                reply["refreshed"] = note.is_none().into();
                if let Some(note) = note {
                    reply["note"] = note.into();
                }
                reply
            }
            AgentSetupRequest::SelectProbe { probe_kind, serial, architecture } => {
                select_probe(&owner, probe_kind, serial, architecture, approve, cx).await?
            }
            AgentSetupRequest::Scan => {
                if let Some(reason) = closed(debugger.read_with(cx, |view, _| {
                    view.setup().and_then(|setup| setup.target_scan_unavailable())
                }))? {
                    return Err(reason.into());
                }
                let (_, kind, serial) = closed(debugger.read_with(cx, |view, _| view.selected_target()))?
                    .ok_or("Open the project in Setup first")?;
                if serial.trim().is_empty() {
                    return Err("Select a probe first: run bkpt_setup probes, then select_probe".into());
                }
                let question = format!(
                    "Read the target's CPUs over {kind} probe {serial}? Studio connects to the target without starting a debug session."
                );
                confirm(&owner, SetupApproval { values: vec!["scan".into(), kind, serial], question: Some(question), must_ask: false }, approve, cx).await?;
                let (marker, started) = closed(debugger.update(cx, |view, cx| (view.discovery_marker(), view.target_action("connect", cx))))?;
                started?;
                settle(debugger, Some(marker), cx).await?;
                settle(debugger, None, cx).await?;
                let error = closed(debugger.read_with(cx, |view, _| {
                    (view.discovery_marker().1 != marker.1).then(|| view.snapshot().error.clone()).flatten()
                }))?;
                let mut report = status(debugger, cx)?;
                if let Some(reason) = &error {
                    report["next_debug_operation"] = serde_json::Value::Null;
                    report["next"] = format!("Device Scan failed. Report the error before retrying. {reason}").into();
                }
                serde_json::json!({"scan_error": error, "status": report})
            }
            AgentSetupRequest::FollowBuild { core_role, image_id } => {
                let setup = closed(debugger.read_with(cx, |view, _| view.setup().cloned()))?.ok_or("Open the project in Setup first")?;
                let target = bkpt_debug_model::config::ImageTarget {
                    core_role: core_role.as_str().into(),
                    image_id: image_id.as_str().into(),
                };
                let configured = setup.session.core(&target.core_role)
                    .is_some_and(|core| core.images.iter().any(|image| image.id == target.image_id));
                let prepared = closed(debugger.read_with(cx, |view, _| view.prepared_build().cloned()))?;
                if let Some(build) = &prepared {
                    if build.needs_draft_connection_choice(&setup)
                        || ((setup.has_draft_firmware() || !configured)
                            && !build.source().images().iter().any(|image| image.target == target)) {
                        return Err(format!("Cannot follow {core_role}/{image_id}. {}", build.follow_guidance(&setup)));
                    }
                } else if setup.has_draft_firmware() || !configured {
                    return Err("Run bkpt_setup prepare and use the exact core_role and image_id from prepared_build.".into());
                }
                let question = format!(
                    "Build for debug and make {core_role}/{image_id} follow the build output? Project build scripts can execute programs."
                );
                confirm(&owner, SetupApproval { values: vec!["follow_build".into(), core_role.clone(), image_id.clone()], question: Some(question), must_ask: false }, approve, cx).await?;
                let builds = owner.builds.clone();
                let build = owner
                    .window
                    .update(cx, |_, window, cx| {
                        builds.update(cx, |view, cx| view.agent_follow_build(setup, target.clone(), window, cx))
                    })
                    .map_err(|_| "Studio closed the project".to_owned())?
                    .map_err(|_| "Studio closed the project".to_owned())?
                    .map_err(|error| format!("{error:#}"))?;
                let mut cancel = CancelBuild(closed(owner.builds.read_with(cx, |view, _| view.running_cancel()))?);
                let built = build.await;
                cancel.0 = None;
                built.map_err(|error| format!("{error:#}"))?;
                settle(debugger, None, cx).await?;
                handed_over(&owner, &target, cx)?;
                saved_on_disk(&owner, cx).await?;
                status(debugger, cx)?
            }
            AgentSetupRequest::FlashCommand(profile) => flash_command(&owner, profile, approve, cx).await?,
            AgentSetupRequest::CpuFirmware(choice) => cpu_firmware(&owner, choice, approve, cx).await?,
        };
        reveal(debugger, operation, cx)?;
        Ok(reply.to_string())
    }))
}

/// The follow_build handoff of this build happened: the debugger's next
/// launch is the build just prepared, it has this image, and the image follows
/// it. An image that already followed an earlier build proves nothing alone.
fn handed_over(owner: &Owner, target: &bkpt_debug_model::config::ImageTarget, cx: &mut AsyncApp) -> Result<(), String> {
    let latest = closed(owner.builds.read_with(cx, |view, _| view.latest_prepared().cloned()))?;
    let (current, follows, error) = closed(owner.debugger.read_with(cx, |view, _| {
        (
            view.prepared_build().cloned(),
            view.setup().is_some_and(|setup| follows_build(setup, target)),
            view.snapshot().error.clone(),
        )
    }))?;
    let has_image = latest.as_ref().is_some_and(|build| build.source().images().iter().any(|image| &image.target == target));
    if latest.is_some() && current == latest && has_image && follows {
        return Ok(());
    }
    Err(format!(
        "{}/{} does not follow this build: {}",
        target.core_role.0,
        target.image_id.0,
        error.unwrap_or_else(|| if has_image {
            "Studio did not hand the build to the debugger. Run bkpt_setup status".into()
        } else {
            "the build has no output mapped to this core and image. Check the build configuration's image mappings".into()
        })
    ))
}

fn matches_probe_selection(setup: &Setup, architecture: &str, kind: &str, serial: &str) -> bool {
    let hardware = &setup.local.hardware;
    setup.target_architecture() == architecture && hardware.probe_kind == kind && hardware.serial == serial
}

/// Lists the probes for the target the selection would use, without changing
/// the project, then authorizes the whole selection and saves it once.
async fn select_probe(
    owner: &Owner,
    probe_kind: String,
    serial: Option<String>,
    architecture: Option<String>,
    approve: ApproveSetup,
    cx: &mut AsyncApp,
) -> Result<serde_json::Value, String> {
    let debugger = &owner.debugger;
    let (current, kind_now, _) = closed(debugger.read_with(cx, |view, _| view.selected_target()))?
        .ok_or("Open the project in Setup first")?;
    let choices = closed(debugger.read_with(cx, |view, _| view.target_choices()))?;
    let wanted = bkpt_debug_ui::architecture_for_probe(&choices, &current, &probe_kind, architecture.as_deref())?;
    let switched = wanted != current || probe_kind != kind_now;
    let (marker, refreshed) = closed(debugger.update(cx, |view, cx| {
        (view.discovery_marker(), view.refresh_probes_as(switched.then_some((wanted, probe_kind.as_str())), cx))
    }))?;
    refreshed?;
    let result = async {
        settle(debugger, Some(marker), cx).await?;
        let (attached, complete) = closed(debugger.read_with(cx, |view, _| view.listed_since(&probe_kind, marker)))?;
        let attached: Vec<&str> = attached.iter().map(String::as_str).collect();
        let choice = bkpt_debug_ui::choose_probe(&probe_kind, &attached, serial.as_deref(), complete)?;
        let values = vec!["select_probe".into(), probe_kind.clone(), choice.serial.clone(), wanted.to_owned()];
        let change = if switched {
            let from = if current.is_empty() { "its current target".to_owned() } else { current.to_owned() };
            format!(" This changes the project's target from {from} to {wanted} with {probe_kind}, which clears its CPU selection and target scan.")
        } else {
            String::new()
        };
        let question = format!(
            "Select {probe_kind} probe {} for this project?{change} Flash commands and debug sessions will use it.{}",
            choice.serial,
            if !complete {
                format!(" Studio could not list every attached {probe_kind} probe: confirm this one is connected to the board.")
            } else if choice.engineer_confirms {
                format!(" {} {probe_kind} probes are attached: confirm this one is connected to the board.", attached.len())
            } else {
                String::new()
            },
        );
        confirm(owner, SetupApproval { values, question: Some(question), must_ask: choice.engineer_confirms }, approve, cx).await?;
        closed(debugger.update(cx, |view, cx| view.agent_select_target(wanted, &probe_kind, &choice.serial, cx)))??;
        settle(debugger, None, cx).await?;
        // The previous selection can still match disk after a rejected edit.
        let saved = saved_on_disk(owner, cx).await?;
        if !matches_probe_selection(&saved, wanted, &probe_kind, &choice.serial) {
            return Err(closed(debugger.read_with(cx, |view, _| view.snapshot().error.clone()))?
                .unwrap_or_else(|| "Studio did not save the requested probe. Review Setup and try again.".into()));
        }
        Ok::<_, String>(serde_json::json!({
            "selected": {"architecture": wanted, "probe_kind": probe_kind, "serial": choice.serial},
            "status": status(debugger, cx)?,
        }))
    }
    .await;
    if switched && result.is_err() {
        // The listing gave the engine another target's configuration; it was not selected.
        closed(debugger.update(cx, |view, cx| view.restore_discovery_configuration(cx)))?;
    }
    result
}

async fn cpu_firmware(owner: &Owner, mut choice: FirmwareChoice, approve: ApproveSetup, cx: &mut AsyncApp) -> Result<serde_json::Value, String> {
    let debugger = &owner.debugger;
    choice.elf = owner.root.join(&choice.elf);
    let (cpu, chosen) = closed(debugger.read_with(cx, |view, _| view.check_agent_firmware(&choice)))??;
    if !chosen {
        let file = choice.elf.clone();
        let magic = cx.background_spawn(async move {
            use std::io::Read as _;
            let mut magic = [0; 4];
            std::fs::File::open(&file).and_then(|mut file| file.read_exact(&mut magic)).map(|()| magic)
        }).await.map_err(|error| format!("Studio cannot read {}: {error}", choice.elf.display()))?;
        if magic != *b"\x7fELF" {
            return Err(format!("{} is not an ELF file", choice.elf.display()));
        }
        let mut values = vec!["cpu_firmware".into(), choice.core_id.clone(), choice.elf.display().to_string()];
        values.extend(choice.role.iter().map(|role| role.0.clone()));
        values.extend(choice.image.iter().map(|image| image.0.clone()));
        let question = format!("Debug {cpu} with {}?", choice.elf.display());
        confirm(owner, SetupApproval { values, question: Some(question), must_ask: false }, approve, cx).await?;
        closed(debugger.update(cx, |view, cx| view.agent_choose_firmware(&choice, cx)))??;
        settle(debugger, None, cx).await?;
        saved_on_disk(owner, cx).await?;
        // After a failed save, Setup and its file agree on the old choice.
        if !closed(debugger.read_with(cx, |view, _| view.check_agent_firmware(&choice)))?.is_ok_and(|(_, chosen)| chosen) {
            let error = closed(debugger.read_with(cx, |view, _| view.snapshot().error.clone()))?;
            return Err(format!("Studio did not save this firmware choice: {}", error.unwrap_or_else(|| "settings changed meanwhile".into())));
        }
    }
    Ok(serde_json::json!({"cpu": cpu, "elf": choice.elf, "status": status(debugger, cx)?}))
}

async fn flash_command(owner: &Owner, profile: FlashProfile, approve: ApproveSetup, cx: &mut AsyncApp) -> Result<serde_json::Value, String> {
    let debugger = &owner.debugger;
    // Reject an unresolved image before enumerating probes or asking for
    // confirmation. The save checks again after the asynchronous steps.
    closed(debugger.read_with(cx, |view, _| view.validate_agent_flash_command(&profile)))??;
    let executable = PathBuf::from(&profile.executable);
    if !executable.is_absolute() {
        return Err("Give the programmer's absolute path; verify it exists first".into());
    }
    let exists = cx.background_spawn(async move { executable.is_file() }).await;
    if !exists {
        return Err(format!("No programmer at {}. Find the installed executable and give its absolute path", profile.executable));
    }
    let mut must_ask = false;
    if let Some(probe) = &profile.probe {
        // A fresh listing: a cached one can hide a second probe of the kind.
        let (marker, refreshed) = closed(debugger.update(cx, |view, cx| (view.discovery_marker(), view.refresh_probes(cx))))?;
        let (attached, complete) = match refreshed {
            Ok(()) => {
                settle(debugger, Some(marker), cx).await?;
                closed(debugger.read_with(cx, |view, _| view.listed_since(&probe.kind, marker)))?
            }
            Err(_) => (closed(debugger.read_with(cx, |view, _| view.attached_serials(&probe.kind)))?, false),
        };
        let attached: Vec<&str> = attached.iter().map(String::as_str).collect();
        must_ask = bkpt_debug_ui::choose_probe(&probe.kind, &attached, Some(&probe.serial), complete)?.engineer_confirms;
    }
    let mut values = vec!["flash_command".into(), profile.name.clone(), profile.executable.clone()];
    values.extend(profile.probe.iter().flat_map(|probe| [probe.kind.clone(), probe.serial.clone()]));
    values.extend(profile.arguments.iter().cloned());
    let question = format!(
        "Save flash command '{}': {} {}? bkpt_debug flash runs it without a preview.",
        profile.name,
        profile.executable,
        profile.arguments.join(" ")
    );
    confirm(owner, SetupApproval { values, question: Some(question), must_ask }, approve, cx).await?;
    closed(debugger.update(cx, |view, cx| view.agent_save_flash_command(profile.clone(), cx)))??;
    settle(debugger, None, cx).await?;
    let disk = saved_on_disk(owner, cx).await?;
    if !flash::profiles(&disk).is_ok_and(|profiles| profiles.contains(&profile)) {
        let error = closed(debugger.read_with(cx, |view, _| view.snapshot().error.clone()))?;
        return Err(format!("Studio did not save the flash command: {}", error.unwrap_or_else(|| "settings changed meanwhile".into())));
    }
    Ok(serde_json::json!({"saved": profile.name, "executable": profile.executable, "status": status(debugger, cx)?}))
}

/// The image takes its ELF from Studio's build. Following stores the build's
/// machine path as the local image path, so a local path does not mean a
/// manual choice; choosing a file marks the image manual instead.
fn follows_build(setup: &Setup, target: &bkpt_debug_model::config::ImageTarget) -> bool {
    setup.session.core(&target.core_role).is_some_and(|core| {
        core.images.iter().any(|image| {
            image.id == target.image_id
                && image.extra.get("bkptBuildManaged").and_then(serde_json::Value::as_bool) == Some(true)
                && image.extra.get("bkptManualWithBuild").and_then(serde_json::Value::as_bool) != Some(true)
        })
    })
}

/// Points a refusal that only a prepared build can satisfy at the operation that prepares it.
pub(crate) fn flash_refusal(error: String) -> String {
    if error.starts_with("Build for debug to prepare") {
        format!("{error}. Run bkpt_setup build (or bkpt_setup prepare) before flashing")
    } else {
        error
    }
}

#[cfg(test)]
mod tests {
    use super::{flash_refusal, follows_build, reload_needed};
    use bkpt_debug_runtime::config::Setup;

    #[test]
    fn a_saved_probe_must_match_the_requested_selection() {
        let mut saved = Setup::draft(std::env::temp_dir());
        saved.local.hardware.probe_kind = "jlink".into();
        saved.local.hardware.serial = "123456".into();
        assert!(super::matches_probe_selection(&saved, "cortex-m", "jlink", "123456"));
        assert!(!super::matches_probe_selection(&saved, "cortex-m", "jlink", "654321"));
        assert!(!super::matches_probe_selection(&saved, "cortex-m", "stlink", "123456"));
        assert!(!super::matches_probe_selection(&saved, "riscv", "jlink", "123456"));
    }

    #[test]
    fn settings_written_on_disk_reload_setup_unless_the_engineer_is_editing() {
        let cached = Setup::draft(std::env::temp_dir());
        let mut disk = cached.clone();
        let editing = || Some("the engineer has unsaved target or firmware edits open in Setup".to_owned());
        assert_eq!(reload_needed(Some(&cached), &disk, None), Ok(false));
        assert_eq!(reload_needed(Some(&cached), &disk, editing()), Ok(false), "nothing to reload");
        disk.local.hardware.serial = "123".into();
        assert_eq!(reload_needed(Some(&cached), &disk, None), Ok(true));
        assert!(reload_needed(Some(&cached), &disk, editing()).unwrap_err().contains("unsaved target"));
        let session = reload_needed(Some(&cached), &disk, Some("a debug session is connected".into())).unwrap_err();
        assert!(session.contains("a debug session is connected") && session.contains("Nothing was reloaded"), "{session}");
        assert_eq!(reload_needed(None, &disk, None), Ok(true), "a project Setup has not loaded yet");
        disk = cached.clone();
        disk.local.extra.insert("flashProfiles".into(), serde_json::json!([]));
        assert_eq!(reload_needed(Some(&cached), &disk, None), Ok(true), "a flash command written by hand");
    }

    #[test]
    fn an_image_follows_the_build_until_a_manual_choice() {
        let mut setup = Setup::draft(std::env::temp_dir());
        let target = bkpt_debug_model::config::ImageTarget { core_role: "application".into(), image_id: "app".into() };
        assert!(!follows_build(&setup, &target));
        setup.session.cores[0].images[0].extra.insert("bkptBuildManaged".into(), true.into());
        assert!(follows_build(&setup, &target));
        setup.local.cores.entry("application".into()).or_default().image_paths.insert("app".into(), "D:/build/app.elf".into());
        assert!(follows_build(&setup, &target), "following stores the build's machine path locally");
        setup.local.cores.clear();
        setup.session.cores[0].images[0].extra.insert("bkptManualWithBuild".into(), true.into());
        assert!(!follows_build(&setup, &target));
    }

    #[derive(Debug)]
    struct Prepared {
        root: std::path::PathBuf,
        images: Vec<bkpt_debug_runtime::launch::LaunchImage>,
    }

    impl bkpt_debug_runtime::launch::ImageSet for Prepared {
        fn root(&self) -> &std::path::Path { &self.root }
        fn label(&self) -> &str { "Debug" }
        fn configuration_id(&self) -> Option<&str> { Some("debug") }
        fn images(&self) -> &[bkpt_debug_runtime::launch::LaunchImage] { &self.images }
        fn verify(&self, _: &std::sync::atomic::AtomicBool) -> Result<(), String> { Ok(()) }
        fn editor_path(&self, _: &std::path::Path) -> Option<std::path::PathBuf> { None }
        fn compiled_path(&self, _: &bkpt_debug_model::config::ImageTarget, _: &std::path::Path) -> Result<Option<std::path::PathBuf>, String> { Ok(None) }
    }

    /// The agent run on the G564 demo: hand-written settings, prepare, then
    /// follow_build, status and flash, each starting with the disk comparison.
    #[test]
    fn prepare_then_follow_build_on_the_demo_settings_follows_without_a_reload() -> anyhow::Result<()> {
        use bkpt_debug_runtime::{flash::FlashProfile, launch::{LaunchArtifacts, LaunchImage}};
        use bkpt_toolkit_client::configuration::{load_workspace, save_setup};
        let folder = tempfile::tempdir()?;
        let root = folder.path().join("Nucleo_G564RE_AgentDemo");
        let output = root.join("firmware/build/studio");
        std::fs::create_dir_all(&output)?;
        std::fs::create_dir_all(root.join(".bkpt"))?;
        let elf = output.join("TankGuard.elf");
        std::fs::write(&elf, b"ELF")?;
        let mut fixture: serde_json::Value = serde_json::from_str(include_str!("setup_agent_fixture.json"))?;
        fixture["debug"]["sessionLocal"]["cores"]["core-1"]["imagePaths"]["app"] = elf.display().to_string().into();
        fixture["build"]["local"]["buildDirectories"]["debug"]["firmware"] = output.display().to_string().into();
        std::fs::write(root.join(".bkpt/bkpt.json"), serde_json::to_vec_pretty(&fixture)?)?;
        let target = bkpt_debug_model::config::ImageTarget { core_role: "core-1".into(), image_id: "app".into() };

        let loaded = load_workspace(&root, None)?;
        assert!(follows_build(&loaded, &target), "the run left core-1/app following the build");
        // A debugger save followed by the next operation's disk check must not
        // see a difference, or every operation reloads and drops the prepared build.
        let saved = save_setup(loaded).map_err(anyhow::Error::msg)?;
        let reread = load_workspace(&root, None)?;
        assert_eq!(reload_needed(Some(&saved), &reread, None), Ok(false));

        // prepare reports the build output with the verbatim prefix Windows canonical paths carry.
        let built = elf.canonicalize()?;
        let prepared = LaunchArtifacts::new(std::sync::Arc::new(Prepared {
            root: root.clone(),
            images: vec![LaunchImage {
                target: target.clone(), path: built.clone(), source_path: built.clone(),
                core_label: "Cortex M33".into(), image_label: "TankGuard".into(), security: None,
            }],
        })).map_err(anyhow::Error::msg)?;
        let followed = prepared.follow_image(&reread, &target).map_err(anyhow::Error::msg)?;
        assert!(
            followed.local.cores.get(&target.core_role).is_some_and(|binding| binding.image_paths.contains_key(&target.image_id)),
            "following stores the build's machine path locally"
        );
        assert!(follows_build(&followed, &target), "follow_build reported this as not following");
        let saved = save_setup(followed).map_err(anyhow::Error::msg)?;
        let reread = load_workspace(&root, None)?;
        assert_eq!(reload_needed(Some(&saved), &reread, None), Ok(false));
        assert!(follows_build(&reread, &target));

        let serial = reread.local.hardware.serial.clone();
        let profile = FlashProfile {
            name: "application".into(),
            executable: "programmer".into(),
            arguments: vec!["${image:core-1/app}".into(), "${probeSerial}".into()],
            probe: None,
        };
        assert!(flash_refusal(profile.plan(&reread, None).unwrap_err()).contains("bkpt_setup prepare"));
        let plan = profile.plan(&reread, Some(&prepared)).map_err(anyhow::Error::msg)?;
        assert_eq!(plan.images.len(), 1);
        assert_eq!(plan.arguments[1], serial);
        assert_eq!(std::path::PathBuf::from(&plan.arguments[0]), plan.images[0].path);
        Ok(())
    }

    #[test]
    fn a_flash_that_needs_a_prepared_build_names_the_prepare_operation() {
        assert!(flash_refusal("Build for debug to prepare application/app".into()).contains("bkpt_setup prepare"));
        assert_eq!(flash_refusal("Select a probe".into()), "Select a probe");
    }

    /// Settings changed on disk while Studio flashes: the agent's status or
    /// flash must not reload Setup underneath it.
    #[cfg(feature = "automation")]
    #[gpui::test]
    async fn a_disk_change_is_not_reloaded_under_a_running_flash(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        std::fs::create_dir_all(root.join(".bkpt")).unwrap();
        let fixture: serde_json::Value = serde_json::from_str(include_str!("setup_agent_fixture.json")).unwrap();
        std::fs::write(root.join(".bkpt/bkpt.json"), serde_json::to_vec_pretty(&fixture).unwrap()).unwrap();
        let debugger = cx.new(|_| bkpt_debug_ui::DebugWorkspace::new());
        let reloads = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let reloads = reloads.clone();
            cx.subscribe(&debugger, move |_, event: &bkpt_debug_ui::DebugEvent, _| {
                if matches!(event, bkpt_debug_ui::DebugEvent::ReloadSetup) {
                    reloads.set(reloads.get() + 1);
                }
            })
            .detach();
        });
        let flash = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        debugger.update(cx, |view, cx| view.set_flash_cancel(Some(flash), cx));
        let weak = debugger.downgrade();
        let result = cx
            .spawn(|mut cx| async move { super::sync_with_disk(&weak, &gpui::WeakEntity::new_invalid(), &root, &mut cx).await })
            .await;
        let refusal = result.unwrap_err();
        assert!(refusal.contains("a flash command is running") && refusal.contains("Nothing was reloaded"), "{refusal}");
        assert_eq!(reloads.get(), 0);
        debugger.read_with(cx, |view, _| assert!(view.setup().is_none(), "nothing was loaded in its place"));
    }

    #[cfg(windows)]
    #[test]
    fn a_project_folder_matches_its_own_other_spellings() {
        use crate::build_view::same_setup_path;
        use std::path::Path;
        let folder = Path::new(r"D:\Projects\Demo");
        assert!(same_setup_path(folder, Path::new(r"d:\projects\DEMO")));
        assert!(same_setup_path(folder, Path::new(r"\\?\D:\Projects\Demo")));
        assert!(!same_setup_path(folder, Path::new(r"D:\Projects\Other")));
    }
}
