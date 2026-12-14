// SPDX-License-Identifier: GPL-3.0-or-later
//! Fence coalesced UI snapshots against the user's latest inspection intent.
use bkpt_debug_model::{PanelId, Selection};
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct DisplayIntents {
    next: u64,
    expected: BTreeMap<PanelId, (u64, Selection)>,
}
impl DisplayIntents {
    pub fn begin(&mut self, id: PanelId, selection: Selection) -> u64 {
        self.next = self
            .next
            .checked_add(1)
            .expect("Inspection intent exhausted");
        self.expected.insert(id, (self.next, selection));
        self.next
    }
    pub fn hide(&mut self, id: PanelId) {
        self.expected.remove(&id);
    }
    pub fn accepts(&self, id: PanelId, generation: Option<u64>, selection: &Selection) -> bool {
        self.expected
            .get(&id)
            .is_some_and(|(expected, wanted)| generation == Some(*expected) && selection == wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn selection(frame: u32) -> Selection {
        Selection {
            core_role: "application".into(),
            image_id: Some("app".into()),
            frame,
            saved_context: None,
        }
    }
    #[test]
    fn coalesced_ready_reply_must_acknowledge_current_frame_and_query_intent() {
        let mut fence = DisplayIntents::default();
        let a = PanelId(1);
        let b = PanelId(2);
        let first = fence.begin(a, selection(0));
        let peer = fence.begin(b, selection(0));
        let next = fence.begin(a, selection(1));
        assert!(!fence.accepts(a, Some(first), &selection(0)));
        assert!(!fence.accepts(a, Some(next), &selection(0)));
        assert!(fence.accepts(a, Some(next), &selection(1)));
        let query_change = fence.begin(a, selection(1));
        assert!(!fence.accepts(a, Some(next), &selection(1)));
        assert!(fence.accepts(a, Some(query_change), &selection(1)));
        assert!(fence.accepts(b, Some(peer), &selection(0)));
    }
    #[test]
    fn hide_and_reveal_cannot_restore_an_identical_old_snapshot() {
        let mut fence = DisplayIntents::default();
        let id = PanelId(1);
        let old = fence.begin(id, selection(0));
        fence.hide(id);
        assert!(!fence.accepts(id, Some(old), &selection(0)));
        let fresh = fence.begin(id, selection(0));
        assert!(!fence.accepts(id, Some(old), &selection(0)));
        assert!(fence.accepts(id, Some(fresh), &selection(0)));
    }
}
