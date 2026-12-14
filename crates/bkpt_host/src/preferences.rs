// SPDX-License-Identifier: GPL-3.0-or-later

use bkpt_debug_runtime::app_settings::AppSettings;
use std::{
    io::Read as _,
    path::{Path, PathBuf},
};

pub fn path() -> PathBuf {
    std::env::var_os("BKPT_ZED_SETTINGS_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::config_dir().clone())
        .join("bkpt-debugger.json")
}

pub fn load(path: &Path, previous_toolkit: Option<String>) -> Result<AppSettings, String> {
    if path.exists() {
        return AppSettings::load(path);
    }
    // Early builds shared Zed's settings.json. Read only the Toolkit preference;
    // never rewrite Zed's JSONC, comments, theme or editor settings.
    let legacy = path.with_file_name("settings.json");
    let old_toolkit = std::fs::File::open(&legacy).ok().and_then(|file| {
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 1024 * 1024 {
            return None;
        }
        serde_json_lenient::from_slice::<AppSettings>(&bytes)
            .ok()?
            .toolkit_path
    });
    match old_toolkit.or_else(|| previous_toolkit.map(PathBuf::from)) {
        Some(toolkit) => AppSettings::save_toolkit(path, &toolkit.to_string_lossy()),
        None => Ok(AppSettings::default()),
    }
}

pub fn code_executable(path: &Path, root: &Path) -> Result<PathBuf, String> {
    let override_file = path.with_file_name("bkpt-code.json");
    match std::fs::File::open(&override_file) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(1024 * 1024 + 1).read_to_end(&mut bytes).map_err(|error| error.to_string())?;
            if bytes.len() > 1024 * 1024 {
                return Err("Code service preference exceeds 1 MiB".into());
            }
            let executable: PathBuf = serde_json::from_slice(&bytes)
                .map_err(|error| format!("Cannot read {}: {error}. Use Indexer > Use Toolkit automatically to reset the code-service override.", override_file.display()))?;
            return bkpt_debug_runtime::config::executable(&executable.to_string_lossy(), root)
                .map_err(|_| format!("The code-service override at {} is unavailable. Use Indexer to choose another executable or Use Toolkit automatically.", executable.display()));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Cannot read {}: {error}", override_file.display())),
    }
    let settings = AppSettings::load(path)?.for_project(Some(root));
    let setup = bkpt_toolkit_client::configuration::load_workspace(root, settings.toolkit_path.clone())
        .unwrap_or_else(|error| {
            // Source analysis must still work when the unrelated debug bindings need repair.
            log::warn!("Code service discovery skipped invalid debug configuration: {error}");
            let mut setup = bkpt_debug_runtime::config::Setup::draft(root.to_owned());
            setup.app_toolkit = settings.toolkit_path;
            setup
        });
    let executable = setup.engine()?.with_file_name(format!("bkpt-code{}", std::env::consts::EXE_SUFFIX));
    bkpt_debug_runtime::config::executable(&executable.to_string_lossy(), root)
        .map_err(|_| format!("The Toolkit code service was not found at {}. Install the complete Toolkit or choose a code service with Indexer.", executable.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_service_follows_toolkit_discovery_and_reloads_saved_overrides() {
        let root = std::env::temp_dir().join(format!("bkpt-code-discovery-{}", std::process::id()));
        let path = root.join("app/bkpt-debugger.json");
        let mut installations = Vec::new();
        for name in ["bundled tools", "replacement tools"] {
            let directory = root.join(name);
            std::fs::create_dir_all(&directory).unwrap();
            let toolkit = directory.join(format!("bkpt{}", std::env::consts::EXE_SUFFIX));
            let code = directory.join(format!("bkpt-code{}", std::env::consts::EXE_SUFFIX));
            for executable in [&toolkit, &code] {
                std::fs::write(executable, b"resolver fixture; never executed").unwrap();
                #[cfg(unix)] {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            installations.push((toolkit, code));
        }
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".bkpt")).unwrap();
        let mut setup = bkpt_debug_runtime::config::Setup::draft(project.clone());
        setup.local.hardware.engine = installations[0].0.display().to_string();
        std::fs::write(project.join(".bkpt/bkpt.json"),
            serde_json::to_vec(&serde_json::json!({"debug": {"sessionLocal": setup.local}})).unwrap()).unwrap();
        assert_eq!(code_executable(&path, &project).unwrap(), installations[0].1.canonicalize().unwrap(), "Project Toolkit discovery supplies its sibling code service");
        AppSettings::save_toolkit(&path, installations[1].0.to_str().unwrap()).unwrap();
        assert_eq!(code_executable(&path, &project).unwrap(), installations[1].1.canonicalize().unwrap(), "A new baseline must reload a changed app Toolkit preference");
        let code_override = path.with_file_name("bkpt-code.json");
        std::fs::write(&code_override, serde_json::to_vec(&installations[0].1).unwrap()).unwrap();
        assert_eq!(code_executable(&path, &project).unwrap(), installations[0].1.canonicalize().unwrap(), "Explicit code-service overrides remain compatible");
        std::fs::remove_file(code_override).unwrap();
        let plain_project = root.join("plain project");
        std::fs::create_dir_all(&plain_project).unwrap();
        assert_eq!(code_executable(&path, &plain_project).unwrap(), installations[1].1.canonicalize().unwrap());
        let local_settings = project.join(".bkpt/bkpt.json");
        let valid_debug = std::fs::read(&local_settings).unwrap();
        std::fs::write(&local_settings, b"{invalid debug configuration").unwrap();
        assert_eq!(code_executable(&path, &project).unwrap(), installations[1].1.canonicalize().unwrap(), "Broken target configuration cannot block source analysis");
        std::fs::write(&local_settings, valid_debug).unwrap();
        let fresh_path = root.join("old app/bkpt-debugger.json");
        std::fs::create_dir_all(fresh_path.parent().unwrap()).unwrap();
        std::fs::write(fresh_path.with_file_name("settings.json"), br#"{"toolkitPath":"removed-legacy-toolkit"}"#).unwrap();
        assert_eq!(code_executable(&fresh_path, &project).unwrap(), installations[0].1.canonicalize().unwrap());
        assert!(!fresh_path.exists(), "Discovery must not migrate or write settings");
        std::fs::remove_file(&installations[1].1).unwrap();
        assert!(code_executable(&path, &project).unwrap_err().contains("Indexer"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migration_preserves_native_jsonc_and_new_preferences_win() {
        let root =
            std::env::temp_dir().join(format!("bkpt-zed-preferences-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("bkpt-debugger.json");
        let legacy = root.join("settings.json");
        let executable = std::env::current_exe().unwrap();
        let original = format!(
            "// Zed settings\n{{\"theme\": \"One Dark\", \"toolkitPath\": {},}}",
            serde_json::to_string(&executable).unwrap()
        );
        std::fs::write(&legacy, &original).unwrap();
        assert_eq!(load(&path, None).unwrap().toolkit_path, Some(executable));
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), original);
        AppSettings::save_toolkit(&path, "").unwrap();
        assert!(
            load(&path, Some("ignored".into()))
                .unwrap()
                .toolkit_path
                .is_none()
        );
        assert!(AppSettings::load(&path).unwrap().extra.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
