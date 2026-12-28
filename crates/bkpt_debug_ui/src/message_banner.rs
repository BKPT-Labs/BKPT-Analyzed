// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_debug_runtime::Snapshot;
use gpui::{prelude::*, *};
use gpui_component::button::{Button, ButtonVariants};
use va_gpui_kit::theme::{sp, Palette};

#[derive(Clone, PartialEq, Eq)]
struct Message {
    generation: u64,
    epoch: u64,
    connection: Option<(String, u64)>,
    revision: u64,
    text: String,
    cleanup: bool,
}

impl Message {
    fn from_snapshot(snapshot: &Snapshot, generation: u64) -> Option<Self> {
        let (text, cleanup) = if let Some(error) = &snapshot.error {
            (error.clone(), false)
        } else {
            let report = snapshot
                .cleanup
                .as_ref()
                .filter(|report| !report.confirmed)?;
            (report.message.clone(), true)
        };
        Some(Self {
            generation,
            epoch: snapshot.session_epoch,
            connection: snapshot
                .connection
                .as_ref()
                .map(|c| (c.session_id().into(), c.incarnation())),
            revision: snapshot.error_revision,
            text,
            cleanup,
        })
    }
}

/// Dismissal belongs only to presentation; snapshots retain diagnostic truth.
#[derive(Default)]
pub(crate) struct MessageBanner {
    local: Option<String>,
    current: Option<Message>,
    dismissed: Option<Message>,
}

impl MessageBanner {
    pub(crate) fn set_local(&mut self, message: Option<String>) {
        self.local = message;
    }
    pub(crate) fn observe(&mut self, snapshot: &Snapshot, generation: u64) {
        let current = Message::from_snapshot(snapshot, generation);
        if current != self.current {
            self.dismissed = None;
            self.current = current;
        }
    }

    pub(crate) fn visible(&self, snapshot: &Snapshot, generation: u64) -> Option<String> {
        if let Some(message) = &self.local {
            return Some(message.clone());
        }
        Message::from_snapshot(snapshot, generation)
            .filter(|message| self.dismissed.as_ref() != Some(message))
            .map(|message| message.text)
    }

    pub(crate) fn dismiss(&mut self, snapshot: &Snapshot, generation: u64) {
        self.local = None;
        self.observe(snapshot, generation);
        self.dismissed = self.current.clone();
    }
}

impl crate::DebugWorkspace {
    pub(crate) fn render_message_banner(
        &mut self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.message_banner
            .observe(&self.live.snapshot, self.live.generation);
        self.sync_studio_log();
        let message = self
            .message_banner
            .visible(&self.live.snapshot, self.live.generation)?;
        Some(
            div()
                .id("debug-message-banner")
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(sp(8.))
                .px(sp(8.))
                .py(sp(3.))
                .text_size(sp(11.))
                .text_color(p.err)
                .child(div().flex_1().min_w_0().child(message))
                .child(
                    Button::new("dismiss-debug-message")
                        .ghost()
                        .label("×")
                        .w(sp(28.))
                        .h(sp(28.))
                        .flex_shrink_0()
                        .tooltip("Dismiss this message")
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.message_banner
                                .dismiss(&this.live.snapshot, this.live.generation);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::MessageBanner;
    use bkpt_debug_runtime::Snapshot;

    #[test]
    fn gutter_rejection_survives_background_snapshots_until_dismissed() {
        let mut banner = MessageBanner::default();
        let mut snapshot = Snapshot::default();
        banner.set_local(Some("Choose an ELF image".into()));
        for revision in 1..20 {
            snapshot.presentation_revision = revision;
            banner.observe(&snapshot, 1);
            assert_eq!(banner.visible(&snapshot, 1).as_deref(), Some("Choose an ELF image"));
        }
        banner.dismiss(&snapshot, 1);
        assert!(banner.visible(&snapshot, 1).is_none());
    }

    #[test]
    fn dismissal_survives_routine_refresh_without_changing_session_truth() {
        let mut snapshot = Snapshot::default();
        snapshot.record_error("Probe unavailable".into());
        snapshot.needs_refresh = true;
        let mut banner = MessageBanner::default();
        banner.dismiss(&snapshot, 1);
        for revision in 1..20 {
            snapshot.presentation_revision = revision;
            snapshot.completed_actions = revision;
            banner.observe(&snapshot.clone(), 1);
            assert!(banner.visible(&snapshot, 1).is_none());
        }
        assert_eq!(snapshot.error.as_deref(), Some("Probe unavailable"));
        assert!(snapshot.needs_refresh);
    }

    #[test]
    fn repeated_error_occurrence_survives_coalescing_and_becomes_visible() {
        let mut snapshot = Snapshot::default();
        snapshot.record_error("Probe unavailable".into());
        let mut banner = MessageBanner::default();
        banner.dismiss(&snapshot, 1);
        snapshot.error = None;
        snapshot.record_error("Probe unavailable".into());
        // The subscriber did not receive the intermediate cleared snapshot.
        banner.observe(&snapshot, 1);
        assert!(banner.visible(&snapshot, 1).is_some());
        banner.dismiss(&snapshot, 1);
        snapshot.record_error("Probe unavailable".into());
        assert!(banner.visible(&snapshot, 1).is_some());
    }

    #[test]
    fn changed_message_and_new_session_are_not_suppressed() {
        let mut snapshot = Snapshot::default();
        snapshot.record_error("First error".into());
        let mut banner = MessageBanner::default();
        banner.dismiss(&snapshot, 1);
        snapshot.record_error("Second error".into());
        assert_eq!(
            banner.visible(&snapshot, 1).as_deref(),
            Some("Second error")
        );
        banner.dismiss(&snapshot, 1);
        snapshot.session_epoch += 1;
        assert!(banner.visible(&snapshot, 1).is_some());
        banner.dismiss(&snapshot, 1);
        assert!(banner.visible(&snapshot, 2).is_some());
    }

    #[test]
    fn cleanup_dismissal_preserves_uncertainty_and_clearing_resets_dismissal() {
        let mut snapshot = Snapshot::default();
        snapshot.cleanup = Some(bkpt_debug_runtime::CleanupReport {
            message: "Register cleanup unconfirmed".into(),
            ..Default::default()
        });
        let mut banner = MessageBanner::default();
        banner.dismiss(&snapshot, 1);
        banner.observe(&snapshot, 1);
        assert!(banner.visible(&snapshot, 1).is_none());
        assert!(!snapshot.cleanup.as_ref().unwrap().confirmed);
        assert!(!snapshot.cleanup.as_ref().unwrap().processes_released);
        let report = snapshot.cleanup.take();
        banner.observe(&snapshot, 1);
        snapshot.cleanup = report;
        assert!(banner.visible(&snapshot, 1).is_some());
    }
}
