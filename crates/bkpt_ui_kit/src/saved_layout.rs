// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable geometry and item keys. Runtime entity/tile IDs are deliberately excluded.
use crate::layout::{Layout, LayoutNode, SplitAxis};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedLayout<T> {
    pub version: u32,
    pub root: Option<SavedNode<T>>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SavedNode<T> {
    Split {
        axis: SplitAxis,
        weights: Vec<f32>,
        children: Vec<Self>,
    },
    Tile {
        items: Vec<T>,
        active: usize,
    },
}
impl<T: Clone + PartialEq> SavedLayout<T> {
    pub fn capture<R>(layout: &Layout<R>, mut key: impl FnMut(&R) -> T) -> Self {
        fn node<R, T>(n: &LayoutNode<R>, key: &mut impl FnMut(&R) -> T) -> SavedNode<T> {
            match n {
                LayoutNode::Split {
                    axis,
                    weights,
                    children,
                } => SavedNode::Split {
                    axis: *axis,
                    weights: weights.clone(),
                    children: children.iter().map(|n| node(n, key)).collect(),
                },
                LayoutNode::Tile { panels, active, .. } => SavedNode::Tile {
                    items: panels.iter().map(key).collect(),
                    active: *active,
                },
            }
        }
        Self {
            version: 1,
            root: layout.root.as_ref().map(|n| node(n, &mut key)),
        }
    }
    /// Validate before invoking a host's resolver (which may open documents).
    pub fn items(&self) -> Result<Vec<T>, String> {
        fn visit<T: Clone + PartialEq>(
            node: &SavedNode<T>,
            depth: usize,
            items: &mut Vec<T>,
        ) -> Result<(), String> {
            if depth > 32 {
                return Err("Layout nesting exceeds 32 levels".into());
            }
            match node {
                SavedNode::Split {
                    weights, children, ..
                } => {
                    if children.len() < 2
                        || children.len() > 256
                        || children.len() != weights.len()
                        || weights.iter().any(|w| !w.is_finite() || *w <= 0.)
                        || (weights.iter().sum::<f32>() - 1.).abs() > 0.001
                    {
                        return Err("Invalid layout split weights".into());
                    }
                    for child in children {
                        visit(child, depth + 1, items)?;
                    }
                }
                SavedNode::Tile {
                    items: tile,
                    active,
                } => {
                    if tile.is_empty() || *active >= tile.len() {
                        return Err("Invalid active layout item".into());
                    }
                    for item in tile {
                        if items.len() >= 256 || items.contains(item) {
                            return Err("Duplicate or excessive layout items".into());
                        }
                        items.push(item.clone());
                    }
                }
            }
            Ok(())
        }
        if self.version != 1 {
            return Err(format!("Unsupported layout version {}", self.version));
        }
        let mut items = Vec::new();
        if let Some(root) = &self.root {
            visit(root, 0, &mut items)?;
        }
        Ok(items)
    }
    /// Missing host items are pruned; remaining geometry is normalized.
    pub fn restore<R: Copy + PartialEq + std::fmt::Debug>(
        &self,
        mut resolve: impl FnMut(&T) -> Option<R>,
    ) -> Result<Layout<R>, String> {
        self.items()?;
        fn node<T, R: Copy + PartialEq + std::fmt::Debug>(
            n: &SavedNode<T>,
            layout: &mut Layout<R>,
            resolve: &mut impl FnMut(&T) -> Option<R>,
        ) -> Option<LayoutNode<R>> {
            match n {
                SavedNode::Tile { items, active } => {
                    let mut selected = 0;
                    let panels = items
                        .iter()
                        .enumerate()
                        .filter_map(|(i, item)| {
                            let panel = resolve(item)?;
                            if i < *active {
                                selected += 1;
                            }
                            Some(panel)
                        })
                        .collect::<Vec<_>>();
                    (!panels.is_empty()).then(|| layout.make_tile(panels, selected))
                }
                SavedNode::Split {
                    axis,
                    weights,
                    children,
                } => {
                    let mut kept_weights = Vec::new();
                    let kept = children
                        .iter()
                        .zip(weights)
                        .filter_map(|(child, weight)| {
                            let child = node(child, layout, resolve)?;
                            kept_weights.push(*weight);
                            Some(child)
                        })
                        .collect::<Vec<_>>();
                    (!kept.is_empty()).then_some(LayoutNode::Split {
                        axis: *axis,
                        weights: kept_weights,
                        children: kept,
                    })
                }
            }
        }
        let mut layout = Layout::empty();
        layout.root = self
            .root
            .as_ref()
            .and_then(|n| node(n, &mut layout, &mut resolve));
        layout.normalize();
        Ok(layout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_preserves_groups_sizes_and_fresh_tile_ids() {
        let mut layout = Layout::empty();
        let a = layout.make_tile(vec![1, 2], 1);
        let b = layout.new_tile(vec![3]);
        layout.root = Some(LayoutNode::Split {
            axis: SplitAxis::Horizontal,
            weights: vec![0.7, 0.3],
            children: vec![a, b],
        });
        let saved = SavedLayout::capture(&layout, |id| *id);
        let bytes = serde_json::to_vec(&saved).unwrap();
        let saved: SavedLayout<u64> = serde_json::from_slice(&bytes).unwrap();
        let mut restored = saved.restore(|id| Some(*id)).unwrap();
        assert_eq!(
            serde_json::to_value(SavedLayout::capture(&restored, |id| *id)).unwrap(),
            serde_json::to_value(saved).unwrap()
        );
        let ids = restored.tile_ids();
        let LayoutNode::Tile { id, .. } = restored.new_tile(vec![4]) else {
            panic!()
        };
        assert!(!ids.contains(&id));
    }
    #[test]
    fn missing_documents_are_pruned_and_active_tab_survives() {
        let saved = SavedLayout {
            version: 1,
            root: Some(SavedNode::Tile {
                items: vec![1, 2, 3],
                active: 2,
            }),
        };
        let restored = saved.restore(|i| (*i != 1).then_some(*i)).unwrap();
        assert!(matches!(
            restored.root,
            Some(LayoutNode::Tile { active: 1, .. })
        ));
    }
    #[test]
    fn malformed_and_future_layouts_do_not_call_resolver() {
        let tile = SavedNode::Tile {
            items: vec![1],
            active: 0,
        };
        for saved in [
            SavedLayout {
                version: 2,
                root: None,
            },
            SavedLayout {
                version: 1,
                root: Some(SavedNode::Tile {
                    items: vec![1, 1],
                    active: 0,
                }),
            },
            SavedLayout {
                version: 1,
                root: Some(SavedNode::Split {
                    axis: SplitAxis::Vertical,
                    weights: vec![1.],
                    children: vec![tile.clone(), tile],
                }),
            },
        ] {
            assert!(saved
                .restore::<u64>(|_| panic!("must validate first"))
                .is_err());
        }
    }
}
