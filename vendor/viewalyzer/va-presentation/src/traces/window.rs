// SPDX-License-Identifier: GPL-3.0-or-later
//! Retention used by the standalone and hosted live charts.
use std::collections::VecDeque;
pub const DEFAULT_MAX_SAMPLES:usize = 200_000;
pub const DEFAULT_WINDOW_NS:i64 = 10_000_000_000;
pub fn append(ring:&mut VecDeque<(i64,f64)>,sample:(i64,f64),limit:usize) {
    ring.push_back(sample);
    if ring.len()>limit {ring.pop_front();}
}
pub fn trim(ring:&mut VecDeque<(i64,f64)>,edge:i64) {
    // Preserve the last sample before the window so the line enters from the left.
    while ring.len()>2 && ring[1].0<edge {ring.pop_front();}
}
