// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded, session-independent N-Trace capture and retained decoding contracts.
use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    /// BKPT-One `bkpt_ntrace`: the board's FTDI JTAG driven directly (MPSSE),
    /// through the MDM V BSCAN tunnel. No vendor server or Python.
    FtdiMpsse,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub backend: Backend,
    /// BKPT-One `bkpt_ntrace` executable. Default: `BKPT_NTRACE_TOOL`, then
    /// beside this binary, then PATH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<PathBuf>,
    /// FTDI base serial of the board (channel letter not included).
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9]+$"))]
    pub serial: String,
    #[schemars(range(min = 1, max = 60000))]
    pub duration_ms: u32,
    /// JTAG TCK in Hz; the tool clamps to the probe's range. Default 30 MHz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 92, max = 30000000))]
    pub tck_hz: Option<u32>,
    /// Core-clock timestamps in every trace message. Default true; false
    /// saves about 20 percent of trace bandwidth and loses exact time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<bool>,
    /// A new directory. Existing output is never replaced.
    pub output: PathBuf,
    /// Matching immutable code image, frozen before capture when supplied.
    pub elf: Option<PathBuf>,
    pub decoder: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Decode {
    /// Directory returned by ntrace.capture, including capture.json and trace.bin.
    pub capture: PathBuf,
    /// New JSONL file; existing files are never replaced.
    pub output: PathBuf,
    pub decoder: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cleanup {
    pub probe_released: bool,
    pub trace_controls_released: bool,
    pub port_closed: bool,
}
impl Cleanup {
    pub fn complete(&self) -> bool {
        self.probe_released && self.trace_controls_released && self.port_closed
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub bytes: u64,
    pub packets: u64,
    pub diagnostics: u64,
    pub warnings: u64,
    pub unsupported_packets: u64,
    pub trace_loss_packets: u64,
    pub partial_start: bool,
    pub packet_decode_complete: bool,
    pub instruction_reconstruction: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconstruction: Option<Reconstruction>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reconstruction {
    /// Retired instructions, including repeats of collapsed self-loops.
    pub instructions: u64,
    /// Of `instructions`, those retired by self-jump loops (idle loops) that
    /// were reported as one `instruction` row with a `repeat` count.
    #[serde(default)]
    pub repeated_instructions: u64,
    pub conditional_branches: u64,
    pub calls: u64,
    pub returns: u64,
    pub unmatched_returns: u64,
    pub stack_resets: u64,
    pub source_mapped_instructions: u64,
    pub packets_before_sync: u64,
    pub gaps: u64,
    pub errors: u64,
    pub synchronized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Decoded {
    pub capture: PathBuf,
    pub output: PathBuf,
    pub summary: Summary,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Captured {
    pub backend: Backend,
    pub capture: PathBuf,
    pub cleanup: Cleanup,
    pub decoded: Decoded,
}

fn path(value: &Path) -> Result<()> {
    let s = value.to_string_lossy();
    if s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control) {
        Err(Error::new(
            "bad_arguments",
            "N-Trace paths need 1..4096 bytes without control characters",
        ))
    } else {
        Ok(())
    }
}
pub fn validate_capture(a: &Capture) -> Result<()> {
    for p in [&a.output]
        .into_iter()
        .chain(a.tool.iter())
        .chain(a.elf.iter())
        .chain(a.decoder.iter())
    {
        path(p)?;
    }
    if a.serial.is_empty()
        || a.serial.len() > 64
        || !a.serial.bytes().all(|c| c.is_ascii_alphanumeric())
        || !(1..=60000).contains(&a.duration_ms)
        || a.tck_hz.is_some_and(|t| !(92..=30_000_000).contains(&t))
    {
        return Err(Error::new(
            "bad_arguments",
            "N-Trace requires an exact alphanumeric serial, duration_ms 1..60000 and tck_hz 92..30000000",
        ));
    }
    Ok(())
}
pub fn validate_decode(a: &Decode) -> Result<()> {
    path(&a.capture)?;
    path(&a.output)?;
    if let Some(p) = &a.decoder {
        path(p)?;
    }
    Ok(())
}
