// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Ns;
pub use va_presentation::live::{LiveViewport,prepared_target};
/// Recover only when the native glide would leave available history.
pub(crate) fn projected_window(viewport: &mut LiveViewport, target: Ns, frame: (Ns, Ns), now: std::time::Instant) -> (Ns, Ns) {
    let (_, head) = viewport.advance(target, now);
    // Reopening Timeline may briefly expose an older retained snapshot.
    // Its upper bound cannot rewind a clock that Traces already displayed.
    if head > frame.1 {
        return (head.saturating_sub(viewport.span), head);
    }
    let earliest_head = frame.0.saturating_add(viewport.span).min(frame.1);
    let head = head.clamp(earliest_head, frame.1);
    viewport.head = Some(head);
    (head.saturating_sub(viewport.span), head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn follow_glides_through_retained_history_between_publications() {
        let now = Instant::now();
        let mut clock = LiveViewport::default();
        let query = crate::wire::LiveWindow { span: clock.span, columns: 1000, ..Default::default() };
        clock.advance(68_959_136_235, now);
        // On the G4 the old packet began at 68.305 s while the display
        // still needed 67.959 s. Exercise a still larger burst too.
        for (ms, newest) in [(16, 69_405_490_259), (32, 70_040_000_000)] {
            let retained = (60_000_000_000, newest);
            let (frame, columns) = query.projection(retained, None);
            let target = prepared_target(newest, retained, Duration::ZERO);
            let view = clock.advance(target, now + Duration::from_millis(ms));
            assert_eq!(view.1, 68_959_136_235 + ms as Ns * 1_000_000);
            assert_eq!(view.1 - view.0, clock.span);
            assert!(frame.0 <= view.0 && view.1 <= frame.1);
            assert_eq!(columns, 2100);
        }
        let wide = crate::wire::LiveWindow { columns: 4096, ..query.clone() };
        assert_eq!(wide.projection((0, 5_000_000_000), None), ((2_900_000_000, 5_000_000_000), 4096));
        let tight = crate::wire::LiveWindow { span: 1_000_000, ..query.clone() };
        let (frame, columns) = tight.projection((0, 5_000_000_000), Some(64));
        let effective = columns.min(crate::wire::MAX_OCCUPANCY_CELLS / 64) as i128;
        assert!(effective * 101_000_000 >= 1000 * i128::from(frame.1 - frame.0));
        let held = (67_959_136_235, 68_959_136_235);
        for (range, halt_range) in [(Some(held), None), (None, Some(held))] {
            let inspect = crate::wire::LiveWindow { range, halt_range, ..query.clone() };
            assert_eq!(inspect.projection((60_000_000_000, 70_040_000_000), Some(12)), (held, 1000));
        }
    }

    #[test]
    fn following_covers_a_moving_projection_at_the_selected_zoom() {
        let mut clock = LiveViewport::default();
        let now = Instant::now();
        assert_eq!(projected_window(&mut clock, 100, (0, 100), now), (-999_999_900, 100));
        let frame = (900_000_000, 2_000_000_000);
        let view = projected_window(&mut clock, 1_900_000_000, frame, now + Duration::from_secs(1));
        assert_eq!(view, (900_000_000, 1_900_000_000));
        let next = projected_window(&mut clock, frame.1, frame, now + Duration::from_millis(1016));
        assert_eq!(next, (916_000_000, 1_916_000_000));
        let stale = (0, 1_500_000_000);
        assert_eq!(projected_window(&mut clock, stale.1, stale, now + Duration::from_millis(1032)), next);
    }
}

pub fn window(viewport: &mut LiveViewport, newest: Ns) -> (Ns,Ns) {
    viewport.advance(newest, std::time::Instant::now())
}
