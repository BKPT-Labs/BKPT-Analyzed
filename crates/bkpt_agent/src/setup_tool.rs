// SPDX-License-Identifier: GPL-3.0-or-later

use agent::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};
use agent_client_protocol::v2::schema as acp;
use futures::FutureExt as _;
use gpui::{App, EntityId, SharedString, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Status,
    Configure,
    Build,
    Prepare,
    Probes,
    SelectProbe,
    Scan,
    FollowBuild,
    FlashCommand,
    CpuFirmware,
}

/// A vendor command line programmer that `bkpt_debug` flash runs.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlashCommandInput {
    /// Unique name; saving an existing name replaces that command.
    name: String,
    /// Absolute path of the installed programmer, verified to exist.
    executable: String,
    /// In execution order. Placeholders, also inside an argument (sn=${probeSerial}): ${image:CORE/IMAGE} and ${probeSerial}.
    #[serde(default)]
    arguments: Vec<String>,
    /// Optional probe for this command only; give both or neither. Omit to use select_probe's probe.
    probe_kind: Option<String>,
    probe_serial: Option<String>,
}

/// Start with status. Inspect existing tasks, SDK instructions and cmakeChoices.
/// A command task or manual ELF does not require a Studio build project.
/// For managed builds use configure then build with the same output directories.
/// A successful managed build supplies the mapped images to Debug and Flash.
/// Check debug_setup.firmware for each image's source and effective ELF path.
/// Preserve file overrides. Use follow_build only to explicitly restore a build output.
/// prepare is an optional explicit build for debug or flash.
/// probes lists attached probes without touching a target. Use select_probe with probe_kind
/// and a serial when several probes match. Ask the engineer if the serial is ambiguous.
/// For full setup, follow debug_setup.next_debug_operation after the build and
/// status.next_debug_operation after select_probe. Run scan when indicated.
/// A target with several CPUs needs cpu_firmware once for each CPU that the project builds
/// firmware for. debug_setup.cpus lists them, also those that did not answer the scan.
/// Use flash_command to save a programmer command. Finish by checking status
/// for ready_to_debug and ready_to_flash separately. Setup stops before execution.
/// Read the bkpt-setup and bkpt-import skills. Use Setup for probe, debug and flash settings.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupInput {
    operation: Operation,
    project_folder: PathBuf,
    /// Required by configure, build and prepare.
    #[serde(default)]
    configuration: String,
    /// configure, build and prepare: each unit's absolute output directory.
    #[serde(default)]
    output_directories: BTreeMap<String, String>,
    /// select_probe: a probe_kind from probes.
    probe_kind: Option<String>,
    /// select_probe: required when several probes of the kind are attached.
    serial: Option<String>,
    /// select_probe: only to change the project's architecture.
    architecture: Option<String>,
    /// follow_build: use the exact core_role and image_id from prepared_build.
    /// Never substitute a draft debug row or infer either ID from the CPU name.
    /// cpu_firmware: only when several cores wait for a CPU with the same file.
    core_role: Option<String>,
    /// cpu_firmware: only when that CPU already has several images.
    image_id: Option<String>,
    /// cpu_firmware: the exact core_id from debug_setup.cpus.
    core_id: Option<String>,
    /// cpu_firmware: the ELF that this CPU runs, relative to project_folder or absolute.
    /// The project's build files or documentation must tie it to this CPU.
    elf: Option<PathBuf>,
    /// flash_command: the command to add or replace.
    flash_command: Option<FlashCommandInput>,
}

impl Operation {
    /// The name the tool's input uses, which permission rules match.
    fn name(self) -> &'static str {
        match self {
            Operation::Status => "status",
            Operation::Configure => "configure",
            Operation::Build => "build",
            Operation::Prepare => "prepare",
            Operation::Probes => "probes",
            Operation::SelectProbe => "select_probe",
            Operation::Scan => "scan",
            Operation::FollowBuild => "follow_build",
            Operation::FlashCommand => "flash_command",
            Operation::CpuFirmware => "cpu_firmware",
        }
    }
}

fn bounded(value: &Option<String>, limit: usize) -> bool {
    value.as_ref().is_none_or(|value| !value.trim().is_empty() && value.len() <= limit)
}

impl SetupInput {
    fn validate(&self) -> Result<(), String> {
        let operation = self.operation;
        let uses = |field: bool, allowed: &[Operation]| !field || allowed.contains(&operation);
        let checks = [
            (uses(!self.configuration.is_empty(), &[Operation::Status, Operation::Configure, Operation::Build, Operation::Prepare]), "configuration"),
            (uses(!self.output_directories.is_empty(), &[Operation::Status, Operation::Configure, Operation::Build, Operation::Prepare]), "output_directories"),
            (uses(self.probe_kind.is_some() || self.serial.is_some() || self.architecture.is_some(), &[Operation::SelectProbe]), "probe_kind, serial and architecture"),
            (uses(self.core_role.is_some() || self.image_id.is_some(), &[Operation::FollowBuild, Operation::CpuFirmware]), "core_role and image_id"),
            (uses(self.core_id.is_some() || self.elf.is_some(), &[Operation::CpuFirmware]), "core_id and elf"),
            (uses(self.flash_command.is_some(), &[Operation::FlashCommand]), "flash_command"),
        ];
        if let Some((_, fields)) = checks.iter().find(|(allowed, _)| !allowed) {
            return Err(format!("{fields} do not apply to {operation:?}"));
        }
        match operation {
            Operation::Configure | Operation::Build | Operation::Prepare
                if self.configuration.trim().is_empty() || self.configuration.len() > 256 =>
            {
                Err("configure, build and prepare require the configuration".into())
            }
            Operation::SelectProbe => {
                if self.probe_kind.is_none() || !bounded(&self.probe_kind, 64) {
                    return Err("select_probe requires probe_kind from probes".into());
                }
                if !bounded(&self.serial, 256) || !bounded(&self.architecture, 64) {
                    return Err("serial and architecture must not be empty".into());
                }
                Ok(())
            }
            Operation::FollowBuild => {
                if self.core_role.is_none() || self.image_id.is_none() || !bounded(&self.core_role, 128) || !bounded(&self.image_id, 128) {
                    return Err("follow_build requires core_role and image_id from status".into());
                }
                Ok(())
            }
            Operation::CpuFirmware => {
                if self.core_id.is_none() || !bounded(&self.core_id, 128) || !bounded(&self.image_id, 128) || !bounded(&self.core_role, 128)
                    || self.elf.as_ref().is_none_or(|elf| elf.as_os_str().is_empty())
                {
                    return Err("cpu_firmware requires core_id from debug_setup.cpus and elf".into());
                }
                Ok(())
            }
            Operation::FlashCommand => {
                let command = self.flash_command.as_ref().ok_or("flash_command requires flash_command")?;
                if command.name.trim().is_empty() || command.name.len() > 128 {
                    return Err("The flash command needs a name of 1..128 bytes".into());
                }
                if command.executable.trim().is_empty() || command.executable.len() > 4096 {
                    return Err("The flash command needs the programmer's absolute path".into());
                }
                if command.arguments.len() > 4096 || command.arguments.iter().any(|argument| argument.len() > 32768) {
                    return Err("Too many or too long flash command arguments".into());
                }
                if command.probe_kind.is_some() != command.probe_serial.is_some()
                    || !bounded(&command.probe_kind, 64)
                    || !bounded(&command.probe_serial, 256)
                {
                    return Err("Give both probe_kind and probe_serial, or neither to use select_probe's probe".into());
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn debug_request(&self) -> Option<bkpt_host::AgentSetupRequest> {
        let text = |value: &Option<String>| value.as_ref().map(|value| value.trim().to_owned());
        Some(match self.operation {
            Operation::Probes => bkpt_host::AgentSetupRequest::Probes,
            Operation::Scan => bkpt_host::AgentSetupRequest::Scan,
            Operation::SelectProbe => bkpt_host::AgentSetupRequest::SelectProbe {
                probe_kind: text(&self.probe_kind)?,
                serial: text(&self.serial),
                architecture: text(&self.architecture),
            },
            Operation::FollowBuild => bkpt_host::AgentSetupRequest::FollowBuild {
                core_role: text(&self.core_role)?,
                image_id: text(&self.image_id)?,
            },
            Operation::FlashCommand => {
                let command = self.flash_command.as_ref()?;
                bkpt_host::AgentSetupRequest::FlashCommand(bkpt_debug_runtime::flash::FlashProfile {
                    name: command.name.trim().to_owned(),
                    executable: command.executable.trim().to_owned(),
                    arguments: command.arguments.clone(),
                    probe: command.probe_kind.as_ref().zip(command.probe_serial.as_ref()).map(|(kind, serial)| {
                        bkpt_debug_runtime::flash::FlashProbe { kind: kind.trim().to_owned(), serial: serial.trim().to_owned() }
                    }),
                })
            }
            Operation::CpuFirmware => bkpt_host::AgentSetupRequest::CpuFirmware(bkpt_host::FirmwareChoice {
                core_id: text(&self.core_id)?,
                elf: self.elf.clone()?,
                image: text(&self.image_id).map(|image| image.as_str().into()),
                role: text(&self.core_role).map(|role| role.as_str().into()),
            }),
            Operation::Status | Operation::Configure | Operation::Build | Operation::Prepare => return None,
        })
    }
}

pub(crate) struct SetupTool {
    pub project: EntityId,
}

struct CancelOperation(Option<Arc<AtomicBool>>);
impl Drop for CancelOperation {
    fn drop(&mut self) {
        if let Some(cancel) = &self.0 {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// Applies the permission rules to the values an operation resolved, with the
/// project folder after the operation, then asks the engineer when the rules
/// or the operation require it, and applies the rules again after the answer.
fn approval(events: ToolCallEventStream, project_folder: &std::path::Path) -> bkpt_host::ApproveSetup {
    let project_folder = project_folder.display().to_string();
    Box::new(move |approval: bkpt_host::SetupApproval, cx: &mut App| {
        let mut values = approval.values;
        values.insert(values.len().min(1), project_folder);
        let context = ToolPermissionContext::new(SetupTool::NAME, values);
        if let Err(reason) = crate::reject_writer_denial(&context, cx) {
            return Task::ready(Err(reason));
        }
        let Some(question) = approval.question else {
            return Task::ready(Ok(()));
        };
        if !approval.must_ask && !crate::asks_first(&context, cx) {
            return Task::ready(Ok(()));
        }
        let decision = events.prompt_for_decision(Some(question), None, crate::writer_choices(), cx);
        cx.spawn(async move |cx| match decision.await {
            Ok(choice) if choice.0.as_ref() == "allow" => cx.update(|cx| crate::reject_writer_denial(&context, cx)),
            Ok(_) => Err("The engineer declined this Setup change".into()),
            Err(error) => Err(error.to_string()),
        })
    })
}

impl AgentTool for SetupTool {
    type Input = SetupInput;
    type Output = String;
    const NAME: &'static str = "bkpt_setup";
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
        match input.map(|input| input.operation) {
            Ok(Operation::Configure) => "Check project build tools",
            Ok(Operation::Build) => "Build firmware in Studio",
            Ok(Operation::Prepare) => "Build firmware for debug or flash",
            Ok(Operation::Probes) => "List attached debug probes",
            Ok(Operation::SelectProbe) => "Select the debug probe",
            Ok(Operation::Scan) => "Read the target's CPUs",
            Ok(Operation::FollowBuild) => "Use the build output for debugging",
            Ok(Operation::FlashCommand) => "Save a flash command",
            Ok(Operation::CpuFirmware) => "Choose a CPU's firmware",
            _ => "Read Studio setup checks",
        }
        .into()
    }
    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        events: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let input = input.recv().await.map_err(|error| error.to_string())?;
            input.validate()?;
            if let Some(request) = input.debug_request() {
                // A denied operation or folder is refused before Studio reads or reloads anything.
                let context = ToolPermissionContext::new(
                    Self::NAME,
                    vec![input.operation.name().into(), input.project_folder.display().to_string()],
                );
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                let approve = approval(events.clone(), &input.project_folder);
                let work = cx.update(|cx| bkpt_host::agent_setup(self.project, &input.project_folder, request, approve, cx))?;
                let mut work = work.fuse();
                return futures::select! {
                    result = work => result,
                    _ = events.cancelled_by_user().fuse() => Err(
                        "Cancelled. Studio stopped a build this call started; a Setup save, probe listing or scan already started still completes. Run bkpt_setup status before trying again".into()
                    ),
                };
            }
            let action = match input.operation {
                Operation::Configure => Some(false),
                Operation::Build | Operation::Prepare => Some(true),
                _ => None,
            };
            let for_debug = input.operation == Operation::Prepare;
            let mut values = vec![
                input.operation.name().to_owned(),
                input.project_folder.display().to_string(),
                input.configuration.clone(),
            ];
            for (unit, path) in &input.output_directories {
                values.extend([unit.clone(), path.clone()]);
            }
            let context = ToolPermissionContext::new(Self::NAME, values);
            cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            if action.is_some() && cx.update(|cx| crate::asks_first(&context, cx)) {
                let folders = input
                    .output_directories
                    .iter()
                    .map(|(unit, path)| format!("{unit}: {path}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let question = format!(
                    "Run Studio {:?} for {} in {}? Project build scripts can execute programs.\n{}",
                    input.operation,
                    input.configuration,
                    input.project_folder.display(),
                    folders
                );
                let decision = cx.update(|cx| {
                    events.prompt_for_decision(Some(question), None, crate::writer_choices(), cx)
                });
                if decision
                    .await
                    .map_err(|error| error.to_string())?
                    .0
                    .as_ref()
                    != "allow"
                {
                    return Err("The engineer declined this Studio build operation".into());
                }
            }
            let (work, cancel) = cx.update(|cx| {
                crate::reject_writer_denial(&context, cx)?;
                bkpt_host::agent_setup_build(
                    self.project,
                    &input.project_folder,
                    &input.configuration,
                    &input.output_directories,
                    action,
                    for_debug,
                    cx,
                )
                .map_err(|error| format!("{error:#}"))
            })?;
            let mut guard = CancelOperation(cancel);
            let mut work = work.fuse();
            let result = futures::select! {
                result = work => result,
                _ = events.cancelled_by_user().fuse() => {
                    if let Some(cancel) = guard.0.take() { cancel.store(true, Ordering::Release); }
                    work.await
                },
            };
            guard.0 = None;
            let report = result.map_err(|error| format!("{error:#}"))?;
            if input.operation != Operation::Status {
                return Ok(report);
            }
            // Status also reports probe, debug and flash readiness, read after
            // any settings written on disk reached Setup.
            let debug = match cx.update(|cx| {
                bkpt_host::agent_setup(
                    self.project,
                    &input.project_folder,
                    bkpt_host::AgentSetupRequest::Status,
                    approval(events.clone(), &input.project_folder),
                    cx,
                )
            }) {
                Ok(task) => task.await,
                Err(error) => Err(error),
            };
            let mut report: serde_json::Value = serde_json::from_str(&report).map_err(|error| error.to_string())?;
            report["debug_setup"] = match debug {
                Ok(debug) => serde_json::from_str(&debug).map_err(|error| error.to_string())?,
                Err(error) => serde_json::json!({"error": error}),
            };
            Ok(report.to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Operation, SetupInput};
    use serde_json::json;

    fn input(value: serde_json::Value) -> Result<SetupInput, String> {
        let input: SetupInput = serde_json::from_value(value).map_err(|error| error.to_string())?;
        input.validate().map(|()| input)
    }

    #[test]
    fn setup_operations_accept_only_their_own_fields() {
        let folder = "/project";
        assert!(input(json!({"operation":"status","project_folder":folder})).is_ok());
        assert!(input(json!({"operation":"probes","project_folder":folder})).is_ok());
        assert!(input(json!({"operation":"scan","project_folder":folder})).is_ok());
        assert!(input(json!({"operation":"prepare","project_folder":folder,"configuration":"debug"})).is_ok());
        assert!(input(json!({"operation":"prepare","project_folder":folder})).unwrap_err().contains("configuration"));
        assert!(input(json!({"operation":"build","project_folder":folder,"configuration":" "})).is_err());
        assert!(input(json!({"operation":"probes","project_folder":folder,"serial":"123"})).unwrap_err().contains("do not apply"));
        assert!(input(json!({"operation":"scan","project_folder":folder,"configuration":"debug"})).is_err());
        assert!(input(json!({"operation":"probes","project_folder":folder,"unknown":1})).is_err());
        assert!(input(json!({"operation":"build","project_folder":folder,"configuration":"debug","core_role":"app"})).is_err());
    }

    #[test]
    fn permission_values_name_each_operation_as_the_input_does() {
        for operation in [
            Operation::Status, Operation::Configure, Operation::Build, Operation::Prepare, Operation::Probes,
            Operation::SelectProbe, Operation::Scan, Operation::FollowBuild, Operation::FlashCommand,
            Operation::CpuFirmware,
        ] {
            assert_eq!(serde_json::to_value(operation).unwrap(), operation.name());
        }
    }

    #[test]
    fn select_probe_requires_a_kind_and_rejects_empty_choices() {
        let folder = "/project";
        let selected = input(json!({"operation":"select_probe","project_folder":folder,"probe_kind":"kind-a"})).unwrap();
        assert!(matches!(selected.operation, Operation::SelectProbe));
        assert!(matches!(
            selected.debug_request(),
            Some(bkpt_host::AgentSetupRequest::SelectProbe { serial: None, .. })
        ));
        assert!(input(json!({"operation":"select_probe","project_folder":folder,"probe_kind":"kind-a","serial":" 123 "}))
            .unwrap().debug_request().is_some_and(|request| matches!(request,
                bkpt_host::AgentSetupRequest::SelectProbe { serial: Some(serial), .. } if serial == "123")));
        assert!(input(json!({"operation":"select_probe","project_folder":folder,"probe_kind":"kind-a","device":"PART-1"})).is_err(),
            "no probe asks for a device name");
        assert!(input(json!({"operation":"select_probe","project_folder":folder})).is_err());
        assert!(input(json!({"operation":"select_probe","project_folder":folder,"probe_kind":""})).is_err());
        assert!(input(json!({"operation":"select_probe","project_folder":folder,"probe_kind":"kind-a","serial":"  "})).is_err());
        assert!(input(json!({"operation":"follow_build","project_folder":folder,"core_role":"application"})).is_err());
        assert!(input(json!({"operation":"follow_build","project_folder":folder,"core_role":"application","image_id":"app"})).is_ok());
    }

    #[test]
    fn firmware_of_a_cpu_needs_its_place_and_a_file() {
        let folder = "/project";
        let chosen = input(json!({"operation":"cpu_firmware","project_folder":folder,"core_id":"ap3:0xe000e000","elf":"build/b.elf"})).unwrap();
        assert!(matches!(chosen.debug_request(), Some(bkpt_host::AgentSetupRequest::CpuFirmware(choice))
            if choice.core_id == "ap3:0xe000e000" && choice.elf == std::path::Path::new("build/b.elf") && choice.role.is_none() && choice.image.is_none()));
        assert!(input(json!({"operation":"cpu_firmware","project_folder":folder,"elf":"build/b.elf"})).is_err());
        assert!(input(json!({"operation":"cpu_firmware","project_folder":folder,"core_id":"ap3:0xe000e000"})).is_err());
        assert!(input(json!({"operation":"cpu_firmware","project_folder":folder,"core_id":"ap3:0xe000e000","elf":"b.elf","core_role":" "})).is_err());
        assert!(input(json!({"operation":"scan","project_folder":folder,"elf":"b.elf"})).unwrap_err().contains("do not apply"));
    }

    #[test]
    fn a_flash_command_keeps_its_argument_order_and_names_both_probe_fields() {
        let folder = "/project";
        let command = json!({"name":"application","executable":"/tools/programmer",
            "arguments":["--connect","${probeSerial}","--write","${image:application/app}"]});
        let parsed = input(json!({"operation":"flash_command","project_folder":folder,"flash_command":command})).unwrap();
        match parsed.debug_request() {
            Some(bkpt_host::AgentSetupRequest::FlashCommand(profile)) => {
                assert_eq!(profile.arguments, ["--connect", "${probeSerial}", "--write", "${image:application/app}"]);
                assert!(profile.probe.is_none());
            }
            _ => panic!("flash_command did not produce a flash command"),
        }
        let half = json!({"name":"application","executable":"/tools/programmer","probe_kind":"kind-a"});
        assert!(input(json!({"operation":"flash_command","project_folder":folder,"flash_command":half})).unwrap_err().contains("both"));
        let unnamed = json!({"name":" ","executable":"/tools/programmer"});
        assert!(input(json!({"operation":"flash_command","project_folder":folder,"flash_command":unnamed})).is_err());
        assert!(input(json!({"operation":"flash_command","project_folder":folder})).is_err());
        let extra = json!({"name":"a","executable":"/tools/programmer","verify":true});
        assert!(input(json!({"operation":"flash_command","project_folder":folder,"flash_command":extra})).is_err());
    }
}
