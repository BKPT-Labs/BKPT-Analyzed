// SPDX-License-Identifier: GPL-3.0-or-later
//! The debugger workbench shared by Studio and the standalone GPUI debugger.
//!
//! Hosts mount an entity with `cx.new(|_| DebugWorkspace::new())`. Layout and
//! panel interactions stay here; hosts own application startup and integrations.
//! Both hosts share the real Toolkit runtime; simulated values are test-only.

#[cfg(feature = "automation")]
mod automation;
pub mod native_source;
pub mod running_border;
mod code_view;
mod disassembly_view;
mod code_sources;
mod source_markers;
mod saved_breakpoints;
mod source_identity;
mod source_syntax;
mod inline_watch;
mod value_popup;
mod run_to;
pub use code_sources::SourceRequest;
mod comparison;
pub use code_view::CodeMode;
pub mod component_theme;
mod core_choice;
mod delivery;
mod frame_selection;
mod stack_inspector;
mod stack_cards;
mod stack_preferences;
mod stack_controls;
mod rtos;
mod stack_expressions;
mod variable_tree;
mod docking;
mod inspection;
mod memory;
mod fault_analyzer;
mod fault_registers;
mod recordings;
mod recorded_session;
mod debug_timeline;
mod replay_time;
mod replay_axis;
mod replay_cache;
mod layout;
mod layout_state;
pub use layout_state::WorkspaceLayout;
mod live;
mod live_targets;
mod readiness;
mod target_discovery;
mod panel;
mod panes;
mod panel_body;
mod events;
mod studio_log;
mod presentation;
mod transport;
mod flash;
mod agent_activity;
mod view_menu;
pub use presentation::CorePresentation;
pub use transport::{TRANSPORT_ICON_SIZE, transport_icon_button};
mod setup_form;
mod app_settings;
mod target_actions;
pub use target_actions::{FirmwareChoice, ProbeChoice, architecture_for_probe, choose_probe};
mod build_launch;
mod architecture_choice;
mod simulators;
mod workspace;
mod message_banner;

pub use docking::FileDrag;
pub use panel::{DebugPanel, PanelInstance, PanelKind};
pub use agent_activity::{AgentCard, AgentCardState};
pub use workspace::DebugEvent;
pub use workspace::{DebugWorkspace, segmented};
pub use app_settings::ViewAlyzerTools;
mod targets;
pub use targets::{render as render_targets, ConfigurationState};

mod value_controls;
mod stack_globals;
mod symbols;
mod peripherals;
mod symbol_watches;
mod hardware_trace;
mod data_slots;
mod trace_capture;
mod history;
mod history_graph;
mod history_setup;
mod history_analysis;
mod history_viewport;
mod history_navigation;
mod traces;
mod trace_controls;

mod trace_charts;
pub use trace_charts::{InstrumentSample, signal_color};
mod trace_chart_types;
pub use trace_chart_types::ChartType;
pub use traces::TRACE_WINDOW_SECONDS;
mod trace_plot;
pub mod perf;
