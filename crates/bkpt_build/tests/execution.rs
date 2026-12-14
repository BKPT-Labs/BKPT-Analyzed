// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(
    clippy::disallowed_methods,
    reason = "Controlled subprocess lifecycle fixtures never run on the UI thread"
)]

use anyhow::Result;
use bkpt_build::execution::{self, Cleanup, CommandSpec, OutputBuffer, RunControl, ToolStatus};
use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[test]
fn fixture_process() {
    let Ok(mode) = std::env::var("BKPT_BUILD_FIXTURE") else {
        return;
    };
    match mode.as_str() {
        "output" => {
            println!("{}", std::env::var("BKPT_BUILD_TEXT").expect("text"));
            eprintln!("stderr marker");
        }
        "flood" => {
            for _ in 0..512 {
                std::io::stdout().write_all(&[b'x'; 4096]).expect("stdout");
                std::io::stderr().write_all(&[b'e'; 4096]).expect("stderr");
            }
        }
        "exit" => std::process::exit(17),
        "leaf" => std::thread::sleep(Duration::from_secs(15)),
        "writing-leaf" => loop {
            std::io::stdout()
                .write_all(&[b'w'; 4096])
                .expect("write orphan output");
            std::thread::sleep(Duration::from_millis(1));
        },
        "parent" | "orphan" | "writing-orphan" => {
            let mut command =
                std::process::Command::new(std::env::current_exe().expect("executable"));
            command
                .args(["--exact", "fixture_process", "--nocapture"])
                .env(
                    "BKPT_BUILD_FIXTURE",
                    if mode == "writing-orphan" {
                        "writing-leaf"
                    } else {
                        "leaf"
                    },
                );
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x08000000);
            }
            let mut child = command.spawn().expect("leaf");
            std::fs::write(
                std::env::var("BKPT_BUILD_MARKER").expect("marker"),
                child.id().to_string(),
            )
            .expect("write pid");
            if mode != "parent" {
                std::process::exit(0);
            }
            child.wait().expect("leaf exit");
        }
        _ => panic!("unknown fixture"),
    }
}

fn fixture(root: &Path, mode: &str) -> Result<CommandSpec> {
    let mut environment = execution::base_environment();
    environment.insert("BKPT_BUILD_FIXTURE".into(), mode.into());
    environment.insert(
        "BKPT_BUILD_TEXT".into(),
        "spaces Ω ' \" $HOME %PATH% & ()".into(),
    );
    environment.insert(
        "BKPT_BUILD_MARKER".into(),
        root.join("child.pid").to_string_lossy().into_owned(),
    );
    Ok(CommandSpec {
        executable: std::env::current_exe()?,
        arguments: vec![
            "--exact".into(),
            "fixture_process".into(),
            "--nocapture".into(),
        ],
        directory: root.to_path_buf(),
        environment,
    })
}

fn controls() -> Result<RunControl> {
    Ok(RunControl {
        cancelled: Arc::new(AtomicBool::new(false)),
        output: Arc::new(Mutex::new(OutputBuffer::new(16384)?)),
        timeout: Duration::from_secs(10),
    })
}
fn worker() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bkpt-build-worker"))
}

#[tokio::test]
async fn owned_worker_preserves_environment_status_and_bounded_both_streams() -> Result<()> {
    let root = tempfile::Builder::new()
        .prefix("BKPT build Ω spaces ")
        .tempdir()?;
    for mode in ["output", "flood", "exit"] {
        let control = controls()?;
        let output = control.output.clone();
        let result = execution::run(&worker(), fixture(root.path(), mode)?, control).await?;
        assert_eq!(result.succeeded(), mode != "exit", "{result:?}");
        assert_eq!(
            result.status,
            ToolStatus::Exited(if mode == "exit" { 17 } else { 0 })
        );
        assert_ne!(result.cleanup, Cleanup::Failed);
        let output = output.lock().expect("output");
        assert!(output.retained_bytes() <= 16384);
        if mode == "flood" {
            assert!(output.dropped_bytes > 2_000_000);
        }
        if mode == "output" {
            let text = output
                .chunks()
                .iter()
                .map(|chunk| String::from_utf8_lossy(&chunk.bytes))
                .collect::<String>();
            assert!(text.contains("spaces Ω ' \" $HOME %PATH% & ()"));
            assert!(text.contains("stderr marker"));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn running(pid: u32) -> bool {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::*};
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(handle, 0) == 258;
        CloseHandle(handle);
        alive
    }
}

#[cfg(unix)]
fn running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // A killed orphan may await init's reap; a zombie can no longer execute.
        if status
            .rsplit_once(") ")
            .is_some_and(|(_, fields)| fields.starts_with("Z "))
        {
            return false;
        }
    }
    unsafe { libc::kill(pid as _, 0) == 0 }
}

#[tokio::test]
async fn cancellation_and_orphaned_output_finish_with_owned_tree_cleanup() -> Result<()> {
    for mode in ["parent", "orphan", "writing-orphan"] {
        let root = tempfile::tempdir()?;
        let control = controls()?;
        let cancel = control.cancelled.clone();
        let spec = fixture(root.path(), mode)?;
        let task = tokio::spawn(async move { execution::run(&worker(), spec, control).await });
        let marker = root.path().join("child.pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let pid: u32 = loop {
            if let Ok(bytes) = std::fs::read_to_string(&marker) {
                if let Ok(pid) = bytes.parse() {
                    break pid;
                }
            }
            if std::time::Instant::now() > deadline {
                cancel.store(true, Ordering::Release);
                task.await??;
                anyhow::bail!("Fixture did not start child");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        if mode == "parent" {
            cancel.store(true, Ordering::Release);
        }
        let result = task.await??;
        assert!(!result.succeeded());
        assert_eq!(result.cancelled, mode == "parent");
        if mode != "parent" {
            assert_eq!(result.status, ToolStatus::Exited(0));
            assert!(!result.output_complete);
        }
        assert_ne!(result.cleanup, Cleanup::Failed, "{result:?}");
        {
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while running(pid) && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                !running(pid),
                "owned grandchild {pid} remained alive after {mode}: {result:?}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn timeout_and_pre_cancel_never_report_success() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut control = controls()?;
    control.timeout = Duration::from_millis(100);
    let result = execution::run(&worker(), fixture(root.path(), "leaf")?, control).await?;
    assert!(result.timed_out && !result.succeeded());
    let control = controls()?;
    control.cancelled.store(true, Ordering::Release);
    let result = execution::run(&worker(), fixture(root.path(), "output")?, control).await?;
    assert!(result.cancelled && !result.succeeded());
    assert_eq!(result.cleanup, Cleanup::NotStarted);
    Ok(())
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn request_delivery_obeys_cancel_and_deadline_if_worker_never_reads() -> Result<()> {
    let root = tempfile::tempdir()?;
    for cancel in [false, true] {
        let mut spec = fixture(root.path(), "output")?;
        spec.arguments.push("x".repeat(900_000));
        let mut control = controls()?;
        if cancel {
            let flag = control.cancelled.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                flag.store(true, Ordering::Release);
            });
        } else {
            control.timeout = Duration::from_millis(100);
        }
        let start = std::time::Instant::now();
        let result = execution::run(
            Path::new(env!("CARGO_BIN_EXE_bkpt-stalled-worker-fixture")),
            spec,
            control,
        )
        .await?;
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(result.cancelled, cancel);
        assert_eq!(result.timed_out, !cancel);
        assert_ne!(result.cleanup, Cleanup::Failed);
    }
    Ok(())
}
