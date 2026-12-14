// SPDX-License-Identifier: GPL-3.0-or-later
//! The motion of opening a module and of coming back out of it. Values in
//! and out: the picture is drawn at a zoom and scrolled by an offset in
//! pixels, as the picture's scroll container keeps it (offsets run from
//! minus the scrollable range to zero).

use super::blocks::{Rect, ZOOM};
use std::time::Duration;

/// Toward the box of the module being opened, on the layer that holds it.
pub(super) const IN: Duration = Duration::from_millis(260);
/// Settling on the layer just opened.
pub(super) const OUT: Duration = Duration::from_millis(320);
/// Any other change of layer.
pub(super) const FADE: Duration = Duration::from_millis(180);
/// How faint the picture is between the two layers.
pub(super) const DIM: f32 = 0.15;
/// How much closer than at rest an opened layer starts.
const ARRIVAL: f32 = 1.2;
/// How much of the area the box of the module being opened comes to fill.
const FILL: f32 = 0.9;
/// Animated zooms are rounded to this, so text is drawn at a few sizes only.
const STEP: f32 = 0.02;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// Zooming toward a module's box before its layer opens.
    In,
    /// The new layer settling to its resting zoom and place.
    Out,
    /// Only fading in.
    Fade,
}

impl Phase {
    pub(super) fn length(self) -> Duration {
        match self {
            Self::In => IN,
            Self::Out => OUT,
            Self::Fade => FADE,
        }
    }

    #[cfg(feature = "automation")]
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Fade => "fade",
        }
    }
}

/// How the picture is shown: its zoom and its scroll offset in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shot {
    pub(super) zoom: f32,
    pub(super) offset: (f32, f32),
}

/// What a picture area and a picture are, in pixels and picture units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Frame {
    /// The picture area in pixels.
    pub(super) area: (f32, f32),
    /// The picture in picture units.
    pub(super) size: (f32, f32),
    /// Pixels per picture unit at zoom 1.
    pub(super) unit: f32,
}

/// How a picture lies along one direction of its area, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Span {
    /// The size of what the area scrolls over.
    pub(super) extent: f32,
    /// Where the picture starts within it.
    pub(super) inset: f32,
    /// How far it scrolls.
    pub(super) range: f32,
}

/// A picture `length` pixels long in an area `area` pixels long. A centred
/// picture lies in an extent at least as long as the area, in its middle
/// where it is shorter; otherwise the extent is the picture itself.
pub(super) fn span(area: f32, length: f32, centred: bool) -> Span {
    let (area, length) = (area.max(0.), length.max(0.));
    let extent = if centred { length.max(area) } else { length };
    Span {
        extent,
        inset: if centred { (extent - length) / 2. } else { 0. },
        range: (extent - area).max(0.),
    }
}

/// The offset that keeps the picture point under the pointer there when the
/// picture is scaled by `scale`, with the picture starting `before` into
/// its extent before and `after` after.
pub(super) fn anchored(pointer: f32, offset: f32, scale: f32, before: f32, after: f32) -> f32 {
    pointer - after - (pointer - offset - before) * scale
}

/// Where a change of layer was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    /// A module's box, its chevron, or "Open module" for the box selected.
    Picture,
    /// Anything else: it opens at once and at most settles.
    Elsewhere,
}

/// Whether opening from `origin` first zooms toward the box, given that
/// motion is wanted and the box is drawn.
pub(super) fn zooms_in(origin: Origin, moves: bool) -> bool {
    origin == Origin::Picture && moves
}

/// Whether a motion survives the engineer opening a layer by any route: a
/// zoom toward a module is dropped, so it never opens that module later.
pub(super) fn survives_navigation(phase: Phase) -> bool {
    phase != Phase::In
}

impl Frame {
    /// How the picture lies across and down the area at `zoom`.
    fn spans(&self, zoom: f32) -> (Span, Span) {
        let scale = self.unit * zoom;
        (span(self.area.0, self.size.0 * scale, true), span(self.area.1, self.size.1 * scale, true))
    }

    /// Where the picture starts in its extent at `zoom`.
    fn insets(&self, zoom: f32) -> (f32, f32) {
        let (across, down) = self.spans(zoom);
        (across.inset, down.inset)
    }

    /// The offset the scroll container keeps for `offset` at `zoom`.
    fn clamped(&self, zoom: f32, offset: (f32, f32)) -> (f32, f32) {
        let (across, down) = self.spans(zoom);
        (offset.0.min(0.).max(-across.range), offset.1.min(0.).max(-down.range))
    }

    /// The picture point at the middle of the area.
    fn middle(&self, shot: Shot) -> (f32, f32) {
        let scale = (self.unit * shot.zoom).max(f32::EPSILON);
        let inset = self.insets(shot.zoom);
        (
            (self.area.0 / 2. - shot.offset.0 - inset.0) / scale,
            (self.area.1 / 2. - shot.offset.1 - inset.1) / scale,
        )
    }

    /// The picture at `zoom` with the picture point `point` at the middle of
    /// the area, as far as the scroll range allows.
    fn centred(&self, zoom: f32, point: (f32, f32)) -> Shot {
        let scale = self.unit * zoom;
        let inset = self.insets(zoom);
        Shot {
            zoom,
            offset: self.clamped(
                zoom,
                (
                    self.area.0 / 2. - inset.0 - point.0 * scale,
                    self.area.1 / 2. - inset.1 - point.1 * scale,
                ),
            ),
        }
    }
}

/// What a motion does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    Run,
    /// It is over and the picture rests where it ended.
    Rest,
    /// It is over and the module it zoomed toward opens.
    Open,
}

/// What a motion of `phase` does `elapsed` after it started.
pub(super) fn next(phase: Phase, elapsed: Duration) -> Next {
    match phase {
        _ if elapsed < phase.length() => Next::Run,
        Phase::In => Next::Open,
        Phase::Out | Phase::Fade => Next::Rest,
    }
}

/// What cutting a motion short leaves: its end state at once.
pub(super) fn cut(phase: Phase) -> Next {
    next(phase, phase.length())
}

/// Whether a change of layer moves at all: not with reduced motion, not
/// outside the Diagram, not before the picture area is measured, and not
/// without the box it moves toward or out of.
pub(super) fn moves(reduced: bool, diagram: bool, measured: bool, has_box: bool) -> bool {
    !reduced && diagram && measured && has_box
}

/// How a change of the open layer moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    /// Into a module of the layer that was open.
    Child,
    /// Up to the layer that holds the one that was open.
    Parent,
    Elsewhere,
    Same,
}

/// The kind of change from layer `from` to layer `to`, given the layer each
/// sits in.
pub(super) fn change(from: &str, to: &str, parent_of_from: Option<&str>, parent_of_to: Option<&str>) -> Change {
    if from == to {
        Change::Same
    } else if parent_of_to == Some(from) {
        Change::Child
    } else if parent_of_from == Some(to) {
        Change::Parent
    } else {
        Change::Elsewhere
    }
}

/// Cubic ease in and out of the time `elapsed` into `length`: 0 at the
/// start, 1 at the end and after it.
pub(super) fn eased(elapsed: Duration, length: Duration) -> f32 {
    if length.is_zero() {
        return 1.;
    }
    let time = (elapsed.as_secs_f32() / length.as_secs_f32()).clamp(0., 1.);
    if time < 0.5 {
        4. * time * time * time
    } else {
        1. - (-2. * time + 2.).powi(3) / 2.
    }
}

/// The shot that brings `rect` to the middle of the area, filling about
/// nine tenths of it.
pub(super) fn toward(frame: Frame, rect: Rect) -> Shot {
    let fill = |area: f32, length: f32| area * FILL / (length * frame.unit).max(f32::EPSILON);
    let zoom = fill(frame.area.0, rect.w).min(fill(frame.area.1, rect.h)).clamp(ZOOM.0, ZOOM.1);
    frame.centred(zoom, (rect.x + rect.w / 2., rect.y + rect.h / 2.))
}

/// Where a layer coming up out of the module `rect` starts: inside that
/// box, as close as the zoom limit allows.
pub(super) fn inside(frame: Frame, rect: Rect) -> Shot {
    let cover = |area: f32, length: f32| area / (length * frame.unit).max(f32::EPSILON);
    let zoom = cover(frame.area.0, rect.w).max(cover(frame.area.1, rect.h)).clamp(ZOOM.0, ZOOM.1);
    frame.centred(zoom, (rect.x + rect.w / 2., rect.y + rect.h / 2.))
}

/// Where a layer just opened starts: a little closer than at `rest`, with
/// the same point in the middle.
pub(super) fn arriving(frame: Frame, rest: Shot) -> Shot {
    let zoom = (rest.zoom * ARRIVAL).clamp(ZOOM.0, ZOOM.1);
    let middle = frame.middle(rest);
    frame.centred(zoom, (middle.0.clamp(0., frame.size.0), middle.1.clamp(0., frame.size.1)))
}

/// The shot and opacity of `phase` at eased progress `progress`. At the end
/// it is exactly `to`.
pub(super) fn at(phase: Phase, frame: Frame, from: Shot, to: Shot, progress: f32) -> (Shot, f32) {
    let progress = progress.clamp(0., 1.);
    let opacity = match phase {
        Phase::In => 1. + (DIM - 1.) * progress,
        Phase::Out | Phase::Fade => DIM + (1. - DIM) * progress,
    };
    if progress >= 1. {
        return (to, opacity);
    }
    let zoom = from.zoom + (to.zoom - from.zoom) * progress;
    let zoom = ((zoom / STEP).round() * STEP).clamp(ZOOM.0, ZOOM.1);
    // The point in the middle travels with the zoom, so the motion reads as
    // a zoom toward a place rather than a pan.
    let (start, end) = (frame.middle(from), frame.middle(to));
    let middle = (start.0 + (end.0 - start.0) * progress, start.1 + (end.1 - start.1) * progress);
    (frame.centred(zoom, middle), opacity)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a newly opened layer rests with no motion: fitted unless the
    /// engineer set a zoom, at the start of its scroll range.
    fn rest(own_zoom: Option<f32>, fit: f32, offset: (f32, f32)) -> Shot {
        Shot {
            zoom: own_zoom.unwrap_or(fit),
            offset,
        }
    }

    const FRAME: Frame = Frame {
        area: (800., 600.),
        size: (2000., 1500.),
        unit: 1.,
    };

    #[test]
    fn easing_starts_at_zero_ends_at_one_and_never_goes_back() {
        assert_eq!(eased(Duration::ZERO, OUT), 0.);
        assert_eq!(eased(OUT, OUT), 1.);
        assert_eq!(eased(OUT * 3, OUT), 1.);
        assert_eq!(eased(Duration::from_millis(5), Duration::ZERO), 1.);
        let mut last = 0.;
        for step in 0..=100 {
            let now = eased(OUT * step / 100, OUT);
            assert!(now >= last, "{step}");
            last = now;
        }
        assert!((eased(OUT / 2, OUT) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn the_box_comes_to_the_middle_filling_most_of_the_area_within_the_zoom_limits() {
        let rect = Rect { x: 900., y: 700., w: 172., h: 76. };
        let shot = toward(FRAME, rect);
        let scale = FRAME.unit * shot.zoom;
        assert!((shot.zoom - (800f32 * 0.9 / 172.).min(600. * 0.9 / 76.).min(ZOOM.1)).abs() < 1e-4);
        let middle = (shot.offset.0 + (rect.x + rect.w / 2.) * scale, shot.offset.1 + (rect.y + rect.h / 2.) * scale);
        assert!((middle.0 - 400.).abs() < 0.01 && (middle.1 - 300.).abs() < 0.01, "{middle:?}");
        // A tiny box is limited by the largest zoom, a huge one by the smallest.
        assert_eq!(toward(FRAME, Rect { x: 0., y: 0., w: 1., h: 1. }).zoom, ZOOM.1);
        assert_eq!(toward(FRAME, Rect { x: 0., y: 0., w: 1e7, h: 1e7 }).zoom, ZOOM.0);
        // A box in a corner stops where the scroll range ends.
        let corner = toward(FRAME, Rect { x: 0., y: 0., w: 172., h: 76. });
        assert_eq!(corner.offset, (0., 0.));
    }

    #[test]
    fn coming_up_starts_inside_the_box_as_far_as_the_zoom_limit_allows() {
        let rect = Rect { x: 900., y: 700., w: 400., h: 300. };
        let shot = inside(FRAME, rect);
        assert!((shot.zoom - 2.).abs() < 1e-4, "{shot:?}");
        assert_eq!(inside(FRAME, Rect { x: 900., y: 700., w: 172., h: 76. }).zoom, ZOOM.1);
    }

    #[test]
    fn the_zoom_toward_a_module_opens_it_when_its_time_is_up_or_when_cut_short() {
        assert_eq!(next(Phase::In, IN / 2), Next::Run);
        assert_eq!(next(Phase::In, IN), Next::Open);
        assert_eq!(next(Phase::In, IN * 40), Next::Open, "however late the next frame comes");
        assert_eq!(next(Phase::Out, OUT), Next::Rest);
        assert_eq!(next(Phase::Fade, FADE * 2), Next::Rest);
        assert_eq!(cut(Phase::In), Next::Open);
        assert_eq!((cut(Phase::Out), cut(Phase::Fade)), (Next::Rest, Next::Rest));
    }

    #[test]
    fn cutting_a_settling_layer_short_leaves_it_at_rest() {
        for own in [None, Some(1.4)] {
            let resting = rest(own, 0.42, (0., 0.));
            let from = arriving(FRAME, resting);
            // Cut while it still moves, the end state is the one with no motion.
            for progress in [0., 0.3] {
                let (running, _) = at(Phase::Out, FRAME, from, resting, progress);
                assert_ne!(running, resting, "{progress}");
            }
            assert_eq!(cut(Phase::Out), Next::Rest);
            assert_eq!(at(Phase::Out, FRAME, from, resting, 1.), (resting, 1.));
        }
    }

    #[test]
    fn nothing_moves_with_reduced_motion_outside_the_diagram_or_without_a_box() {
        assert!(moves(false, true, true, true));
        assert!(!moves(true, true, true, true));
        assert!(!moves(false, false, true, true));
        assert!(!moves(false, true, false, true));
        assert!(!moves(false, true, true, false));
    }

    #[test]
    fn a_picture_smaller_than_its_area_is_centred_and_settles_about_its_middle() {
        assert_eq!(span(800., 500., true).inset, 150.);
        assert_eq!(span(800., 900., true).inset, 0.);
        let small = Frame { size: (500., 300.), ..FRAME };
        let resting = rest(None, 1., (0., 0.));
        assert_eq!(small.middle(resting), (250., 150.), "the middle of the area is the middle of the picture");
        // A layer arriving closer keeps the same middle, so it settles about
        // the middle of the picture rather than its corner.
        let start = arriving(small, resting);
        let middle = small.middle(start);
        assert!((middle.0 - 250.).abs() < 0.01 && (middle.1 - 150.).abs() < 0.01, "{middle:?}");
    }

    #[test]
    fn a_wide_picture_scrolls_its_whole_width_and_a_narrow_one_is_centred() {
        assert_eq!(span(800., 1600., true), Span { extent: 1600., inset: 0., range: 800. });
        assert_eq!(span(800., 400., true), Span { extent: 800., inset: 200., range: 0. });
        // A picture that is not centred lies at the start of its own extent.
        assert_eq!(span(800., 400., false), Span { extent: 400., inset: 0., range: 0. });
        assert_eq!(span(800., 1600., false), Span { extent: 1600., inset: 0., range: 800. });
    }

    #[test]
    fn the_wheel_keeps_the_point_under_the_pointer_and_an_uncentred_picture_as_before() {
        let (pointer, offset, scale) = (300., -120., 1.1);
        // Not centred: both insets are zero, which is the old formula.
        let before = span(800., 400., false).inset;
        let after = span(800., 440., false).inset;
        assert_eq!(anchored(pointer, offset, scale, before, after), pointer - (pointer - offset) * scale);
        // Centred: the picture point under the pointer stays there.
        let (before, after) = (span(800., 400., true).inset, span(800., 440., true).inset);
        let point = (pointer - 0. - before) / 1.;
        let moved = anchored(pointer, 0., scale, before, after);
        assert!((moved + after + point * scale - pointer).abs() < 1e-3);
    }

    #[test]
    fn only_the_picture_zooms_in_and_any_navigation_drops_a_pending_open() {
        assert!(zooms_in(Origin::Picture, true));
        assert!(!zooms_in(Origin::Picture, false));
        assert!(!zooms_in(Origin::Elsewhere, true));
        assert!(!survives_navigation(Phase::In));
        assert!(survives_navigation(Phase::Out) && survives_navigation(Phase::Fade));
    }

    #[test]
    fn a_layer_change_is_a_child_a_parent_or_elsewhere() {
        assert_eq!(change("root", "root/a", None, Some("root")), Change::Child);
        assert_eq!(change("root/a", "root", Some("root"), None), Change::Parent);
        assert_eq!(change("root/a", "root/b", Some("root"), Some("root")), Change::Elsewhere);
        assert_eq!(change("root/a/x", "root/b", Some("root/a"), Some("root")), Change::Elsewhere);
        assert_eq!(change("root/a", "root/a", Some("root"), Some("root")), Change::Same);
    }

    #[test]
    fn every_phase_ends_exactly_at_rest_and_fully_shown() {
        for own in [None, Some(0.6)] {
            let resting = rest(own, 0.37, (0., 0.));
            assert_eq!(resting.zoom, own.unwrap_or(0.37));
            for (phase, from) in [
                (Phase::Out, arriving(FRAME, resting)),
                (Phase::Out, inside(FRAME, Rect { x: 50., y: 40., w: 172., h: 76. })),
                (Phase::Fade, resting),
            ] {
                let (shot, opacity) = at(phase, FRAME, from, resting, eased(phase.length(), phase.length()));
                assert_eq!((shot, opacity), (resting, 1.));
            }
        }
        let (start, opacity) = at(Phase::Out, FRAME, arriving(FRAME, rest(None, 0.5, (0., 0.))), rest(None, 0.5, (0., 0.)), 0.);
        assert!((opacity - DIM).abs() < 1e-6);
        assert!((start.zoom - 0.6).abs() < 1e-4);
        let (_, gone) = at(Phase::In, FRAME, rest(None, 0.5, (0., 0.)), toward(FRAME, Rect { x: 0., y: 0., w: 172., h: 76. }), 1.);
        assert!((gone - DIM).abs() < 1e-6);
    }

    #[test]
    fn animated_zooms_come_in_steps_and_stay_in_the_scroll_range() {
        let from = rest(None, 0.3, (0., 0.));
        let to = toward(FRAME, Rect { x: 1500., y: 1200., w: 172., h: 76. });
        for step in 1..20 {
            let (shot, _) = at(Phase::In, FRAME, from, to, step as f32 / 20.);
            assert!(((shot.zoom / STEP).round() * STEP - shot.zoom).abs() < 1e-4);
            assert_eq!(FRAME.clamped(shot.zoom, shot.offset), shot.offset);
        }
    }
}
