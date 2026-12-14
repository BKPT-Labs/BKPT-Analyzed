// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, bail};
use futures::{AsyncRead, AsyncReadExt as _, future::Either};
use std::{path::Path, process::Stdio, time::Duration};

const MAX_OUTPUT_BYTES: u64 = 8192;

#[allow(
    clippy::disallowed_methods,
    reason = "This UI-independent transport bounds real subprocess I/O; its integration tests use real child processes, not GPUI's test executor"
)]
pub async fn version_output(
    executable: &Path,
    args: &[&str],
    product: &str,
    timeout: Duration,
) -> Result<Vec<u8>> {
    anyhow::ensure!(
        executable.is_absolute(),
        "Select an absolute path to the {product} executable"
    );
    let mut command = std::process::Command::new(executable);
    command.args(args);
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
        .with_context(|| format!("Could not start {product} at {}", executable.display()))?;
    let stdout = child
        .stdout
        .take()
        .with_context(|| format!("{product} stdout was not available"))?;
    let stderr = child
        .stderr
        .take()
        .with_context(|| format!("{product} stderr was not available"))?;
    let read_output = async {
        let (stdout, stderr, status) = futures::try_join!(
            read_bounded(product, stdout),
            read_bounded(product, stderr),
            async {
                child
                    .status()
                    .await
                    .with_context(|| format!("Could not wait for {product}"))
            },
        )?;
        if !status.success() {
            bail!(
                "{product} version failed ({status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            );
        }
        Ok(stdout)
    };
    let result =
        match futures::future::select(Box::pin(read_output), Box::pin(smol::Timer::after(timeout)))
            .await
        {
            Either::Left((result, _timer)) => result,
            Either::Right((_instant, pending_read)) => {
                drop(pending_read);
                Err(anyhow::anyhow!(
                    "{product} version timed out after {} seconds",
                    timeout.as_secs_f32()
                ))
            }
        };
    if result.is_err() && child.try_status()?.is_none() {
        child
            .kill()
            .with_context(|| format!("Could not terminate the {product} version check"))?;
        child
            .status()
            .await
            .with_context(|| format!("Could not reap the {product} version check"))?;
    }
    result
}

pub async fn read_bounded(product: &str, reader: impl AsyncRead + Unpin) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_OUTPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_OUTPUT_BYTES,
        "{product} version output exceeded {MAX_OUTPUT_BYTES} bytes"
    );
    Ok(bytes)
}
