// SPDX-License-Identifier: GPL-3.0-or-later
//! Decode the installed application's live stream on the capture worker.
use anyhow::{Context, Result, ensure};
use bkpt_build::execution::{OutputChunk, Stream};
use futures::{SinkExt, channel::mpsc::Sender};
use serde::Deserialize;
use va_view_session::{Channel, LogLevel, LogLine, MAX_PENDING_LOGS, Sample};

#[derive(Deserialize)]
#[serde(tag = "t")]
enum Message<'a> {
    #[serde(rename = "stream_meta")]
    Meta {
        id: i64,
        channel: Option<i64>,
        #[serde(default)]
        namespace: String,
        name: String,
        #[serde(default)]
        display: String,
        #[serde(default)]
        unit: String,
        #[serde(default)]
        domain: String,
    },
    #[serde(rename = "stream_batch")]
    Batch {
        samples: Vec<(i64, i64, Option<f64>)>,
    },
    #[serde(rename = "stream_sample")]
    Sample {
        id: i64,
        channel: Option<i64>,
        t_ns: Option<i64>,
        t_us: i64,
        value: Option<f64>,
    },
    #[serde(rename = "debug_halt")]
    Halt {stop_id: u64, offset: u64, events: usize, range: Option<(i64,i64)>},
    #[serde(rename = "stream_watermark")]
    Watermark {end: i64},
    #[serde(rename = "stream_time_shift")]
    Shift { channels: Vec<i64>, delta_ns: i64 },
    #[serde(rename = "itm_text")]
    ItmText {
        port: u8,
        t_us: Option<i64>,
        bytes: Option<Vec<u8>>,
        #[serde(borrow)]
        text: Option<std::borrow::Cow<'a, str>>,
    },
    #[serde(other)]
    Other,
}
pub(super) enum Update {
    Timeline(Box<Result<va_view_session::PreparedLiveTimeline,String>>),
    Meta(Channel),
    Samples(Vec<Sample>),
    Halt(u64, u64, usize, Option<(i64,i64)>),
    Watermark(i64),
    Shift(Vec<i64>, i64),
    Gap(usize),
}
#[derive(Default)]
pub(super) struct PendingLogs {
    pub rows: Vec<(bool, LogLine)>,
    pub omitted: usize,
    pub last_error: Option<String>,
}

impl PendingLogs {
    fn push(&mut self, user: bool, line: impl FnOnce() -> LogLine) {
        if self.rows.len() >= MAX_PENDING_LOGS {
            self.omitted += 1;
            return;
        }
        let mut line = line();
        const MAX_LINE: usize = 4096;
        if line.text.len() > MAX_LINE {
            line.text.truncate(line.text.floor_char_boundary(MAX_LINE));
            line.text.push_str(" [truncated]");
            line.text.shrink_to_fit();
        }
        self.rows.push((user, line));
    }
}

pub(super) struct PreviewBatch {
    pub charts: Vec<Update>,
    pub logs: PendingLogs,
}
pub(super) type SenderToChart = Sender<PreviewBatch>;
#[derive(Default)]
pub(super) struct Decoder {
    pending: Vec<Update>,
    logs: PendingLogs,
    ports: std::collections::BTreeMap<u8, ConsoleLine>,
    pending_samples: usize,
    skipped: usize,
    stderr: Vec<u8>,
    stdout: Vec<u8>,
    pub(super) stop_artifact: Option<super::viewalyzer_capture::stop_history::Writer>,
    pub recording: bool,
    pub report: String,
    pub diagnostic: String,
}
#[derive(Default)]
struct ConsoleLine {
    line: va_view_session::ItmLine,
    first_time: Option<Option<i64>>,
}

impl ConsoleLine {
    fn flush(&mut self, port: u8, partial: bool, logs: &mut PendingLogs) {
        let time = self.first_time.take().flatten();
        logs.push(true, || {
            let clock = time.map_or_else(|| "time unknown".into(), |us| format!("{us} µs"));
            let text = String::from_utf8_lossy(self.line.bytes());
            let suffix = if self.line.clipped() {
                " [truncated]"
            } else if partial {
                " [partial]"
            } else {
                ""
            };
            LogLine {
                level: LogLevel::Data,
                text: format!("[ITM {port} · {clock}] {text}{suffix}"),
            }
        });
        self.line.clear();
    }
}
impl Decoder {
    pub(super) fn timeline(&mut self,frame:Result<va_view_session::PreparedLiveTimeline,String>){
        self.pending.retain(|update|!matches!(update,Update::Timeline(_)));
        self.pending.push(Update::Timeline(Box::new(frame)));
    }

    pub fn read(&mut self, chunks: impl IntoIterator<Item = OutputChunk>) -> Result<Vec<Update>> {
        let mut updates = Vec::new();
        for chunk in chunks {
            let is_stdout = chunk.stream == Stream::Stdout;
            let buf = if is_stdout {
                &mut self.stdout
            } else {
                &mut self.stderr
            };
            for part in chunk.bytes.split_inclusive(|byte| *byte == b'\n') {
                ensure!(
                    buf.len() + part.len() <= 1024 * 1024,
                    "ViewAlyzer stream line exceeds 1 MiB"
                );
                buf.extend_from_slice(part);
                if !buf.ends_with(b"\n") {
                    continue;
                }
                let line = String::from_utf8_lossy(buf);
                if is_stdout {
                    self.recording |= line.trim() == "[headless] State: Recording";
                    if line.trim_start().starts_with('{') {
                        self.report = line.trim().to_owned();
                    } else if !line.trim().is_empty() {
                        let text = line.trim();
                        let level = if text.contains("[headless] ERROR:") {
                            self.diagnostic = text.to_owned();
                            LogLevel::Error
                        } else if text.starts_with("[headless] WARNING:") {
                            LogLevel::Warning
                        } else if text.starts_with("[headless] State:") {
                            LogLevel::State
                        } else {
                            LogLevel::Info
                        };
                        if level == LogLevel::Error && self.logs.rows.len() < MAX_PENDING_LOGS {
                            self.logs.last_error = Some(text.to_owned());
                        }
                        self.logs.push(false, || LogLine::system(level, text));
                    }
                } else if line.trim_start().starts_with('{') {
                    match serde_json::from_str(&line).context("Malformed live capture message")? {
                        Message::Meta {
                            id,
                            channel,
                            namespace,
                            name,
                            display,
                            unit,
                            domain,
                        } => updates.push(Update::Meta(Channel {
                            id: channel.unwrap_or(id),
                            name,
                            namespace,
                            display,
                            unit,
                            domain,
                        })),
                        Message::Batch { samples } => {
                            ensure!(samples.len() <= 256, "Oversized ViewAlyzer sample batch");
                            updates.push(Update::Samples(
                                samples
                                    .into_iter()
                                    .map(|(channel, t_ns, value)| Sample {
                                        channel,
                                        t_ns,
                                        value: value.unwrap_or(f64::NAN),
                                    })
                                    .collect(),
                            ));
                        }
                        Message::Sample {
                            id,
                            channel,
                            t_ns,
                            t_us,
                            value,
                        } => {
                            let sample = Sample {
                                channel: channel.unwrap_or(id),
                                t_ns: t_ns.unwrap_or_else(|| t_us.saturating_mul(1000)),
                                value: value.unwrap_or(f64::NAN),
                            };
                            if let Some(Update::Samples(samples)) = updates.last_mut() {
                                samples.push(sample);
                            } else {
                                updates.push(Update::Samples(vec![sample]));
                            }
                        }
                        Message::Halt {stop_id, offset, events, range} => {
                            if let Some(store)=&mut self.stop_artifact {store.write(stop_id,offset,events,range)?;}
                            updates.push(Update::Halt(stop_id, offset, events, range));
                        }
                        Message::Watermark {end} => updates.push(Update::Watermark(end)),
                        Message::Shift { channels, delta_ns } => {
                            updates.push(Update::Shift(channels, delta_ns))
                        }
                        Message::ItmText {
                            port,
                            t_us,
                            bytes,
                            text,
                        } => {
                            let line = self.ports.entry(port).or_default();
                            // Early engines sent only text. Current engines supply the original bytes.
                            let payload = bytes
                                .as_deref()
                                .or_else(|| text.as_deref().map(str::as_bytes))
                                .unwrap_or_default();
                            for &byte in payload {
                                line.first_time.get_or_insert(t_us);
                                if line.line.push(byte) {
                                    line.flush(port, false, &mut self.logs);
                                }
                            }
                        }
                        Message::Other => {}
                    }
                } else if !line.trim().is_empty() {
                    self.diagnostic = line.trim().to_owned();
                    self.logs
                        .push(false, || LogLine::system(LogLevel::Warning, line.trim()));
                }
                buf.clear();
            }
        }
        Ok(updates)
    }
    pub fn deliver(
        &mut self,
        chunks: impl IntoIterator<Item = OutputChunk>,
        tx: &mut SenderToChart,
    ) -> Result<()> {
        let updates = self.read(chunks)?;
        self.pending_samples += updates
            .iter()
            .map(|u| match u {
                Update::Samples(s) => s.len(),
                _ => 0,
            })
            .sum::<usize>();
        self.pending.extend(updates);
        // A stalled window can catch up without ever backpressuring acquisition.
        // Preserve metadata and clock corrections if a very long stall outlives the preview buffer.
        if self.pending_samples > 200_000 {
            self.skipped += self.pending_samples;
            self.pending.retain(|u| !matches!(u, Update::Samples(_)));
            self.pending_samples = 0;
        }
        ensure!(
            self.pending.len() <= 200_000,
            "Live preview metadata exceeded its retention limit"
        );
        if self.pending.is_empty() && self.skipped == 0 && self.logs.rows.is_empty() {
            return Ok(());
        }
        if self.skipped != 0 {
            self.pending
                .push(Update::Gap(std::mem::take(&mut self.skipped)));
        }
        match tx.try_send(self.take_batch()) {
            Ok(()) => self.pending_samples = 0,
            Err(e) if e.is_full() => {
                let batch = e.into_inner();
                self.pending = batch.charts;
                self.logs = batch.logs;
            }
            Err(_) => anyhow::bail!("Studio trace view closed"),
        }
        Ok(())
    }
    fn take_batch(&mut self) -> PreviewBatch {
        PreviewBatch {
            charts: std::mem::take(&mut self.pending),
            logs: std::mem::take(&mut self.logs),
        }
    }

    pub async fn finish(&mut self, tx: &mut SenderToChart) -> Result<()> {
        for (port, line) in &mut self.ports {
            if !line.line.bytes().is_empty() {
                line.flush(*port, true, &mut self.logs);
            }
        }
        if !self.pending.is_empty() || !self.logs.rows.is_empty() {
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tx.send(self.take_batch()),
            )
            .await
            .context("The recording finished while the trace view was unavailable")?
            .context("Studio trace view closed")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bytes(stream: Stream, data: &[u8]) -> OutputChunk {
        OutputChunk {
            stream,
            bytes: data.to_vec(),
        }
    }
    #[tokio::test]
    async fn final_delivery_keeps_log_origin_and_bounds_a_stalled_producer() {
        use futures::StreamExt;
        let mut decoder = Decoder::default();
        let item = br#"{"t":"itm_text","port":3,"t_us":null,"bytes":[104,105,10]}"#;
        let mut wire = item.to_vec();
        wire.push(b'\n');
        decoder
            .read([
                bytes(Stream::Stderr, &wire),
                bytes(Stream::Stdout, b"[headless] State: Recording\n"),
            ])
            .unwrap();
        for _ in 0..MAX_PENDING_LOGS {
            decoder.read([bytes(Stream::Stderr, &wire)]).unwrap();
        }
        let (mut tx, mut rx) = futures::channel::mpsc::channel(1);
        decoder.finish(&mut tx).await.unwrap();
        let batch = rx.next().await.unwrap();
        assert!(batch.charts.is_empty());
        assert_eq!(batch.logs.rows.len(), MAX_PENDING_LOGS);
        assert_eq!(batch.logs.omitted, 2);
        assert!(batch.logs.rows[0].0);
        assert!(
            batch.logs.rows[0]
                .1
                .text
                .contains("[ITM 3 · time unknown] hi")
        );
        assert!(!batch.logs.rows[1].0);
        assert_eq!(batch.logs.rows[1].1.level, LogLevel::State);
    }
    #[tokio::test]
    async fn itm_lines_keep_port_utf8_and_first_clock_through_finalization() {
        use futures::StreamExt;
        let mut decoder = Decoder::default();
        let wire = br#"{"t":"itm_text","port":3,"t_us":17,"bytes":[206]}
{"t":"itm_text","port":4,"t_us":null,"bytes":[120]}
{"t":"itm_text","port":3,"t_us":20,"bytes":[188,13,10]}
"#;
        decoder.read([bytes(Stream::Stderr, wire)]).unwrap();
        let (mut tx, mut rx) = futures::channel::mpsc::channel(1);
        decoder.finish(&mut tx).await.unwrap();
        let rows = rx.next().await.unwrap().logs.rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1.text, "[ITM 3 · 17 µs] μ");
        assert_eq!(rows[1].1.text, "[ITM 4 · time unknown] x [partial]");
    }
    #[test]
    fn text_only_itm_from_older_engines_preserves_surrounding_samples() {
        let mut decoder = Decoder::default();
        let wire = br#"{"t":"stream_sample","id":1,"t_us":1,"value":12}
{"t":"itm_text","port":0,"t_us":4,"text":"legacy\n"}
{"t":"stream_sample","id":1,"t_us":9,"value":38}
"#;
        let chart = decoder.read([bytes(Stream::Stderr, wire)]).unwrap();
        let [Update::Samples(samples)] = &chart[..] else {
            panic!("expected both samples")
        };
        assert_eq!((samples[0].value, samples[1].value), (12., 38.));
        assert_eq!(decoder.logs.rows[0].1.text, "[ITM 0 · 4 µs] legacy");
    }
    #[test]
    fn a_stalled_reader_catches_up_in_wire_order() {
        use futures::StreamExt;
        let mut decoder = Decoder::default();
        let (mut tx, mut rx) = futures::channel::mpsc::channel(1);
        let row = |t| {
            bytes(
                Stream::Stderr,
                format!("{{\"t\":\"stream_batch\",\"samples\":[[7,{t},2]]}}\n").as_bytes(),
            )
        };
        for t in 0..10 {
            decoder.deliver([row(t)], &mut tx).unwrap();
        }
        assert!(decoder.pending_samples > 0);
        let mut times = Vec::new();
        futures::executor::block_on(async {
            while times.len() < 10 {
                for u in rx.next().await.unwrap().charts {
                    if let Update::Samples(rows) = u {
                        times.extend(rows.into_iter().map(|s| s.t_ns));
                    }
                }
                decoder.deliver([], &mut tx).unwrap();
            }
        });
        assert_eq!(times, (0..10).collect::<Vec<_>>());
    }
    #[test]
    fn interleaved_report_and_split_sample_batch_keep_nanoseconds() {
        let mut d = Decoder::default();
        assert!(
            d.read([bytes(Stream::Stderr, br#"{"t":"stream_ba"#)])
                .unwrap()
                .is_empty()
        );
        let updates = d
            .read([
                bytes(Stream::Stdout, b"[headless] State: Recording\n"),
                bytes(
                    Stream::Stderr,
                    b"tch\",\"samples\":[[21,1001,1.25],[22,1002,null]]}\n",
                ),
                bytes(
                    Stream::Stdout,
                    b"{\"path\":\"capture.vadb\"}\n[headless] capture done\n",
                ),
            ])
            .unwrap();
        assert!(d.recording);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&d.report).unwrap()["path"],
            "capture.vadb"
        );
        let [Update::Samples(rows)] = updates.as_slice() else {
            panic!("expected one batch")
        };
        assert_eq!(
            (rows[0].channel, rows[0].t_ns, rows[0].value),
            (21, 1001, 1.25)
        );
        assert!(rows[1].value.is_nan());
    }
}
