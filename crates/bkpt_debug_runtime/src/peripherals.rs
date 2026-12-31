// SPDX-License-Identifier: GPL-3.0-or-later
//! SVD identity and read policy come from Toolkit, never from a view-side parser.
use crate::{ScalarType, SymbolWatch, WatchSource};
pub use bkpt_client::protocol::results::SvdRegister;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) fn same_svd_path(left: &Path, right: &Path) -> bool {
    if left == right { return true; }
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::path::{Component, Prefix};
        let same_name = |left: &OsStr, right: &OsStr| {
            left.as_encoded_bytes().eq_ignore_ascii_case(right.as_encoded_bytes())
        };
        let left = left.components();
        let right = right.components();
        left.clone().count() == right.clone().count() && left.zip(right).all(|(left, right)| match (left, right) {
            (Component::Prefix(left), Component::Prefix(right)) => match (left.kind(), right.kind()) {
                (Prefix::Disk(left) | Prefix::VerbatimDisk(left), Prefix::Disk(right) | Prefix::VerbatimDisk(right)) => left.eq_ignore_ascii_case(&right),
                (Prefix::UNC(left_server, left_share) | Prefix::VerbatimUNC(left_server, left_share),
                 Prefix::UNC(right_server, right_share) | Prefix::VerbatimUNC(right_server, right_share)) =>
                    same_name(left_server, right_server) && same_name(left_share, right_share),
                _ => false,
            },
            (Component::Normal(left), Component::Normal(right)) => same_name(left, right),
            _ => left == right,
        })
    }
    #[cfg(not(windows))]
    false
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeripheralWatch {
    pub svd_identity: String,
    pub peripheral: String,
    pub register: String,
    pub address: u64,
    pub size_bits: u32,
    pub access: String,
    pub read_safe: bool,
    #[serde(default, skip_serializing)]
    pub allow_watchpoint_reads: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeripheralCatalog {
    pub role: bkpt_debug_model::config::CoreRole,
    pub path: PathBuf,
    pub generation: u64,
    pub filter: String,
    pub loading: bool,
    pub registers: Vec<SvdRegister>,
    pub error: Option<String>,
}

impl SymbolWatch {
    pub(crate) fn matches_intent(&self, other: &Self) -> bool {
        if self == other { return true; }
        // The content of its SVD identifies a register. The path only says how the file was
        // reached, and links or `..` give the same file more than one, on every system.
        if self.peripheral.is_none() { return false; }
        let mut normalized = other.clone();
        normalized.elf = self.elf.clone();
        self == &normalized
    }

    pub fn from_peripheral(row: &SvdRegister) -> Result<Self, String> {
        let metadata = row
            .metadata
            .as_ref()
            .ok_or("Register metadata is unavailable")?;
        let address = row
            .address
            .as_deref()
            .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
            .ok_or("Register address is unavailable")?;
        let scalar = match metadata.size_bits {
            8 => ScalarType::U8,
            16 => ScalarType::U16,
            32 => ScalarType::U32,
            _ => return Err("Register monitoring needs an 8, 16 or 32 bit register".into()),
        };
        Ok(Self {
            rtos: None,
            image: "SVD".into(),
            name: format!("{}.{}", row.peripheral, row.register),
            elf: metadata.svd.clone(),
            scalar: Some(scalar),
            interval_ms: 100, event_interval_ms: 50,
            enabled: true,
            source: WatchSource::Poll,
            graph: false,
            peripheral: Some(PeripheralWatch {
                svd_identity: metadata.svd_identity.clone(),
                peripheral: row.peripheral.clone(),
                register: row.register.clone(),
                address,
                size_bits: metadata.size_bits,
                access: metadata.access.clone(),
                read_safe: row.error.is_none()
                    && !row.requires_consent
                    && metadata.read_actions.is_empty(),
                allow_watchpoint_reads: false,
            }),
        })
    }
    pub fn read_safe(&self) -> bool {
        self.peripheral.as_ref().is_none_or(|p| p.read_safe)
    }
    pub fn matches_value(&self, value: &bkpt_client::protocol::results::SampleValue) -> bool {
        if let Some(binding) = &self.rtos {
            return value.symbol.is_none() && value.peripheral.is_none()
                && binding.slot.as_ref().is_none_or(|s| value.label.as_deref() == Some(crate::rtos::range_label(&s.name)))
                && crate::rtos::parse_address(&value.address) == Some(binding.address)
                && value.length == 4;
        }
        match (&self.peripheral, &value.peripheral, &value.symbol) {
            (Some(expected), Some(actual), None) => {
                expected.svd_identity == actual.svd_identity
                    && same_svd_path(&self.elf, &actual.svd)
                    && expected.peripheral == actual.peripheral
                    && expected.register == actual.register
                    && expected.size_bits == actual.size_bits
            }
            (None, None, Some(symbol)) => self.name == symbol.name && self.image == symbol.image_id,
            _ => false,
        }
    }
}

impl WatchSource {
    pub fn hardware(self) -> bool {
        matches!(self, Self::DataWrite | Self::DataRead | Self::DataAccess)
    }
}

#[cfg(all(test, windows))]
mod path_tests {
    use super::*;

    #[test]
    fn svd_path_comparison_accepts_verbatim_spelling_without_accessing_files() {
        assert!(same_svd_path(Path::new(r"C:\fixtures\chip.svd"), Path::new(r"\\?\C:\fixtures\chip.svd")));
        assert!(same_svd_path(Path::new(r"\\server\fixtures\chip.svd"), Path::new(r"\\?\UNC\server\fixtures\chip.svd")));
        assert!(same_svd_path(Path::new(r"c:/Fixtures/Chip.svd"), Path::new(r"\\?\C:\fixtures\chip.SVD")));
        assert!(same_svd_path(Path::new(r"\\SERVER\Fixtures\Chip.svd"), Path::new(r"\\?\UNC\server\fixtures\chip.SVD")));
        assert!(!same_svd_path(Path::new(r"C:\fixtures\chip.svd"), Path::new(r"\\?\D:\fixtures\chip.svd")));
        assert!(!same_svd_path(Path::new(r"C:\fixtures\chip.svd"), Path::new(r"\\?\C:\other\chip.svd")));
        assert!(!same_svd_path(Path::new(r"C:\fixtures\chip.svd"), Path::new(r"\\?\C:\fixtures\chip.svd\extra")));
        assert!(!same_svd_path(Path::new(r"C:\fixtures\chip.svd\extra"), Path::new(r"\\?\C:\fixtures\chip.svd")));
        assert!(!same_svd_path(Path::new(r"\\server\other\chip.svd"), Path::new(r"\\?\UNC\server\fixtures\chip.svd")));
    }
}
