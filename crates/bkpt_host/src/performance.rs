// SPDX-License-Identifier: GPL-3.0-or-later
//! Studio's diagnostic overlay, using its bounded collector and Zed's window profiler.

use bkpt_debug_ui::{
    DebugWorkspace,
    perf::{Profiler, Scope},
};
use gpui::{
    prelude::*,
    profiler::{FrameDurationSnapshot, InputLatencySnapshot},
    *,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use util::ResultExt;
use va_gpui_kit::theme::{MONO_FONT, current_palette, sp};

pub struct Changed;
pub struct PerformanceOverlay {
    debugger: WeakEntity<DebugWorkspace>,
    profiler: Profiler,
    pub enabled: bool,
    frozen: bool,
    detailed: bool,
    interval_ms: u64,
    baseline: Option<(FrameDurationSnapshot, InputLatencySnapshot)>,
    snapshot: Value,
    lines: Vec<String>,
    timer: Option<Task<()>>,
    #[cfg(feature = "automation")]
    native_views: Option<gpui::profiler::journal::ForegroundJournalCollector>,
}
impl EventEmitter<Changed> for PerformanceOverlay {}

impl PerformanceOverlay {
    pub fn new(debugger: &Entity<DebugWorkspace>, cx: &App) -> Self {
        Self {
            debugger: debugger.downgrade(),
            profiler: debugger.read(cx).profiler(),
            enabled: false,
            frozen: false,
            detailed: true,
            interval_ms: 500,
            baseline: None,
            snapshot: Value::Null,
            lines: Vec::new(),
            timer: None,
            #[cfg(feature = "automation")]
            native_views: None,
        }
    }

    pub fn size(&self, window: &Window) -> Size<Pixels> {
        size(
            sp(620.).min(window.viewport_size().width - sp(32.)),
            sp(100. + self.lines.len() as f32 * 16.).min(window.viewport_size().height - sp(100.)),
        )
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enabled = !self.enabled;
        self.profiler.set_enabled(self.enabled);
        self.timer.take();
        if self.enabled {
            self.reset(window, cx);
            self.timer = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    let Ok(interval) = this.read_with(cx, |this, _| this.interval_ms) else {
                        break;
                    };
                    let interval = Duration::from_millis(interval);
                    let started = Instant::now();
                    cx.background_executor().timer(interval).await;
                    if this
                        .update_in(cx, |this, window, cx| {
                            this.profiler.record(
                                Scope::SchedulerDelay,
                                started.elapsed().saturating_sub(interval),
                            );
                            if !this.frozen {
                                this.capture(window, cx);
                                // Refresh this cached overlay only, never the debugger's panel tree.
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        } else {
            #[cfg(feature = "automation")]
            {
                self.native_views = None;
            }
            self.baseline = None;
            self.snapshot = Value::Null;
            self.lines.clear();
        }
        cx.emit(Changed);
        cx.notify();
    }

    pub fn reset(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.profiler.reset();
        #[cfg(feature = "automation")]
        {
            self.native_views = Some(cx.foreground_journal().collector());
        }
        self.baseline = Some((
            window.frame_duration_snapshot(),
            window.input_latency_snapshot(),
        ));
        self.frozen = false;
        self.capture(window, cx);
        cx.notify();
    }

    pub fn copy(&self, cx: &mut App) {
        if self.enabled {
            if let Some(json) = serde_json::to_string_pretty(&self.snapshot).log_err() {
                cx.write_to_clipboard(ClipboardItem::new_string(json));
            }
        }
    }

    #[cfg(feature = "automation")]
    pub fn snapshot(&self) -> Value {
        self.snapshot.clone()
    }

    #[cfg(feature = "automation")]
    pub fn native_view_timings(&mut self) -> Value {
        use gpui::profiler::journal::{ForegroundEvent, ForegroundJournalEntry};
        let Some(collector) = self.native_views.as_mut() else {
            return Value::Null;
        };
        let drained = collector.collect_unseen();
        let mut views = std::collections::BTreeMap::<_, (u64, f64, f64)>::new();
        for entry in drained.entries {
            if let ForegroundJournalEntry::Event(ForegroundEvent::View(view)) = entry {
                let stats = views.entry((view.name, view.phase.as_str())).or_default();
                let duration = view.self_duration.as_secs_f64() * 1000.;
                stats.0 += 1;
                stats.1 += duration;
                stats.2 = stats.2.max(duration);
            }
        }
        let mut views: Vec<_> = views.into_iter().collect();
        views.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
        json!({"measurement":"All foreground windows since Reset/last views read; only native view phases with at least 0.5 ms self time. Child views excluded. Bounded native journal may lose entries.",
            "lost":drained.lost, "views":views.into_iter().map(|((name, phase), (count, total, max))|
                json!({"name":name, "phase":phase, "count":count, "totalMs":total, "meanMs":total / count as f64, "maxMs":max})).collect::<Vec<_>>()})
    }

    pub(super) fn capture(&mut self, window: &Window, cx: &App) {
        let Some((baseline_frames, baseline_input)) = &self.baseline else {
            return;
        };
        let frames = window.frame_duration_snapshot();
        let input = window.input_latency_snapshot();
        macro_rules! distribution {
            ($current:expr, $baseline:expr, $scale:expr) => {{
                let mut histogram = $current.clone();
                if let Err(error) = histogram.subtract(&$baseline) {
                    log::warn!("Performance histogram changed baseline: {error}");
                }
                let count = histogram.len();
                json!({"count":count,
                    "mean": (count > 0).then(|| histogram.mean() / $scale),
                    "p50": (count > 0).then(|| histogram.value_at_quantile(0.50) as f64 / $scale),
                    "p95": (count > 0).then(|| histogram.value_at_quantile(0.95) as f64 / $scale),
                    "max": (count > 0).then(|| histogram.max() as f64 / $scale)})
            }};
        }
        let distributions = json!({
            "window CPU draw": distribution!(frames.draw_duration_histogram, baseline_frames.draw_duration_histogram, 1e6),
            "dirty to present": distribution!(frames.dirty_to_present_histogram, baseline_frames.dirty_to_present_histogram, 1e6),
            "animation interval": distribution!(frames.present_interval_histogram, baseline_frames.present_interval_histogram, 1e6),
            "input to frame": distribution!(input.latency_histogram, baseline_input.latency_histogram, 1e6),
        });
        let pacing: Vec<_> = frames.by_refresh_interval.iter().map(|frame| {
            let frame = baseline_frames.by_refresh_interval.iter()
                .find(|base| base.refresh_interval == frame.refresh_interval)
                .map_or_else(|| frame.clone(), |base| frame.since(base));
            json!({"refreshMs":frame.refresh_interval.map(|interval| interval.as_secs_f64() * 1000.),
                "drawn":frame.frames_drawn, "onTime":frame.frames_on_time,
                "late":frame.frames_late, "missedRefreshes":frame.missed_refreshes,
                "unmeasured":frame.frames_unmeasured, "lateInputFrames":frame.input_frames_late})
        }).collect();
        let workload = self
            .debugger
            .upgrade()
            .map(|debugger| debugger.read(cx).performance_workload());
        self.snapshot = json!({
            "build": if cfg!(debug_assertions) { "development" } else { "release" },
            "measurement": "CPU draw and native window/input timings since Reset; GPU execution excluded. Hidden tests do not measure presentation. UI scopes overlap. Redraw cadence is not display FPS.",
            "refreshMs":self.interval_ms, "windowMs":distributions, "pacing":pacing,
            "inputEventsPerFrame":distribution!(input.events_per_frame_histogram, baseline_input.events_per_frame_histogram, 1.),
            "inputSamplesExcluded":input.mid_draw_events_dropped.saturating_sub(baseline_input.mid_draw_events_dropped),
            "workload":workload, "debugger":self.profiler.snapshot(),
        });
        self.lines = vec![
            format!(
                "{} build · samples since Reset",
                self.snapshot["build"].as_str().unwrap_or("unknown")
            ),
            format!(
                "{:<20} {:>7} {:>7} {:>7} {:>7}  {:>6}",
                "window / ms", "mean", "p50", "p95", "max", "count"
            ),
        ];
        if let Some(distributions) = distributions.as_object() {
            for (name, stats) in distributions {
                self.lines.push(format!(
                    "{name:<20} {} {} {} {}  {:>6}",
                    number(&stats["mean"]),
                    number(&stats["p50"]),
                    number(&stats["p95"]),
                    number(&stats["max"]),
                    stats["count"]
                ));
            }
        }
        for display in &pacing {
            self.lines.push(format!(
                "Refresh {} ms · drawn {} · on time {} · late {}",
                number(&display["refreshMs"]).trim(),
                display["drawn"],
                display["onTime"],
                display["late"]
            ));
            self.lines.push(format!(
                "Missed refreshes {} · late input {} · unmeasured {}",
                display["missedRefreshes"], display["lateInputFrames"], display["unmeasured"]
            ));
        }
        let workload = &self.snapshot["workload"];
        self.lines.push(format!(
            "{} cores · {} images · {} open panels · {} symbols ({} loading)",
            workload["cores"],
            workload["images"],
            workload["panels"],
            workload["symbols"],
            workload["catalogsLoading"]
        ));
        self.lines.push(format!(
            "{} watches · {} retained samples · input excluded {}",
            workload["watches"], workload["retainedSamples"], self.snapshot["inputSamplesExcluded"]
        ));
        if self.detailed {
            self.lines.extend(self.profiler.overlay_lines());
            self.lines.push(format!(
                "Symbol rows built: last workspace pass {} · max {}",
                self.snapshot["debugger"]["last_frame"]["symbol rows"],
                self.snapshot["debugger"]["max_frame"]["symbol rows"]
            ));
        }
    }
}

fn number(value: &Value) -> String {
    value
        .as_f64()
        .map(|value| format!("{value:7.2}"))
        .unwrap_or_else(|| "      —".into())
}

impl Render for PerformanceOverlay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.enabled {
            return div().into_any_element();
        }
        let p = current_palette(cx);
        // Geometry and chrome follow Studio's overlay; only this entity refreshes.
        div()
            .id("performance-overlay")
            .debug_selector(|| "performance-overlay".into())
            .size_full()
            .p(sp(10.))
            .rounded(sp(4.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.surface_2)
            .shadow(p.shadow())
            .text_color(p.text)
            .font_family(MONO_FONT)
            .text_size(sp(11.))
            .line_height(sp(16.))
            .flex()
            .flex_col()
            .gap(sp(5.))
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(6.))
                    .child(div().flex_1().child("Performance"))
                    .child(
                        Button::new("perf-detail")
                            .ghost()
                            .xsmall()
                            .label(if self.detailed { "Summary" } else { "Details" })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.detailed = !this.detailed;
                                this.capture(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("perf-interval")
                            .ghost()
                            .xsmall()
                            .label(format!("{} ms", self.interval_ms))
                            .tooltip("Overlay refresh interval: 250, 500 or 1000 ms")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.interval_ms = match this.interval_ms {
                                    250 => 500,
                                    500 => 1000,
                                    _ => 250,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("perf-freeze")
                            .ghost()
                            .xsmall()
                            .label(if self.frozen { "Resume" } else { "Freeze" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.frozen = !this.frozen;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("perf-reset")
                            .ghost()
                            .xsmall()
                            .label("Reset")
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    )
                    .child(
                        Button::new("perf-copy")
                            .ghost()
                            .xsmall()
                            .label("Copy")
                            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                    )
                    .child(
                        Button::new("perf-close")
                            .ghost()
                            .xsmall()
                            .label("×")
                            .tooltip("Close performance overlay")
                            .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
                    ),
            )
            .child(
                div()
                    .id("performance-lines")
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(
                        self.lines
                            .iter()
                            .cloned()
                            .map(|line| div().whitespace_nowrap().child(line)),
                    ),
            )
            .child(
                div()
                    .text_color(p.text_dim)
                    .child("CPU timings · nested scopes overlap · GPU execution excluded"),
            )
            .child(
                div()
                    .text_color(p.text_dim)
                    .child("Redraw cadence is not display FPS. — means no measured samples."),
            )
            .into_any_element()
    }
}
