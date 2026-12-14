// SPDX-License-Identifier: GPL-3.0-or-later

//! Makes the firmware tools available to the agents in Zed's existing agent
//! panel, in the two ways engineers pay for a model:
//!
//! - The bundle's native agent, with its own model loop and API key, is
//!   registered as an ordinary external agent.
//! - For Claude Code and its subscription, the bundle's skill and agent are
//!   copied into the project and Claude's agent is told where the tools are.
//!
//! Nothing new is drawn. Both end up as entries in user settings that can be
//! inspected, edited or removed like any other.

use crate::firmware::{self, FirmwareSettings};
use agent_servers::CLAUDE_AGENT_ID;
use bkpt_firmware_client::{agent::AgentTool, bundle::AgentModel, plugin};
use gpui::{App, AppContext as _, AsyncApp, Context, WeakEntity, Window, actions};
use language_model::LanguageModelRegistry;
use settings::{CustomAgentServerSettings, SettingsContent, update_settings_file_with_completion};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

/// The name the agent appears under in the agent panel.
pub const AGENT_NAME: &str = "BKPT Firmware";

actions!(
    bkpt,
    [
        /// Adds the native BKPT firmware agent to the agent panel's external agents.
        EnableFirmwareAgent,
        /// Installs the BKPT firmware skill and agent for Claude Code in this project.
        InstallFirmwareSkill
    ]
);

struct FirmwareAgentNotice;

/// What gets written to settings once the agent has accepted its configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Registration {
    command: PathBuf,
    arguments: Vec<String>,
    /// Never credentials: only where the build tools are.
    environment: HashMap<String, String>,
    provider: String,
    model: String,
}

/// The provider and model saved for the agent, or else the model the engineer
/// already uses in Zed. Whether the agent supports that provider is for the
/// agent to say.
fn choose_model(
    settings: &FirmwareSettings,
    editor_model: Option<(String, String)>,
) -> Result<(String, String), String> {
    if !settings.provider.is_empty() && !settings.model.is_empty() {
        return Ok((settings.provider.clone(), settings.model.clone()));
    }
    editor_model.ok_or_else(|| {
        "Choose a model in the agent panel first, or set \"provider\" and \"model\" in bkpt-firmware.json."
            .to_owned()
    })
}

/// The settings entry for the agent. An entry this command wrote earlier is
/// updated in place, keeping what the engineer added to it (their own
/// variables, mode and options). An entry of the same name that starts some
/// other program is not ours to change: `None`.
fn merge_registration(
    existing: Option<CustomAgentServerSettings>,
    registration: &Registration,
) -> Option<CustomAgentServerSettings> {
    let added = registration
        .environment
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()));
    match existing {
        None => Some(CustomAgentServerSettings::Custom {
            path: registration.command.clone(),
            args: registration.arguments.clone(),
            env: added.collect(),
            default_mode: None,
            default_config_options: Default::default(),
            favorite_config_option_values: Default::default(),
        }),
        Some(CustomAgentServerSettings::Custom {
            path,
            mut env,
            default_mode,
            default_config_options,
            favorite_config_option_values,
            ..
        }) if path.file_name() == registration.command.file_name() => {
            env.extend(added);
            Some(CustomAgentServerSettings::Custom {
                path: registration.command.clone(),
                args: registration.arguments.clone(),
                env,
                default_mode,
                default_config_options,
                favorite_config_option_values,
            })
        }
        Some(_) => None,
    }
}

/// Blocking: resolves the bundle, writes the agent's configuration and has the
/// agent check it. The model choice is saved only after the agent accepts it.
fn prepare(
    editor_model: Option<(String, String)>,
    project_root: Option<PathBuf>,
) -> Result<Registration, String> {
    let cancelled = AtomicBool::new(false);
    let settings_path = firmware::settings_path();
    let saved = firmware::load_settings(&settings_path)?;
    let (provider, model) = choose_model(&saved, editor_model)?;
    let settings = FirmwareSettings {
        provider: provider.clone(),
        model: model.clone(),
        ..saved.clone()
    };
    // The registered agent builds with these tools, so they are ranked by
    // version as a native build ranks them.
    let resolve = |settings: &FirmwareSettings| {
        firmware::resolve_for_build(
            settings,
            project_root.as_deref(),
            &firmware::data_directory(),
            &cancelled,
        )
    };
    let firmware = resolve(&settings)?;
    let (Some(executable), Some(config)) = (
        firmware.runtime.agent_tool.clone(),
        firmware.runtime.agent_config.clone(),
    ) else {
        return Err(firmware
            .readiness
            .native_agent
            .first()
            .cloned()
            .unwrap_or_else(|| "This firmware bundle has no native agent.".to_owned()));
    };
    let tool = AgentTool {
        executable,
        config,
        model: AgentModel {
            provider: provider.clone(),
            model: model.clone(),
        },
    };
    if let Err(error) = tool.doctor(&cancelled) {
        // Resolving wrote the rejected choice into the agent's configuration.
        // Put the saved one back so an agent registered earlier keeps working.
        if let Err(restore) = resolve(&saved) {
            log::warn!("Could not restore the firmware agent configuration: {restore}");
        }
        return Err(format!(
            "The firmware agent did not accept provider \"{provider}\" with model \"{model}\": {error:#}. Set \"provider\" and \"model\" in bkpt-firmware.json to choose another."
        ));
    }
    firmware::save_settings(&settings_path, &settings)?;
    Ok(Registration {
        arguments: tool.serve_arguments(),
        environment: firmware
            .build_tools
            .search_path()
            .map(|path| HashMap::from([("PATH".to_owned(), path)]))
            .unwrap_or_default(),
        command: tool.executable,
        provider,
        model,
    })
}

/// Changes the user's agent entries and waits for the settings file to be
/// written. `change` returns false when it left the settings alone. The
/// answer is what to tell the engineer if it did not work.
async fn write_agent_servers(
    cx: &mut AsyncApp,
    fs: Arc<dyn fs::Fs>,
    refusal: &str,
    change: impl FnOnce(&mut settings::AllAgentServersSettings) -> bool + Send + 'static,
) -> Result<(), String> {
    let refused = Arc::new(AtomicBool::new(false));
    let noticed = refused.clone();
    let written = cx.update(|cx| {
        update_settings_file_with_completion(
            fs,
            cx,
            move |settings: &mut SettingsContent, _: &App| {
                if !change(settings.agent_servers.get_or_insert_default()) {
                    noticed.store(true, Ordering::Relaxed);
                }
            },
        )
    });
    match written.await {
        Ok(Ok(())) if refused.load(Ordering::Relaxed) => Err(refusal.to_owned()),
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("Your settings file could not be updated: {error:#}.")),
        Err(_) => Err("Updating your settings file was interrupted.".to_owned()),
    }
}

fn notify(workspace: &WeakEntity<Workspace>, message: String, cx: &mut AsyncApp) {
    workspace
        .update(cx, |workspace, cx| {
            workspace.show_toast(
                Toast::new(NotificationId::unique::<FirmwareAgentNotice>(), message),
                cx,
            );
        })
        .log_err();
}

fn project_root(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    workspace
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
}

fn enable(
    workspace: &mut Workspace,
    _: &EnableFirmwareAgent,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let editor_model = LanguageModelRegistry::read_global(cx)
        .default_model()
        .map(|model| {
            (
                model.provider_id().0.to_string(),
                model.id().0.to_string(),
            )
        });
    let fs = workspace.app_state().fs.clone();
    let project_root = project_root(workspace, cx);
    cx.spawn(async move |workspace, cx| {
        let prepared = cx
            .background_spawn(async move { prepare(editor_model, project_root) })
            .await;
        let outcome = match prepared {
            Ok(registration) => {
                let entry = registration.clone();
                write_agent_servers(
                    cx,
                    fs,
                    "Your settings already have an agent with this name that starts another program. Rename or remove it, then run this command again.",
                    move |servers| match merge_registration(servers.get(AGENT_NAME).cloned(), &entry) {
                        Some(merged) => {
                            servers.insert(AGENT_NAME.to_owned(), merged);
                            true
                        }
                        None => false,
                    },
                )
                .await
                .map(|()| registration)
            }
            Err(message) => Err(message),
        };
        let message = match outcome {
            Ok(registration) => format!(
                "{AGENT_NAME} was added to the agent panel's external agents, using {} {}. It reads its API key from the environment Studio was started with. Run this command again after changing build tools in Setup.",
                registration.provider, registration.model
            ),
            Err(message) => format!("{AGENT_NAME} was not added. {message}"),
        };
        notify(&workspace, message, cx);
    })
    .detach();
}

/// What Claude's agent needs to find the firmware tool, its catalogs and the
/// build tools. Never credentials.
struct SkillInstallation {
    installed: plugin::Installed,
    environment: HashMap<String, String>,
}

/// Blocking: resolves the bundle and copies its skill and agent into the project.
fn install_skill(project_root: Option<PathBuf>) -> Result<SkillInstallation, String> {
    let project_root = project_root.ok_or("Open a project folder first.")?;
    let cancelled = AtomicBool::new(false);
    let settings = firmware::load_settings(&firmware::settings_path())?;
    let firmware = firmware::resolve_for_build(
        &settings,
        Some(&project_root),
        &firmware::data_directory(),
        &cancelled,
    )?;
    let plugin_directory = firmware
        .runtime
        .plugin_directory
        .clone()
        .ok_or("This firmware bundle has no Claude Code skill.")?;
    let installed = plugin::install_into_project(&plugin_directory, &project_root)
        .map_err(|error| format!("{error:#}"))?;
    // The skill calls the tool by name, so its folder leads the search path.
    let mut build_tools = firmware.build_tools.clone();
    if let Some(folder) = firmware.tool.executable.parent() {
        build_tools.search_directories.insert(0, folder.to_path_buf());
    }
    let mut environment: HashMap<String, String> =
        firmware.tool.environment().into_iter().collect();
    if let Some(path) = build_tools.search_path() {
        environment.insert("PATH".to_owned(), path);
    }
    Ok(SkillInstallation {
        installed,
        environment,
    })
}

/// Adds the tool locations to Claude's agent entry, keeping everything else
/// the engineer configured there.
fn with_environment(
    existing: Option<CustomAgentServerSettings>,
    environment: &HashMap<String, String>,
) -> CustomAgentServerSettings {
    let added = environment
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()));
    match existing {
        Some(CustomAgentServerSettings::Custom {
            path,
            args,
            mut env,
            default_mode,
            default_config_options,
            favorite_config_option_values,
        }) => {
            env.extend(added);
            CustomAgentServerSettings::Custom {
                path,
                args,
                env,
                default_mode,
                default_config_options,
                favorite_config_option_values,
            }
        }
        Some(CustomAgentServerSettings::Registry {
            mut env,
            default_mode,
            default_config_options,
            favorite_config_option_values,
        }) => {
            env.extend(added);
            CustomAgentServerSettings::Registry {
                env,
                default_mode,
                default_config_options,
                favorite_config_option_values,
            }
        }
        None => CustomAgentServerSettings::Registry {
            env: added.collect(),
            default_mode: None,
            default_config_options: Default::default(),
            favorite_config_option_values: Default::default(),
        },
    }
}

fn list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn install(
    workspace: &mut Workspace,
    _: &InstallFirmwareSkill,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.app_state().fs.clone();
    let project_root = project_root(workspace, cx);
    cx.spawn(async move |workspace, cx| {
        let installation = cx
            .background_spawn(async move { install_skill(project_root) })
            .await;
        let outcome = match installation {
            Ok(installation) => {
                let environment = installation.environment;
                write_agent_servers(cx, fs, "", move |servers| {
                    let entry = with_environment(servers.remove(CLAUDE_AGENT_ID), &environment);
                    servers.insert(CLAUDE_AGENT_ID.to_owned(), entry);
                    true
                })
                .await
                .map(|()| installation.installed)
            }
            Err(message) => Err(message),
        };
        let message = match outcome {
            Ok(installed) => {
                let mut message = if installed.written.is_empty() {
                    "The BKPT firmware skill for Claude Code is already in this project."
                        .to_owned()
                } else {
                    format!(
                        "Installed for Claude Code in this project: {}.",
                        list(&installed.written)
                    )
                };
                if !installed.kept.is_empty() {
                    message.push_str(&format!(
                        " Kept your edited files: {}.",
                        list(&installed.kept)
                    ));
                }
                message.push_str(" Claude's agent in the agent panel now knows where the BKPT tools are; start a new Claude thread to use them. Run this command again after changing build tools in Setup.");
                message
            }
            Err(message) => format!("The BKPT firmware skill was not installed. {message}"),
        };
        notify(&workspace, message, cx);
    })
    .detach();
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(enable);
    workspace.register_action(install);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration() -> Registration {
        Registration {
            command: PathBuf::from("C:/bundle/bin/agent.exe"),
            arguments: vec!["--config".into(), "C:/data/agent.json".into(), "acp".into()],
            environment: HashMap::from([("PATH".to_owned(), "C:/tools".to_owned())]),
            provider: "provider".into(),
            model: "model".into(),
        }
    }

    #[test]
    fn saved_model_wins_then_the_editor_model_then_an_explanation() {
        let saved = FirmwareSettings {
            provider: "provider-a".into(),
            model: "model-a".into(),
            ..FirmwareSettings::default()
        };
        let editor = Some(("provider-b".to_owned(), "model-b".to_owned()));
        assert_eq!(
            choose_model(&saved, editor.clone()),
            Ok(("provider-a".to_owned(), "model-a".to_owned()))
        );
        assert_eq!(
            choose_model(&FirmwareSettings::default(), editor),
            Ok(("provider-b".to_owned(), "model-b".to_owned()))
        );
        let half_set = FirmwareSettings {
            provider: "provider-a".into(),
            ..FirmwareSettings::default()
        };
        assert!(
            choose_model(&half_set, None)
                .expect_err("no model")
                .contains("bkpt-firmware.json")
        );
    }

    #[test]
    fn the_agent_is_registered_as_an_ordinary_external_agent() {
        let entry = merge_registration(None, &registration()).expect("new entry");
        let text = serde_json::to_value(entry).expect("serializable");
        assert_eq!(text["type"], "custom");
        assert_eq!(text["command"], "C:/bundle/bin/agent.exe");
        assert_eq!(text["args"][2], "acp");
        // Only tool locations travel through settings, never credentials.
        assert_eq!(text["env"], serde_json::json!({"PATH": "C:/tools"}));
    }

    #[test]
    fn enabling_again_keeps_what_the_engineer_added_and_spares_other_agents() {
        let earlier = CustomAgentServerSettings::Custom {
            path: PathBuf::from("D:/old-bundle/bin/agent.exe"),
            args: vec!["stale".into()],
            env: [
                ("MINE".to_owned(), "kept".to_owned()),
                ("PATH".to_owned(), "C:/old".to_owned()),
            ]
            .into_iter()
            .collect(),
            default_mode: Some("plan".into()),
            default_config_options: Default::default(),
            favorite_config_option_values: Default::default(),
        };
        let merged = merge_registration(Some(earlier), &registration()).expect("our entry");
        let text = serde_json::to_value(merged).expect("serializable");
        assert_eq!(text["command"], "C:/bundle/bin/agent.exe");
        assert_eq!(text["args"][2], "acp");
        assert_eq!(text["env"]["MINE"], "kept");
        assert_eq!(text["env"]["PATH"], "C:/tools");
        assert_eq!(text["default_mode"], "plan");

        let unrelated = CustomAgentServerSettings::Custom {
            path: PathBuf::from("C:/elsewhere/another-agent.exe"),
            args: Vec::new(),
            env: Default::default(),
            default_mode: None,
            default_config_options: Default::default(),
            favorite_config_option_values: Default::default(),
        };
        assert_eq!(merge_registration(Some(unrelated), &registration()), None);
    }

    #[test]
    fn tool_locations_are_added_to_the_claude_entry_without_losing_what_was_there() {
        let environment =
            HashMap::from([("BKPT_FW_CONFIG".to_owned(), "C:/data/bkpt-fw.json".to_owned())]);
        let fresh = serde_json::to_value(with_environment(None, &environment)).expect("serializable");
        assert_eq!(fresh["type"], "registry");
        assert_eq!(fresh["env"]["BKPT_FW_CONFIG"], "C:/data/bkpt-fw.json");
        let existing = CustomAgentServerSettings::Registry {
            env: [("MINE".to_owned(), "kept".to_owned())].into_iter().collect(),
            default_mode: Some("plan".into()),
            default_config_options: Default::default(),
            favorite_config_option_values: Default::default(),
        };
        let merged =
            serde_json::to_value(with_environment(Some(existing), &environment)).expect("serializable");
        assert_eq!(merged["env"]["MINE"], "kept");
        assert_eq!(merged["env"]["BKPT_FW_CONFIG"], "C:/data/bkpt-fw.json");
        assert_eq!(merged["default_mode"], "plan");
    }
}
