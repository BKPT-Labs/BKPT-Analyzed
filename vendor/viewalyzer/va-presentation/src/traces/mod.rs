// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Trace view. Each recording owner supplies bounded series reads, its shared
//! time navigation, and notifications for the other views observing the recording.
use crate::{
    icon,
    layout::{DropEdge, Layout, LayoutNode, NodePath, SplitAxis},
    navigation::{TimeAction, TimeController},
    theme::{alpha, sp, Palette},
    time_controls::nice_ticks,
    widgets::dropdown_menu,
    MONO_FONT,
};
use chart_types::{fmt_val, ChartType, TypedSeries};
use gpui::{prelude::*, *};
use source::{SeriesQueries, VisibleSeries};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
};
pub mod chart_types;
pub mod source;
pub mod window;
type Ns = i64;
pub type SampleRing = Rc<RefCell<VecDeque<(Ns, f64)>>>;
mod model;
mod paint;
mod view;
pub use model::*;
pub use paint::*;
pub use view::*;
