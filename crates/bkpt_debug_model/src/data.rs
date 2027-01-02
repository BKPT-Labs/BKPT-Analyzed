// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded presentation values, independent of Toolkit wire types and GPUI.
use crate::Variable;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SourceLocation {
    pub path: String,
    pub line: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct StackFrame {
    pub level: u32,
    pub address: String,
    pub function: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation: Option<Box<FramePresentation>>,
    pub source: Option<SourceLocation>,
    pub image_id: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FramePresentation {
    pub display_name: String,
    pub classification: String,
    pub provenance: String,
    pub language: String,
}
impl StackFrame {
    pub fn display_name(&self) -> &str {
        self.presentation.as_ref().map_or(&self.function, |hint| &hint.display_name)
    }
    pub fn group_label(&self) -> Option<&'static str> {
        match self.presentation.as_ref()?.classification.as_str() {
            "runtime" => Some("Runtime frames"),
            "generated" => Some("Generated frames"),
            _ => None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Register {
    pub name: String,
    pub value: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<RegisterField>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct RegisterField {
    pub name: String,
    pub low: u32,
    pub bits: u32,
    pub value: u64,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct MemoryBlock {
    pub address: String,
    pub contents: String,
    pub image_id: Option<String>,
    pub symbol: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Instruction {
    pub address: String,
    pub function: Option<String>,
    pub function_offset: Option<u64>,
    pub frame_address: bool,
    pub opcodes: String,
    pub text: String,
    pub source: Option<SourceLocation>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct BreakpointLocation {
    pub number: Option<String>,
    pub source: Option<SourceLocation>,
    pub address: Option<String>,
    pub function: Option<String>,
    pub image_id: Option<String>,
    pub enabled: Option<bool>,
}
impl BreakpointLocation {
    pub fn resolved(&self) -> bool {
        self.address.as_deref().and_then(|a| a.strip_prefix("0x").or_else(|| a.strip_prefix("0X")))
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Breakpoint {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<BreakpointLocation>,
    /// Backend-reported kind, retained even when location is a friendly symbol name.
    pub kind: Option<String>,
    pub address: Option<String>,
    pub number: String,
    pub location: String,
    pub enabled: bool,
    pub verified: bool,
    pub pending: bool,
    pub condition: Option<String>,
    /// None for externally discovered points whose image ownership is unknown.
    pub image_id: Option<String>,
    pub message: Option<String>,
    pub source: Option<SourceLocation>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum BreakpointStatus {
    Set,
    Disabled,
    Pending,
    Rejected,
    Conditional,
}
impl Breakpoint {
    pub fn status(&self) -> BreakpointStatus {
        if self.pending {
            BreakpointStatus::Pending
        } else if !self.verified {
            BreakpointStatus::Rejected
        } else if !self.enabled {
            BreakpointStatus::Disabled
        } else if self.condition.as_ref().is_some_and(|c| !c.is_empty()) {
            BreakpointStatus::Conditional
        } else {
            BreakpointStatus::Set
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SystemRegister {
    pub group: String,
    pub name: String,
    pub address: u32,
    pub value: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SystemRegisters {
    pub profile: String,
    pub core: String,
    pub security: bool,
    pub fpu: bool,
    pub registers: Vec<SystemRegister>,
}

impl SystemRegisters {
    pub fn valid(&self) -> bool {
        let mut names = std::collections::BTreeSet::new();
        self.profile.len() <= 64 && self.core.len() <= 64
            && (1..=64).contains(&self.registers.len())
            && self.registers.iter().all(|word| word.group.len() <= 64 && !word.name.is_empty()
                && word.name.len() <= 64 && names.insert(&word.name))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub enum InspectionData {
    Variables(Vec<Variable>),
    Globals(Vec<GlobalVariable>, bool),
    ValueInfo(ValueInfo),
    Children(VariableChildren),
    Stack(Vec<StackFrame>),
    Registers(Vec<Register>),
    SystemRegisters(SystemRegisters),
    Disassembly(Vec<Instruction>),
    Memory(Vec<MemoryBlock>),
    Breakpoints(Vec<Breakpoint>),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct VariableChildren {
    pub presentation: Option<Box<crate::VariablePresentation>>,
    pub variables: Vec<Variable>,
    pub from: u32,
    pub has_more: bool,
}

fn bounded_variables(rows: &[Variable]) -> bool {
    rows.iter().all(|r| r.name.len() <= 4096 && r.value.len() <= 16384
        && r.presentation.as_ref().is_none_or(|hint| hint.role.len() <= 64 && hint.provenance.len() <= 128
            && hint.availability.len() <= 64 && hint.display_value.as_ref().is_none_or(|v| v.len() <= 16384)
            && hint.preview.as_ref().is_none_or(|preview| preview.fields.len() <= 8
                && preview.fields.iter().all(|field| field.presentation.as_ref().is_none_or(|hint| hint.preview.is_none()))
                && bounded_variables(&preview.fields)))
        && r.type_name.as_ref().is_none_or(|name| name.len() <= 4096)
        && r.child_expression.as_ref().is_none_or(|e| crate::config::valid_text(e)))
}
impl InspectionData {
    pub(crate) fn bounded(&self) -> bool {
        let source = |s: &Option<SourceLocation>| {
            s.as_ref()
                .is_none_or(|s| s.path.len() <= 4096 && s.line > 0)
        };
        match self {
            Self::Disassembly(rows) => {
                // One bounded 4 KiB decode can contain up to 4096 one-byte instructions.
                rows.len() <= 4096
                    && rows.iter().all(|r| {
                        r.address.len() <= 128
                            && r.opcodes.len() <= 256
                            && r.text.len() <= 4096
                            && r.function.as_ref().is_none_or(|f| f.len() <= 4096)
                            && source(&r.source)
                    })
            }
            Self::Globals(rows, _) => rows.len() <= 200 && rows.iter().all(|v| v.name.len() <= 4096 && v.expression.len() <= 4096),
            Self::ValueInfo(value) => value.value.as_ref().is_none_or(|v| v.len() <= 8192),
            Self::Variables(rows) => rows.len() <= 512 && bounded_variables(rows),
            Self::Children(page) => page.variables.len() <= 32 && bounded_variables(&page.variables)
                && page.presentation.as_ref().is_none_or(|hint| hint.preview.is_none() && hint.display_value.as_ref().is_none_or(|v| v.len() <= 16384)
                    && hint.role.len() <= 64 && hint.availability.len() <= 64 && hint.provenance.len() <= 128)
                && (!page.has_more || !page.variables.is_empty())
                && page.from.checked_add(page.variables.len() as u32).is_some(),
            Self::Stack(rows) => {
                rows.len() <= 128
                    && rows.iter().all(|r| {
                        r.level < 128
                            && r.address.len() <= 128
                            && r.function.len() <= 4096
                            && r.presentation.as_ref().is_none_or(|hint| hint.display_name.len() <= 4096
                                && hint.classification.len() <= 64 && hint.language.len() <= 64 && hint.provenance.len() <= 128)
                            && source(&r.source)
                            && r.image_id.as_ref().is_none_or(|id| id.len() <= 64)
                    })
            }
            Self::SystemRegisters(bank) => bank.valid(),
            Self::Registers(rows) => {
                rows.len() <= 512
                    && rows
                        .iter()
                        .all(|r| r.name.len() <= 128 && r.value.len() <= 4096)
            }
            Self::Memory(rows) => {
                rows.len() <= 512
                    && rows
                        .iter()
                        .all(|r| r.address.len() <= 128 && r.contents.len() <= 8192)
                    && rows.iter().map(|r| r.contents.len()).sum::<usize>() <= 8192
            }
            Self::Breakpoints(rows) => {
                rows.len() <= 512
                    && rows.iter().all(|r| {
                        r.number.len() <= 128
                            && r.locations.len() <= 512
                            && r.locations.iter().all(|location| source(&location.source)
                                && location.number.as_ref().is_none_or(|v| v.len() <= 128)
                                && location.address.as_ref().is_none_or(|v| v.len() <= 128)
                                && location.function.as_ref().is_none_or(|v| v.len() <= 4096)
                                && location.image_id.as_ref().is_none_or(|v| v.len() <= 64))
                            && r.location.len() <= 4096
                            && source(&r.source)
                            && r.address.as_ref().is_none_or(|a| a.len() <= 128)
                            && r.condition.as_ref().is_none_or(|c| c.len() <= 1024)
                            && r.image_id.as_ref().is_none_or(|id| id.len() <= 64)
                            && r.message.as_ref().is_none_or(|m| m.len() <= 4096)
                    })
            }
        }
    }
}

#[cfg(test)]
mod disassembly_bounds_tests {
    use super::{InspectionData, Instruction};

    #[test]
    fn accepts_one_decode_window_but_rejects_unbounded_instruction_lists() {
        let instruction = Instruction {
            address: "0x100000000".into(), function: None, function_offset: None,
            frame_address: false, opcodes: "90".into(), text: "nop".into(), source: None,
        };
        assert!(InspectionData::Disassembly(vec![instruction.clone(); 4096]).bounded());
        assert!(!InspectionData::Disassembly(vec![instruction; 4097]).bounded());
    }
}

#[cfg(test)]
mod breakpoint_tests {
    use super::*;
    #[test]
    fn breakpoint_states_follow_engine_status_and_keep_condition() {
        let mut point = Breakpoint { locations: Vec::new(),
            kind: None,
            address: None,
            number: "1".into(),
            location: "main.c:4".into(),
            enabled: true,
            verified: false,
            pending: true,
            condition: Some("count > 4".into()),
            image_id: None,
            message: None,
            source: None,
        };
        assert_eq!(point.status(), BreakpointStatus::Pending);
        point.pending = false;
        assert_eq!(point.status(), BreakpointStatus::Rejected);
        point.verified = true;
        assert_eq!(point.status(), BreakpointStatus::Conditional);
        point.enabled = false;
        assert_eq!(point.status(), BreakpointStatus::Disabled);
        point.enabled = true;
        point.condition = None;
        assert_eq!(point.status(), BreakpointStatus::Set);
        assert!(
            point.image_id.is_none(),
            "External points never acquire guessed ownership"
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct GlobalVariable {
    pub name: String, pub expression: String, pub image_id: Option<String>,
    pub type_name: Option<String>, pub is_static: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ValueInfo {
    pub value: Option<String>, pub type_name: Option<String>,
    pub address: Option<u64>, pub size: Option<u32>, pub image_id: Option<String>,
}
