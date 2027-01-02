// SPDX-License-Identifier: GPL-3.0-or-later
use crate::HaltContext;
use bkpt_client::protocol::results::{FaultAnalysis, FaultConfiguration};
use bkpt_debug_model::SourceLocation;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

pub const FAULT_CLASSES: &[(&str, &str)] = &[
    ("hard", "HardFault"), ("bus", "BusFault"), ("mem", "MemManage"),
    ("usage", "UsageFault"), ("int", "IRQ errors"), ("sf", "SecureFault"),
];

/// User choices follow the target endpoint across role renames and reordering.
/// Empty choices are represented by the absence of an entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FaultPreferences(Vec<FaultChoice>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FaultChoice {
    project: std::path::PathBuf,
    architecture: String,
    board: String,
    simulator: String,
    endpoint: String,
    classes: Vec<String>,
}

impl FaultChoice {
    fn matches(&self, setup: &crate::config::Setup, endpoint: &str) -> bool {
        let hardware = &setup.local.hardware;
        self.project == setup.root && self.architecture == hardware.architecture
            && self.board == hardware.board && self.simulator == hardware.simulator
            && self.endpoint == endpoint
    }
}

impl FaultPreferences {
    pub(crate) fn classes(&self, setup: &crate::config::Setup, endpoint: &str) -> Vec<String> {
        self.0.iter().find(|choice| choice.matches(setup, endpoint))
            .map(|choice| Self::selectable(&choice.classes)).unwrap_or_default()
    }

    fn selectable(classes: &[String]) -> Vec<String> {
        FAULT_CLASSES.iter().filter(|(name, _)| classes.iter().any(|class| class == name))
            .map(|(name, _)| (*name).to_owned()).collect()
    }

    pub(crate) fn remember(&mut self, setup: &crate::config::Setup, endpoint: &str, enabled: &[String]) {
        self.0.retain(|choice| !choice.matches(setup, endpoint));
        let classes = Self::selectable(enabled);
        if classes.is_empty() { return; }
        let hardware = &setup.local.hardware;
        self.0.push(FaultChoice {
            project: setup.root.clone(),
            architecture: hardware.architecture.clone(),
            board: hardware.board.clone(),
            simulator: hardware.simulator.clone(),
            endpoint: endpoint.to_owned(),
            classes,
        });
    }
}

#[derive(Clone, Debug)]
pub enum FaultCommand {
    Configure(Vec<String>),
    Analyze,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FaultBit {
    pub reg: String,
    pub bit: String,
    pub desc: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FaultException {
    pub number: u32,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FaultAddress {
    pub valid: bool,
    pub source: Option<String>,
    pub value: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FaultFrame {
    pub addr: Option<String>,
    #[serde(flatten)]
    pub words: BTreeMap<String, serde_json::Value>,
    pub trust: String,
    pub note: Option<String>,
    pub pc: Option<String>,
    pub lr: Option<String>,
    pub xpsr: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FaultReport {
    #[serde(default)]
    pub arch: FaultArchitecture,
    pub precision: Option<String>,
    #[serde(default)]
    pub regs: BTreeMap<String, String>,
    #[serde(default)]
    pub exc_return: ExceptionReturn,
    pub caught: String,
    pub exception: FaultException,
    pub root_cause: String,
    pub escalated: bool,
    pub faults: Vec<FaultBit>,
    pub fault_address: FaultAddress,
    pub frame: FaultFrame,
    pub raw: BTreeMap<String, String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct FaultArchitecture {
    pub core: Option<String>,
    pub profile: Option<String>,
    pub fpu: Option<bool>,
    pub security: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ExceptionReturn {
    pub mode: Option<String>,
    pub stack: Option<String>,
    pub value: Option<String>,
    pub fp_frame: Option<bool>,
    pub fp_lazy: Option<bool>,
}

impl FaultReport {
    pub fn decode(analysis: &FaultAnalysis) -> Result<Self, String> {
        let value = serde_json::Value::Object(analysis.report.clone().into_iter().collect());
        serde_json::from_value(value).map_err(|error| format!("Cannot read Toolkit fault report: {error}"))
    }

    pub fn address(&self) -> Option<&str> {
        self.fault_address.value.as_deref().filter(|_| self.fault_address.valid)
    }

    pub fn capture_label(&self) -> &str {
        match self.caught.as_str() {
            "vector-catch" => "Vector catch",
            "halted" => "At halt",
            other => other,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct FaultCapture {
    pub context: HaltContext,
    pub source_revision: u64,
    pub report: FaultReport,
    pub evidence: bool,
    pub provenance: String,
    pub pc_source: Option<SourceLocation>,
    pub pc_function: Option<String>,
    pub lr_function: Option<String>,
    pub lr_source: Option<SourceLocation>,
}

impl FaultCapture {
    pub fn current(&self, connection: Option<&bkpt_debug_model::Connection>) -> bool {
        connection.is_some_and(|connection| connection.synchronized() && connection.session_id() == self.context.session
            && connection.cores().get(&self.context.role).is_some_and(|core| core.endpoint == self.context.endpoint
                && core.stop_id == self.context.stop_id && core.state == bkpt_debug_model::RunState::Halted
                && core.source_revision == self.source_revision))
    }
    pub(crate) fn from_analysis(context: HaltContext, source_revision: u64, analysis: &FaultAnalysis) -> Result<Self, String> {
        Ok(Self { context, source_revision, report: FaultReport::decode(analysis)?,
            evidence: analysis.fault_evidence, provenance: analysis.provenance.clone(), pc_source: None, pc_function: None, lr_function: None, lr_source: None })
    }

    pub(crate) fn resolve(&mut self, row: bkpt_client::protocol::results::Instruction) {
        if self.report.frame.trust == "none" { return; }
        let Some(address) = crate::parse_address(&row.address) else { return };
        let matches = |value: Option<&str>| value.and_then(crate::parse_address).map(|value| value & !1) == Some(address);
        let source = row.file.zip(row.line).filter(|(file, line)| !file.is_empty() && *line > 0)
            .map(|(path, line)| SourceLocation { path, line });
        if matches(self.report.frame.lr.as_deref()) {
            self.lr_function = row.function.clone();
            self.lr_source = source.clone();
        }
        if matches(self.report.frame.pc.as_deref()) {
            self.pc_function = row.function;
            self.pc_source = source;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FaultState {
    pub configuration: Option<Arc<FaultConfiguration>>,
    pub capture: Option<Arc<FaultCapture>>,
    pub error: Option<String>,
    pub pending: Option<HaltContext>,
    pub(crate) catches_initialized: bool,
    pub(crate) attempted: Option<HaltContext>,
}
