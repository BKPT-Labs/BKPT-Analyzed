// SPDX-License-Identifier: GPL-3.0-or-later

//! New folders only. Existing worktrees continue to use their own task inventory.
use crate::{
    execution::{self, CommandSpec, OutputBuffer, RunControl, Stream},
    stage::{Limits, Manifest},
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Cmsis,
    EspIdf,
    Cube,
    Custom,
}

impl Provider {
    pub const ALL: [Self; 4] = [Self::Cmsis, Self::EspIdf, Self::Cube, Self::Custom];
    pub fn label(self) -> &'static str {
        match self {
            Self::Cmsis => "Arm CMSIS-Toolbox",
            Self::EspIdf => "ESP-IDF",
            Self::Cube => "STM32CubeCLI",
            Self::Custom => "Custom CLI",
        }
    }
    pub fn command(self) -> &'static str {
        match self {
            Self::Cmsis => "csolution",
            Self::EspIdf => "idf.py",
            Self::Cube => "cube",
            Self::Custom => "",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Cmsis => "generator/csolution",
            Self::EspIdf => "generator/idf",
            Self::Cube => "generator/cube",
            Self::Custom => "generator/custom",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub provider: Provider,
    pub parent: PathBuf,
    pub name: String,
    pub executable: String,
    pub target: String,
    pub arguments: String,
    pub tasks: bool,
}

#[derive(Debug)]
pub struct Plan {
    directory: PathBuf,
    executable: PathBuf,
    steps: Vec<Vec<String>>,
    template: Option<Manifest>,
    pub tasks: Option<String>,
    pub summary: String,
    provider: Provider,
}

fn program(value: &str) -> Result<PathBuf> {
    let path = Path::new(value);
    if path.is_absolute() {
        ensure!(path.is_file(), "Executable not found at {}", path.display());
        return Ok(path.to_owned());
    }
    ensure!(
        !value.is_empty() && path.file_name() == Some(path.as_os_str()),
        "Choose a command on PATH or an absolute executable"
    );
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
    {
        let path = dir.join(value);
        #[cfg(windows)]
        let path = if path.extension().is_none() {
            path.with_extension("exe")
        } else {
            path
        };
        if path.is_file() {
            return Ok(path);
        }
    }
    bail!("Could not find {value} on PATH. Choose its executable.")
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && !value.starts_with(['-', '.'])
        && !value.ends_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

fn command_args(args: &str, name: &str) -> Result<Vec<String>> {
    Ok(shlex::split(args)
        .context("Check quoted arguments")?
        .into_iter()
        .map(|a| a.replace("{name}", name))
        .collect())
}

fn display(path: &Path) -> Result<&str> {
    path.to_str().context("Choose a Unicode folder name")
}

fn check_folder(parent: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        identifier(name),
        "Use a folder name with letters, digits, dashes, underscores or dots"
    );
    ensure!(
        parent.is_absolute() && parent.is_dir(),
        "Choose an existing parent folder"
    );
    let dir = parent.canonicalize()?.join(name);
    ensure!(
        matches!(dir.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound),
        "Choose a new folder. {} already exists or is inaccessible.",
        dir.display()
    );
    Ok(dir)
}

fn directory(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.file_type().is_dir(),
        "Expected a plain directory at {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Choose a directory without reparse points"
        );
    }
    Ok(())
}

pub struct Runner {
    pub worker: PathBuf,
    pub cancelled: Arc<AtomicBool>,
}

impl Runner {
    fn run(&self, exe: &Path, args: &[String], cwd: &Path) -> Result<String> {
        ensure!(!self.cancelled.load(Ordering::Acquire), "Cancelled");
        let mut environment = execution::base_environment();
        for key in [
            "PATH",
            "CMSIS_PACK_ROOT",
            "CMSIS_COMPILER_ROOT",
            "CMSIS_TOOLBOX_ROOT",
            "IDF_PATH",
            "IDF_TOOLS_PATH",
            "IDF_PYTHON_ENV_PATH",
            "VIRTUAL_ENV",
            "PYTHONPATH",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
        ] {
            if let Ok(value) = std::env::var(key) {
                environment.insert(key.into(), value);
            }
        }
        let spec = CommandSpec {
            executable: exe.to_owned(),
            arguments: args.to_vec(),
            directory: cwd.to_owned(),
            environment,
        };
        #[cfg(windows)]
        let mut spec = spec;
        #[cfg(windows)]
        if exe
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("py"))
        {
            spec.executable = program("python")?;
            spec.arguments.insert(0, display(exe)?.into());
        }
        let output = Arc::new(Mutex::new(OutputBuffer::new(512 * 1024)?));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(execution::run(
            &self.worker,
            spec,
            RunControl {
                cancelled: self.cancelled.clone(),
                output: output.clone(),
                timeout: Duration::from_secs(180),
            },
        ))?;
        let output = output
            .lock()
            .map_err(|_| anyhow::anyhow!("Generator output lock failed"))?;
        let bytes = output
            .chunks()
            .iter()
            .filter(|c| !result.succeeded() || c.stream == Stream::Stdout)
            .flat_map(|c| c.bytes.iter().copied())
            .collect::<Vec<_>>();
        let message = String::from_utf8_lossy(&bytes);
        ensure!(
            result.succeeded(),
            "{} failed ({:?}). {}",
            exe.display(),
            result.status,
            message.chars().take(1400).collect::<String>()
        );
        ensure!(
            output.dropped_bytes == 0
                || !args.first().is_some_and(|a| a == "--list" || a == "list"),
            "Command list truncated. Select a template file manually."
        );
        Ok(message.into_owned())
    }

    pub fn templates(&self, executable: &str) -> Result<Vec<String>> {
        let program = program(executable)?;
        let scratch = tempfile::tempdir()?;
        let list = self.run(
            &program,
            &["list".into(), "templates".into(), "--verbose".into()],
            scratch.path(),
        )?;
        let templates: Vec<_> = list
            .lines()
            .filter_map(|s| s.trim().strip_prefix("file:"))
            .map(str::trim)
            .filter(|path| path.ends_with(".csolution.yml") && Path::new(path).is_absolute())
            .map(str::to_owned)
            .collect();
        ensure!(
            !templates.is_empty(),
            "No installed pack templates found. Choose a self-contained .csolution.yml template."
        );
        Ok(templates)
    }

    pub fn review(&self, request: Request) -> Result<Plan> {
        let Request {
            provider,
            parent,
            name,
            executable,
            target,
            arguments,
            tasks,
        } = request;
        let directory = check_folder(&parent, &name)?;
        let mut steps = vec![];
        let mut template = None;
        let mut recipes = vec![];
        let mut summary = format!("New folder  {}\n", directory.display());
        let mut task = |label: &str, command: &str, args: Vec<String>| {
            recipes.push(json!({"label":label,"command":command,"args":args}))
        };
        let exe = if provider == Provider::Cmsis {
            PathBuf::new()
        } else {
            program(&executable)?
        };
        match provider {
            Provider::Cmsis => {
                let file = PathBuf::from(&target);
                ensure!(
                    file.is_absolute() && target.ends_with(".csolution.yml") && file.is_file(),
                    "Choose a .csolution.yml template from a self-contained pack example"
                );
                let base = file.parent().context("Template needs a directory")?;
                let solution = file
                    .file_name()
                    .and_then(|v| v.to_str())
                    .context("Invalid solution name")?;
                ensure!(
                    identifier(solution),
                    "Choose a solution with a portable filename"
                );
                ensure!(
                    !directory.starts_with(base.canonicalize()?),
                    "Choose a destination outside the template directory"
                );
                let manifest = Manifest::read(
                    base,
                    &[".git".into(), ".zed".into(), ".vscode".into()],
                    Limits::default(),
                    &self.cancelled,
                )?;
                ensure!(
                    manifest.entries().contains_key(solution),
                    "Template solution is not part of the source tree"
                );
                summary.push_str(&format!(
                    "Copy template  {}\n{} entries · preserve pack names and project references\n",
                    base.display(),
                    manifest.entries().len()
                ));
                template = Some(manifest);
                task("Build firmware", "cbuild", vec![solution.into()]);
            }
            Provider::Cube => {
                crate::cubecli::check_ancestors(&directory)?;
                let commands = self.run(&exe, &["--list".into()], &parent)?;
                let has = |command: &str| {
                    commands
                        .lines()
                        .any(|line| line.split_whitespace().next() == Some(command))
                };
                ensure!(
                    has("mx"),
                    "CubeMX2 is unavailable. Enable the mx bundle in STM32CubeCLI. Existing CMake tasks are unaffected."
                );
                ensure!(
                    identifier(&target),
                    "Enter a board part number from CubeMX2"
                );
                ensure!(
                    !arguments.is_empty()
                        && !arguments.starts_with('-')
                        && !arguments.contains(char::is_whitespace),
                    "Enter the CubeMX2 build target"
                );
                steps.push(vec![
                    "mx".into(),
                    "project".into(),
                    "create-from-board".into(),
                    "--cpn".into(),
                    target,
                    "--project-location".into(),
                    display(&directory)?.into(),
                    "--project-name".into(),
                    name.clone(),
                ]);
                steps.push(vec![
                    "mx".into(),
                    "ide-project".into(),
                    "generate".into(),
                    "-p".into(),
                    display(&directory.join(format!("{name}.ioc2")))?.into(),
                    "--format".into(),
                    "CMake".into(),
                    "--build-target".into(),
                    arguments,
                    "--source".into(),
                    "include-packs-from-local".into(),
                    "--destination".into(),
                    display(&directory.join("firmware"))?.into(),
                ]);
                if has("cmake") {
                    task(
                        "Configure firmware",
                        "cube",
                        ["cmake", "-S", "firmware", "-B", "build"]
                            .map(String::from)
                            .to_vec(),
                    );
                    task(
                        "Build firmware",
                        "cube",
                        ["cmake", "--build", "build"].map(String::from).to_vec(),
                    );
                } else {
                    summary.push_str("CMake command unavailable. Export only, no tasks.\n");
                }
            }
            Provider::EspIdf => {
                ensure!(identifier(&target), "Enter the ESP-IDF target identifier");
                steps.push(vec!["create-project".into(), name.clone()]);
                steps.push(vec!["set-target".into(), target]);
                task("Build firmware", "idf.py", vec!["build".into()]);
            }
            Provider::Custom => {
                ensure!(
                    target.contains("{name}"),
                    "Include {{name}} in the create arguments. Your CLI must create this folder."
                );
                steps.push(command_args(&target, &name)?);
                let command = exe
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("Invalid executable name")?;
                if tasks {
                    ensure!(
                        identifier(command),
                        "The task command must have a portable filename"
                    );
                    // Studio task arguments are joined as shell text. Keep the user's
                    // native quotes and escapes, unlike generator arguments (direct argv).
                    ensure!(
                        !arguments.trim().is_empty(),
                        "Enter the build arguments or uncheck Add tasks."
                    );
                    task(
                        "Build firmware",
                        command,
                        vec![arguments.replace("{name}", &name)],
                    );
                }
            }
        }
        for cmd in &steps {
            summary.push_str(&format!(
                "\n{}  {}\n",
                exe.display(),
                serde_json::to_string(cmd)?
            ));
        }
        let tasks = if tasks && !recipes.is_empty() {
            Some(serde_json::to_string_pretty(&recipes)?)
        } else {
            None
        };
        Ok(Plan {
            provider,
            directory,
            executable: exe,
            summary,
            steps,
            template,
            tasks,
        })
    }

    pub fn create(&self, plan: Plan) -> Result<PathBuf> {
        let dir = plan.directory;
        ensure!(!self.cancelled.load(Ordering::Acquire), "Cancelled");
        // Reserve the destination exclusively. A competing create after review must never
        // turn set-target or a vendor export into a command on an existing project.
        if let Some(template) = &plan.template {
            template.verify(&self.cancelled)?;
        }
        if plan.provider == Provider::Cube {
            crate::cubecli::check_ancestors(&dir)?;
        }
        fs::create_dir(&dir)
            .with_context(|| format!("Could not create new folder {}", dir.display()))?;
        let create = || -> Result<()> {
            if let Some(template) = plan.template {
                for (name, item) in template.entries() {
                    let output = dir.join(name);
                    if item.fingerprint.is_none() {
                        fs::create_dir_all(output)?;
                        continue;
                    }
                    let source = template.verify_file(name, &self.cancelled)?;
                    if let Some(parent) = output.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    // Installed packs can be read-only. Create a new editable file
                    // without inheriting pack permissions or following an existing link.
                    let mut file = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(output)?;
                    let mut content = fs::File::open(source)?;
                    std::io::copy(&mut content, &mut file)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if item.mode & 0o111 != 0 {
                            let mut mode = file.metadata()?.permissions();
                            mode.set_mode(mode.mode() | 0o100);
                            file.set_permissions(mode)?;
                        }
                    }
                }
            } else if plan.provider == Provider::Cube {
                for cmd in &plan.steps {
                    self.run(&plan.executable, cmd, &dir)?;
                }
                ensure!(
                    dir.join("firmware/CMakeLists.txt").is_file(),
                    "CubeMX2 did not produce the requested CMake project"
                );
            } else {
                // Generators such as idf.py require a non-existent child folder.
                let scratch = tempfile::tempdir_in(&dir)?;
                self.run(
                    &plan.executable,
                    plan.steps.first().context("Missing create step")?,
                    scratch.path(),
                )?;
                let generated = scratch
                    .path()
                    .join(dir.file_name().context("Invalid project name")?);
                directory(&generated).context("The CLI must create the named project directory")?;
                let mut count = 0;
                for entry in fs::read_dir(&generated)? {
                    let entry = entry?;
                    fs::rename(entry.path(), dir.join(entry.file_name()))?;
                    count += 1;
                }
                ensure!(count > 0, "The generator returned an empty project");
                drop(scratch);
                for cmd in plan.steps.iter().skip(1) {
                    self.run(&plan.executable, cmd, &dir)?;
                }
            }
            ensure!(!self.cancelled.load(Ordering::Acquire), "Cancelled");
            directory(&dir)?;
            if let Some(tasks) = plan.tasks {
                let bkpt = dir.join(".bkpt");
                match fs::create_dir(&bkpt) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => directory(&bkpt)?,
                    Err(e) => return Err(e.into()),
                }
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(bkpt.join("tasks.json"))
                    .context("Cannot add tasks.json. Existing tasks were preserved")?;
                writeln!(file, "{tasks}")?;
            }
            Ok(())
        };
        if let Err(error) = create() {
            // Only release an empty reservation. Never recursively delete a
            // partial project or a file another process placed in this folder.
            return match fs::remove_dir(&dir) {
                Ok(()) => Err(error.context("Generation failed. You can retry with the same name")),
                Err(_) => Err(error.context(format!(
                    "Generation incomplete. Inspect {} before retrying",
                    dir.display()
                ))),
            };
        }
        Ok(dir)
    }
}
