// SPDX-License-Identifier: GPL-3.0-or-later
//! Identity reported by the independently installed headless application.
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Read the independent installer's registration. Never search a project's PATH.
#[cfg(windows)]
pub fn installed_cli() -> Option<PathBuf> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

    // Setup registers the protocol it tested. App version alone cannot
    // distinguish releases with and without recording inspection.
    let locations = [CURRENT_USER, LOCAL_MACHINE]
        .into_iter()
        .filter_map(|root| {
            let key = root.open(r"Software\BKPT\ViewAlyzer").ok()?;
            let cli = PathBuf::from(key.get_string("InspectionCli4").ok()?);
            if !cli.ends_with("viewalyzer-cli.exe") {
                return None;
            }
            cli.parent().map(Path::to_owned)
        });
    find_cli(locations)
}

#[cfg(not(windows))]
pub fn installed_cli() -> Option<PathBuf> {
    None
}

#[cfg(any(windows, test))]
fn find_cli(directories: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    directories.into_iter().find_map(|directory| {
        if !directory.is_absolute() {
            return None;
        }
        #[cfg(windows)]
        if !matches!(directory.components().next(), Some(std::path::Component::Prefix(p))
            if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
        {
            return None;
        }
        let cli = directory.join("viewalyzer-cli.exe");
        (directory.join("viewalyzer.exe").is_file() && cli.is_file()).then_some(cli)
    })
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewalyzer_requires_a_complete_registered_install_and_prefers_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("Custom user folder");
        let system = dir.path().join("System");
        for path in [&user, &system] {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("viewalyzer.exe"), []).unwrap();
        }
        let discover = || find_cli([PathBuf::from("."), user.clone(), system.clone()]);
        assert_eq!(discover(), None);
        let cli = "viewalyzer-cli.exe";
        std::fs::write(system.join(cli), []).unwrap();
        assert_eq!(discover(), Some(system.join(cli)));
        std::fs::write(user.join(cli), []).unwrap();
        assert_eq!(discover(), Some(user.join(cli)));
        std::fs::remove_file(user.join("viewalyzer.exe")).unwrap();
        assert_eq!(discover(), Some(system.join(cli)));
    }
}
