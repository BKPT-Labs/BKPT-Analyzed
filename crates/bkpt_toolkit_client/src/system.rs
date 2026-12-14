// SPDX-License-Identifier: GPL-3.0-or-later
//! One-shot queries over an immutable system design snapshot.
use anyhow::{Context as _, Result, ensure};
use futures::{AsyncReadExt as _, AsyncWriteExt as _, future::Either};
use std::{path::Path, process::Stdio, time::Duration};

#[allow(
    clippy::disallowed_methods,
    reason = "Bound the lifetime of a real Toolkit subprocess"
)]
pub async fn run(executable: &Path, args: &[String], design: &str) -> Result<Vec<u8>> {
    let mut arguments = args.to_vec();
    arguments.extend(["--design".to_owned(), "-".to_owned()]);
    exchange(executable, &arguments, design).await
}

/// Cache the CLI contract by executable identity. Replacing the binary at the same
/// path must invalidate the result, including for old installations.
pub async fn supports_studio_graph(executable: &Path) -> Result<bool> {
    use std::{collections::VecDeque, path::PathBuf, sync::LazyLock, time::SystemTime};
    type Entry = (PathBuf, u64, SystemTime, bool);
    static CHECKED: LazyLock<futures::lock::Mutex<VecDeque<Entry>>> =
        LazyLock::new(Default::default);

    let metadata = std::fs::metadata(executable)?;
    let stamp = metadata.modified()?;
    let mut cache = CHECKED.lock().await;
    if let Some((_, _, _, supported)) = cache.iter().find(|(path, len, modified, _)| {
        path == executable && *len == metadata.len() && *modified == stamp
    }) {
        return Ok(*supported);
    }
    let commands = exchange(executable, &["--help".to_owned()], "").await?;
    let commands = String::from_utf8_lossy(&commands);
    let has_command = |name| {
        commands
            .lines()
            .any(|line| line.split_whitespace().next() == Some(name))
    };
    let supported = if has_command("project") && has_command("review-map") {
        let contract: serde_json::Value = serde_json::from_slice(&schema(executable).await?)?;
        let pages = exchange(
            executable,
            &["review-map".to_owned(), "--help".to_owned()],
            "",
        )
        .await?;
        let pages = String::from_utf8_lossy(&pages);
        contract.pointer("/x-bkpt-projection/unreviewed_source_flows").and_then(serde_json::Value::as_bool) == Some(true)
            && contract.pointer("/x-bkpt-projection/flow_review").and_then(serde_json::Value::as_bool) == Some(true)
            && contract.pointer("/x-bkpt-projection/individual_flow_review").and_then(serde_json::Value::as_bool) == Some(true)
            && ["--offset", "--limit"]
                .iter()
                .all(|flag| pages.split_whitespace().any(|word| word == *flag))
    } else {
        false
    };
    if !supported {
        log::warn!("Graph engine {} lacks the commands used by Studio. Checking for a compatible bundled engine.", executable.display());
    }
    cache.retain(|(path, _, _, _)| path != executable);
    if cache.len() == 4 {
        cache.pop_front();
    }
    cache.push_back((executable.to_owned(), metadata.len(), stamp, supported));
    Ok(supported)
}

/// The JSON Schema of the design format this engine version reads.
pub async fn schema(executable: &Path) -> Result<Vec<u8>> {
    exchange(executable, &["schema".to_owned()], "").await
}

#[allow(
    clippy::disallowed_methods,
    reason = "Bound the lifetime of a real Toolkit subprocess"
)]
async fn exchange(executable: &Path, args: &[String], design: &str) -> Result<Vec<u8>> {
    ensure!(
        executable.is_absolute(),
        "Expected an absolute Toolkit path"
    );
    let mut command = std::process::Command::new(executable);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x08000000);
    }
    let mut child = smol::process::Command::from(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .reap_on_drop(true)
        .spawn()
        .with_context(|| {
            format!(
                "Cannot start system design engine at {}",
                executable.display()
            )
        })?;
    let mut input = child.stdin.take().context("Missing system engine stdin")?;
    let output = child
        .stdout
        .take()
        .context("Missing system engine stdout")?;
    let errors = child
        .stderr
        .take()
        .context("Missing system engine stderr")?;
    let exchange = async {
        let mut bytes = Vec::new();
        let write = async move {
            input.write_all(design.as_bytes()).await?;
            input.close().await
        };
        // A child can reject an option before reading stdin. Keep its diagnostic on failure.
        let bounded = async {
            output.take(1048578).read_to_end(&mut bytes).await?;
            ensure!(
                bytes.len() <= 1048577,
                "System design response exceeds 1 MiB"
            );
            anyhow::Ok(())
        };
        let (sent, (), diagnostic, status) = futures::try_join!(
            async { anyhow::Ok(write.await) },
            bounded,
            super::read_bounded(errors),
            async { anyhow::Ok(child.status().await?) }
        )?;
        ensure!(
            status.success(),
            "System design engine: {}",
            String::from_utf8_lossy(&diagnostic).trim()
        );
        sent?;
        if bytes.last() == Some(&10) {
            bytes.pop();
        }
        ensure!(
            bytes.len() <= 1048576,
            "System engine response exceeds 1 MiB"
        );
        anyhow::Ok(bytes)
    };
    match futures::future::select(
        Box::pin(exchange),
        Box::pin(smol::Timer::after(Duration::from_secs(12))),
    )
    .await
    {
        Either::Left((result, _)) => result,
        Either::Right(_) => anyhow::bail!("System design engine timed out"),
    }
}
