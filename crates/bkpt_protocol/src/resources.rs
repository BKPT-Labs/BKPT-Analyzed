// SPDX-License-Identifier: GPL-3.0-or-later
//! Native session allocation ledger, not a survey of foreign comparator state.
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
    #[schemars(extend("enum" = [1, 2, 4, 8, 16, 32]))]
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
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Resources {
    #[schemars(extend("const" = 1))]
    pub schema: u32,
    pub generation: u32,
    pub fpb: Fpb,
    pub dwt: Dwt,
}
