// SPDX-License-Identifier: GPL-3.0-or-later
//! One supervised ViewAlyzer process streams the selected physical endpoints.
use super::{Decoder, SenderToChart};
use super::{capture_command, capture_executable, capture_serial, freeze_config, live_timeline};
use anyhow::{Context as _, Result, ensure};
use bkpt_build::execution::{
    self, Cleanup, CommandSpec, OutputBuffer, OutputChunk, RunControl, Stream,
};
use bkpt_debug_runtime::flash::{ProbeClient, reserve_streaming_probe, retain_unconfirmed_probe};
use bkpt_toolkit_client::configuration;
use futures::channel::oneshot;
use serde_json::Value;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

type Outcome = Result<(Option<PathBuf>, Option<String>)>;

pub(super) struct Target {
    endpoint: Value,
    elf: PathBuf,
}

impl Target {
    pub fn from_binding(endpoint: &str, elf: PathBuf) -> Result<Self> {
        let route = if let Some((ap, scs)) = endpoint
            .strip_prefix("ap")
            .and_then(|e| e.split_once(":0x"))
        {
            json!({"architecture":"arm","ap":ap.parse::<u8>()?,
                "scs_base":u64::from_str_radix(scs, 16)?})
        } else if let Some(hart) = endpoint.strip_prefix("hart:") {
            json!({"architecture":"riscv","hart":hart.parse::<u32>()?})
        } else {
            anyhow::bail!(
                "Choose a physical recorder endpoint in Debug Setup. Cannot route {endpoint}."
            );
        };
        Ok(Self {
            endpoint: route,
            elf,
        })
    }
}

pub(super) struct Plan {
    pub target: Target,
    pub scratch: tempfile::TempDir,
    pub cancel: Arc<AtomicBool>,
}

pub(super) struct Member {
    target: Target,
    scratch: tempfile::TempDir,
    demand: live_timeline::Demand,
    preview: Option<live_timeline::Preview>,
    decoder: Decoder,
    preview_warning: Option<String>,
    tx: Option<SenderToChart>,
    ready: Option<oneshot::Sender<()>>,
    finished: Option<oneshot::Sender<Outcome>>,
    output: PathBuf,
}

impl Member {
    pub fn new(
        target: Target,
        scratch: tempfile::TempDir,
        demand: live_timeline::Demand,
        tx: SenderToChart,
        ready: oneshot::Sender<()>,
        finished: oneshot::Sender<Outcome>,
    ) -> Self {
        Self {
            target,
            scratch,
            demand,
            preview: None,
            decoder: Decoder::default(),
            preview_warning: None,
            tx: Some(tx),
            ready: Some(ready),
            finished: Some(finished),
            output: PathBuf::new(),
        }
    }

    fn prepare(&mut self, folder: &Path) -> Result<Value> {
        self.output = folder.join(format!("capture-{}.vadb", uuid::Uuid::new_v4()));
        let dir = self.scratch.path();
        self.preview = Some(live_timeline::Preview::start(dir, self.demand.clone())?);
        ensure!(
            !dir.join("stop").exists(),
            "Capture stopped before acquisition"
        );
        Ok(
            json!({"endpoint": self.target.endpoint, "elf": self.target.elf, "output": self.output,
            "timeline_control":dir, "stop_file":dir.join("stop")}),
        )
    }

    fn outcome(&self, code: i32) -> Outcome {
        let report = serde_json::from_str::<Value>(&self.decoder.report).unwrap_or(Value::Null);
        if code != 0 {
            let message = report["message"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.decoder.diagnostic);
            anyhow::bail!("ViewAlyzer exited with {code}. {message}");
        }
        let path = report["path"]
            .as_str()
            .map(PathBuf::from)
            .context("Missing finalized recording")?;
        ensure!(
            path.is_file() && fs::canonicalize(&path)? == fs::canonicalize(&self.output)?,
            "Invalid finalized recording {}",
            path.display()
        );
        Ok((Some(path), self.preview_warning.clone()))
    }

    async fn frame(&mut self, stream: u8, data: &[u8]) -> Result<()> {
        ensure!(
            self.finished.is_some(),
            "Received more data for a finalized source"
        );
        if stream == 2 {
            let code = i32::from_le_bytes(data.try_into().context("Invalid member exit frame")?);
            let mut tx = self.tx.take().context("Capture source has closed")?;
            if self.preview_warning.is_none() {
                self.preview_warning = self
                    .decoder
                    .finish(&mut tx)
                    .await
                    .err()
                    .map(|e| format!("Live preview: {e:#}"));
            }
            let result = self.outcome(code);
            if let Some(finished) = self.finished.take() {
                let _ = finished.send(result);
            }
            self.preview = None;
        } else {
            let stream = match stream {
                0 => Stream::Stdout,
                1 => Stream::Stderr,
                _ => anyhow::bail!("Invalid recorder stream"),
            };
            let chunk = OutputChunk {
                stream,
                bytes: data.to_vec(),
            };
            if self.preview_warning.is_none() {
                let result = self.decoder.deliver(
                    [chunk],
                    self.tx.as_mut().context("Capture source has closed")?,
                );
                if let Err(error) = result {
                    self.preview_warning = Some(format!("Live preview: {error:#}"));
                }
            } else if stream == Stream::Stdout {
                self.decoder.read([chunk])?;
            }
            if self.decoder.recording {
                if let Some(ready) = self.ready.take() {
                    let _ = ready.send(());
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Frames {
    header: bool,
    bytes: Vec<u8>,
}

impl Frames {
    async fn read(&mut self, data: &[u8], members: &mut [Member]) -> Result<()> {
        self.bytes.extend_from_slice(data);
        let mut offset = 0;
        if !self.header {
            if self.bytes.len() < 5 {
                return Ok(());
            }
            if !self.bytes.starts_with(b"VAGR1") {
                // Preflight errors are ordinary CLI JSON, not binary frames.
                ensure!(self.bytes.len() <= 64 * 1024, "Invalid capture-group reply");
                return Ok(());
            }
            self.header = true;
            offset = 5;
        }
        while self.bytes.len() - offset >= 6 {
            let frame = &self.bytes[offset..];
            let length = u32::from_le_bytes(frame[2..6].try_into()?) as usize;
            ensure!(length <= 32768, "Invalid capture-group frame length");
            if frame.len() < 6 + length {
                break;
            }
            let member = members
                .get_mut(usize::from(frame[0]))
                .context("Invalid capture source index")?;
            member.frame(frame[1], &frame[6..6 + length]).await?;
            offset += 6 + length;
        }
        self.bytes.drain(..offset);
        Ok(())
    }
}

async fn query(worker: &Path, command: CommandSpec, cancel: Arc<AtomicBool>) -> Result<Value> {
    let output = Arc::new(Mutex::new(OutputBuffer::new(256 * 1024)?));
    let result = execution::run(
        worker,
        command,
        RunControl {
            cancelled: cancel,
            output: output.clone(),
            timeout: Duration::from_secs(30),
        },
    )
    .await?;
    let retained = output.lock().unwrap_or_else(|p| p.into_inner());
    ensure!(
        retained.dropped_bytes == 0,
        "Incomplete ViewAlyzer setup response"
    );
    let collect = |stdout| {
        retained
            .chunks()
            .iter()
            .filter(|c| (c.stream == Stream::Stdout) == stdout)
            .flat_map(|c| c.bytes.iter().copied())
            .collect::<Vec<_>>()
    };
    let stdout = collect(true);
    ensure!(
        result.succeeded(),
        "ViewAlyzer setup failed. {} {}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&collect(false))
    );
    Ok(serde_json::from_slice(&stdout)?)
}

async fn run(
    root: &Path,
    config: &Path,
    reset: Option<bool>,
    cancel: Arc<AtomicBool>,
    members: &mut [Member],
) -> Result<()> {
    let worker = std::env::current_exe()?;
    let executable = capture_executable(Some(root))?;
    let scratch = tempfile::tempdir()?;
    let frozen = scratch.path().join("capture.vacf");
    freeze_config(config, &frozen, None)?;
    let command = |args| capture_command(&executable, config.parent().unwrap_or(root), args);
    let headless = |verb: &str| vec!["--headless".to_owned(), verb.to_owned()];
    let mut args = headless("config");
    args.extend(["--config".into(), frozen.to_string_lossy().into_owned()]);
    let info = query(&worker, command(args), cancel.clone()).await?;
    ensure!(info["capture_error"].is_null(), "{}", info["capture_error"]);
    let (kind, configured) = info["probe_spec"]
        .as_str()
        .and_then(|v| v.split_once(':'))
        .context("Choose a RAM recorder probe in the capture config")?;
    ensure!(
        matches!(kind, "jlink" | "stlink"),
        "Unsupported group probe {kind}"
    );
    let probes = query(&worker, command(headless("probes")), cancel.clone()).await?;
    let hardware = configuration::load_workspace(root, None)?.local.hardware;
    let (serial, same) = capture_serial(kind, configured, Some(&hardware), &probes)?;
    ensure!(
        same,
        "Capture settings and Debug Setup select different probes"
    );
    let folder = root.join(".va").join("trace");
    fs::create_dir_all(&folder)?;
    let sources = members
        .iter_mut()
        .map(|m| m.prepare(&folder))
        .collect::<Result<Vec<_>>>()?;
    let manifest = scratch.path().join("group.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({"config":frozen, "sources":sources,
        "probe_kind":kind, "serial":serial, "reset_board":reset}))?,
    )?;
    // A recorder predating capture-group must reject the verb. In legacy flag
    // syntax an unrecognized word after --headless can select ordinary capture.
    let mut args = vec!["capture-group".to_owned(), "--headless".to_owned()];
    args.extend(["--manifest".into(), manifest.to_string_lossy().into_owned()]);
    let output = Arc::new(Mutex::new(OutputBuffer::new(8 * 1024 * 1024)?));
    let lease = reserve_streaming_probe(kind, &serial, ProbeClient::ViewAlyzer)
        .map_err(anyhow::Error::msg)?;
    let task = execution::run(
        &worker,
        command(args),
        RunControl {
            cancelled: cancel.clone(),
            output: output.clone(),
            timeout: Duration::MAX,
        },
    );
    tokio::pin!(task);
    let mut frames = Frames::default();
    let mut error = None;
    let mut stop_deadline = None;
    let mut diagnostic = Vec::new();
    let result = loop {
        let finished = tokio::select! { r = &mut task => Some(r), _ = tokio::time::sleep(Duration::from_millis(16)) => None };
        let (chunks, dropped) = {
            let mut output = output.lock().unwrap_or_else(|p| p.into_inner());
            (output.take_chunks(), output.dropped_bytes)
        };
        if error.is_none() {
            let process = async {
                ensure!(dropped == 0, "Lost capture-group frame data");
                for chunk in chunks {
                    if chunk.stream == Stream::Stdout {
                        frames.read(&chunk.bytes, members).await?;
                    } else {
                        diagnostic.extend(
                            chunk
                                .bytes
                                .iter()
                                .take(4096usize.saturating_sub(diagnostic.len())),
                        );
                    }
                }
                for member in members.iter_mut() {
                    if let Some(frame) = member.preview.as_ref().and_then(|preview| preview.take())
                    {
                        member.decoder.timeline(frame);
                        if let Some(tx) = &mut member.tx {
                            if member.preview_warning.is_none() {
                                member.preview_warning = member
                                    .decoder
                                    .deliver([], tx)
                                    .err()
                                    .map(|e| format!("Live preview: {e:#}"));
                            }
                        }
                    }
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(cause) = process {
                for member in members.iter().filter(|m| m.finished.is_some()) {
                    if fs::write(member.scratch.path().join("stop"), b"stop").is_err() {
                        cancel.store(true, Ordering::Release);
                    }
                }
                stop_deadline = Some(std::time::Instant::now() + Duration::from_secs(30));
                error = Some(cause);
            }
        }
        if stop_deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            cancel.store(true, Ordering::Release);
        }
        if let Some(result) = finished {
            break result;
        }
    }?;
    if result.cleanup == Cleanup::Failed {
        lease.into_iter().for_each(retain_unconfirmed_probe);
        anyhow::bail!("Capture process cleanup could not be confirmed");
    }
    if let Some(error) = error {
        return Err(error);
    }
    if !frames.header {
        let report = serde_json::from_slice::<Value>(&frames.bytes).ok();
        let message = report
            .as_ref()
            .and_then(|r| r["message"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| String::from_utf8_lossy(&frames.bytes).trim().to_owned());
        anyhow::bail!(
            "ViewAlyzer could not start grouped capture. {message} {}",
            String::from_utf8_lossy(&diagnostic)
        );
    }
    ensure!(
        frames.bytes.is_empty() && members.iter().all(|m| m.finished.is_none()),
        "Capture group closed without a complete result. {}",
        String::from_utf8_lossy(&diagnostic)
    );
    ensure!(
        result.succeeded(),
        "ViewAlyzer group exited with {:?} (output complete: {}). {}",
        result.status,
        result.output_complete,
        String::from_utf8_lossy(&diagnostic)
    );
    Ok(())
}

pub(super) fn record(
    root: PathBuf,
    config: PathBuf,
    reset: Option<bool>,
    cancel: Arc<AtomicBool>,
    mut members: Vec<Member>,
) -> Result<()> {
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(run(&root, &config, reset, cancel, &mut members)));
    if let Err(error) = &result {
        for member in &mut members {
            if let Some(done) = member.finished.take() {
                let _ = done.send(Err(anyhow::anyhow!("{error:#}")));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freezing_capture_settings_keeps_symbol_paths_and_applies_only_the_chosen_reset() {
        let root = tempfile::tempdir().unwrap();
        let board = root.path().join("board.vacf");
        let copy = tempfile::tempdir().unwrap();
        let frozen = copy.path().join("capture.vacf");
        fs::write(
            &board,
            br#"{"elf":"app.elf","map":"app.map","no-reset":false}"#,
        )
        .unwrap();
        for (policy, expected) in [(None, false), (Some(false), true), (Some(true), false)] {
            freeze_config(&board, &frozen, policy).unwrap();
            let config: Value = serde_json::from_slice(&fs::read(&frozen).unwrap()).unwrap();
            assert_eq!(config["elf"], json!(root.path().join("app.elf")));
            assert_eq!(config["map"], json!(root.path().join("app.map")));
            assert_eq!(config["no-reset"], expected);
        }
        let original: Value = serde_json::from_slice(&fs::read(&board).unwrap()).unwrap();
        assert_eq!(original["no-reset"], false);
        assert_eq!(original["elf"], "app.elf");
    }

    #[test]
    fn corrupt_frames_are_rejected_before_dispatch() {
        futures::executor::block_on(async {
            for (source, size, expected) in [(7, 0u32, "source index"), (0, 32769, "frame length")]
            {
                let mut wire = b"VAGR1".to_vec();
                wire.extend([source, 0]);
                wire.extend(size.to_le_bytes());
                let result = Frames::default().read(&wire, &mut []).await;
                assert!(result.unwrap_err().to_string().contains(expected));
            }
        });
    }

    #[test]
    fn interleaved_frames_keep_renamed_images_and_results_on_their_endpoints() {
        futures::executor::block_on(async {
            let root = tempfile::tempdir().unwrap();
            let routes = [
                ("radio", "ap3:0xe000e000", 3),
                ("doritos", "ap0:0xe000e000", 0),
            ];
            let mut members = Vec::new();
            let mut results = Vec::new();
            let mut receivers = Vec::new();
            let mut paths = Vec::new();
            for (name, endpoint, ap) in routes {
                let elf = root.path().join(format!("{name}.elf"));
                let target = Target::from_binding(endpoint, elf.clone()).unwrap();
                let (tx, rx) = futures::channel::mpsc::channel(8);
                receivers.push(rx);
                let (ready, _) = oneshot::channel();
                let (done, result) = oneshot::channel();
                let mut member = Member::new(
                    target,
                    tempfile::tempdir().unwrap(),
                    Default::default(),
                    tx,
                    ready,
                    done,
                );
                let manifest = member.prepare(root.path()).unwrap();
                assert_eq!(
                    manifest["endpoint"],
                    json!({"architecture":"arm","ap":ap,"scs_base":0xe000_e000u32})
                );
                assert_eq!(manifest["elf"], json!(elf));
                fs::write(&member.output, []).unwrap();
                paths.push(member.output.clone());
                members.push(member);
                results.push(result);
            }
            let mut wire = b"VAGR1".to_vec();
            let mut frame = |source, stream, payload: &[u8]| {
                wire.extend([source, stream]);
                wire.extend((payload.len() as u32).to_le_bytes());
                wire.extend(payload);
            };
            for index in [1, 0] {
                let report = format!("{}\n", json!({"path": paths[index]}));
                frame(index as u8, 0, report.as_bytes());
            }
            for index in [0, 1] {
                frame(index, 2, &0i32.to_le_bytes());
            }
            let mut frames = Frames::default();
            for bytes in wire.chunks(3) {
                frames.read(bytes, &mut members).await.unwrap();
            }
            assert!(frames.bytes.is_empty());
            for (result, expected) in results.into_iter().zip(paths) {
                assert_eq!(result.await.unwrap().unwrap().0, Some(expected));
            }
        });
    }
}
