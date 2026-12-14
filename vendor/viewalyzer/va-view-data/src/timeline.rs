// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded Timeline display geometry.
type Ns = i64;
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub enum ActorKind {
    Task,
    Isr,
    /// A user "function"/event span (VA_EVENT_USER_EVENT start/end pairs).
    UserEvent,
    /// A data channel (user_trace / float_trace / counter / poll).
    Channel,
    Resource,
    Other,
}

/// A closed interval on one actor's lane.
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub start: Ns,
    pub end: Ns,
    /// Event id of the start event (for hit-testing back to the table).
    pub event_id: i64,
}
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub actor: i64,
    pub start: Ns,
    pub end: Ns,
    /// Display-only coverage: overlapping annotation spans can exceed 1.
    pub coverage: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct CoverageRun {
    pub start: u32,
    pub end: u32,
    pub coverage: f32,
}

/// Display-only occupancy raster. Integrate each cell into pixel columns,
/// quantise intensity to 32 steps, then combine equal adjacent columns. Work
/// is O(cells + pixels), even when a cell stretches across the entire screen.
pub fn coverage_runs(cells: &[Cell], view: (Ns, Ns), columns: usize) -> Vec<CoverageRun> {
    if cells.is_empty() {
        return Vec::new();
    }
    let columns = columns.clamp(1, 8192);
    let scale = columns as f64 / (view.1 as i128 - view.0 as i128).max(1) as f64;
    let mut edges = vec![0f64; columns];
    let mut delta = vec![0f64; columns + 1];
    let mut count_delta = vec![0i32; columns + 1];
    for cell in cells {
        let a = ((cell.start as i128 - view.0 as i128) as f64 * scale).clamp(0., columns as f64);
        let b = ((cell.end as i128 - view.0 as i128) as f64 * scale).clamp(0., columns as f64);
        if b <= a || cell.coverage <= 0. || !cell.coverage.is_finite() {
            continue;
        }
        let lo = a.floor() as usize;
        let hi = b.floor() as usize;
        let value = cell.coverage as f64;
        if lo == hi {
            edges[lo] += (b - a) * value;
            continue;
        }
        edges[lo] += (lo as f64 + 1. - a) * value;
        if lo + 1 < hi {
            delta[lo + 1] += value;
            delta[hi] -= value;
            count_delta[lo + 1] += 1;
            count_delta[hi] -= 1;
        }
        if hi < columns {
            edges[hi] += (b - hi as f64) * value;
        }
    }
    let mut result: Vec<CoverageRun> = Vec::new();
    let mut active = 0f64;
    let mut count = 0;
    for i in 0..columns {
        active += delta[i];
        count += count_delta[i];
        if count == 0 {
            active = 0.;
        }
        let value = (edges[i] + if count > 0 { active } else { 0. }).clamp(0., 1.);
        let step = if value > 0. {
            (value * 32. - 1e-9).ceil().max(1.) as u32
        } else {
            0
        };
        if step == 0 {
            continue;
        }
        let coverage = step as f32 / 32.;
        if let Some(last) = result.last_mut() {
            if last.end == i as u32 && last.coverage == coverage {
                last.end += 1;
                continue;
            }
        }
        result.push(CoverageRun {
            start: i as u32,
            end: i as u32 + 1,
            coverage,
        });
    }
    result
}

#[derive(Clone, Copy, Debug)]
pub struct SpanRun {
    pub start_col: u32,
    pub end_col: u32,
    pub coverage: f32,
}

/// Pixel occupancy of exact task spans, shared by eager rendering and bounded native hosts.
pub fn span_runs(spans:&[Span],t0:Ns,t1:Ns,width:f32,cover:&mut [f32],full:&mut [i32])->Vec<SpanRun>{
    let cols=width.max(1.0) as usize;
    let px_per_ns=width as f64/(t1-t0).max(1) as f64;
    cover.fill(0.);full.fill(0);
        for span in spans {
            let xs = ((span.start - t0) as f64 * px_per_ns) as f32;
            let xe = ((span.end - t0) as f64 * px_per_ns) as f32;
            let a = xs.max(0.0);
            let b = xe.min(width).max(a);
            let ia = a.floor() as usize;
            let ib = b.floor() as usize;
            if ia >= cols {
                continue;
            }
            if ia == ib {
                cover[ia] += b - a;
                continue;
            }
            cover[ia] += (ia as f32 + 1.0) - a;
            let interior_start = ia + 1;
            let interior_end = ib.min(cols);
            if interior_start < interior_end {
                full[interior_start] += 1;
                full[interior_end] -= 1;
            }
            if ib < cols {
                cover[ib] += b - ib as f32;
            }
        }

        let mut runs = Vec::new();
        let mut active = 0i32;
        let mut run_start: Option<usize> = None;
        let mut run_sum = 0.0f32;
        for i in 0..cols {
            active += full[i];
            let value = (cover[i] + if active > 0 { 1.0 } else { 0.0 }).min(1.0);
            if value > 0.001 {
                run_start.get_or_insert(i);
                run_sum += value;
            } else if let Some(start) = run_start.take() {
                runs.push(SpanRun {
                    start_col: start as u32,
                    end_col: i as u32,
                    coverage: (run_sum / (i - start) as f32).clamp(0.15, 1.0),
                });
                run_sum = 0.0;
            }
        }
        if let Some(start) = run_start {
            runs.push(SpanRun {
                start_col: start as u32,
                end_col: cols as u32,
                coverage: (run_sum / (cols - start) as f32).clamp(0.15, 1.0),
            });
        }
        // At far zoom a few empty pixels represent tens of milliseconds and
        // thousands of tiny quads buy no readable separation. Merge only
        // those sub-visual gaps, folding the blank columns into density. At
        // readable zoom (<= 1 ms/pixel) every original gap remains exact.
        let ns_per_px = (t1 - t0) as f64 / width.max(1.0) as f64;
        let max_gap = if ns_per_px > 5_000_000.0 {
            4u32
        } else if ns_per_px > 1_000_000.0 {
            2
        } else {
            0
        };
        if max_gap > 0 && runs.len() > 1 {
            let mut merged: Vec<SpanRun> = Vec::with_capacity(runs.len());
            for run in runs {
                if let Some(previous) = merged.last_mut() {
                    let gap = run.start_col.saturating_sub(previous.end_col);
                    if gap <= max_gap {
                        let previous_len = previous.end_col - previous.start_col;
                        let run_len = run.end_col - run.start_col;
                        let total_len = run.end_col - previous.start_col;
                        previous.coverage = ((previous.coverage * previous_len as f32
                            + run.coverage * run_len as f32)
                            / total_len.max(1) as f32)
                            .clamp(0.15, 1.0);
                        previous.end_col = run.end_col;
                        continue;
                    }
                }
                merged.push(run);
            }
            runs = merged;
        }
    runs
}
/// OS-aware priority comparison: Zephyr and ThreadX count down (lower number = higher
/// priority); FreeRTOS, bare-metal and unknown kernels count up.
pub fn higher_priority(os: &str, a: i64, b: i64) -> bool {
    let os = os.to_ascii_lowercase();
    if os.contains("zephyr") || os.contains("threadx") {
        a < b
    } else {
        a > b
    }
}

pub trait TimelineRecording: 'static {
    fn actor_name(&self, id: i64) -> String;
    fn time_origin(&self) -> Ns;
    fn spans_for(&self, actor: i64) -> &[Span];
    fn spans_in(&self, actor: i64, start: Ns, end: Ns) -> &[Span];
}
pub trait TimelineSummary: 'static {
    fn cells_for(&self, actor: i64) -> &[Cell];
}
