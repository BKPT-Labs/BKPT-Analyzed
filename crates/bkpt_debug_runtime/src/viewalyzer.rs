// SPDX-License-Identifier: GPL-3.0-or-later
//! Identity reported by the independently installed headless application.
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Recheck an already reviewed override without executing it during discovery.
pub fn available(path: &Path) -> bool {
    path.is_absolute() && path.metadata().is_ok_and(|file| executable(&file))
}

fn executable(file: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    file.is_file()
}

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

#[cfg(unix)]
pub fn installed_cli() -> Option<PathBuf> {
    unix_registration(&dirs::data_local_dir()?)
}

// The independent setup publishes this link only after installing both programs.
// Resolve it once so an update cannot switch versions during a capture.
#[cfg(unix)]
fn unix_registration(data: &Path) -> Option<PathBuf> {
    if !data.is_absolute() {
        return None;
    }
    let registration = data.join("bkpt/viewalyzer/inspection-4");
    if !registration.is_symlink() {
        return None;
    }
    let mut directory = registration.canonicalize().ok()?;
    // A macOS registration may point at the app bundle itself.
    if directory.extension().is_some_and(|ext| ext == "app") {
        directory.push("Contents/MacOS");
    }
    for name in ["viewalyzer", "viewalyzer-cli"] {
        let file = directory.join(name).symlink_metadata().ok()?;
        if !executable(&file) {
            return None;
        }
    }
    Some(directory.join("viewalyzer-cli"))
}

#[cfg(not(any(windows, unix)))]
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

/// The app with the window that belongs to the selected program. Every setup
/// puts it beside `viewalyzer-cli`. Any other selection is the app itself, which
/// also runs headless. Another copy never stands in for the selected one.
pub fn app(selected: &Path) -> Option<PathBuf> {
    if !selected.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("viewalyzer-cli")) {
        return available(selected).then(|| selected.to_owned());
    }
    // A link can stand in a folder on the PATH, next to a link into another installation.
    let cli = if selected.is_symlink() { selected.canonicalize().ok()? } else { selected.to_owned() };
    let app = cli.with_file_name(format!("viewalyzer{}", std::env::consts::EXE_SUFFIX));
    available(&app).then_some(app)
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
    fn the_app_belongs_to_the_selected_program() {
        let dir = tempfile::tempdir().unwrap();
        let name = |stem: &str| dir.path().join(format!("{stem}{}", std::env::consts::EXE_SUFFIX));
        let (cli, window, other) = (name("viewalyzer-cli"), name("viewalyzer"), name("ViewAlyzer-next"));
        let install = |path: &Path| {
            std::fs::write(path, []).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        };
        install(&cli);
        // The headless program never stands in for the app.
        assert_eq!(app(&cli), None);
        install(&window);
        assert_eq!(app(&cli), Some(window.clone()));
        assert_eq!(app(&window), Some(window.clone()));
        // A copy under its own name is not swapped for the one beside it.
        assert_eq!(app(&other), None);
        install(&other);
        assert_eq!(app(&other), Some(other));
        #[cfg(unix)]
        {
            let path = tempfile::tempdir().unwrap();
            let link = path.path().join("viewalyzer-cli");
            std::os::unix::fs::symlink(&cli, &link).unwrap();
            assert_eq!(app(&link), Some(window.canonicalize().unwrap()));
            install(&path.path().join("viewalyzer"));
            assert_eq!(app(&link), Some(window.canonicalize().unwrap()), "The link belongs to the installation it leads to");
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_requires_registered_executables_and_pins_the_install() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let home = tempfile::tempdir().unwrap();
        let data = &home.path().canonicalize().unwrap();
        let base = data.join("bkpt/viewalyzer");
        let release = base.join("release one");
        std::fs::create_dir_all(&release).unwrap();
        let cli = release.join("viewalyzer-cli");
        std::fs::write(&cli, []).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(unix_registration(data), None);
        symlink("release one", base.join("inspection-4")).unwrap();
        assert_eq!(unix_registration(data), None);
        let gui = release.join("viewalyzer");
        std::fs::write(&gui, []).unwrap();
        assert!(!available(&gui));
        assert_eq!(unix_registration(data), None);
        std::fs::set_permissions(&gui, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(available(&gui));
        assert_eq!(unix_registration(data), Some(cli));
        assert_eq!(unix_registration(Path::new(".")), None);

        let bundle = base.join("ViewAlyzer.app");
        std::fs::create_dir_all(bundle.join("Contents")).unwrap();
        let binaries = bundle.join("Contents/MacOS");
        std::fs::rename(release, &binaries).unwrap();
        assert_eq!(unix_registration(data), None);
        std::fs::remove_file(base.join("inspection-4")).unwrap();
        symlink(&bundle, base.join("inspection-4")).unwrap();
        assert_eq!(
            unix_registration(data),
            Some(binaries.join("viewalyzer-cli"))
        );
    }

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
