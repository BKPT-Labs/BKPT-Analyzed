// SPDX-License-Identifier: GPL-3.0-or-later
//! The inspection window and cursor shared by time-based views in one recording session.
#[derive(Debug, Default)]
pub struct TimeNavigation {
    /// None fits the source, or follows the live clock while recording.
    pub viewport: Option<(i64, i64)>,
    pub hover: Option<i64>,
    pub pinned: Option<i64>,
    /// Shift+move analysis region (ns), shared by timeline, charts and CPU scope.
    pub analysis_sel: Option<(i64, i64)>,
    /// Anchor while shift is held; None once the selection has settled.
    pub analysis_anchor: Option<i64>,
    /// Ctrl/Cmd-drag is using the shared analysis overlay as a zoom marquee.
    pub time_zoom_drag: bool,
    pub timeline_pan_origin: Option<i64>,
    pub timeline_pan_anchor: Option<i64>,
    /// User-placed time measurement markers, shared by Timeline and Trace.
    /// Storage order is stable while dragging; displayed labels follow time order.
    pub measurement_markers: Vec<i64>,
    /// Concrete CPU period-outlier instants selected from an Outliers cell.
    pub outlier_markers: Vec<i64>,
    /// Brief highlight strip on graphs + timeline after a table double-click.
    pub flash: Option<(i64, std::time::Instant)>,
}

impl TimeNavigation {
    pub fn cursor(&self) -> Option<i64> {
        self.pinned.or(self.hover)
    }
}

use gpui::Context;
type Ns = i64;
pub enum TimeAction {
    Fit,
    AddMarker(Ns, (Ns, Ns)),
    MoveMarker(usize, Ns, (Ns, Ns)),
    Press(Ns, bool),
    Inspect((Ns, Ns), (Ns, Ns)),
    Pan(Ns, (Ns, Ns), (Ns, Ns)),
    Pin(Ns),
    Hover { time: Ns, zoom: bool, select: bool },
    Release((Ns, Ns)),
    ClearSelection,
}

pub struct Gestures {
    pub playing: bool,
    pub following: bool,
    pub pan_origin: Option<Ns>,
    pub pan_anchor: Option<Ns>,
    pub zoom_drag: bool,
}

pub trait TimeController: Sized + 'static {
    fn time(&self) -> &TimeNavigation;
    fn generation(&self) -> usize;
    fn gestures(&self) -> Gestures;
    fn time_mut(&mut self) -> &mut TimeNavigation;
    fn fit(&mut self);
    fn inspect(&mut self, view: (Ns, Ns), full: (Ns, Ns));
    fn pin(&mut self, time: Ns, cx: &mut Context<Self>);
    fn cursor_changed(&mut self, cx: &mut Context<Self>);

    fn time_action(&mut self, action: TimeAction, cx: &mut Context<Self>) {
        use crate::time_controls::{clamp_view, insert_measurement, relocate_measurement};
        use TimeAction::*;
        match action {
            Fit => self.fit(),
            AddMarker(t, full) => {
                insert_measurement(&mut self.time_mut().measurement_markers, t, full);
                self.cursor_changed(cx);
            }
            MoveMarker(slot, t, full) => {
                if relocate_measurement(&mut self.time_mut().measurement_markers, slot, t, full) {
                    self.cursor_changed(cx);
                }
            }
            Press(t, zoom) => {
                let nav = self.time_mut();
                nav.timeline_pan_origin = Some(t);
                if zoom && nav.begin_time_zoom(t) {
                    nav.hover = Some(t);
                    self.cursor_changed(cx);
                }
            }
            Inspect((a, b), full) => self.inspect(clamp_view(a, b, full), full),
            Pan(anchor, (a, b), full) => {
                self.time_mut().timeline_pan_anchor = Some(anchor);
                self.inspect(clamp_view(a, b, full), full);
            }
            Pin(t) => self.pin(t, cx),
            Hover { time, zoom, select } => {
                let nav = self.time_mut();
                let changed = nav.hover != Some(time);
                nav.hover = Some(time);
                let swept = if zoom {
                    nav.sweep_time_zoom(time)
                } else {
                    nav.sweep_selection(select, time)
                };
                if changed || swept {
                    self.cursor_changed(cx);
                }
            }
            Release(full) => {
                let (changed, view) = self.time_mut().finish_time_zoom(full);
                if let Some(view) = view {
                    self.inspect(view, full);
                }
                if changed {
                    self.cursor_changed(cx);
                }
                let nav = self.time_mut();
                nav.timeline_pan_anchor = None;
                nav.timeline_pan_origin = None;
            }
            ClearSelection => {
                self.time_mut().clear_analysis_sel();
            }
        }
    }
}

impl TimeNavigation {
    /// Capture a Ctrl/Cmd-drag zoom anchor on mouse-down. Previously the anchor
    /// was captured by the first move event, which becomes visibly late when a
    /// narrow time window maps many nanoseconds to each pixel.
    pub fn begin_time_zoom(&mut self, t: Ns) -> bool {
        let sel = Some((t, t));
        let changed =
            !self.time_zoom_drag || self.analysis_anchor != Some(t) || self.analysis_sel != sel;
        self.time_zoom_drag = true;
        self.timeline_pan_anchor = Some(t);
        self.analysis_anchor = Some(t);
        self.analysis_sel = sel;
        changed
    }

    /// Ctrl/Cmd-drag reuses the analysis-region overlay while the button is down.
    /// The region is consumed as the shared Timeline/Trace zoom window on release.
    pub fn sweep_time_zoom(&mut self, t: Ns) -> bool {
        if !self.time_zoom_drag {
            self.begin_time_zoom(t);
        }
        self.sweep_selection(true, t)
    }

    /// Shift + mouse move sweeps the analysis region from the anchor where shift
    /// went down; releasing shift settles it (Escape clears). Shared by the
    /// timeline and every trace chart. Returns true when the region changed.
    pub fn sweep_selection(&mut self, shift: bool, t: Ns) -> bool {
        if shift {
            let anchor = *self.analysis_anchor.get_or_insert(t);
            let sel = Some((anchor.min(t), anchor.max(t)));
            if self.analysis_sel != sel {
                self.analysis_sel = sel;
                return true;
            }
            false
        } else if self.analysis_anchor.take().is_some() {
            // selection settles where the sweep ended
            true
        } else {
            false
        }
    }

    /// Drop the analysis region (a plain click on the timeline or a chart, or
    /// Escape). Returns true when there was one to clear.
    pub fn clear_analysis_sel(&mut self) -> bool {
        if self.analysis_sel.is_some() || self.analysis_anchor.is_some() {
            self.analysis_sel = None;
            self.analysis_anchor = None;
            self.time_zoom_drag = false;
            true
        } else {
            false
        }
    }

    pub fn finish_time_zoom(&mut self, full: (Ns, Ns)) -> (bool, Option<(Ns, Ns)>) {
        if !std::mem::take(&mut self.time_zoom_drag) {
            return (false, None);
        }
        self.timeline_pan_anchor = None;
        self.analysis_anchor = None;
        let Some((s0, s1)) = self.analysis_sel.take() else {
            return (true, None);
        };
        if s1 - s0 < 1_000 {
            return (true, None);
        }
        let view = crate::time_controls::clamp_view(s0, s1, full);
        (true, Some(view))
    }
}
