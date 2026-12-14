// SPDX-License-Identifier: GPL-3.0-or-later
//! Simulator providers: what a client needs to register a simulator on a
//! machine (`simulator.providers`) and to check one before a session
//! (`simulator.inspect`). The provider descriptors themselves live with the
//! engine; a client sees only this summary and never interprets a descriptor.
//!
//! Arguments reject unknown fields; results do not, so a client built against
//! this version keeps reading the replies of a newer engine.
use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Result of `simulator.providers`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProviderList {
    pub providers: Vec<Provider>,
    /// Descriptor files that were found but refused, with the reason, so a
    /// vendor-supplied descriptor that fails validation is not silently absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<RejectedProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RejectedProvider {
    pub path: PathBuf,
    pub reason: String,
}

/// One simulator provider as the engine knows it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Provider {
    /// Stable id; `DebugConfig.simulator.provider` names it.
    pub id: String,
    pub name: String,
    pub vendor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<String>,
    /// Bare executable name (`sim`, `renode`, …) for the client's prompt; the
    /// client still asks the user for the path.
    pub executable_name: String,
    /// Oldest version this descriptor was written against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    /// Host platform tag (`macos-aarch64`, `linux-x86_64`, `windows-x86_64`,
    /// …) to how the simulator runs there: `native`, `wsl2` or `unsupported`.
    /// A platform the descriptor does not name is unsupported.
    pub platforms: BTreeMap<String, PlatformSupport>,
    /// Environment variables the simulator may need on this machine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<EnvironmentHint>,
    /// Session features the descriptor claims: `gdb`, `live-read`,
    /// `live-write`, `profile`, `swo`, `rtt`. A session reports what was
    /// actually verified; this is only what to expect.
    pub capabilities: Vec<String>,
    /// Free-text notes for the user (telemetry, known gaps); keys are stable.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, String>,
    /// Launch options a client may offer as switches; a session turns them
    /// on or off through `DebugConfig.simulator.options`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ProviderOption>,
    /// The descriptor this came from: `embedded` or a file path.
    pub source: String,
}

/// One on/off launch option of a simulator provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderOption {
    pub id: String,
    /// Short label for a switch.
    pub label: String,
    /// What turning it on changes, for a tooltip.
    pub description: String,
    /// Whether it is on when a session does not say.
    pub default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PlatformSupport {
    Native,
    Wsl2,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EnvironmentHint {
    pub name: String,
    pub purpose: String,
    pub required: bool,
}

/// Arguments of `simulator.inspect`: run the simulator's version and model
/// queries without opening a session.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[a-z0-9-]+$"))]
    pub provider: String,
    pub executable: PathBuf,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Also list models the provider marks incomplete.
    #[serde(default)]
    pub include_incomplete: bool,
}
impl Inspect {
    pub fn validate(&self) -> Result<()> {
        provider_id(&self.provider)?;
        executable(&self.executable)?;
        environment(&self.env)
    }
}

/// Result of `simulator.inspect`. `ok` in the reply means the inspection ran;
/// whether the simulator passed is `problems.is_empty()`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Inspection {
    pub provider: String,
    /// The executable as resolved and run: absolute, so a relative request
    /// path cannot name one file for the check and another for the spawn.
    pub executable: PathBuf,
    /// Version the executable reported, when it ran and matched the
    /// descriptor's prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The reported version satisfies the descriptor's minimum. Absent when
    /// the descriptor has no minimum or the version was not readable (then a
    /// problem says so).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_ok: Option<bool>,
    /// How this host can run the simulator, from the descriptor.
    pub platform: PlatformSupport,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Model>,
    /// Every check that failed, in user terms. Empty means every check passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<Problem>,
}

/// One failed inspection check. `code` is stable for programs:
/// `platform_unsupported`, `platform_wsl2`, `executable_missing`,
/// `environment_missing`, `version_query_failed`, `version_unreadable`,
/// `version_too_old`, `models_query_failed`, `models_unreadable`,
/// `models_empty`, `models_truncated`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Problem {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Model {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The provider marks this model as fully modeled.
    pub complete: bool,
}

/// Shared runtime checks for the schema's constraints, so a malformed request
/// is `bad_arguments` before any capability or spawn decision.
pub fn provider_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(Error::new(
            "bad_arguments",
            "provider must be 1..64 characters of [a-z0-9-]",
        ));
    }
    Ok(())
}
pub fn executable(path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
        return Err(Error::new(
            "bad_arguments",
            "executable must be a path of at most 4096 bytes without control characters",
        ));
    }
    Ok(())
}
pub fn environment(env: &BTreeMap<String, String>) -> Result<()> {
    // Windows reads variable names case-insensitively: two spellings of one
    // name would reach the child as one undefined winner.
    if cfg!(windows) {
        let mut seen = std::collections::BTreeSet::new();
        for name in env.keys() {
            if !seen.insert(name.to_ascii_uppercase()) {
                return Err(Error::new(
                    "bad_arguments",
                    format!("env names '{name}' and another differ only by case, which Windows treats as one variable"),
                ));
            }
        }
    }
    for (name, value) in env {
        if name.is_empty()
            || name.len() > 128
            || name.contains(['=', '\0'])
            || name.chars().any(char::is_control)
            || value.len() > 4096
            || value.contains('\0')
        {
            return Err(Error::new(
                "bad_arguments",
                format!("env entry '{name}' must have a name of 1..128 characters without '=' or control characters and a value of at most 4096 bytes"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn results_tolerate_fields_from_a_newer_engine() {
        let value = json!({"provider":"x","executable":"/x","platform":"native",
            "problems":[{"code":"models_empty","message":"m","hint":"future"}],"future_field":1});
        let inspection: Inspection = serde_json::from_value(value).unwrap();
        assert_eq!(inspection.problems[0].code, "models_empty");
        let list: ProviderList =
            serde_json::from_value(json!({"providers":[],"later":true})).unwrap();
        assert!(list.providers.is_empty() && list.rejected.is_empty());
    }

    #[test]
    fn arguments_reject_unknown_fields_and_bad_values() {
        assert!(serde_json::from_value::<Inspect>(
            json!({"provider":"x","executable":"/x","extra":1})
        )
        .is_err());
        let bad: Inspect =
            serde_json::from_value(json!({"provider":"Bad Id","executable":"/x"})).unwrap();
        assert_eq!(bad.validate().unwrap_err().code, "bad_arguments");
        let bad: Inspect =
            serde_json::from_value(json!({"provider":"x","executable":"/x","env":{"A=B":"1"}}))
                .unwrap();
        assert_eq!(bad.validate().unwrap_err().code, "bad_arguments");
        let good: Inspect =
            serde_json::from_value(json!({"provider":"x","executable":"/x","env":{"A":"1"}}))
                .unwrap();
        assert!(good.validate().is_ok());
    }

    #[test]
    fn hardware_requests_serialise_without_the_simulator_block() {
        let config: crate::DebugConfig = serde_json::from_value(json!({
            "mode":"attach","on_attach":"halt","after":"run",
            "probe":{"kind":"stlink","serial":"0033"},
            "cores":[{"id":"default","elf":"/firmware.elf"}]}))
        .unwrap();
        let value = serde_json::to_value(&config).unwrap();
        assert!(value.get("simulator").is_none(), "{value}");
        assert_eq!(value["probe"]["kind"], "stlink");
        let simulated: crate::DebugConfig = serde_json::from_value(json!({
            "mode":"attach","on_attach":"halt","after":"run",
            "probe":{"kind":"simulator","serial":""},
            "simulator":{"provider":"simantic","executable":"/usr/local/bin/sim","mcu":"STM32F446RE"},
            "cores":[{"id":"default","elf":"/firmware.elf"}]})).unwrap();
        assert_eq!(simulated.probe.kind.as_str(), "simulator");
        assert!(simulated.simulator.as_ref().unwrap().validate().is_ok());
        let value = serde_json::to_value(&simulated).unwrap();
        assert!(value["simulator"].get("board").is_none());
        assert!(value["simulator"].get("env").is_none());
    }

    #[test]
    fn simulator_block_bounds_are_checked_at_runtime() {
        let block = |mcu: &str, timeout: Option<u32>| crate::SimulatorConfig {
            provider: "simantic".into(),
            executable: "/usr/local/bin/sim".into(),
            mcu: mcu.into(),
            board: None,
            env: BTreeMap::new(),
            timeout_seconds: timeout,
            vector_table: None,
            options: BTreeMap::new(),
        };
        assert!(block("STM32F446RE", Some(3600)).validate().is_ok());
        assert_eq!(
            block("", None).validate().unwrap_err().code,
            "bad_arguments"
        );
        assert_eq!(
            block("STM32F446RE", Some(0)).validate().unwrap_err().code,
            "bad_arguments"
        );
        assert_eq!(
            block("STM32F446RE", Some(86_401))
                .validate()
                .unwrap_err()
                .code,
            "bad_arguments"
        );
    }
}
