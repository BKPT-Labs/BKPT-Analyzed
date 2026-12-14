// SPDX-License-Identifier: GPL-3.0-or-later
//! Presentation contracts, not a second Toolkit wire protocol or debug engine.
//! Hosts execute effects through a client adapter and supply observed context.
pub mod config;
mod inspection;
mod session;
#[cfg(any(test, feature = "simulation"))]
pub mod simulation;
#[cfg(test)]
mod tests;

pub use inspection::*;
pub use session::*;
mod data;
pub use data::*;
mod source;
pub use source::*;
mod variable_tree;
pub use variable_tree::*;
