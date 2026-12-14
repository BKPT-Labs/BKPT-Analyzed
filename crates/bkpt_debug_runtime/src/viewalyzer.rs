// SPDX-License-Identifier: GPL-3.0-or-later
//! Identity reported by the independently installed headless application.
use serde::Deserialize;
use std::{path::Path, time::Duration};

#[derive(Deserialize)]
struct Version {
    app: String,
    core: String,
    version: String,
    schema_version: u32,
}

pub async fn version(path: &Path) -> Result<String, String> {
    Ok(probe(path).await?.version)
}

async fn probe(path: &Path) -> Result<Version, String> {
    let bytes = bkpt_process::version_output(
        path,
        &["--headless", "version", "--json"],
        "ViewAlyzer",
        Duration::from_secs(5),
    )
    .await
    .map_err(|e| e.to_string())?;
    identify(&bytes)
}

fn identify(bytes: &[u8]) -> Result<Version, String> {
    let wrong = "The selected executable did not identify itself as ViewAlyzer-RS";
    let v: Version = serde_json::from_slice(bytes).map_err(|_| wrong.to_string())?;
    if v.app != "ViewAlyzer"
        || v.core != "rust"
        || v.schema_version == 0
        || v.version.is_empty()
        || v.version.len() > 80
        || v.version.chars().any(char::is_control)
    {
        return Err(wrong.into());
    }
    Ok(v)
}
