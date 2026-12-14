// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic split/tile layout tree: the dock (panels) and the trace view
//! (charts) both use it. A tile holds an ordered list of items; the dock shows
//! them as tabs, the trace view overlays them.
//!
//! Splits are N-ary on purpose: a chain of same-axis splits is one node with
//! weighted children, not a nested binary tree. Deeply nested flex containers
//! are expensive to lay out (each level re-measures its subtree), so eleven
//! stacked charts as a binary chain cost ~40 ms a frame where one N-ary split
//! costs ~15 ms. The persisted XML stays JUCE's binary First/Second form; it is
//! flattened on load and re-nested on save.
//!
//! Paths address split nodes: the child index taken at each level from the root.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum SplitAxis {
    /// children side by side
    Horizontal,
    /// children stacked
    Vertical,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl DropEdge {
    fn placement(self) -> (SplitAxis, bool) {
        match self {
            Self::Left => (SplitAxis::Horizontal, true),
            Self::Right => (SplitAxis::Horizontal, false),
            Self::Top => (SplitAxis::Vertical, true),
            Self::Bottom => (SplitAxis::Vertical, false),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum LayoutNode<T> {
    /// `weights` sum to 1 and pair with `children` (same length, >= 2).
    Split { axis: SplitAxis, weights: Vec<f32>, children: Vec<LayoutNode<T>> },
    Tile { id: u64, panels: Vec<T>, active: usize },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Layout<T> {
    pub root: Option<LayoutNode<T>>,
    next_tile_id: u64,
}

/// Child index taken at each split from the root.
pub type NodePath = Vec<usize>;

const MIN_WEIGHT: f32 = 0.05;

fn normalize_weights(w: &mut [f32]) {
    let sum: f32 = w.iter().sum();
    if sum > 0.0 {
        for x in w.iter_mut() {
            *x /= sum;
        }
    } else if !w.is_empty() {
        let e = 1.0 / w.len() as f32;
        for x in w.iter_mut() {
            *x = e;
        }
    }
}

impl<T: Copy + PartialEq + std::fmt::Debug> LayoutNode<T> {
    /// Merge same-axis children into their parent (after loading a binary tree,
    /// or after removals leave a split with a single child).
    pub fn normalize(&mut self) {
        if let LayoutNode::Split { axis, weights, children } = self {
            for c in children.iter_mut() {
                c.normalize();
            }
            let mut new_children: Vec<LayoutNode<T>> = Vec::with_capacity(children.len());
            let mut new_weights: Vec<f32> = Vec::with_capacity(weights.len());
            for (c, w) in children.drain(..).zip(weights.drain(..)) {
                match c {
                    LayoutNode::Split { axis: ca, weights: cw, children: cc } if ca == *axis => {
                        for (gc, gw) in cc.into_iter().zip(cw) {
                            new_children.push(gc);
                            new_weights.push(w * gw);
                        }
                    }
                    other => {
                        new_children.push(other);
                        new_weights.push(w);
                    }
                }
            }
            *children = new_children;
            *weights = new_weights;
            normalize_weights(weights);
            if children.len() == 1 {
                let only = children.pop().unwrap();
                *self = only;
            }
        }
    }
}

impl<T: Copy + PartialEq + std::fmt::Debug> Layout<T> {
    pub fn empty() -> Self {
        Self { root: None, next_tile_id: 1 }
    }

    pub fn new_tile(&mut self, panels: Vec<T>) -> LayoutNode<T> {
        let id = self.next_tile_id;
        self.next_tile_id += 1;
        LayoutNode::Tile { id, panels, active: 0 }
    }

    pub fn make_tile(&mut self, panels: Vec<T>, active: usize) -> LayoutNode<T> {
        let id = self.next_tile_id;
        self.next_tile_id += 1;
        let active = active.min(panels.len().saturating_sub(1));
        LayoutNode::Tile { id, panels, active }
    }

    /// Fresh ids after an external rebuild (XML load): make sure new tiles do
    /// not collide with loaded ones.
    pub fn bump_ids_past(&mut self, max_seen: u64) {
        self.next_tile_id = self.next_tile_id.max(max_seen + 1);
    }

    pub fn normalize(&mut self) {
        if let Some(r) = self.root.as_mut() {
            r.normalize();
        }
    }

    // ---- queries ------------------------------------------------------

    pub fn is_open(&self, kind: T) -> bool {
        self.find_tile_of(kind).is_some()
    }

    pub fn is_active(&self, panel: T) -> bool {
        fn walk<T: PartialEq>(node: &LayoutNode<T>, panel: &T) -> bool {
            match node {
                LayoutNode::Split { children, .. } => children.iter().any(|child| walk(child, panel)),
                LayoutNode::Tile { panels, active, .. } => panels.get(*active) == Some(panel),
            }
        }
        self.root.as_ref().is_some_and(|root| walk(root, &panel))
    }

    pub fn open_panels(&self) -> Vec<T> {
        let mut out = vec![];
        fn walk<T: Copy>(n: &LayoutNode<T>, out: &mut Vec<T>) {
            match n {
                LayoutNode::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
                LayoutNode::Tile { panels, .. } => out.extend(panels.iter().copied()),
            }
        }
        if let Some(r) = &self.root {
            walk(r, &mut out);
        }
        out
    }

    pub fn find_tile_of(&self, kind: T) -> Option<u64> {
        fn walk<T: Copy + PartialEq>(n: &LayoutNode<T>, kind: T) -> Option<u64> {
            match n {
                LayoutNode::Split { children, .. } => children.iter().find_map(|c| walk(c, kind)),
                LayoutNode::Tile { id, panels, .. } => panels.contains(&kind).then_some(*id),
            }
        }
        self.root.as_ref().and_then(|r| walk(r, kind))
    }

    fn tile_mut(&mut self, id: u64) -> Option<&mut LayoutNode<T>> {
        fn walk<T>(n: &mut LayoutNode<T>, id: u64) -> Option<&mut LayoutNode<T>> {
            match n {
                LayoutNode::Split { children, .. } => children.iter_mut().find_map(|c| walk(c, id)),
                LayoutNode::Tile { id: tid, .. } => (*tid == id).then_some(n),
            }
        }
        self.root.as_mut().and_then(|r| walk(r, id))
    }

    fn first_tile_id(&self) -> Option<u64> {
        fn walk<T>(n: &LayoutNode<T>) -> u64 {
            match n {
                LayoutNode::Split { children, .. } => walk(&children[0]),
                LayoutNode::Tile { id, .. } => *id,
            }
        }
        self.root.as_ref().map(walk)
    }

    /// Tile ids in layout order (left-to-right, top-to-bottom).
    pub fn tile_ids(&self) -> Vec<u64> {
        fn walk<T>(n: &LayoutNode<T>, out: &mut Vec<u64>) {
            match n {
                LayoutNode::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
                LayoutNode::Tile { id, .. } => out.push(*id),
            }
        }
        let mut out = Vec::new();
        if let Some(r) = &self.root {
            walk(r, &mut out);
        }
        out
    }

    /// The root node, for rendering.
    pub fn root(&self) -> Option<&LayoutNode<T>> {
        self.root.as_ref()
    }

    /// Add `kind` to `target` as its active item (a new editor tab). Present
    /// elsewhere: moved. `target` gone: falls back to `open`.
    pub fn add_to_tile(&mut self, kind: T, target: u64) {
        if self.tile_items(target).is_none() {
            self.open(kind, false);
            return;
        }
        self.move_to_tile(kind, target);
    }

    pub fn tile_count(&self) -> usize {
        fn walk<T>(n: &LayoutNode<T>) -> usize {
            match n {
                LayoutNode::Split { children, .. } => children.iter().map(walk).sum(),
                LayoutNode::Tile { .. } => 1,
            }
        }
        self.root.as_ref().map(walk).unwrap_or(0)
    }

    pub fn tile_items(&self, id: u64) -> Option<Vec<T>> {
        fn walk<T: Copy>(n: &LayoutNode<T>, id: u64) -> Option<Vec<T>> {
            match n {
                LayoutNode::Split { children, .. } => children.iter().find_map(|c| walk(c, id)),
                LayoutNode::Tile { id: tid, panels, .. } => (*tid == id).then(|| panels.clone()),
            }
        }
        self.root.as_ref().and_then(|r| walk(r, id))
    }

    // ---- mutations ----------------------------------------------------

    /// Append a new tile as a full-width row at the bottom, joining the root's
    /// vertical split when there is one (weights stay even). No-op if present.
    pub fn append_bottom(&mut self, kind: T) {
        self.append(kind, SplitAxis::Vertical);
    }

    /// Append a new tile at the end of the root along `axis`: a row at the
    /// bottom or a column on the right, joining the root's split on that axis
    /// when there is one (its share is an even one). No-op if present.
    pub fn append(&mut self, kind: T, axis: SplitAxis) {
        if self.is_open(kind) {
            return;
        }
        let pane = self.new_tile(vec![kind]);
        match self.root.take() {
            None => self.root = Some(pane),
            Some(LayoutNode::Split { axis: root_axis, mut weights, mut children }) if root_axis == axis => {
                let n = children.len() as f32;
                let scale = n / (n + 1.0);
                for w in weights.iter_mut() {
                    *w *= scale;
                }
                weights.push(1.0 / (n + 1.0));
                children.push(pane);
                normalize_weights(&mut weights);
                self.root = Some(LayoutNode::Split { axis, weights, children });
            }
            Some(old) => {
                self.root = Some(LayoutNode::Split { axis, weights: vec![0.5, 0.5], children: vec![old, pane] });
            }
        }
    }

    /// Toolbar open: activate if present, otherwise split the first tile
    /// (horizontal when the dock is wider than tall) at 0.68 with the new
    /// pane second. Same policy as `DockingLayout::openPanel`.
    pub fn open(&mut self, kind: T, wide: bool) {
        if let Some(id) = self.find_tile_of(kind) {
            if let Some(LayoutNode::Tile { panels, active, .. }) = self.tile_mut(id) {
                *active = panels.iter().position(|k| *k == kind).unwrap_or(0);
            }
            return;
        }
        let pane = self.new_tile(vec![kind]);
        match self.first_tile_id() {
            None => self.root = Some(pane),
            Some(target) => {
                let axis = if wide { SplitAxis::Horizontal } else { SplitAxis::Vertical };
                self.split_tile(target, axis, 0.68, pane, false);
            }
        }
    }

    pub fn close(&mut self, kind: T) {
        let Some(id) = self.find_tile_of(kind) else { return };
        let mut now_empty = false;
        if let Some(LayoutNode::Tile { panels, active, .. }) = self.tile_mut(id) {
            let removed = panels.iter().position(|k| *k == kind);
            panels.retain(|k| *k != kind);
            // A tab before the selected one shifts it left; the selection stays on its item.
            if removed.is_some_and(|removed| removed < *active) {
                *active -= 1;
            }
            if *active >= panels.len() {
                *active = panels.len().saturating_sub(1);
            }
            now_empty = panels.is_empty();
        }
        if now_empty {
            self.remove_tile(id);
        }
    }

    pub fn toggle(&mut self, kind: T, wide: bool) {
        if self.is_open(kind) {
            self.close(kind);
        } else {
            self.open(kind, wide);
        }
    }

    pub fn activate(&mut self, tile: u64, index: usize) {
        if let Some(LayoutNode::Tile { panels, active, .. }) = self.tile_mut(tile) {
            if index < panels.len() {
                *active = index;
            }
        }
    }

    /// Move `kind` into `target` as its active item (a tab / an overlay).
    pub fn move_to_tile(&mut self, kind: T, target: u64) {
        if let Some(cur) = self.find_tile_of(kind) {
            if cur == target {
                return;
            }
        }
        self.close(kind);
        if let Some(LayoutNode::Tile { panels, active, .. }) = self.tile_mut(target) {
            panels.push(kind);
            *active = panels.len() - 1;
        }
    }

    /// Drop `kind` on an edge of `target`: split at 0.5, new pane on that edge.
    pub fn split_with(&mut self, kind: T, target: u64, edge: DropEdge) {
        if let Some(cur) = self.find_tile_of(kind) {
            if cur == target && self.tile_items(target).map(|v| v.len() == 1).unwrap_or(false) {
                return;
            }
        }
        self.close(kind);
        if self.tile_items(target).is_none() {
            // target vanished (it was the dragged item's own tile): re-open at root
            let pane = self.new_tile(vec![kind]);
            match self.root.take() {
                None => self.root = Some(pane),
                Some(old) => {
                    let (axis, first) = edge.placement();
                    let children = if first { vec![pane, old] } else { vec![old, pane] };
                    self.root = Some(LayoutNode::Split { axis, weights: vec![0.5, 0.5], children });
                }
            }
            return;
        }
        let pane = self.new_tile(vec![kind]);
        let (axis, new_first) = edge.placement();
        self.split_tile(target, axis, 0.5, pane, new_first);
    }

    /// Dock an entire tab group, preserving its tab order and selection.
    pub fn move_tile(&mut self, source: u64, target: u64, edge: Option<DropEdge>) {
        if source == target || self.tile_mut(target).is_none() {
            return;
        }
        let Some(LayoutNode::Tile { panels, active, .. }) = self.tile_mut(source) else {
            return;
        };
        let panels = std::mem::take(panels);
        let active = *active;
        self.remove_tile(source);
        if let Some(edge) = edge {
            let (axis, first) = edge.placement();
            let tile = LayoutNode::Tile { id: source, panels, active };
            self.split_tile(target, axis, 0.5, tile, first);
        } else if let Some(LayoutNode::Tile { panels: items, active: selection, .. }) = self.tile_mut(target) {
            *selection = items.len() + active;
            items.extend(panels);
        }
    }

    /// Set the boundary between child `index` and `index + 1` of the split at
    /// `path` to fraction `frac` of the split's extent.
    pub fn set_ratio(&mut self, path: &NodePath, index: usize, frac: f32) {
        let mut node = self.root.as_mut();
        for &i in path {
            node = match node {
                Some(LayoutNode::Split { children, .. }) => children.get_mut(i),
                _ => None,
            };
        }
        if let Some(LayoutNode::Split { weights, .. }) = node {
            if index + 1 >= weights.len() {
                return;
            }
            let before: f32 = weights[..index].iter().sum();
            let pair = weights[index] + weights[index + 1];
            let lo = before + MIN_WEIGHT;
            let hi = before + pair - MIN_WEIGHT;
            if hi <= lo {
                return;
            }
            let b = frac.clamp(lo, hi);
            weights[index] = b - before;
            weights[index + 1] = pair - weights[index];
        }
    }

    /// Insert `pane` next to `target` along `axis`. Joins the parent split when
    /// it has the same axis; otherwise the target tile becomes a 2-way split.
    /// `ratio` is the share the *new* pane gets of the target's extent.
    fn split_tile(&mut self, target: u64, axis: SplitAxis, ratio: f32, pane: LayoutNode<T>, new_first: bool) {
        // Returns true when the target was found in this subtree (and handled).
        fn walk<T: Copy>(n: &mut LayoutNode<T>, target: u64, axis: SplitAxis, ratio: f32, pane: &mut Option<LayoutNode<T>>, new_first: bool) -> bool {
            match n {
                LayoutNode::Tile { id, .. } => {
                    if *id == target {
                        if let Some(p) = pane.take() {
                            let old = std::mem::replace(n, LayoutNode::Tile { id: 0, panels: vec![], active: 0 });
                            let (children, weights) = if new_first { (vec![p, old], vec![ratio, 1.0 - ratio]) } else { (vec![old, p], vec![1.0 - ratio, ratio]) };
                            *n = LayoutNode::Split { axis, weights, children };
                        }
                        true
                    } else {
                        false
                    }
                }
                LayoutNode::Split { axis: pa, weights, children } => {
                    // direct child that is the target and same axis: join this split
                    if *pa == axis {
                        if let Some(i) = children.iter().position(|c| matches!(c, LayoutNode::Tile { id, .. } if *id == target)) {
                            if let Some(p) = pane.take() {
                                let w = weights[i];
                                let nw = w * ratio;
                                weights[i] = w - nw;
                                let at = if new_first { i } else { i + 1 };
                                weights.insert(at, nw);
                                children.insert(at, p);
                            }
                            return true;
                        }
                    }
                    for c in children.iter_mut() {
                        if walk(c, target, axis, ratio, pane, new_first) {
                            return true;
                        }
                    }
                    false
                }
            }
        }
        let mut pane = Some(pane);
        if let Some(r) = self.root.as_mut() {
            walk(r, target, axis, ratio, &mut pane, new_first);
            r.normalize();
        }
    }

    /// Close this tile and all of its tabs, collapsing its split if needed.
    pub fn remove_tile(&mut self, id: u64) {
        // returns true if `n` itself should be removed by its parent
        fn walk<T: Copy + PartialEq + std::fmt::Debug>(n: &mut LayoutNode<T>, id: u64) -> bool {
            match n {
                LayoutNode::Tile { id: tid, .. } => *tid == id,
                LayoutNode::Split { weights, children, .. } => {
                    let mut removed = None;
                    for (i, c) in children.iter_mut().enumerate() {
                        if walk(c, id) {
                            removed = Some(i);
                            break;
                        }
                    }
                    if let Some(i) = removed {
                        children.remove(i);
                        weights.remove(i);
                        normalize_weights(weights);
                        if children.len() == 1 {
                            let only = children.pop().unwrap();
                            *n = only;
                        }
                    }
                    false
                }
            }
        }
        if let Some(r) = self.root.as_mut() {
            if walk(r, id) {
                self.root = None;
            } else {
                r.normalize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_bottom_stays_flat() {
        let mut l: Layout<i64> = Layout::empty();
        for i in 0..11 {
            l.append_bottom(i);
        }
        match l.root.as_ref().unwrap() {
            LayoutNode::Split { children, weights, .. } => {
                assert_eq!(children.len(), 11);
                assert!((weights.iter().sum::<f32>() - 1.0).abs() < 1e-4);
                assert!(children.iter().all(|c| matches!(c, LayoutNode::Tile { .. })));
            }
            _ => panic!("expected split"),
        }
        l.close(5);
        assert_eq!(l.tile_count(), 10);
        l.close(0);
        assert_eq!(l.tile_count(), 9);
    }

    #[test]
    fn append_on_either_axis_stays_flat() {
        let mut columns: Layout<i64> = Layout::empty();
        for item in 0..4 {
            columns.append(item, SplitAxis::Horizontal);
        }
        columns.append(2, SplitAxis::Horizontal);
        match columns.root.as_ref().unwrap() {
            LayoutNode::Split { axis, children, weights } => {
                assert_eq!(*axis, SplitAxis::Horizontal);
                assert_eq!(children.len(), 4);
                assert!(weights.iter().all(|weight| (weight - 0.25).abs() < 1e-4));
            }
            _ => panic!("expected split"),
        }
        columns.append(9, SplitAxis::Vertical);
        match columns.root.as_ref().unwrap() {
            LayoutNode::Split { axis, children, weights } => {
                assert_eq!(*axis, SplitAxis::Vertical);
                assert_eq!(children.len(), 2);
                assert_eq!(weights, &vec![0.5, 0.5]);
                assert!(matches!(&children[0], LayoutNode::Split { axis: SplitAxis::Horizontal, children, .. } if children.len() == 4));
            }
            _ => panic!("expected split"),
        }
        assert_eq!(columns.open_panels(), vec![0, 1, 2, 3, 9]);
    }

    #[test]
    fn taking_an_inactive_tab_out_keeps_the_selected_item() {
        let mut l: Layout<i64> = Layout::empty();
        l.root = Some(l.make_tile(vec![1, 2, 3], 1));
        l.append(9, SplitAxis::Horizontal);
        let group = l.find_tile_of(2).unwrap();
        let other = l.find_tile_of(9).unwrap();
        l.move_to_tile(1, other);
        assert!(l.is_active(2), "the selected tab is still the selected one");
        assert_eq!(l.tile_items(group), Some(vec![2, 3]));
        l.split_with(3, group, DropEdge::Right);
        assert!(l.is_active(2));
        l.close(2);
        assert_eq!(l.tile_count(), 2);
    }

    #[test]
    fn split_same_axis_joins_parent() {
        let mut l: Layout<i64> = Layout::empty();
        l.append_bottom(1);
        l.append_bottom(2);
        // drop 3 under 1: vertical, joins root split
        let t1 = l.find_tile_of(1).unwrap();
        l.split_with(3, t1, DropEdge::Bottom);
        match l.root.as_ref().unwrap() {
            LayoutNode::Split { children, .. } => assert_eq!(children.len(), 3),
            _ => panic!(),
        }
        assert_eq!(l.open_panels(), vec![1, 3, 2]);
        // drop 4 right of 2: nested horizontal
        let t2 = l.find_tile_of(2).unwrap();
        l.split_with(4, t2, DropEdge::Right);
        assert_eq!(l.open_panels(), vec![1, 3, 2, 4]);
        // overlay 4 onto 1
        l.move_to_tile(4, t1);
        assert_eq!(l.tile_items(t1).unwrap(), vec![1, 4]);
        assert_eq!(l.tile_count(), 3);
    }

    #[test]
    fn set_ratio_moves_boundary() {
        let mut l: Layout<i64> = Layout::empty();
        l.append_bottom(1);
        l.append_bottom(2);
        l.append_bottom(3);
        l.set_ratio(&vec![], 0, 0.5);
        match l.root.as_ref().unwrap() {
            LayoutNode::Split { weights, .. } => {
                assert!((weights[0] - 0.5).abs() < 1e-4);
                assert!((weights[0] + weights[1] - 2.0 / 3.0).abs() < 1e-4);
            }
            _ => panic!(),
        }
    }
}
