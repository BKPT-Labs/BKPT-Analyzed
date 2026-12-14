// SPDX-License-Identifier: GPL-3.0-or-later

use crate::bench_schedule::{
    Outcome, WATCH_FAILURE_LIMIT, WATCH_INTERVALS, Watch, Watches, measure_args, outcome, seconds_label, watch_key,
};
use anyhow::{Context as _, Result};
use crate::bench_engine::{Answer, BenchEngine, EngineError, Launch, Request as EngineRequest, Samples, Update};
use bkpt_debug_ui::{DebugWorkspace, PanelKind};
use bkpt_protocol::bench;
use futures::channel::oneshot;
use gpui::{App, Context, Subscription, Task, WeakEntity, prelude::*};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::Write as _,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use util::ResultExt as _;

/// Watch readings repaint the views at most this often; the graph beside
/// the panel is large, and fast watches would otherwise redraw it per reading.
const REPAINT_INTERVAL: Duration = Duration::from_millis(250);
/// How long quitting waits for the bench engine: its own cleanup bound and a little.
const ENGINE_QUIT_WAIT: Duration = Duration::from_secs(12);
const OBSERVATION_LIMIT: usize = 128;
/// How many channels at most keep chosen quantities, counted over every
/// instrument, restored or chosen this session.
pub(crate) const CHOSEN_LIMIT: usize = 128;
const READING_LIMIT: usize = 32;
/// The series Traces holds at once, as `bkpt_debug_ui` bounds them.
const TRACES_SERIES_LIMIT: usize = 32;
/// What the status says after the views closed, until a watch starts again.
const VIEWS_CLOSED: &str = "Watches stopped when Instruments and Traces were closed.";
const OPENING: &str = "Opening the workspace assembly. Retry the measurement when it is ready.";
const CANCELLING: &str = "Cancelling…";
const STOPPED_BEFORE_STARTED: &str = "The watch stopped before the bench engine started it.";

/// The read-only questions the bench asks the graph document of its project.
/// The document never reaches into the bench's session state.
pub(crate) trait BenchGraph {
    /// The document is still opening; reads that need a placement wait.
    fn opening(&self, cx: &App) -> bool;
    /// Where the channel's leads are now. It is taken when a read is
    /// admitted, so moving a lead later never relabels that reading, and
    /// described off the UI thread.
    fn placement(&self, instrument: &str, channel: &str, cx: &App) -> Option<Placement>;
    /// Changes whenever a placement taken now could differ from one taken
    /// before: the overlay, the graph or the document changed. Cheap.
    fn placement_revision(&self, cx: &App) -> u64;
    /// The name the document saved for an instrument.
    fn instrument_label(&self, instrument: &str, cx: &App) -> Option<String>;
}

/// Describes a captured placement. Blocks: it may hash the whole graph.
pub(crate) type Placement = Box<dyn FnOnce() -> Result<Value> + Send>;

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Channel {
    pub(crate) id: String,
    pub(crate) quantities: Vec<String>,
}

/// An instrument a discovery found.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Device {
    pub(crate) id: String,
    pub(crate) label: String,
    #[serde(default)]
    pub(crate) model: String,
    pub(crate) serial: String,
    pub(crate) resource: String,
    pub(crate) channels: Vec<Channel>,
}

#[derive(Deserialize)]
struct Issue {
    resource: String,
    message: String,
}

#[derive(Deserialize)]
struct Inventory {
    instruments: Vec<Device>,
    issues: Vec<Issue>,
}

/// Who asked for a watch or a reading: the engineer at the panel, or an
/// agent conversation by its id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Requester {
    Engineer,
    Agent(String),
}

impl Requester {
    fn describe(&self) -> Value {
        match self {
            Self::Engineer => json!("engineer"),
            Self::Agent(conversation) => json!({"conversation": conversation}),
        }
    }
}

/// What an instrument is doing, as the views show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InstrumentState {
    NotDiscovered,
    Identified,
    /// A held connection with a running watch, or a read in flight.
    Measuring,
    /// Its last read failed, with what it said.
    Failing(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LatestValue {
    pub(crate) value: Option<f64>,
    pub(crate) unit: String,
    pub(crate) observed_at: String,
    /// Since the instrument took it, by this computer's clock.
    pub(crate) age: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuantitySnapshot {
    pub(crate) id: String,
    pub(crate) label: String,
    /// Chosen for the channel's Start and Read.
    pub(crate) selected: bool,
    pub(crate) watched: bool,
    /// Who started its watch.
    pub(crate) started_by: Option<Requester>,
    /// Why its running watch shows no value: the provider said it has none.
    pub(crate) note: Option<String>,
    pub(crate) latest: Option<LatestValue>,
    /// The period a watch of it reaches, once measured.
    pub(crate) period: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChannelSnapshot {
    pub(crate) id: String,
    pub(crate) quantities: Vec<QuantitySnapshot>,
    /// The newest reading of any of its quantities, as one line.
    pub(crate) latest_line: Option<String>,
    /// What its last read said when it failed.
    pub(crate) failure: Option<String>,
    /// Remembered by the document, not offered by the last discovery.
    pub(crate) offline: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InstrumentSnapshot {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) model: String,
    pub(crate) manufacturer: String,
    pub(crate) serial: String,
    pub(crate) resource: String,
    pub(crate) state: InstrumentState,
    /// How many of its readings are watched.
    pub(crate) watching: usize,
    pub(crate) channels: Vec<ChannelSnapshot>,
}

/// What the views draw, read in one go. It is rebuilt on each read and is
/// small: a few instruments with a few channels each.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BenchSnapshot {
    pub(crate) instruments: Vec<InstrumentSnapshot>,
    pub(crate) status: String,
    pub(crate) watching: Option<String>,
    /// A manual or agent operation runs or waits.
    pub(crate) manual_busy: bool,
    pub(crate) interval_milliseconds: u64,
    /// Series Traces holds from this bench, key and label, oldest first.
    pub(crate) charted: Vec<(String, String)>,
}

/// The display name of a quantity id, the same on every control and line.
pub(crate) fn quantity_label(quantity: &str) -> String {
    match quantity.to_ascii_lowercase().as_str() {
        "vpp" => "Vpp".to_owned(),
        "vrms" => "Vrms".to_owned(),
        _ => capitalized(&quantity.replace('_', " ")),
    }
}

pub(crate) fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// The local offset, resolved once. `None` where the platform cannot give
/// it safely, and times are then shown in UTC.
fn local_offset() -> Option<time::UtcOffset> {
    static OFFSET: std::sync::OnceLock<Option<time::UtcOffset>> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| time::UtcOffset::current_local_offset().ok())
}

/// "04:11:23" in local time from an RFC 3339 stamp, "10:11:23 UTC" when the
/// local offset is unknown, or the stamp as it is when it does not parse.
fn clock_label(stamp: &str, offset: Option<time::UtcOffset>) -> String {
    let Ok(time) =
        time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339)
    else {
        return stamp.to_owned();
    };
    let (shown, suffix) = match offset {
        Some(offset) => (time.to_offset(offset), ""),
        None => (time.to_offset(time::UtcOffset::UTC), " UTC"),
    };
    format!(
        "{:02}:{:02}:{:02}{suffix}",
        shown.hour(),
        shown.minute(),
        shown.second()
    )
}

/// "12.5 kHz", or "no reading" when the instrument gave no value.
fn reading_value(reading: &Value) -> String {
    match (reading["value"].as_f64(), reading["unit"].as_str()) {
        (Some(value), Some(unit)) if !unit.is_empty() => format!("{value} {unit}"),
        (Some(value), _) => value.to_string(),
        _ => "no reading".to_owned(),
    }
}

/// The newest of the readings that `of_interest` accepts, from watch
/// readings or the observation history.
fn newest<'a>(
    history: &'a VecDeque<Value>,
    watched: impl IntoIterator<Item = &'a Value>,
    of_interest: impl Fn(&Value) -> bool,
) -> Option<&'a Value> {
    let recorded = history
        .iter()
        .rev()
        .map(|record| &record["reading"])
        .find(|reading| of_interest(reading));
    watched
        .into_iter()
        .filter(|reading| of_interest(reading))
        .chain(recorded)
        .max_by_key(|reading| {
            reading["observed_at"]
                .as_str()
                .and_then(unix_nanoseconds)
                .unwrap_or(i64::MIN)
        })
}

/// The newest reading of one channel this session, from watch readings or
/// the observation history, as one line.
fn latest_reading<'a>(
    history: &'a VecDeque<Value>,
    watched: impl IntoIterator<Item = &'a Value>,
    instrument: &str,
    channel: &str,
    offset: Option<time::UtcOffset>,
) -> Option<String> {
    let reading = newest(history, watched, |reading| {
        reading["instrument"] == instrument && reading["channel"] == channel
    })?;
    let mut parts = vec![reading_value(reading)];
    parts.extend(reading["quantity"].as_str().map(quantity_label));
    parts.extend(
        reading["observed_at"]
            .as_str()
            .map(|stamp| clock_label(stamp, offset)),
    );
    Some(parts.join(" · "))
}

/// The bench status after a manual read: "CH1 Frequency: 12.5 kHz · TP7 ·
/// 04:11:23".
fn measure_status(reading: &Value, placement: &Value, offset: Option<time::UtcOffset>) -> String {
    let channel = reading["channel"].as_str().unwrap_or_default();
    let quantity = quantity_label(reading["quantity"].as_str().unwrap_or_default());
    let place = match (
        placement["net_label"].as_str(),
        placement["tip_label"].as_str(),
    ) {
        (Some(net), _) => format!("net {net}"),
        (_, Some(tip)) => tip.to_owned(),
        _ => "tip not placed".to_owned(),
    };
    let mut line = format!("{channel} {quantity}: {} · {place}", reading_value(reading));
    if let Some(stamp) = reading["observed_at"].as_str() {
        line.push_str(" · ");
        line.push_str(&clock_label(stamp, offset));
    }
    line
}

/// The model in an instrument id `kind/manufacturer/model/serial`, whose
/// parts are percent-encoded.
pub(crate) fn model_from_id(id: &str) -> Option<String> {
    id_part(id, 2)
}

/// The manufacturer in an instrument id.
pub(crate) fn manufacturer_from_id(id: &str) -> Option<String> {
    id_part(id, 1)
}

fn id_part(id: &str, part: usize) -> Option<String> {
    let encoded = id.split('/').nth(part).filter(|text| !text.is_empty())?;
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(value) => {
                decoded.push(value);
                index += 3;
            }
            None => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

/// One series in Traces and its label, from the placement captured when the
/// reading was requested. A reading in another unit, or with the tip
/// somewhere else, starts its own series, so one plot never mixes scales or
/// places and a label never changes for its key.
fn series_identity(model: &str, reading: &Value, placement: &Value) -> Option<(String, String)> {
    let instrument = reading["instrument"].as_str()?;
    let channel = reading["channel"].as_str()?;
    let quantity = reading["quantity"].as_str()?;
    let unit = reading["unit"].as_str().unwrap_or_default();
    let key = format!("{}{unit}\u{1f}{}", watch_key(instrument, channel, quantity), series_place(placement));
    let mut label = format!("{model} {channel} {}", quantity_label(quantity));
    match (
        placement["tip_label"].as_str(),
        placement["net_label"].as_str(),
    ) {
        (Some(tip), _) => label.push_str(&format!(" · {tip}")),
        (_, Some(net)) => label.push_str(&format!(" · net {net}")),
        _ => {
            if let Some(point) = placement["test_point"]["label"].as_str() {
                label.push_str(&format!(" · {point}"));
            }
        }
    }
    Some((key, label))
}

/// Where a series was read, as its key ends after the unit: the tip's or
/// net's contact, else the test point, and the document. The same
/// occurrence and contact in another document is another place.
fn series_place(placement: &Value) -> String {
    let binding = &placement["binding"];
    let place = [("tip", &binding["tip"]), ("net", &binding["reported_net"])]
        .into_iter()
        .find_map(|(kind, end)| {
            Some(format!(
                "{kind}\u{1f}{}\u{1f}{}",
                end["instance"].as_str()?,
                end["contact"].as_str()?
            ))
        })
        .or_else(|| {
            placement["test_point"]["id"]
                .as_str()
                .map(|id| format!("label\u{1f}{id}"))
        })
        .unwrap_or_else(|| "not placed".to_owned());
    let document = placement["document"]["document_session"].as_str().unwrap_or_default();
    format!("{place}\u{1f}{document}")
}

/// How Traces names a series: the place measured and the quantity, such as
/// "DSHOT1 Vpp", or the channel when it is on no test point. The instrument
/// is shown apart from the title, so a long model name never crowds it out.
fn series_title(reading: &Value, placement: &Value) -> Option<String> {
    let channel = reading["channel"].as_str()?;
    let quantity = quantity_label(reading["quantity"].as_str()?);
    let place = match (placement["tip_label"].as_str(), placement["net_label"].as_str()) {
        (Some(tip), _) => tip.to_owned(),
        (_, Some(net)) => format!("net {net}"),
        _ => placement["test_point"]["label"].as_str().unwrap_or(channel).to_owned(),
    };
    Some(format!("{place} {quantity}"))
}

/// The instrument and channel a `bench measure` argument list reads.
fn measured_of(args: &[String]) -> Option<(String, String)> {
    if args.get(1).is_none_or(|verb| verb != "measure") {
        return None;
    }
    let value = |flag: &str| {
        args.windows(2)
            .find(|pair| pair.first().is_some_and(|name| name == flag))
            .and_then(|pair| pair.get(1))
            .cloned()
    };
    Some((value("--instrument")?, value("--channel")?))
}

/// A read failure that says another holder has the instrument, worded so
/// the engineer knows to look at another program or Studio window.
fn explained(message: &str) -> String {
    let lowered = message.to_ascii_lowercase();
    if ["busy", "in use", "locked", "lease"].iter().any(|word| lowered.contains(word)) {
        format!("Another program or Studio window holds this instrument: {message}")
    } else {
        message.to_owned()
    }
}

/// Why a watch stopped when Traces had no room for its series.
fn traces_full(stopped: &str) -> String {
    format!(
        "Stopped watching {stopped}: Traces holds {TRACES_SERIES_LIMIT} series. Remove one under In Traces to plot more."
    )
}

/// The watches a discovery keeps, each taking the resource its instrument
/// was found at, and those it stops. A watch is lost only when its
/// instrument was found and no longer offers the channel and quantity, and
/// `may_stop` allows it; an instrument missing from a discovery may only be
/// slow to answer, so its watches keep reading until their failures stop them.
fn surviving(watches: Vec<Watch>, devices: &[Device], may_stop: impl Fn(&Watch) -> bool) -> (Vec<Watch>, Vec<Watch>) {
    let mut kept = Vec::new();
    let mut gone = Vec::new();
    for mut watch in watches {
        let Some(device) = devices.iter().find(|device| device.id == watch.instrument) else {
            kept.push(watch);
            continue;
        };
        let offered = device.channels.iter().any(|channel| {
            channel.id == watch.channel && channel.quantities.contains(&watch.quantity)
        });
        if offered || !may_stop(&watch) {
            watch.resource = device.resource.clone();
            kept.push(watch);
        } else {
            gone.push(watch);
        }
    }
    (kept, gone)
}
/// Nanoseconds since the Unix epoch of an RFC 3339 time stamp with offset.
fn unix_nanoseconds(stamp: &str) -> Option<i64> {
    let time =
        time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339).ok()?;
    i64::try_from(time.unix_timestamp_nanos()).ok()
}

/// Why a stamp could not be placed on the Traces clock.
fn stamp_problem(stamp: &str) -> &'static str {
    if time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339).is_ok() {
        "is outside the supported range"
    } else {
        "is not an RFC 3339 time stamp"
    }
}

fn latest_value(reading: &Value, now_unix_ns: i64) -> LatestValue {
    let observed_at = reading["observed_at"].as_str().unwrap_or_default();
    LatestValue {
        value: reading["value"].as_f64(),
        unit: reading["unit"].as_str().unwrap_or_default().to_owned(),
        observed_at: observed_at.to_owned(),
        age: unix_nanoseconds(observed_at)
            .and_then(|taken| u64::try_from(now_unix_ns.checked_sub(taken)?).ok())
            .map(Duration::from_nanos),
    }
}

/// The bench's data, apart from the tasks that drive it.
#[derive(Default)]
pub(crate) struct State {
    devices: Vec<Device>,
    status: String,
    /// Manual and agent observations, newest last.
    pub(crate) history: VecDeque<Value>,
    /// The watches wanted and their interval.
    watches: Watches,
    /// Series Traces accepted this session, key and label, oldest first.
    /// It follows what Traces holds: added when a sample is accepted and
    /// taken out when the series is removed.
    charted: Vec<(String, String)>,
    /// The newest watch reading per watch key. Kept apart from `history` so
    /// repeated reads never push observations out of what the agent reads.
    watch_readings: HashMap<String, Value>,
    /// What the last failed read of a channel said, until one succeeds,
    /// by instrument and channel.
    failures: HashMap<(String, String), String>,
    /// The quantities chosen for each channel, by instrument and channel.
    selected: HashMap<(String, String), Vec<String>>,
    /// The quantities chosen in an earlier session, by instrument and
    /// channel. Only those the channel still offers count.
    restored: HashMap<(String, String), Vec<String>>,
    /// Who started each watch, by watch key.
    requesters: HashMap<String, Requester>,
    /// What the provider said when a watch's last read had no value.
    notes: HashMap<String, String>,
    /// The engine is ready: a watch shown is one it schedules.
    engine: bool,
    /// Resources a manual read through the engine is reading now.
    engine_reading: HashSet<String>,
    /// A manual read through the engine is under way.
    engine_busy: bool,
    /// Watch reads this session and how many failed.
    watch_reads: u64,
    watch_failures: u64,
}

impl State {
    pub(crate) fn devices(&self) -> &[Device] {
        &self.devices
    }

    pub(crate) fn observation_page(&self, offset: usize, limit: usize) -> Result<Value> {
        let rows = self
            .history
            .iter()
            .rev()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect();
        crate::system_graph::query::page(
            json!({"scope": "workspace_bench", "history": "current_session"}),
            rows,
            self.history.len(),
            offset,
        )
    }

    pub(crate) fn remember_observation(&mut self, record: Value) {
        if self.history.len() == OBSERVATION_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back(record);
    }

    /// Keeps the newest reading of a watch. A key already held is replaced;
    /// a new one is refused when the map is full of readings still watched.
    fn remember_watch_reading(&mut self, key: String, reading: Value) {
        if !self.watch_readings.contains_key(&key) && self.watch_readings.len() >= READING_LIMIT {
            let watched: HashSet<String> =
                self.watches.watches().iter().map(Watch::key).collect();
            self.watch_readings.retain(|kept, _| watched.contains(kept));
            if self.watch_readings.len() >= READING_LIMIT {
                return;
            }
        }
        self.watch_readings.insert(key, reading);
    }

    /// Stops every watch the filter picks, and returns them.
    fn stop_where(&mut self, picks: impl Fn(&Watch) -> bool) -> Vec<Watch> {
        let keys: Vec<String> = self
            .watches
            .watches()
            .iter()
            .filter(|watch| picks(watch))
            .map(Watch::key)
            .collect();
        keys.iter()
            .filter_map(|key| self.watches.stop_watch(key))
            .collect()
    }

    fn failed(&mut self, instrument: &str, channel: &str, message: String) {
        let message = explained(&message);
        let key = (instrument.to_owned(), channel.to_owned());
        if self.failures.contains_key(&key) || self.failures.len() < READING_LIMIT {
            self.failures.insert(key, message);
        }
    }

    fn note(&mut self, key: &str, message: String) {
        let message = explained(&message);
        if self.notes.contains_key(key) || self.notes.len() < READING_LIMIT {
            self.notes.insert(key.to_owned(), message);
        }
    }

    /// Drops who started a watch and what it last said once it stopped.
    fn forget_stopped(&mut self) {
        let watched: HashSet<String> = self.watches.watches().iter().map(Watch::key).collect();
        self.requesters.retain(|key, _| watched.contains(key));
        self.notes.retain(|key, _| watched.contains(key));
    }

    /// The resource to read `quantity` of `channel` at, when discovery
    /// offers it. Every read and watch is admitted by this one check.
    pub(crate) fn offered(&self, instrument: &str, channel: &str, quantity: &str) -> Result<String, String> {
        self.devices
            .iter()
            .find(|device| device.id == instrument)
            .filter(|device| {
                device.channels.iter().any(|candidate| {
                    candidate.id == channel && candidate.quantities.iter().any(|offered| offered == quantity)
                })
            })
            .map(|device| device.resource.clone())
            .ok_or_else(|| format!("{instrument} {channel} does not offer {quantity}. Run discover and use what it reports."))
    }

    /// How many watches, of anyone and under any instrument id, read `resource`.
    fn watches_at(&self, resource: &str) -> usize {
        self.watches.watches().iter().filter(|watch| watch.resource == resource).count()
    }

    /// Starts a watch for `requester`. A watch already running keeps the
    /// agent that started it, but the engineer starting it takes it over.
    fn watch_as(&mut self, instrument: &str, channel: &str, quantity: &str, requester: Requester) -> Result<(), String> {
        let resource = self.offered(instrument, channel, quantity)?;
        let key = watch_key(instrument, channel, quantity);
        let new = !self.watches.is_watched(&key);
        self.watches.start_watch(instrument, &resource, channel, quantity)?;
        if self.status == VIEWS_CLOSED {
            self.status.clear();
        }
        if new || requester == Requester::Engineer {
            self.requesters.insert(key, requester);
        }
        Ok(())
    }
    /// Whether `requester` may stop the watch under `key`: the engineer may
    /// stop any, an agent only the watches it started.
    fn may_stop(&self, key: &str, requester: &Requester) -> Result<(), String> {
        match (requester, self.requesters.get(key)) {
            (Requester::Engineer, _) => Ok(()),
            (Requester::Agent(asking), Some(Requester::Agent(owner))) if asking == owner => Ok(()),
            (Requester::Agent(_), Some(Requester::Engineer)) => Err(
                "The engineer started this watch. Ask the engineer to stop it in the Instruments panel.".into(),
            ),
            (Requester::Agent(_), Some(Requester::Agent(_))) => Err(
                "Another conversation started this watch. Ask the engineer to stop it in the Instruments panel.".into(),
            ),
            (Requester::Agent(_), None) => Err("That reading is not being watched.".into()),
        }
    }

    /// Stops the conversation's watches on one instrument. Returns how many
    /// stopped and how many others started stay.
    fn release_for(&mut self, conversation: &str, instrument: &str) -> (usize, usize) {
        let on_instrument: Vec<String> = self
            .watches
            .watches()
            .iter()
            .filter(|watch| watch.instrument == instrument)
            .map(Watch::key)
            .collect();
        let asking = Requester::Agent(conversation.to_owned());
        let (mine, others): (Vec<String>, Vec<String>) = on_instrument
            .into_iter()
            .partition(|key| self.requesters.get(key) == Some(&asking));
        for key in &mine {
            self.watches.stop_watch(key);
        }
        (mine.len(), others.len())
    }

    /// The watch keys a conversation started.
    fn started_by(&self, conversation: &str) -> Vec<String> {
        self.requesters
            .iter()
            .filter(|(_, requester)| matches!(requester, Requester::Agent(owner) if owner == conversation))
            .map(|(key, _)| key.clone())
            .collect()
    }

    fn succeeded(&mut self, instrument: &str, channel: &str) {
        self.failures
            .remove(&(instrument.to_owned(), channel.to_owned()));
    }

    /// The quantities chosen for a channel: the first one it offers until
    /// the engineer chooses.
    pub(crate) fn selected_quantities(&self, instrument: &str, channel: &str) -> Vec<String> {
        let key = (instrument.to_owned(), channel.to_owned());
        if let Some(chosen) = self.selected.get(&key) {
            return chosen.clone();
        }
        let offered = self
            .devices
            .iter()
            .find(|device| device.id == instrument)
            .and_then(|device| device.channels.iter().find(|candidate| candidate.id == channel));
        if let (Some(offered), Some(restored)) = (offered, self.restored.get(&key)) {
            let still: Vec<String> = restored
                .iter()
                .filter(|quantity| offered.quantities.contains(quantity))
                .cloned()
                .collect();
            // A channel saved with nothing chosen stays with nothing chosen.
            if !still.is_empty() || restored.is_empty() {
                return still;
            }
        }
        offered
            .and_then(|channel| channel.quantities.first().cloned())
            .into_iter()
            .collect()
    }

    /// The quantities chosen per instrument and channel, as saved between
    /// sessions: this session's choices over the restored ones.
    fn chosen(&self) -> BTreeMap<String, BTreeMap<String, Vec<String>>> {
        let mut chosen: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
        for ((instrument, channel), quantities) in self.restored.iter().chain(self.selected.iter()) {
            chosen
                .entry(instrument.clone())
                .or_default()
                .insert(channel.clone(), quantities.clone());
        }
        chosen
    }

    /// Whether a channel may keep chosen quantities: it has some already, or
    /// the total is under the limit.
    fn may_choose(&self, key: &(String, String)) -> bool {
        if self.selected.contains_key(key) || self.restored.contains_key(key) {
            return true;
        }
        let restored_only = self.restored.keys().filter(|kept| !self.selected.contains_key(*kept)).count();
        self.selected.len() + restored_only < CHOSEN_LIMIT
    }

    fn instrument_state(&self, instrument: &str) -> InstrumentState {
        let Some(device) = self.devices.iter().find(|device| device.id == instrument) else {
            return InstrumentState::NotDiscovered;
        };
        if let Some(message) = self
            .failures
            .iter()
            .find(|((failed, _), _)| failed == instrument)
            .map(|(_, message)| message)
        {
            return InstrumentState::Failing(message.clone());
        }
        let watched = self
            .watches
            .watches()
            .iter()
            .any(|watch| watch.instrument == instrument);
        if self.engine_reading.contains(&device.resource) || (watched && self.engine) {
            InstrumentState::Measuring
        } else {
            InstrumentState::Identified
        }
    }

    fn snapshot(&self) -> BenchSnapshot {
        let now_unix_ns = i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos())
            .unwrap_or(i64::MAX);
        let offset = local_offset();
        let instruments = self
            .devices
            .iter()
            .map(|device| InstrumentSnapshot {
                id: device.id.clone(),
                label: device.label.clone(),
                model: device.model.clone(),
                manufacturer: manufacturer_from_id(&device.id).unwrap_or_default(),
                serial: device.serial.clone(),
                resource: device.resource.clone(),
                state: self.instrument_state(&device.id),
                watching: self
                    .watches
                    .watches()
                    .iter()
                    .filter(|watch| watch.instrument == device.id)
                    .count(),
                channels: device
                    .channels
                    .iter()
                    .map(|channel| {
                        let selected = self.selected_quantities(&device.id, &channel.id);
                        ChannelSnapshot {
                        id: channel.id.clone(),
                        failure: self
                            .failures
                            .get(&(device.id.clone(), channel.id.clone()))
                            .cloned(),
                        quantities: channel
                            .quantities
                            .iter()
                            .map(|quantity| {
                                let key = watch_key(&device.id, &channel.id, quantity);
                                let latest = newest(
                                    &self.history,
                                    self.watch_readings.get(&key),
                                    |reading| {
                                        reading["instrument"] == device.id.as_str()
                                            && reading["channel"] == channel.id.as_str()
                                            && reading["quantity"] == quantity.as_str()
                                    },
                                );
                                QuantitySnapshot {
                                    id: quantity.clone(),
                                    label: quantity_label(quantity),
                                    selected: selected.contains(quantity),
                                    watched: self.watches.is_watched(&key),
                                    started_by: self.requesters.get(&key).cloned(),
                                    note: self.notes.get(&key).cloned(),
                                    latest: latest.map(|reading| latest_value(reading, now_unix_ns)),
                                    period: self.watches.period(&key),
                                }
                            })
                            .collect(),
                        latest_line: latest_reading(
                            &self.history,
                            self.watch_readings.values(),
                            &device.id,
                            &channel.id,
                            offset,
                        ),
                        offline: false,
                        }
                    })
                    .collect(),
            })
            .collect();
        BenchSnapshot {
            instruments,
            status: self.status.clone(),
            watching: self.watches.watching_line(),
            manual_busy: self.engine_busy,
            interval_milliseconds: self.watches.interval_milliseconds(),
            charted: self.charted.clone(),
        }
    }
}

enum Reply {
    Discover(Inventory, Value),
    /// `warning` says the observation could not be saved.
    Measure {
        warning: Option<String>,
        record: Value,
    },
}

fn journal(directory: &Path, record: &Value) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(&serde_json::to_vec(record)?)?;
    file.as_file().sync_all()?;
    let id = record["id"].as_str().context("Missing observation ID")?;
    file.persist_noclobber(directory.join(format!("{id}.json")))?;
    Ok(())
}

fn reply(
    value: Value,
    discover: bool,
    placement: Value,
    requester: Value,
    observations: &Path,
) -> Result<Reply> {
    anyhow::ensure!(
        value["schema"] == "bkpt.bench/1",
        "Unsupported bench provider"
    );
    if discover {
        return Ok(Reply::Discover(
            serde_json::from_value(value.clone())?,
            value,
        ));
    }
    value["instrument"]
        .as_str()
        .context("Measurement has no instrument ID")?;
    value["observed_at"]
        .as_str()
        .context("Measurement has no timestamp")?;
    if value["value"].as_f64().is_some() {
        value["unit"].as_str().context("Measurement has no unit")?;
    }
    value["channel"].as_str().context("Missing channel")?;
    value["quantity"].as_str().context("Missing quantity")?;
    let mut record = json!({"schema":"bkpt.bench-observation/1","id":uuid::Uuid::new_v4().to_string(),"reading":value,"placement_at_request":placement});
    if !requester.is_null() {
        record["requester"] = requester;
    }
    record["journal_status"] = json!("saved");
    let directory = observations;
    let mut warning = None;
    if let Err(e) = journal(directory, &record) {
        record["journal_status"] = json!("memory_only");
        record["journal_error"] = json!(format!("{e:#}"));
        warning = Some(format!(
            " (Could not save in {}: {e})",
            directory.display()
        ));
    };
    Ok(Reply::Measure { warning, record })
}

/// The bench of one project, alive whether or not any view shows it.
pub(crate) struct BenchRuntime {
    state: State,
    /// Where placements and saved instrument names come from, once the
    /// project's graph document exists. It is read synchronously, so the
    /// graph view calls into the bench only from outside its own update.
    graph: Option<Box<dyn BenchGraph>>,
    /// The workspaces of the project's windows, where readings are charted
    /// and views revealed. Each window adds its own; a closed one is skipped.
    /// They render the bench views, so they are only ever updated deferred.
    debuggers: Debuggers,
    /// A coalesced repaint for watch readings is due.
    repaint: Option<Task<()>>,
    /// Ends the engine in order when the application quits.
    _quit: Subscription,
    /// The rest of a channel's Read, one reading at a time, each with where
    /// its lead was when Read was pressed.
    queued_reads: VecDeque<QueuedRead>,
    /// Where manual readings are journaled.
    observations: std::path::PathBuf,
    /// The project folder the engine's Toolkit is chosen for.
    root: Option<std::path::PathBuf>,
    backend: Backend,
    engine: Option<BenchEngine>,
    /// The engine is not running: it ended and waits to restart or for the engineer.
    engine_down: bool,
    /// The restarts gave up: the next action asks for one.
    given_up: bool,
    /// Counts engine starts and stops, so an answer from an earlier engine
    /// changes nothing.
    engine_generation: u64,
    epoch: Option<String>,
    /// The engine's own watches, by watch key: what it actually schedules.
    engine_watches: HashMap<String, EngineWatch>,
    /// Watch keys whose start is on its way, and engine watch ids being stopped.
    starting: HashSet<String>,
    stopping: HashSet<String>,
    /// Failed starts per watch key, for the backoff before the next try.
    start_attempts: HashMap<String, u32>,
    /// Retries a start or a stop the engine could not take yet.
    retry: Option<Task<()>>,
    /// A full release after the last view closed; no watch starts before it.
    releasing_all: bool,
    /// Placement snapshots by the tag sent with each engine read and watch.
    tags: Tags,
    /// Tags of manual reads still on their way, so none is forgotten early.
    reading_tags: HashMap<String, usize>,
    /// The graph revision each engine watch's tag was taken at, by watch key.
    /// Per watch, not per channel: one quantity's update can succeed while
    /// another's on the same channel is still to be retried.
    tagged_at: HashMap<String, u64>,
    /// Manual reads the engine runs, by what cancels them.
    engine_manual: Vec<Arc<AtomicBool>>,
    /// Manual reads not sent to the engine yet, by what cancels them and
    /// the resource they read. A release cancels those of its resource.
    unsent: Vec<(Arc<AtomicBool>, String)>,
    /// Agent watch starts waiting for the engine to take or refuse them,
    /// by watch key.
    watch_waiters: HashMap<String, Vec<oneshot::Sender<Result<(), String>>>>,
    /// Watches, by key, an agent asked a chart type for before their first
    /// series. The waiting type is dropped once the watch is no longer wanted.
    chart_waits: HashSet<String>,
    /// The last engine said this Toolkit has no instrument support.
    unavailable: bool,
    /// Requests waiting for the backend to be decided, each with where its
    /// lead was when it was asked.
    deferred: Vec<Pending>,
    /// The newest watch sample taken, per epoch, to count duplicates.
    last_sample: Option<(String, u64)>,
    duplicate_samples: u64,
    lost_samples: u64,
    /// The engine's last `bench.status`, as the agent status reports it.
    engine_status: Option<Value>,
    _engine_updates: Option<Task<()>>,
    period_poll: Option<Task<()>>,
    _graph_changes: Option<Subscription>,
    /// Counts changes to the interval and the chosen quantities, so the
    /// Instruments preferences save only when they changed.
    preferences_generation: u64,
}

/// The workspaces of the windows on one project.
pub(crate) type Debuggers = std::rc::Rc<std::cell::RefCell<Vec<WeakEntity<DebugWorkspace>>>>;

/// One reading of a channel's Read still to take.
struct QueuedRead {
    instrument: String,
    channel: String,
    quantity: String,
    placement: Option<Placement>,
}

/// A request admitted while the backend was still being decided.
struct Pending {
    args: Vec<String>,
    discover: bool,
    cancelled: Arc<AtomicBool>,
    sender: Option<oneshot::Sender<Result<Value, String>>>,
    requester: Requester,
    placement: Option<Placement>,
}

impl Pending {
    fn refuse(self, message: &str) {
        if let Some(sender) = self.sender {
            sender.send(Err(message.to_owned())).ok();
        }
    }
}

/// Where the bench engine is: not started (the next action starts it),
/// starting, or ready with the `bench.*` family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Undecided,
    Starting,
    Engine,
}

/// One watch as the engine schedules it.
#[derive(Clone, Debug)]
struct EngineWatch {
    watch_id: String,
    resource: String,
    interval_ms: u64,
    placement_tag: Option<String>,
    requester: Option<bench::Requester>,
    failed: bool,
}

impl From<&bench::Watch> for EngineWatch {
    fn from(watch: &bench::Watch) -> Self {
        Self {
            watch_id: watch.watch_id.clone(),
            resource: watch.resource.clone(),
            interval_ms: watch.interval_ms,
            placement_tag: watch.placement_tag.clone(),
            requester: watch.requester.clone(),
            failed: watch.state == bench::WatchState::Failed,
        }
    }
}

/// The placement snapshot taken when a read or watch was admitted, by the
/// tag the engine echoes on every sample of it. The same snapshot keeps its
/// tag, so only a lead that moved gives a watch a new one. A tag a running
/// watch or a read on its way uses is never forgotten.
#[derive(Default)]
struct Tags {
    next: u64,
    kept: VecDeque<(String, Value)>,
}

/// Tags no watch or read uses any more that are still kept.
const RETIRED_TAGS: usize = 256;

impl Tags {
    fn tag_for(&mut self, placement: Value, in_use: &HashSet<String>) -> String {
        if let Some(index) = self.kept.iter().position(|(_, kept)| *kept == placement) {
            // Used again: it is the newest now.
            if let Some(entry) = self.kept.remove(index) {
                let tag = entry.0.clone();
                self.kept.push_back(entry);
                return tag;
            }
        }
        self.next += 1;
        let tag = format!("p{}", self.next);
        self.kept.push_back((tag.clone(), placement));
        let mut retired = self.kept.iter().filter(|(tag, _)| !in_use.contains(tag)).count();
        while retired > RETIRED_TAGS {
            let Some(index) = self.kept.iter().position(|(kept, _)| !in_use.contains(kept) && *kept != tag) else {
                break;
            };
            self.kept.remove(index);
            retired -= 1;
        }
        tag
    }

    fn placement(&self, tag: Option<&str>) -> Value {
        tag.and_then(|tag| self.kept.iter().find(|(kept, _)| kept == tag))
            .map(|(_, placement)| placement.clone())
            .unwrap_or(Value::Null)
    }
}

/// The engine's `requester` for who asked.
fn engine_requester(requester: &Requester) -> bench::Requester {
    match requester {
        Requester::Engineer => bench::Requester { kind: bench::RequesterKind::Human, id: "engineer".into() },
        Requester::Agent(conversation) => bench::Requester {
            kind: bench::RequesterKind::Agent,
            id: conversation.chars().take(128).collect(),
        },
    }
}

/// A reading in the provider's `bkpt.bench/1` shape, as the journal, the
/// views and Traces read it: the provider's own packet when the engine kept
/// it, with the engine's typed fields.
fn reading_of(sample: &bench::Sample) -> Value {
    let mut reading = sample.provider.clone().filter(Value::is_object).unwrap_or_else(|| json!({}));
    reading["schema"] = json!("bkpt.bench/1");
    reading["instrument"] = json!(sample.instrument);
    reading["resource"] = json!(sample.resource);
    reading["channel"] = json!(sample.channel);
    reading["quantity"] = json!(sample.quantity);
    reading["status"] = json!(match sample.status {
        bench::SampleStatus::Measured => "measured",
        bench::SampleStatus::Unavailable => "unavailable",
        bench::SampleStatus::Failed => "failed",
    });
    reading["value"] = json!(sample.value);
    for (field, value) in [
        ("unit", &sample.unit),
        ("observed_at", &sample.observed_at),
        ("time_basis", &sample.time_basis),
        ("acquisition_state", &sample.acquisition_state),
    ] {
        if let Some(value) = value {
            reading[field] = json!(value);
        }
    }
    if let Some(error) = &sample.error {
        reading["message"] = json!(error.message);
    }
    reading["sample_id"] = json!(sample.sample_id);
    reading
}

/// An engine answer to a manual read as a reply, with the journal written.
/// Blocks: run it in the background.
fn engine_reply(
    answer: Answer,
    discover: bool,
    placement: Value,
    requester: Value,
    observations: &Path,
    cancelled: &AtomicBool,
) -> Result<Reply> {
    let mut value = answer.map_err(|error| anyhow::Error::msg(error.message))?;
    anyhow::ensure!(
        !cancelled.load(std::sync::atomic::Ordering::Relaxed),
        "The bench request was cancelled"
    );
    if discover {
        value["schema"] = json!("bkpt.bench/1");
        return reply(value, true, Value::Null, Value::Null, observations);
    }
    let sample: bench::Sample = serde_json::from_value(value["reading"].take())?;
    reply(reading_of(&sample), false, placement, requester, observations)
}

/// The answer of an engine that went away before it replied.
fn engine_gone() -> EngineError {
    EngineError::new("closed", "The bench engine has shut down")
}

/// The value of `--flag` in a `bench measure` argument list.
fn flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair.first().is_some_and(|flag| flag == name))
        .and_then(|pair| pair.get(1))
        .cloned()
}

/// Describes a captured placement off the UI thread; none when nothing was
/// captured or it could not be described.
async fn described(placement: Option<Placement>, cx: &mut gpui::AsyncApp) -> Value {
    let Some(placement) = placement else {
        return Value::Null;
    };
    match cx.background_spawn(async move { placement() }).await {
        Ok(value) => value,
        Err(error) => {
            log::warn!("Could not describe a bench placement: {error:#}");
            Value::Null
        }
    }
}

/// How long a start or a stop the engine could not take waits before the
/// next try: doubling from one second, at most thirty.
fn retry_delay(attempts: u32) -> Duration {
    Duration::from_secs(1u64 << attempts.min(5)).min(Duration::from_secs(30))
}

impl BenchRuntime {
    pub(crate) fn new(debuggers: Debuggers, cx: &mut Context<Self>) -> Self {
        Self {
            state: State::default(),
            graph: None,
            debuggers,
            repaint: None,
            _quit: cx.on_app_quit(|bench, cx| bench.quit(cx)),
            queued_reads: VecDeque::new(),
            observations: paths::data_dir().join("bench/observations"),
            root: None,
            backend: Backend::Undecided,
            engine: None,
            engine_down: false,
            given_up: false,
            engine_generation: 0,
            epoch: None,
            engine_watches: HashMap::new(),
            starting: HashSet::new(),
            stopping: HashSet::new(),
            start_attempts: HashMap::new(),
            retry: None,
            releasing_all: false,
            tags: Tags::default(),
            reading_tags: HashMap::new(),
            tagged_at: HashMap::new(),
            engine_manual: Vec::new(),
            unsent: Vec::new(),
            watch_waiters: HashMap::new(),
            chart_waits: HashSet::new(),
            unavailable: false,
            deferred: Vec::new(),
            last_sample: None,
            duplicate_samples: 0,
            lost_samples: 0,
            engine_status: None,
            _engine_updates: None,
            period_poll: None,
            _graph_changes: None,
            preferences_generation: 0,
        }
    }

    pub(crate) fn attach_graph(&mut self, graph: Box<dyn BenchGraph>) {
        self.graph = Some(graph);
    }

    /// The project folder whose Toolkit the bench engine uses: the one the
    /// debugger selected. A running engine moves to it once it is idle.
    pub(crate) fn set_root(&mut self, root: Option<std::path::PathBuf>) {
        if self.root == root {
            return;
        }
        self.root = root.clone();
        if let Some(engine) = &self.engine {
            engine.set_root(root);
        }
    }

    /// Moves the engine's watches onto a lead's new place when the graph
    /// document changes. Hover and pan notify too; they change no revision.
    pub(crate) fn observe_graph<T: 'static>(&mut self, graph: &gpui::Entity<T>, cx: &mut Context<Self>) {
        self._graph_changes = Some(cx.observe(graph, |bench, _, cx| {
            if bench.backend != Backend::Engine || bench.state.watches.watches().is_empty() {
                return;
            }
            let revision = bench.placement_revision(cx);
            if bench.tagged_at.values().any(|tagged| *tagged != revision) {
                bench.reconcile(cx);
            }
        }));
    }

    fn placement_revision(&self, cx: &App) -> u64 {
        self.graph.as_ref().map_or(0, |graph| graph.placement_revision(cx))
    }

    /// The tags a running engine watch or a read on its way uses.
    fn tags_in_use(&self) -> HashSet<String> {
        self.engine_watches
            .values()
            .filter_map(|held| held.placement_tag.clone())
            .chain(self.reading_tags.keys().cloned())
            .collect()
    }

    /// The window that shows the bench views, else any open window of the
    /// project. A closed window is forgotten.
    fn presenter(&self, cx: &App) -> Option<gpui::Entity<DebugWorkspace>> {
        let mut debuggers = self.debuggers.borrow_mut();
        debuggers.retain(|debugger| debugger.upgrade().is_some());
        let live: Vec<gpui::Entity<DebugWorkspace>> = debuggers.iter().filter_map(WeakEntity::upgrade).collect();
        live.iter()
            .find(|debugger| debugger.read(cx).bench_views_shown())
            .or_else(|| live.first())
            .cloned()
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    pub(crate) fn snapshot(&self) -> BenchSnapshot {
        let mut snapshot = self.state.snapshot();
        // A request waiting for the engine to start is manual work too.
        snapshot.manual_busy |= !self.deferred.is_empty();
        snapshot
    }

    /// The agent's name for where the bench engine is.
    fn backend_name(&self) -> &'static str {
        match self.backend {
            Backend::Undecided if self.unavailable => "unavailable",
            Backend::Undecided => "idle",
            Backend::Starting => "starting",
            Backend::Engine => "engine",
        }
    }

    /// The interval and the quantities chosen per instrument and channel.
    pub(crate) fn preferences(&self) -> (u64, BTreeMap<String, BTreeMap<String, Vec<String>>>) {
        (self.state.watches.interval_milliseconds(), self.state.chosen())
    }

    /// Changes whenever the interval or a chosen quantity does.
    pub(crate) fn preferences_generation(&self) -> u64 {
        self.preferences_generation
    }

    /// Takes back the interval and the chosen quantities of an earlier
    /// session. An interval that is not one of the choices is ignored.
    pub(crate) fn restore_preferences(
        &mut self,
        interval_milliseconds: u64,
        chosen: &BTreeMap<String, BTreeMap<String, Vec<String>>>,
        cx: &mut Context<Self>,
    ) {
        if WATCH_INTERVALS.contains(&interval_milliseconds) {
            self.state.watches.set_interval(interval_milliseconds);
        }
        self.state.restored = chosen
            .iter()
            .flat_map(|(instrument, channels)| {
                channels
                    .iter()
                    .map(move |(channel, quantities)| ((instrument.clone(), channel.clone()), quantities.clone()))
            })
            .take(CHOSEN_LIMIT)
            .collect();
        self.pump(cx);
        cx.notify();
    }

    pub(crate) fn charted(&self) -> &[(String, String)] {
        &self.state.charted
    }

    fn opening(&self, cx: &App) -> bool {
        self.graph.as_ref().is_some_and(|graph| graph.opening(cx))
    }

    fn resource(&self, instrument: &str) -> Option<String> {
        self.state
            .devices
            .iter()
            .find(|device| device.id == instrument)
            .map(|device| device.resource.clone())
    }

    /// Finds the instruments connected to this computer.
    pub(crate) fn discover(&mut self, cx: &mut Context<Self>) {
        // One discovery waits for the engine however often it is asked.
        if self.deferred.iter().any(|pending| pending.discover) {
            return;
        }
        self.run_manual(vec!["bench".into(), "discover".into()], true, cx)
    }

    /// Takes one manual reading, as the Read buttons do, of where the lead
    /// is now.
    #[cfg(all(test, feature = "automation"))]
    pub(crate) fn read_once(
        &mut self,
        instrument: &str,
        channel: &str,
        quantity: &str,
        cx: &mut Context<Self>,
    ) {
        let placement = self.graph.as_ref().and_then(|graph| graph.placement(instrument, channel, cx));
        self.read_placed(instrument, channel, quantity, placement, cx)
    }

    /// Takes one manual reading recorded at `placement`, captured when it was asked.
    fn read_placed(
        &mut self,
        instrument: &str,
        channel: &str,
        quantity: &str,
        placement: Option<Placement>,
        cx: &mut Context<Self>,
    ) {
        let Some(resource) = self.resource(instrument) else {
            self.state.status = "Discover the instrument before reading it.".into();
            cx.notify();
            return;
        };
        if self.opening(cx) {
            self.state.status = OPENING.into();
            cx.notify();
            return;
        }
        let args = measure_args(instrument, &resource, channel, quantity);
        if let Err(message) =
            self.submit_admitted(args, false, Arc::default(), None, Requester::Engineer, placement, cx)
        {
            self.state.status = message;
            cx.notify()
        }
    }

    /// The next reading of a channel's Read, once the one before finished.
    fn next_queued_read(&mut self, cx: &mut Context<Self>) {
        if let Some(read) = self.queued_reads.pop_front() {
            self.read_placed(&read.instrument, &read.channel, &read.quantity, read.placement, cx);
        }
    }

    fn run_manual(&mut self, args: Vec<String>, discover: bool, cx: &mut Context<Self>) {
        if let Err(message) = self.submit(args, discover, Arc::default(), None, Requester::Engineer, cx) {
            self.state.status = message;
            cx.notify()
        }
    }

    /// Admits a request now: the placement it records is the one of this moment.
    fn submit(
        &mut self,
        args: Vec<String>,
        discover: bool,
        cancelled: Arc<AtomicBool>,
        sender: Option<oneshot::Sender<Result<Value, String>>>,
        requester: Requester,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !discover && self.opening(cx) {
            return Err(OPENING.into());
        }
        let placement = measured_of(&args).and_then(|(instrument, channel)| {
            self.graph.as_ref()?.placement(&instrument, &channel, cx)
        });
        self.submit_admitted(args, discover, cancelled, sender, requester, placement, cx)
    }

    /// Runs `bench discover` or `bench measure` for an agent, the same
    /// serial-pinned read as the panel, and answers with the packet.
    pub(crate) fn agent_request(
        &mut self,
        conversation: &str,
        args: Vec<String>,
        cancelled: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<String, String>>, String> {
        let discover = matches!(args.as_slice(),[group,verb] if group=="bench" && verb=="discover");
        let (send, receive) = oneshot::channel();
        let requester = Requester::Agent(conversation.to_owned());
        self.submit(args, discover, cancelled, Some(send), requester, cx)?;
        Ok(cx.background_spawn(async move {
            let packet = receive
                .await
                .map_err(|_| "The bench workspace closed".to_owned())??;
            Ok(packet.to_string())
        }))
    }

    /// Starts a watch an agent conversation asked for.
    pub(crate) fn agent_watch_start(
        &mut self,
        conversation: &str,
        instrument: &str,
        channel: &str,
        quantity: &str,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        // A watch's first sample needs the placement the document holds.
        if self.opening(cx) {
            return Err(OPENING.into());
        }
        let asking = Requester::Agent(conversation.to_owned());
        self.state.watch_as(instrument, channel, quantity, asking.clone())?;
        // Who really owns it: an existing watch keeps its owner.
        let started_by = match self.state.requesters.get(&watch_key(instrument, channel, quantity)) {
            Some(owner) if *owner == asking => "this conversation",
            Some(Requester::Engineer) => "engineer",
            Some(Requester::Agent(_)) => "another conversation",
            None => "nobody",
        };
        self.show_when_hidden(cx);
        // Traces is brought forward once the engine took the watch.
        self.show_agent_update("bench watch", None, cx);
        self.pump(cx);
        cx.notify();
        Ok(json!({
            "watching": {"instrument": instrument, "channel": channel, "quantity": quantity},
            "started_by": started_by,
            "interval_ms": self.state.watches.interval_milliseconds(),
        }))
    }

    /// Answers once the engine took the watch under `key`, or refused it,
    /// or it stopped before the engine took it.
    pub(crate) fn watch_accepted(&mut self, key: &str, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if !self.state.watches.is_watched(key) {
            return Task::ready(Err(STOPPED_BEFORE_STARTED.into()));
        }
        let held = self.engine_watches.get(key).is_some_and(|held| !held.failed);
        if self.backend == Backend::Engine && held && !self.starting.contains(key) {
            return Task::ready(Ok(()));
        }
        let (send, receive) = oneshot::channel();
        self.watch_waiters.entry(key.to_owned()).or_default().push(send);
        cx.background_spawn(async move {
            receive
                .await
                .map_err(|_| "The bench workspace closed".to_owned())?
        })
    }

    /// Brings Traces forward under Follow agent for an agent's watch the
    /// engine took.
    pub(crate) fn reveal_agent_watch(&self, cx: &mut Context<Self>) {
        self.with_debugger(
            cx,
            |debugger, cx| {
                debugger.agent_updated_views(&[], "bench watch", Some(PanelKind::Traces), cx);
                Ok(())
            },
            |_, result, _| {
                if let Err(message) = result {
                    log::debug!("{message}");
                }
            },
        );
    }

    /// Answers the agents waiting for the watch under `key`.
    fn settle_watch(&mut self, key: &str, result: Result<(), String>) {
        for waiter in self.watch_waiters.remove(key).unwrap_or_default() {
            waiter.send(result.clone()).ok();
        }
    }

    /// Stops a watch the asking conversation started itself.
    pub(crate) fn agent_watch_stop(
        &mut self,
        conversation: &str,
        instrument: &str,
        channel: &str,
        quantity: &str,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let key = watch_key(instrument, channel, quantity);
        self.state
            .may_stop(&key, &Requester::Agent(conversation.to_owned()))?;
        self.state.watches.stop_watch(&key);
        self.show_agent_update("bench watch stop", None, cx);
        self.pump(cx);
        cx.notify();
        Ok(json!({"stopped": {"instrument": instrument, "channel": channel, "quantity": quantity}}))
    }

    /// Draws the Traces series of one reading at the channel's current place
    /// as an agent asked, through the state the tile's type menu and the
    /// window buttons change. A watch being started keeps the type for its
    /// first series while the watch is wanted; otherwise a series of the
    /// reading at that place must be in Traces already, and Traces is brought
    /// forward under Follow agent once it is drawn so.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn agent_chart(
        &mut self,
        instrument: &str,
        channel: &str,
        quantity: &str,
        chart: Option<bkpt_debug_ui::ChartType>,
        window_seconds: Option<i64>,
        starting_watch: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        if let Some(seconds) = window_seconds
            && !bkpt_debug_ui::TRACE_WINDOW_SECONDS.contains(&seconds)
        {
            return Task::ready(Err(crate::trace_window_refusal()));
        }
        let reading = watch_key(instrument, channel, quantity);
        let missing = format!(
            "Traces has no series of {quantity} on {channel} of {instrument}. Start a watch or take a measurement of it first."
        );
        let mut reply = json!({"series": {"instrument": instrument, "channel": channel, "quantity": quantity}});
        if let Some(kind) = chart {
            reply["chart"] = json!(kind.name());
        }
        if let Some(seconds) = window_seconds {
            reply["window_seconds"] = json!(seconds);
        }
        if starting_watch && chart.is_some() {
            self.chart_waits.insert(reading.clone());
        }
        let placement = self.graph.as_ref().and_then(|graph| graph.placement(instrument, channel, cx));
        cx.spawn(async move |bench, cx| {
            let place = series_place(&described(placement, cx).await);
            let (send, receive) = oneshot::channel();
            bench
                .update(cx, |bench, cx| {
                    let waited = reading.clone();
                    bench.with_debugger(
                        cx,
                        move |debugger, cx| {
                            if !starting_watch && !debugger.holds_instrument_series(&reading, &place) {
                                return Err(missing);
                            }
                            if let Some(kind) = chart {
                                debugger.set_instrument_chart_type(&reading, &place, kind, starting_watch, cx)?;
                            }
                            if let Some(seconds) = window_seconds {
                                debugger.select_instrument_window(seconds, cx)?;
                            }
                            if !starting_watch {
                                debugger.agent_updated_views(&[PanelKind::Traces], "bench chart", Some(PanelKind::Traces), cx);
                            }
                            Ok(())
                        },
                        move |bench, result, cx| {
                            // The watch may have ended while the type was on its way.
                            if starting_watch && !bench.state.watches.is_watched(&waited) {
                                bench.chart_waits.remove(&waited);
                                bench.forget_charts_of(vec![waited.clone()], cx);
                            }
                            if send.send(result).is_err() {
                                log::debug!("Nobody waits for the chart of {waited}");
                            }
                        },
                    )
                })
                .map_err(|_| "The bench workspace closed".to_owned())?;
            receive.await.map_err(|_| "The bench workspace closed".to_owned())??;
            Ok(reply)
        })
    }

    /// Chart types waiting for the first series of a watch are dropped once
    /// that watch is no longer wanted: refused, stopped or cancelled before
    /// its first sample, so none is left to style a later series.
    fn forget_unwatched_charts(&mut self, cx: &mut Context<Self>) {
        if self.chart_waits.is_empty() {
            return;
        }
        let watches = &self.state.watches;
        let ended: Vec<String> = self.chart_waits.iter().filter(|key| !watches.is_watched(key)).cloned().collect();
        if ended.is_empty() {
            return;
        }
        for key in &ended {
            self.chart_waits.remove(key);
        }
        self.forget_charts_of(ended, cx);
    }

    fn forget_charts_of(&self, readings: Vec<String>, cx: &mut Context<Self>) {
        self.with_debugger(
            cx,
            move |debugger, _| {
                debugger.forget_waiting_chart_types(&readings);
                Ok(())
            },
            |_, result, _| {
                if let Err(message) = result {
                    log::debug!("{message}");
                }
            },
        );
    }

    /// A page of the bench series Traces holds, each with its chart type,
    /// and the Traces window, as the agent's status reports them. It pages
    /// with the status's other collections, so a long label never makes a
    /// small page too large.
    pub(crate) fn traces_status(&self, offset: usize, limit: usize, cx: &App) -> Value {
        let Some(debugger) = self.presenter(cx) else {
            return Value::Null;
        };
        let (kinds, span) = debugger.read(cx).instrument_charts();
        let total = kinds.len();
        let series: Vec<Value> = kinds
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(key, kind)| {
                let mut parts = key.split('\u{1f}');
                let label = self.state.charted.iter().find(|(held, _)| *held == key).map(|(_, label)| label.clone());
                json!({
                    "instrument": parts.next(),
                    "channel": parts.next(),
                    "quantity": parts.next(),
                    "label": label,
                    "chart": kind.name(),
                })
            })
            .collect();
        json!({
            "window_seconds": span as f64 / 1e9,
            "window_choices": bkpt_debug_ui::TRACE_WINDOW_SECONDS,
            "series": series,
            "total": total,
            "offset": offset,
        })
    }

    /// Stops the asking conversation's watches on one instrument. The
    /// instrument's resource is released only when no watch of anyone, under
    /// any instrument id discovered at that address, still reads it.
    pub(crate) fn agent_release(
        &mut self,
        conversation: &str,
        instrument: &str,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let resource = self.resource(instrument);
        let (stopped, kept) = self.state.release_for(conversation, instrument);
        if stopped == 0 {
            return Ok(json!({
                "released": false,
                "note": if kept > 0 {
                    format!("This conversation has no watch on {instrument}; {kept} watches others started hold it. Ask the engineer to release it in the Instruments panel.")
                } else {
                    format!("This conversation has nothing on {instrument} to release.")
                },
            }));
        }
        let others = resource
            .as_deref()
            .map_or(kept, |resource| self.state.watches_at(resource));
        let free = others == 0 && self.announce_release(instrument, cx);
        self.show_agent_update("bench release", None, cx);
        self.pump(cx);
        cx.notify();
        Ok(json!({
            "stopped_watches": stopped,
            "watches_kept_for_others": others,
            "released": if others > 0 { "held_by_others" } else if free { "confirmed" } else { "pending" },
        }))
    }

    /// The conversation ended or was cancelled: the watches it started stop.
    pub(crate) fn conversation_ended(&mut self, conversation: &str, cx: &mut Context<Self>) {
        let keys = self.state.started_by(conversation);
        if keys.is_empty() {
            return;
        }
        for key in keys {
            self.state.watches.stop_watch(&key);
        }
        self.pump(cx);
        cx.notify();
    }

    /// The bench as the agent's `status` reads it, a page of instruments at
    /// a time, with the running watches and the newest readings.
    pub(crate) fn agent_status(&self, conversation: &str, offset: usize, limit: usize) -> (Vec<Value>, usize, Value) {
        let asking = Requester::Agent(conversation.to_owned());
        let named = |requester: &Requester| {
            if *requester == asking {
                json!("this conversation")
            } else if *requester == Requester::Engineer {
                json!("engineer")
            } else {
                json!("another conversation")
            }
        };
        let snapshot = self.snapshot();
        let rows = snapshot
            .instruments
            .iter()
            .skip(offset)
            .take(limit)
            .map(|instrument| {
                json!({
                    "id": instrument.id,
                    "model": instrument.model,
                    "manufacturer": instrument.manufacturer,
                    "serial": instrument.serial,
                    "state": match &instrument.state {
                        InstrumentState::NotDiscovered => json!("not_found"),
                        InstrumentState::Identified => json!("ready"),
                        InstrumentState::Measuring => json!("measuring"),
                        InstrumentState::Failing(message) => json!({"failing": message}),
                    },
                    "channels": instrument.channels.iter().map(|channel| json!({
                        "id": channel.id,
                        "failure": channel.failure,
                        "quantities": channel.quantities.iter().map(|quantity| json!({
                            "id": quantity.id,
                            "watched": quantity.watched,
                            "started_by": quantity.started_by.as_ref().map(named),
                            "note": quantity.note,
                            "latest": quantity.latest.as_ref().map(|latest| json!({
                                "value": latest.value,
                                "unit": latest.unit,
                                "observed_at": latest.observed_at,
                            })),
                            "period_ms": quantity.period.map(|period| period.as_millis()),
                        })).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let recent: Vec<Value> = self
            .state
            .history
            .iter()
            .rev()
            .take(8)
            .map(|record| {
                json!({
                    "id": record["id"],
                    "instrument": record["reading"]["instrument"],
                    "channel": record["reading"]["channel"],
                    "quantity": record["reading"]["quantity"],
                    "value": record["reading"]["value"],
                    "unit": record["reading"]["unit"],
                    "status": record["reading"]["status"],
                    "observed_at": record["reading"]["observed_at"],
                    "test_point": record["placement_at_request"]["test_point"],
                    "requester": match &record["requester"] {
                        Value::String(_) => json!("engineer"),
                        Value::Null => Value::Null,
                        other if other["conversation"] == conversation => json!("this conversation"),
                        _ => json!("another conversation"),
                    },
                })
            })
            .collect();
        let bench = json!({
            "backend": self.backend_name(),
            "watch_reads": self.state.watch_reads,
            "failed_watch_reads": self.state.watch_failures,
            "duplicate_samples": self.duplicate_samples,
            "lost_samples": self.lost_samples,
            "engine": self.engine_status.as_ref().map(|status| json!({
                "bench_epoch": status["bench_epoch"],
                "held": status["held"],
                "watches": status["watches"].as_array().map(|watches| watches.iter().map(|watch| json!({
                    "watch_id": watch["watch_id"],
                    "instrument": watch["instrument"],
                    "channel": watch["channel"],
                    "quantity": watch["quantity"],
                    "state": watch["state"],
                    "requester": watch["requester"],
                })).collect::<Vec<_>>()),
            })),
            "status": snapshot.status,
            "watching": snapshot.watching,
            "interval_ms": snapshot.interval_milliseconds,
            "busy": snapshot.manual_busy,
            "recent_readings": recent,
        });
        (rows, snapshot.instruments.len(), bench)
    }

    /// Makes the engine's watches the wanted ones, starting the engine first
    /// when watches are wanted and none runs.
    fn pump(&mut self, cx: &mut Context<Self>) {
        self.forget_unwatched_charts(cx);
        match self.backend {
            Backend::Engine => self.reconcile(cx),
            Backend::Undecided | Backend::Starting => {
                if !self.state.watches.watches().is_empty() {
                    self.ensure_backend(cx);
                }
            }
        }
    }

    /// Repaints the views within `REPAINT_INTERVAL`, once for any number of
    /// watch readings in between.
    fn repaint_soon(&mut self, cx: &mut Context<Self>) {
        if self.repaint.is_some() {
            return;
        }
        self.repaint = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REPAINT_INTERVAL).await;
            this.update(cx, |bench, cx| {
                bench.repaint = None;
                cx.notify()
            })
            .log_err();
        }));
    }

    /// The answer for the request, and whether a reading was plotted.
    fn finish_manual(
        &mut self,
        reply: Result<Reply>,
        measured: Option<&(String, String)>,
        requester: Requester,
        cx: &mut Context<Self>,
    ) -> (Result<Value, String>, bool) {
        let discovered_by = requester;
        let mut plotted = false;
        let response = match reply {
            Ok(Reply::Discover(inventory, packet)) => {
                let state = &mut self.state;
                state.devices = inventory.instruments;
                state.failures.clear();
                state.status = match inventory.issues.first() {
                    Some(issue) => format!(
                        "{} identified, {} unavailable | {}: {}",
                        state.devices.len(),
                        inventory.issues.len(),
                        issue.resource,
                        issue.message
                    ),
                    None => format!("{} identified", state.devices.len()),
                };
                let requesters = &state.requesters;
                let (kept, gone) = surviving(state.watches.take_watches(), &state.devices, |watch| {
                    // An agent's discovery never stops a watch someone else started.
                    match &discovered_by {
                        Requester::Engineer => true,
                        agent => requesters.get(&watch.key()) == Some(agent),
                    }
                });
                state.watches.adopt(kept);
                if !gone.is_empty() {
                    state.status.push_str(&format!(
                        " | Stopped watching {} {}: no longer offered by a connected instrument",
                        gone.len(),
                        if gone.len() == 1 { "reading" } else { "readings" }
                    ));
                }
                Ok(packet)
            }
            Ok(Reply::Measure { warning, record }) => {
                let reading = record["reading"].clone();
                let mut status =
                    measure_status(&reading, &record["placement_at_request"], local_offset());
                status.extend(warning);
                self.state.status = status;
                let mut packet = reading.clone();
                packet["studio_observation"] = json!({
                    "id": record["id"],
                    "placement_at_request": record["placement_at_request"],
                    "journal_status": record["journal_status"],
                    "journal_error": record["journal_error"]
                });
                let placement = record["placement_at_request"].clone();
                self.state.remember_observation(record);
                let result = outcome(&reading);
                if let (Some(instrument), Some(channel)) =
                    (reading["instrument"].as_str(), reading["channel"].as_str())
                {
                    match result {
                        Outcome::Failed => self.state.failed(
                            instrument,
                            channel,
                            reading["message"]
                                .as_str()
                                .or(reading["error"]["message"].as_str())
                                .unwrap_or("the instrument did not measure it")
                                .to_owned(),
                        ),
                        Outcome::Measured | Outcome::Unavailable => {
                            self.state.succeeded(instrument, channel);
                        }
                    }
                }
                if result == Outcome::Measured {
                    plotted = self.chart_reading(&reading, &placement, None, cx);
                    if !plotted {
                        self.state.status.push_str(" · not plotted, Traces is full");
                    }
                }
                Ok(packet)
            }
            Err(error) => {
                self.state.status = format!("{error:#}");
                if let Some((instrument, channel)) = measured {
                    self.state
                        .failed(instrument, channel, self.state.status.clone());
                }
                Err(self.state.status.clone())
            }
        };
        (response, plotted)
    }

    /// Marks the views an agent's bench request changed and, while Follow
    /// agent is on, brings `reveal` forward.
    fn show_agent_update(&self, operation: &'static str, reveal: Option<PanelKind>, cx: &mut Context<Self>) {
        self.with_debugger(
            cx,
            move |debugger, cx| {
                debugger.agent_updated_views(
                    &[PanelKind::Traces, PanelKind::Instruments],
                    operation,
                    reveal,
                    cx,
                );
                Ok(())
            },
            |_, result, _| {
                if let Err(message) = result {
                    log::debug!("{message}");
                }
            },
        );
    }

    /// Removes the watch started as `generation`, if it still runs.
    fn remove_current(&mut self, key: &str, generation: u64, cx: &App) -> Option<String> {
        let watch = self.state.watches.stop_current(key, generation)?;
        Some(self.reading_label(&watch, cx))
    }

    /// The instrument model without its manufacturer.
    fn instrument_model(&self, instrument: &str, cx: &App) -> String {
        self.state
            .devices
            .iter()
            .find(|device| device.id == instrument && !device.model.is_empty())
            .map(|device| device.model.clone())
            .or_else(|| model_from_id(instrument))
            .or_else(|| {
                self.graph
                    .as_ref()
                    .and_then(|graph| graph.instrument_label(instrument, cx))
            })
            .unwrap_or_else(|| instrument.to_owned())
    }

    /// "SDS3034X HD CH1 Vpp" for status lines and Traces.
    fn reading_label(&self, watch: &Watch, cx: &App) -> String {
        format!(
            "{} {} {}",
            self.instrument_model(&watch.instrument, cx),
            watch.channel,
            quantity_label(&watch.quantity)
        )
    }

    /// Plots a measured reading in Traces, timed when the host read it and
    /// placed where the probe was when it was requested. False when Traces
    /// is full and the reading starts no new series. For a watch read,
    /// `watch` names the watch: a reading Traces turns down stops it, and
    /// what Traces accepts repaints only with the other readings.
    fn chart_reading(
        &mut self,
        reading: &Value,
        placement: &Value,
        watch: Option<(String, u64)>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.chart_readings(vec![(reading.clone(), placement.clone(), watch)], cx)
    }

    /// Plots readings in Traces in one update and one repaint. False when
    /// Traces is full and one of them would start a new series.
    fn chart_readings(&mut self, readings: Vec<(Value, Value, Option<(String, u64)>)>, cx: &mut Context<Self>) -> bool {
        let mut samples = Vec::new();
        let mut owners = Vec::new();
        let mut room = true;
        for (reading, placement, watch) in readings {
            let (Some(instrument), Some(value)) = (reading["instrument"].as_str(), reading["value"].as_f64()) else {
                continue;
            };
            let model = self.instrument_model(instrument, cx);
            let Some((key, label)) = series_identity(&model, &reading, &placement) else {
                continue;
            };
            let (Some(title), Some(channel)) = (series_title(&reading, &placement), reading["channel"].as_str()) else {
                continue;
            };
            let source = format!("{model} {channel}");
            let stamp = reading["observed_at"].as_str().unwrap_or_default();
            let Some(unix_ns) = unix_nanoseconds(stamp) else {
                self.state.status = format!(
                    "Not plotted in Traces: the reading time \"{stamp}\" {}",
                    stamp_problem(stamp)
                );
                continue;
            };
            let charted = &self.state.charted;
            let known = charted.iter().any(|(held, _)| *held == key) || owners.iter().any(|(held, _, _)| *held == key);
            if !known && charted.len() + owners.iter().filter(|(_, _, new)| *new).count() >= TRACES_SERIES_LIMIT {
                room = false;
                if let Some((key, generation)) = watch
                    && let Some(removed) = self.remove_current(&key, generation, cx)
                {
                    self.state.status = traces_full(&removed);
                }
                continue;
            }
            samples.push(bkpt_debug_ui::InstrumentSample {
                key: key.clone(),
                label: title,
                source,
                unit: reading["unit"].as_str().unwrap_or_default().to_owned(),
                unix_ns,
                value,
            });
            owners.push((key, (label, watch), !known));
        }
        if samples.is_empty() {
            return room;
        }
        let manual = owners.iter().any(|(_, (_, watch), _)| watch.is_none());
        self.with_debugger(cx, move |debugger, cx| Ok(debugger.record_instrument_samples(samples, cx)), {
            move |bench, results, cx| {
                let results = results.unwrap_or_else(|message| owners.iter().map(|_| Err(message.clone())).collect());
                let mut stopped_any = false;
                for ((key, (label, watch), _), result) in owners.into_iter().zip(results) {
                    match result {
                        Ok(()) => {
                            if !bench.state.charted.iter().any(|(held, _)| *held == key) {
                                bench.state.charted.push((key, label));
                            }
                        }
                        Err(message) => {
                            let full = bench.state.charted.len() >= TRACES_SERIES_LIMIT;
                            let stopped = watch.and_then(|(key, generation)| bench.remove_current(&key, generation, cx));
                            stopped_any |= stopped.is_some();
                            bench.state.status = match stopped {
                                Some(stopped) if full => traces_full(&stopped),
                                Some(stopped) => format!("Stopped watching {stopped}: not plotted in Traces: {message}"),
                                None => format!("Not plotted in Traces: {message}"),
                            };
                        }
                    }
                }
                if stopped_any {
                    // A stopped watch's instrument is released at once.
                    bench.pump(cx);
                }
                if manual || stopped_any {
                    cx.notify();
                } else {
                    bench.repaint_soon(cx);
                }
            }
        });
        room
    }

    /// Runs `action` on the debug workspace once the current update is over.
    /// The bench views render inside that workspace, so updating it
    /// synchronously from here could re-enter it.
    fn with_debugger<R: 'static>(
        &self,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut DebugWorkspace, &mut Context<DebugWorkspace>) -> Result<R, String>
            + 'static,
        then: impl FnOnce(&mut Self, Result<R, String>, &mut Context<Self>) + 'static,
    ) {
        let debugger = self.presenter(cx).map(|debugger| debugger.downgrade());
        let bench = cx.weak_entity();
        cx.defer(move |cx| {
            let result = match debugger {
                Some(debugger) => debugger
                    .update(cx, action)
                    .unwrap_or_else(|_| Err("No Studio window of this project is open".to_owned())),
                None => Err("No Studio window of this project is open".to_owned()),
            };
            bench.update(cx, |bench, cx| then(bench, result, cx)).log_err();
        });
    }

    fn stop_where(&mut self, picks: impl Fn(&Watch) -> bool, cx: &mut Context<Self>) {
        self.state.stop_where(picks);
        self.pump(cx);
        cx.notify();
    }

    /// Stops every watch of one channel.
    pub(crate) fn stop_channel(&mut self, instrument: &str, channel: &str, cx: &mut Context<Self>) {
        self.stop_where(
            |watch| watch.instrument == instrument && watch.channel == channel,
            cx,
        )
    }

    /// Stops every watch of one instrument.
    pub(crate) fn stop_instrument(&mut self, instrument: &str, cx: &mut Context<Self>) {
        self.stop_where(|watch| watch.instrument == instrument, cx)
    }

    pub(crate) fn stop_all(&mut self, cx: &mut Context<Self>) {
        self.state.watches.stop_all();
        self.pump(cx);
        cx.notify();
    }

    pub(crate) fn set_interval(&mut self, milliseconds: u64, cx: &mut Context<Self>) {
        self.state.watches.set_interval(milliseconds);
        self.preferences_generation += 1;
        self.pump(cx);
        cx.notify();
    }

    /// Cancels the manual or agent operations that wait or run. The engine
    /// finishes a read it started; its answer is dropped.
    pub(crate) fn cancel_manual(&mut self, cx: &mut Context<Self>) {
        self.queued_reads.clear();
        if matches!(self.backend, Backend::Undecided | Backend::Starting) {
            // Reads asked for while the engine starts are dropped, not run later.
            let pending = std::mem::take(&mut self.deferred);
            let any = !pending.is_empty();
            for pending in pending {
                pending.refuse("Cancelled");
            }
            if any {
                self.state.status = "Cancelled".into();
            }
            cx.notify();
            return;
        }
        for cancelled in &self.engine_manual {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if !self.engine_manual.is_empty() {
            self.state.status = CANCELLING.into();
        }
        cx.notify();
    }

    /// Instruments and Traces are both closed. Nothing on screen shows that
    /// an instrument is held any more, so the watches stop and the engine
    /// releases every instrument; reopening Instruments says why they stopped.
    pub(crate) fn views_closed(&mut self, cx: &mut Context<Self>) {
        self.queued_reads.clear();
        if !self.state.watches.watches().is_empty() {
            self.state.status = VIEWS_CLOSED.into();
        }
        self.state.watches.stop_all();
        if self.backend == Backend::Engine {
            self.engine_release_all(cx);
        }
        self.pump(cx);
        cx.notify();
    }

    /// Ends the engine in order when the application quits. The
    /// application gives quit hooks only a moment, so this blocks until the
    /// bench engine closed its helper and the provider let the instruments
    /// go, within a bound, as the debug runtime's own hook does.
    fn quit(&mut self, _: &mut Context<Self>) -> Task<()> {
        if let Some(engine) = self.engine.take() {
            match engine.shutdown_blocking(ENGINE_QUIT_WAIT) {
                Some(report) if report.complete => {
                    log::info!("The bench engine closed in order at quit: {}", report.detail)
                }
                Some(report) => log::warn!("The bench engine did not confirm its cleanup at quit: {}", report.detail),
                None => log::warn!("The bench engine did not close within {} s at quit", ENGINE_QUIT_WAIT.as_secs()),
            }
        }
        self.state.watches.stop_all();
        Task::ready(())
    }

    /// The newest value of a channel this session, as "12.5 kHz".
    /// The newest value of a channel taken while it was on test point
    /// `point` of the document session `session`, as "12.5 kHz". A value
    /// taken on another point or document is never shown here.
    pub(crate) fn latest_value_on(&self, instrument: &str, channel: &str, point: &str, session: &str) -> Option<String> {
        let on_point = |placement: &Value| {
            placement["test_point"]["id"] == point && placement["document"]["document_session"] == session
        };
        let of_channel = |reading: &Value| reading["instrument"] == instrument && reading["channel"] == channel;
        let recorded = self
            .state
            .history
            .iter()
            .rev()
            .find(|record| of_channel(&record["reading"]) && on_point(&record["placement_at_request"]))
            .map(|record| &record["reading"]);
        self.state
            .watch_readings
            .values()
            .filter(|reading| of_channel(reading) && on_point(&reading["_placement"]))
            .chain(recorded)
            .max_by_key(|reading| {
                reading["observed_at"]
                    .as_str()
                    .and_then(unix_nanoseconds)
                    .unwrap_or(i64::MIN)
            })
            .map(reading_value)
    }

    /// Why a watched quantity of a channel has no value, when the provider
    /// said so.
    pub(crate) fn channel_unavailable(&self, instrument: &str, channel: &str) -> Option<String> {
        self.state
            .watches
            .watches()
            .iter()
            .filter(|watch| watch.instrument == instrument && watch.channel == channel)
            .find_map(|watch| self.state.notes.get(&watch.key()).cloned())
    }

    pub(crate) fn channel_running(&self, instrument: &str, channel: &str) -> bool {
        self.state
            .watches
            .watches()
            .iter()
            .any(|watch| watch.instrument == instrument && watch.channel == channel)
    }

    /// Chooses or drops a quantity for a channel. While the channel runs,
    /// its watch starts or stops at once.
    pub(crate) fn toggle_quantity(
        &mut self,
        instrument: &str,
        channel: &str,
        quantity: &str,
        cx: &mut Context<Self>,
    ) {
        let running = self.channel_running(instrument, channel) && !self.refused_while_opening(cx);
        let mut chosen = self.state.selected_quantities(instrument, channel);
        let key = watch_key(instrument, channel, quantity);
        if self.state.watches.is_watched(&key) {
            // A running chip stops its watch, whoever started it.
            self.state.watches.stop_watch(&key);
            chosen.retain(|kept| kept != quantity);
        } else if chosen.iter().any(|kept| kept == quantity) {
            chosen.retain(|kept| kept != quantity);
        } else {
            chosen.push(quantity.to_owned());
            if running {
                self.watch(instrument, channel, quantity);
            }
        }
        let key = (instrument.to_owned(), channel.to_owned());
        if self.state.may_choose(&key) {
            self.state.selected.insert(key, chosen);
        }
        self.preferences_generation += 1;
        self.pump(cx);
        cx.notify();
    }

    /// Starts a watch of each quantity chosen for a channel.
    pub(crate) fn start_channel(&mut self, instrument: &str, channel: &str, cx: &mut Context<Self>) {
        if self.refused_while_opening(cx) {
            cx.notify();
            return;
        }
        let chosen = self.state.selected_quantities(instrument, channel);
        if chosen.is_empty() {
            self.state.status = format!("Choose what to measure on {channel} first.");
        }
        for quantity in &chosen {
            self.watch(instrument, channel, quantity);
        }
        if !chosen.is_empty() {
            self.show_when_hidden(cx);
        }
        self.pump(cx);
        cx.notify();
    }

    /// Takes one reading of each quantity chosen for a channel, one after
    /// the other, journaled as manual readings.
    pub(crate) fn read_channel(&mut self, instrument: &str, channel: &str, cx: &mut Context<Self>) {
        let mut chosen = self
            .state
            .selected_quantities(instrument, channel)
            .into_iter();
        let Some(first) = chosen.next() else {
            self.state.status = format!("Choose what to measure on {channel} first.");
            cx.notify();
            return;
        };
        // Each reading records where the lead was when Read was pressed.
        let place = |bench: &Self| bench.graph.as_ref().and_then(|graph| graph.placement(instrument, channel, cx));
        let mut queued = VecDeque::new();
        for quantity in chosen {
            queued.push_back(QueuedRead {
                instrument: instrument.to_owned(),
                channel: channel.to_owned(),
                quantity,
                placement: place(self),
            });
        }
        self.queued_reads = queued;
        let placement = place(self);
        self.read_placed(instrument, channel, &first, placement, cx);
    }

    /// Stops an instrument's watches, so the engine lets it go for other
    /// programs.
    pub(crate) fn release_instrument(&mut self, instrument: &str, cx: &mut Context<Self>) {
        self.queued_reads.retain(|queued| queued.instrument != instrument);
        if let Some(resource) = self.resource(instrument) {
            self.drop_unsent_reads(&resource);
        }
        self.state.stop_where(|watch| watch.instrument == instrument);
        // Another instrument id discovered at the same address still reads it.
        let shared = self.resource(instrument).is_some_and(|resource| self.state.watches_at(&resource) > 0);
        if shared {
            self.state.status = "Its address is still watched under another instrument id; stop those watches to release it.".into();
        } else {
            self.announce_release(instrument, cx);
        }
        self.pump(cx);
        cx.notify();
    }

    /// Asks the engine to release the instrument, which says "Released" once
    /// it answered. Returns whether it is free already: no engine runs, so
    /// nothing holds it.
    fn announce_release(&mut self, instrument: &str, cx: &mut Context<Self>) -> bool {
        let model = model_from_id(instrument).unwrap_or_else(|| instrument.to_owned());
        if self.backend == Backend::Engine {
            if let Some(resource) = self.resource(instrument) {
                self.engine_release(resource, model, cx);
            }
            return false;
        }
        self.state.status = format!("Released {model}");
        true
    }

    /// Reads of `resource` not sent yet never reach it: those waiting for
    /// the engine to start are refused, those having their placement
    /// described are cancelled before they leave.
    fn drop_unsent_reads(&mut self, resource: &str) {
        for (cancelled, _) in self.unsent.iter().filter(|(_, unsent)| unsent == resource) {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let (dropped, kept) = std::mem::take(&mut self.deferred)
            .into_iter()
            .partition(|pending| flag(&pending.args, "--resource").as_deref() == Some(resource));
        self.deferred = kept;
        for pending in dropped {
            pending.refuse("The instrument was released");
        }
    }

    /// A watch needs the placement the document is still opening: says so
    /// and returns true.
    fn refused_while_opening(&mut self, cx: &App) -> bool {
        let opening = self.opening(cx);
        if opening {
            self.state.status = OPENING.into();
        }
        opening
    }

    fn watch(&mut self, instrument: &str, channel: &str, quantity: &str) {
        if let Err(message) = self
            .state
            .watch_as(instrument, channel, quantity, Requester::Engineer)
        {
            self.state.status = message;
        }
    }

    /// A watch started while neither Instruments nor Traces is open opens
    /// Instruments without taking focus, so a held instrument is on screen.
    fn show_when_hidden(&self, cx: &mut Context<Self>) {
        self.with_debugger(
            cx,
            |debugger, cx| {
                if !debugger.panel_is_open(PanelKind::Instruments)
                    && !debugger.panel_is_open(PanelKind::Traces)
                {
                    debugger.show_panel_in_background(PanelKind::Instruments, cx);
                }
                Ok(())
            },
            |_, result, _| {
                if let Err(message) = result {
                    log::debug!("{message}");
                }
            },
        );
    }

    /// Shows the Instruments panel, or says why it cannot. The graph's marker
    /// menu calls this deferred, never from inside the graph's own update:
    /// a job the bench starts reads the graph for its placement.
    pub(crate) fn reveal_instruments(&mut self, cx: &mut Context<Self>) {
        self.with_debugger(
            cx,
            |debugger, cx| {
                debugger.reveal_panel(PanelKind::Instruments, cx);
                Ok(())
            },
            |bench, result, cx| {
                if let Err(message) = result {
                    bench.state.status = message;
                    cx.notify();
                }
            },
        )
    }

    /// Shows Traces, or says why it cannot.
    pub(crate) fn reveal_traces(&mut self, cx: &mut Context<Self>) {
        self.with_debugger(
            cx,
            |debugger, cx| {
                debugger.reveal_panel(PanelKind::Traces, cx);
                Ok(())
            },
            |bench, result, cx| {
                if let Err(message) = result {
                    bench.state.status = message;
                    cx.notify();
                }
            },
        )
    }

    /// Takes series out of Traces and out of the record of what it holds.
    pub(crate) fn forget_series(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        self.state.charted.retain(|(held, _)| !keys.contains(held));
        self.with_debugger(
            cx,
            move |debugger, cx| {
                for key in &keys {
                    debugger.forget_instrument_series(key, cx);
                }
                Ok(())
            },
            |bench, result, cx| {
                if let Err(message) = result {
                    bench.state.status = message;
                    cx.notify();
                }
            },
        );
        cx.notify();
    }
}

/// The engine schedules the watches and reads the instruments; the owner
/// keeps the watches it wants and reconciles.
impl BenchRuntime {
    /// Starts the engine when none runs. One that cannot start, or whose
    /// Toolkit has no `bench.*`, leaves it not started, so the next action
    /// tries again.
    fn ensure_backend(&mut self, cx: &mut Context<Self>) -> Backend {
        if self.backend != Backend::Undecided {
            return self.backend;
        }
        let launch = Launch {
            root: self.root.clone(),
            settings: crate::preferences::path(),
            data: paths::data_dir().join("bench").join("engine"),
        };
        match BenchEngine::start(launch) {
            Ok((engine, receivers)) => self.adopt_engine(engine, receivers, cx),
            Err(error) => {
                self.state.status = format!("The bench engine could not start: {error}");
                cx.notify();
            }
        }
        self.backend
    }

    /// Takes over a started engine thread and reads what it says, the
    /// samples read before a watch transition ahead of that transition.
    fn adopt_engine(&mut self, engine: BenchEngine, receivers: crate::bench_engine::Receivers, cx: &mut Context<Self>) {
        self.engine = Some(engine);
        self.backend = Backend::Starting;
        let crate::bench_engine::Receivers { mut lifecycle, mut samples } = receivers;
        self._engine_updates = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            loop {
                let next = futures::select_biased! {
                    update = lifecycle.next() => update.map(Ok),
                    batch = samples.next() => match batch {
                        Some(batch) => Some(Err(batch)),
                        None => lifecycle.next().await.map(Ok),
                    },
                };
                let applied = match next {
                    Some(Ok(update)) => {
                        let mut ahead = Vec::new();
                        if matches!(update, Update::Watch { .. }) {
                            while let Ok(batch) = samples.try_recv() {
                                ahead.push(batch);
                            }
                        }
                        this.update(cx, |bench, cx| {
                            for batch in ahead {
                                bench.engine_samples(batch, cx);
                            }
                            bench.engine_update(update, cx);
                        })
                    }
                    Some(Err(batch)) => this.update(cx, |bench, cx| bench.engine_samples(batch, cx)),
                    None => {
                        // The thread ended without being asked to: nothing
                        // answers from it any more.
                        this.update(cx, |bench, cx| bench.engine_thread_ended(cx)).ok();
                        break;
                    }
                };
                if applied.is_err() {
                    break;
                }
            }
        }));
    }

    /// The engine's thread is gone: every waiting caller is answered, and
    /// the next action starts a new one.
    fn engine_thread_ended(&mut self, cx: &mut Context<Self>) {
        // Already let go, as after it said why it could not start: that
        // reason stays on screen.
        if self.engine.is_none() {
            return;
        }
        self.engine_not_started("The bench engine stopped unexpectedly".into(), cx);
    }

    fn engine_not_started(&mut self, message: String, cx: &mut Context<Self>) {
        log::warn!("The bench engine did not start: {message}");
        self.engine = None;
        self.backend = Backend::Undecided;
        self.unavailable = false;
        self.forget_engine();
        for pending in std::mem::take(&mut self.deferred) {
            pending.refuse(&message);
        }
        // The rest of a Read never runs on a later engine with old placements.
        self.queued_reads.clear();
        for key in self.watch_waiters.keys().cloned().collect::<Vec<_>>() {
            self.settle_watch(&key, Err(message.clone()));
        }
        self.state.status = format!("{}. The next action tries again.", message.trim_end_matches('.'));
        cx.notify();
    }

    /// Forgets what the engine held: a new engine starts with nothing.
    fn forget_engine(&mut self) {
        self.engine_generation += 1;
        self.engine_down = false;
        self.engine_watches.clear();
        self.starting.clear();
        self.stopping.clear();
        self.tagged_at.clear();
        self.engine_manual.clear();
        self.unsent.clear();
        self.engine_status = None;
        self.reading_tags.clear();
        self.releasing_all = false;
        self.retry = None;
        self.state.engine_busy = false;
        self.state.engine_reading.clear();
    }

    fn decided(&mut self, cx: &mut Context<Self>) {
        for pending in std::mem::take(&mut self.deferred) {
            if pending.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                pending.refuse("Cancelled");
                continue;
            }
            let Pending { args, discover, cancelled, sender, requester, placement } = pending;
            if let Err(message) = self.submit_admitted(args, discover, cancelled, sender, requester, placement, cx) {
                self.state.status = message;
            }
        }
        self.pump(cx);
        cx.notify();
    }

    fn engine_update(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Ready { epoch, pid, program, status } => {
                log::info!(
                    "Bench instruments use the Toolkit engine {} (process {}), bench epoch {epoch}",
                    program.display(),
                    pid.map_or_else(|| "unknown".to_owned(), |pid| pid.to_string())
                );
                let restarted = self.backend == Backend::Engine;
                self.backend = Backend::Engine;
                self.unavailable = false;
                self.state.engine = true;
                self.forget_engine();
                self.given_up = false;
                self.epoch = Some(epoch);
                // What this engine already holds, so nothing unknown stays running.
                self.adopt_status(&status);
                if restarted {
                    self.state.status = "The bench engine restarted; the watches resume.".into();
                    let keys: Vec<String> = self.state.watches.watches().iter().map(Watch::key).collect();
                    for key in keys {
                        self.state.notes.remove(&key);
                    }
                } else if self.state.status.is_empty() || self.state.status.starts_with("Starting the bench engine") {
                    self.state.status = "Bench instruments run in the Toolkit engine.".into();
                }
                self.decided(cx);
            }
            Update::Unsupported(reason) => {
                log::info!("Bench instruments are unavailable: {reason}");
                // Nothing can read the watches; keeping them would start an
                // engine again on every update.
                self.state.watches.stop_all();
                self.engine_not_started(reason, cx);
                self.unavailable = true;
            }
            Update::NotStarted(message) => self.engine_not_started(message, cx),
            Update::Watch { epoch, change, watch } => {
                if self.epoch.as_deref() == Some(epoch.as_str()) {
                    self.engine_watch_event(change, &watch, cx);
                }
            }
            Update::Helper(helper) => {
                if helper.state == bench::HelperStateName::Failed {
                    if let Some(error) = helper.last_error {
                        self.state.status = format!("The bench helper failed: {error}");
                        cx.notify();
                    }
                }
            }
            Update::Lost(count) => {
                self.lost_samples += count;
                self.state.status = format!("{count} watch samples were lost before Studio could read them.");
                cx.notify();
            }
            Update::Stopped { message, restarting_in } => {
                self.forget_engine();
                self.engine_down = true;
                self.given_up = restarting_in.is_none();
                let keys: Vec<String> = self.state.watches.watches().iter().map(Watch::key).collect();
                for key in keys {
                    self.state.note(&key, "Interrupted: the bench engine stopped".into());
                }
                self.state.status = match restarting_in {
                    Some(delay) => format!(
                        "The bench engine stopped ({message}). Restarting in {} s.",
                        seconds_label(delay)
                    ),
                    None => format!("The bench engine stopped ({message}). Discover or Start starts it again."),
                };
                cx.notify();
            }
        }
    }

    /// Takes what an engine's `bench.status` lists as what it holds. A
    /// watch the owner does not want is stopped by the next reconcile.
    fn adopt_status(&mut self, status: &Value) {
        let Ok(watches) = serde_json::from_value::<Vec<bench::Watch>>(status["watches"].clone()) else {
            return;
        };
        for watch in &watches {
            let key = watch_key(&watch.instrument, &watch.channel, &watch.quantity);
            self.engine_watches.insert(key, EngineWatch::from(watch));
        }
    }

    /// Asks the engine to start again after its restarts gave up.
    fn wake_engine(&mut self) {
        if self.engine_down && self.given_up {
            if let Some(engine) = &self.engine {
                engine.restart();
            }
            self.given_up = false;
        }
    }

    /// Submits a request admitted now, or keeps it with its placement while
    /// the backend is decided.
    #[allow(clippy::too_many_arguments)]
    fn submit_admitted(
        &mut self,
        args: Vec<String>,
        discover: bool,
        cancelled: Arc<AtomicBool>,
        sender: Option<oneshot::Sender<Result<Value, String>>>,
        requester: Requester,
        placement: Option<Placement>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match self.ensure_backend(cx) {
            Backend::Engine => self.engine_submit(args, discover, cancelled, sender, requester, placement, cx),
            Backend::Undecided | Backend::Starting => {
                if self.backend == Backend::Undecided {
                    // Not started: say why now rather than wait for nothing.
                    let message = self.state.status.clone();
                    if let Some(sender) = sender {
                        sender.send(Err(message)).ok();
                    }
                    return Ok(());
                }
                self.state.status = "Starting the bench engine...".into();
                cx.notify();
                self.deferred.push(Pending { args, discover, cancelled, sender, requester, placement });
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn engine_submit(
        &mut self,
        args: Vec<String>,
        discover: bool,
        cancelled: Arc<AtomicBool>,
        sender: Option<oneshot::Sender<Result<Value, String>>>,
        requester: Requester,
        placement: Option<Placement>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.engine.is_none() {
            return Err("The bench engine is not running".into());
        }
        self.wake_engine();
        let measured = measured_of(&args);
        let measure = if discover {
            None
        } else {
            let field = |name: &str| flag(&args, name).ok_or_else(|| format!("The reading needs {name}"));
            Some(bench::Measure {
                instrument: field("--instrument")?,
                resource: field("--resource")?,
                channel: field("--channel")?,
                quantity: field("--quantity")?,
                placement_tag: None,
                requester: Some(engine_requester(&requester)),
            })
        };
        let resource = measure.as_ref().map(|measure| measure.resource.clone());
        if let Some(resource) = &resource {
            self.state.engine_reading.insert(resource.clone());
            self.unsent.push((cancelled.clone(), resource.clone()));
        }
        self.engine_manual.push(cancelled.clone());
        self.state.engine_busy = true;
        self.state.status = if discover { "Discovering instruments..." } else { "Measuring..." }.into();
        cx.notify();
        let observations = self.observations.clone();
        let generation = self.engine_generation;
        cx.spawn(async move |this, cx| {
            let placement = described(placement, cx).await;
            let unsent = cancelled.clone();
            let asked = this.update(cx, |bench, _| {
                bench.unsent.retain(|(flag, _)| !Arc::ptr_eq(flag, &unsent));
                // Cancelled or released while its placement was described.
                if unsent.load(std::sync::atomic::Ordering::Relaxed) {
                    return (None, None);
                }
                let mut tag = None;
                let request = match measure {
                    None => EngineRequest::Discover,
                    Some(mut measure) => {
                        let in_use = bench.tags_in_use();
                        let placed = bench.tags.tag_for(placement.clone(), &in_use);
                        *bench.reading_tags.entry(placed.clone()).or_default() += 1;
                        measure.placement_tag = Some(placed.clone());
                        tag = Some(placed);
                        EngineRequest::Measure(measure)
                    }
                };
                (bench.engine.as_ref().map(|engine| engine.request(request)), tag)
            });
            let (answer, tag) = match asked {
                Ok((Some(answer), tag)) => (answer.await.unwrap_or_else(|_| Err(engine_gone())), tag),
                Ok((None, tag)) => (Err(engine_gone()), tag),
                Err(_) => (Err(engine_gone()), None),
            };
            let requester_value = requester.describe();
            let flag = cancelled.clone();
            let reply = cx
                .background_spawn(async move {
                    engine_reply(answer, discover, placement, requester_value, &observations, &flag)
                })
                .await;
            this.update(cx, |bench, cx| {
                if let Some(tag) = tag
                    && let Some(count) = bench.reading_tags.get_mut(&tag)
                {
                    *count -= 1;
                    if *count == 0 {
                        bench.reading_tags.remove(&tag);
                    }
                }
                bench.finish_engine_manual(reply, measured, requester, sender, &cancelled, resource, generation, cx)
            })
            .log_err();
        })
        .detach();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_engine_manual(
        &mut self,
        reply: Result<Reply>,
        measured: Option<(String, String)>,
        requester: Requester,
        sender: Option<oneshot::Sender<Result<Value, String>>>,
        cancelled: &Arc<AtomicBool>,
        resource: Option<String>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.engine_manual.retain(|flag| !Arc::ptr_eq(flag, cancelled));
        self.state.engine_busy = !self.engine_manual.is_empty();
        if let Some(resource) = resource {
            self.state.engine_reading.remove(&resource);
        }
        let discover = matches!(reply, Ok(Reply::Discover(..)));
        let agent = sender.is_some() && matches!(requester, Requester::Agent(_));
        let withdrawn = cancelled.load(std::sync::atomic::Ordering::Relaxed);
        let (response, plotted) = if withdrawn && reply.is_err() {
            // A read cancelled or released is no failure of its channel.
            if self.state.status == CANCELLING {
                self.state.status = "Cancelled".into();
            }
            (Err("Cancelled".to_owned()), false)
        } else if generation == self.engine_generation || reply.is_ok() {
            self.finish_manual(reply, measured.as_ref(), requester, cx)
        } else {
            (Err("The bench engine stopped before it answered".to_owned()), false)
        };
        if agent {
            let operation = if discover { "bench discover" } else { "bench measure" };
            let shown = if plotted { PanelKind::Traces } else { PanelKind::Instruments };
            // A cancelled or failed read brings nothing forward.
            self.show_agent_update(operation, response.is_ok().then_some(shown), cx);
        }
        if let Some(sender) = sender {
            sender.send(response).ok();
        }
        self.pump(cx);
        if self.engine_manual.is_empty() {
            self.next_queued_read(cx);
        }
        cx.notify();
    }

    /// Makes the engine's watches the ones the owner wants: starts what is
    /// missing or out of date, stops what is no longer wanted.
    fn reconcile(&mut self, cx: &mut Context<Self>) {
        // Who started a watch, and its note, live only while it is wanted.
        self.state.forget_stopped();
        let wanted: Vec<Watch> = self.state.watches.watches().to_vec();
        let keys: HashSet<String> = wanted.iter().map(Watch::key).collect();
        self.tagged_at.retain(|key, _| keys.contains(key));
        let stopped: Vec<String> = self.watch_waiters.keys().filter(|key| !keys.contains(*key)).cloned().collect();
        for key in stopped {
            self.settle_watch(&key, Err(STOPPED_BEFORE_STARTED.into()));
        }
        self.forget_unwatched_charts(cx);
        if !wanted.is_empty() {
            self.wake_engine();
        }
        if self.engine_down || self.engine.is_none() {
            return;
        }
        let interval = self.state.watches.interval_milliseconds();
        let revision = self.placement_revision(cx);
        // A full release stops every engine watch itself; nothing starts before it ends.
        if self.releasing_all {
            return;
        }
        for watch in &wanted {
            let key = watch.key();
            if self.starting.contains(&key) || self.start_attempts.get(&key).is_some_and(|_| self.retry.is_some()) {
                continue;
            }
            let owner = engine_requester(&self.state.requesters.get(&key).cloned().unwrap_or(Requester::Engineer));
            let current = self.engine_watches.get(&key).is_some_and(|held| {
                held.interval_ms == interval
                    && held.resource == watch.resource
                    && held.requester.as_ref() == Some(&owner)
                    && !held.failed
            });
            if current && self.tagged_at.get(&key) == Some(&revision) {
                continue;
            }
            self.start_engine_watch(watch.clone(), interval, revision, cx);
        }
        let unwanted: Vec<(String, String)> = self
            .engine_watches
            .iter()
            .filter(|(key, held)| {
                !wanted.iter().any(|watch| watch.key() == **key)
                    && !self.stopping.contains(&held.watch_id)
                    // A stop the engine could not take waits for its retry.
                    && !(self.retry.is_some() && self.start_attempts.contains_key(&format!("stop:{}", held.watch_id)))
            })
            .map(|(key, held)| (key.clone(), held.watch_id.clone()))
            .collect();
        for (key, watch_id) in unwanted {
            self.stop_engine_watch(key, watch_id, cx);
        }
        self.poll_periods(cx);
    }

    fn start_engine_watch(&mut self, watch: Watch, interval: u64, revision: u64, cx: &mut Context<Self>) {
        let key = watch.key();
        let Some(wanted) = self.state.watches.generation_of(&key) else {
            return;
        };
        self.starting.insert(key.clone());
        let placement = self
            .graph
            .as_ref()
            .and_then(|graph| graph.placement(&watch.instrument, &watch.channel, cx));
        let requester = engine_requester(&self.state.requesters.get(&key).cloned().unwrap_or(Requester::Engineer));
        let generation = self.engine_generation;
        cx.spawn(async move |this, cx| {
            let placement = described(placement, cx).await;
            // Still the same engine and the same wanted watch: a watch stopped
            // or an engine restarted meanwhile is never started from here.
            let current = |bench: &BenchRuntime| {
                bench.engine_generation == generation
                    && bench.state.watches.generation_of(&key) == Some(wanted)
                    && !bench.releasing_all
            };
            // A start of an earlier engine never touches the next engine's starts.
            let drop_start = |bench: &mut BenchRuntime| {
                if bench.engine_generation == generation {
                    bench.starting.remove(&key);
                }
            };
            let plan = this.update(cx, |bench, _| {
                if !current(bench) {
                    drop_start(bench);
                    return None;
                }
                let in_use = bench.tags_in_use();
                let tag = bench.tags.tag_for(placement, &in_use);
                let held = bench.engine_watches.get(&key).cloned();
                let unchanged = held.as_ref().is_some_and(|held| {
                    held.interval_ms == interval
                        && held.resource == watch.resource
                        && held.requester.as_ref() == Some(&requester)
                        && !held.failed
                        && held.placement_tag.as_deref() == Some(tag.as_str())
                });
                if unchanged {
                    bench.tagged_at.insert(key.clone(), revision);
                    bench.starting.remove(&key);
                    bench.settle_watch(&key, Ok(()));
                    return None;
                }
                // A running engine watch keeps its resource and requester:
                // a takeover or a moved instrument stops it and starts anew.
                let replaced = held
                    .filter(|held| held.resource != watch.resource || held.requester.as_ref() != Some(&requester))
                    .map(|held| held.watch_id);
                Some((tag, replaced))
            });
            let Ok(Some((tag, replaced))) = plan else {
                return;
            };
            if let Some(watch_id) = replaced {
                let stopped = this.update(cx, |bench, _| {
                    bench.stopping.insert(watch_id.clone());
                    bench.engine.as_ref().map(|engine| {
                        engine.request(EngineRequest::WatchStop(bench::WatchStop { watch_id: Some(watch_id.clone()), all: None }))
                    })
                });
                let answer = match stopped {
                    Ok(Some(stopped)) => stopped.await.unwrap_or_else(|_| Err(engine_gone())),
                    _ => Err(engine_gone()),
                };
                let gone = this.update(cx, |bench, _| {
                    bench.stopping.remove(&watch_id);
                    let gone = answer.is_ok() || answer.as_ref().err().is_some_and(EngineError::watch_gone);
                    if gone && bench.engine_watches.get(&key).is_some_and(|held| held.watch_id == watch_id) {
                        bench.engine_watches.remove(&key);
                    }
                    gone
                });
                if !matches!(gone, Ok(true)) {
                    this.update(cx, |bench, cx| bench.start_failed(&key, wanted, generation, answer.err(), cx)).log_err();
                    return;
                }
            }
            let start = bench::WatchStart {
                instrument: watch.instrument.clone(),
                resource: watch.resource.clone(),
                channel: watch.channel.clone(),
                quantity: watch.quantity.clone(),
                interval_ms: interval,
                failure_limit: u32::from(WATCH_FAILURE_LIMIT),
                placement_tag: Some(tag),
                requester: Some(requester),
            };
            // Checked again right before it leaves.
            let asked = this.update(cx, |bench, _| {
                if !current(bench) {
                    drop_start(bench);
                    return None;
                }
                bench.engine.as_ref().map(|engine| engine.request(EngineRequest::WatchStart(start)))
            });
            let answer = match asked {
                Ok(Some(answer)) => answer.await.unwrap_or_else(|_| Err(engine_gone())),
                Ok(None) | Err(_) => return,
            };
            this.update(cx, |bench, cx| bench.engine_watch_started(key, wanted, revision, generation, answer, cx))
                .log_err();
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn engine_watch_started(
        &mut self,
        key: String,
        wanted: u64,
        revision: u64,
        generation: u64,
        answer: Answer,
        cx: &mut Context<Self>,
    ) {
        if generation != self.engine_generation {
            return;
        }
        self.starting.remove(&key);
        match answer.and_then(|value| {
            serde_json::from_value::<bench::WatchStarted>(value)
                .map_err(|error| EngineError::new("protocol", error.to_string()))
        }) {
            Ok(started) => {
                self.start_attempts.remove(&key);
                self.report_period(&key, &started.watch);
                self.engine_watches.insert(key.clone(), EngineWatch::from(&started.watch));
                self.tagged_at.insert(key.clone(), revision);
                self.settle_watch(&key, Ok(()));
            }
            Err(error) => return self.start_failed(&key, wanted, generation, Some(error), cx),
        }
        self.reconcile(cx);
        cx.notify();
    }

    /// A start the engine did not take. A full engine or one restarting is
    /// tried again later; a refusal stops the wanted watch, but only the one
    /// that asked.
    fn start_failed(&mut self, key: &str, wanted: u64, generation: u64, error: Option<EngineError>, cx: &mut Context<Self>) {
        if generation != self.engine_generation {
            return;
        }
        self.starting.remove(key);
        let error = error.unwrap_or_else(engine_gone);
        if error.transient() {
            let attempts = self.start_attempts.entry(key.to_owned()).or_default();
            *attempts += 1;
            let delay = retry_delay(*attempts);
            self.retry_after(delay, cx);
            return;
        }
        self.start_attempts.remove(key);
        if self.state.watches.generation_of(key) == Some(wanted)
            && let Some(stopped) = self.state.watches.stop_watch(key)
        {
            let label = self.reading_label(&stopped, cx);
            self.state.status = format!("Could not watch {label}: {}", explained(&error.message));
            self.settle_watch(key, Err(self.state.status.clone()));
        }
        self.reconcile(cx);
        cx.notify();
    }

    fn retry_after(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if self.retry.is_some() {
            return;
        }
        self.retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |bench, cx| {
                bench.retry = None;
                bench.reconcile(cx);
            })
            .log_err();
        }));
    }

    fn stop_engine_watch(&mut self, key: String, watch_id: String, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.as_ref() else {
            return;
        };
        self.stopping.insert(watch_id.clone());
        let answer = engine.request(EngineRequest::WatchStop(bench::WatchStop { watch_id: Some(watch_id.clone()), all: None }));
        let generation = self.engine_generation;
        cx.spawn(async move |this, cx| {
            let answer = answer.await.unwrap_or_else(|_| Err(engine_gone()));
            this.update(cx, |bench, cx| {
                if generation != bench.engine_generation {
                    return;
                }
                bench.stopping.remove(&watch_id);
                match &answer {
                    // Stopped, or the engine does not know it: it no longer reads.
                    Ok(_) => bench.forget_engine_watch(&key, &watch_id),
                    Err(error) if error.watch_gone() => bench.forget_engine_watch(&key, &watch_id),
                    // It may still read and hold the instrument: keep it and try again.
                    Err(error) => {
                        log::warn!("The bench engine did not stop watch {watch_id}: {error}");
                        let attempts = bench.start_attempts.entry(format!("stop:{watch_id}")).or_default();
                        *attempts += 1;
                        let delay = retry_delay(*attempts);
                        bench.retry_after(delay, cx);
                        return;
                    }
                }
                bench.start_attempts.remove(&format!("stop:{watch_id}"));
                bench.reconcile(cx);
            })
            .log_err();
        })
        .detach();
    }

    fn forget_engine_watch(&mut self, key: &str, watch_id: &str) {
        if self.engine_watches.get(key).is_some_and(|held| held.watch_id == watch_id) {
            self.engine_watches.remove(key);
        }
    }

    /// Releases a resource now: its watches were stopped already. Says
    /// "Released" once the engine answered that the instrument is free.
    fn engine_release(&mut self, resource: String, model: String, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.as_ref() else {
            return;
        };
        self.state.status = format!("Releasing {model}…");
        let answer = engine.request(EngineRequest::Release(bench::Release { resource: Some(resource) }));
        cx.spawn(async move |this, cx| {
            let answer = answer.await.unwrap_or_else(|_| Err(engine_gone()));
            this.update(cx, |bench, cx| {
                bench.state.status = match answer {
                    Ok(released) => match released["issues"].as_array().and_then(|issues| issues.first()) {
                        Some(issue) => format!(
                            "{model} may still be held: {}",
                            issue["message"].as_str().unwrap_or_default()
                        ),
                        None => format!("Released {model}"),
                    },
                    Err(error) => format!("Could not release {model}: {error}"),
                };
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    /// The last bench view closed: the engine stops every watch and closes
    /// its helper, which frees every instrument. Watches started later wait
    /// for that answer, so they never land on a helper being closed.
    fn engine_release_all(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.as_ref() else {
            return;
        };
        if self.engine_down {
            return;
        }
        self.releasing_all = true;
        let answer = engine.request(EngineRequest::Release(bench::Release { resource: None }));
        let generation = self.engine_generation;
        cx.spawn(async move |this, cx| {
            let answer = answer.await.unwrap_or_else(|_| Err(engine_gone()));
            this.update(cx, |bench, cx| {
                if generation != bench.engine_generation {
                    return;
                }
                bench.releasing_all = false;
                match answer {
                    Ok(_) => bench.engine_watches.clear(),
                    Err(error) => log::warn!("The bench engine did not release every instrument: {error}"),
                }
                bench.reconcile(cx);
            })
            .log_err();
        })
        .detach();
    }

    fn report_period(&mut self, key: &str, watch: &bench::Watch) {
        let period = watch
            .reached_period_ms
            .filter(|milliseconds| milliseconds.is_finite() && *milliseconds >= 0.)
            .map(|milliseconds| Duration::from_secs_f64(milliseconds / 1000.));
        self.state.watches.report_period(key, period);
    }

    /// The reached period is a watch's own state, not sent per sample: read
    /// it from the engine's status while watches run, which also shows what
    /// the engine really holds. It ends when no watch is left.
    fn poll_periods(&mut self, cx: &mut Context<Self>) {
        if self.period_poll.is_some() || (self.engine_watches.is_empty() && self.state.watches.watches().is_empty()) {
            return;
        }
        self.period_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let asked = this.update(cx, |bench, _| {
                    if bench.engine_watches.is_empty() && bench.state.watches.watches().is_empty() {
                        bench.period_poll = None;
                        return Err(());
                    }
                    if bench.engine_down {
                        return Ok(None);
                    }
                    Ok(bench.engine.as_ref().map(|engine| engine.request(EngineRequest::Status)))
                });
                let answer = match asked {
                    Err(_) | Ok(Err(())) => break,
                    Ok(Ok(None)) => continue,
                    Ok(Ok(Some(answer))) => answer.await,
                };
                if let Ok(Ok(status)) = answer {
                    if this.update(cx, |bench, cx| bench.engine_status(status, cx)).is_err() {
                        break;
                    }
                }
            }
        }));
    }

    /// The engine's own account of its watches: periods, and a watch the
    /// owner forgot or never knew of is stopped.
    fn engine_status(&mut self, status: Value, cx: &mut Context<Self>) {
        if status["bench_epoch"].as_str() != self.epoch.as_deref() {
            return;
        }
        let Ok(watches) = serde_json::from_value::<Vec<bench::Watch>>(status["watches"].clone()) else {
            return;
        };
        let listed: HashSet<&str> = watches.iter().map(|watch| watch.watch_id.as_str()).collect();
        let starting = &self.starting;
        self.engine_watches
            .retain(|key, held| listed.contains(held.watch_id.as_str()) || starting.contains(key));
        for watch in &watches {
            let key = watch_key(&watch.instrument, &watch.channel, &watch.quantity);
            match self.engine_watches.get(&key) {
                Some(held) if held.watch_id == watch.watch_id => self.report_period(&key, watch),
                Some(_) => {}
                None if !self.starting.contains(&key) => {
                    self.engine_watches.insert(key, EngineWatch::from(watch));
                }
                None => {}
            }
        }
        self.engine_status = Some(status);
        self.reconcile(cx);
        self.repaint_soon(cx);
    }

    fn engine_watch_event(&mut self, change: bench::WatchChange, watch: &bench::Watch, cx: &mut Context<Self>) {
        let key = watch_key(&watch.instrument, &watch.channel, &watch.quantity);
        let ours = self.engine_watches.get(&key).is_none_or(|held| held.watch_id == watch.watch_id);
        if !ours {
            return;
        }
        match change {
            bench::WatchChange::Stopped => {
                self.engine_watches.remove(&key);
            }
            bench::WatchChange::Failed => {
                self.engine_watches.insert(key.clone(), EngineWatch::from(watch));
                // The engine keeps a failed watch listed; the panel stops it as before.
                if let Some(stopped) = self.state.watches.stop_watch(&key) {
                    let label = self.reading_label(&stopped, cx);
                    let reason = watch.last_error.clone().unwrap_or_default();
                    self.state.status = format!(
                        "Stopped watching {label} after {WATCH_FAILURE_LIMIT} failed reads in a row: {}",
                        explained(&reason)
                    );
                }
                self.reconcile(cx);
                cx.notify();
            }
            bench::WatchChange::Started
            | bench::WatchChange::Updated
            | bench::WatchChange::Backoff
            | bench::WatchChange::Resumed => {
                self.report_period(&key, watch);
                // Known now even before its start answers; a watch nobody
                // wants, such as one a superseded start left, is stopped.
                self.engine_watches.insert(key.clone(), EngineWatch::from(watch));
                if !self.state.watches.is_watched(&key) && !self.starting.contains(&key) {
                    self.reconcile(cx);
                }
            }
        }
    }

    /// Watch samples from the engine: the panel's value, notes, failures
    /// and Traces.
    /// A sample of another epoch, or of a watch replaced since, changes nothing.
    fn engine_samples(&mut self, batch: Samples, cx: &mut Context<Self>) {
        if self.epoch.as_deref() != Some(batch.epoch.as_str()) {
            return;
        }
        let mut charted = Vec::new();
        for sample in batch.samples {
            if sample.source != bench::SampleSource::Watch {
                continue;
            }
            match &self.last_sample {
                Some((epoch, last)) if *epoch == batch.epoch && sample.sequence <= *last => {
                    self.duplicate_samples += 1;
                    continue;
                }
                _ => self.last_sample = Some((batch.epoch.clone(), sample.sequence)),
            }
            let key = watch_key(&sample.instrument, &sample.channel, &sample.quantity);
            let Some(generation) = self.state.watches.generation_of(&key) else {
                continue;
            };
            let current = match self.engine_watches.get(&key) {
                Some(held) => sample.watch_id.as_deref() == Some(held.watch_id.as_str()),
                None => self.starting.contains(&key),
            };
            if !current {
                continue;
            }
            let reading = reading_of(&sample);
            let placement = self.tags.placement(sample.placement_tag.as_deref());
            let result = outcome(&reading);
            self.state.watch_reads += 1;
            let said = reading["message"]
                .as_str()
                .unwrap_or("the instrument did not measure it")
                .to_owned();
            match result {
                Outcome::Failed => {
                    self.state.watch_failures += 1;
                    self.state.failed(&sample.instrument, &sample.channel, said.clone());
                    self.state.note(&key, said);
                }
                Outcome::Unavailable => {
                    self.state.succeeded(&sample.instrument, &sample.channel);
                    self.state.note(&key, said);
                }
                Outcome::Measured => {
                    self.state.succeeded(&sample.instrument, &sample.channel);
                    self.state.notes.remove(&key);
                    let mut kept = reading.clone();
                    kept["_placement"] = placement.clone();
                    self.state.remember_watch_reading(key.clone(), kept);
                    charted.push((reading, placement, Some((key, generation))));
                }
            }
        }
        // Traces takes the batch in one update.
        self.chart_readings(charted, cx);
        self.repaint_soon(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{State, journal};
    use anyhow::Result;
    use serde_json::{Value, json};

    #[test]
    fn observations_never_replace_a_recorded_reading() -> Result<()> {
        let folder = tempfile::tempdir()?;
        journal(
            folder.path(),
            &json!({"id":"test-read","reading":{"value":11.0},"placement_at_request":null}),
        )?;
        assert!(
            journal(
                folder.path(),
                &json!({"id":"test-read","reading":{"value":29.0}})
            )
            .is_err()
        );
        let stored: Value =
            serde_json::from_slice(&std::fs::read(folder.path().join("test-read.json"))?)?;
        assert_eq!(stored["reading"]["value"], 11.);
        assert!(stored["placement_at_request"].is_null());
        Ok(())
    }

    #[test]
    fn reading_times_come_from_the_instruments_rfc_3339_stamp() {
        use super::unix_nanoseconds;
        assert_eq!(
            unix_nanoseconds("2026-11-30T09:01:49.323599+00:00"),
            Some(1_796_029_309_323_599_000)
        );
        assert_eq!(
            unix_nanoseconds("2026-11-30T10:01:49.323599+01:00"),
            unix_nanoseconds("2026-11-30T09:01:49.323599Z")
        );
        assert_eq!(unix_nanoseconds("2026-11-30 09:01:49"), None);
        assert_eq!(unix_nanoseconds(""), None);
    }

    #[test]
    fn a_discovery_stops_only_watches_it_proves_lost_and_may_stop() -> Result<()> {
        use super::{Device, Watch, surviving, watch_key};
        let watch = |instrument: &str, quantity: &str| Watch {
            instrument: instrument.into(),
            resource: "usb".into(),
            channel: "CH1".into(),
            quantity: quantity.into(),
        };
        let devices: Vec<Device> = serde_json::from_value(json!([
            {"id":"scope","label":"Scope","serial":"S1","resource":"tcp-new",
             "channels":[{"id":"CH1","quantities":["frequency","vpp"]}]},
            {"id":"psu","label":"Supply","serial":"P1","resource":"usb",
             "channels":[{"id":"CH1","quantities":["voltage"]}]}
        ]))?;
        let (kept, gone) = surviving(
            vec![
                watch("scope", "frequency"),
                watch("meter", "vrms"),
                watch("scope", "vpp"),
                // The scope no longer offers this quantity on CH1.
                watch("scope", "period"),
            ],
            &devices,
            |_| true,
        );
        let moved = |quantity: &str| Watch {
            resource: "tcp-new".into(),
            ..watch("scope", quantity)
        };
        // A surviving watch reads at the resource it was found at now. The
        // meter did not answer this discovery, which proves nothing: its
        // watch keeps reading until its own failures stop it.
        assert_eq!(kept, [moved("frequency"), watch("meter", "vrms"), moved("vpp")]);
        assert_eq!(gone, [watch("scope", "period")]);
        // A watch someone else started is never stopped by this discovery.
        let (kept, gone) = surviving(vec![watch("scope", "period")], &devices, |_| false);
        assert_eq!(kept, [moved("period")]);
        assert!(gone.is_empty());
        assert_ne!(watch_key("a", "b c", "d"), watch_key("a b", "c", "d"));
        assert_eq!(watch("scope", "vpp").key(), watch_key("scope", "CH1", "vpp"));
        Ok(())
    }

    #[test]
    fn a_series_is_one_unit_at_one_placement_with_a_fixed_label() {
        use super::series_identity;
        let reading = |unit: &str| {
            json!({"instrument":"scope","channel":"CH1","quantity":"vpp","unit":unit})
        };
        let at = |contact: &str, label: &str| {
            json!({"binding":{"tip":{"instance":"controller","contact":contact},"reported_net":null},
                "tip_label":label,"net_label":null})
        };
        let unplaced = json!({"binding":null});
        let identity = |unit: &str, placement: &Value| {
            series_identity("SDS3034X HD", &reading(unit), placement).unwrap_or_default()
        };
        let (at_a, label_a) = identity("V", &at("tp7", "TP7"));
        let (at_b, label_b) = identity("V", &at("tp8", "TP8"));
        let (in_millivolts, _) = identity("mV", &at("tp7", "TP7"));
        let (nowhere, label_nowhere) = identity("V", &unplaced);
        assert_eq!(label_a, "SDS3034X HD CH1 Vpp · TP7");
        assert_eq!(label_b, "SDS3034X HD CH1 Vpp · TP8");
        assert_eq!(label_nowhere, "SDS3034X HD CH1 Vpp");
        // Moving the tip, changing the unit or reading unplaced starts a new series.
        let keys = std::collections::HashSet::from([
            at_a.clone(),
            at_b,
            in_millivolts,
            nowhere,
        ]);
        assert_eq!(keys.len(), 4);
        assert_eq!(identity("V", &at("tp7", "TP7")).0, at_a);
        let net = json!({"binding":{"tip":null,"reported_net":{"instance":"controller","contact":"tp7"}},
            "tip_label":null,"net_label":"Signal X"});
        let (on_net, net_label) = identity("V", &net);
        assert_ne!(on_net, at_a);
        assert_eq!(net_label, "SDS3034X HD CH1 Vpp · net Signal X");
        // Traces names a series by the place and the quantity; the instrument is shown apart.
        let title = |placement: &Value| super::series_title(&reading("V"), placement).unwrap_or_default();
        assert_eq!(title(&at("tp7", "TP7")), "TP7 Vpp");
        assert_eq!(title(&net), "net Signal X Vpp");
        assert_eq!(title(&json!({"binding":null,"test_point":{"id":"tp-1","label":"DSHOT1"}})), "DSHOT1 Vpp");
        assert_eq!(title(&unplaced), "CH1 Vpp");
    }

    #[test]
    fn a_channel_shows_its_own_newest_reading() {
        use super::latest_reading;
        use std::collections::VecDeque;
        let reading = |channel: &str, value: f64| {
            json!({"reading":{"instrument":"scope","channel":channel,"quantity":"frequency",
                "value":value,"unit":"Hz","observed_at":"2026-11-30T12:04:31.250Z"}})
        };
        let history = VecDeque::from([
            reading("CH1", 10.),
            reading("CH2", 20.),
            reading("CH1", 11.),
        ]);
        let utc = Some(time::UtcOffset::UTC);
        let latest =
            |instrument: &str, channel: &str| latest_reading(&history, [], instrument, channel, utc);
        assert_eq!(
            latest("scope", "CH1").as_deref(),
            Some("11 Hz · Frequency · 12:04:31")
        );
        assert_eq!(
            latest("scope", "CH2").as_deref(),
            Some("20 Hz · Frequency · 12:04:31")
        );
        assert!(latest("scope", "CH3").is_none());
        assert!(latest("other", "CH1").is_none());
        // A newer watch reading of the channel wins over the observation.
        let watched = json!({"instrument":"scope","channel":"CH1","quantity":"vpp",
            "value":3.3,"unit":"V","observed_at":"2026-11-30T12:05:00Z"});
        assert_eq!(
            latest_reading(&history, [&watched], "scope", "CH1", utc).as_deref(),
            Some("3.3 V · Vpp · 12:05:00")
        );
    }

    #[test]
    fn reading_times_show_in_local_time_or_say_utc() -> Result<()> {
        use super::clock_label;
        let stamp = "2026-11-30T10:11:23.042662+00:00";
        let mountain = time::UtcOffset::from_hms(-6, 0, 0)?;
        assert_eq!(clock_label(stamp, Some(mountain)), "04:11:23");
        assert_eq!(clock_label(stamp, None), "10:11:23 UTC");
        assert_eq!(clock_label("yesterday", Some(mountain)), "yesterday");
        Ok(())
    }

    #[test]
    fn the_status_after_a_read_is_one_plain_line() {
        use super::measure_status;
        let utc = Some(time::UtcOffset::UTC);
        let reading = json!({"channel":"CH1","quantity":"frequency","value":12.5,"unit":"kHz",
            "observed_at":"2026-11-30T10:11:08.042662+00:00"});
        let at_tip = json!({"tip_label":"TP7","net_label":null});
        assert_eq!(
            measure_status(&reading, &at_tip, utc),
            "CH1 Frequency: 12.5 kHz · TP7 · 10:11:08"
        );
        let empty = json!({"channel":"CH1","quantity":"frequency","value":null,
            "observed_at":"2026-11-30T10:11:08.042662+00:00"});
        assert_eq!(
            measure_status(&empty, &Value::Null, utc),
            "CH1 Frequency: no reading · tip not placed · 10:11:08"
        );
    }

    #[test]
    fn the_model_is_named_without_its_manufacturer() {
        use super::{model_from_id, quantity_label};
        assert_eq!(
            model_from_id("oscilloscope/Siglent%20Technologies/SDS3034X%20HD/SDS3HA0Q800623")
                .as_deref(),
            Some("SDS3034X HD")
        );
        assert_eq!(model_from_id("scope"), None);
        for (quantity, shown) in [
            ("frequency", "Frequency"),
            ("period", "Period"),
            ("vpp", "Vpp"),
            ("vrms", "Vrms"),
        ] {
            assert_eq!(quantity_label(quantity), shown);
        }
    }

    #[test]
    fn watch_readings_never_push_observations_out_of_the_agent_history() -> Result<()> {
        let mut state = State::default();
        state.remember_observation(json!({"id":"manual","journal_status":"saved"}));
        for number in 0..200 {
            state.remember_watch_reading(
                super::watch_key("scope", "CH1", "frequency"),
                json!({"value": number}),
            );
        }
        let page = state.observation_page(0, 8)?;
        assert_eq!(page["rows"], json!([{"id":"manual","journal_status":"saved"}]));
        assert_eq!(state.watch_readings.len(), 1);
        Ok(())
    }

    #[test]
    fn a_time_stamp_past_the_supported_range_says_so() {
        use super::{stamp_problem, unix_nanoseconds};
        let far = "9999-12-31T23:59:59Z";
        assert_eq!(unix_nanoseconds(far), None);
        assert_eq!(stamp_problem(far), "is outside the supported range");
        assert_eq!(stamp_problem("noon"), "is not an RFC 3339 time stamp");
    }

    fn bench_with_scope() -> Result<State> {
        use super::Device;
        let mut state = State::default();
        state.devices = serde_json::from_value::<Vec<Device>>(json!([
            {"id":"scope","label":"Scope","serial":"S1","resource":"tcp",
             "channels":[{"id":"CH1","quantities":["vpp","frequency"]},{"id":"CH2","quantities":["vpp"]}]}
        ]))?;
        Ok(state)
    }

    #[test]
    fn an_agent_stops_and_releases_only_the_watches_it_started() -> Result<()> {
        use super::{Requester, watch_key};
        let mut state = bench_with_scope()?;
        let engineer = Requester::Engineer;
        let agent = Requester::Agent("conversation-a".into());
        let other = Requester::Agent("conversation-b".into());
        assert!(state.watch_as("scope", "CH1", "vpp", engineer.clone()).is_ok());
        assert!(state.watch_as("scope", "CH1", "frequency", agent.clone()).is_ok());
        assert!(state.watch_as("scope", "CH2", "vpp", other.clone()).is_ok());
        // Asking again for a running watch keeps who started it.
        assert!(state.watch_as("scope", "CH1", "vpp", agent.clone()).is_ok());
        assert_eq!(state.requesters.get(&watch_key("scope", "CH1", "vpp")), Some(&engineer));
        // Only what discovery offers can be watched.
        assert!(state.watch_as("scope", "CH2", "frequency", agent.clone()).is_err());
        assert!(state.watch_as("meter", "CH1", "vpp", agent.clone()).is_err());
        let engineers = watch_key("scope", "CH1", "vpp");
        let refusal = state.may_stop(&engineers, &agent).err().unwrap_or_default();
        assert!(refusal.contains("Ask the engineer"));
        assert!(state.may_stop(&watch_key("scope", "CH2", "vpp"), &agent).is_err());
        assert!(state.may_stop(&watch_key("scope", "CH1", "frequency"), &agent).is_ok());
        assert!(state.may_stop(&engineers, &engineer).is_ok());
        assert!(state.may_stop(&watch_key("scope", "CH1", "frequency"), &engineer).is_ok());
        // Release stops this conversation's watches and keeps the others.
        assert_eq!(state.release_for("conversation-a", "scope"), (1, 2));
        assert!(state.watches.is_watched(&engineers));
        assert!(!state.watches.is_watched(&watch_key("scope", "CH1", "frequency")));
        assert_eq!(state.release_for("conversation-a", "scope"), (0, 2));
        Ok(())
    }

    #[test]
    fn a_conversations_watches_are_found_for_cleanup_and_forgotten_once_stopped() -> Result<()> {
        use super::{Requester, watch_key};
        let mut state = bench_with_scope()?;
        assert!(state.watch_as("scope", "CH1", "vpp", Requester::Agent("ended".into())).is_ok());
        assert!(state.watch_as("scope", "CH2", "vpp", Requester::Agent("ended".into())).is_ok());
        assert!(state.watch_as("scope", "CH1", "frequency", Requester::Engineer).is_ok());
        let mut keys = state.started_by("ended");
        keys.sort();
        assert_eq!(keys, [watch_key("scope", "CH1", "vpp"), watch_key("scope", "CH2", "vpp")]);
        for key in &keys {
            state.watches.stop_watch(key);
        }
        state.note(&watch_key("scope", "CH1", "vpp"), "no signal".into());
        state.forget_stopped();
        assert!(state.started_by("ended").is_empty());
        assert!(state.notes.is_empty());
        assert_eq!(state.requesters.len(), 1);
        Ok(())
    }

    #[test]
    fn stopping_a_channel_or_an_instrument_leaves_the_other_watches() {
        use super::watch_key;
        let mut state = State::default();
        for (instrument, channel, quantity) in [
            ("scope", "CH1", "vpp"),
            ("scope", "CH1", "frequency"),
            ("scope", "CH2", "vpp"),
            ("meter", "A", "vrms"),
        ] {
            assert!(
                state
                    .watches
                    .start_watch(instrument, "usb", channel, quantity)
                    .is_ok()
            );
        }
        let stopped = state.stop_where(|watch| watch.instrument == "scope" && watch.channel == "CH1");
        assert_eq!(stopped.len(), 2);
        assert!(state.watches.is_watched(&watch_key("scope", "CH2", "vpp")));
        assert!(state.watches.is_watched(&watch_key("meter", "A", "vrms")));
        let stopped = state.stop_where(|watch| watch.instrument == "meter");
        assert_eq!(stopped.len(), 1);
        assert_eq!(state.watches.watches().len(), 1);
    }

    #[test]
    fn the_snapshot_names_each_instruments_state_and_latest_values() -> Result<()> {
        use super::{Device, InstrumentState, Watch};
        let mut state = State::default();
        state.devices = serde_json::from_value::<Vec<Device>>(json!([
            {"id":"scope","label":"Scope","model":"SDS","serial":"S1","resource":"tcp",
             "channels":[{"id":"CH1","quantities":["frequency","vpp"]}]},
            {"id":"meter","label":"Meter","serial":"M1","resource":"usb",
             "channels":[{"id":"A","quantities":["vrms"]}]}
        ]))?;
        state.watches.adopt(vec![Watch {
            instrument: "scope".into(),
            resource: "tcp".into(),
            channel: "CH1".into(),
            quantity: "vpp".into(),
        }]);
        state.remember_observation(json!({"reading":{"instrument":"scope","channel":"CH1",
            "quantity":"frequency","value":12.5,"unit":"kHz","observed_at":"2026-11-30T10:11:08Z"}}));
        state.failed("meter", "A", "no answer".into());
        let snapshot = state.snapshot();
        let [scope, meter] = snapshot.instruments.as_slice() else {
            anyhow::bail!("two instruments expected");
        };
        // A watch with no connection held yet is not measuring.
        assert_eq!(scope.state, InstrumentState::Identified);
        assert_eq!(meter.state, InstrumentState::Failing("no answer".into()));
        assert_eq!(state.instrument_state("gone"), InstrumentState::NotDiscovered);
        let channel = &scope.channels[0];
        let frequency = &channel.quantities[0];
        assert!(!frequency.watched);
        assert_eq!(frequency.label, "Frequency");
        let latest = frequency.latest.as_ref().map(|latest| (latest.value, latest.unit.as_str()));
        assert_eq!(latest, Some((Some(12.5), "kHz")));
        assert!(frequency.latest.as_ref().is_some_and(|latest| latest.age.is_some()));
        assert!(channel.quantities[1].watched);
        assert!(channel.quantities[1].latest.is_none());
        assert!(channel.latest_line.is_some());
        assert!(snapshot.watching.is_some());
        Ok(())
    }

    #[test]
    fn a_physical_series_belongs_to_the_document_it_was_read_in() {
        use super::series_identity;
        let reading = json!({"instrument":"scope","channel":"CH1","quantity":"vpp","unit":"V"});
        let at = |document: &str, label: &str| {
            json!({"binding":{"tip":{"instance":"controller","contact":"tp7"},"reported_net":null},
                "tip_label":label,"net_label":null,"document":{"document_session":document}})
        };
        let first = series_identity("SDS", &reading, &at("first", "TP7")).unwrap_or_default();
        let second = series_identity("SDS", &reading, &at("second", "Rail")).unwrap_or_default();
        assert_ne!(first.0, second.0, "the same occurrence and contact in another graph is another series");
        assert_eq!(second.1, "SDS CH1 Vpp · Rail");
    }

    #[test]
    fn the_engineer_takes_over_a_watch_an_agent_started() -> Result<()> {
        use super::{Requester, watch_key};
        let mut state = bench_with_scope()?;
        let key = watch_key("scope", "CH1", "vpp");
        assert!(state.watch_as("scope", "CH1", "vpp", Requester::Agent("conversation".into())).is_ok());
        assert!(state.watch_as("scope", "CH1", "vpp", Requester::Engineer).is_ok());
        assert_eq!(state.requesters.get(&key), Some(&Requester::Engineer));
        // The conversation ending no longer finds it.
        assert!(state.started_by("conversation").is_empty());
        Ok(())
    }

    #[test]
    fn a_new_watch_clears_the_line_that_said_the_views_had_closed_them() -> Result<()> {
        use super::{Requester, VIEWS_CLOSED};
        let mut state = bench_with_scope()?;
        state.status = VIEWS_CLOSED.into();
        assert!(state.watch_as("scope", "CH1", "vpp", Requester::Engineer).is_ok());
        assert!(state.status.is_empty());
        state.status = "3 identified".into();
        assert!(state.watch_as("scope", "CH2", "vpp", Requester::Engineer).is_ok());
        assert_eq!(state.status, "3 identified");
        Ok(())
    }

    #[test]
    fn a_failure_that_names_another_holder_says_so() {
        use super::explained;
        assert!(explained("VISA resource busy").starts_with("Another program or Studio window holds this instrument"));
        assert_eq!(explained("no signal"), "no signal");
    }

    #[cfg(feature = "automation")]
    mod live {
        use super::super::{BenchGraph, BenchRuntime, Placement, Requester, watch_key};
        use gpui::{App, AppContext as _, Entity, TestAppContext};
        use serde_json::{Value, json};
        use std::{cell::RefCell, rc::Rc, sync::Arc};

        fn devices() -> Value {
            json!([
                {"id":"scope","label":"Scope","model":"SDS","serial":"S1","resource":"tcp",
                 "channels":[{"id":"CH1","quantities":["vpp","frequency"]}]},
                {"id":"meter","label":"Meter","model":"SDM","serial":"M1","resource":"usb",
                 "channels":[{"id":"A","quantities":["vrms"]}]}
            ])
        }

        fn reading(instrument: &str, channel: &str, quantity: &str) -> Value {
            json!({"schema":"bkpt.bench/1","status":"measured","instrument":instrument,"channel":channel,
                "quantity":quantity,"value":1.5,"unit":"V","observed_at":"2026-11-30T10:11:08Z"})
        }

        /// The bench of a project, with no engine yet and a journal folder
        /// of its own.
        struct Bench {
            bench: Entity<BenchRuntime>,
            _debugger: Entity<bkpt_debug_ui::DebugWorkspace>,
            _journal: tempfile::TempDir,
        }

        fn bench(cx: &mut TestAppContext) -> Bench {
            let debugger = cx.new(|_| bkpt_debug_ui::DebugWorkspace::new());
            let journal = tempfile::tempdir().expect("a journal folder");
            let folder = journal.path().to_path_buf();
            let debuggers = Rc::new(RefCell::new(vec![debugger.downgrade()]));
            let bench = cx.new(|cx| {
                let mut bench = BenchRuntime::new(debuggers, cx);
                // Never a real engine: the engine tests install their fake one.
                bench.backend = super::super::Backend::Starting;
                bench.state.devices = serde_json::from_value(devices()).unwrap_or_default();
                bench.observations = folder;
                bench
            });
            Bench { bench, _debugger: debugger, _journal: journal }
        }

        /// A graph whose channel moves between test points as the test says.
        struct Graph(Rc<RefCell<String>>);

        impl BenchGraph for Graph {
            fn opening(&self, _: &App) -> bool {
                false
            }

            fn placement(&self, _: &str, _: &str, _: &App) -> Option<Placement> {
                let point = self.0.borrow().clone();
                Some(Box::new(move || Ok(json!({"test_point": {"id": point}}))))
            }

            fn placement_revision(&self, _: &App) -> u64 {
                self.0.borrow().len() as u64 + u64::from(self.0.borrow().bytes().last().unwrap_or_default())
            }

            fn instrument_label(&self, _: &str, _: &App) -> Option<String> {
                None
            }
        }

        #[gpui::test]
        async fn an_agent_discovery_keeps_the_engineers_watch_and_the_engineers_discovery_does_not(cx: &mut TestAppContext) {
            // The scope answers, but no longer offers vpp on CH1.
            let partial = json!({"schema":"bkpt.bench/1","instruments":[
                {"id":"scope","label":"Scope","model":"SDS","serial":"S1","resource":"tcp",
                 "channels":[{"id":"CH1","quantities":["frequency"]}]}],"issues":[{"resource":"tcp","message":"slow"}]});
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            let key = watch_key("scope", "CH1", "vpp");
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            started(&mut commands, cx, "w1", None);
            let asked = bench
                .update(cx, |bench, cx| bench.agent_request("conversation", vec!["bench".into(), "discover".into()], Arc::default(), cx))
                .expect("discover is admitted");
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            assert!(matches!(request, EngineRequest::Discover), "a discovery, not {request:?}");
            answer.send(Ok(partial.clone())).ok();
            cx.run_until_parked();
            assert!(asked.await.is_ok());
            assert!(bench.read_with(cx, |bench, _| bench.state.watches.is_watched(&key)));
            // The engineer's own discovery may stop it: it was proven lost.
            bench.update(cx, |bench, cx| bench.discover(cx));
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            assert!(matches!(request, EngineRequest::Discover), "a discovery, not {request:?}");
            answer.send(Ok(partial)).ok();
            cx.run_until_parked();
            assert!(!bench.read_with(cx, |bench, _| bench.state.watches.is_watched(&key)));
        }

        #[gpui::test]
        async fn the_engineers_controls_win_over_an_agents_watch(cx: &mut TestAppContext) {
            // The workspace and the journal folder live as long as the test.
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let vpp = watch_key("scope", "CH1", "vpp");
            let frequency = watch_key("scope", "CH1", "frequency");
            bench.update(cx, |bench, cx| {
                assert!(bench.agent_watch_start("conversation", "scope", "CH1", "vpp", cx).is_ok());
                assert!(bench.agent_watch_start("conversation", "scope", "CH1", "frequency", cx).is_ok());
                // A running chip stops its watch even when the engineer never chose it.
                bench.toggle_quantity("scope", "CH1", "frequency", cx);
                assert!(!bench.state.watches.is_watched(&frequency));
                // Start on the channel takes the agent's watch over.
                bench.state.selected.insert(("scope".into(), "CH1".into()), vec!["vpp".into()]);
                bench.start_channel("scope", "CH1", cx);
                bench.conversation_ended("conversation", cx);
                assert!(bench.state.watches.is_watched(&vpp));
                // An agent release with nothing of its own lets nothing go.
                let released = bench.agent_release("conversation", "scope", cx).unwrap_or_default();
                assert_eq!(released["released"], false);
                assert!(bench.state.watches.is_watched(&vpp));
            });
        }

        #[gpui::test]
        async fn the_interval_and_chosen_quantities_survive_a_restart(cx: &mut TestAppContext) {
            let before = bench(cx);
            let saved = before.bench.update(cx, |bench, cx| {
                let generation = bench.preferences_generation();
                bench.set_interval(200, cx);
                bench.toggle_quantity("scope", "CH1", "frequency", cx);
                assert_eq!(bench.preferences_generation(), generation + 2);
                bench.preferences()
            });
            let saved: (u64, std::collections::BTreeMap<String, std::collections::BTreeMap<String, Vec<String>>>) =
                serde_json::from_value(json!(saved)).expect("the preferences as JSON");
            let after = bench(cx);
            after.bench.update(cx, |bench, cx| {
                assert_eq!(bench.state.selected_quantities("scope", "CH1"), ["vpp"]);
                let generation = bench.preferences_generation();
                bench.restore_preferences(saved.0, &saved.1, cx);
                assert_eq!(bench.preferences_generation(), generation, "a restore is no change to save");
                assert_eq!(bench.state.watches.interval_milliseconds(), 200);
                assert_eq!(bench.state.selected_quantities("scope", "CH1"), ["vpp", "frequency"]);
                let shown = bench.snapshot();
                let chosen: Vec<&str> = shown.instruments[0].channels[0]
                    .quantities
                    .iter()
                    .filter(|quantity| quantity.selected)
                    .map(|quantity| quantity.id.as_str())
                    .collect();
                assert_eq!(chosen, ["vpp", "frequency"]);
                assert_eq!(bench.preferences(), saved);
                bench.restore_preferences(7, &saved.1, cx);
                assert_eq!(bench.state.watches.interval_milliseconds(), 200, "not one of the choices");
            });
        }

        #[gpui::test]
        async fn a_restored_quantity_the_channel_no_longer_offers_is_ignored(cx: &mut TestAppContext) {
            let setup = bench(cx);
            setup.bench.update(cx, |bench, cx| {
                let chosen: std::collections::BTreeMap<String, std::collections::BTreeMap<String, Vec<String>>> =
                    serde_json::from_value(json!({
                        "scope": {"CH1": ["period", "frequency"]},
                        "meter": {"A": ["period"]}
                    }))
                    .expect("chosen quantities");
                bench.restore_preferences(500, &chosen, cx);
                assert_eq!(bench.state.selected_quantities("scope", "CH1"), ["frequency"]);
                assert_eq!(bench.state.selected_quantities("meter", "A"), ["vrms"], "the first offered, as before");
                bench.start_channel("scope", "CH1", cx);
                assert!(bench.state.watches.is_watched(&watch_key("scope", "CH1", "frequency")));
                assert!(!bench.state.watches.is_watched(&watch_key("scope", "CH1", "period")));
            });
        }

        #[gpui::test]
        async fn an_empty_choice_stays_empty_and_one_total_limit_holds(cx: &mut TestAppContext) {
            use super::super::CHOSEN_LIMIT;
            use std::collections::BTreeMap;
            let setup = bench(cx);
            setup.bench.update(cx, |bench, cx| {
                let mut chosen: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
                chosen.entry("scope".into()).or_default().insert("CH1".into(), Vec::new());
                bench.restore_preferences(500, &chosen, cx);
                assert!(bench.state.selected_quantities("scope", "CH1").is_empty(), "nothing chosen stays nothing chosen");

                for index in 0..CHOSEN_LIMIT + 1 {
                    chosen.entry(format!("x-{index:03}")).or_default().insert("CH1".into(), vec!["vpp".into()]);
                }
                bench.restore_preferences(500, &chosen, cx);
                let total = |bench: &BenchRuntime| bench.preferences().1.values().map(BTreeMap::len).sum::<usize>();
                assert_eq!(total(bench), CHOSEN_LIMIT, "restore keeps the limit");
                bench.toggle_quantity("meter", "A", "vrms", cx);
                assert_eq!(total(bench), CHOSEN_LIMIT, "a choice over the limit is not kept");
                bench.toggle_quantity("scope", "CH1", "vpp", cx);
                assert_eq!(bench.state.selected_quantities("scope", "CH1"), ["vpp"], "a channel already kept may change");
                assert_eq!(total(bench), CHOSEN_LIMIT);
            });
        }

        #[gpui::test]
        async fn a_marker_value_belongs_to_its_point_and_document(cx: &mut TestAppContext) {
            // The workspace and the journal folder live as long as the test.
            let setup = bench(cx);
            let bench = setup.bench.clone();
            bench.update(cx, |bench, _| {
                let mut taken = reading("scope", "CH1", "vpp");
                taken["_placement"] = json!({"test_point": {"id": "tp-a"}, "document": {"document_session": "one"}});
                bench.state.watch_readings.insert(watch_key("scope", "CH1", "vpp"), taken);
                assert_eq!(bench.latest_value_on("scope", "CH1", "tp-a", "one").as_deref(), Some("1.5 V"));
                assert!(bench.latest_value_on("scope", "CH1", "tp-b", "one").is_none(), "moved to another point");
                assert!(bench.latest_value_on("scope", "CH1", "tp-a", "two").is_none(), "another graph");
            });
        }

        use super::super::{Backend, Pending};
        use crate::bench_engine::{
            BenchEngine, Command, EngineError, Request as EngineRequest, Samples, Timing, Update,
            tests::{FakeSpawner, Requests},
        };
        use bkpt_protocol::bench;
        use std::time::Duration;
        use tokio::sync::mpsc::Receiver;

        fn engine_watch(watch_id: &str, quantity: &str, tag: Option<&str>, period: Option<f64>, state: &str) -> Value {
            json!({"watch_id":watch_id,"revision":1,"instrument":"scope","resource":"tcp","channel":"CH1",
                "quantity":quantity,"interval_ms":crate::bench_schedule::DEFAULT_WATCH_INTERVAL,"state":state,"placement_tag":tag,
                "requester":{"kind":"human","id":"engineer"},
                "samples":2,"last_sequence":2,"consecutive_failures":0,"failure_limit":3,
                "last_error":if state == "failed" { json!("VISA timeout") } else { Value::Null },
                "reached_period_ms":period,"behind":false,"next_due_in_ms":100})
        }

        fn engine_sample(sequence: u64, quantity: &str, watch_id: &str, tag: Option<String>) -> bench::Sample {
            let mut sample = crate::bench_engine::tests::sample(sequence, "p0");
            sample["quantity"] = json!(quantity);
            sample["watch_id"] = json!(watch_id);
            sample["placement_tag"] = json!(tag);
            serde_json::from_value(sample).expect("a sample")
        }

        fn batch(epoch: &str, samples: Vec<bench::Sample>) -> Samples {
            Samples { epoch: epoch.into(), samples }
        }

        fn ready(epoch: &str, watches: Value) -> Update {
            Update::Ready { epoch: epoch.into(), pid: Some(1), program: Default::default(), status: json!({"bench_epoch": epoch, "watches": watches}) }
        }

        /// The owner on a fake engine the test answers, already decided.
        fn on_engine(cx: &mut TestAppContext, point: &Rc<RefCell<String>>) -> (Bench, Receiver<Command>) {
            let setup = bench(cx);
            let (engine, commands) = BenchEngine::fake();
            setup.bench.update(cx, |bench, cx| {
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                bench.attach_graph(Box::new(Graph(point.clone())));
                bench.engine_update(ready("e1", json!([])), cx);
            });
            (setup, commands)
        }

        type Reply = futures::channel::oneshot::Sender<Result<Value, EngineError>>;

        /// The next request the owner sent, with where to answer it.
        fn next(commands: &mut Receiver<Command>) -> (EngineRequest, Reply) {
            loop {
                match commands.try_recv() {
                    Ok(Command::Request(EngineRequest::Status, _)) => continue,
                    Ok(Command::Request(request, answer)) => return (request, answer),
                    Ok(_) => continue,
                    Err(error) => panic!("no request: {error}"),
                }
            }
        }

        fn nothing_sent(commands: &mut Receiver<Command>) -> bool {
            loop {
                match commands.try_recv() {
                    Ok(Command::Request(EngineRequest::Status, _)) => continue,
                    Ok(Command::Request(request, _)) => panic!("unexpected request {request:?}"),
                    Ok(_) => continue,
                    Err(_) => return true,
                }
            }
        }

        fn started(commands: &mut Receiver<Command>, cx: &mut TestAppContext, watch_id: &str, period: Option<f64>) -> bench::WatchStart {
            cx.run_until_parked();
            let (request, answer) = next(commands);
            let EngineRequest::WatchStart(start) = request else { panic!("a watch start, not {request:?}") };
            let mut watch = engine_watch(watch_id, &start.quantity, start.placement_tag.as_deref(), period, "scheduled");
            watch["requester"] = json!(start.requester);
            answer.send(Ok(json!({"created": true, "watch": watch}))).ok();
            cx.run_until_parked();
            start
        }

        #[gpui::test]
        async fn the_engine_watches_carry_their_placement_and_requester_and_a_moved_lead_gets_a_new_tag(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            let key = watch_key("scope", "CH1", "vpp");
            bench.update(cx, |bench, cx| {
                assert_eq!(bench.state.status, "Bench instruments run in the Toolkit engine.");
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            let first = started(&mut commands, cx, "w1", Some(120.));
            assert_eq!((first.interval_ms, first.failure_limit), (100, 3));
            assert_eq!(first.requester.as_ref().map(|requester| (requester.kind, requester.id.as_str())), Some((bench::RequesterKind::Human, "engineer")));
            bench.read_with(cx, |bench, _| {
                // The watching line and the chip's period come from the engine.
                let snapshot = bench.snapshot();
                assert_eq!(snapshot.watching.as_deref(), Some("Watching 1 reading every 0.1 s"));
                let quantity = &snapshot.instruments[0].channels[0].quantities[0];
                assert_eq!(quantity.period, Some(Duration::from_millis(120)));
                assert_eq!(snapshot.instruments[0].state, super::super::InstrumentState::Measuring);
            });
            // A sample resolves its tag to the snapshot taken when the watch started.
            bench.update(cx, |bench, cx| bench.engine_samples(batch("e1", vec![engine_sample(1, "vpp", "w1", first.placement_tag.clone())]), cx));
            bench.read_with(cx, |bench, _| {
                assert_eq!(bench.state.watch_readings[&key]["_placement"]["test_point"]["id"], "tp-a");
            });
            // Moving the lead starts the same watch again with a new tag; an
            // earlier sample keeps the old placement.
            *point.borrow_mut() = "tp-bb".to_owned();
            bench.update(cx, |bench, cx| bench.reconcile(cx));
            let moved = started(&mut commands, cx, "w1", Some(120.));
            assert_ne!(moved.placement_tag, first.placement_tag);
            bench.update(cx, |bench, cx| {
                bench.engine_samples(batch("e1", vec![engine_sample(2, "vpp", "w1", first.placement_tag.clone())]), cx);
                assert_eq!(bench.state.watch_readings[&key]["_placement"]["test_point"]["id"], "tp-a");
                bench.engine_samples(batch("e1", vec![engine_sample(3, "vpp", "w1", moved.placement_tag.clone())]), cx);
                assert_eq!(bench.state.watch_readings[&key]["_placement"]["test_point"]["id"], "tp-bb");
                // Stopping the channel stops the engine's watch by its id.
                bench.stop_channel("scope", "CH1", cx);
            });
            cx.run_until_parked();
            let (request, _) = next(&mut commands);
            let EngineRequest::WatchStop(stop) = request else { panic!("a watch stop") };
            assert_eq!(stop.watch_id.as_deref(), Some("w1"));
        }

        #[gpui::test]
        async fn a_stop_the_engine_did_not_take_keeps_the_watch_until_it_is_confirmed_gone(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            let key = watch_key("scope", "CH1", "vpp");
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            started(&mut commands, cx, "w1", None);
            bench.update(cx, |bench, cx| bench.stop_channel("scope", "CH1", cx));
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            assert!(matches!(request, EngineRequest::WatchStop(_)));
            answer.send(Err(EngineError::new("busy", "The bench engine has too many requests waiting"))).ok();
            cx.run_until_parked();
            bench.read_with(cx, |bench, _| assert!(bench.engine_watches.contains_key(&key), "still held: not forgotten"));
            // The retry stops it; an engine that no longer knows it confirms it gone.
            cx.executor().advance_clock(Duration::from_secs(3));
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            assert!(matches!(request, EngineRequest::WatchStop(_)));
            answer.send(Err(EngineError::new("unknown_watch", "no such watch"))).ok();
            cx.run_until_parked();
            bench.read_with(cx, |bench, _| {
                assert!(!bench.engine_watches.contains_key(&key));
                assert!(bench.state.requesters.is_empty(), "who started it is forgotten once it stopped");
            });
        }

        #[gpui::test]
        async fn a_start_never_leaves_after_its_watch_stopped_or_its_engine_was_replaced(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            // Stopped while its placement is still being described.
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
                bench.state.watches.stop_watch(&watch_key("scope", "CH1", "vpp"));
            });
            cx.run_until_parked();
            assert!(nothing_sent(&mut commands));
            // The engine replaced meanwhile: the start belongs to the old one.
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
                bench.engine_update(Update::Stopped { message: "ended".into(), restarting_in: Some(Duration::from_secs(1)) }, cx);
            });
            cx.run_until_parked();
            assert!(nothing_sent(&mut commands));
            // The new engine starts it once, and stops one it holds that nobody wants.
            let unknown = engine_watch("e2-w7", "frequency", None, None, "scheduled");
            bench.update(cx, |bench, cx| bench.engine_update(ready("e2", json!([unknown])), cx));
            cx.run_until_parked();
            let mut started_vpp = 0;
            let mut stopped = Vec::new();
            while let Ok(command) = commands.try_recv() {
                match command {
                    Command::Request(EngineRequest::WatchStart(start), _) => {
                        assert_eq!(start.quantity, "vpp");
                        started_vpp += 1;
                    }
                    Command::Request(EngineRequest::WatchStop(stop), _) => stopped.extend(stop.watch_id),
                    _ => {}
                }
            }
            assert_eq!(started_vpp, 1);
            assert_eq!(stopped, ["e2-w7"]);
        }

        #[gpui::test]
        async fn an_engineer_takeover_restarts_the_engine_watch_as_the_engineers(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            bench.update(cx, |bench, cx| {
                let answer = bench.agent_watch_start("conversation", "scope", "CH1", "vpp", cx).unwrap_or_default();
                assert_eq!(answer["started_by"], "this conversation");
            });
            let agent = started(&mut commands, cx, "w1", None);
            assert_eq!(agent.requester.as_ref().map(|requester| requester.kind), Some(bench::RequesterKind::Agent));
            bench.update(cx, |bench, cx| {
                bench.state.selected.insert(("scope".into(), "CH1".into()), vec!["vpp".into()]);
                bench.start_channel("scope", "CH1", cx);
            });
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            let EngineRequest::WatchStop(stop) = request else { panic!("the agent's engine watch stops first") };
            assert_eq!(stop.watch_id.as_deref(), Some("w1"));
            answer.send(Ok(json!({"stopped": []}))).ok();
            let engineer = started(&mut commands, cx, "w2", None);
            assert_eq!(engineer.requester.as_ref().map(|requester| requester.kind), Some(bench::RequesterKind::Human));
            bench.update(cx, |bench, cx| {
                // A second conversation is told who really owns it.
                let answer = bench.agent_watch_start("other", "scope", "CH1", "vpp", cx).unwrap_or_default();
                assert_eq!(answer["started_by"], "engineer");
            });
        }

        #[gpui::test]
        async fn a_busy_engine_start_is_tried_again_and_a_refusal_stops_only_its_own_watch(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            let key = watch_key("scope", "CH1", "vpp");
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            cx.run_until_parked();
            let (_, answer) = next(&mut commands);
            answer.send(Err(EngineError::new("bench_busy", "8 jobs wait"))).ok();
            cx.run_until_parked();
            bench.read_with(cx, |bench, _| assert!(bench.state.watches.is_watched(&key), "kept after a busy engine"));
            cx.executor().advance_clock(Duration::from_secs(3));
            cx.run_until_parked();
            let (_, answer) = next(&mut commands);
            answer.send(Err(EngineError::new("bench_rejected", "no such quantity"))).ok();
            cx.run_until_parked();
            bench.read_with(cx, |bench, _| {
                assert!(!bench.state.watches.is_watched(&key));
                assert!(bench.state.status.contains("no such quantity"), "{}", bench.state.status);
            });
        }

        #[gpui::test]
        async fn an_agent_release_leaves_a_shared_address_held_for_the_other_watches(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            bench.update(cx, |bench, cx| {
                // Discovery found the same address under a second id.
                let mut devices: Vec<Value> = serde_json::from_value(devices()).unwrap_or_default();
                devices.push(json!({"id":"scope-b","label":"Scope B","model":"SDS","serial":"S2","resource":"tcp",
                    "channels":[{"id":"CH1","quantities":["vpp"]}]}));
                bench.state.devices = serde_json::from_value(json!(devices)).unwrap_or_default();
                bench.watch("scope", "CH1", "vpp");
                assert!(bench.agent_watch_start("conversation", "scope-b", "CH1", "vpp", cx).is_ok());
            });
            cx.run_until_parked();
            while commands.try_recv().is_ok() {}
            bench.update(cx, |bench, cx| {
                let released = bench.agent_release("conversation", "scope-b", cx).unwrap_or_default();
                assert_eq!(released["released"], "held_by_others");
                assert!(bench.state.watches.is_watched(&watch_key("scope", "CH1", "vpp")));
                assert!(!bench.state.watches.is_watched(&watch_key("scope-b", "CH1", "vpp")));
            });
            cx.run_until_parked();
            while let Ok(command) = commands.try_recv() {
                assert!(!matches!(command, Command::Request(EngineRequest::Release(_), _)), "the address is not released");
            }
        }

        #[gpui::test]
        async fn a_sample_of_a_replaced_watch_or_an_old_epoch_changes_nothing_and_duplicates_are_counted(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            let key = watch_key("scope", "CH1", "vpp");
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            let start = started(&mut commands, cx, "w2", None);
            bench.update(cx, |bench, cx| {
                bench.engine_samples(batch("e1", vec![engine_sample(4, "vpp", "w1", start.placement_tag.clone())]), cx);
                bench.engine_samples(batch("e0", vec![engine_sample(5, "vpp", "w2", start.placement_tag.clone())]), cx);
                assert!(!bench.state.watch_readings.contains_key(&key));
                bench.engine_samples(batch("e1", vec![engine_sample(6, "vpp", "w2", start.placement_tag.clone())]), cx);
                bench.engine_samples(batch("e1", vec![engine_sample(6, "vpp", "w2", start.placement_tag.clone())]), cx);
                assert!(bench.state.watch_readings.contains_key(&key));
                assert_eq!(bench.duplicate_samples, 1);
                assert_eq!(bench.state.watch_reads, 1);
            });
        }

        #[gpui::test]
        async fn the_last_view_closing_releases_everything_before_any_new_start(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            started(&mut commands, cx, "w1", None);
            bench.update(cx, |bench, cx| bench.views_closed(cx));
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            let EngineRequest::Release(release) = request else { panic!("a full release, not {request:?}") };
            assert!(release.resource.is_none());
            // A watch asked for meanwhile waits for that answer.
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            cx.run_until_parked();
            assert!(nothing_sent(&mut commands));
            answer.send(Ok(json!({"released": ["tcp"], "issues": [], "stopped": []}))).ok();
            started(&mut commands, cx, "w2", None);
        }

        #[gpui::test]
        async fn an_engine_that_never_became_ready_answers_every_waiting_request(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let (engine, _commands) = BenchEngine::fake();
            let (sender, receiver) = futures::channel::oneshot::channel();
            bench.update(cx, |bench, cx| {
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                bench.deferred.push(Pending {
                    args: vec!["bench".into(), "discover".into()],
                    discover: true,
                    cancelled: Arc::default(),
                    sender: Some(sender),
                    requester: Requester::Agent("conversation".into()),
                    placement: None,
                });
                bench.engine_update(Update::NotStarted("The firmware tools for bench instruments are not available".into()), cx);
                assert_eq!(bench.backend, Backend::Undecided, "the next action tries again");
                assert!(bench.engine.is_none());
                assert!(bench.state.status.contains("firmware tools"), "{}", bench.state.status);
            });
            let answer = receiver.await.expect("answered");
            assert!(answer.is_err());
        }

        #[gpui::test]
        async fn cancel_while_the_engine_starts_drops_the_waiting_read(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let (engine, mut commands) = BenchEngine::fake();
            bench.update(cx, |bench, cx| {
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                bench.read_once("scope", "CH1", "vpp", cx);
                assert_eq!(bench.deferred.len(), 1);
                bench.cancel_manual(cx);
                assert!(bench.deferred.is_empty());
                bench.engine_update(ready("e1", json!([])), cx);
            });
            cx.run_until_parked();
            assert!(nothing_sent(&mut commands));
        }

        #[gpui::test]
        async fn each_reading_of_a_read_and_a_read_asked_while_starting_keep_where_the_lead_was(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let (engine, mut commands) = BenchEngine::fake();
            bench.update(cx, |bench, cx| {
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                bench.attach_graph(Box::new(Graph(point.clone())));
                bench.state.selected.insert(("scope".into(), "CH1".into()), vec!["vpp".into(), "frequency".into()]);
                bench.read_channel("scope", "CH1", cx);
            });
            // The lead moves before the engine is ready and before the second reading.
            *point.borrow_mut() = "tp-bb".to_owned();
            bench.update(cx, |bench, cx| bench.engine_update(ready("e1", json!([])), cx));
            for quantity in ["vpp", "frequency"] {
                cx.run_until_parked();
                let (request, answer) = next(&mut commands);
                let EngineRequest::Measure(measure) = request else { panic!("a measure") };
                assert_eq!(measure.quantity, quantity);
                let mut sample = crate::bench_engine::tests::sample(9, "p0");
                sample["source"] = json!("measure");
                sample["watch_id"] = Value::Null;
                sample["quantity"] = json!(quantity);
                sample["placement_tag"] = json!(measure.placement_tag);
                answer.send(Ok(json!({"reading": sample}))).ok();
                cx.run_until_parked();
                bench.read_with(cx, |bench, _| {
                    let record = bench.state.history.back().expect("a journaled reading");
                    assert_eq!(record["placement_at_request"]["test_point"]["id"], "tp-a", "{quantity}");
                });
            }
        }

        #[gpui::test]
        async fn a_watch_at_the_engine_failure_limit_stops_with_the_same_status(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            started(&mut commands, cx, "w1", None);
            bench.update(cx, |bench, cx| {
                let failed: bench::Watch = serde_json::from_value(engine_watch("w1", "vpp", None, None, "failed")).expect("a watch");
                bench.engine_update(Update::Watch { epoch: "e1".into(), change: bench::WatchChange::Failed, watch: failed }, cx);
                assert!(!bench.state.watches.is_watched(&watch_key("scope", "CH1", "vpp")));
                assert!(bench.state.status.contains("after 3 failed reads in a row: VISA timeout"), "{}", bench.state.status);
            });
            cx.run_until_parked();
            let (request, _) = next(&mut commands);
            assert!(matches!(request, EngineRequest::WatchStop(_)), "the engine's failed watch is stopped too");
        }

        #[gpui::test]
        async fn a_manual_read_through_the_engine_is_journaled_with_its_placement(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            bench.update(cx, |bench, cx| bench.read_once("scope", "CH1", "vpp", cx));
            cx.run_until_parked();
            bench.read_with(cx, |bench, _| assert!(bench.snapshot().manual_busy));
            let (request, answer) = next(&mut commands);
            let EngineRequest::Measure(measure) = request else { panic!("a measure") };
            assert_eq!(measure.resource, "tcp");
            let mut sample = crate::bench_engine::tests::sample(5, "p0");
            sample["source"] = json!("measure");
            sample["watch_id"] = Value::Null;
            sample["placement_tag"] = json!(measure.placement_tag);
            answer.send(Ok(json!({"reading": sample}))).ok();
            cx.run_until_parked();
            bench.read_with(cx, |bench, _| {
                let record = bench.state.history.back().expect("a journaled reading");
                assert_eq!(record["placement_at_request"]["test_point"]["id"], "tp-a");
                assert_eq!(record["journal_status"], "saved");
                assert_eq!(record["reading"]["value"], 0.5);
                assert!(!bench.snapshot().manual_busy);
            });
        }

        #[gpui::test]
        async fn an_engine_without_the_bench_family_drops_the_rest_of_a_read(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let (engine, _commands) = BenchEngine::fake();
            setup.bench.update(cx, |bench, cx| {
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                bench.state.selected.insert(("scope".into(), "CH1".into()), vec!["vpp".into(), "frequency".into()]);
                bench.read_channel("scope", "CH1", cx);
                assert_eq!(bench.queued_reads.len(), 1);
                bench.engine_update(Update::Unsupported(crate::bench_engine::NO_INSTRUMENT_SUPPORT.into()), cx);
                assert!(bench.queued_reads.is_empty(), "a later engine never runs the rest of that Read");
                assert!(bench.deferred.is_empty());
            });
        }

        #[gpui::test]
        async fn the_end_of_the_engine_stream_after_unsupported_keeps_the_message(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let (engine, _commands) = BenchEngine::fake();
            let (mut lifecycle, lifecycle_receiver) = futures::channel::mpsc::channel(4);
            let (samples, samples_receiver) = futures::channel::mpsc::channel(4);
            setup.bench.update(cx, |bench, cx| {
                bench.backend = Backend::Undecided;
                let receivers = crate::bench_engine::Receivers { lifecycle: lifecycle_receiver, samples: samples_receiver };
                bench.adopt_engine(engine, receivers, cx);
            });
            lifecycle
                .try_send(Update::Unsupported(crate::bench_engine::NO_INSTRUMENT_SUPPORT.into()))
                .expect("the update is queued");
            drop(lifecycle);
            drop(samples);
            cx.run_until_parked();
            setup.bench.read_with(cx, |bench, _| {
                assert_eq!(
                    bench.state.status,
                    "This Toolkit build has no instrument support. Update the Toolkit. The next action tries again."
                );
            });
        }

        #[gpui::test]
        async fn releasing_during_a_read_never_sends_it_and_says_released_once_free(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            setup.bench.update(cx, |bench, cx| {
                bench.state.selected.insert(("scope".into(), "CH1".into()), vec!["vpp".into(), "frequency".into()]);
                bench.read_channel("scope", "CH1", cx);
                bench.release_instrument("scope", cx);
                assert!(bench.queued_reads.is_empty());
                assert!(bench.state.status.starts_with("Releasing"), "{}", bench.state.status);
            });
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            let EngineRequest::Release(release) = request else { panic!("the release, not {request:?}") };
            assert_eq!(release.resource.as_deref(), Some("tcp"));
            answer.send(Ok(json!({"released": ["tcp"], "issues": [], "stopped": []}))).ok();
            cx.run_until_parked();
            assert!(nothing_sent(&mut commands), "the read under description never reached the instrument");
            setup.bench.read_with(cx, |bench, _| {
                assert!(bench.state.status.starts_with("Released"), "{}", bench.state.status);
                assert!(bench.state.failures.is_empty(), "a released read is no failure");
                assert!(!bench.snapshot().manual_busy);
            });
        }

        #[gpui::test]
        async fn releasing_while_the_engine_starts_drops_the_waiting_read(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let (engine, mut commands) = BenchEngine::fake();
            setup.bench.update(cx, |bench, cx| {
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                bench.read_once("scope", "CH1", "vpp", cx);
                assert_eq!(bench.deferred.len(), 1);
                bench.release_instrument("scope", cx);
                assert!(bench.deferred.is_empty());
                bench.engine_update(ready("e1", json!([])), cx);
            });
            cx.run_until_parked();
            assert!(nothing_sent(&mut commands));
        }

        #[gpui::test]
        async fn an_agent_hears_watching_only_after_the_engine_took_the_watch(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let key = watch_key("scope", "CH1", "vpp");
            let accepted = setup.bench.update(cx, |bench, cx| {
                assert!(bench.agent_watch_start("conversation", "scope", "CH1", "vpp", cx).is_ok());
                bench.watch_accepted(&key, cx)
            });
            started(&mut commands, cx, "w1", None);
            assert!(accepted.await.is_ok());
            // An engine without the bench family refuses it instead.
            let setup = bench(cx);
            let (engine, _commands) = BenchEngine::fake();
            let refused = setup.bench.update(cx, |bench, cx| {
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                assert!(bench.agent_watch_start("conversation", "scope", "CH1", "vpp", cx).is_ok());
                let refused = bench.watch_accepted(&key, cx);
                bench.engine_update(Update::Unsupported(crate::bench_engine::NO_INSTRUMENT_SUPPORT.into()), cx);
                refused
            });
            let answer = refused.await;
            assert!(answer.is_err_and(|message| message.contains("no instrument support")));
        }

        /// A graph document still being recovered.
        struct Opening;

        impl BenchGraph for Opening {
            fn opening(&self, _: &App) -> bool {
                true
            }

            fn placement(&self, _: &str, _: &str, _: &App) -> Option<Placement> {
                None
            }

            fn placement_revision(&self, _: &App) -> u64 {
                0
            }

            fn instrument_label(&self, _: &str, _: &App) -> Option<String> {
                None
            }
        }

        #[gpui::test]
        async fn no_watch_starts_while_the_graph_is_being_recovered(cx: &mut TestAppContext) {
            let setup = bench(cx);
            setup.bench.update(cx, |bench, cx| {
                bench.attach_graph(Box::new(Opening));
                let refusal = bench.agent_watch_start("conversation", "scope", "CH1", "vpp", cx).err().unwrap_or_default();
                assert_eq!(refusal, super::super::OPENING);
                bench.start_channel("scope", "CH1", cx);
                assert_eq!(bench.state.status, super::super::OPENING);
                assert!(bench.state.watches.watches().is_empty());
            });
        }

        #[gpui::test]
        async fn a_discovery_waiting_for_the_engine_is_manual_work_and_asked_once(cx: &mut TestAppContext) {
            let setup = bench(cx);
            setup.bench.update(cx, |bench, cx| {
                bench.discover(cx);
                bench.discover(cx);
                assert_eq!(bench.deferred.len(), 1, "a second click queues nothing more");
                assert!(bench.snapshot().manual_busy, "Cancel is offered, Discover is not");
                bench.cancel_manual(cx);
                assert!(bench.deferred.is_empty());
                assert!(!bench.snapshot().manual_busy);
            });
        }

        #[gpui::test]
        async fn the_agent_status_names_an_idle_or_unavailable_engine(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let (engine, _commands) = BenchEngine::fake();
            setup.bench.update(cx, |bench, cx| {
                bench.backend = Backend::Undecided;
                assert_eq!(bench.agent_status("conversation", 0, 8).2["backend"], "idle");
                bench.engine = Some(engine);
                bench.backend = Backend::Starting;
                bench.engine_status = Some(json!({"bench_epoch": "e0", "held": ["tcp"], "watches": []}));
                assert_eq!(bench.agent_status("conversation", 0, 8).2["backend"], "starting");
                bench.engine_update(Update::Unsupported(crate::bench_engine::NO_INSTRUMENT_SUPPORT.into()), cx);
                let status = bench.agent_status("conversation", 0, 8).2;
                assert_eq!(status["backend"], "unavailable");
                assert!(status["engine"].is_null(), "the old engine's holdings are forgotten");
            });
        }

        #[gpui::test]
        async fn a_start_of_an_earlier_engine_never_drops_the_next_engines_start(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let key = watch_key("scope", "CH1", "vpp");
            setup.bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
                // The engine is replaced while that start still describes its placement.
                bench.engine_update(Update::Stopped { message: "ended".into(), restarting_in: Some(Duration::from_secs(1)) }, cx);
                bench.engine_update(ready("e2", json!([])), cx);
                assert!(bench.starting.contains(&key));
            });
            cx.run_until_parked();
            let (request, _answer) = next(&mut commands);
            assert!(matches!(request, EngineRequest::WatchStart(_)));
            setup.bench.read_with(cx, |bench, _| {
                assert!(bench.starting.contains(&key), "the new engine's start is still on its way");
            });
        }

        #[gpui::test]
        async fn an_engine_without_the_bench_family_says_so_and_answers_every_waiting_request(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let (engine, _commands) = BenchEngine::fake();
            let asked = bench
                .update(cx, |bench, cx| {
                    bench.engine = Some(engine);
                    bench.backend = Backend::Starting;
                    bench.watch("scope", "CH1", "vpp");
                    bench.agent_request("conversation", vec!["bench".into(), "discover".into()], Arc::default(), cx)
                })
                .expect("the discovery waits for the engine");
            bench.update(cx, |bench, cx| {
                assert!(bench.state.status.starts_with("Starting the bench engine"));
                bench.engine_update(Update::Unsupported(crate::bench_engine::NO_INSTRUMENT_SUPPORT.into()), cx);
                assert_eq!(bench.backend, Backend::Undecided, "the next action tries again");
                assert!(bench.engine.is_none());
                let snapshot = bench.snapshot();
                assert_eq!(
                    snapshot.status,
                    "This Toolkit build has no instrument support. Update the Toolkit. The next action tries again."
                );
                assert!(!snapshot.manual_busy, "nothing waits");
                assert!(snapshot.watching.is_none(), "nothing can read the watches");
            });
            cx.run_until_parked();
            let answer = asked.await;
            assert!(answer.is_err_and(|message| message.contains("no instrument support")));
        }

        #[gpui::test]
        async fn a_moved_lead_retags_every_watch_of_its_channel_when_one_update_must_be_retried(cx: &mut TestAppContext) {
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = &setup.bench;
            let answer_start =|request: EngineRequest, answer: Reply| -> bench::WatchStart {
                let EngineRequest::WatchStart(start) = request else { panic!("a watch start, not {request:?}") };
                let watch_id = format!("w-{}", start.quantity);
                let mut watch = engine_watch(&watch_id, &start.quantity, start.placement_tag.as_deref(), None, "scheduled");
                watch["requester"] = json!(start.requester);
                answer.send(Ok(json!({"created": true, "watch": watch}))).ok();
                start
            };
            bench.update(cx, |bench, cx| {
                bench.watch("scope", "CH1", "vpp");
                bench.watch("scope", "CH1", "frequency");
                bench.pump(cx);
            });
            cx.run_until_parked();
            for _ in 0..2 {
                let (request, answer) = next(&mut commands);
                answer_start(request, answer);
            }
            cx.run_until_parked();
            // The lead moves: both watches of the channel get the new place.
            *point.borrow_mut() = "tp-bb".to_owned();
            bench.update(cx, |bench, cx| bench.reconcile(cx));
            cx.run_until_parked();
            let (request, answer) = next(&mut commands);
            answer_start(request, answer);
            let (request, answer) = next(&mut commands);
            let EngineRequest::WatchStart(busy) = request else { panic!("a watch start, not {request:?}") };
            answer.send(Err(EngineError::new("bench_busy", "8 jobs wait"))).ok();
            cx.run_until_parked();
            // The other quantity's success does not count for this one.
            cx.executor().advance_clock(Duration::from_secs(3));
            cx.run_until_parked();
            let (request, _) = next(&mut commands);
            let EngineRequest::WatchStart(retried) = request else { panic!("the busy watch starts again, not {request:?}") };
            assert_eq!(retried.quantity, busy.quantity);
            assert_eq!(retried.placement_tag, busy.placement_tag, "with the moved lead's tag");
        }

        #[gpui::test]
        async fn readings_chart_in_a_window_that_is_still_open(cx: &mut TestAppContext) {
            let setup = bench(cx);
            let bench = setup.bench.clone();
            // The first window closed; the project's second one shows Traces.
            let second = cx.new(|_| bkpt_debug_ui::DebugWorkspace::new());
            bench.update(cx, |bench, _| {
                bench.debuggers.borrow_mut().insert(0, gpui::WeakEntity::new_invalid());
                bench.debuggers.borrow_mut().push(second.downgrade());
            });
            bench.update(cx, |bench, cx| {
                let reading = reading("scope", "CH1", "vpp");
                assert!(bench.chart_reading(&reading, &Value::Null, None, cx));
            });
            cx.run_until_parked();
            bench.read_with(cx, |bench, _| assert_eq!(bench.state.charted.len(), 1, "{}", bench.state.status));
        }

        #[gpui::test]
        async fn an_agent_chart_type_and_window_reach_traces_and_status(cx: &mut TestAppContext) {
            use bkpt_debug_ui::ChartType;
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let chart = |chart: Option<ChartType>, window: Option<i64>, cx: &mut TestAppContext| {
                let asked = bench.update(cx, |bench, cx| bench.agent_chart("scope", "CH1", "vpp", chart, window, false, cx));
                cx.run_until_parked();
                asked
            };
            let refused = chart(Some(ChartType::Counter), None, cx).await;
            assert_eq!(
                refused,
                Err("Traces has no series of vpp on CH1 of scope. Start a watch or take a measurement of it first.".into())
            );
            bench.update(cx, |bench, cx| assert!(bench.chart_reading(&reading("scope", "CH1", "vpp"), &Value::Null, None, cx)));
            cx.run_until_parked();
            let refused = chart(None, Some(2), cx).await;
            assert_eq!(refused, Err("window_seconds must be one of 1, 5, 10, 30, 60, the Traces view's windows".into()));
            let set = chart(Some(ChartType::Counter), Some(5), cx).await;
            assert_eq!(
                set,
                Ok(json!({"series": {"instrument": "scope", "channel": "CH1", "quantity": "vpp"}, "chart": "counter", "window_seconds": 5}))
            );
            let status = bench.read_with(cx, |bench, cx| bench.traces_status(0, 8, cx));
            assert_eq!(status["window_seconds"], json!(5.0));
            assert_eq!(status["window_choices"], json!([1, 5, 10, 30, 60]));
            let series = &status["series"][0];
            assert_eq!(
                (&series["instrument"], &series["channel"], &series["quantity"], &series["chart"]),
                (&json!("scope"), &json!("CH1"), &json!("vpp"), &json!("counter"))
            );
            // The series is the one Traces holds, drawn with the type the agent set.
            let held = bench.read_with(cx, |bench, cx| {
                bench.presenter(cx).map(|debugger| debugger.read(cx).instrument_charts().0).unwrap_or_default()
            });
            assert_eq!(held.len(), 1);
            assert!(held.iter().all(|(key, kind)| key.starts_with(&watch_key("scope", "CH1", "vpp")) && *kind == ChartType::Counter));
        }

        fn kinds(bench: &Entity<BenchRuntime>, cx: &mut TestAppContext) -> Vec<(String, bkpt_debug_ui::ChartType)> {
            bench.read_with(cx, |bench, cx| {
                bench.presenter(cx).map(|debugger| debugger.read(cx).instrument_charts().0).unwrap_or_default()
            })
        }

        #[gpui::test]
        async fn a_chart_styles_the_series_where_the_lead_is_now_and_brings_traces_forward(cx: &mut TestAppContext) {
            use bkpt_debug_ui::{ChartType, PanelKind};
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let at = |point: &str| json!({"test_point": {"id": point}});
            bench.update(cx, |bench, cx| {
                bench.attach_graph(Box::new(Graph(point.clone())));
                assert!(bench.chart_reading(&reading("scope", "CH1", "vpp"), &at("tp-a"), None, cx));
            });
            cx.run_until_parked();
            let traces_open = |cx: &mut TestAppContext| setup._debugger.read_with(cx, |debugger, _| debugger.panel_is_open(PanelKind::Traces));
            assert!(!traces_open(cx));
            // The lead moved to B, where nothing was read yet.
            *point.borrow_mut() = "tp-b".to_owned();
            let refused = bench.update(cx, |bench, cx| bench.agent_chart("scope", "CH1", "vpp", Some(ChartType::Counter), None, false, cx));
            cx.run_until_parked();
            assert!(refused.await.is_err(), "A's series is not the one at B");
            assert!(!traces_open(cx), "a refused chart brings nothing forward");
            bench.update(cx, |bench, cx| assert!(bench.chart_reading(&reading("scope", "CH1", "vpp"), &at("tp-b"), None, cx)));
            cx.run_until_parked();
            let set = bench.update(cx, |bench, cx| bench.agent_chart("scope", "CH1", "vpp", Some(ChartType::Counter), None, false, cx));
            cx.run_until_parked();
            assert!(set.await.is_ok());
            assert!(traces_open(cx), "Follow agent brings Traces forward");
            let kind_at = |kinds: &[(String, ChartType)], point: &str| {
                kinds.iter().find(|(key, _)| key.contains(&format!("label\u{1f}{point}\u{1f}"))).map(|(_, kind)| *kind)
            };
            let kinds = kinds(&bench, cx);
            assert_eq!(kind_at(&kinds, "tp-a"), Some(ChartType::Graph), "A's history keeps its type");
            assert_eq!(kind_at(&kinds, "tp-b"), Some(ChartType::Counter));
            // Status pages the series like its other collections.
            let page = bench.read_with(cx, |bench, cx| bench.traces_status(1, 1, cx));
            assert_eq!((page["total"].as_u64(), page["series"].as_array().map(Vec::len)), (Some(2), Some(1)));
        }

        #[gpui::test]
        async fn a_failed_agent_read_brings_no_view_forward(cx: &mut TestAppContext) {
            use bkpt_debug_ui::PanelKind;
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let asked = setup
                .bench
                .update(cx, |bench, cx| bench.agent_request("conversation", vec!["bench".into(), "discover".into()], Arc::default(), cx))
                .expect("the discovery is sent");
            cx.run_until_parked();
            let (_, answer) = next(&mut commands);
            answer.send(Err(EngineError::new("discovery_failed", "no VISA library"))).ok();
            cx.run_until_parked();
            assert!(asked.await.is_err());
            setup._debugger.read_with(cx, |debugger, _| {
                assert!(!debugger.panel_is_open(PanelKind::Instruments) && !debugger.panel_is_open(PanelKind::Traces));
            });
        }

        #[gpui::test]
        async fn a_chart_type_waiting_for_a_refused_watch_never_styles_a_later_series(cx: &mut TestAppContext) {
            use bkpt_debug_ui::ChartType;
            let point = Rc::new(RefCell::new("tp-a".to_owned()));
            let (setup, mut commands) = on_engine(cx, &point);
            let bench = setup.bench.clone();
            for _ in 0..32 {
                let charted = bench.update(cx, |bench, cx| {
                    assert!(bench.agent_watch_start("conversation", "scope", "CH1", "vpp", cx).is_ok());
                    bench.agent_chart("scope", "CH1", "vpp", Some(ChartType::Counter), None, true, cx)
                });
                cx.run_until_parked();
                let (request, answer) = next(&mut commands);
                assert!(matches!(request, EngineRequest::WatchStart(_)));
                answer.send(Err(EngineError::new("bad_request", "no such channel"))).ok();
                cx.run_until_parked();
                assert!(charted.await.is_ok());
                bench.read_with(cx, |bench, _| {
                    assert!(!bench.state.watches.is_watched(&watch_key("scope", "CH1", "vpp")));
                    assert!(bench.chart_waits.is_empty(), "the refused watch took its chart type along");
                });
            }
            // The engineer reads the same channel afterwards: drawn as the default, not as the agent asked.
            bench.update(cx, |bench, cx| {
                assert!(bench.chart_reading(&reading("scope", "CH1", "vpp"), &json!({"test_point": {"id": "tp-a"}}), None, cx));
            });
            cx.run_until_parked();
            assert_eq!(kinds(&bench, cx).first().map(|(_, kind)| *kind), Some(ChartType::Graph));
        }

        /// Waits for the owner to reach `done`, letting the bench thread run.
        fn wait_until(cx: &mut TestAppContext, bench: &Entity<BenchRuntime>, done: impl Fn(&BenchRuntime) -> bool) {
            for _ in 0..400 {
                cx.run_until_parked();
                if bench.read_with(cx, |bench, _| done(bench)) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the bench never got there: {}", bench.read_with(cx, |bench, _| bench.state.status.clone()));
        }

        #[gpui::test]
        async fn an_engine_killed_twice_resumes_its_watches_once_with_no_duplicates(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let setup = bench(cx);
            let bench = setup.bench.clone();
            let requests: Requests = Default::default();
            let kills: Arc<std::sync::Mutex<std::collections::VecDeque<Arc<tokio::sync::Notify>>>> = Default::default();
            let spawner = FakeSpawner { requests: requests.clone(), kills: kills.clone(), started: Default::default() };
            let timing = Timing { restart_delays: [Duration::from_millis(20), Duration::from_millis(50)], stable: Duration::from_secs(60) };
            let (engine, receivers) = BenchEngine::start_with(
                crate::bench_engine::Launch { root: None, settings: Default::default(), data: Default::default() },
                Box::new(spawner),
                timing,
            )
            .expect("the bench thread starts");
            bench.update(cx, |bench, cx| {
                bench.backend = Backend::Undecided;
                bench.adopt_engine(engine, receivers, cx);
                bench.watch("scope", "CH1", "vpp");
                bench.pump(cx);
            });
            wait_until(cx, &bench, |bench| bench.engine_watches.contains_key(&watch_key("scope", "CH1", "vpp")));
            for next in ["e2", "e3"] {
                let kill = kills.lock().ok().and_then(|kills| kills.back().cloned()).expect("a running engine");
                kill.notify_one();
                wait_until(cx, &bench, |bench| {
                    bench.epoch.as_deref() == Some(next) && bench.engine_watches.contains_key(&watch_key("scope", "CH1", "vpp"))
                });
            }
            let starts: Vec<String> = requests
                .lock()
                .map(|log| {
                    log.iter()
                        .filter(|request| request["op"] == "bench.watch.start")
                        .map(|request| request["epoch"].as_str().unwrap_or_default().to_owned())
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(starts, ["e1", "e2", "e3"], "each engine got the watch once");
            bench.read_with(cx, |bench, _| {
                assert_eq!(bench.duplicate_samples, 0);
                assert!(bench.state.status.contains("restarted"), "{}", bench.state.status);
            });
            // Quit blocks until the engine closed, within its bound.
            bench.update(cx, |bench, cx| bench.quit(cx)).detach();
            bench.read_with(cx, |bench, _| assert!(bench.engine.is_none()));
        }

        #[test]
        fn a_tag_a_live_watch_uses_outlives_any_number_of_newer_tags() {
            let mut tags = super::super::Tags::default();
            let none = std::collections::HashSet::new();
            let first = tags.tag_for(json!({"test_point": {"id": "tp-a"}}), &none);
            let again = tags.tag_for(json!({"test_point": {"id": "tp-a"}}), &none);
            let moved = tags.tag_for(json!({"test_point": {"id": "tp-b"}}), &none);
            assert_eq!(first, again);
            assert_ne!(first, moved);
            let live = std::collections::HashSet::from([first.clone()]);
            for number in 0..600 {
                tags.tag_for(json!({"test_point": {"id": format!("tp-{number}")}}), &live);
            }
            assert_eq!(tags.placement(Some(&first))["test_point"]["id"], "tp-a");
            assert!(tags.placement(Some(&moved)).is_null(), "a retired tag is forgotten");
            assert!(tags.kept.len() <= super::super::RETIRED_TAGS + 1);
        }
    }
}
