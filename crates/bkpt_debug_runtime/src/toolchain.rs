// SPDX-License-Identifier: GPL-3.0-or-later

use crate::config::{Setup, executable};
pub use bkpt_client::protocol::Tools;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolPaths {
    pub native_directory: Option<PathBuf>,
    pub arm_gdb: Option<PathBuf>,
    pub riscv_gdb: Option<PathBuf>,
    pub jlink_directory: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct HistoryToolCache {
    prefix: Option<(Setup, Option<PathBuf>, Option<String>)>,
}
impl HistoryToolCache {
    pub(crate) fn prefix(&mut self, setup: &Setup, recording: Option<&Path>) -> Result<Option<String>, String> {
        let path = recording.map(Path::to_path_buf);
        if let Some((previous, previous_path, prefix)) = &self.prefix {
            if previous == setup && previous_path == &path { return Ok(prefix.clone()); }
        }
        let mut target = setup.clone();
        if let Some(recording) = recording {
            use object::read::elf::FileHeader;
            use std::io::Read;
            let mut header = [0; 64];
            std::fs::File::open(recording.join("image.elf"))
                .and_then(|mut file| file.read_exact(&mut header))
                .map_err(|error| format!("Cannot read the recording's frozen ELF: {error}"))?;
            let machine = match header[4] {
                object::elf::ELFCLASS32 => {
                    let elf = object::elf::FileHeader32::<object::Endianness>::parse(&header[..]).map_err(|e| e.to_string())?;
                    elf.e_machine(elf.endian().map_err(|e| e.to_string())?)
                }
                object::elf::ELFCLASS64 => {
                    let elf = object::elf::FileHeader64::<object::Endianness>::parse(&header[..]).map_err(|e| e.to_string())?;
                    elf.e_machine(elf.endian().map_err(|e| e.to_string())?)
                }
                _ => return Err("Recording image is not a supported ELF".into()),
            };
            target.local.hardware.architecture = match machine {
                object::elf::EM_ARM => "cortex-m",
                object::elf::EM_RISCV => "riscv",
                _ => return Err("No instruction-history toolchain configured for this ELF architecture".into()),
            }.into();
            // A project's legacy GDB override belongs to its live target, not an imported capture.
            if target.local.hardware.architecture != setup.local.hardware.architecture {
                target.local.hardware.gdb.clear();
            }
        }
        let prefix = target.history_toolchain_prefix()?;
        self.prefix = Some((setup.clone(), path, prefix.clone()));
        Ok(prefix)
    }
}

impl Setup {
    /// Only a J-Link that runs with SEGGER's own USB driver needs the folder, and Toolkit
    /// looks in the usual places without it. It refuses a folder that does not exist, also
    /// when it lists the other probes, so one that is gone stays here.
    pub(crate) fn jlink_directory(&self) -> Option<PathBuf> {
        let legacy = &self.local.hardware.jlink_dir;
        let directory = self.app_tools.jlink_directory.clone()
            .or_else(|| (!legacy.is_empty()).then(|| self.path(legacy)))?;
        if !directory.is_dir() {
            log::warn!("The SEGGER J-Link folder {} does not exist; Toolkit looks in the usual places", directory.display());
            return None;
        }
        Some(directory)
    }

    pub(crate) fn history_decoder(&self) -> Result<Option<PathBuf>, String> {
        self.native_tool("bkpt-capture", "BKPT_ETM_DECODER")
    }

    pub(crate) fn history_toolchain_prefix(&self) -> Result<Option<String>, String> {
        if ["VACORE_TOOLCHAIN_PREFIX", "BKPT_ETM_NM", "BKPT_ETM_OBJDUMP"].iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
        {
            return Ok(None);
        }
        let Some(gdb) = self.resolved_gdb()? else { return Ok(None) };
        let name = gdb.file_stem().and_then(|name| name.to_str()).unwrap_or_default();
        let Some(prefix) = name.strip_suffix("gdb").or_else(|| name.strip_suffix("gdb-py3")).or_else(|| name.strip_suffix("gdb-py")).filter(|prefix| !prefix.is_empty()) else {
            return Ok(None);
        };
        let Some(directory) = gdb.parent() else { return Ok(None) };
        if ["nm", "objdump", "addr2line"].iter().any(|name|
            executable(&directory.join(format!("{prefix}{name}")).to_string_lossy(), &self.root).is_err())
        {
            return Ok(None);
        }
        Ok(Some(directory.join(prefix).to_string_lossy().into_owned()))
    }

    pub fn discovery_tools(&self) -> Result<Tools, String> {
        Ok(Tools {
            gdb: None,
            probe_host: self.probe_host()?,
        })
    }

    /// The Toolkit program that owns the probe. A simulator is its own probe.
    fn probe_host(&self) -> Result<Option<PathBuf>, String> {
        if self.uses_simulator() {
            return Ok(None);
        }
        self.native_tool("bkpt-probe-host", "BKPT_PROBE_HOST")
    }

    fn native_tool(&self, name: &str, environment: &str) -> Result<Option<PathBuf>, String> {
        if let Some(directory) = &self.app_tools.native_directory {
            return executable(&directory.join(name).to_string_lossy(), &self.root).map(Some)
                .map_err(|_| format!("{name} was not found in {}. Review or reset the Toolkit tools folder under Setup > Tools > BKPT Tools > Override Toolkit paths.", directory.display()));
        }
        let directories = self
            .engine()
            .ok()
            .map(|engine| native_directories(&engine))
            .unwrap_or_default();
        resolve("", environment, &[name], &directories, &self.root)
    }

    // Offline operations use the engine's per-architecture environment. No
    // read-only Toolkit request can name an executable to run.
    pub(crate) fn gdb_environment(&self) -> std::collections::BTreeMap<String, String> {
        [("cortex-m", "BKPT_GDB"), ("riscv", "BKPT_RISCV_GDB")].into_iter().filter_map(|(arch, variable)| {
            let mut target = self.clone();
            if (arch == "riscv") != (self.local.hardware.architecture == "riscv") {
                target.local.hardware.gdb.clear();
            }
            target.local.hardware.architecture = arch.into();
            // Keep an explicit but missing override authoritative. The backend
            // reports it only when decoding that architecture, just as at launch.
            let path = match target.resolved_gdb() {
                Ok(path) => path?,
                Err(_) => {
                    let selected = if arch == "riscv" { &target.app_tools.riscv_gdb } else { &target.app_tools.arm_gdb };
                    if let Some(path) = selected { target.root.join(path) }
                    else if !target.local.hardware.gdb.is_empty() { target.root.join(&target.local.hardware.gdb) }
                    else { return None; } // The child inherits the environment override.
                }
            };
            Some((variable.to_owned(), path.to_str()?.to_owned()))
        }).collect()
    }
    fn resolved_gdb(&self) -> Result<Option<PathBuf>, String> {
        let hardware = &self.local.hardware;
        let riscv = hardware.architecture == "riscv";
        let directories = self
            .engine()
            .ok()
            .map(|engine| native_directories(&engine))
            .unwrap_or_default();
        let gdb = if riscv {
            &self.app_tools.riscv_gdb
        } else {
            &self.app_tools.arm_gdb
        };
        match gdb {
            Some(path) => executable(&path.to_string_lossy(), &self.root).map(Some),
            None => resolve(
                &hardware.gdb,
                if riscv { "BKPT_RISCV_GDB" } else { "BKPT_GDB" },
                if riscv {
                    &[
                        "riscv64-unknown-elf-gdb",
                        "riscv-none-elf-gdb",
                        "riscv64-zephyr-elf-gdb",
                        "riscv32-esp-elf-gdb",
                        "gdb-multiarch",
                    ]
                } else {
                    &["arm-none-eabi-gdb", "gdb-multiarch"]
                },
                &gdb_directories(&directories),
                &self.root,
            ),
        }
    }

    pub fn resolved_tools(&self) -> Result<Tools, String> {
        Ok(Tools {
            gdb: self.resolved_gdb()?,
            probe_host: self.probe_host()?,
        })
    }
}

fn resolve(
    legacy: &str,
    environment: &str,
    names: &[&str],
    directories: &[PathBuf],
    root: &Path,
) -> Result<Option<PathBuf>, String> {
    if !legacy.trim().is_empty() {
        return executable(legacy, root).map(Some).map_err(|error| format!("{error} (project tool override)"));
    }
    if let Some(path) = std::env::var_os(environment).filter(|p| !p.is_empty()) {
        return executable(&path.to_string_lossy(), root).map(Some).map_err(|error| format!("{error} ({environment})"));
    }
    for directory in directories {
        for name in names {
            if let Ok(path) = executable(&directory.join(name).to_string_lossy(), root) {
                return Ok(Some(path));
            }
        }
    }
    // Never search the firmware project for executables implicitly.
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path).filter(|p| p.is_absolute()) {
            for name in names {
                if let Ok(path) = executable(&directory.join(name).to_string_lossy(), root) {
                    return Ok(Some(path));
                }
            }
        }
    }
    Ok(None)
}

fn native_directories(engine: &Path) -> Vec<PathBuf> {
    let Some(directory) = engine.parent() else {
        return vec![];
    };
    let mut directories = vec![
        directory.to_owned(),
        directory.join("bins"),
        directory.join("resources/bins"),
        directory.join("../Resources/bins"),
    ];
    // A source-built Toolkit has no staged payload beside the executable. Only
    // use its own native build, never another installation on disk.
    if let Some(checkout) = directory
        .ancestors()
        .take(6)
        .find(|path| path.join("native/tools.json").is_file() && path.join("Cargo.toml").is_file())
    {
        directories.push(checkout.join("bins"));
    }
    directories
}

fn children(root: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(prefix)
        })
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .take(128)
        .collect();
    paths.sort_by(|a, b| b.cmp(a));
    paths
}

fn gdb_directories(native: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = native.to_vec();
    for variable in [
        "ARM_TOOLCHAIN_PATH",
        "GNUARMEMB_TOOLCHAIN_PATH",
        "ZEPHYR_SDK_INSTALL_DIR",
    ] {
        if let Some(root) = std::env::var_os(variable).map(PathBuf::from) {
            paths.extend([
                root.clone(),
                root.join("bin"),
                root.join("arm-zephyr-eabi/bin"),
                root.join("riscv64-zephyr-elf/bin"),
            ]);
        }
    }
    let mut roots = Vec::new();
    if cfg!(windows) {
        if let Some(drive) = std::env::var_os("SystemDrive") {
            roots.push(PathBuf::from(format!("{}/ST", drive.to_string_lossy())));
        }
        for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(variable).map(PathBuf::from) {
                roots.extend([
                    root.join("STMicroelectronics"),
                    root.join("Arm GNU Toolchain"),
                    root.join("GNU Arm Embedded Toolchain"),
                ]);
            }
        }
    } else {
        roots.extend([
            PathBuf::from("/opt"),
            PathBuf::from("/opt/ST"),
            PathBuf::from("/opt/st"),
            PathBuf::from("/usr/local"),
            PathBuf::from("/usr/local/st"),
            PathBuf::from("/Applications"),
        ]);
        paths.extend([
            PathBuf::from("/usr/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/opt/homebrew/bin"),
        ]);
    }
    for root in roots {
        for installation in children(&root, "") {
            paths.extend([
                installation.join("bin"),
                installation.join("GNU-tools-for-STM32/bin"),
                installation.join("Contents/Resources/bin"),
            ]);
            if installation.file_name().is_some_and(|n| {
                n.to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("stm32cubeide")
            }) {
                for plugin in children(
                    &installation.join("plugins"),
                    "com.st.stm32cube.ide.mcu.externaltools.gnu-tools-for-stm32",
                ) {
                    paths.push(plugin.join("tools/bin"));
                }
            }
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn historical_tools_follow_frozen_elf_and_cache_only_the_matching_settings() {
        let root = std::env::temp_dir().join(format!("bkpt-history-tools-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let fixture = std::env::current_exe().unwrap();
        let arm = root.join(format!("arm-none-eabi-gdb-py3{}", std::env::consts::EXE_SUFFIX));
        let riscv = root.join(format!("riscv64-unknown-elf-gdb{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(&fixture, &arm).unwrap();
        std::fs::copy(&fixture, &riscv).unwrap();
        for prefix in ["arm-none-eabi-", "riscv64-unknown-elf-"] {
            for name in ["nm", "objdump", "addr2line"] {
                std::fs::copy(&fixture, root.join(format!("{prefix}{name}{}", std::env::consts::EXE_SUFFIX))).unwrap();
            }
        }
        let mut setup = Setup::draft(root.clone());
        setup.app_tools.arm_gdb = Some(arm);
        setup.app_tools.riscv_gdb = Some(riscv.clone());
        setup.local.hardware.architecture = "cortex-m".into();
        setup.local.hardware.gdb = "missing-live-target-gdb".into();
        let elf = object::write::Object::new(object::BinaryFormat::Elf, object::Architecture::Riscv64, object::Endianness::Little).write().unwrap();
        std::fs::write(root.join("image.elf"), elf).unwrap();
        let mut cache = HistoryToolCache::default();
        let prefix = cache.prefix(&setup, Some(&root)).unwrap();
        assert!(prefix.as_deref().unwrap().ends_with("riscv64-unknown-elf-"));
        std::fs::remove_file(&riscv).unwrap();
        assert_eq!(cache.prefix(&setup, Some(&root)).unwrap(), prefix, "Cursor queries reuse resolved tools");
        setup.app_tools.riscv_gdb = Some(root.join("missing-gdb"));
        assert!(cache.prefix(&setup, Some(&root)).is_err(), "Changing Toolkit settings invalidates discovery");
        assert!(cache.prefix(&setup, None).unwrap().unwrap().ends_with("arm-none-eabi-"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn complete_toolkit_resolves_without_project_settings_and_respects_app_overrides() {
        let root = std::env::temp_dir().join(format!("bkpt-tools-{}", std::process::id()));
        let installation = root.join("installation with spaces");
        std::fs::create_dir_all(&installation).unwrap();
        let fixture = std::env::current_exe().unwrap();
        for name in [
            "bkpt",
            "bkpt-probe-host",
            "bkpt-capture",
            "arm-none-eabi-gdb",
            "arm-none-eabi-nm",
            "arm-none-eabi-objdump",
            "arm-none-eabi-addr2line",
            "riscv64-unknown-elf-gdb",
            "riscv64-unknown-elf-nm",
            "riscv64-unknown-elf-objdump",
            "riscv64-unknown-elf-addr2line",
        ] {
            std::fs::copy(
                &fixture,
                installation.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)),
            )
            .unwrap();
        }
        let mut setup = Setup::draft(root.join("new project"));
        setup.app_toolkit =
            Some(installation.join(format!("bkpt{}", std::env::consts::EXE_SUFFIX)));
        let tools = setup.tools().unwrap();
        assert_eq!(setup.history_decoder().unwrap(), Some(installation.join(format!("bkpt-capture{}", std::env::consts::EXE_SUFFIX)).canonicalize().unwrap()));
        assert_eq!(setup.history_toolchain_prefix().unwrap(), Some(installation.canonicalize().unwrap().join("arm-none-eabi-").to_string_lossy().into_owned()));
        assert!(
            tools
                .probe_host
                .unwrap()
                .starts_with(installation.canonicalize().unwrap())
        );
        assert!(
            tools
                .gdb
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("arm-none")
        );
        setup.select_target("riscv", "ftdi").unwrap();
        assert_eq!(setup.history_toolchain_prefix().unwrap(), Some(installation.canonicalize().unwrap().join("riscv64-unknown-elf-").to_string_lossy().into_owned()));
        std::fs::remove_file(installation.join(format!("riscv64-unknown-elf-nm{}", std::env::consts::EXE_SUFFIX))).unwrap();
        assert!(setup.history_toolchain_prefix().unwrap().is_none(), "A standalone GDB must leave binutils discovery to Toolkit");
        assert_eq!(
            setup.tools().unwrap().probe_host.unwrap().file_name().unwrap(),
            std::ffi::OsStr::new(&format!("bkpt-probe-host{}", std::env::consts::EXE_SUFFIX)),
            "One program owns every probe, whatever core is behind it"
        );
        setup.app_tools.riscv_gdb = Some(fixture.clone());
        setup.local.hardware.gdb = "missing-project-override".into();
        assert!(
            setup.discovery_tools().unwrap().probe_host.is_some(),
            "Probe discovery is independent of GDB configuration"
        );
        assert_eq!(
            setup.tools().unwrap().gdb,
            Some(fixture.canonicalize().unwrap())
        );
        setup.app_tools.native_directory = Some(root.join("missing"));
        assert!(setup.history_decoder().unwrap_err().contains("Setup > Tools > BKPT Tools"));
        assert!(setup.history_toolchain_prefix().is_ok(), "Offline disassembly must not require a probe");
        assert!(setup.tools().unwrap_err().contains("Setup > Tools > BKPT Tools"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
