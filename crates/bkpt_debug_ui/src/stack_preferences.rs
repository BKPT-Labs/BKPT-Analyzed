// SPDX-License-Identifier: GPL-3.0-or-later
//! Saved user intent, independent of live frames and ephemeral inspection IDs.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const EXPRESSION_LIMIT: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StackPreference {
    pub expressions: Vec<String>,
    /// Show the kernel's tasks at each halt (one engine read per halt).
    #[serde(default)]
    pub rtos: bool,
    /// Also read every task's stack for its high-water mark.
    #[serde(default)]
    pub stack_usage: bool,
    /// Sample the running task while the core runs, as a Traces lane.
    #[serde(default)]
    pub activity: bool,
    #[serde(default)]
    pub rtos_card_open: Option<bool>,
    #[serde(default)]
    pub watch_history: bkpt_debug_runtime::WatchHistoryLimit,
    #[serde(default = "default_activity_interval")]
    pub activity_interval_ms: u64,
    #[serde(default = "default_delivery_interval")]
    pub delivery_interval_ms: u64,
    /// Zero follows presented frames; nonzero limits sample-only UI updates.
    #[serde(default)]
    pub ui_interval_ms: u64,
}

fn default_activity_interval() -> u64 { 10 }
fn default_delivery_interval() -> u64 { 50 }
impl Default for StackPreference {
    fn default() -> Self {
        Self { expressions: vec![], rtos: false, stack_usage: false, activity: false,
            rtos_card_open: None, watch_history: Default::default(),
            activity_interval_ms: default_activity_interval(),
            delivery_interval_ms: default_delivery_interval(), ui_interval_ms: 0 }
    }
}

impl StackPreference {
    /// Whether anything about the kernel is read on this core.
    pub fn rtos_enabled(&self) -> bool {
        self.rtos || self.activity
    }

    pub fn rtos_card_open(&self) -> bool {
        self.rtos_card_open.unwrap_or(self.rtos_enabled())
    }

    pub fn add(&mut self, expression: &str) -> Result<(), String> {
        let expression = expression.trim();
        if expression.is_empty()
            || expression.len() > 1024
            || expression.chars().any(char::is_control)
        {
            return Err("Enter an expression of 1–1024 characters on one line".into());
        }
        if self.expressions.iter().any(|e| e == expression) {
            return Err("This expression is already in the list".into());
        }
        if self.expressions.len() >= EXPRESSION_LIMIT {
            return Err("Remove an expression before adding another (32 maximum)".into());
        }
        self.expressions.push(expression.into());
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct StackPreferences(pub BTreeMap<String, StackPreference>);

impl StackPreferences {
    pub fn validate(&self) -> Result<(), String> {
        if self.0.len() > 128 {
            return Err("Too many saved expression contexts".into());
        }
        for (scope, preference) in &self.0 {
            if scope.len() > 8192 {
                return Err("Invalid expression context".into());
            }
            if !(1..=60000).contains(&preference.activity_interval_ms)
                || preference.delivery_interval_ms > 1000 || preference.ui_interval_ms > 1000 {
                return Err("Invalid watch timing settings".into());
            }
            let mut checked = StackPreference::default();
            for expression in &preference.expressions {
                checked.add(expression)?;
            }
            if checked.expressions != preference.expressions {
                return Err("Invalid saved expression".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rtos_disclosure_and_sample_capacity_round_trip_independently_of_acquisition() {
        let mut preference: StackPreference = serde_json::from_str(r#"{"expressions":[],"activity":true}"#).unwrap();
        assert!(preference.rtos_card_open());
        assert!(!StackPreference::default().rtos_card_open());
        assert_eq!(preference.watch_history.samples(), 8192);
        preference.watch_history = bkpt_debug_runtime::WatchHistoryLimit::try_from(65536).unwrap();
        preference.rtos_card_open = Some(false);
        let saved = serde_json::to_value(preference).unwrap();
        let restored: StackPreference = serde_json::from_value(saved.clone()).unwrap();
        assert!(!restored.rtos_card_open());
        assert!(restored.activity);
        assert_eq!(restored.watch_history.samples(), 65536);
        let mut invalid = saved;
        invalid["watch_history"] = u64::MAX.into();
        assert!(serde_json::from_value::<StackPreference>(invalid).is_err());
    }

    #[test]
    fn old_preferences_keep_timing_defaults_and_new_values_survive_reload() {
        let old: StackPreference = serde_json::from_str(r#"{"expressions":[],"activity":true}"#).unwrap();
        assert_eq!((old.activity_interval_ms, old.delivery_interval_ms, old.ui_interval_ms), (10, 50, 0));
        let mut new = old;
        new.activity_interval_ms = 4;
        new.delivery_interval_ms = 5;
        new.ui_interval_ms = 16;
        let mut preferences = StackPreferences(BTreeMap::from([("project/probe/core".into(), new)]));
        let restored: StackPreferences = serde_json::from_str(&serde_json::to_string(&preferences).unwrap()).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored.0, preferences.0);
        preferences.0.values_mut().next().unwrap().activity_interval_ms = 0;
        assert!(preferences.validate().is_err());
    }
    #[test]
    fn intent_is_bounded_and_round_trips_without_live_values() {
        let mut p = StackPreference::default();
        p.add(" counter ").unwrap();
        assert!(p.add("counter").is_err());
        assert!(p.add("a\nb").is_err());
        for i in 1..EXPRESSION_LIMIT {
            p.add(&format!("array[{i}]")).unwrap();
        }
        assert!(p.add("overflow").is_err());
        let preferences = StackPreferences(BTreeMap::from([("project/core".into(), p)]));
        let restored: StackPreferences =
            serde_json::from_str(&serde_json::to_string(&preferences).unwrap()).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored.0, preferences.0);
    }
}
