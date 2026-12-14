// SPDX-License-Identifier: GPL-3.0-or-later
//! Retained-window policy shared by every view-driven disk query (Timeline
//! viewport, Timeline overlays, Trace envelopes). A query loads more than the
//! visible range and stays in use while it still serves the view, so ordinary
//! scrubbing and small zoom steps reuse loaded data instead of re-querying.
type Ns = i64;

/// How much a retained window holds beyond the view, in eighths of the view
/// width, and how far a held window may outgrow the view before it is too
/// coarse to keep after a zoom-in.
#[derive(Clone, Copy)]
struct Policy {
    /// Coverage requested on each side of the view.
    margin_eighths: i128,
    /// Coverage still left beyond the view when a replacement is requested,
    /// so it can arrive before the retained edge scrolls into sight.
    guard_eighths: i128,
    /// A retained window wider than this many views is too coarse.
    max_scale: i128,
}

/// Other views: half a view per side, refilled with an eighth in reserve.
const DEFAULT: Policy = Policy { margin_eighths: 4, guard_eighths: 1, max_scale: 3 };
/// Timeline: two views per side, refilled with a whole view still in
/// reserve, so a fast scrub or a replay never reaches an unloaded edge.
const TIMELINE: Policy = Policy { margin_eighths: 16, guard_eighths: 8, max_scale: 7 };
/// The window to hold for `view`. Returns `held` unchanged while it covers the
/// view with a guard band (or reaches the source bound) at adequate
/// resolution; otherwise a fresh window with headroom on both sides.
pub fn window(view: (Ns, Ns), held: Option<(Ns, Ns)>, full: (Ns, Ns)) -> (Ns, Ns) {
    window_toward(view, held, full, 0)
}

/// Trace envelopes keep their normal paused resolution, but a replay needs
/// enough source-time coverage to survive the measured request round trip.
pub fn window_toward(view: (Ns, Ns), held: Option<(Ns, Ns)>, full: (Ns, Ns), travel: i128) -> (Ns, Ns) {
    retained(view, held, full, DEFAULT, travel)
}

/// Timeline drags retain two views on either side and refill with a whole
/// view still in reserve. Other views keep their existing retention policy.
pub fn timeline_window(view: (Ns, Ns), held: Option<(Ns, Ns)>, full: (Ns, Ns)) -> (Ns, Ns) {
    timeline_window_toward(view, held, full, 0)
}

/// [`timeline_window`] for a view that keeps moving, as in replay: `travel`
/// is the signed distance the view covers while about one request is
/// answered. The window reaches that much further in the direction of
/// travel, and is refilled while half of it is still in reserve, so a view
/// moving faster than its width per request never outruns loaded data.
pub fn timeline_window_toward(view: (Ns, Ns), held: Option<(Ns, Ns)>, full: (Ns, Ns), travel: i128) -> (Ns, Ns) {
    if timeline_headroom() {
        retained(view, held, full, TIMELINE, travel)
    } else {
        window(view, held, full)
    }
}

/// Same-build automation comparison only; no product setting or runtime
/// change. The ordinary build always uses the Timeline retention policy.
pub fn timeline_headroom() -> bool {
    #[cfg(feature = "automation")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("VIEWALYZER_AUTOMATION_TIMELINE_LEGACY_HEADROOM")
            .as_deref() != Some(std::ffi::OsStr::new("1")))
    }
    #[cfg(not(feature = "automation"))]
    { true }
}

/// The retained Timeline window needs more columns and exact rows than the
/// former two-view budget, never an unbounded scan. Half again stays within
/// what the stores accept (3072 frame columns, 6144 overlay columns, 4096
/// exact incidents); a wider window shares those caps across its views.
pub fn timeline_budget(previous: usize) -> usize {
    if timeline_headroom() { previous.saturating_mul(3) / 2 } else { previous }
}

fn retained(view: (Ns, Ns), held: Option<(Ns, Ns)>, full: (Ns, Ns), policy: Policy, travel: i128) -> (Ns, Ns) {
    let width = (view.1 as i128 - view.0 as i128).max(1);
    let ahead = travel.unsigned_abs().min(i128::MAX as u128) as i128;
    // Extra reach and reserve toward lower and higher times.
    let (lead_lo, lead_hi) = if travel < 0 { (ahead, 0) } else { (0, ahead) };
    if let Some(h) = held {
        let guard = width.saturating_mul(policy.guard_eighths) / 8;
        let (guard_lo, guard_hi) = (guard.saturating_add(lead_lo / 2), guard.saturating_add(lead_hi / 2));
        let left = h.0 <= view.0 && (h.0 <= full.0 || view.0 as i128 - h.0 as i128 >= guard_lo);
        let right = h.1 >= view.1 && (h.1 >= full.1 || h.1 as i128 - view.1 as i128 >= guard_hi);
        if left && right && h.1 as i128 - h.0 as i128 <= width.saturating_mul(policy.max_scale).saturating_add(ahead) {
            return h;
        }
    }
    let margin = width.saturating_mul(policy.margin_eighths) / 8;
    let clamp = |t: i128| t.clamp(full.0 as i128, full.1.max(full.0) as i128) as Ns;
    (
        clamp((view.0 as i128).saturating_sub(margin.saturating_add(lead_lo))),
        clamp((view.1 as i128).saturating_add(margin.saturating_add(lead_hi))),
    )
}

/// Columns for `window` that keep about one column per visible pixel.
pub fn columns(visible: usize, view: (Ns, Ns), window: (Ns, Ns), cap: usize) -> usize {
    let width = (view.1 as i128 - view.0 as i128).max(1);
    let held = (window.1 as i128 - window.0 as i128).max(1);
    ((visible.max(1) as i128 * held + width - 1) / width).clamp(1, cap.max(1) as i128) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn fresh_window_has_headroom_and_respects_source_bounds() {
        assert_eq!(window((400, 480), None, (0, 1000)), (360, 520));
        assert_eq!(window((0, 1000), None, (0, 1000)), (0, 1000));
        assert_eq!(window((10, 110), None, (0, 1000)), (0, 160));
        assert_eq!(window((950, 1000), None, (0, 1000)), (925, 1000));
    }

    #[test]
    fn narrow_trace_replay_keeps_frame_travel_then_refines_when_paused() {
        let ms=1_000_000;
        let full=(0,1_000*ms);
        let view=(200*ms,203*ms);
        let held=window_toward(view,None,full,250*ms as i128);
        for frame in 1..=6 {
            let moved=(view.0+frame*16*ms,view.1+frame*16*ms);
            assert_eq!(window_toward(moved,Some(held),full,250*ms as i128),held);
        }
        let reverse=window_toward(view,Some(held),full,-250*ms as i128);
        assert_eq!(reverse.0,full.0);
        assert!(reverse.1<held.1);
        let paused=window_toward(view,Some(held),full,0);
        assert_eq!(paused,window(view,None,full));
        assert_eq!(paused.1-paused.0,6*ms);
        assert_eq!(window_toward((997*ms,1_000*ms),None,full,250*ms as i128).1,full.1);
    }

    #[test]
    fn scrubbing_inside_the_guard_band_keeps_the_window() {
        let full = (0, 100_000);
        let held = window((40_000, 41_000), None, full);
        assert_eq!(held, (39_500, 41_500));
        // Three eighths of a view may pass before a replacement is needed.
        for start in (40_000..=40_375).step_by(25) {
            assert_eq!(window((start, start + 1000), Some(held), full), held);
        }
        let next = window((40_400, 41_400), Some(held), full);
        assert_eq!(next, (39_900, 41_900));
        // A window clamped at the source edge never needs a guard there.
        let edge = window((0, 1000), None, full);
        assert_eq!(window((0, 1000), Some(edge), full), edge);
        assert_eq!(window((300, 1300), Some(edge), full), edge);
    }

    #[test]
    fn zoom_replaces_windows_that_are_too_narrow_or_too_coarse() {
        let full = (0, 1_000_000);
        let held = window((500_000, 508_000), None, full);
        // Zoom-out: the retained margins are consumed.
        assert_ne!(window((497_000, 511_000), Some(held), full), held);
        // A modest zoom-in keeps the window; a deep one refines it.
        assert_eq!(window((501_000, 507_000), Some(held), full), held);
        assert_ne!(window((503_000, 505_000), Some(held), full), held);
        // The whole source stays in use until it is three views wide.
        assert_eq!(window((0, 400_000), Some(full), full), full);
        assert_ne!(window((0, 300_000), Some(full), full), full);
    }

    #[test]
    fn columns_scale_with_headroom_and_stay_bounded() {
        assert_eq!(columns(1000, (100, 200), (50, 250), 4096), 2000);
        assert_eq!(columns(1000, (100, 200), (100, 200), 4096), 1000);
        assert_eq!(columns(1500, (100, 200), (0, 300), 2048), 2048);
        assert_eq!(columns(0, (5, 5), (5, 5), 2048), 1);
    }

    #[test]
    fn timeline_refills_before_either_loaded_edge_is_visible() {
        let full = (0, 100_000);
        let held = retained((40_000, 41_000), None, full, TIMELINE, 0);
        assert_eq!(held, (38_000, 43_000));
        assert_eq!(timeline_budget(2048), 3072);
        for start in (39_000..=41_000).step_by(50) {
            assert_eq!(retained((start, start+1000), Some(held), full, TIMELINE, 0), held);
        }
        for start in [38_999, 41_001] {
            let next = retained((start, start+1000), Some(held), full, TIMELINE, 0);
            assert_ne!(next, held);
            // Refilling starts while a whole view beyond the view is loaded.
            assert!(held.0 + 999 <= start && held.1 >= start + 1999);
            assert_eq!(next.1-next.0, 5000);
        }
        assert_eq!(retained((0,1000), None, full, TIMELINE, 0), (0,3000));
        assert_eq!(retained((99_000,100_000), None, full, TIMELINE, 0), (97_000,100_000));
        // A modest zoom-in keeps the window; a deep one refines it.
        assert_eq!(retained((40_100,40_900), Some(held), full, TIMELINE, 0), held);
        assert_eq!(retained((40_250,40_750), Some(held), full, TIMELINE, 0), (39_250,41_750));
        assert_eq!(columns(1024, (40_000,41_000), held, 3072), 3072);
        assert_eq!(retained((Ns::MIN, Ns::MAX), None, (Ns::MIN, Ns::MAX), TIMELINE, 0), (Ns::MIN, Ns::MAX));
    }

    #[test]
    fn a_moving_view_reaches_ahead_by_its_travel_and_refills_with_half_in_reserve() {
        let full = (0, 1_000_000);
        let still = retained((40_000, 41_000), None, full, TIMELINE, 0);
        // Forward travel of three views per request: the held window has only
        // two views ahead, less than a view plus half the travel.
        let moving = retained((40_000, 41_000), Some(still), full, TIMELINE, 3000);
        assert_eq!(moving, (38_000, 46_000));
        // It is kept until a view plus half the travel is left ahead.
        for start in (40_000..=42_500).step_by(100) {
            assert_eq!(retained((start, start+1000), Some(moving), full, TIMELINE, 3000), moving);
        }
        let next = retained((42_501, 43_501), Some(moving), full, TIMELINE, 3000);
        assert_eq!(next, (40_501, 48_501));
        // The visible range is loaded the whole time the replacement runs.
        assert!(moving.0 <= 42_501 && moving.1 >= 43_501 + 2000);
        // Reverse replay reaches toward earlier times.
        assert_eq!(retained((40_000, 41_000), Some(still), full, TIMELINE, -3000), (35_000, 43_000));
        // Stopping refines the wide window back to two views per side.
        assert_eq!(retained((40_000, 41_000), Some(moving), full, TIMELINE, 0), still);
        // Travel never overflows at the extremes of time.
        assert_eq!(retained((Ns::MAX - 10, Ns::MAX), None, (Ns::MIN, Ns::MAX), TIMELINE, i128::MAX), (Ns::MAX - 30, Ns::MAX));
        assert_eq!(retained((Ns::MIN, Ns::MIN + 10), None, (Ns::MIN, Ns::MAX), TIMELINE, i128::MIN), (Ns::MIN, Ns::MIN + 30));
    }
}
/// Retained data coverage, independent of whether a time range contains spans.
/// An empty task lane is valid data; an uncovered range is not.
pub fn covered_width(loaded: (Ns, Ns), view: (Ns, Ns)) -> i128 {
    (loaded.1.min(view.1) as i128 - loaded.0.max(view.0) as i128).max(0)
}
