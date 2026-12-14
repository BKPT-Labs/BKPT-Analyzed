// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
/// A dock-local observer of the recording. Capture outlives this view.
pub struct HostedTraces {
    session: Entity<PresentationSession>,
    _changes: Subscription,
    scroll: UniformListScrollHandle,
}
impl HostedTraces {
    pub fn new(session: Entity<PresentationSession>, cx: &mut Context<Self>) -> Self {
        let changes = cx.observe(&session, |_, _, cx| cx.notify());
        Self {
            session,
            _changes: changes,
            scroll: UniformListScrollHandle::new(),
        }
    }
}
impl Render for HostedTraces {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        PresentationSession::track_visible_pane(&self.session, cx.entity_id(), window, cx);
        let pane = (cx.entity_id(), self.scroll.clone());
        self.session
            .update(cx, |session, cx| session.render_traces(pane, cx))
    }
}
fn chart_chip_handle(chip: Stateful<Div>) -> Stateful<Div> {
    chip.child(ChannelIcon)
}

#[derive(IntoElement)]
struct ChannelIcon;

impl RenderOnce for ChannelIcon {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        svg()
            .path("icons/viewalyzer.svg")
            .size(sp(12.))
            .flex_shrink_0()
            .text_color(crate::theme::current_palette(cx).text_secondary)
    }
}

fn trace_output_sources(series: &[TraceSeries]) -> Vec<Arc<crate::RecordingSource>> {
    series
        .iter()
        .find_map(|s| s.signal.clone())
        .into_iter()
        .collect()
}
impl PresentationSession {
    pub(crate) fn render_traces(
        &mut self,
        pane: (EntityId, UniformListScrollHandle),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.empty_halt {
            return va_presentation::time_controls::waiting_panel(
                &crate::theme::current_palette(cx),
                "No events at this halt",
                "Continue to collect the next buffer.",
            );
        }
        let p = crate::theme::current_palette(cx);
        if let Some(error) = self.recording.as_ref().and_then(|s| s.stopped()) {
            return va_presentation::time_controls::waiting_panel(&p, "Recording closed", &error);
        }
        if self.series.is_empty() {
            return va_presentation::time_controls::waiting_panel(
                &p,
                "Waiting for trace samples",
                "Start a capture with a ViewAlyzer configuration.",
            );
        }
        if self.dirty {
            for ch in &mut self.series {
                ch.enum_names = self.settings.enum_map(&ch.name, ch.enum_names.as_ref());
            }
            self.dirty = false;
        }
        if self.navigation.timeline_pan_anchor.is_some()
            || self.navigation.pinned.is_some()
            || self.navigation.time_zoom_drag
        {
            self.freeze();
        }
        if self.halt_series.is_some() && self.halt_id.is_none() {
            return va_presentation::time_controls::waiting_panel(
                &p,
                "Waiting for debugger stop",
                "Pause execution or hit a breakpoint to inspect the buffer.",
            );
        }
        let live = !self.is_held() && self.halt_series.is_none();
        let end = self.end.unwrap_or(0);
        let start = self.start.unwrap_or(end);
        let (start, end, origin) = self.held_bounds.unwrap_or((
            start,
            end,
            self.live_timeline.as_ref().map_or(start, |l| l.origin),
        ));
        let (start, end) = self.halt_range.unwrap_or((start, end));
        let origin = self.halt_origin.unwrap_or(origin);
        let (t0, t1) =
            if live && (self.live_view_demand.is_none() || self.navigation.viewport.is_none()) {
                self.following_window(end)
            } else {
                self.navigation.viewport.unwrap_or((start, end))
            };
        self.navigation.viewport = Some((t0, t1));
        let series = Rc::new(
            self.held
                .as_ref()
                .or(self.halt_series.as_ref())
                .unwrap_or(&self.series)
                .clone(),
        );
        {
            let mut st = self.trace_view.borrow_mut();
            st.reset_for(self.trace_gen, &series);
            st.sync(&series, !live);
            st.index_series(&series, 0);
            if !cx.has_active_drag() {
                st.dragging = false;
            }
        }
        let painted = self.painted.clone();
        let count = series.iter().map(|ch| ch.count).sum();
        let chart = va_presentation::traces::render(
            self,
            Some(pane),
            series.clone(),
            Frame {
                live,
                t0,
                t1: t1.max(t0.saturating_add(1)),
                full: Some((start, end.max(start.saturating_add(1)))),
                t_origin: origin,
                cursor: self.navigation.hover,
                pinned: self.navigation.pinned,
                integrity_markers: self
                    .recording
                    .as_ref()
                    .map(|s| s.display().markers.clone())
                    .unwrap_or_default(),
            },
            &p,
            cx,
        );
        let recording = self.recording.clone();
        let cursor = self.cursor();
        // During a scrub the native chip reads the drawn envelope. Keep the
        // observation on that same ring, without issuing a cursor query.
        let sample = cursor.and_then(|at| {
            series.iter().find_map(|s| {
                let ring = s.samples.borrow();
                let index = ring.partition_point(|p| p.0 <= at).checked_sub(1)?;
                let (t, value) = *ring.get(index)?;
                value.is_finite().then_some((s.id, t, value))
            })
        });
        div()
            .size_full()
            .relative()
            .child(chart)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        if let Some(source) = &recording {
                            source.trace_painted.set(Some(((t0, t1), cursor, sample)));
                        }
                        painted.set((
                            painted.get().0.wrapping_add(1),
                            count,
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        ));
                    },
                )
                .absolute()
                .size_full(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod halt_tests {
    use super::{Arc, Ns, PresentationSession, Sample};
    use crate::wire::{LiveTimeline, LiveWindow, TimelineFrame};
    use std::sync::Mutex;
    use std::time::Instant;

    fn packet(revision: u64, halt_id: u64, range: (Ns, Ns)) -> crate::PreparedLiveTimeline {
        LiveTimeline {
            halt_id: Some(halt_id),
            snapshot: revision,
            revision,
            origin: 0,
            source_range: (0, 30_000),
            os: String::new(),
            settings: None,
            limited: false,
            discontinuities: 0,
            lanes: Vec::new(),
            metrics: Default::default(),
            frame: TimelineFrame {
                range,
                events: 3,
                ..Default::default()
            },
        }
        .into()
    }

    #[test]
    fn each_halt_displays_its_own_samples_and_prepared_timeline_without_input() {
        let mut panel = PresentationSession::default();
        let demand = Arc::new(Mutex::new(Some((Instant::now(), LiveWindow::default()))));
        panel.attach_live_timeline(demand.clone());
        panel.debugger_mode();
        let range = (10_000, 20_000);
        for value in [1., 2.] {
            panel.sample(Sample {
                channel: 1,
                t_ns: range.0,
                value,
            });
            panel.install_halt(value as u64, Some(range));
            let revision = demand.lock().unwrap().as_ref().unwrap().1.revision;
            // A late reply for the preceding stop can have identical times.
            panel.preview_timeline(Ok(packet(revision - 1, value as u64 - 1, range)));
            panel.preview_timeline(Ok(packet(revision, value as u64, (0, 30_000))));
            assert!(panel.live_timeline_state().is_none());
            panel.preview_timeline(Ok(packet(revision, value as u64 - 1, range)));
            assert!(panel.live_timeline_state().is_none());
            panel.preview_timeline(Ok(packet(revision, value as u64, range)));
            assert_eq!(panel.live_timeline_state(), Some((range, 3, 0)));
            assert_eq!(panel.view(), Some(range));
            assert_eq!(panel.counts()[0].1, 1);
            assert_eq!(panel.counts()[0].2, value);
            panel.set_inspection_view((0, 30_000), (0, 30_000));
            assert_eq!(panel.view(), Some(range));
            panel.fit_time_view();
            assert_eq!(panel.view(), Some(range));
        }
        panel.install_halt(3, None);
        assert!(panel.empty_halt);
        assert!(panel.live_timeline_state().is_none());
        assert_eq!(panel.counts()[0].1, 0);
    }
}

impl TraceController for PresentationSession {
    type Source = Arc<crate::RecordingSource>;
    fn trace_state(&self) -> &RefCell<TraceViewState> {
        &self.trace_view
    }
    fn output_sources(series: &[TraceSeries]) -> Vec<Self::Source> {
        trace_output_sources(series)
    }
    fn visible_source(&self) -> Option<Arc<dyn va_presentation::traces::source::VisibleSeries>> {
        self.recording
            .clone()
            .map(|source| source as Arc<dyn va_presentation::traces::source::VisibleSeries>)
    }
    fn channel_chip(chip: Stateful<Div>) -> Stateful<Div> {
        chart_chip_handle(chip)
    }
    fn enum_setting(&self, key: &str) -> Option<String> {
        self.settings.named.get(key).cloned()
    }
    fn set_enum_setting(&mut self, key: String, value: Option<String>) {
        match value {
            Some(text) => {
                self.settings.named.insert(key, text);
            }
            None => {
                self.settings.named.remove(&key);
            }
        }
        self.dirty = true;
    }
    fn has_time_markers(&self) -> bool {
        !self.navigation.measurement_markers.is_empty()
            || !self.navigation.outlier_markers.is_empty()
    }
    fn clear_time_markers(&mut self) -> bool {
        let changed = self.has_time_markers();
        self.navigation.measurement_markers.clear();
        self.navigation.outlier_markers.clear();
        changed
    }
    fn notify_traces(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}
