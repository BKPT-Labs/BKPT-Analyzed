// SPDX-License-Identifier: GPL-3.0-or-later
//! Native views consume prepared display data. Acquisition and analysis belong to the engine.
mod icon;
pub mod navigation;
pub mod theme;
pub mod timeline;
pub use icon::{icon, update_badge};
mod text;
pub use text::paint_text;

pub mod integrity;
pub mod layout;
pub mod perf;
pub mod traces;
pub mod widgets;
const MONO_FONT: &str = "Consolas";
const UI_FONT: &str = "Segoe UI";
pub mod applog;
pub mod log_view;
pub mod time_controls;
pub mod topbar;
pub use va_view_assets as assets;
pub mod live;
