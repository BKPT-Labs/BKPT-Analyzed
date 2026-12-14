// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded discovery of persisted ETM recordings, independent of target sessions.
use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Directories or explicit recording paths. No implicit workspace/cache scan.
    #[schemars(length(min = 1, max = 16))]
    pub roots: Vec<PathBuf>,
    #[serde(default = "limit")]
    #[schemars(range(min = 1, max = 256))]
    pub limit: u32,
    #[serde(default = "entries")]
    #[schemars(range(min = 1, max = 10000))]
    pub max_entries: u32,
    #[serde(default = "depth")]
    #[schemars(range(max = 8))]
    pub max_depth: u32,
}
fn limit() -> u32 {
    100
}
fn entries() -> u32 {
    4096
}
fn depth() -> u32 {
    4
}
pub fn validate(a: &Request) -> Result<()> {
    if a.roots.is_empty()
        || a.roots.len() > 16
        || a.roots.iter().any(|p| {
            let s = p.to_string_lossy();
            s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control)
        })
        || !(1..=256).contains(&a.limit)
        || !(1..=10000).contains(&a.max_entries)
        || a.max_depth > 8
        || serde_json::to_vec(a).map_or(true, |bytes| bytes.len() > 16 * 1024)
    {
        return Err(Error::new("bad_arguments", "ETM catalog requires 1..16 paths of 1..4096 bytes, limit 1..256, max_entries 1..10000 and max_depth 0..8; serialized arguments must fit 16 KiB"));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    Unsupported,
    Invalid,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Recording {
    /// Canonical absolute directory accepted by etm.query, or unsupported file.
    pub path: PathBuf,
    pub name: String,
    pub mtime_ms: Option<u64>,
    /// Recording database size, not a recursive directory total.
    pub size_bytes: Option<u64>,
    pub has_etmcap: bool,
    pub has_va: Option<bool>,
    pub status: Status,
    pub error: Option<Error>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PathError {
    pub path: PathBuf,
    pub error: Error,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Response {
    #[schemars(length(max = 256))]
    pub recordings: Vec<Recording>,
    pub truncated: bool,
    #[schemars(range(max = 10000))]
    pub visited_entries: u32,
    #[schemars(length(max = 32))]
    pub errors: Vec<PathError>,
}
