// SPDX-License-Identifier: GPL-3.0-or-later
//! Subprocess acceptance driver, used by tests/test_client.py with test-tool.
//! Runs a real engine and typed client against simulated native/GDB processes.
use bkpt_client::{
    operations as op,
    protocol::{self, operations as a},
    *,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

type TestResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn require(condition: bool, message: &str) -> TestResult<()> {
    if condition {
        Ok(())
    } else {
        Err(std::io::Error::other(message).into())
    }
}
fn core(id: &str) -> CallOptions {
    CallOptions {
        scope: Some(protocol::Scope {
            core_id: id.into(),
            context_id: None,
        }),
        ..Default::default()
    }
}
async fn exercise(client: &Client, config: protocol::DebugConfig) -> TestResult<Value> {
    require(
        config.probe.serial == "fixture",
        "This acceptance driver requires simulated fixture tools",
    )?;
    require(
        config.cores.len() == 2 && config.cores.iter().all(|c| c.images.len() == 2),
        "Expected two cores and four ELF images",
    )?;
    let ids: Vec<_> = config.cores.iter().map(|c| c.id.clone()).collect();
    let opened = client
        .call::<op::SessionOpen>(config, CallOptions::default())
        .await?;
    require(
        opened.result.cores.len() == 2
            && opened
                .result
                .cores
                .iter()
                .all(|c| c.image_identities.len() == 2),
        "Image identities missing from live engine reply",
    )?;
    for id in &ids {
        let mut addresses = vec![];
        for image in ["boot", "app"] {
            let point = client
                .call::<op::BreakpointAdd>(
                    a::Breakpoint {
                        location: "main".into(),
                        image_id: Some(image.into()),
                        condition: None,
                    },
                    core(id),
                )
                .await?;
            require(
                point.result.breakpoint.verified,
                "Qualified breakpoint did not verify",
            )?;
            addresses.push(point.result.breakpoint.addr);
            client
                .call::<op::BreakpointRemove>(
                    a::Number {
                        number: point.result.breakpoint.number,
                    },
                    core(id),
                )
                .await?;
        }
        require(
            addresses[0] != addresses[1],
            "Different images aliased a same-name symbol",
        )?;
    }
    client
        .call::<op::Continue>(a::Continue { wait: false }, core(&ids[1]))
        .await?;
    let (first, second) = tokio::join!(
        client.call::<op::Locals>(a::Locals { frame: Some(0) }, core(&ids[0])),
        client.call::<op::Locals>(a::Locals { frame: Some(1) }, core(&ids[0]))
    );
    let (first, second) = (first?, second?);
    require(
        first
            .result
            .inspection
            .as_ref()
            .is_some_and(|f| f.frame == 0),
        "Frame zero missing",
    )?;
    require(
        second
            .result
            .inspection
            .as_ref()
            .is_some_and(|f| f.frame == 1),
        "Frame one missing",
    )?;
    require(
        first.result.variables[0].name == "raw" && second.result.variables[0].name == "led_state",
        "Frame locals followed another panel",
    )?;
    let children = client
        .call::<op::Children>(
            a::Children {
                frame: Some(1),
                image_id: None,
                expression: "frame_local".into(),
                from: 0,
                limit: 16,
            },
            core(&ids[0]),
        )
        .await?;
    require(
        !children.result.children.is_empty(),
        "No aggregate children",
    )?;
    let status = client
        .call::<op::SessionStatus>(a::Empty {}, CallOptions::default())
        .await?;
    require(
        status
            .result
            .cores
            .iter()
            .any(|c| c.core_id == ids[1] && c.state == "running"),
        "Peer core did not remain running",
    )?;
    require(
        status
            .result
            .cores
            .iter()
            .any(|c| c.core_id == ids[0] && c.state == "halted"),
        "Inspected core did not remain halted",
    )?;
    client
        .call::<op::Continue>(a::Continue { wait: false }, core(&ids[0]))
        .await?;
    let stale = client
        .call::<op::Children>(
            a::Children {
                frame: Some(1),
                image_id: None,
                expression: "frame_local".into(),
                from: 0,
                limit: 16,
            },
            CallOptions {
                expected_state_revision: first.state_revision,
                ..core(&ids[0])
            },
        )
        .await;
    require(
        stale.is_err(),
        "Stale expansion unexpectedly succeeded after resume",
    )?;
    Ok(
        json!({"cores":2,"images":4,"independent_frames":[0,1],"peer_running":true,"qualified_breakpoints":4,"stale_expansion_rejected":true}),
    )
}

#[tokio::main]
async fn main() -> TestResult<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    require(
        args.len() == 2,
        "Usage: complex_session <bkpt-executable> <fixture-config.json>",
    )?;
    let config: protocol::DebugConfig = serde_json::from_slice(&std::fs::read(&args[1])?)?;
    let process = ProcessClient::spawn(ProcessOptions {
        program: PathBuf::from(&args[0]),
        working_directory: std::env::current_dir()?,
        environment: BTreeMap::new(),
        client: Options::default(),
        cleanup_timeout: Duration::from_secs(10),
    })
    .await?;
    let result = exercise(&process.connection().client, config).await;
    // Always give the owner a chance to clean up, including assertion failures.
    let exit = process.shutdown().await;
    require(
        !exit.forced && exit.exit_code == Some(0),
        &format!("Engine cleanup/exit failed: {}", exit.stderr_tail),
    )?;
    let cleanup = exit.cleanup?;
    let confirmed = match cleanup.result {
        protocol::results::Cleanup::Session(s) => s.complete,
        protocol::results::Cleanup::None(s) => s.complete,
    };
    require(confirmed, "Target cleanup was not confirmed")?;
    let mut result = result?;
    result["cleanup_confirmed"] = json!(true);
    println!("{result}");
    Ok(())
}
