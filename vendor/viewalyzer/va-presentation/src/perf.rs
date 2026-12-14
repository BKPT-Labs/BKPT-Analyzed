// SPDX-License-Identifier: GPL-3.0-or-later
//! Debug/perf instrumentation. Everything here compiles to nothing unless the
//! `perf` cargo feature is on (`--features perf`), so the shipping binary pays
//! zero cost. With the feature: frame timing, per-scope timers (panel paints,
//! store loads, capture phases) and an on-screen overlay (top-left).
//!
//! Usage: `perf::scope("panel:Timeline")` returns a guard that records its
//! lifetime; `perf::frame_begin()` at the top of the root render; `perf::note()`
//! for one-off durations (e.g. a load). Values are kept in a thread-local ring
//! and rendered by `render_overlay`.

#[cfg(feature = "perf")]
mod imp {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    #[derive(Default)]
    pub struct Stats {
        pub frames: u64,
        pub last_frame: Duration,
        pub ema_frame_us: f64,
        pub worst_frame: Duration,
        pub last_frame_start: Option<Instant>,
        /// Frame-to-frame interval EMA / worst, in us. Idle gaps (> 1 s
        /// without a render) are excluded: gpui only renders on demand, so
        /// FPS is only meaningful across continuous rendering.
        pub ema_interval_us: f64,
        pub worst_interval_us: f64,
        /// scope name -> (last, worst, count, total)
        pub scopes: BTreeMap<&'static str, (Duration, Duration, u64, Duration)>,
        /// one-off notes: name -> last duration
        pub notes: BTreeMap<String, Duration>,
    }

    thread_local! {
        pub static STATS: RefCell<Stats> = RefCell::new(Stats::default());
    }

    pub struct Scope {
        name: &'static str,
        start: Instant,
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            let d = self.start.elapsed();
            STATS.with(|s| {
                let mut s = s.borrow_mut();
                let e = s
                    .scopes
                    .entry(self.name)
                    .or_insert((Duration::ZERO, Duration::ZERO, 0, Duration::ZERO));
                e.0 = d;
                if d > e.1 {
                    e.1 = d;
                }
                e.2 += 1;
                e.3 += d;
            });
        }
    }

    pub fn scope(name: &'static str) -> Scope {
        Scope {
            name,
            start: Instant::now(),
        }
    }

    pub fn frame_begin() -> Instant {
        let now = Instant::now();
        STATS.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(prev) = s.last_frame_start {
                let us = now.duration_since(prev).as_micros() as f64;
                if us < 1_000_000.0 {
                    s.ema_interval_us = if s.ema_interval_us <= 0.0 {
                        us
                    } else {
                        s.ema_interval_us * 0.9 + us * 0.1
                    };
                    s.worst_interval_us = s.worst_interval_us.max(us);
                }
            }
            s.last_frame_start = Some(now);
            s.frames += 1;
        });
        now
    }

    /// Called when the frame that began at `start` has been presented.
    pub fn frame_done(start: Instant) {
        let d = start.elapsed();
        STATS.with(|s| {
            let mut s = s.borrow_mut();
            s.last_frame = d;
            let us = d.as_micros() as f64;
            s.ema_frame_us = if s.frames <= 1 {
                us
            } else {
                s.ema_frame_us * 0.9 + us * 0.1
            };
            if d > s.worst_frame {
                s.worst_frame = d;
            }
        });
    }

    pub fn note(name: &str, d: Duration) {
        STATS.with(|s| {
            s.borrow_mut().notes.insert(name.to_string(), d);
        });
    }

    /// Begin a fresh measurement interval without restarting the app. This is
    /// used after a large recording has fully loaded so interaction metrics do
    /// not retain cold analysis and dock-construction stalls.
    pub fn reset() {
        STATS.with(|s| *s.borrow_mut() = Stats::default());
    }

    /// Lines for the overlay.
    pub fn snapshot() -> Vec<String> {
        STATS.with(|s| {
            let s = s.borrow();
            let mut v = vec![format!(
                "frames {}  frame {:.1} ms (ema {:.1}, worst {:.1})",
                s.frames,
                s.last_frame.as_secs_f64() * 1e3,
                s.ema_frame_us / 1e3,
                s.worst_frame.as_secs_f64() * 1e3
            )];
            if s.ema_interval_us > 0.0 {
                v.push(format!(
                    "fps ema {:.1}, worst {:.1}",
                    1e6 / s.ema_interval_us,
                    1e6 / s.worst_interval_us.max(1.0)
                ));
            }
            for (k, (last, worst, n, total)) in &s.scopes {
                v.push(format!(
                    "{k}: {:.2} ms (worst {:.2}, n={n}, avg {:.2}, total {:.1})",
                    last.as_secs_f64() * 1e3,
                    worst.as_secs_f64() * 1e3,
                    total.as_secs_f64() * 1e3 / (*n).max(1) as f64,
                    total.as_secs_f64() * 1e3
                ));
            }
            for (k, d) in &s.notes {
                v.push(format!("{k}: {:.1} ms", d.as_secs_f64() * 1e3));
            }
            v
        })
    }
}

#[cfg(feature = "perf")]
pub use imp::{frame_begin, frame_done, note, reset, scope, snapshot, Scope};

#[cfg(not(feature = "perf"))]
mod imp {
    pub struct Scope;
    #[inline(always)]
    pub fn scope(_name: &'static str) -> Scope {
        Scope
    }
    #[inline(always)]
    pub fn frame_begin() -> std::time::Instant {
        std::time::Instant::now()
    }
    #[inline(always)]
    pub fn frame_done(_start: std::time::Instant) {}
    #[inline(always)]
    pub fn note(_name: &str, _d: std::time::Duration) {}
    #[inline(always)]
    pub fn reset() {}
    #[inline(always)]
    pub fn snapshot() -> Vec<String> {
        Vec::new()
    }
}
#[cfg(not(feature = "perf"))]
pub use imp::{frame_begin, frame_done, note, reset, scope, snapshot, Scope};

pub const ENABLED: bool = cfg!(feature = "perf");
