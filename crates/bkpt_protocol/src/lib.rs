// SPDX-License-Identifier: GPL-3.0-or-later
//! Public wire types. No hardware, process, editor, or runtime dependencies.
pub mod bench;
pub mod capabilities;
pub mod code;
pub mod discovery;
pub mod domain;
pub mod dwt;
pub mod etm;
pub mod etm_catalog;
pub mod etm_query;
pub mod hardware;
pub mod images;
pub mod identity;
pub mod inspection;
pub mod ntrace;
pub mod operations;
pub mod recorder;
pub mod recording;
pub mod request_ids;
pub mod resources;
pub mod results;
pub mod simulator;
pub use operations::{operations, Operation};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const PROTOCOL_MAJOR: u32 = 1;
pub const PROTOCOL_MINOR: u32 = 0;
pub const MAX_MESSAGE_BYTES: usize = 1_048_576;
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_TIMEOUT_MS: u64 = 300_000;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: String,
    pub op: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub scope: Option<Scope>,
    #[serde(default)]
    pub expected_state_revision: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub core_id: String,
    /// A saved register context from `context.open`. The inspection operations
    /// that accept it then answer for that context instead of the live core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DebugConfig {
    #[serde(default = "one")]
    pub config_schema_version: u32,
    pub mode: AttachMode,
    pub on_attach: AttachState,
    pub after: CloseState,
    /// Session-wide interrupt masking; auto masks only during stepping.
    #[serde(default)]
    pub mask_isr: MaskIsr,
    /// Target architecture; selects the GDB. Cortex-M when
    /// omitted, so existing configurations are unchanged.
    #[serde(default)]
    pub arch: Arch,
    pub probe: ProbeConfig,
    /// Present exactly when `probe.kind` is `simulator`: which simulator runs
    /// the target and how. Omitted for hardware probes, so older engines that
    /// reject unknown fields still accept hardware requests. Boxed: it is
    /// absent from every hardware request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulator: Option<Box<SimulatorConfig>>,
    pub cores: Vec<CoreConfig>,
    #[serde(default)]
    pub tools: Tools,
    /// Port zero requests a locally available consecutive endpoint range.
    #[serde(default)]
    pub port: u16,
    /// How a launch and a restart reset the target. Omit it for the way that is known
    /// for this chip. A chip that nobody has described is only reset with this, because
    /// the reset can reach cores that are not part of this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<ResetChoice>,
    /// Keep the memory of the chip on while its cores sleep. Without it, some chips give
    /// wrong bytes and no error then. It changes registers that the program uses too, and
    /// the chip can need more current. The capability `debug_during_sleep` of a core says
    /// whether its chip needs it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub debug_during_sleep: bool,
    /// Opt-in per-connection evidence. Omit to create no session recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording: Option<SessionRecording>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResetChoice {
    /// The name of the way: `system` is that of the chip, and `line` the reset line of the
    /// probe. No core asks for that one, and it reaches the whole board.
    #[schemars(length(min = 1, max = 64))]
    pub method: String,
    /// The ID of the core that asks the chip for the reset. With one core it can be
    /// omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub core: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionRecording {
    /// Parent directory; each target connection gets a new child directory.
    pub directory: PathBuf,
    /// Capture debugger-visible locals, arguments and unwound registers for each frame at pauses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_stack_frames: bool,
    /// Capture RTOS task inventory, saved stacks and frame summaries at each halt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rtos_tasks: bool,
    /// Retain enabled instruction trace captures in this session (ETM or N-Trace).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub instruction_trace: bool,
}
fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachMode {
    Attach,
    Launch,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachState {
    Halt,
    /// Leave every core as it is and only watch. No debugger is started, so nothing can
    /// be stepped, and no breakpoint can be set. The ELF of a core can be omitted, and
    /// then values are named by their address.
    Keep,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloseState {
    Run,
    Halt,
}
impl CloseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Halt => "halt",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MaskIsr {
    #[default]
    Auto,
    Off,
    On,
}
impl MaskIsr {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::On => "on",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Arch {
    /// Arm Cortex-M.
    #[default]
    CortexM,
    /// RISC-V.
    Riscv,
}
impl Arch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CortexM => "cortex-m",
            Self::Riscv => "riscv",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbeConfig {
    pub kind: ProbeKind,
    /// Empty only for a simulator, or for a probe that `location` names.
    pub serial: String,
    /// The place of the probe, as `probe.list` tells it, for one that has no serial or
    /// the same as another one. Or `tcp:HOST:PORT` for a probe in a network, which no
    /// list can show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 256))]
    pub location: Option<String>,
    /// The debug interface of a probe that has several, by its number. Without it, the
    /// fastest one is taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<u32>,
    /// How the probe talks to the chip: `swd` or `jtag`. Without it, SWD, and JTAG for a
    /// RISC-V hart. The board has to connect the pins, and SWO has none of its own on JTAG.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<WireProtocol>,
    /// Bits of the instruction register of every device on the JTAG chain, counted from
    /// TDO. It is only needed when the chain does not show them, and the error then says
    /// so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 1024), inner(range(min = 1, max = 1024)))]
    pub jtag_chain: Option<Vec<u32>>,
    /// The name that SEGGER has for the chip. Files can have it, and nothing needs it.
    #[serde(default)]
    pub device: Option<String>,
    /// The folder of SEGGER's software, for a J-Link that works through it. Without it, the
    /// usual places are searched.
    #[serde(default)]
    pub jlink_dir: Option<PathBuf>,
    #[serde(default)]
    pub speed_khz: Option<u32>,
    /// Board adapter for targets whose debug transport is not directly on
    /// the probe's JTAG pins (for example a soft core behind an FPGA TAP).
    /// Detected when omitted, as far as the probe says what the board is. A bus
    /// that only some designs of the board have is not used then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[a-z0-9-]+$"))]
    pub board: Option<String>,
}

/// The wires between a probe and a chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WireProtocol {
    Swd,
    Jtag,
}

impl ProbeConfig {
    /// Whether the settings of the wires fit together.
    pub fn check_wires(&self) -> Result<()> {
        let Some(chain) = &self.jtag_chain else {
            return Ok(());
        };
        let why = if self.protocol != Some(WireProtocol::Jtag) {
            "probe.jtag_chain needs probe.protocol jtag"
        } else if !(1..=1024).contains(&chain.len())
            || chain.iter().any(|bits| !(1..=1024).contains(bits))
        {
            "probe.jtag_chain has one length for each device, from 1 to 1024 bits"
        } else {
            return Ok(());
        };
        Err(Error::new("bad_arguments", why))
    }

    /// One certain probe has to be meant.
    pub fn is_pinned(&self) -> bool {
        let is_clean = |text: &str, longest| {
            !text.is_empty() && text.len() <= longest && !text.chars().any(char::is_control)
        };
        match &self.location {
            Some(at) => {
                is_clean(at, 256) && (self.serial.is_empty() || is_clean(&self.serial, 128))
            }
            None => is_clean(&self.serial, 128),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProbeKind {
    Stlink,
    Jlink,
    /// Probes with the protocol of Arm: DAPLink, MCU-Link and many others, also on boards.
    Cmsisdap,
    /// Cables and boards with an FTDI chip that has an MPSSE (FT2232H, FT4232H and others).
    Ftdi,
    /// An external MCU simulator that serves GDB RSP and side channels for memory,
    /// profile and SWO. Which simulator, and how it is run, comes from
    /// `DebugConfig.simulator`; no probe serial is involved.
    Simulator,
}
impl ProbeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stlink => "stlink",
            Self::Jlink => "jlink",
            Self::Cmsisdap => "cmsisdap",
            Self::Ftdi => "ftdi",
            Self::Simulator => "simulator",
        }
    }
}

/// How to run an external MCU simulator for this session. Vendor specifics
/// (command line, readiness, channel dialect) come from the provider's
/// descriptor shipped with the engine; this block holds only what differs per
/// machine and per project.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SimulatorConfig {
    /// Provider descriptor id, as `simulator.providers` lists it.
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[a-z0-9-]+$"))]
    pub provider: String,
    /// The simulator executable on this machine.
    pub executable: PathBuf,
    /// MCU model name, as the provider's model list spells it.
    #[schemars(length(min = 1, max = 64))]
    pub mcu: String,
    /// Optional board/scenario file the provider wires the MCU into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<PathBuf>,
    /// Environment the simulator needs (for example a Python library path).
    /// Merged over the engine's environment at spawn.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Virtual seconds the simulator may run before it stops on its own.
    /// Omitted: the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 86_400))]
    pub timeout_seconds: Option<u32>,
    /// Address of the vector table the reset uses, for an image that holds
    /// more than one (a bootloader with its application, Secure with
    /// Non-secure) or whose table the engine cannot locate on its own. Word 1
    /// there is the reset address a launch is checked against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 4_294_967_295u64))]
    pub vector_table: Option<u64>,
    /// The provider's launch options (`simulator.providers` lists them) by
    /// id, on or off. An option not named here takes its descriptor default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(length(max = 16))]
    pub options: BTreeMap<String, bool>,
}
impl SimulatorConfig {
    /// The schema's bounds, checked at runtime so a malformed block is
    /// `bad_arguments` before any provider or capability decision.
    pub fn validate(&self) -> Result<()> {
        simulator::provider_id(&self.provider)?;
        simulator::executable(&self.executable)?;
        if self.mcu.is_empty() || self.mcu.len() > 64 || self.mcu.chars().any(char::is_control) {
            return Err(Error::new(
                "bad_arguments",
                "simulator.mcu must be 1..64 characters without control characters",
            ));
        }
        if let Some(board) = &self.board {
            simulator::executable(board).map_err(|_| {
                Error::new(
                    "bad_arguments",
                    "simulator.board must be a path without control characters when present",
                )
            })?;
        }
        simulator::environment(&self.env)?;
        if self
            .vector_table
            .is_some_and(|address| address > u64::from(u32::MAX) || address % 4 != 0)
        {
            return Err(Error::new(
                "bad_arguments",
                "simulator.vector_table must be a word-aligned 32-bit address",
            ));
        }
        if self
            .timeout_seconds
            .is_some_and(|seconds| !(1..=86_400).contains(&seconds))
        {
            return Err(Error::new(
                "bad_arguments",
                "simulator.timeout_seconds must be 1..86400",
            ));
        }
        if self.options.len() > 16 {
            return Err(Error::new(
                "bad_arguments",
                "simulator.options names at most 16 options",
            ));
        }
        for id in self.options.keys() {
            simulator::provider_id(id).map_err(|_| {
                Error::new(
                    "bad_arguments",
                    "simulator.options ids are 1..64 characters of a-z, 0-9 and -",
                )
            })?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    /// The place of the core, as `target.scan` tells it, or `default` for the only one.
    pub id: String,
    /// Expected CPUID from discovery. The core has to have it.
    /// One `default` endpoint may omit it (or give 0): the CPUID read from the
    /// attached core is then accepted and reported as this core's identity.
    #[serde(default)]
    pub cpuid: u32,
    /// Convenient single-image form; mutually exclusive with images/primary_image.
    pub elf: Option<PathBuf>,
    #[serde(default)]
    #[schemars(length(max = 16))]
    pub images: Vec<images::ImageConfig>,
    pub primary_image: Option<String>,
    #[serde(default)]
    pub launch: LaunchPolicy,
    /// Breakpoints installed on the halted core at open, before any launch runs it, so code that
    /// runs once at boot (a secure world's main, a bootloader) can be stopped in. Each is what
    /// `breakpoint.add` takes; the open result says per core what became of each one, and the
    /// installed points are listed and removed like any other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub breakpoints: Vec<operations::Breakpoint>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchPolicy {
    #[default]
    Reset,
    Run,
    RunTo {
        symbol: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
        image_id: Option<String>,
    },
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Tools {
    pub gdb: Option<PathBuf>,
    /// The program that owns the probe, `bkpt-probe-host`. Without it the one that
    /// `BKPT_PROBE_HOST` names is used, else the one beside the engine.
    pub probe_host: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Script {
    pub script_version: u32,
    pub after: CloseState,
    pub steps: Vec<Step>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub op: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub scope: Option<Scope>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub expect: Option<Expectation>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Expectation {
    pub path: String,
    pub equals: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Error {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}
impl Error {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }
    pub fn detail(mut self, value: Value) -> Self {
        self.details = Some(value);
        self
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

impl Request {
    pub fn deadline_ms(&self) -> Result<u64> {
        let ms = self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(1..=MAX_TIMEOUT_MS).contains(&ms) {
            return Err(Error::new(
                "bad_arguments",
                "timeout_ms must be between 1 and 300000",
            ));
        }
        if self.id.is_empty() || self.id.len() > 128 || self.op.is_empty() {
            return Err(Error::new(
                "bad_arguments",
                "A request needs an id (1..128 bytes) and an operation",
            ));
        }
        Ok(ms)
    }
}

pub fn hello() -> Value {
    json!({"type":"hello", "protocol":{"major":PROTOCOL_MAJOR,"minor":PROTOCOL_MINOR},
        "toolkit":env!("CARGO_PKG_VERSION"), "max_message_bytes":MAX_MESSAGE_BYTES})
}

/// Everything in one document. The schema of a result is in `results` only, and its
/// operation points to it, so that the document stays below [`MAX_MESSAGE_BYTES`].
pub fn schemas() -> Value {
    let mut operations = operations();
    for operation in &mut operations {
        let name = operation["name"]
            .as_str()
            .expect("every operation has a name");
        operation["result"] = json!({"$ref": format!("#/results/{name}")});
    }
    json!({"request":schema_for!(Request),"debug_config":schema_for!(DebugConfig),
        "script":schema_for!(Script),"error":schema_for!(Error),"response":results::envelope_schema(),
        "hello":schema_for!(results::Hello),"events":results::event_schemas(),
        "operations":operations,"results":results::result_schemas()})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unknown_config_and_modes() {
        let base = json!({"mode":"attach","on_attach":"halt","after":"run",
            "probe":{"kind":"stlink","serial":"p"},"cores":[]});
        assert!(serde_json::from_value::<DebugConfig>(base.clone()).is_ok());
        let mut launch = base.clone();
        launch["mode"] = json!("launch");
        assert!(serde_json::from_value::<DebugConfig>(launch.clone()).is_ok());
        launch["mode"] = json!("invented");
        assert!(serde_json::from_value::<DebugConfig>(launch).is_err());
        let mut typo = base;
        typo["corse"] = json!([]);
        assert!(serde_json::from_value::<DebugConfig>(typo).is_err());
    }
    #[test]
    fn deadlines_are_bounded_and_schema_has_core_identity() {
        let mut r: Request = serde_json::from_value(json!({"id":"1","op":"run.pause"})).unwrap();
        assert_eq!(r.deadline_ms().unwrap(), DEFAULT_TIMEOUT_MS);
        r.timeout_ms = Some(0);
        assert!(r.deadline_ms().is_err());
        assert!(schemas().to_string().contains("cpuid"));
    }
}
