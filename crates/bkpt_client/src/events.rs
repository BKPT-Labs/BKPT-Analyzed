// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Error, Result};
use bkpt_protocol::results as r;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone)]
pub enum EventBody {
    Core(Box<r::CoreEvent>),
    Opened(Box<r::SessionOpened>),
    Closed(Box<r::SessionClosed>),
    Recovered(Box<r::SessionRecovered>),
    Launch(Box<r::TargetLaunch>),
    CoreError(Box<r::CoreError>),
    Lost(Box<r::TargetLost>),
    Activity(Box<r::ActivityStateEvent>),
    Streaming(Box<r::StreamingStatusEvent>),
    Diagnostic(Box<r::Diagnostic>),
    Sample(Box<r::ActivitySampleEvent>),
    Samples(Box<r::ActivitySamplesEvent>),
    Etm(Box<bkpt_protocol::etm::HistoryEvent>),
    RecorderMetadata(Box<r::RecorderMetadataEvent>),
    Recorder(Box<r::RecorderBytesEvent>),
    BenchReading(Box<bkpt_protocol::bench::ReadingEvent>),
    BenchSamples(Box<bkpt_protocol::bench::SamplesEvent>),
    BenchWatch(Box<bkpt_protocol::bench::WatchEvent>),
    BenchHelper(Box<bkpt_protocol::bench::HelperEvent>),
    /// A future event is delivered explicitly, never silently discarded.
    Unknown(Value),
}
#[derive(Debug, Clone)]
pub struct Event {
    pub order: u64,
    pub sequence: u64,
    pub body: EventBody,
}
impl Event {
    pub(crate) fn decode(order: u64, value: Value) -> Result<Self> {
        let sequence = value["seq"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|s| *s > 0)
            .ok_or_else(|| Error::protocol("Event needs a positive sequence"))?;
        macro_rules! decode {
            ($variant:ident) => {
                EventBody::$variant(
                    serde_json::from_value(value).map_err(|e| Error::protocol(e.to_string()))?,
                )
            };
        }
        let body = match value["event"]
            .as_str()
            .ok_or_else(|| Error::protocol("Event needs a name"))?
        {
            "idle" | "connecting" | "running" | "halted" | "resetting" | "reset-held"
            | "waiting-for-boot" | "unknown" | "unavailable" | "failed" | "closed" => decode!(Core),
            "session_opened" => decode!(Opened),
            "session_closed" => decode!(Closed),
            "session_recovered" => decode!(Recovered),
            "target_launch" => decode!(Launch),
            "core_error" => decode!(CoreError),
            "target_lost" => decode!(Lost),
            "activity_state" => decode!(Activity),
            "streaming_status" => decode!(Streaming),
            "diagnostic" => decode!(Diagnostic),
            "activity_sample" => decode!(Sample),
            "activity_samples" => decode!(Samples),
            "etm_history" => decode!(Etm),
            "recorder_metadata" => decode!(RecorderMetadata),
            "recorder_bytes" => decode!(Recorder),
            "bench_reading" => decode!(BenchReading),
            "bench_samples" => decode!(BenchSamples),
            "bench_watch" => decode!(BenchWatch),
            "bench_helper" => decode!(BenchHelper),
            _ => EventBody::Unknown(value),
        };
        Ok(Self {
            order,
            sequence,
            body,
        })
    }
    pub(crate) fn bulk(&self) -> bool {
        matches!(
            self.body,
            EventBody::Sample(_) | EventBody::Samples(_) | EventBody::BenchSamples(_)
        )
    }
}
pub struct EventStream(pub(crate) mpsc::Receiver<Event>);
impl EventStream {
    pub async fn recv(&mut self) -> Option<Event> {
        self.0.recv().await
    }
}
pub struct SampleStream {
    pub(crate) receiver: mpsc::Receiver<Event>,
    /// Number of dropped bulk *envelopes*. Batched envelopes may contain many samples.
    pub lost: watch::Receiver<u64>,
}
impl SampleStream {
    pub async fn recv(&mut self) -> Option<Event> {
        self.receiver.recv().await
    }
    /// A queued envelope without waiting, so a host can deliver the samples
    /// read before a reliable event ahead of that event.
    pub fn try_recv(&mut self) -> Option<Event> {
        self.receiver.try_recv().ok()
    }
}
