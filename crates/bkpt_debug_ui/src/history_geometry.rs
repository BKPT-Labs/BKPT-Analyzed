// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded projection and hit rows retained independently of pointer repainting.
use crate::history_viewport::Range;
use bkpt_debug_runtime::{HistoryRecording, history_query::Nodes};
use gpui::{Bounds, Pixels, Point, point, px, size};
use std::collections::BTreeMap;

pub(super) const MAX_NODES: usize = 8192;
pub(super) type DisplayRows = Vec<(usize, u32, bool)>;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct GeometryKey {
    pub revision: u64,
    pub range: Range,
    /// How many rows are above the view. The first one can be cut.
    pub top: f32,
    pub fold: bool,
    pub scale: u32,
    pub bounds: Bounds<Pixels>,
    pub row_height: Pixels,
    pub spacing: Pixels,
}

#[derive(Default)]
struct HitRow {
    indices: Vec<usize>,
    rightmost: Vec<Pixels>,
}

#[derive(Default)]
pub(super) struct Geometry {
    key: Option<GeometryKey>,
    pub bounds: Bounds<Pixels>,
    pub hits: Vec<(Bounds<Pixels>, usize)>,
    rows: BTreeMap<u32, HitRow>,
    pub gaps: Vec<Bounds<Pixels>>,
    pub builds: u64,
}
impl Geometry {
    pub fn prepare(
        &mut self,
        nodes: Option<&Nodes>,
        rows: &DisplayRows,
        gaps: &[u64],
        key: GeometryKey,
    ) {
        if self.key == Some(key) {
            return;
        }
        self.key = Some(key);
        self.bounds = key.bounds;
        self.builds += 1;
        self.hits.clear();
        self.rows.clear();
        self.gaps.clear();
        let Some(n) = nodes else { return };
        let count = node_count(n);
        let first = key.top.max(0.) as u32;
        let end = (key.top.max(0.) + rows_in(key.bounds.size.height, key.row_height)).ceil() as u32;
        let start = rows.partition_point(|(_, d, _)| *d < first);
        for &(i, depth, hidden) in rows[start..]
            .iter()
            .take_while(|(_, d, _)| *d < end)
        {
            if i >= count
                || hidden
                || n.t1[i] <= n.t0[i]
                || n.t1[i] <= key.range.start
                || n.t0[i] >= key.range.end
            {
                continue;
            }
            let y = key.bounds.top() + key.row_height * (depth as f32 - key.top);
            let x =
                (n.t0[i].max(key.range.start) - key.range.start) as f64 / key.range.span() as f64;
            let width = (n.t1[i].min(key.range.end) - n.t0[i].max(key.range.start)) as f64
                / key.range.span() as f64;
            let left = key.bounds.left() + key.bounds.size.width * x as f32;
            let rect = Bounds::new(
                point(left, y),
                size(
                    (key.bounds.size.width * width as f32)
                        .max(px(1.))
                        .min(key.bounds.right() - left),
                    key.row_height - key.spacing,
                ),
            );
            let row = self.rows.entry(depth).or_default();
            row.indices.push(self.hits.len());
            row.rightmost.push(
                row.rightmost
                    .last()
                    .copied()
                    .unwrap_or(rect.right())
                    .max(rect.right()),
            );
            self.hits.push((rect, i));
        }
        for gap in gaps
            .iter()
            .take(2048)
            .filter(|p| **p >= key.range.start && **p < key.range.end)
        {
            let x = (*gap - key.range.start) as f64 / key.range.span() as f64;
            self.gaps.push(Bounds::new(
                point(
                    key.bounds.left() + key.bounds.size.width * x as f32,
                    key.bounds.top(),
                ),
                size(key.spacing * 2., key.bounds.size.height),
            ));
        }
    }

    pub fn hit(&self, pos: Point<Pixels>) -> Option<usize> {
        let key = self.key?;
        if !self.bounds.contains(&pos) {
            return None;
        }
        let row = (rows_in(pos.y - self.bounds.top(), key.row_height) + key.top).max(0.) as u32;
        let row = self.rows.get(&row)?;
        let end = row
            .indices
            .partition_point(|i| self.hits[*i].0.left() <= pos.x);
        // Prefix extents stop a miss immediately even when the row contains thousands of cells.
        for slot in (0..end).rev() {
            if row.rightmost[slot] < pos.x {
                break;
            }
            let (rect, index) = self.hits[row.indices[slot]];
            if rect.contains(&pos) {
                return Some(index);
            }
        }
        None
    }
}

pub(super) fn rows_in(height: Pixels, row_height: Pixels) -> f32 {
    f32::from(height) / f32::from(row_height).max(1.)
}

pub(super) fn node_count(n: &Nodes) -> usize {
    [
        MAX_NODES,
        n.id.len(),
        n.r#fn.len(),
        n.parent.len(),
        n.depth.len(),
        n.t0.len(),
        n.t1.len(),
        n.kind.len(),
        n.weight.len(),
    ]
    .into_iter()
    .min()
    .unwrap_or(0)
}

pub(super) fn same_nodes(a: Option<&Nodes>, b: Option<&Nodes>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            let count = node_count(a);
            count == node_count(b)
                && a.id[..count] == b.id[..count]
                && a.r#fn[..count] == b.r#fn[..count]
                && a.parent[..count] == b.parent[..count]
                && a.depth[..count] == b.depth[..count]
                && a.t0[..count] == b.t0[..count]
                && a.t1[..count] == b.t1[..count]
                && a.kind[..count] == b.kind[..count]
                && a.weight[..count] == b.weight[..count]
        }
        (None, None) => true,
        _ => false,
    }
}

pub(super) fn gaps(recording: &HistoryRecording) -> &[u64] {
    recording
        .window
        .as_ref()
        .and_then(|r| r.window.as_ref())
        .and_then(|w| w.gaps.as_deref())
        .unwrap_or(&[])
}

pub(super) fn display_rows(nodes: Option<&Nodes>, fold: bool) -> DisplayRows {
    let Some(n) = nodes else { return vec![] };
    let mut order: Vec<_> = (0..node_count(n)).collect();
    order.sort_unstable_by_key(|i| (n.depth[*i], n.t0[*i]));
    let mut depths = BTreeMap::new();
    let mut rows: Vec<_> = order
        .into_iter()
        .map(|i| {
            let (depth, hidden) = if fold && n.weight[i] == 1 && n.id[i] >= 0 {
                let parent = depths.get(&n.parent[i]).copied();
                let repeated = parent.is_some_and(|(f, _)| f == n.r#fn[i]);
                let depth = parent.map_or(n.depth[i], |(_, d)| d + u32::from(!repeated));
                depths.insert(n.id[i], (n.r#fn[i], depth));
                (depth, repeated)
            } else {
                (n.depth[i], false)
            };
            (i, depth, hidden)
        })
        .collect();
    rows.sort_unstable_by_key(|(i, d, _)| (*d, n.t0[*i]));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    fn nodes(count: usize) -> Nodes {
        Nodes {
            id: (0..count as i32).collect(),
            r#fn: vec![1; count],
            parent: vec![-1; count],
            depth: vec![0; count],
            t0: (0..count as u64).map(|i| i * 10).collect(),
            t1: (0..count as u64).map(|i| i * 10 + 5).collect(),
            kind: vec![0; count],
            weight: vec![1; count],
        }
    }
    fn key() -> GeometryKey {
        GeometryKey {
            revision: 1,
            range: Range::new(0, 1000),
            top: 0.,
            fold: false,
            scale: 1,
            bounds: Bounds::new(point(px(10.), px(20.)), size(px(1000.), px(100.))),
            row_height: px(10.),
            spacing: px(1.),
        }
    }
    #[test]
    fn hover_reuses_geometry_and_miss_is_row_bounded() {
        let n = nodes(MAX_NODES);
        let rows = display_rows(Some(&n), false);
        let mut g = Geometry::default();
        let k = GeometryKey {
            range: Range::new(0, 81920),
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(81920.), px(100.))),
            ..key()
        };
        g.prepare(Some(&n), &rows, &[], k);
        let allocation = g.hits.as_ptr();
        let start = std::time::Instant::now();
        for i in 0..100_000 {
            g.prepare(Some(&n), &rows, &[], k);
            let slot = i % MAX_NODES;
            assert_eq!(g.hit(point(px(slot as f32 * 10. + 2.), px(2.))), Some(slot));
            assert_eq!(g.hit(point(px(slot as f32 * 10. + 8.), px(2.))), None);
        }
        eprintln!(
            "100000 cached history hit/miss pairs: {:?}",
            start.elapsed()
        );
        assert_eq!(g.builds, 1);
        assert_eq!(g.hits.as_ptr(), allocation);
        let start = std::time::Instant::now();
        for revision in 2..1002 {
            g.prepare(Some(&n), &rows, &[], GeometryKey { revision, ..k });
        }
        eprintln!(
            "1000 full 8192-cell geometry rebuilds: {:?}",
            start.elapsed()
        );
        assert_eq!(g.builds, 1001);
    }
    #[test]
    fn geometry_key_invalidates_every_spatial_input() {
        let n = nodes(10);
        let rows = display_rows(Some(&n), false);
        let mut g = Geometry::default();
        let mut k = key();
        g.prepare(Some(&n), &rows, &[20], k);
        k.revision += 1;
        g.prepare(Some(&n), &rows, &[20], k);
        k.range = Range::new(0, 500);
        g.prepare(Some(&n), &rows, &[20], k);
        k.top = 1.;
        g.prepare(Some(&n), &rows, &[20], k);
        k.fold = true;
        g.prepare(Some(&n), &rows, &[20], k);
        k.scale = 2;
        g.prepare(Some(&n), &rows, &[20], k);
        k.bounds.origin.x += px(10.);
        g.prepare(Some(&n), &rows, &[20], k);
        k.row_height = px(20.);
        g.prepare(Some(&n), &rows, &[20], k);
        assert_eq!(g.builds, 8);
        assert!(g.hits.is_empty());
        assert_eq!(g.gaps.len(), 1);
    }
    #[test]
    fn malformed_and_oversized_payloads_are_bounded_to_visible_depths() {
        let mut n = nodes(10000);
        n.depth = (0..10000).map(|i| i % 128).collect();
        let rows = display_rows(Some(&n), false);
        assert_eq!(rows.len(), MAX_NODES);
        let mut g = Geometry::default();
        g.prepare(
            Some(&n),
            &rows,
            &[],
            GeometryKey {
                range: Range::new(0, 100000),
                top: 120.,
                ..key()
            },
        );
        assert!(g.hits.len() <= MAX_NODES / 128 * 8);
        assert!(g.hits.iter().all(|(_, i)| n.depth[*i] >= 120));
        n.t1.truncate(4);
        assert_eq!(display_rows(Some(&n), true).len(), 4);
    }
    #[test]
    fn a_row_that_is_scrolled_halfway_out_is_still_drawn_and_found() {
        let mut n = nodes(40);
        n.depth = (0..40).collect();
        n.t0 = vec![0; 40];
        n.t1 = vec![1000; 40];
        let rows = display_rows(Some(&n), false);
        let mut g = Geometry::default();
        // Ten rows fit. Scrolled by three and a half, eleven of them are at least partly to be seen.
        g.prepare(Some(&n), &rows, &[], GeometryKey { top: 3.5, ..key() });
        assert_eq!(g.hits.iter().map(|(_, i)| *i).collect::<Vec<_>>(), (3..14).collect::<Vec<_>>());
        assert!(g.hits.iter().all(|(rect, _)| rect.size.height == px(9.)), "A cut row keeps its height, so its name stays in place");
        assert_eq!(g.hit(point(px(500.), px(22.))), Some(3));
        assert_eq!(g.hit(point(px(500.), px(26.))), Some(4));
        assert_eq!(g.hit(point(px(500.), px(118.))), Some(13));
        assert_eq!(g.hit(point(px(500.), px(121.))), None, "Nothing is found outside the view");
    }
    #[test]
    fn recursion_fold_keeps_siblings_in_time_order_and_groups_visible() {
        let mut n = nodes(5);
        n.r#fn = vec![1, 1, 2, 3, 1];
        n.parent = vec![-1, 0, 1, 0, 0];
        n.depth = vec![0, 1, 2, 1, 1];
        n.t0 = vec![0, 10, 20, 60, 80];
        n.t1 = vec![100, 50, 40, 70, 90];
        n.weight[4] = 3;
        let rows = display_rows(Some(&n), true);
        assert_eq!(
            rows,
            vec![
                (0, 0, false),
                (1, 0, true),
                (2, 1, false),
                (3, 1, false),
                (4, 1, false)
            ]
        );
        let mut g = Geometry::default();
        g.prepare(
            Some(&n),
            &rows,
            &[],
            GeometryKey {
                range: Range::new(0, 100),
                fold: true,
                ..key()
            },
        );
        assert_eq!(g.hit(point(px(260.), px(32.))), Some(2));
        assert_eq!(g.hit(point(px(660.), px(32.))), Some(3));
        assert_eq!(g.hit(point(px(860.), px(32.))), Some(4));
        assert_eq!(g.hits.len(), 4);
    }
    #[test]
    fn same_window_metadata_does_not_hide_new_node_data() {
        let a = nodes(3);
        let mut b = a.clone();
        assert!(same_nodes(Some(&a), Some(&b)));
        b.weight[1] = 4;
        assert!(!same_nodes(Some(&a), Some(&b)));
        b = a.clone();
        b.r#fn[1] = 2;
        assert!(!same_nodes(Some(&a), Some(&b)));
        b = a.clone();
        b.t0[1] += 1;
        assert!(!same_nodes(Some(&a), Some(&b)));
    }
}
