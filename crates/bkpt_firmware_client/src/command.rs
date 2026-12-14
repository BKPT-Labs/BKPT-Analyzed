// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    io::Read as _,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// `bkpt-fw` bounds its own JSON packets; this only stops a runaway process.
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(20);
const MAX_DIAGNOSTIC_CHARS: usize = 2000;
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(900);

/// What a reviewed command does to the user's files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Reads catalogs or project sources.
    Read,
    /// Creates one file inside the project (a saved solution).
    WritesFile,
    /// Creates a firmware project inside the workspace.
    WritesProject,
    /// Runs the project's own build scripts. They are ordinary programs: what
    /// they touch is up to the project, not confined by this tool.
    RunsBuild,
}

/// How a flag's value is checked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flag {
    Switch,
    Value,
    /// The name of an installed catalog. `bkpt-fw` would also accept a file
    /// path here, so only route names are let through.
    Route,
    /// A path that must stay inside the working directory.
    ProjectPath,
}

struct Rule {
    words: &'static [&'static str],
    flags: &'static [(&'static str, Flag)],
    effect: Effect,
    /// A flag that upgrades a read-only command to one that writes a file.
    writes_with: Option<&'static str>,
}

/// The only commands Studio and its agents may run. Operator options such as
/// catalog paths and tool locations come from generated configuration and are
/// never accepted from a model, so they are absent from every rule.
const RULES: &[Rule] = &[
    Rule { words: &["system", "signals"], flags: &[("--package", Flag::ProjectPath), ("--pad", Flag::Value), ("--offset", Flag::Value), ("--limit", Flag::Value)], effect: Effect::Read, writes_with: None },
    Rule { words: &["routes"], flags: &[], effect: Effect::Read, writes_with: None },
    Rule {
        words: &["system", "list"],
        flags: &[("--package", Flag::ProjectPath), ("--offset", Flag::Value), ("--limit", Flag::Value)],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["system", "trace"],
        flags: &[("--package", Flag::ProjectPath), ("--pad", Flag::Value), ("--board", Flag::Value),
            ("--reference", Flag::Value), ("--pin", Flag::Value), ("--offset", Flag::Value), ("--limit", Flag::Value)],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["target-context"],
        flags: &[("--board", Flag::Value)],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["architecture", "discover"],
        flags: &[
            ("--catalog", Flag::Route),
            ("--target", Flag::Value),
            ("--section", Flag::Value),
            ("--id", Flag::Value),
            ("--offset", Flag::Value),
            ("--limit", Flag::Value),
            ("--include-excerpts", Flag::Switch),
        ],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["architecture", "solve"],
        flags: &[
            ("--catalog", Flag::Route),
            ("--request-file", Flag::ProjectPath),
            ("--save-solution", Flag::ProjectPath),
            ("--compact", Flag::Switch),
            ("--planning-view", Flag::Switch),
            ("--max-nodes", Flag::Value),
        ],
        effect: Effect::Read,
        writes_with: Some("--save-solution"),
    },
    Rule {
        words: &["architecture", "materialize"],
        flags: &[
            ("--catalog", Flag::Route),
            ("--solution-file", Flag::ProjectPath),
            ("--out", Flag::ProjectPath),
            ("--name", Flag::Value),
            ("--application-view", Flag::Switch),
        ],
        effect: Effect::WritesProject,
        writes_with: None,
    },
    Rule {
        words: &["build"],
        flags: &[("--project", Flag::ProjectPath)],
        effect: Effect::RunsBuild,
        writes_with: None,
    },
    Rule {
        words: &["sdk"],
        flags: &[
            ("--project", Flag::ProjectPath),
            ("--symbol", Flag::Value),
            ("--view", Flag::Value),
            ("--query", Flag::Value),
            ("--limit", Flag::Value),
        ],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["inspect"],
        flags: &[
            ("--project", Flag::ProjectPath),
            ("--structured", Flag::Switch),
            ("--query", Flag::Value),
            ("--context", Flag::Value),
            ("--match-mode", Flag::Value),
            ("--limit", Flag::Value),
            ("--max-chars", Flag::Value),
        ],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["knowledge", "coverage"],
        flags: &[("--scope", Flag::Value)],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["knowledge", "search"],
        flags: &[("--scope", Flag::Value), ("--query", Flag::Value), ("--limit", Flag::Value)],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["knowledge", "read"],
        flags: &[("--id", Flag::Value), ("--layout", Flag::Switch)],
        effect: Effect::Read,
        writes_with: None,
    },
    Rule {
        words: &["knowledge", "pins"],
        flags: &[("--part", Flag::Value), ("--signal", Flag::Value)],
        effect: Effect::Read,
        writes_with: None,
    },
];

/// A command that passed the allowlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reviewed {
    arguments: Vec<String>,
    effect: Effect,
    routes: Vec<String>,
    project_paths: Vec<String>,
}

impl Reviewed {
    pub fn effect(&self) -> Effect {
        self.effect
    }
    pub fn arguments(&self) -> &[String] {
        &self.arguments
    }
}

fn inside_working_directory(value: &str) -> bool {
    let path = Path::new(value);
    !value.is_empty()
        && !value.contains(':')
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

/// The same rule `bkpt-fw` uses to tell a route name from a path.
fn route_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

/// Checks an argument vector against the reviewed commands. Anything not
/// listed, including catalog construction and operator path options, is
/// refused rather than passed through.
pub fn review(arguments: &[String]) -> Result<Reviewed> {
    let rule = RULES
        .iter()
        .filter(|rule| {
            arguments.len() >= rule.words.len()
                && rule
                    .words
                    .iter()
                    .zip(arguments)
                    .all(|(word, argument)| word == argument)
        })
        .max_by_key(|rule| rule.words.len())
        .context("This bkpt-fw command is not available here")?;
    let mut effect = rule.effect;
    let (mut routes, mut project_paths) = (Vec::new(), Vec::new());
    let mut rest = arguments.iter().skip(rule.words.len());
    while let Some(flag) = rest.next() {
        let Some((_, kind)) = rule.flags.iter().find(|(name, _)| name == flag) else {
            bail!("Option {flag} is not available for this command");
        };
        if rule.writes_with == Some(flag.as_str()) {
            effect = Effect::WritesFile;
        }
        if *kind == Flag::Switch {
            continue;
        }
        let value = rest
            .next()
            .with_context(|| format!("Option {flag} needs a value"))?;
        ensure!(!value.starts_with("--"), "Option {flag} needs a value");
        match kind {
            Flag::ProjectPath => {
                ensure!(
                    inside_working_directory(value),
                    "{flag} must be a relative path inside the project folder"
                );
                project_paths.push(value.clone());
            }
            Flag::Route => {
                ensure!(
                    route_name(value),
                    "{flag} takes the name of an installed catalog, not a path"
                );
                routes.push(value.clone());
            }
            Flag::Switch | Flag::Value => {}
        }
    }
    Ok(Reviewed {
        arguments: arguments.to_vec(),
        effect,
        routes,
        project_paths,
    })
}

pub(crate) struct Captured {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Starts the process without a console window, and on Unix as the leader of
/// its own group so `stop_tree` can end everything it starts.
pub(crate) fn detach(process: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        process.creation_flags(0x08000000); // CREATE_NO_WINDOW: a GUI must not flash a console.
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::process::CommandExt as _;
        process.process_group(0);
    }
}

/// Ends a process and everything it started. A build is a tree (CMake, Ninja,
/// compilers); ending only the first process would leave the rest writing.
pub(crate) fn stop_tree(child: &mut std::process::Child) -> Result<()> {
    if child.try_wait()?.is_some() {
        // The first process is gone, but what it started may not be.
        signal_group(child);
        return Ok(());
    }
    let mut stopper;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        stopper = Command::new("taskkill");
        stopper
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    {
        // The process was started as the leader of its own group.
        stopper = Command::new("kill");
        stopper.args(["-KILL", &format!("-{}", child.id())]);
    }
    stopper
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match stopper.status() {
        Ok(status) if status.success() => {}
        // The direct stop below still ends the first process.
        Ok(status) => log::warn!("Stopping the whole process tree reported {status}"),
        Err(error) => log::warn!("Could not stop the whole process tree: {error}"),
    }
    if let Err(error) = child.kill() {
        // The process may have exited between the poll and the kill.
        if child.try_wait()?.is_none() {
            return Err(error).context("Stop the command");
        }
    }
    child.wait()?;
    Ok(())
}

/// Ends whatever is left of the process group a finished leader started.
/// Windows has no process groups; there only a live tree can be stopped.
#[cfg_attr(windows, allow(unused_variables))]
pub(crate) fn signal_group(child: &std::process::Child) {
    #[cfg(not(windows))]
    {
        // The group may already be empty, in which case `kill` says so.
        match Command::new("kill")
            .args(["-KILL", &format!("-{}", child.id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if !status.success() => {
                log::debug!("No process was left in the group ({status})")
            }
            Ok(_) => {}
            Err(error) => log::warn!("Could not signal the process group: {error}"),
        }
    }
}

/// Runs a prepared command to completion without a console window, collecting
/// bounded output. Cancellation and the time limit apply until the process has
/// exited and both of its output streams have closed, so a helper that
/// outlives the process and keeps a stream open cannot hold the caller.
pub(crate) fn capture(
    mut process: Command,
    executable: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Captured> {
    process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    detach(&mut process);
    let started = Instant::now();
    let mut child = process
        .spawn()
        .with_context(|| format!("Start {}", executable.display()))?;
    // Both streams are drained while the process runs so neither can fill and stall it.
    let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("firmware command output".into())
            .spawn(move || {
                let mut bytes = Vec::new();
                let result = match pipe {
                    Some(pipe) => pipe
                        .take(MAX_OUTPUT_BYTES as u64 + 1)
                        .read_to_end(&mut bytes)
                        .map(|_| bytes),
                    None => Ok(bytes),
                };
                // Nobody is listening once the caller has given up; that is fine.
                if sender.send(result).is_err() {
                    log::debug!("Command output arrived after the caller stopped waiting");
                }
            })
            .map(|_| receiver)
    };
    let streams = match (
        drain(child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>)),
        drain(child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>)),
    ) {
        (Ok(stdout), Ok(stderr)) => [stdout, stderr],
        (Err(error), _) | (_, Err(error)) => {
            stop_tree(&mut child)?;
            return Err(error).context("Read the firmware command output");
        }
    };
    let mut status = None;
    let mut output: [Option<Vec<u8>>; 2] = [None, None];
    loop {
        if status.is_none() {
            status = child.try_wait()?;
        }
        for (stream, collected) in streams.iter().zip(output.iter_mut()) {
            if collected.is_some() {
                continue;
            }
            match stream.try_recv() {
                Ok(bytes) => {
                    let bytes = bytes?;
                    ensure!(
                        bytes.len() <= MAX_OUTPUT_BYTES,
                        "The command returned more output than Studio accepts"
                    );
                    *collected = Some(bytes);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    bail!("Reading command output failed")
                }
            }
        }
        if let (Some(status), [Some(stdout), Some(stderr)]) = (status, &mut output) {
            return Ok(Captured {
                status,
                stdout: std::mem::take(stdout),
                stderr: std::mem::take(stderr),
            });
        }
        if cancelled.load(Ordering::Relaxed) || started.elapsed() > timeout {
            stop_tree(&mut child)?;
            bail!(if cancelled.load(Ordering::Relaxed) {
                "The firmware command was cancelled"
            } else {
                "The firmware command timed out"
            });
        }
        std::thread::sleep(POLL);
    }
}

/// Where the tool lives and the configuration Studio generated for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareTool {
    pub executable: PathBuf,
    pub config: PathBuf,
    pub cmake: Option<PathBuf>,
    /// Compiler and Ninja folders, prepended to PATH for builds.
    pub path_prefix: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub value: Value,
    pub elapsed: Duration,
}

impl FirmwareTool {
    /// Environment a host-owned agent needs to reach the same tool and data.
    pub fn environment(&self) -> Vec<(String, String)> {
        let mut variables = vec![(
            "BKPT_FW_CONFIG".to_owned(),
            self.config.to_string_lossy().into_owned(),
        )];
        if let Some(cmake) = &self.cmake {
            variables.push(("BKPT_FW_CMAKE".to_owned(), cmake.to_string_lossy().into_owned()));
        }
        variables
    }

    fn search_path(&self) -> Option<std::ffi::OsString> {
        let mut directories: Vec<PathBuf> = self.path_prefix.clone();
        if let Some(parent) = self.executable.parent() {
            directories.push(parent.to_path_buf());
        }
        directories.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        std::env::join_paths(directories).ok()
    }

    /// The checks that depend on this machine rather than on the argument
    /// text: a catalog must be an installed route that nothing in the working
    /// directory shadows, and project paths must still be inside the project
    /// once links are followed.
    fn confine(&self, command: &Reviewed, working_directory: &Path) -> Result<()> {
        if !command.routes.is_empty() {
            let text = fs::read_to_string(&self.config)
                .with_context(|| format!("Read {}", self.config.display()))?;
            let config: Value = serde_json::from_str(&text).context("Read the route list")?;
            for route in &command.routes {
                ensure!(
                    config["architecture_catalogs"].get(route).is_some(),
                    "{route} is not an installed capability catalog"
                );
                // `bkpt-fw` prefers a file of that name over the installed route.
                ensure!(
                    fs::symlink_metadata(working_directory.join(route)).is_err(),
                    "A file named {route} in the project folder would replace the installed catalog"
                );
            }
        }
        if !command.project_paths.is_empty() {
            let root = fs::canonicalize(working_directory)
                .with_context(|| format!("Resolve {}", working_directory.display()))?;
            for value in &command.project_paths {
                // A path that does not exist yet is judged by the folder it
                // would be created in.
                let mut existing = working_directory.join(value);
                while fs::symlink_metadata(&existing).is_err() {
                    ensure!(existing.pop(), "{value} has no existing parent folder");
                }
                let resolved = fs::canonicalize(&existing)
                    .with_context(|| format!("Resolve {}", existing.display()))?;
                ensure!(
                    resolved.starts_with(&root),
                    "{value} leaves the project folder through a link"
                );
            }
        }
        Ok(())
    }

    /// `bkpt-fw` with its configuration, working directory, environment and
    /// search path, ready to take `arguments`. Not public: every command a
    /// caller can name goes through `review` first.
    pub(crate) fn process(&self, arguments: &[String], working_directory: &Path) -> Result<Command> {
        ensure!(
            self.executable.is_absolute() && self.config.is_absolute(),
            "The firmware tool is not configured"
        );
        let mut process = Command::new(&self.executable);
        process
            .arg("--config")
            .arg(&self.config)
            .args(arguments)
            .current_dir(working_directory)
            // The generated configuration is the only source of catalogs and tools.
            .env_remove("BKPT_FW_DB")
            .env_remove("BKPT_FW_CONFIG");
        if let Some(cmake) = &self.cmake {
            process.env("BKPT_FW_CMAKE", cmake);
        }
        if let Some(path) = self.search_path() {
            process.env("PATH", path);
        }
        Ok(process)
    }

    /// The machine checks `run` makes before it starts anything. A command
    /// refused here would run nothing.
    pub fn preflight(&self, command: &Reviewed, working_directory: &Path) -> Result<()> {
        self.process(command.arguments(), working_directory)?;
        self.confine(command, working_directory)
    }

    /// Runs one reviewed command and returns the tool's `result` object, or its
    /// own error message. Blocks the calling thread: use a background executor.
    pub fn run(
        &self,
        command: &Reviewed,
        working_directory: &Path,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Output> {
        let process = self.process(command.arguments(), working_directory)?;
        ensure!(
            !cancelled.load(Ordering::Relaxed),
            "The firmware command was cancelled"
        );
        self.confine(command, working_directory)?;
        let started = Instant::now();
        let captured = capture(process, &self.executable, timeout, cancelled)?;
        let response: Value = serde_json::from_slice(&captured.stdout).with_context(|| {
            // Without a result the tool's own diagnostics are all there is to go on.
            let said = String::from_utf8_lossy(&captured.stderr);
            let said: String = said.trim().chars().take(MAX_DIAGNOSTIC_CHARS).collect();
            format!(
                "bkpt-fw returned no JSON result (exit status {}){}{said}",
                captured.status,
                if said.is_empty() { "" } else { ": " }
            )
        })?;
        if response["ok"] == Value::Bool(true) {
            return Ok(Output {
                value: response["result"].clone(),
                elapsed: started.elapsed(),
            });
        }
        let message = response["error"]["message"]
            .as_str()
            .unwrap_or("bkpt-fw reported a failure without a message");
        bail!("{message}")
    }
}

/// The first line a build tool prints for `--version`, without a console
/// window and within `timeout`. Blocks the calling thread.
pub fn version_line(executable: &Path, timeout: Duration, cancelled: &AtomicBool) -> Result<String> {
    let mut process = Command::new(executable);
    process.arg("--version");
    let captured = capture(process, executable, timeout, cancelled)?;
    ensure!(
        captured.status.success(),
        "{} --version exited with {}",
        executable.display(),
        captured.status
    );
    String::from_utf8_lossy(&captured.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .with_context(|| format!("{} --version printed nothing", executable.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn reviewed_commands_are_classified_by_what_they_write() {
        for (command, effect) in [
            ("routes", Effect::Read),
            ("architecture discover --catalog c --target t --section edges --offset 20 --limit 20", Effect::Read),
            ("architecture solve --catalog c --request-file .bkpt/request.json --compact", Effect::Read),
            ("architecture solve --catalog c --request-file r.json --save-solution s.json --compact", Effect::WritesFile),
            ("architecture materialize --catalog c --solution-file s.json --out fw --application-view", Effect::WritesProject),
            ("build --project fw", Effect::RunsBuild),
            ("knowledge pins --part P --signal S", Effect::Read),
        ] {
            assert_eq!(review(&arguments(command)).expect(command).effect(), effect, "{command}");
        }
    }

    #[test]
    fn everything_outside_the_reviewed_set_is_refused() {
        for command in [
            "",
            "architecture build --manifest m --review r --source-root s --out o",
            "devices build --manifest m",
            "corpus build",
            "routes --config other.json",
            "architecture discover --db other.sqlite",
            "architecture discover --catalog",
            "architecture discover --catalog --target",
            "architecture discover --catalog D:/outside/catalog.sqlite --target t --section edges",
            "architecture discover --catalog ../catalog.sqlite --target t --section edges",
            "architecture discover --catalog folder/catalog --target t --section edges",
            "architecture solve --catalog .. --request-file r.json",
            "build --project ../elsewhere",
            "build --project C:/elsewhere",
            "build --project /elsewhere",
            "architecture materialize --catalog c --solution-file s.json --out fw --foundations other.json",
            "architecture solve --catalog c --save-solution ../../outside.json",
            "prepare --board b --out x",
            // Bench instruments are read through the Toolkit engine, never bkpt-fw.
            "bench serve",
            "bench release",
            "bench discover",
            "bench measure --instrument i --resource r --channel CH1 --quantity vpp",
        ] {
            assert!(review(&arguments(command)).is_err(), "{command}");
        }
    }

    fn tool(directory: &Path) -> FirmwareTool {
        let config = directory.join("bkpt-fw.json");
        fs::write(&config, r#"{"architecture_catalogs":{"installed":"C:/catalog.sqlite"}}"#)
            .expect("configuration");
        FirmwareTool {
            executable: directory.join("absent-bkpt-fw"),
            config,
            cmake: None,
            path_prefix: Vec::new(),
        }
    }

    #[test]
    fn a_catalog_must_be_an_installed_route_that_no_project_file_shadows() {
        let directory = tempfile::tempdir().expect("configuration directory");
        let project = tempfile::tempdir().expect("project");
        let tool = tool(directory.path());
        let command = |route: &str| {
            review(&arguments(&format!(
                "architecture discover --catalog {route} --target t --section edges"
            )))
            .expect("reviewed")
        };
        assert!(tool.confine(&command("installed"), project.path()).is_ok());
        let unknown = tool.confine(&command("other"), project.path()).expect_err("unknown");
        assert!(format!("{unknown:#}").contains("not an installed"));
        fs::write(project.path().join("installed"), b"not a catalog").expect("shadow");
        let shadowed = tool.confine(&command("installed"), project.path()).expect_err("shadow");
        assert!(format!("{shadowed:#}").contains("replace the installed catalog"));
    }

    #[test]
    fn a_project_path_may_not_leave_the_project_through_a_link() {
        let directory = tempfile::tempdir().expect("configuration directory");
        let project = tempfile::tempdir().expect("project");
        let outside = tempfile::tempdir().expect("outside");
        let tool = tool(directory.path());
        fs::create_dir(project.path().join("firmware")).expect("folder");
        let inside = review(&arguments("build --project firmware")).expect("reviewed");
        assert!(tool.confine(&inside, project.path()).is_ok());
        let fresh = review(&arguments("build --project firmware/new/deeper")).expect("reviewed");
        assert!(tool.confine(&fresh, project.path()).is_ok());
        let link = project.path().join("external");
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .output()
            .is_ok_and(|output| output.status.success());
        #[cfg(not(windows))]
        let linked = std::os::unix::fs::symlink(outside.path(), &link).is_ok();
        // Creating a link can be forbidden on a locked-down machine; the
        // lexical cases above still run there.
        if linked {
            for command in ["build --project external", "build --project external/new"] {
                let escaped = review(&arguments(command)).expect("reviewed");
                let error = tool.confine(&escaped, project.path()).expect_err(command);
                assert!(format!("{error:#}").contains("through a link"), "{error:#}");
            }
        }
    }

    #[test]
    fn a_missing_tool_reports_an_error_instead_of_hanging() {
        let directory = tempfile::tempdir().expect("working directory");
        let tool = FirmwareTool {
            executable: directory.path().join("absent-bkpt-fw"),
            config: directory.path().join("bkpt-fw.json"),
            cmake: None,
            path_prefix: Vec::new(),
        };
        let command = review(&arguments("routes")).expect("reviewed");
        assert!(
            tool.run(&command, directory.path(), QUERY_TIMEOUT, &AtomicBool::new(false))
                .is_err()
        );
        assert_eq!(tool.environment().len(), 1);
    }

    #[test]
    fn a_missing_build_tool_has_no_version() {
        let directory = tempfile::tempdir().expect("tools");
        let missing = directory.path().join("absent-cmake");
        assert!(version_line(&missing, QUERY_TIMEOUT, &AtomicBool::new(false)).is_err());
    }
}
