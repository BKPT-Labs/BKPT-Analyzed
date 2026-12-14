// SPDX-License-Identifier: GPL-3.0-or-later
//! Display responses for a bounded channel query.
type Ns = i64;

#[derive(Clone, Copy, Debug)]
pub struct Bin {
    pub min: f64,
    pub max: f64,
    pub gap: bool,
    pub at: Option<Ns>,
}

impl Bin {
    pub fn point(t: Ns, v: f64) -> Self {
        Self {
            at: Some(t),
            min: v,
            max: v,
            gap: !v.is_finite(),
        }
    }
}

impl Default for Bin {
    fn default() -> Self {
        Self {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            gap: false,
            at: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SignalHistogram {
    pub min: f64,
    pub max: f64,
    pub counts: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct SignalSummary {
    pub statistics: [f64; 5],
    pub histogram: SignalHistogram,
    /// A completed read failure, distinct from a pending or empty window.
    pub error: Option<String>,
}

impl SignalSummary {
    pub fn failed(bins: usize, error: String) -> Self {
        Self {
            statistics: [f64::NAN; 5],
            error: Some(error),
            histogram: SignalHistogram {
                min: f64::NAN,
                max: f64::NAN,
                counts: vec![0; bins.clamp(1, 4096)],
            },
        }
    }
}

#[derive(Clone)]
pub struct Envelope {
    pub range: (Ns, Ns),
    pub bins: Vec<Bin>,
    pub revision: Option<u64>,
    pub pending: bool,
    pub failed: bool,
}
