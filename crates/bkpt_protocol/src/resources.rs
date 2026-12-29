// SPDX-License-Identifier: GPL-3.0-or-later
//! Who has the comparators of a core in this session. What somebody else has set is only
//! named when the owner of the target has seen it.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Slot {
    #[schemars(range(max = 126))]
    pub slot: u32,
    #[schemars(length(min = 1, max = 32))]
    pub owner: String,
    #[schemars(length(min = 1, max = 32))]
    pub purpose: String,
    #[schemars(length(min = 1, max = 16))]
    pub access: String,
    #[schemars(regex(pattern = "^0x[0-9a-fA-F]{8}$"))]
    pub address: String,
    /// The bytes that are watched. With a pair of comparators this is any number, and
    /// both of them are in the list with the whole range.
    #[schemars(range(min = 1))]
    pub size: u32,
    #[schemars(range(max = 100))]
    pub priority: u32,
    #[schemars(length(min = 1, max = 16))]
    pub lifetime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 47))]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Fpb {
    #[schemars(range(max = 15))]
    pub revision: u32,
    #[schemars(range(max = 127))]
    pub total: u32,
    #[schemars(range(max = 127))]
    pub used: u32,
    #[schemars(range(max = 127))]
    pub free: u32,
    #[schemars(length(max = 127))]
    pub slots: Vec<Slot>,
    /// Comparators that somebody else has set, for example the program itself. They
    /// count as `free` in this ledger, and nobody here changes them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 127))]
    pub foreign: Vec<u32>,
    /// Why nobody could count the comparators. Then `total` is no proof that there are
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncounted: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Dwt {
    #[schemars(range(max = 15))]
    pub total: u32,
    #[schemars(range(max = 15))]
    pub used: u32,
    #[schemars(range(max = 15))]
    pub free: u32,
    #[serde(alias = "haltUsed")]
    #[schemars(range(max = 15))]
    pub halt_used: u32,
    #[serde(alias = "traceUsed")]
    #[schemars(range(max = 4))]
    pub trace_used: u32,
    #[serde(alias = "traceAddressable")]
    #[schemars(range(max = 4))]
    pub trace_addressable: u32,
    #[schemars(length(max = 15))]
    pub slots: Vec<Slot>,
    /// The same as for `fpb`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 15))]
    pub foreign: Vec<u32>,
    /// The same as for `fpb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncounted: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Resources {
    #[schemars(extend("const" = 1))]
    pub schema: u32,
    pub generation: u32,
    pub fpb: Fpb,
    pub dwt: Dwt,
}
