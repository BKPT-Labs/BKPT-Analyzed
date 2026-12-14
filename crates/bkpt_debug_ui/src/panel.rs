// SPDX-License-Identifier: GPL-3.0-or-later
use gpui::prelude::*;
use gpui::*;
use va_gpui_kit::theme::{sp, Palette};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PanelKind {
    Registers,
    CallStack,
    Breakpoints,
    Symbols,
    Source,
    EtmHistory,
    ItmConsole,
    PcSampling,
    HardwareTrace,
    Events,
    Targets,
    Memory,
    Watch,
    Traces,
    Peripherals,
    CodeImpact,
    Evidence,
    DebugTimeline,
    EtmFunctions,
    EtmCallGraph,
    CapabilityGraph,
    Instruments,
    ViewAlyzerLog,
    ViewAlyzerTimeline,
    ViewAlyzerTraces,
    FaultAnalyzer,
}

impl PanelKind {
    pub fn viewalyzer(self) -> bool {
        matches!(self, Self::ViewAlyzerTimeline | Self::ViewAlyzerTraces | Self::ViewAlyzerLog)
    }
    pub const ALL: [Self; 26] = [
        Self::Registers,
        Self::CallStack,
        Self::Breakpoints,
        Self::Symbols,
        Self::Source,
        Self::EtmHistory,
        Self::ItmConsole,
        Self::PcSampling,
        Self::HardwareTrace,
        Self::Events,
        Self::Targets,
        Self::Memory,
        Self::Watch,
        Self::Traces,
        Self::Peripherals,
        Self::CodeImpact,
        Self::Evidence,
        Self::DebugTimeline,
        Self::EtmFunctions,
        Self::EtmCallGraph,
        Self::CapabilityGraph,
        Self::Instruments,
        Self::ViewAlyzerLog,
        Self::ViewAlyzerTimeline,
        Self::ViewAlyzerTraces,
        Self::FaultAnalyzer,
    ];

    pub fn matches_title(self, title: &str) -> bool {
        self.title().eq_ignore_ascii_case(title)
            || (self == Self::Targets && title.eq_ignore_ascii_case("Targets"))
            || (self == Self::CapabilityGraph && title.eq_ignore_ascii_case("Capability Graph"))
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Registers => "Registers",
            Self::CallStack => "Call Stack",
            Self::Breakpoints => "Breakpoints",
            Self::FaultAnalyzer => "Fault Analyzer",
            Self::Symbols => "Symbols",
            Self::Source => "Code",
            Self::EtmHistory => "Instruction History",
            Self::ItmConsole => "ITM Console",
            Self::PcSampling => "PC Sampling",
            Self::HardwareTrace => "Hardware Trace",
            Self::Events => "Events",
            Self::Targets => "Setup",
            Self::Memory => "Memory",
            Self::Watch => "Watch",
            Self::Traces => "Traces",
            Self::Peripherals => "Peripherals",
            Self::CodeImpact => "Code Impact",
            Self::Evidence => "Evidence",
            Self::DebugTimeline => "Debug Timeline",
            Self::EtmFunctions => "Trace Functions",
            Self::EtmCallGraph => "Trace Call Graph",
            Self::CapabilityGraph => "System Graph",
            Self::Instruments => "Instruments",
            Self::ViewAlyzerLog => "ViewAlyzer Log",
            Self::ViewAlyzerTraces => "ViewAlyzer Traces",
            Self::ViewAlyzerTimeline => "ViewAlyzer Timeline",
        }
    }

    fn empty_message(self) -> &'static str {
        match self {
            Self::Registers => "No register snapshot",
            Self::CallStack => "No stopped frame",
            Self::Breakpoints => "No breakpoint bindings",
            Self::FaultAnalyzer => "Halt a target or open a recorded fault to inspect its cause.",
            Self::Symbols => "No symbols loaded",
            Self::Source => "No source or disassembly loaded",
            Self::EtmHistory => "No instruction history",
            Self::ItmConsole => "No console stream",
            Self::PcSampling => "No PC samples",
            Self::HardwareTrace => "No hardware capture",
            Self::Events => "No recorded events",
            Self::Targets => "No debug session configured",
            Self::Memory => "No memory snapshot",
            Self::Watch => "No expression snapshot",
            Self::Traces => "No numeric samples",
            Self::Peripherals => "Choose an SVD file in Setup",
            Self::CodeImpact => "Code Impact is not available in this host",
            Self::Evidence => "Open a recording or record a live session to add evidence",
            Self::DebugTimeline => "Open a session recording to scrub its timeline",
            Self::EtmFunctions | Self::EtmCallGraph => "Open an instruction history recording",
            Self::CapabilityGraph => "System Graph is not available in this host",
            Self::Instruments => "Instruments are not available in this host",
            Self::ViewAlyzerTraces => "Open a ViewAlyzer recording or start a capture to inspect its traces",
            Self::ViewAlyzerTimeline => "Open a ViewAlyzer recording to inspect its Timeline",
            Self::ViewAlyzerLog => "Configure ViewAlyzer in Setup to see its capture log",
        }
    }
}

/// Docking uses one primary identity per kind. Internal inspection lanes receive
/// separate identities from the presentation registry and are never docked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PanelInstance {
    pub id: bkpt_debug_model::PanelId,
    pub kind: PanelKind,
}
impl PanelKind {
    pub fn primary(self) -> PanelInstance {
        PanelInstance {
            id: bkpt_debug_model::PanelId(self as u64 + 1),
            kind: self,
        }
    }
}

impl PanelInstance {
    pub fn title(self) -> String {
        self.kind.title().into()
    }
}

/// A panel body usable independently of the full workspace. There is one renderer
/// per panel, whether a host mounts it alone or inside `DebugWorkspace`.
pub struct DebugPanel {
    kind: PanelKind,
}

impl DebugPanel {
    pub fn new(kind: PanelKind) -> Self {
        Self { kind }
    }

    pub fn render(&self, p: &Palette) -> impl IntoElement {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p(sp(12.))
            .bg(p.well)
            .text_size(sp(11.5))
            .text_color(p.text_dim)
            .text_center()
            .overflow_hidden()
            .child(self.kind.empty_message())
    }
}
