// SPDX-License-Identifier: GPL-3.0-or-later
use va_view_data::wire::{LIVE_GLIDE_LAG_NS, LIVE_PRESENTATION_DELAY_NS};
type Ns = i64;
/// One presentation clock for every live time plot. Data/model publication is
/// independent: advancing this clock never scans events or rebuilds a model.
pub struct LiveViewport {
    pub span: Ns,
    pub head: Option<Ns>,
    wall: Option<std::time::Instant>,
}

impl Default for LiveViewport {
    // A new capture opens one second wide, fills, then scrolls. The width
    // changes only when the user changes it.
    fn default() -> Self {
        Self {
            span: 1_000_000_000,
            head: None,
            wall: None,
        }
    }
}

pub fn prepared_target(target: Ns, range: (Ns, Ns), since_progress: std::time::Duration) -> Ns {
    let elapsed = since_progress
        .as_nanos()
        .min(LIVE_PRESENTATION_DELAY_NS as u128) as Ns;
    target
        .saturating_sub(LIVE_PRESENTATION_DELAY_NS)
        .saturating_add(elapsed)
        .max(range.0)
        .min(target.min(range.1))
}

impl LiveViewport {
    pub fn with_span(span: Ns) -> Self {
        Self {
            span,
            ..Self::default()
        }
    }
    pub fn advance(&mut self, target: Ns, now: std::time::Instant) -> (Ns, Ns) {
        // Trace's bounded glide: never invent time beyond the acquisition
        // watermark, and re-anchor after a stall, reset or long suspension.
        let head = match (self.head, self.wall) {
            (Some(previous), Some(wall)) => {
                let advanced = previous.saturating_add(
                    now.saturating_duration_since(wall)
                        .as_nanos()
                        .min(Ns::MAX as u128) as Ns,
                );
                if target < previous {
                    previous // an ordinary late publication cannot rewind time
                } else if advanced.saturating_add(LIVE_GLIDE_LAG_NS) < target {
                    target
                } else {
                    advanced.min(target)
                }
            }
            _ => target,
        };
        self.head = Some(head);
        self.wall = Some(now);
        (head.saturating_sub(self.span), head)
    }

    pub fn suspend(&mut self) {
        self.wall = None;
    }
}
