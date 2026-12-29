// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_protocol::{capabilities::ProbeSupport, results::OperationDescription, Scope};
use std::{collections::BTreeMap, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Rejected before transmission was queued.
    NotSent,
    /// Transport/deadline failure after admission. Reconcile before another
    /// dependent mutation; this is not permission to retry.
    Unknown,
    /// Toolkit replied with an error. Inspect its details for partial effects.
    Rejected,
}

#[derive(Clone, Debug)]
pub struct Error {
    pub code: String,
    pub message: String,
    pub outcome: Outcome,
    pub remote: Option<Box<bkpt_protocol::Error>>,
}

impl Error {
    pub(crate) fn new(code: &str, message: impl Into<String>, outcome: Outcome) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            outcome,
            remote: None,
        }
    }
    pub(crate) fn protocol(message: impl Into<String>) -> Self {
        Self::new("protocol", message, Outcome::Unknown)
    }
    pub(crate) fn io(error: std::io::Error) -> Self {
        Self::new("transport", error.to_string(), Outcome::Unknown)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug)]
pub struct Options {
    pub handshake_timeout: Duration,
    /// Added to the engine's requested deadline to allow its reply to arrive.
    pub reply_grace: Duration,
    pub max_in_flight: usize,
    pub event_capacity: usize,
    pub sample_capacity: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
            reply_grace: Duration::from_secs(3),
            max_in_flight: 16,
            event_capacity: 128,
            sample_capacity: 8,
        }
    }
}
impl Options {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1..=32).contains(&self.max_in_flight)
            || !(1..=1024).contains(&self.event_capacity)
            || !(1..=1024).contains(&self.sample_capacity)
            || self.handshake_timeout.as_millis() == 0
            || self.handshake_timeout > Duration::from_secs(30)
            || self.reply_grace.is_zero()
            || self.reply_grace > Duration::from_secs(30)
        {
            return Err(Error::new(
                "options",
                "Invalid client queue or deadline bounds",
                Outcome::NotSent,
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct CallOptions {
    pub scope: Option<Scope>,
    pub expected_state_revision: Option<u64>,
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Reply<T> {
    /// Total receive order, including events. This is not a target timestamp.
    pub order: u64,
    /// Last event sequence received before this reply, for snapshot reconciliation.
    pub event_sequence: u64,
    /// Received JSON frame bytes, excluding the newline; no re-encoding needed.
    pub wire_bytes: usize,
    pub session_id: Option<String>,
    pub scope: Option<Scope>,
    pub state_revision: Option<u64>,
    pub stop_id: Option<u64>,
    pub result: T,
}

#[derive(Clone, Debug)]
pub enum ConnectionState {
    Connected,
    Closed,
    Failed(Error),
}

#[derive(Clone, Debug)]
pub struct Capabilities {
    pub(crate) operations: BTreeMap<String, OperationDescription>,
    pub(crate) probes: Vec<ProbeSupport>,
}
impl Capabilities {
    pub fn operation(&self, name: &str) -> Option<&OperationDescription> {
        self.operations.get(name)
    }
    pub fn supports(&self, name: &str) -> bool {
        self.operations.contains_key(name)
    }
    /// What Toolkit can do with each kind of probe. An older one does not say it.
    pub fn probes(&self) -> &[ProbeSupport] {
        &self.probes
    }
    pub fn supports_argument(&self, name: &str, argument: &str) -> bool {
        self.operation(name)
            .and_then(|op| op.arguments.get("properties"))
            .and_then(|v| v.as_object())
            .is_some_and(|p| p.contains_key(argument))
    }
    pub fn operations(&self) -> impl Iterator<Item = &OperationDescription> {
        self.operations.values()
    }
}
