// SPDX-License-Identifier: GPL-3.0-or-later
//! Streamed DWT watches use the native/Debug configuration vocabulary.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Function {
    #[serde(rename = "data-rw")]
    DataRw,
    #[serde(rename = "data-r")]
    DataR,
    #[serde(rename = "data-w")]
    DataW,
    #[serde(rename = "pc")]
    Pc,
    #[serde(rename = "address")]
    Address,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    #[schemars(length(min = 1, max = 10))]
    pub addr: String,
    #[schemars(extend("enum" = [1, 2, 4]))]
    pub size: u8,
    pub function: Function,
    #[serde(default)]
    pub pc: bool,
    #[serde(default)]
    #[schemars(length(max = 47))]
    pub name: String,
}
impl Watch {
    pub fn address(&self) -> Option<u32> {
        self.addr
            .strip_prefix("0x")
            .or_else(|| self.addr.strip_prefix("0X"))
            .and_then(|s| u32::from_str_radix(s, 16).ok())
    }
    pub fn valid(&self) -> bool {
        matches!(self.size, 1 | 2 | 4)
            && self.addr.len() <= 10
            && self
                .address()
                .is_some_and(|a| a % u32::from(self.size) == 0)
            && self.name.len() <= 47
            && !self.name.chars().any(char::is_control)
            && (!self.pc
                || matches!(
                    self.function,
                    Function::DataRw | Function::DataR | Function::DataW
                ))
    }
}
/// Native applied mapping, including an explicit logical-watch to comparator map.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AppliedWatch {
    #[serde(flatten)]
    pub watch: Watch,
    #[schemars(range(max = 3))]
    pub comparator: u8,
    pub hw_function: Option<Function>,
    pub host_filter: Option<String>,
}
