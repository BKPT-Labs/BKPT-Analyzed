// SPDX-License-Identifier: GPL-3.0-or-later
//! Docking owns one tile per kind. This registry owns independent inspection lanes.
use crate::{PanelInstance, PanelKind};
use bkpt_debug_model::{config::CoreRole, PanelId};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorePresentation {
    #[default]
    Selected,
    SideBySide,
    Stacked,
}
impl CorePresentation {
    pub const ALL: [Self; 3] = [Self::Selected, Self::SideBySide, Self::Stacked];
    pub fn label(self) -> &'static str {
        match self {
            Self::Selected => "Selected core",
            Self::SideBySide => "Side by side",
            Self::Stacked => "Stacked",
        }
    }
}
#[derive(Default)]
pub(crate) struct Presentation {
    pub mode: CorePresentation,
    pub selected: Option<CoreRole>,
    pub slots: Vec<(CoreRole, PanelInstance)>,
    pub weights: Vec<f32>,
}
impl Presentation {
    pub fn visible(&self) -> Vec<PanelInstance> {
        self.slots
            .iter()
            .filter(|(role, _)| {
                self.mode != CorePresentation::Selected || Some(role) == self.selected.as_ref()
            })
            .map(|(_, slot)| *slot)
            .collect()
    }
    pub fn resize(&mut self, index: usize, position: f32) {
        if index + 1 >= self.weights.len() || !position.is_finite() {
            return;
        }
        let before: f32 = self.weights[..index].iter().sum();
        let pair = self.weights[index] + self.weights[index + 1];
        let left = (position - before).clamp(pair * 0.1, pair * 0.9);
        self.weights[index] = left;
        self.weights[index + 1] = pair - left;
    }
}
pub(crate) struct Presentations {
    next_id: u64,
    pub views: BTreeMap<PanelKind, Presentation>,
    pub pending: BTreeMap<PanelKind, crate::layout_state::ViewPreference>,
}
impl Default for Presentations {
    fn default() -> Self {
        Self {
            next_id: 1024,
            views: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }
}
impl Presentations {
    /// Child inspectors share the same non-recycling identity space as dock lanes.
    pub fn inspector_id(&mut self) -> PanelId {
        self.next_id = self.next_id.checked_add(1).expect("Inspection identity exhausted");
        PanelId(self.next_id)
    }
    /// Reconcile by logical role, never by detection order or architecture name.
    pub fn ensure(&mut self, kind: PanelKind, roles: &[CoreRole]) -> Vec<PanelInstance> {
        let view = self.views.entry(kind).or_default();
        let removed = view
            .slots
            .iter()
            .filter(|(r, _)| !roles.contains(r))
            .map(|(_, p)| *p)
            .collect();
        let changed = view.slots.iter().map(|(r, _)| r).ne(roles.iter());
        let mut previous = std::mem::take(&mut view.slots);
        for role in roles {
            let slot = previous
                .iter()
                .position(|(r, _)| r == role)
                .map(|i| previous.remove(i).1)
                .unwrap_or_else(|| {
                    self.next_id = self
                        .next_id
                        .checked_add(1)
                        .expect("Inspection identity exhausted");
                    PanelInstance {
                        id: PanelId(self.next_id),
                        kind,
                    }
                });
            view.slots.push((role.clone(), slot));
        }
        if view.selected.as_ref().is_none_or(|r| !roles.contains(r)) {
            view.selected = roles.first().cloned();
        }
        if changed {
            view.weights = vec![1.0 / roles.len().max(1) as f32; roles.len()];
        }
        if !roles.is_empty() {
            if let Some(saved) = self.pending.remove(&kind) {
                view.mode = saved.mode;
                view.selected = saved
                    .selected
                    .filter(|r| roles.contains(r))
                    .or_else(|| roles.first().cloned());
                view.weights = roles
                    .iter()
                    .map(|r| {
                        saved
                            .weights
                            .get(r)
                            .copied()
                            .unwrap_or(1. / roles.len() as f32)
                    })
                    .collect();
                let sum: f32 = view.weights.iter().sum();
                for weight in &mut view.weights {
                    *weight /= sum;
                }
            }
        }
        removed
    }
    pub fn close(&mut self, kind: PanelKind) -> Vec<PanelInstance> {
        self.pending.remove(&kind);
        self.views
            .remove(&kind)
            .map(|v| v.slots.into_iter().map(|(_, p)| p).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modes_preserve_role_identity_and_do_not_duplicate_tiles() {
        let mut p = Presentations::default();
        let roles = vec!["application".into(), "radio".into()];
        p.ensure(PanelKind::CallStack, &roles);
        let ids = p.views[&PanelKind::CallStack].slots.clone();
        let v = p.views.get_mut(&PanelKind::CallStack).unwrap();
        assert_eq!(v.visible(), vec![ids[0].1]);
        v.mode = CorePresentation::SideBySide;
        assert_eq!(v.visible(), vec![ids[0].1, ids[1].1]);
        v.mode = CorePresentation::Selected;
        v.selected = Some(roles[1].clone());
        assert_eq!(v.visible(), vec![ids[1].1]);
        p.ensure(PanelKind::CallStack, &[roles[1].clone(), roles[0].clone()]);
        assert_eq!(
            p.views[&PanelKind::CallStack].slots,
            vec![ids[1].clone(), ids[0].clone()]
        );
        assert_eq!(p.views.len(), 1);
    }
    #[test]
    fn closed_and_removed_lanes_never_receive_reused_ids() {
        let mut p = Presentations::default();
        p.ensure(PanelKind::Registers, &["a".into(), "b".into()]);
        let old = p.views[&PanelKind::Registers].slots.clone();
        let removed = p.ensure(PanelKind::Registers, &["b".into()]);
        assert_eq!(removed, vec![old[0].1]);
        assert_eq!(p.close(PanelKind::Registers), vec![old[1].1]);
        p.ensure(PanelKind::Registers, &["a".into(), "b".into()]);
        assert!(p.views[&PanelKind::Registers]
            .slots
            .iter()
            .all(|(_, v)| v.id > old[1].1.id));
    }
    #[test]
    fn resize_preserves_neighbor_pair_and_third_core() {
        let mut p = Presentations::default();
        p.ensure(PanelKind::Memory, &["a".into(), "b".into(), "c".into()]);
        let v = p.views.get_mut(&PanelKind::Memory).unwrap();
        v.resize(0, 0.5);
        assert!((v.weights[0] - 0.5).abs() < 0.001);
        assert!((v.weights.iter().sum::<f32>() - 1.0).abs() < 0.001);
        assert_eq!(v.weights[2], 1.0 / 3.0);
    }
}
