// SPDX-License-Identifier: GPL-3.0-or-later
//! Bind the native analysis rows to the installed recording session.
use crate::{
    theme::{sp, Palette},
    wire::{self, *},
    Ns, PresentationSession, RecordingSource,
};
use gpui::{prelude::*, *};
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};
type Curve = Vec<(Ns, f64)>;
use va_presentation::timeline::gutters::*;

pub(crate) struct Band {
    row: RowData,
    scope: String,
    capacity: Option<i64>,
}
impl Band {
    pub(crate) fn new(kind: GutterKind, band: wire::Band) -> Self {
        let points = |raw: Vec<(Ns, Option<f64>)>| {
            raw.into_iter()
                .map(|(t, v)| (t, v.unwrap_or(f64::NAN)))
                .collect::<Curve>()
        };
        let mode = match kind {
            GutterKind::Cpu => PaintMode::Line,
            GutterKind::Stack | GutterKind::Heap => PaintMode::Step,
            GutterKind::Intensity => PaintMode::Heat,
            GutterKind::Timing | GutterKind::Interval => PaintMode::Scatter,
            GutterKind::Overview => PaintMode::Overview,
        };
        Self {
            scope: band.scope,
            capacity: band.capacity,
            row: RowData {
                series: GutterSeries::new(points(band.points)),
                mode,
                bands: Arc::new(
                    band.bands
                        .into_iter()
                        .map(|(n, p)| (n, points(p)))
                        .collect(),
                ),
                failures: Arc::new(band.failures),
                capacity: if kind == GutterKind::Cpu {
                    Some(100.)
                } else {
                    band.capacity.map(|n| n as f64)
                },
            },
        }
    }
}
pub(crate) trait Source {
    fn bounds(&self) -> (Ns, Ns);
    fn gutter_choices(&self) -> (Vec<String>, Vec<String>);
    fn gutter(
        &self,
        k: GutterKind,
        c: GutterConfig,
        v: (Ns, Ns),
    ) -> (Option<Rc<Band>>, bool, Option<String>);
    fn gutter_value(&self, k: GutterKind, c: GutterConfig, t: Ns) -> Option<f64>;
}
impl Source for RecordingSource {
    fn bounds(&self) -> (Ns, Ns) {
        self.bounds
    }
    fn gutter_choices(&self) -> (Vec<String>, Vec<String>) {
        self.gutter_choices()
    }
    fn gutter(
        &self,
        k: GutterKind,
        c: GutterConfig,
        v: (Ns, Ns),
    ) -> (Option<Rc<Band>>, bool, Option<String>) {
        self.gutter(k, c, v)
    }
    fn gutter_value(&self, k: GutterKind, c: GutterConfig, t: Ns) -> Option<f64> {
        self.gutter_value(k, c, t)
    }
}
pub(crate) struct LiveRows {
    bounds: (Ns, Ns),
    config: Option<GutterConfig>,
    choices: Option<(Vec<String>, Vec<String>)>,
    rows: HashMap<GutterKind, (Result<Rc<Band>, String>, Option<f64>)>,
    pub demand: RefCell<wire::LiveMetricRequest>,
}
impl LiveRows {
    pub fn new(bounds: (Ns, Ns), data: wire::LiveMetrics) -> Self {
        Self {
            bounds,
            config: data.config,
            choices: data.choices,
            rows: data
                .rows
                .into_iter()
                .map(|(k, row, value)| (k, (row.map(|b| Rc::new(Band::new(k, b))), value)))
                .collect(),
            demand: Default::default(),
        }
    }
}
impl Source for LiveRows {
    fn bounds(&self) -> (Ns, Ns) {
        self.bounds
    }
    fn gutter_choices(&self) -> (Vec<String>, Vec<String>) {
        self.demand.borrow_mut().choices = true;
        self.choices.clone().unwrap_or_default()
    }
    fn gutter(
        &self,
        k: GutterKind,
        c: GutterConfig,
        _: (Ns, Ns),
    ) -> (Option<Rc<Band>>, bool, Option<String>) {
        let mut demand = self.demand.borrow_mut();
        demand.config = Some(c.clone());
        if !demand.rows.contains(&k) {
            demand.rows.push(k);
        }
        match self
            .rows
            .get(&k)
            .filter(|_| self.config.as_ref() == Some(&c))
        {
            Some((Ok(row), _)) => (Some(row.clone()), true, None),
            Some((Err(e), _)) => (None, true, Some(e.clone())),
            None => (None, false, None),
        }
    }
    fn gutter_value(&self, k: GutterKind, _: GutterConfig, t: Ns) -> Option<f64> {
        self.demand.borrow_mut().cursor = Some(t);
        self.rows.get(&k).and_then(|r| r.1)
    }
}
pub(crate) fn render(
    app: &PresentationSession,
    p: &Palette,
    source: &dyn Source,
    view: (Ns, Ns),
    cx: &mut Context<PresentationSession>,
) -> Option<AnyElement> {
    let rows = visible(app);
    if rows.is_empty() {
        return None;
    }
    let (tasks, intervals) =
        if rows.contains(&GutterKind::Timing) || rows.contains(&GutterKind::Interval) {
            source.gutter_choices()
        } else {
            Default::default()
        };
    let (from, to) = select_intervals(app, &intervals);
    let cfg = GutterConfig {
        window: cpu_window_ns(app),
        bands: app.settings.toggle(CPU_TASKS),
        task: select_tasks(app, &tasks),
        period: configured_metric(app) == "period",
        from,
        to,
    };
    gutter_stack(
        app,
        p,
        rows,
        |kind, cx| {
            let (band, ready, error) = source.gutter(kind, cfg.clone(), view);
            let band = band.unwrap_or_else(|| Rc::new(Band::new(kind, Default::default())));
            let (title, subtitle) = row_title(
                kind,
                cfg.window,
                cfg.bands,
                &cfg.task,
                if cfg.period { "period" } else { "exec" },
                &cfg.from,
                &cfg.to,
                &band.scope,
                band.capacity,
            );
            let reference = app.navigation.hover.or(app.timeline_pinned_time());
            let current = reference.map(|t| {
                let v = if matches!(kind, GutterKind::Overview | GutterKind::Intensity) {
                    sample_at(&band.row.series.curve, t)
                } else {
                    source.gutter_value(kind, cfg.clone(), t)
                };
                v.map(|v| format_value(kind, v))
                    .unwrap_or_else(|| "unknown".into())
            });
            let subtitle = error.clone().unwrap_or_else(|| {
                if ready {
                    subtitle
                } else {
                    "Computing metrics...".into()
                }
            });
            let label = current.clone().unwrap_or_else(|| subtitle.clone());
            draw_gutter_band(
                app,
                *p,
                band.row.clone(),
                kind,
                source.bounds(),
                view,
                148.,
                cfg.window,
                title,
                subtitle,
                label,
                current.is_some(),
                ready,
                error,
                |_| {},
                cx,
            )
        },
        cx,
    )
}
pub(crate) fn options(
    app: &PresentationSession,
    p: &Palette,
    source: Option<&dyn Source>,
    (ui_font, font_size): (SharedString, Pixels),
    cx: &mut Context<PresentationSession>,
) -> AnyElement {
    let label_size = f32::from(font_size) / crate::theme::ui_scale();
    let mut bar = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .font_family(ui_font)
        .child(
            div().flex().justify_end().pt(sp(4.)).pr(sp(6.)).child(
                div()
                    .id("timeline-options")
                    .debug_selector(|| "timeline-options".into())
                    .size(sp(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(sp(3.))
                    .hover(|d| d.bg(p.card_active_bg))
                    .cursor_pointer()
                    .child(va_presentation::icon("settings", 14., p.text_muted))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.timeline_options_open = !this.timeline_options_open;
                        cx.notify();
                    })),
            ),
        );
    if app.timeline_options_open {
        let mut options = div()
            .id("timeline-options-scroll")
            .text_size(font_size)
            .text_color(p.text_primary)
            .max_h(sp(260.))
            .overflow_y_scroll()
            .px(sp(10.));
        for (label, key, reverse) in [
            ("Task states", "Hide Timeline Task States", true),
            ("Inversions", "Hide Timeline Inversions", true),
            ("Priority order", "Timeline Order By Priority", false),
        ] {
            options = options.child(
                div()
                    .h(sp(22.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .debug_selector(move || format!("timeline-option-{key}"))
                            .child(label),
                    )
                    .child(
                        va_presentation::widgets::toggle(
                            key,
                            app.settings.toggle(key) ^ reverse,
                            p,
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.settings.set_toggle(key, !app.settings.toggle(key));
                            cx.notify();
                        })),
                    ),
            );
        }
        options = options.child(
            div()
                .id("timeline-integrity-mode")
                .h(sp(22.))
                .flex()
                .items_center()
                .cursor_pointer()
                .child(format!(
                    "Integrity markers: {}",
                    app.integrity_highlight.label()
                ))
                .on_click(cx.listener(|app, _, _, cx| {
                    app.integrity_highlight = app.integrity_highlight.next();
                    cx.notify();
                })),
        );
        if let Some(source) = source {
            options = options.child(settings_content(
                app,
                p,
                label_size,
                || Rc::new(source.gutter_choices().0),
                || Rc::new(source.gutter_choices().1),
                |_, _, _| None,
                cx,
            ));
        }
        bar = bar.child(options);
    }
    bar.into_any_element()
}
pub(crate) mod cpu_panel {
    use super::*;
    pub(crate) fn jump_to(
        app: &mut PresentationSession,
        t: Ns,
        cx: &mut Context<PresentationSession>,
    ) {
        if let Some(source) = &app.recording {
            let full = source.bounds;
            let span = ((full.1 - full.0) / 100).max(1_000_000);
            app.set_inspection_view(
                va_presentation::time_controls::clamp_view(t - span / 2, t + span / 2, full),
                full,
            );
            app.navigation.flash = Some((t, std::time::Instant::now()));
            va_presentation::navigation::TimeController::pin(app, t, cx);
        }
    }
}

impl GutterController for PresentationSession {
    fn named_setting(&self, key: &str) -> Option<&String> {
        self.settings.named.get(key)
    }
    fn set_named_setting(&mut self, key: String, value: String) {
        self.settings.named.insert(key, value);
        self.dirty = true;
    }
    fn enabled(&self, key: &str) -> bool {
        self.settings.toggle(key)
    }
    fn set_enabled(&mut self, key: &str, value: bool) {
        self.settings.set_toggle(key, value);
        self.dirty = true;
    }
    fn jump_to(&mut self, time: Ns, cx: &mut Context<Self>) {
        cpu_panel::jump_to(self, time, cx);
    }
}
