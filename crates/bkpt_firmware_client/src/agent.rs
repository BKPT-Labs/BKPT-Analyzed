// SPDX-License-Identifier: GPL-3.0-or-later

//! The native firmware agent (`bkpt-ai`) as an editor sees it: a program that
//! serves the Agent Client Protocol on its standard streams and can check its
//! own configuration. Which providers and models it accepts is the agent's
//! knowledge, so Studio asks it instead of keeping a list.

use crate::{bundle::AgentModel, command::capture};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use std::{
    path::PathBuf,
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

const DOCTOR_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTool {
    pub executable: PathBuf,
    pub config: PathBuf,
    /// Given on the command line as well as in the configuration, because the
    /// agent lets its environment override the configured model.
    pub model: AgentModel,
}

impl AgentTool {
    fn selection(&self) -> Vec<String> {
        vec![
            "--config".to_owned(),
            self.config.to_string_lossy().into_owned(),
            "--provider".to_owned(),
            self.model.provider.clone(),
            "--model".to_owned(),
            self.model.model.clone(),
        ]
    }

    /// Arguments that start the agent as a protocol server for an editor.
    pub fn serve_arguments(&self) -> Vec<String> {
        let mut arguments = self.selection();
        arguments.push("acp".to_owned());
        arguments
    }

    /// Has the agent check the configuration Studio generated. No model or
    /// network call is made. An unsupported provider, a missing catalog and
    /// similar problems come back as the agent's own message, and a report
    /// naming another provider or model than the one chosen is an error.
    pub fn doctor(&self, cancelled: &AtomicBool) -> Result<Value> {
        ensure!(
            self.executable.is_absolute() && self.config.is_absolute(),
            "The firmware agent is not configured"
        );
        let mut process = Command::new(&self.executable);
        process.args(self.selection()).arg("doctor");
        let captured = capture(process, &self.executable, DOCTOR_TIMEOUT, cancelled)?;
        if !captured.status.success() {
            let message = String::from_utf8_lossy(&captured.stderr);
            let message = message.trim();
            bail!(
                "{}",
                if message.is_empty() {
                    "The firmware agent rejected its configuration"
                } else {
                    message
                }
            );
        }
        let report: Value =
            serde_json::from_slice(&captured.stdout).context("Read the firmware agent's report")?;
        ensure!(
            report["provider"] == Value::String(self.model.provider.clone())
                && report["model"] == Value::String(self.model.model.clone()),
            "The firmware agent would use {} {} instead of the chosen model",
            report["provider"].as_str().unwrap_or("an unknown provider"),
            report["model"].as_str().unwrap_or("an unknown model"),
        );
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_editor_starts_the_agent_with_its_generated_configuration() {
        let directory = tempfile::tempdir().expect("directory");
        let tool = AgentTool {
            executable: directory.path().join("absent-bkpt-ai"),
            config: directory.path().join("agent.json"),
            model: AgentModel {
                provider: "provider".into(),
                model: "model".into(),
            },
        };
        let arguments = tool.serve_arguments();
        assert_eq!(arguments.first().map(String::as_str), Some("--config"));
        assert_eq!(arguments.last().map(String::as_str), Some("acp"));
        // The model travels on the command line so the environment cannot replace it.
        assert!(arguments.windows(2).any(|pair| pair == ["--model", "model"]));
        assert!(arguments.windows(2).any(|pair| pair == ["--provider", "provider"]));
        // A missing program is an error to report, not a hang.
        assert!(tool.doctor(&AtomicBool::new(false)).is_err());
    }
}
