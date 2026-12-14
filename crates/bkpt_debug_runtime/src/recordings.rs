// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline Toolkit CLI consumer. Database access and observation association stay in Toolkit.
pub use bkpt_client::protocol::operations::RecordingMark;
pub use bkpt_client::protocol::recording::*;
pub use bkpt_client::protocol::results::StackFrame as Frame;
use serde::de::DeserializeOwned;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

static READER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static ADMISSION: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

const OUTPUT_BYTES: usize = 9 * 1024 * 1024;

async fn bounded(mut pipe: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    (&mut pipe)
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| error.to_string())?;
    if bytes.len() > limit {
        return Err("Toolkit recording response exceeds its byte limit".into());
    }
    Ok(bytes)
}

fn query<T: DeserializeOwned>(
    program: &Path,
    operation: &str,
    path: &Path,
    arguments: &[String],
) -> Result<T, String> {
    query_input(program, operation, path, arguments, None)
}

fn query_input<T: DeserializeOwned>(
    program: &Path,
    operation: &str,
    path: &Path,
    arguments: &[String],
    input: Option<Vec<u8>>,
) -> Result<T, String> {
    let _admission = ADMISSION
        .try_acquire()
        .map_err(|_| "Recording reader queue is full; try again shortly".to_owned())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let _reader = tokio::time::timeout(Duration::from_secs(20), READER.acquire())
            .await
            .map_err(|_| "Timed out waiting for the previous recording query".to_owned())?
            .map_err(|error| error.to_string())?;
        let mut command = tokio::process::Command::new(program);
        command
            .arg("recording")
            .arg(operation)
            .arg(path)
            .args(arguments)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().map_err(|error| {
            format!(
                "Cannot open Toolkit recording reader: {error}. Review discovery and overrides in Setup > Tools > BKPT Tools."
            )
        })?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or("Toolkit reader has no output pipe")?;
        let stderr = child
            .stderr
            .take()
            .ok_or("Toolkit reader has no error pipe")?;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let write = async move {
                if let (Some(mut pipe), Some(input)) = (stdin, input) {
                    pipe.write_all(&input).await.map_err(|e| e.to_string())?;
                    pipe.shutdown().await.map_err(|e| e.to_string())?;
                }
                Ok::<_, String>(())
            };
            let (out, err, status, _) = tokio::try_join!(
                bounded(stdout, OUTPUT_BYTES),
                bounded(stderr, 64 * 1024),
                async { child.wait().await.map_err(|error| error.to_string()) },
                write
            )?;
            Ok((out, err, status))
        })
        .await
        .map_err(|_| "Toolkit recording query timed out".to_owned())
        .and_then(|result| result);
        let (stdout, stderr, status) = match result {
            Ok(value) => value,
            Err(error) => {
                if let Err(cleanup) = child.kill().await {
                    log::warn!("Recording reader cleanup: {cleanup}");
                }
                return Err(error);
            }
        };
        let value: serde_json::Value = serde_json::from_slice(&stdout).map_err(|error| {
            format!(
                "Toolkit did not return a recording response: {error}. {}",
                String::from_utf8_lossy(&stderr)
            )
        })?;
        if !status.success() || value["ok"] != true {
            return Err(value["error"]["message"]
                .as_str()
                .unwrap_or("Toolkit could not read the recording")
                .into());
        }
        let result = value
            .get("result")
            .ok_or("Toolkit omitted its recording result")?;
        if (operation == "query" && result["format"] != "bkpt-session-v1")
            || (operation != "query" && result["schema_version"] != SCHEMA_VERSION) {
            return Err(
                "Unsupported recording reader version; update Toolkit and Studio together".into(),
            );
        }
        serde_json::from_value(result.clone())
            .map_err(|error| format!("Invalid recording response: {error}"))
    })
}

pub fn stops(program: &Path, path: &Path, after: u64) -> Result<Stops, String> {
    query(
        program,
        "stops",
        path,
        &[
            "--after".into(),
            after.to_string(),
            "--limit".into(),
            "1000".into(),
        ],
    )
}

pub fn snapshot(program: &Path, path: &Path, seq: u64) -> Result<Snapshot, String> {
    query(program, "stop", path, &["--seq".into(), seq.to_string()])
}

pub fn timeline(program: &Path, path: &Path) -> Result<Timeline, String> {
    query(program, "timeline", path, &[])
}

#[derive(Default)]
pub struct RecordedStreams {
    pub series: Vec<RecordedSeries>,
    pub sample_count: u64,
    pub inventories: Vec<RecordedInventory>,
    pub warnings: Vec<String>,
}

pub struct RecordedInventory {
    pub at_ns: i64,
    pub core_id: String,
    pub source_revision: u64,
    image_identities: std::collections::BTreeMap<String, String>,
    pub tasks: crate::RtosTasks,
}

pub struct RecordedSeries {
    pub key: String,
    pub label: String,
    pub core_id: Option<String>,
    pub source_revision: u64,
    pub segments: Vec<Vec<(i64, f64)>>,
    pub rtos: bool,
    pub slot: Option<crate::SlotActivity>,
}

pub fn stream_key(sample: &RecordedValue, value: &serde_json::Value) -> String {
    let mut key = format!(
        "{}:{}:{}:{}:{}",
        sample.op,
        sample.core_id.as_deref().unwrap_or("?"),
        value["entry_index"],
        sample.value["source_revision"],
        sample.value["image_identities"]
    );
    if value["symbol"].is_null() && value["peripheral"].is_null() && value["label"].is_string() {
        use std::fmt::Write;
        write!(key, ":{}:{}:{}", value["address"], value["length"], value["label"]).unwrap();
    }
    key
}

// A range sample identifies its core, loaded images and address, but has no
// individual image ID. Only accept an unambiguous recorded descriptor.
type SlotRanges<'a> = std::collections::BTreeMap<
    (&'a str, u64, u64, &'a str),
    Vec<(&'a str, crate::SlotActivity)>,
>;

fn recorded_slots(inventories: &[RecordedInventory]) -> SlotRanges<'_> {
    let mut ranges = SlotRanges::new();
    for inventory in inventories {
        for task in &inventory.tasks.tasks {
            let Some(desc) = task.slot_watch.as_ref() else { continue };
            let Some(identity) = inventory.image_identities.get(&desc.image_id) else { continue };
            let Some(address) = crate::rtos::watch_address(&desc.address) else { continue };
            let Some(slot) = crate::SlotActivity::new(task) else { continue };
            let slots = ranges.entry((inventory.core_id.as_str(), inventory.source_revision,
                address, crate::rtos::range_label(&task.name))).or_default();
            let candidate = (identity.as_str(), slot);
            if !slots.contains(&candidate) { slots.push(candidate); }
        }
    }
    ranges
}

fn recorded_slot(ranges: &SlotRanges<'_>, sample: &RecordedValue, value: &serde_json::Value) -> Option<crate::SlotActivity> {
    if value["length"].as_u64() != Some(4) || value["scalar"]["type"] != "u32"
        || !value["symbol"].is_null() || !value["peripheral"].is_null() { return None; }
    let key = (sample.core_id.as_deref()?, sample.value["source_revision"].as_u64()?,
        crate::rtos::watch_address(value["address"].as_str()?)?, value["label"].as_str()?);
    let mut matches = ranges.get(&key)?.iter().filter(|(identity, slot)|
        sample.value["image_identities"].get(&slot.image_id).and_then(|id| id.as_str()) == Some(*identity));
    let first = matches.next()?;
    matches.next().is_none().then(|| first.1.clone())
}

#[derive(Clone, Copy)]
struct OverviewPoint {
    time: i64,
    value: f64,
    epoch: u64,
}
struct OverviewBucket {
    first: OverviewPoint,
    last: OverviewPoint,
    low: OverviewPoint,
    high: OverviewPoint,
}
impl OverviewBucket {
    fn add(&mut self, point: OverviewPoint) {
        self.last = point;
        if point.value < self.low.value {
            self.low = point;
        }
        if point.value > self.high.value {
            self.high = point;
        }
    }
}
struct OverviewSeries {
    label: String,
    activity: String,
    core_id: Option<String>,
    source_revision: u64,
    epoch: u64,
    buckets: std::collections::BTreeMap<(u64, u64), OverviewBucket>,
    transitions: Option<Vec<OverviewPoint>>,
    last_activity_epoch: Option<u64>,
    slot: Option<crate::SlotActivity>,
}

impl OverviewSeries {
    fn record_value(&mut self, activity_epoch: u64, time: i64, number: f64, width: u64) {
        if self.record_transition(activity_epoch, time, Some(number)) {
            return;
        }
        let point = OverviewPoint { time, value: number, epoch: self.epoch };
        // Preserve a bucket's first/last observations on both sides of a break,
        // including a short captured run entirely inside one overview column.
        self.buckets
            .entry((self.epoch, time.max(0) as u64 / width))
            .and_modify(|bucket| bucket.add(point))
            .or_insert(OverviewBucket { first: point, last: point, low: point, high: point });
    }

    fn observe_epoch(&mut self, activity_epoch: u64) {
        if self.last_activity_epoch != Some(activity_epoch) {
            self.epoch += 1;
            self.last_activity_epoch = Some(activity_epoch);
        }
    }

    fn record_transition(&mut self, activity_epoch: u64, time: i64, value: Option<f64>) -> bool {
        let Some(value) = value else {
            // This particular entry was due but unreadable.
            self.last_activity_epoch = None;
            return self.transitions.is_some();
        };
        self.observe_epoch(activity_epoch);
        let Some(points) = &mut self.transitions else { return false };
        let point = OverviewPoint { time, value, epoch: self.epoch };
        // Keep the first and last observation of every run, including discontinuities.
        let repeated = points.len() >= 2 && points.iter().rev().take(2)
            .all(|old| old.value == value && old.epoch == point.epoch);
        if repeated {
            *points.last_mut().unwrap() = point;
        } else {
            points.push(point);
        }
        true
    }
}

/// Confirmed observation-clock gaps. Both reducing samples and painting a chart
/// must agree on whether two real observations can be connected.
#[derive(Debug, Default)]
pub struct SampleBreaks(Vec<std::ops::Range<i64>>);

impl SampleBreaks {
    pub fn new(intervals: impl IntoIterator<Item = (i64, i64)>) -> Self {
        let mut ranges: Vec<_> = intervals.into_iter().filter(|(a, b)| *a >= 0 && b > a).collect();
        ranges.sort_unstable();
        let mut merged: Vec<std::ops::Range<i64>> = Vec::new();
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut().filter(|last| last.end >= start) {
                last.end = last.end.max(end);
            } else {
                merged.push(start..end);
            }
        }
        Self(merged)
    }

    pub fn next_after(&self, time: i64) -> Option<&std::ops::Range<i64>> {
        self.0.get(self.0.partition_point(|gap| gap.end <= time))
    }

    pub fn separates(&self, from: i64, to: i64) -> bool {
        to > from && self.next_after(from).is_some_and(|gap| to > gap.start)
    }
}

/// All entries in a watch share a publication sequence, even when a slower entry was not due.
#[derive(Default)]
struct ActivityContinuity {
    last: Option<(u64, u64)>,
    previous_time: Option<i64>,
    epoch: u64,
}
impl ActivityContinuity {
    fn publication_at(&mut self, sample: &serde_json::Value, time: i64, breaks: &SampleBreaks) -> u64 {
        if self.previous_time.replace(time).is_some_and(|last| time < last || breaks.separates(last, time)) {
            self.last = None;
        }
        self.publication(sample)
    }

    fn publication(&mut self, sample: &serde_json::Value) -> u64 {
        match (sample["sequence"].as_u64(), sample["state_revision"].as_u64()) {
            (Some(sequence), Some(revision)) if sample["values"].is_array() => self.observe(sequence, revision),
            _ => {
                // A publication without continuity evidence cannot connect its neighbors.
                self.last = None;
                self.epoch += 1;
                self.epoch
            }
        }
    }

    fn observe(&mut self, sequence: u64, revision: u64) -> u64 {
        if self.last.is_none_or(|(last, rev)| sequence != last.saturating_add(1) || revision != rev) {
            self.epoch += 1;
        }
        self.last = Some((sequence, revision));
        self.epoch
    }
}

pub fn streams(
    program: &Path,
    path: &Path,
    timeline: &Timeline,
    cancelled: &std::sync::atomic::AtomicBool,
    progress: &std::sync::atomic::AtomicU64,
) -> Result<RecordedStreams, String> {
    let mut warnings = vec![];
    let inventories = match inventories(program, path, timeline, cancelled, &mut warnings) {
        Ok(inventories) => inventories,
        Err(error) => { warnings.push(format!("RTOS task names unavailable: {error}")); vec![] }
    };
    let rtos_pointers: std::collections::BTreeSet<_> = inventories.iter().filter_map(|inventory|
        Some((inventory.core_id.clone(), inventory.source_revision, crate::rtos::watch_address(&inventory.tasks.pointer_address)?))).collect();
    let slots = recorded_slots(&inventories);
    let sample_breaks = SampleBreaks::new(timeline.compact_intervals.iter().filter_map(|gap| {
        Some((gap.start_ns.parse().ok()?, gap.end_ns.parse().ok()?))
    }));
    let mut series = std::collections::BTreeMap::<String, OverviewSeries>::new();
    let mut activities = std::collections::BTreeMap::<(String, Option<String>), ActivityContinuity>::new();
    let mut sample_count = 0u64;
    let mut after = 0;
    // This is display resolution, not a recording limit. Every publication is
    // visited; first/last/min/max retain real timestamps and discontinuity IDs.
    let width = timeline.end_ns.parse::<u64>().map_err(|e| e.to_string())? / 2048 + 1;
    loop {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("Trace preload cancelled".into());
        }
        let page: StreamPage = query(
            program,
            "streams",
            path,
            &[
                "--after".into(),
                after.to_string(),
                "--through".into(),
                timeline.recording.committed_seq.to_string(),
            ],
        )?;
        if page.recording_id != timeline.recording.recording_id
            || page.through_seq != timeline.recording.committed_seq
            || (page.has_more && page.next_after <= after)
        {
            return Err("Recording changed while loading traces; reopen it".into());
        }
        for sample in page.samples {
            sample_count += 1;
            let time = sample
                .elapsed_ns
                .parse::<i64>()
                .map_err(|e| e.to_string())?;
            let activity = activities.entry((sample.op.clone(), sample.core_id.clone())).or_default();
            let activity_epoch = activity.publication_at(&sample.value, time, &sample_breaks);
            for value in sample.value["values"].as_array().into_iter().flatten() {
                let Some(number) = value["scalar"]["value"]
                    .as_f64()
                    .or(value["scalar"].as_f64())
                    .filter(|value| value.is_finite())
                else {
                    if let Some(signal) = series.get_mut(&stream_key(&sample, value)) {
                        signal.record_transition(activity_epoch, time, None);
                    }
                    continue;
                };
                let signal = series.entry(stream_key(&sample, value)).or_insert_with(|| {
                    let source_revision = sample.value["source_revision"].as_u64().unwrap_or(0);
                    let address = value["address"].as_str().and_then(crate::parse_address);
                    let pointer = sample.core_id.as_ref().zip(address).is_some_and(|(core, address)|
                        rtos_pointers.contains(&(core.clone(), source_revision, address)));
                    let slot = recorded_slot(&slots, &sample, value);
                    let name = slot.as_ref().map(|s| s.name.as_str()).or(value["label"].as_str())
                        .or(value["symbol"]["name"].as_str()).or(value["address"].as_str()).unwrap_or("Value");
                    let image = slot.as_ref().map(|s| s.image_id.as_str()).or(value["symbol"]["image_id"].as_str());
                    OverviewSeries {
                        label: image.map_or_else(|| name.to_owned(), |image| format!("{image} · {name}")),
                        activity: sample.op.clone(),
                        core_id: sample.core_id.clone(),
                        source_revision,
                        epoch: 0,
                        buckets: Default::default(),
                        transitions: (pointer || slot.is_some()).then(Vec::new),
                        last_activity_epoch: None,
                        slot,
                    }
                });
                signal.record_value(activity_epoch, time, number, width);
            }
        }
        progress.store(page.next_after, std::sync::atomic::Ordering::Relaxed);
        if !page.has_more {
            break;
        }
        after = page.next_after;
    }
    Ok(RecordedStreams {
        series: finish_overview(series),
        sample_count,
        inventories,
        warnings,
    })
}

fn finish_overview(
    mut series: std::collections::BTreeMap<String, OverviewSeries>,
) -> Vec<RecordedSeries> {
    // Reconfiguring a watch can record a new activity for the same core, image and symbol.
    let mut labels = std::collections::BTreeMap::<_, Vec<_>>::new();
    for entry in series.values_mut() {
        labels.entry((entry.core_id.clone(), entry.label.clone())).or_default().push(entry);
    }
    for group in labels.into_values().filter(|entries| entries.len() > 1) {
        for entry in group {
            entry.label.push_str(" · ");
            entry.label.push_str(&entry.activity);
        }
    }
    series
        .into_iter()
        .map(|(key, series)| {
            let mut segments: Vec<Vec<(i64, f64)>> = vec![];
            let mut epoch = None;
            let rtos = series.transitions.is_some();
            let mut batches: Vec<Vec<OverviewPoint>> = series.transitions.into_iter().collect();
            for bucket in series.buckets.into_values() {
                let mut points = vec![bucket.first, bucket.low, bucket.high, bucket.last];
                points.sort_by_key(|point| (point.epoch, point.time));
                points
                    .dedup_by(|a, b| a.time == b.time && a.value == b.value && a.epoch == b.epoch);
                batches.push(points);
            }
            for points in batches {
                for point in points {
                    if epoch != Some(point.epoch) {
                        segments.push(vec![]);
                        epoch = Some(point.epoch);
                    }
                    if let Some(segment) = segments.last_mut() {
                        segment.push((point.time, point.value));
                    }
                }
            }
            RecordedSeries {
                key,
                label: series.label,
                core_id: series.core_id,
                source_revision: series.source_revision,
                segments,
                rtos,
                slot: series.slot,
            }
        })
        .collect()
}

fn inventories(program: &Path, path: &Path, timeline: &Timeline, cancelled: &std::sync::atomic::AtomicBool, warnings: &mut Vec<String>) -> Result<Vec<RecordedInventory>, String> {
    let mut stops = std::collections::BTreeMap::<(String,String,u64,u64),Vec<Stop>>::new();
    let mut after_stop = 0;
    loop {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) { return Err("Trace preload cancelled".into()); }
        let page: Stops = query(program, "stops", path, &["--after".into(), after_stop.to_string(), "--limit".into(), "1000".into()])?;
        if page.recording.recording_id != timeline.recording.recording_id { return Err("Recording identity changed".into()); }
        for stop in page.stops {
            stops.entry((stop.session_id.clone(),stop.core.core_id.clone(),stop.core.stop_id,stop.core.state_revision)).or_default().push(stop);
        }
        if !page.has_more || page.next_after >= timeline.recording.committed_seq { break; }
        if page.next_after <= after_stop { return Err("Stop cursor did not advance".into()); }
        after_stop = page.next_after;
    }
    let mut after = 0;
    let mut inventories = vec![];
    loop {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) { return Err("Trace preload cancelled".into()); }
        let page: serde_json::Value = query(program, "query", path, &[
            "--after".into(), after.to_string(), "--kind".into(), "reply".into(), "--op".into(), "rtos.tasks".into(), "--limit".into(), "100".into()
        ])?;
        if page["recording_id"] != timeline.recording.recording_id { return Err("Recording identity changed".into()); }
        for record in page["records"].as_array().into_iter().flatten() {
            if record["seq"].as_u64().is_none_or(|seq| seq > timeline.recording.committed_seq) { continue; }
            let body = &record["body"];
            if body["ok"] != true { continue; }
            let Some(core_id) = body["scope"]["core_id"].as_str() else { continue };
            let Some(session) = body["session_id"].as_str() else { continue };
            let (Some(stop_id),Some(revision)) = (body["stop_id"].as_u64(),body["state_revision"].as_u64()) else { continue };
            let Some(history) = stops.get(&(session.into(),core_id.into(),stop_id,revision)) else { continue };
            let before = history.partition_point(|stop| stop.seq < record["seq"].as_u64().unwrap_or(0));
            let Some(stop) = before.checked_sub(1).and_then(|index| history.get(index)) else { continue };
            let tasks: crate::RtosTasks = match serde_json::from_value(body["result"].clone()) {
                Ok(tasks) => tasks,
                Err(error) => { warnings.push(format!("RTOS inventory {} unavailable: {error}",record["seq"])); continue; }
            };
            let Some(at_ns) = record["elapsed_ns"].as_str().and_then(|time| time.parse().ok()) else {
                warnings.push(format!("RTOS inventory {} has an invalid timestamp",record["seq"])); continue;
            };
            inventories.push(RecordedInventory { at_ns, core_id: core_id.into(), source_revision: stop.core.source_revision,
                image_identities: stop.core.image_identities.clone(), tasks });
        }
        if page["has_more"] != true { break; }
        let next = page["next_after"].as_u64().filter(|next| *next > after).ok_or("Inventory cursor did not advance")?;
        if next >= timeline.recording.committed_seq { break; }
        after = next;
    }
    Ok(inventories)
}

pub fn seek(program: &Path, path: &Path, at_ns: u64) -> Result<Playback, String> {
    query(
        program,
        "seek",
        path,
        &["--at-ns".into(), at_ns.to_string()],
    )
}

pub fn seek_sequence(
    program: &Path,
    path: &Path,
    seq: u64,
    at_ns: u64,
) -> Result<Playback, String> {
    query(
        program,
        "seek",
        path,
        &[
            "--seq".into(),
            seq.to_string(),
            "--at-ns".into(),
            at_ns.to_string(),
        ],
    )
}

pub fn mark(program: &Path, path: &Path, edit: serde_json::Value) -> Result<Markers, String> {
    query_input(
        program,
        "mark-json",
        path,
        &[],
        Some(serde_json::to_vec(&edit).map_err(|e| e.to_string())?),
    )
}
pub fn export(
    program: &Path,
    path: &Path,
    destination: &Path,
) -> Result<serde_json::Value, String> {
    query(
        program,
        "export",
        path,
        &[destination.to_string_lossy().into_owned()],
    )
}

pub fn catalog(root: &Path) -> Result<(Vec<PathBuf>, bool), String> {
    let directory = root.join(".bkpt/sessions");
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), false));
        }
        Err(error) => return Err(format!("Cannot list {}: {error}", directory.display())),
    };
    let mut paths = Vec::new();
    let mut truncated = false;
    for (index, entry) in entries.enumerate() {
        if index == 1000 {
            truncated = true;
            break;
        }
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
            && path.join("session.sqlite").is_file()
        {
            paths.push(path);
        }
    }
    paths.sort();
    paths.reverse();
    Ok((paths, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replay_slots_follow_recorded_range_and_image_identity() {
        let mut task = json!({
            "address":"0x20000060", "name":"worker[0]", "state":"free",
            "current":false, "notifications":[], "warnings":[],
            "slot_watch":{"image_id":"app","address":"0x20000078","spawned_mask":1,"queued_mask":256}
        });
        let inventory = |task: &serde_json::Value| RecordedInventory {
            at_ns: 20,
            core_id: "core-1".into(),
            source_revision: 2,
            image_identities: [("app".into(), "hash".into()), ("secure".into(), "secure-hash".into())].into(),
            tasks: serde_json::from_value(json!({
                "kernel":"embassy","layout":"test","scheduler_running":false,"scheduler_suspended":false,
                "tasks":[task],"truncated":false,"stack_fill":false,"stack_fill_reason":"",
                "notes":[],"pointer_address":"","roster_changes_on_write":false,"switch_expression":"",
                "reads":1,"bytes":4,"elapsed_ms":1
            })).unwrap(),
        };
        let mut captured = vec![inventory(&task), inventory(&task)];
        let mut sample = RecordedValue {
            seq:24, elapsed_ns:"50".into(), op:"watch.sampled".into(), core_id:Some("core-1".into()),
            context_id:None, frame_level:None, request:json!({}),
            value:json!({"source_revision":2,"image_identities":{"app":"hash","secure":"secure-hash"}}),
        };
        let range = json!({"address":"0x20000078","label":"worker[0]","entry_index":0,"length":4,
            "scalar":{"type":"u32","value":257}});
        let slots = recorded_slots(&captured);
        let slot = recorded_slot(&slots, &sample, &range).unwrap();
        assert_eq!(slot.label(257), "Queued");
        for metadata in ["symbol", "peripheral"] {
            let mut other_source = range.clone();
            other_source[metadata] = json!({"name":"worker[0]"});
            assert!(recorded_slot(&slots, &sample, &other_source).is_none());
            assert_eq!(stream_key(&sample, &other_source),
                r#"watch.sampled:core-1:0:2:{"app":"hash","secure":"secure-hash"}"#);
        }
        let mut part = range.clone();
        part["scalar"]["type"] = json!("f32");
        assert!(recorded_slot(&slots, &sample, &part).is_none());
        part["scalar"]["type"] = json!("u32");
        part["length"] = json!(1);
        assert!(recorded_slot(&slots, &sample, &part).is_none());
        let other = json!({"address":"0x200000b8","label":"worker[1]","entry_index":0,"length":4});
        assert_ne!(stream_key(&sample, &range), stream_key(&sample, &other));
        assert!(recorded_slot(&slots, &sample, &other).is_none());
        sample.value["image_identities"]["app"] = json!("different ELF");
        assert!(recorded_slot(&slots, &sample, &range).is_none());
        sample.value["image_identities"]["app"] = json!("hash");
        sample.value["source_revision"] = json!(3);
        assert!(recorded_slot(&slots, &sample, &range).is_none());
        sample.value["source_revision"] = json!(2);
        sample.core_id = Some("core-2".into());
        assert!(recorded_slot(&slots, &sample, &range).is_none());
        sample.core_id = Some("core-1".into());
        task["slot_watch"]["image_id"] = json!("secure");
        captured.push(inventory(&task));
        assert!(recorded_slot(&recorded_slots(&captured), &sample, &range).is_none());
    }

    #[test]
    fn sparse_slot_entries_follow_acquisition_gaps_instead_of_faster_watch_cadence() {
        let mut activity = ActivityContinuity::default();
        let first = activity.observe(10, 7);
        activity.observe(11, 7);  // only an unrelated faster entry was due
        assert_eq!(activity.observe(12, 7), first);
        activity.observe(14, 7);  // a publication was lost before the next slot read
        let after_gap = activity.observe(15, 7);
        assert_ne!(after_gap, first);
        assert_eq!(activity.observe(16, 7), after_gap);
        activity.observe(17, 8);  // execution resumed before the next slot read
        assert_ne!(activity.observe(18, 8), after_gap);
    }

    #[test]
    fn replay_legends_distinguish_restarted_watches_on_the_same_image_and_core() {
        let mut input = std::collections::BTreeMap::new();
        for (key, core, activity, value) in [("a", "ap3", "watch-3", 190.), ("b", "ap3", "watch-4", 178.), ("c", "ap0", "watch-1", 7.)] {
            let mut entry = OverviewSeries {
                label: "app · heartbeat_count".into(), activity: activity.into(), core_id: Some(core.into()),
                source_revision: 1, epoch: 0, buckets: Default::default(), transitions: None, last_activity_epoch: None, slot: None,
            };
            entry.record_value(1, 100, value, 1);
            input.insert(key.to_owned(), entry);
        }
        let rows = finish_overview(input);
        let projected: Vec<_> = rows.iter().map(|s| (s.key.as_str(), s.label.as_str(), s.segments[0][0].1)).collect();
        assert_eq!(projected, [("a", "app · heartbeat_count · watch-3", 190.),
            ("b", "app · heartbeat_count · watch-4", 178.), ("c", "app · heartbeat_count", 7.)]);
    }

    #[test]
    fn scalar_only_watch_uses_publication_continuity_with_sparse_entries() {
        let mut activity = ActivityContinuity::default();
        let mut series = OverviewSeries {
            label: "old pointer watch".into(), activity: "watch-1".into(), core_id: Some("core-1".into()), slot: None,
            source_revision: 0, epoch: 0, transitions: None, last_activity_epoch: None, buckets: Default::default(),
        };
        let mut ingest = |seq: u64, due: Option<Option<f64>>| {
            let epoch = activity.observe(seq, 1);
            if let Some(value) = due {
                assert!(!series.record_transition(epoch, seq as i64, value));
            }
            series.epoch
        };
        let initial = ingest(1, Some(Some(1.)));
        ingest(2, None);
        assert_eq!(ingest(3, Some(Some(1.))), initial);
        let after_loss = ingest(5, Some(Some(1.)));
        assert_ne!(after_loss, initial);
        ingest(6, Some(None));
        assert_ne!(ingest(7, Some(Some(1.))), after_loss);
    }

    #[test]
    fn mixed_rate_scheduler_replay_keeps_runs_and_breaks_on_lost_or_unreadable_samples() {
        let mut activity = ActivityContinuity::default();
        let mut scheduler = OverviewSeries {
            label: "scheduler".into(), activity: "watch-1".into(), core_id: Some("core-1".into()), slot: None,
            source_revision: 0, epoch: 0,
            transitions: Some(Vec::new()), last_activity_epoch: None, buckets: Default::default(),
        };
        let mut publication = |seq: i64, value: Option<Option<f64>>| {
            let epoch = activity.publication(&json!({"sequence":seq, "state_revision":1, "values":[]}));
            // None means only a faster watch was due; Some(None) is a failed observation.
            if let Some(value) = value {
                assert!(scheduler.record_transition(epoch, seq * 10, value));
            }
        };
        publication(1, Some(Some(100.)));
        publication(2, None);
        publication(3, Some(Some(100.)));
        publication(5, Some(Some(100.))); // missing publication 4
        publication(6, Some(None));
        publication(7, Some(Some(200.)));
        let epoch = activity.publication(&json!({"state_revision":1, "values":[]}));
        scheduler.record_transition(epoch, 80, Some(200.));
        let epoch = activity.publication(&json!({"sequence":9, "state_revision":1, "values":[]}));
        scheduler.record_transition(epoch, 90, Some(200.));
        let series = finish_overview([("scheduler".into(), scheduler)].into());
        assert!(series[0].rtos && series[0].slot.is_none());
        assert_eq!(series[0].segments, [
            vec![(10, 100.), (30, 100.)], vec![(50, 100.)], vec![(70, 200.)],
            vec![(80, 200.)], vec![(90, 200.)],
        ]);
    }

    #[test]
    fn equal_delivery_times_keep_discontinuities_in_acquisition_order() {
        let point = |value, epoch| OverviewPoint {
            time: 1,
            value,
            epoch,
        };
        let series = OverviewSeries {
            last_activity_epoch: None,
            slot: None,
            source_revision: 0,
            transitions: None,
            label: "value".into(), activity: "watch-1".into(),
            core_id: None,
            epoch: 1,
            buckets: std::collections::BTreeMap::from([(
                (0, 0),
                OverviewBucket {
                    first: point(0., 0),
                    high: point(10., 0),
                    low: point(-10., 1),
                    last: point(0., 1),
                },
            )]),
        };
        let result = finish_overview(std::collections::BTreeMap::from([("value".into(), series)]));
        assert_eq!(
            result[0].segments,
            vec![vec![(1, 0.), (1, 10.)], vec![(1, -10.), (1, 0.)]]
        );
    }

    #[test]
    fn quiet_slot_and_constant_scalar_keep_sampled_run_between_halts() {
        // The G474 Embassy example publishes its two equal slot endpoints
        // while stopped and samples the same value throughout the run between.
        let breaks = SampleBreaks::new([(0, 5), (25, 30)]);
        for categorical in [false, true] {
            let mut signal = OverviewSeries {
                label: "slot".into(), activity: "watch-1".into(), core_id: None, source_revision: 0, epoch: 0,
                buckets: Default::default(), transitions: categorical.then(Vec::new),
                last_activity_epoch: None, slot: None,
            };
            let mut activity = ActivityContinuity::default();
            for (index, time) in [3, 8, 12, 17, 24, 27].into_iter().enumerate() {
                let publication = json!({"sequence":index,"state_revision":1,"values":[]});
                let epoch = activity.publication_at(&publication, time, &breaks);
                signal.record_value(epoch, time, 1.0, 100);
            }
            let series = finish_overview([("slot".into(), signal)].into());
            assert_eq!(series[0].segments, [
                vec![(3, 1.)], vec![(8, 1.), (24, 1.)], vec![(27, 1.)]
            ]);
        }
    }

    #[test]
    fn long_overview_keeps_extrema_and_gaps_with_bounded_geometry() {
        let mut series = OverviewSeries {
            last_activity_epoch: None,
            slot: None,
            source_revision: 0,
            transitions: None,
            label: "counter".into(), activity: "watch-1".into(),
            core_id: None,
            epoch: 0,
            buckets: Default::default(),
        };
        let count = 1_100_000;
        let width = count / 2048 + 1;
        for index in 0..count {
            let point = OverviewPoint {
                time: index as i64,
                value: match index {
                    123_456 => 99_999.,
                    876_543 => -99_999.,
                    _ => (index % 100) as f64,
                },
                epoch: u64::from(index >= count / 2),
            };
            series
                .buckets
                .entry((point.epoch, index / width))
                .and_modify(|bucket| bucket.add(point))
                .or_insert(OverviewBucket {
                    first: point,
                    last: point,
                    low: point,
                    high: point,
                });
        }
        assert!(series.buckets.len() <= 2048);
        let result = finish_overview(std::collections::BTreeMap::from([(
            "counter".into(),
            series,
        )]));
        let segments = &result[0].segments;
        assert_eq!(segments.len(), 2);
        let points = segments.iter().flatten().copied().collect::<Vec<_>>();
        assert!(points.len() <= 8192);
        assert_eq!(points.first().unwrap().0, 0);
        assert_eq!(points.last().unwrap().0, count as i64 - 1);
        assert!(points.contains(&(123_456, 99_999.)));
        assert!(points.contains(&(876_543, -99_999.)));
        assert!(segments[0].last().unwrap().0 < count as i64 / 2);
        assert!(segments[1].first().unwrap().0 >= count as i64 / 2);
    }
}

pub fn task(
    program: &Path,
    path: &Path,
    at_ns: u64,
    seq: u64,
    core: &str,
    task: &str,
) -> Result<Playback, String> {
    query(
        program,
        "task",
        path,
        &[
            "--at-ns".into(),
            at_ns.to_string(),
            "--seq".into(),
            seq.to_string(),
            "--core".into(),
            core.into(),
            "--task".into(),
            task.into(),
        ],
    )
}
