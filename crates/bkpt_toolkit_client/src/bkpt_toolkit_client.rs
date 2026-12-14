// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, bail};
use futures::{AsyncRead, AsyncReadExt as _, future::Either};
use std::{path::Path, process::Stdio, time::Duration};

pub mod code;
pub mod configuration;
pub mod system;

const MAX_OUTPUT_BYTES: u64 = 8192;
pub const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolkitVersion {
    pub version: String,
}

pub async fn check_version(executable: &Path) -> Result<ToolkitVersion> {
    check_version_with_timeout(executable, VERSION_CHECK_TIMEOUT).await
}

#[allow(
    clippy::disallowed_methods,
    reason = "This UI-independent transport bounds real subprocess I/O; its integration tests use real child processes, not GPUI's test executor"
)]
pub async fn check_version_with_timeout(
    executable: &Path,
    timeout: Duration,
) -> Result<ToolkitVersion> {
    anyhow::ensure!(
        executable.is_absolute(),
        "Select an absolute path to the Toolkit executable"
    );
    let mut command = std::process::Command::new(executable);
    command.arg("--version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW: a GUI check must not open a console.
    }
    let mut command = smol::process::Command::from(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .reap_on_drop(true)
        .spawn()
        .with_context(|| format!("Could not start Toolkit at {}", executable.display()))?;
    let stdout = child
        .stdout
        .take()
        .context("Toolkit stdout was not available")?;
    let stderr = child
        .stderr
        .take()
        .context("Toolkit stderr was not available")?;
    let read_output = async {
        let (stdout, stderr, status) =
            futures::try_join!(read_bounded(stdout), read_bounded(stderr), async {
                child.status().await.context("Could not wait for Toolkit")
            },)?;
        if !status.success() {
            bail!(
                "Toolkit --version failed ({status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            );
        }
        let output = std::str::from_utf8(&stdout)
            .context("Toolkit version was not UTF-8")?
            .trim();
        let Some(version) = output.strip_prefix("bkpt ") else {
            bail!("The selected program did not identify itself as BKPT Toolkit");
        };
        anyhow::ensure!(
            !version.is_empty() && !version.contains(['\n', '\r']),
            "Toolkit returned an invalid version"
        );
        Ok(ToolkitVersion {
            version: version.to_owned(),
        })
    };
    let result =
        match futures::future::select(Box::pin(read_output), Box::pin(smol::Timer::after(timeout)))
            .await
        {
            Either::Left((result, _timer)) => result,
            Either::Right((_instant, pending_read)) => {
                drop(pending_read);
                Err(anyhow::anyhow!(
                    "Toolkit --version timed out after {} seconds",
                    timeout.as_secs_f32()
                ))
            }
        };
    if result.is_err() && child.try_status()?.is_none() {
        child
            .kill()
            .context("Could not terminate the Toolkit version check")?;
        child
            .status()
            .await
            .context("Could not reap the Toolkit version check")?;
    }
    result
}

async fn read_bounded(reader: impl AsyncRead + Unpin) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_OUTPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_OUTPUT_BYTES,
        "Toolkit version output exceeded {MAX_OUTPUT_BYTES} bytes"
    );
    Ok(bytes)
}
