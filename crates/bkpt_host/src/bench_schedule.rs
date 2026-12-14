// SPDX-License-Identifier: GPL-3.0-or-later

//! The watches Studio wants and the interval it asks for. The bench engine
//! schedules and reads them; this list is what the owner reconciles the
//! engine's watches with, and what the views show.

use serde_json::Value;
use std::{collections::HashMap, time::Duration};

pub(crate) const WATCH_LIMIT: usize = 16;
pub(crate) const WATCH_FAILURE_LIMIT: u8 = 3;
/// The intervals offered, in milliseconds.
pub(crate) const WATCH_INTERVALS: [u64; 8] = [100, 200, 500, 1_000, 2_000, 5_000, 10_000, 30_000];
pub(crate) const DEFAULT_WATCH_INTERVAL: u64 = 100;
/// The measured period is "behind" only when it misses the interval by more
/// than this, so ordinary jitter does not flicker the watching line.
const BEHIND_FACTOR: f64 = 1.25;

/// A reading taken again and again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Watch {
    pub(crate) instrument: String,
    pub(crate) resource: String,
    pub(crate) channel: String,
    pub(crate) quantity: String,
}

impl Watch {
    pub(crate) fn key(&self) -> String {
        watch_key(&self.instrument, &self.channel, &self.quantity)
    }
}

/// One reading of one channel, whatever its unit. The unit separator never
/// appears in an instrument id, channel or quantity. It also ends the key,
/// so a watch key is the start of every series key of that watch.
pub(crate) fn watch_key(instrument: &str, channel: &str, quantity: &str) -> String {
    format!("{instrument}\u{1f}{channel}\u{1f}{quantity}\u{1f}")
}

pub(crate) fn measure_args(
    instrument: &str,
    resource: &str,
    channel: &str,
    quantity: &str,
) -> Vec<String> {
    vec![
        "bench".into(),
        "measure".into(),
        "--instrument".into(),
        instrument.to_owned(),
        "--resource".into(),
        resource.to_owned(),
        "--channel".into(),
        channel.to_owned(),
        "--quantity".into(),
        quantity.to_owned(),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Measured,
    Unavailable,
    Failed,
}

/// What a reading's provider status means for charting and for a watch.
pub(crate) fn outcome(reading: &Value) -> Outcome {
    match reading["status"].as_str() {
        Some("measured") if reading["value"].as_f64().is_some_and(f64::is_finite) => {
            Outcome::Measured
        }
        Some("unavailable") => Outcome::Unavailable,
        _ => Outcome::Failed,
    }
}

/// "0.1", "0.13", "2", "2.5" or "30": seconds as the panel shows them.
pub(crate) fn seconds_label(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    let text = if seconds < 1. {
        format!("{seconds:.2}")
    } else {
        format!("{seconds:.1}")
    };
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The watching line, saying so when the slowest watch falls behind.
pub(crate) fn watching_line(count: usize, interval: Duration, slowest: Option<Duration>) -> String {
    let readings = if count == 1 { "reading" } else { "readings" };
    let asked = seconds_label(interval);
    match slowest {
        Some(reached) if reached.as_secs_f64() > interval.as_secs_f64() * BEHIND_FACTOR => format!(
            // The reached rate comes first: the panel cuts a long line off at its default width.
            "Watching {count} · about {} s each ({asked} s asked)",
            seconds_label(reached)
        ),
        _ => format!("Watching {count} {readings} every {asked} s"),
    }
}

/// What the owner knows of one wanted watch: which start of it this is, and
/// the period the engine reports it reaching.
#[derive(Clone, Copy, Debug)]
struct Started {
    generation: u64,
    period: Option<Duration>,
}

/// The watches Studio wants, in the order they were started.
pub(crate) struct Watches {
    watches: Vec<Watch>,
    started: HashMap<String, Started>,
    generation: u64,
    /// Milliseconds.
    interval: u64,
}

impl Default for Watches {
    fn default() -> Self {
        Self {
            watches: Vec::new(),
            started: HashMap::new(),
            generation: 0,
            interval: DEFAULT_WATCH_INTERVAL,
        }
    }
}

impl Watches {
    pub(crate) fn watches(&self) -> &[Watch] {
        &self.watches
    }

    pub(crate) fn is_watched(&self, key: &str) -> bool {
        self.watches.iter().any(|watch| watch.key() == key)
    }

    pub(crate) fn interval_milliseconds(&self) -> u64 {
        self.interval
    }

    /// Periods start over, since they described the old interval.
    pub(crate) fn set_interval(&mut self, milliseconds: u64) {
        self.interval = milliseconds.max(1);
        for started in self.started.values_mut() {
            started.period = None;
        }
    }

    /// Starts watching a reading.
    pub(crate) fn start_watch(
        &mut self,
        instrument: &str,
        resource: &str,
        channel: &str,
        quantity: &str,
    ) -> Result<(), String> {
        let key = watch_key(instrument, channel, quantity);
        if self.is_watched(&key) {
            return Ok(());
        }
        if self.watches.len() >= WATCH_LIMIT {
            return Err(format!(
                "Up to {WATCH_LIMIT} readings can be watched at once."
            ));
        }
        self.generation += 1;
        self.started.insert(
            key,
            Started {
                generation: self.generation,
                period: None,
            },
        );
        self.watches.push(Watch {
            instrument: instrument.to_owned(),
            resource: resource.to_owned(),
            channel: channel.to_owned(),
            quantity: quantity.to_owned(),
        });
        Ok(())
    }

    pub(crate) fn stop_watch(&mut self, key: &str) -> Option<Watch> {
        let index = self.watches.iter().position(|watch| watch.key() == key)?;
        self.started.remove(key);
        Some(self.watches.remove(index))
    }

    /// Stops one watch if it is still the one started as `generation`.
    pub(crate) fn stop_current(&mut self, key: &str, generation: u64) -> Option<Watch> {
        if self.generation_of(key) != Some(generation) {
            return None;
        }
        self.stop_watch(key)
    }

    pub(crate) fn stop_all(&mut self) {
        self.watches.clear();
        self.started.clear();
    }

    pub(crate) fn take_watches(&mut self) -> Vec<Watch> {
        std::mem::take(&mut self.watches)
    }

    /// Replaces the watches, as after a discovery moved or removed some.
    pub(crate) fn adopt(&mut self, watches: Vec<Watch>) {
        for watch in &watches {
            if !self.started.contains_key(&watch.key()) {
                self.generation += 1;
                self.started.insert(
                    watch.key(),
                    Started {
                        generation: self.generation,
                        period: None,
                    },
                );
            }
        }
        self.started
            .retain(|key, _| watches.iter().any(|watch| watch.key() == *key));
        self.watches = watches;
    }

    /// The generation the watch under `key` was started as.
    pub(crate) fn generation_of(&self, key: &str) -> Option<u64> {
        self.is_watched(key)
            .then(|| self.started.get(key).map(|started| started.generation))
            .flatten()
    }

    /// The period the engine measured for the watch under `key`.
    pub(crate) fn report_period(&mut self, key: &str, period: Option<Duration>) {
        if let Some(started) = self.started.get_mut(key) {
            started.period = period;
        }
    }

    /// The period the watch under `key` reaches, once measured.
    pub(crate) fn period(&self, key: &str) -> Option<Duration> {
        self.started.get(key)?.period
    }

    fn slowest_period(&self) -> Option<Duration> {
        self.watches
            .iter()
            .filter_map(|watch| self.period(&watch.key()))
            .max()
    }

    pub(crate) fn watching_line(&self) -> Option<String> {
        (!self.watches.is_empty()).then(|| {
            watching_line(
                self.watches.len(),
                Duration::from_millis(self.interval),
                self.slowest_period(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_watching_line_says_when_the_instrument_falls_behind() {
        let tenth = Duration::from_millis(100);
        assert_eq!(
            watching_line(4, tenth, None),
            "Watching 4 readings every 0.1 s"
        );
        assert_eq!(
            watching_line(4, tenth, Some(Duration::from_millis(120))),
            "Watching 4 readings every 0.1 s"
        );
        assert_eq!(
            watching_line(4, tenth, Some(Duration::from_millis(130))),
            "Watching 4 · about 0.13 s each (0.1 s asked)"
        );
        assert_eq!(
            watching_line(1, Duration::from_secs(2), Some(Duration::from_millis(8400))),
            "Watching 1 · about 8.4 s each (2 s asked)"
        );
        let labels: Vec<String> = WATCH_INTERVALS
            .iter()
            .map(|milliseconds| seconds_label(Duration::from_millis(*milliseconds)))
            .collect();
        assert_eq!(labels, ["0.1", "0.2", "0.5", "1", "2", "5", "10", "30"]);
    }

    #[test]
    fn a_reading_status_decides_its_outcome() {
        let measured = serde_json::json!({"status":"measured","value":1.5});
        assert_eq!(outcome(&measured), Outcome::Measured);
        assert_eq!(
            outcome(&serde_json::json!({"status":"unavailable"})),
            Outcome::Unavailable
        );
        assert_eq!(
            outcome(&serde_json::json!({"status":"measured","value":null})),
            Outcome::Failed
        );
        assert_eq!(outcome(&serde_json::json!({"value":1.5})), Outcome::Failed);
    }
}
