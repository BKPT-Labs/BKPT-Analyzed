// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(feature = "test-support")]
#![allow(
    clippy::disallowed_methods,
    reason = "Real child-process integration tests use wall-clock timers, independent of GPUI's simulated test executor"
)]

use bkpt_toolkit_client::{check_version, check_version_with_timeout};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

fn fixture(directory: &Path, name: &str) -> std::io::Result<PathBuf> {
    let path = directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_bkpt_fake_toolkit"), &path)?;
    Ok(path)
}

#[test]
fn checks_an_explicit_executable_with_spaces() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let executable = fixture(directory.path(), "valid toolkit")?;
    let result = smol::block_on(check_version(&executable))?;
    assert_eq!(result.version, "0.1.0");
    Ok(())
}

#[test]
fn reports_missing_wrong_and_failing_executables() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    assert!(smol::block_on(check_version(Path::new("bkpt"))).is_err());
    assert!(smol::block_on(check_version(&directory.path().join("missing"))).is_err());
    let wrong = fixture(directory.path(), "wrong")?;
    assert!(
        smol::block_on(check_version(&wrong))
            .expect_err("wrong program")
            .to_string()
            .contains("identify")
    );
    let failure = fixture(directory.path(), "failure")?;
    assert!(
        smol::block_on(check_version(&failure))
            .expect_err("failed command")
            .to_string()
            .contains("fixture error")
    );
    Ok(())
}

#[test]
fn bounds_output_before_waiting_for_a_noisy_program() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    for name in ["large", "large-stderr"] {
        let executable = fixture(directory.path(), name)?;
        let error = smol::block_on(check_version(&executable)).expect_err("oversized output");
        assert!(error.to_string().contains("exceeded"));
    }
    Ok(())
}

#[test]
fn timed_out_program_is_terminated() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let executable = fixture(directory.path(), "slow")?;
    let error = smol::block_on(check_version_with_timeout(
        &executable,
        Duration::from_secs(2),
    ))
    .expect_err("timeout");
    assert!(error.to_string().contains("timed out"));
    assert!(executable.with_extension("started").exists());
    std::thread::sleep(Duration::from_secs(3));
    assert!(!executable.with_extension("finished").exists());
    Ok(())
}

#[test]
fn cancelling_the_check_terminates_its_child() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let executable = fixture(directory.path(), "slow-cancel")?;
    smol::block_on(async {
        let started = async {
            for _ in 0..100 {
                if executable.with_extension("started").exists() {
                    return;
                }
                smol::Timer::after(Duration::from_millis(20)).await;
            }
            panic!("fixture did not start");
        };
        match futures::future::select(Box::pin(check_version(&executable)), Box::pin(started)).await
        {
            futures::future::Either::Left((result, _)) => {
                panic!("check ended before cancellation: {result:?}")
            }
            futures::future::Either::Right(((), pending)) => drop(pending),
        }
        smol::Timer::after(Duration::from_secs(5)).await;
        assert!(!executable.with_extension("finished").exists());
    });
    Ok(())
}
