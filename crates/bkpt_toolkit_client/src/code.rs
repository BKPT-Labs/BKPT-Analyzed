// SPDX-License-Identifier: GPL-3.0-or-later
//! Thin transport only. Parsing, graph ownership and impact stay in Toolkit.
use anyhow::{Context as _, Result, ensure};
use bkpt_protocol::code::*;
use futures::{
    AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, future::Either, io::BufReader,
};
use std::{collections::VecDeque, path::Path, process::Stdio, time::Duration};

/// Why the service answers nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// It speaks another protocol than this app.
    Protocol { app: u32, service: u32 },
    Stopped,
}

impl std::fmt::Display for Broken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Protocol { app, service } => {
                write!(formatter, "Code service protocol mismatch: app requires {app}, service reports {service}")
            }
            Self::Stopped => write!(formatter, "Code service stopped; reindex to restart"),
        }
    }
}

impl std::error::Error for Broken {}

/// A write to a process that is gone fails with this.
fn stopped(error: std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::BrokenPipe { Broken::Stopped.into() } else { error.into() }
}

pub struct CodeClient {
    executable: std::path::PathBuf,
    _child: smol::process::Child,
    input: smol::process::ChildStdin,
    output: BufReader<smol::process::ChildStdout>,
    next_id: u64,
    healthy: bool,
    revision: u64,
    /// The commands the service has beyond those of its protocol version.
    commands: Vec<String>,
}

/// What reading saved files again led to.
#[derive(Debug, Default)]
pub struct Reloaded {
    /// The graph is another one when this is.
    pub revision: u64,
    pub coverage: Option<Coverage>,
    /// The files that were not taken, and why. They keep their last facts.
    pub refused: Vec<OmittedFile>,
}

impl CodeClient {
    pub async fn start(executable: &Path) -> Result<Self> {
        Self::launch(executable, true).await
    }
    pub async fn preview(executable: &Path) -> Result<Self> {
        Self::launch(executable, false).await
    }
    pub fn healthy(&self) -> bool {
        self.healthy
    }
    pub async fn stop(mut self) -> Result<()> {
        if self._child.try_status()?.is_none() {
            self._child.kill()?;
        }
        self._child.status().await?;
        Ok(())
    }
    /// Waits until the service is gone. Between two requests it sends
    /// nothing, so anything else that arrives breaks the connection too.
    pub async fn ended(&mut self) {
        if let Err(error) = self.output.fill_buf().await {
            log::warn!("Code service: {error}");
        }
        self.healthy = false;
    }
    pub fn uses(&self, executable: &Path) -> bool {
        self.executable == executable
    }
    async fn launch(executable: &Path, publish: bool) -> Result<Self> {
        ensure!(
            executable.is_absolute(),
            "Choose an absolute path to bkpt-code"
        );
        let mut command = std::process::Command::new(executable);
        command.arg("serve");
        if publish {
            command.arg("--publish");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x08000000);
        }
        let mut child = smol::process::Command::from(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .reap_on_drop(true)
            .spawn()
            .with_context(|| format!("Cannot start {}", executable.display()))?;
        let input = child.stdin.take().context("Missing code-service stdin")?;
        let output = BufReader::new(child.stdout.take().context("Missing code-service stdout")?);
        let mut client = Self {
            executable: executable.to_path_buf(),
            _child: child,
            input,
            output,
            next_id: 0,
            healthy: true,
            revision: 0,
            commands: Vec::new(),
        };
        let hello = client.request(Command::Hello).await.with_context(|| {
            format!(
                "Cannot connect to {}. Choose a bkpt-code build compatible with this app (protocol {CODE_PROTOCOL_VERSION}) in Indexer",
                executable.display()
            )
        })?;
        let Some(Output::Hello { commands, .. }) = hello.result else {
            anyhow::bail!("Selected executable is not a compatible BKPT code service");
        };
        client.commands = commands;
        Ok(client)
    }
    /// One request at a time. Timeout/cancellation poisons this connection;
    /// restarting creates a new baseline instead of accepting a stale reply.
    #[allow(
        clippy::disallowed_methods,
        reason = "This UI-independent transport bounds real subprocess I/O; its integration tests use real child processes, not GPUI's test executor"
    )]
    pub async fn request(&mut self, command: Command) -> Result<Response> {
        ensure!(
            self.healthy,
            "Code service connection was interrupted; reindex to restart"
        );
        self.next_id += 1;
        let id = self.next_id;
        let mut bytes = serde_json::to_vec(&Request { id, command })?;
        bytes.push(b'\n');
        ensure!(bytes.len() <= MAX_FRAME_BYTES, "Code request exceeds 4 MiB");
        self.healthy = false;
        let exchange = async {
            self.input.write_all(&bytes).await.map_err(stopped)?;
            self.input.flush().await.map_err(stopped)?;
            let mut response = Vec::new();
            (&mut self.output)
                .take(MAX_FRAME_BYTES as u64 + 1)
                .read_until(b'\n', &mut response)
                .await?;
            ensure!(!response.is_empty(), Broken::Stopped);
            ensure!(
                response.len() <= MAX_FRAME_BYTES && response.last() == Some(&b'\n'),
                "Code service closed or sent an invalid frame"
            );
            let response: Response = serde_json::from_slice(&response)?;
            ensure!(
                response.protocol == CODE_PROTOCOL_VERSION,
                Broken::Protocol { app: CODE_PROTOCOL_VERSION, service: response.protocol }
            );
            ensure!(
                response.id == id,
                "Code service returned request {}, expected {id}",
                response.id
            );
            ensure!(
                response.revision >= self.revision,
                "Code service returned a stale revision"
            );
            ensure!(
                response.result.is_some() != response.error.is_some(),
                "Invalid code service response"
            );
            anyhow::Ok(response)
        };
        let response = match futures::future::select(
            Box::pin(exchange),
            Box::pin(smol::Timer::after(Duration::from_secs(90))),
        )
        .await
        {
            Either::Left((response, _)) => response?,
            Either::Right(_) => anyhow::bail!("Code service timed out; reindex to restart"),
        };
        self.healthy = true;
        self.revision = response.revision;
        Ok(response)
    }

    /// Reads the saved files `paths` again. The service makes its graph once
    /// for all of them when it can, and else once for each. That is also done
    /// when it takes none of them, so that one does not cost the others theirs.
    pub async fn reload(&mut self, paths: Vec<String>, version: u64) -> Result<Reloaded> {
        let mut reloaded = Reloaded::default();
        let together = self.commands.iter().any(|command| command == RELOAD_MANY);
        let each = |paths: Vec<String>| paths.into_iter().map(|path| vec![path]);
        let mut requests: VecDeque<Vec<String>> = if together {
            VecDeque::from([paths])
        } else {
            each(paths).collect()
        };
        while let Some(paths) = requests.pop_front() {
            let command = match paths.as_slice() {
                [path] => Command::Reload {
                    path: path.clone(),
                    version,
                },
                _ => Command::ReloadMany {
                    paths: paths.clone(),
                    version,
                },
            };
            let response = self.request(command).await?;
            reloaded.revision = response.revision;
            match (response.result, response.error) {
                (Some(Output::Status { coverage }), _) => reloaded.coverage = Some(coverage),
                (Some(Output::Reloaded { coverage, refused }), _) => {
                    reloaded.coverage = Some(coverage);
                    reloaded.refused.extend(refused);
                }
                _ if paths.len() > 1 => requests.extend(each(paths)),
                (_, error) => {
                    let reason = error.unwrap_or_else(|| "Unexpected answer".to_owned());
                    let refused = paths.into_iter().map(|path| OmittedFile {
                        path,
                        reason: reason.clone(),
                    });
                    reloaded.refused.extend(refused);
                }
            }
        }
        Ok(reloaded)
    }

    pub async fn update(&mut self, path: String, version: u64, text: String) -> Result<Response> {
        ensure!(
            text.len() <= MAX_DISK_SOURCE_BYTES,
            "Document exceeds 8 MiB; live text was not applied"
        );
        // 256 KiB remains below 4 MiB even if every byte becomes a JSON Unicode escape.
        let mut offset = 0;
        loop {
            let mut end = (offset + 256 * 1024).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let complete = end == text.len();
            let response = self
                .request(Command::UpdateChunk {
                    path: path.clone(),
                    version,
                    offset,
                    text: text[offset..end].to_owned(),
                    complete,
                })
                .await?;
            if complete || response.error.is_some() {
                return Ok(response);
            }
            ensure!(
                matches!(response.result, Some(Output::ChunkAccepted)),
                "Invalid document chunk acknowledgement"
            );
            offset = end;
        }
    }
}
