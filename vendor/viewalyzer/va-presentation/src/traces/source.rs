// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded recording queries used by the shared chart tree. Live rings have no recording source.
use super::Ns;
use std::{collections::HashSet, time::Duration};

pub trait VisibleSeries {
    fn admit(&self, visible: &HashSet<i64>) -> bool;
}
pub use va_view_data::series::{
    Bin, Envelope, SignalHistogram as Histogram, SignalSummary as Summary,
};
pub trait SeriesQueries: VisibleSeries {
    fn pending(&self) -> bool;
    fn error(&self) -> Option<String>;
    /// Changes with everything that a drawing can show.
    fn version(&self) -> (usize, u64);
    /// Changes only when a sample can have another value. A source that loads its charts
    /// piece by piece gets a new version with each of them, and its samples stay.
    fn identity(&self) -> (usize, u64) {
        self.version()
    }
    fn end(&self, actor: i64) -> Option<Ns>;
    fn round_trip(&self) -> Option<Duration>;
    fn envelope_toward(
        &self,
        actor: i64,
        start: Ns,
        end: Ns,
        columns: usize,
        travel: i128,
    ) -> Option<Envelope>;
    fn request_summary(&self, actor: i64, start: Ns, end: Ns, bins: usize) -> Option<Summary>;
    fn recent_samples(&self, actor: i64, t: Ns, n: usize) -> Vec<(Ns, f64)>;
    fn in_memory(&self) -> bool;
    fn value_at(&self, actor: i64, t: Ns) -> Option<f64>;
    fn exact_read_pending(&self, actor: i64, t: Ns) -> bool;
    fn exact_read_empty(&self, actor: i64, t: Ns) -> bool;
}

impl<T: VisibleSeries + ?Sized> VisibleSeries for std::sync::Arc<T> {
    fn admit(&self, visible: &HashSet<i64>) -> bool {
        (**self).admit(visible)
    }
}
impl<T: SeriesQueries + ?Sized> SeriesQueries for std::sync::Arc<T> {
    fn pending(&self) -> bool {
        (**self).pending()
    }
    fn error(&self) -> Option<String> {
        (**self).error()
    }
    fn version(&self) -> (usize, u64) {
        (**self).version()
    }
    fn identity(&self) -> (usize, u64) {
        (**self).identity()
    }
    fn end(&self, actor: i64) -> Option<Ns> {
        (**self).end(actor)
    }
    fn round_trip(&self) -> Option<Duration> {
        (**self).round_trip()
    }
    fn envelope_toward(
        &self,
        actor: i64,
        start: Ns,
        end: Ns,
        columns: usize,
        travel: i128,
    ) -> Option<Envelope> {
        (**self).envelope_toward(actor, start, end, columns, travel)
    }
    fn request_summary(&self, actor: i64, start: Ns, end: Ns, bins: usize) -> Option<Summary> {
        (**self).request_summary(actor, start, end, bins)
    }
    fn recent_samples(&self, actor: i64, t: Ns, n: usize) -> Vec<(Ns, f64)> {
        (**self).recent_samples(actor, t, n)
    }
    fn in_memory(&self) -> bool {
        (**self).in_memory()
    }
    fn value_at(&self, actor: i64, t: Ns) -> Option<f64> {
        (**self).value_at(actor, t)
    }
    fn exact_read_pending(&self, actor: i64, t: Ns) -> bool {
        (**self).exact_read_pending(actor, t)
    }
    fn exact_read_empty(&self, actor: i64, t: Ns) -> bool {
        (**self).exact_read_empty(actor, t)
    }
}
