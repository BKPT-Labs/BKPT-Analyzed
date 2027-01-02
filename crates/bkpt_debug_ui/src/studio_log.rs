// SPDX-License-Identifier: GPL-3.0-or-later
//! What went wrong in a view, kept in one list (Events > BKPT logs) instead of coloured text in every view.
use crate::{DebugWorkspace, PanelKind};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::{EventJournal, EventKind, EventScope, JournalEvent};
use gpui::{prelude::*, *};
use gpui_component::{tooltip::Tooltip, Icon, IconName, Sizable};
use std::collections::BTreeMap;
use va_gpui_kit::theme::{sp, Palette};

/// Something that is wrong now. Its text has no counters, so that it is one line of the log and not many.
#[derive(Clone, Debug)]
pub(crate) struct Notice {
    key: String,
    /// The views it concerns, the one to open first in front.
    pub views: &'static [PanelKind],
    pub role: Option<CoreRole>,
    pub text: String,
    pub severe: bool,
}

#[derive(Default)]
pub(crate) struct StudioLog {
    pub journal: EventJournal,
    active: Vec<(Notice, u64)>,
    banner: Option<String>,
}
impl StudioLog {
    fn push(&mut self, view: Option<PanelKind>, role: Option<&CoreRole>, text: &str, severe: bool) -> u64 {
        let scope = EventScope { core: role.map(|role| role.0.clone()), ..Default::default() };
        let mut row = JournalEvent::new(EventKind::Diagnostic, view.map_or("Studio", PanelKind::title), text, scope);
        row.observation = if severe { "Error" } else { "Note" }.into();
        self.journal.push(row);
        self.journal.last_id()
    }
    /// Log what is new. What stays as it was keeps its line.
    pub(crate) fn update(&mut self, notices: Vec<Notice>, banner: Option<String>) {
        let mut before: BTreeMap<_, _> = std::mem::take(&mut self.active).into_iter()
            .map(|(notice, id)| ((notice.key, notice.text), id)).collect();
        for notice in notices {
            if self.active.iter().any(|(known, _)| known.key == notice.key && known.text == notice.text) { continue; }
            let id = before.remove(&(notice.key.clone(), notice.text.clone()))
                .unwrap_or_else(|| self.push(notice.views.first().copied(), notice.role.as_ref(), &notice.text, notice.severe));
            self.active.push((notice, id));
        }
        if banner != self.banner {
            if let Some(text) = banner.as_ref().filter(|text| !self.active.iter().any(|(notice, _)| &notice.text == *text)) {
                self.push(None, None, text, true);
            }
            self.banner = banner;
        }
    }
    /// The line to show for a message. Clearing the log takes the line away, but not what is wrong, so it is written again.
    pub(crate) fn line(&mut self, id: u64) -> u64 {
        if self.journal.rows().any(|row| row.id == id) { return id; }
        let Some(index) = self.active.iter().position(|(_, line)| *line == id) else { return id };
        let notice = self.active[index].0.clone();
        let id = self.push(notice.views.first().copied(), notice.role.as_ref(), &notice.text, notice.severe);
        self.active[index].1 = id;
        id
    }
    pub(crate) fn notices<'a>(&'a self, view: PanelKind, role: Option<&'a CoreRole>) -> impl Iterator<Item = &'a (Notice, u64)> {
        self.active.iter().filter(move |(notice, _)| notice.views.contains(&view)
            && (role.is_none() || notice.role.is_none() || notice.role.as_ref() == role))
    }
    #[cfg(feature = "automation")]
    pub(crate) fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "active": self.active.iter().map(|(notice, id)| serde_json::json!({
                "id": id, "views": notice.views.iter().map(|view| view.title()).collect::<Vec<_>>(),
                "role": notice.role.as_ref().map(|role| &role.0), "text": notice.text, "severe": notice.severe,
            })).collect::<Vec<_>>(),
            "lines": self.journal.len(),
        })
    }
}

impl DebugWorkspace {
    pub(crate) fn sync_studio_log(&mut self) {
        let banner = self.message_banner.visible(&self.live.snapshot, self.live.generation);
        let notices = self.current_notices();
        self.live.studio_log.update(notices, banner);
    }
    fn current_notices(&self) -> Vec<Notice> {
        const CAPTURE: &[PanelKind] = &[PanelKind::HardwareTrace, PanelKind::PcSampling, PanelKind::ItmConsole];
        const HISTORY: &[PanelKind] = &[PanelKind::EtmHistory, PanelKind::HardwareTrace];
        const EVERY_HISTORY: &[PanelKind] = &[PanelKind::EtmHistory, PanelKind::HardwareTrace, PanelKind::EtmFunctions, PanelKind::EtmCallGraph];
        let mut notices = Vec::new();
        let mut add = |key: String, views: &'static [PanelKind], role: Option<&CoreRole>, text: &str, severe: bool|
            notices.push(Notice { key, views, role: role.cloned(), text: text.to_owned(), severe });
        let snapshot = &self.live.snapshot;
        let simulated = self.live.setup.as_ref().is_some_and(|setup| setup.uses_simulator());
        for core in self.live.setup.iter().flat_map(|setup| &setup.session.cores) {
            let role = &core.role;
            let key = |what: &str| format!("{}:{what}", role.0);
            if let Some(state) = snapshot.live_watches.get(role) {
                if let Some(error) = &state.capture_error {
                    let watched = state.rows.iter().any(|row| row.intent.enabled && row.intent.source.hardware());
                    add(key("capture"), if watched { &[PanelKind::HardwareTrace, PanelKind::PcSampling, PanelKind::ItmConsole, PanelKind::Watch] } else { CAPTURE },
                        Some(role), error, true);
                }
                if let Some(error) = &state.request_error {
                    // Watches and the capture are changed by the same request.
                    let views: &[PanelKind] = if self.live.trace_ui.acquisition.waits_for_capture(role) {
                        &[PanelKind::HardwareTrace, PanelKind::PcSampling, PanelKind::ItmConsole, PanelKind::Watch]
                    } else { &[PanelKind::Watch, PanelKind::HardwareTrace, PanelKind::PcSampling, PanelKind::ItmConsole] };
                    add(key("request"), views, Some(role), error, true);
                }
                if let Some(error) = &state.error {
                    add(key("watch"), if state.cleanup_uncertain { &[PanelKind::Watch, PanelKind::HardwareTrace, PanelKind::PcSampling, PanelKind::ItmConsole] } else { &[PanelKind::Watch] },
                        Some(role), error, true);
                }
                if let Some(reason) = &state.capture_reason {
                    add(key("reason"), &[PanelKind::HardwareTrace, PanelKind::PcSampling], Some(role), reason, false);
                }
                if crate::trace_capture::capture_health_warning(Some(state)).is_some_and(|loss| loss.harmful) {
                    add(key("loss"), CAPTURE, Some(role),
                        "Part of this trace is lost, so texts, events or counts can be missing. Record less at once or raise the SWO speed.", true);
                }
                if state.hardware.as_ref().and_then(|capture| capture.trace.as_ref()).is_some_and(|trace| trace.itm_adopted) {
                    add(key("adopted"), &[PanelKind::ItmConsole, PanelKind::HardwareTrace], Some(role), if simulated {
                        "ITM was already enabled and was taken over; on a simulator it stays enabled after the capture stops."
                    } else {
                        "Existing ITM output was adopted; stopping leaves ITM disabled."
                    }, false);
                }
            }
            if let Some(error) = snapshot.resources.get(role).and_then(|inventory| inventory.error.as_ref()) {
                add(key("slots"), &[PanelKind::HardwareTrace], Some(role), error, false);
            }
        }
        if snapshot.pc_profiles.evicted_rows > 0 {
            add("pc-rows".into(), &[PanelKind::PcSampling], None, "Older functions or captures were discarded from the totals. Clear view starts new totals.", false);
        }
        let history = &snapshot.history;
        if let Some(error) = &history.error { add("history".into(), EVERY_HISTORY, None, error, true); }
        for error in &history.store.errors { add("history-store".into(), HISTORY, None, error, false); }
        if let Some(error) = &history.analysis_error { add("history-analysis".into(), &[PanelKind::EtmFunctions, PanelKind::EtmCallGraph], None, error, true); }
        for (role, capture) in &history.captures {
            let key = |what: &str| format!("{}:history-{what}", role.0);
            if let Some(error) = &capture.error { add(key("capture"), HISTORY, Some(role), error, true); }
            if let Some(error) = capture.status.as_ref().and_then(|status| status.native.error.as_ref()) {
                add(key("recorder"), &[PanelKind::HardwareTrace, PanelKind::EtmHistory], Some(role), error, true);
            }
            for event in &capture.events {
                if let Some(error) = &event.error {
                    let (kind, name) = if event.trigger == Some(true) { ("trigger", "The trigger after stop") } else { ("stop", "Stop") };
                    let capture = event.capture.as_deref().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
                    add(key(&format!("{kind}-{}-{capture}", event.stop_id)), HISTORY, Some(role), &format!("{name} {} was not captured: {error}", event.stop_id), true);
                }
            }
        }
        for (role, beside) in &history.beside {
            let key = |what: &str| format!("{}:history-beside-{what}", role.0);
            if let Some(error) = &beside.error { add(key("error"), &[PanelKind::EtmHistory], Some(role), error, true); }
            if let Some(warning) = beside.recording.as_ref().and_then(|recording| recording.summary.summary.as_ref()?.warning.as_ref()) {
                add(key("recording"), &[PanelKind::EtmHistory], Some(role), warning, false);
            }
        }
        if let Some(recording) = &history.selected {
            if let Some(warning) = recording.summary.summary.as_ref().and_then(|summary| summary.warning.as_ref()) {
                add("history-recording".into(), &[PanelKind::EtmHistory], None, warning, false);
            }
        }
        for (index, warning) in history.analysis.iter().flat_map(|analysis| &analysis.warnings).enumerate() {
            add(format!("history-analysis-{index}"), &[PanelKind::EtmFunctions, PanelKind::EtmCallGraph], None, warning, false);
        }
        notices
    }
    /// The one small sign a view shows when something concerns it. It opens the line of the log.
    pub(crate) fn log_mark(&self, view: PanelKind, role: Option<&CoreRole>, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notices: Vec<_> = self.live.studio_log.notices(view, role).collect();
        let severe = notices.iter().any(|(notice, _)| notice.severe);
        // The colour comes from an error, so the click shows an error too.
        let newest = notices.iter().filter(|(notice, _)| notice.severe == severe).map(|(_, id)| *id).max()?;
        let text = notices.iter().map(|(notice, _)| notice.text.as_str()).collect::<Vec<_>>().join("\n\n");
        let id = SharedString::from(format!("log-mark-{view:?}-{}", role.map_or("all", |role| &role.0)));
        let selector = id.to_string();
        Some(div().id(id).debug_selector(move || selector).flex_shrink_0().p(sp(2.)).rounded(sp(3.)).cursor_pointer()
            .hover(|style| style.bg(p.surface_hover))
            .child(Icon::new(IconName::TriangleAlert).xsmall().text_color(if severe { p.danger } else { p.text_faint }))
            .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| this.open_studio_log(newest, window, cx)))
            .into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::{Notice, StudioLog};
    use crate::PanelKind;
    use bkpt_debug_model::config::CoreRole;

    fn notice(role: &str, text: &str) -> Notice {
        Notice { key: format!("{role}:capture"), views: &[PanelKind::HardwareTrace, PanelKind::PcSampling], role: Some(CoreRole(role.into())), text: text.into(), severe: true }
    }

    #[test]
    fn a_message_that_stays_is_one_line_and_belongs_to_its_views_and_its_core() {
        let mut log = StudioLog::default();
        log.update(vec![notice("m7", "no clock")], None);
        log.update(vec![notice("m7", "no clock"), notice("m4", "no clock")], None);
        log.update(vec![notice("m7", "no clock"), notice("m4", "no route")], Some("Lost the probe".into()));
        log.update(vec![notice("m7", "no clock"), notice("m4", "no route")], Some("Lost the probe".into()));
        let lines: Vec<_> = log.journal.rows().map(|row| (row.source.as_str(), row.scope.core.as_deref(), row.detail.as_str())).collect();
        assert_eq!(lines, [
            ("Hardware Trace", Some("m7"), "no clock"),
            ("Hardware Trace", Some("m4"), "no clock"),
            ("Hardware Trace", Some("m4"), "no route"),
            ("Studio", None, "Lost the probe"),
        ]);
        let m4 = CoreRole("m4".into());
        let seen: Vec<_> = log.notices(PanelKind::PcSampling, Some(&m4)).map(|(notice, id)| (notice.text.as_str(), *id)).collect();
        assert_eq!(seen, [("no route", 3)]);
        assert_eq!(log.notices(PanelKind::ItmConsole, None).count(), 0);

        // It goes and comes back: that is a new line.
        log.update(vec![], None);
        assert_eq!(log.notices(PanelKind::HardwareTrace, None).count(), 0);
        log.update(vec![notice("m7", "no clock")], None);
        assert_eq!(log.journal.rows().count(), 5);

        log.update(vec![notice("m7", "no clock")], Some("no clock".into()));
        assert_eq!(log.journal.rows().count(), 5, "The line of the view already says it");
    }

    #[test]
    fn two_equal_messages_are_one_line_however_often_the_view_is_drawn() {
        let mut log = StudioLog::default();
        for _ in 0..10 { log.update(vec![notice("m7", "no clock"), notice("m7", "no clock")], None); }
        assert_eq!((log.journal.rows().count(), log.notices(PanelKind::HardwareTrace, None).count()), (1, 1));
    }

    #[test]
    fn a_mark_finds_its_line_also_after_the_log_was_cleared() {
        let mut log = StudioLog::default();
        log.update(vec![notice("m7", "no clock"), notice("m4", "no route")], None);
        assert_eq!(log.line(1), 1);
        log.journal.clear();
        log.update(vec![notice("m7", "no clock"), notice("m4", "no route")], None);
        assert_eq!(log.journal.rows().count(), 0, "Cleared is cleared");
        let line = log.line(1);
        let rows: Vec<_> = log.journal.rows().map(|row| (row.id, row.detail.as_str())).collect();
        assert_eq!(rows, [(line, "no clock")]);
        assert_eq!(log.line(line), line);
        assert_eq!(log.line(77), 77, "Nobody knows this one");
    }
}
