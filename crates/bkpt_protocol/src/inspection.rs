// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed symbol catalog, scalar interpretation and address resolution.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScalarType {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
}
impl ScalarType {
    pub fn bytes(self) -> u32 {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U64 | Self::I64 => 8,
            _ => 4,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::F32 => "f32",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Scalar {
    /// Numeric approximation for plotting. Use `exact` to display 64-bit integers.
    pub value: f64,
    pub r#type: ScalarType,
    /// Lossless decimal representation, including values outside f64's integer range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolsList {
    #[serde(default)]
    #[schemars(length(max = 1024))]
    pub filter: String,
    pub image_id: Option<String>,
    #[serde(default)]
    #[schemars(range(max = 250000))]
    pub offset: u32,
    #[serde(default = "limit")]
    #[schemars(range(min = 1, max = 512))]
    pub limit: u32,
}
fn limit() -> u32 {
    128
}
/// Half-open, instruction-aligned range in an ELF's linked address space.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ElfRange {
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,16}$"))]
    pub start: String,
    #[schemars(regex(pattern = r"^0x[0-9a-fA-F]{1,16}$"))]
    pub end: String,
}

impl ElfRange {
    pub fn bounds(&self) -> crate::Result<(u64, u64)> {
        let address = |s: &str| {
            s.strip_prefix("0x")
                .filter(|s| s.len() <= 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                .ok_or_else(|| crate::Error::new("bad_arguments", "Expected an ELF hex address"))
        };
        Ok((address(&self.start)?, address(&self.end)?))
    }
}

/// Decode linked bytes without opening a debug session.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ElfDisassemble {
    #[schemars(length(min = 1, max = 4096))]
    pub elf: String,
    #[schemars(length(min = 1, max = 32))]
    pub ranges: Vec<ElfRange>,
}

impl ElfDisassemble {
    pub fn validate(&self) -> crate::Result<()> {
        let mut remaining = 4096;
        let mut previous = 0;
        if self.elf.is_empty()
            || self.elf.len() > 4096
            || self.elf.chars().any(char::is_control)
            || !(1..=32).contains(&self.ranges.len())
        {
            return Err(crate::Error::new(
                "bad_arguments",
                "Provide an ELF path and 1 to 32 code ranges",
            ));
        }
        for range in &self.ranges {
            let (start, end) = range.bounds()?;
            if start < previous || end <= start || end - start > remaining {
                return Err(crate::Error::new(
                    "bad_arguments",
                    "ELF ranges must be sorted, disjoint and total 1 to 4096 bytes per page",
                ));
            }
            remaining -= end - start;
            previous = end;
        }
        Ok(())
    }
}

/// One page of symbols read from an ELF file. No session, probe or target is used.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ElfSymbols {
    #[schemars(length(min = 1, max = 4096))]
    pub elf: String,
    #[serde(default)]
    #[schemars(length(max = 1024))]
    pub filter: String,
    #[serde(default)]
    #[schemars(range(max = 250000))]
    pub offset: u32,
    #[serde(default = "limit")]
    #[schemars(range(min = 1, max = 512))]
    pub limit: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
    #[schemars(length(min = 1, max = 4096))]
    pub name: String,
    pub image_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Symbol {
    pub name: String,
    pub address: u32,
    pub size: u64,
    pub r#type: String,
    pub image_id: String,
    pub elf: PathBuf,
    pub function: bool,
    /// The ELF section holding the symbol, without its leading dot (`data`, `bss`,
    /// `rodata`, `text`). Absent for a linker address marker, which has no storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Symbols {
    #[schemars(length(max = 512))]
    pub symbols: Vec<Symbol>,
    pub total: u32,
    pub offset: u32,
    pub next_offset: Option<u32>,
    pub source_revision: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FileSymbols {
    #[schemars(length(max = 512))]
    pub symbols: Vec<Symbol>,
    pub total: u32,
    pub offset: u32,
    pub next_offset: Option<u32>,
    /// Resolved path of the file that was read.
    pub elf: PathBuf,
    /// Content identity of that file. Pages with different identities belong to different builds.
    pub elf_identity: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SymbolResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection: Option<crate::results::InspectionFrame>,
    pub symbol: Option<Symbol>,
    pub value: Option<String>,
    pub r#type: Option<String>,
    pub address: Option<u32>,
    pub size: Option<u32>,
    pub image_id: Option<String>,
    pub source_revision: u64,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AddressMode {
    #[default]
    Auto,
    Address,
    Pointer,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveAddress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 127))]
    pub frame: Option<u32>,
    pub expression: String,
    pub image_id: Option<String>,
    #[serde(default)]
    pub mode: AddressMode,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Address {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection: Option<crate::results::InspectionFrame>,
    pub address: u32,
    pub size: Option<u32>,
    pub image_id: Option<String>,
    pub symbol: Option<Symbol>,
    pub source_revision: u64,
}
pub fn validate_list(a: &SymbolsList) -> crate::Result<()> {
    crate::operations::image_id(a.image_id.as_deref())?;
    if a.filter.len() > 1024
        || a.filter.chars().any(char::is_control)
        || a.offset > 250000
        || !(1..=512).contains(&a.limit)
    {
        return Err(crate::Error::new(
            "bad_arguments",
            "Symbol pages need a filter up to 1024 bytes, offset <=250000 and limit 1..512",
        ));
    }
    Ok(())
}
pub fn validate_file(a: &ElfSymbols) -> crate::Result<()> {
    if a.elf.is_empty()
        || a.elf.len() > 4096
        || a.elf.chars().any(char::is_control)
        || a.filter.len() > 1024
        || a.filter.chars().any(char::is_control)
        || a.offset > 250000
        || !(1..=512).contains(&a.limit)
    {
        return Err(crate::Error::new(
            "bad_arguments",
            "ELF symbol pages need an ELF path up to 4096 bytes, a filter up to 1024 bytes, offset <=250000 and limit 1..512",
        ));
    }
    Ok(())
}
/// Static memory analysis of an ELF file, optionally refined by its GNU ld MAP file.
/// No session, probe or target is used.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ElfMemory {
    #[schemars(length(min = 1, max = 4096))]
    pub elf: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 4096))]
    pub map: Option<String>,
}
/// Rows listed per collection; totals and counts always cover the whole file.
pub const MEMORY_LIST_LIMIT: usize = 4096;
pub const MEMORY_REGION_LIMIT: usize = 256;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MemoryCategory {
    Flash,
    Ram,
    Debug,
    Other,
}
impl From<&str> for MemoryCategory {
    fn from(name: &str) -> Self {
        match name {
            "flash" => Self::Flash,
            "ram" => Self::Ram,
            "debug" => Self::Debug,
            _ => Self::Other,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ElfSection {
    pub name: String,
    pub address: String,
    pub size: u64,
    pub category: MemoryCategory,
    /// Initialized data: stored in flash and copied to RAM at startup, so it counts in both totals.
    pub runtime_ram: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MapRegion {
    pub name: String,
    pub origin: String,
    pub length: u64,
    pub attributes: String,
    pub used: u64,
    pub free: u64,
    pub percent_used: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MapSection {
    pub name: String,
    pub address: String,
    pub size: u64,
    /// The memory region holding this output section; empty when none does.
    pub region_name: String,
    pub category: MemoryCategory,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DiscardedSection {
    pub section_name: String,
    pub size: u64,
    pub object_file: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LinkerMap {
    pub file_path: String,
    pub flash_capacity: u64,
    pub ram_capacity: u64,
    /// Every discarded input section with a size, including those not listed.
    pub discarded_count: u64,
    pub discarded_total_bytes: u64,
    #[schemars(length(max = 256))]
    pub memory_regions: Vec<MapRegion>,
    /// Output sections by address.
    #[schemars(length(max = 4096))]
    pub sections: Vec<MapSection>,
    /// Largest first.
    #[schemars(length(max = 4096))]
    pub discarded_sections: Vec<DiscardedSection>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MemoryLayout {
    pub elf: String,
    /// Berkeley `size` buckets and their sum.
    pub text: u64,
    pub data: u64,
    pub bss: u64,
    pub total: u64,
    /// Totals by where a section lives; initialized data counts in flash and in RAM.
    pub flash_used: u64,
    pub ram_used: u64,
    pub other: u64,
    pub debug: u64,
    pub overall: u64,
    /// Every non-empty section in file order.
    #[schemars(length(max = 4096))]
    pub sections: Vec<ElfSection>,
    pub has_map_data: bool,
    /// A list reached its bound; totals and counts still cover the whole file.
    pub truncated: bool,
    pub map: Option<LinkerMap>,
}
pub fn validate_memory(a: &ElfMemory) -> crate::Result<()> {
    let path = |p: &str| !p.is_empty() && p.len() <= 4096 && !p.chars().any(char::is_control);
    if !path(&a.elf) || a.map.as_deref().is_some_and(|m| !path(m)) {
        return Err(crate::Error::new(
            "bad_arguments",
            "Memory analysis needs an ELF path, and optionally a MAP path, of 1..4096 bytes without control characters",
        ));
    }
    Ok(())
}
pub fn validate_info(a: &SymbolInfo) -> crate::Result<()> {
    if a.frame.is_some_and(|f| f > 127) {
        return Err(crate::Error::new(
            "bad_arguments",
            "Frame must be in 0..127",
        ));
    }
    crate::operations::image_id(a.image_id.as_deref())?;
    crate::operations::inspection_expression(&a.name)
}
pub fn validate_address(a: &ResolveAddress) -> crate::Result<()> {
    if a.frame.is_some_and(|f| f > 127) {
        return Err(crate::Error::new(
            "bad_arguments",
            "Frame must be in 0..127",
        ));
    }
    crate::operations::image_id(a.image_id.as_deref())?;
    crate::operations::inspection_expression(&a.expression)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampled_integers_retain_exact_values_beyond_plot_precision() {
        for (kind, exact) in [("u64", "18446744073709551615"), ("i64", "-9223372036854775808")] {
            let scalar: Scalar = serde_json::from_value(serde_json::json!({
                "type": kind, "value": exact.parse::<f64>().unwrap(), "exact": exact,
            })).unwrap();
            assert_eq!(scalar.r#type.bytes(), 8);
            assert_eq!(scalar.r#type.name(), kind);
            assert_eq!(scalar.exact.as_deref(), Some(exact));
            assert_eq!(serde_json::to_value(scalar).unwrap()["exact"], exact);
        }
        let previous: Scalar = serde_json::from_value(serde_json::json!({
            "type": "u32", "value": 42.0,
        })).unwrap();
        assert!(previous.exact.is_none());
    }
}
