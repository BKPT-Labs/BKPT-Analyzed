// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use std::{io::Read, process::Stdio, time::Instant};
use tokio::io::AsyncWriteExt;

fn fixture_command() -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "process_scope::tests::fixture_process",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

#[test]
#[allow(
    clippy::zombie_processes,
    reason = "Fixture deliberately orphans a child to test scope cleanup"
)]
fn fixture_process() {
    let Ok(directory) = std::env::var("BKPT_SCOPE_FIXTURE") else {
        return;
    };
    if std::env::var_os("BKPT_SCOPE_HELPER").is_some() {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    // The test assigns the engine to its scope before allowing child creation.
    std::io::stdin().read_exact(&mut [0]).unwrap();
    let clean = std::env::var("BKPT_SCOPE_CLEAN").unwrap_or_default();
    if clean == "empty" {
        return;
    }
    let mut helper = fixture_command();
    helper.env("BKPT_SCOPE_HELPER", "1");
    let mut helper = helper.spawn().unwrap();
    std::fs::write(
        std::path::Path::new(&directory).join("helper"),
        helper.id().to_string(),
    )
    .unwrap();
    if clean == "reaped" {
        helper.kill().unwrap();
        helper.wait().unwrap();
        return;
    }
    if std::env::var_os("BKPT_SCOPE_NATURAL").is_some() {
        return;
    }
    std::thread::sleep(Duration::from_secs(30));
    let _ = helper.kill();
    let _ = helper.wait();
}

#[cfg(windows)]
fn running(pid: u32) -> bool {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::*};
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let running = WaitForSingleObject(handle, 0) == 258;
        CloseHandle(handle);
        running
    }
}
#[cfg(unix)]
fn running(pid: u32) -> bool {
    unsafe { libc::kill(pid as _, 0) == 0 }
}

#[tokio::test]
async fn graceful_and_forced_exit_reap_owned_helpers_and_preserve_other_processes() {
    for natural in [false, true] {
        let directory =
            std::env::temp_dir().join(format!("bkpt-scope-{}-{natural}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let marker = directory.join("helper");
        let _ = std::fs::remove_file(&marker);
        let mut unrelated = fixture_command();
        unrelated
            .env("BKPT_SCOPE_FIXTURE", &directory)
            .env("BKPT_SCOPE_HELPER", "1");
        let mut unrelated = unrelated.spawn().unwrap();
        let mut command = fixture_command();
        command.env("BKPT_SCOPE_FIXTURE", &directory);
        if natural {
            command.env("BKPT_SCOPE_NATURAL", "1");
        }
        let mut command = Command::from(command);
        let mut scope = ProcessScope::new(&mut command).unwrap();
        let mut child = command.spawn().unwrap();
        scope.attach(&child).unwrap();
        child.stdin.take().unwrap().write_all(&[1]).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let helper: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&marker) {
                if let Ok(pid) = text.parse() {
                    break pid;
                }
            }
            assert!(
                Instant::now() < deadline,
                "Fixture failed to create its helper"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(running(helper));
        #[cfg(target_os = "macos")]
        {
            if natural {
                wait_for_unreaped_exit(&scope).await;
            }
            assert!(!macos::only_zombies(child.id().unwrap() as _).unwrap());
        }
        let (code, forced, released) = scope.finish(&mut child, Duration::from_millis(250)).await;
        let other_alive = unrelated.try_wait().unwrap().is_none();
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        assert!(released, "Owned processes must be gone");
        assert_eq!(forced, !natural);
        if natural {
            assert_eq!(code, Some(0));
        }
        assert!(other_alive, "Unrelated process must survive");
        #[cfg(windows)]
        {
            // The job reports zero active processes a moment before the last
            // process object is signalled; give the kernel that moment.
            let deadline = Instant::now() + Duration::from_secs(2);
            while running(helper) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!running(helper), "Descendant survived engine exit");
        }
        std::fs::remove_file(marker).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}

#[tokio::test]
async fn clean_exit_without_live_helpers_confirms_release() {
    for clean in ["empty", "reaped"] {
        let directory =
            std::env::temp_dir().join(format!("bkpt-scope-{}-{clean}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let mut command = fixture_command();
        command
            .env("BKPT_SCOPE_FIXTURE", &directory)
            .env("BKPT_SCOPE_CLEAN", clean);
        let mut command = Command::from(command);
        command.kill_on_drop(true);
        let mut scope = ProcessScope::new(&mut command).unwrap();
        let mut child = command.spawn().unwrap();
        scope.attach(&child).unwrap();
        child.stdin.take().unwrap().write_all(&[1]).await.unwrap();
        #[cfg(target_os = "macos")]
        {
            wait_for_unreaped_exit(&scope).await;
            assert!(macos::only_zombies(child.id().unwrap() as _).unwrap());
        }
        let result = scope.finish(&mut child, Duration::from_secs(5)).await;
        if clean == "reaped" {
            std::fs::remove_file(directory.join("helper")).unwrap();
        }
        std::fs::remove_dir(directory).unwrap();
        assert_eq!(result, (Some(0), false, true), "Clean exit: {clean}");
        // Repeated cleanup must not signal a group after reaping its leader.
        assert_eq!(
            scope.finish(&mut child, Duration::from_secs(1)).await,
            result
        );
    }
}

#[cfg(target_os = "macos")]
async fn wait_for_unreaped_exit(scope: &ProcessScope) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !scope.0.exited().unwrap() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Fixture failed to exit");
}
