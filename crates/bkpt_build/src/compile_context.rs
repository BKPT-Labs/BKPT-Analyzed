// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

const DATABASE_LIMIT: usize = 32 * 1024 * 1024;
const ROW_LIMIT: usize = 100_000;

/// Indexing availability is independent of build success. A database is captured
/// under the operation lease and never reopened to choose a different image.
#[derive(Clone, Debug)]
pub enum Database {
    Available(Arc<CapturedDatabase>),
    Unavailable(String),
}

#[derive(Debug)]
pub struct CapturedDatabase {
    rows: Vec<Command>,
    toolchains: Vec<Toolchain>,
    generator: String,
    multi_config: bool,
    intermediate_strategy: String,
    snapshot: crate::cmake::Snapshot,
    path: PathBuf,
    hash: String,
    recipe_inputs: BTreeMap<PathBuf, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Command {
    pub directory: String,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Toolchain {
    pub language: String,
    pub compiler: Option<Compiler>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Compiler {
    pub path: Option<String>,
    pub id: Option<String>,
}

impl Database {
    pub(crate) fn capture(
        build: &Path,
        generator: &Value,
        toolchains: &Value,
        intermediate_strategy: &str,
        recipe_inputs: &BTreeMap<PathBuf, String>,
        snapshot: &crate::cmake::Snapshot,
    ) -> Self {
        match CapturedDatabase::capture(
            build,
            generator,
            toolchains,
            intermediate_strategy,
            recipe_inputs,
            snapshot,
        ) {
            Ok(database) => Self::Available(Arc::new(database)),
            Err(error) => Self::Unavailable(format!("{error:#}")),
        }
    }

    pub(crate) fn checked(self) -> Self {
        match &self {
            Self::Available(database) => match database.verify() {
                Ok(()) => self,
                Err(error) => Self::Unavailable(format!("{error:#}")),
            },
            _ => self,
        }
    }
}

impl CapturedDatabase {
    fn capture(
        build: &Path,
        generator: &Value,
        toolchains: &Value,
        intermediate_strategy: &str,
        recipe_inputs: &BTreeMap<PathBuf, String>,
        snapshot: &crate::cmake::Snapshot,
    ) -> Result<Self> {
        let path = build.join("compile_commands.json");
        ensure!(
            path.exists(),
            "CMake did not export compile commands; choose a fresh build folder or enable CMAKE_EXPORT_COMPILE_COMMANDS in the cache or recipe, using a supported Make/Ninja generator"
        );
        let bytes = crate::cmake_driver::read_bounded(&path, DATABASE_LIMIT)?;
        let rows = parse_database(&bytes)?;
        let toolchains: Vec<Toolchain> = serde_json::from_value(toolchains.clone())?;
        let mut recipe_inputs = recipe_inputs.clone();
        for compiler in toolchains
            .iter()
            .filter_map(|toolchain| toolchain.compiler.as_ref())
            .filter_map(|compiler| compiler.path.as_ref())
        {
            let path = Path::new(compiler).canonicalize()?;
            recipe_inputs.insert(path.clone(), crate::cmake_driver::file_fingerprint(&path)?);
        }
        let database = Self {
            snapshot: snapshot.clone(),
            rows,
            toolchains,
            generator: generator["name"]
                .as_str()
                .context("Missing generator name")?
                .into(),
            multi_config: generator["multiConfig"].as_bool().unwrap_or(false),
            intermediate_strategy: intermediate_strategy.into(),
            path,
            hash: format!("{:x}", Sha256::digest(&bytes)),
            recipe_inputs,
        };
        database.verify()?;
        Ok(database)
    }

    /// Recipe/tool changes invalidate flags; ordinary source edits do not.
    /// Call from the build service or a background task, never from rendering.
    pub fn verify(&self) -> Result<()> {
        let bytes = crate::cmake_driver::read_bounded(&self.path, DATABASE_LIMIT)?;
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == self.hash,
            "Compile commands changed; configure again before selecting an indexing context"
        );
        crate::cmake_driver::check_inputs(&self.recipe_inputs)
            .context("Indexing recipe or tool changed; configure again")?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct ImageContext {
    pub targets: Vec<String>,
    pub files: Vec<FileContext>,
    pub commands: Vec<Command>,
    pub issues: Vec<String>,
}

#[derive(Debug)]
pub struct FileContext {
    pub path: String,
    pub targets: Vec<String>,
    pub state: FileState,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FileState {
    Exact,
    SharedIdentical,
    Ambiguous,
    Unavailable(String),
}

impl CapturedDatabase {
    /// Each emitted row belongs to this image's proven link inputs. Order-only
    /// dependencies never broaden the context. Missing rows remain explicit,
    /// because clangd may infer flags for any file omitted from a database.
    pub fn for_image(&self, image: &str) -> Result<ImageContext> {
        let snapshot = &self.snapshot;
        self.verify()?;
        ensure!(
            matches!(
                self.generator.as_str(),
                "Ninja" | "Ninja Multi-Config" | "Unix Makefiles" | "MinGW Makefiles"
            ),
            "Compile context is not qualified for generator {}",
            self.generator
        );
        ensure!(
            !(cfg!(windows) && self.generator == "Unix Makefiles"),
            "POSIX Makefile quoting on Windows is not qualified; use MinGW Makefiles or Ninja"
        );
        ensure!(
            matches!(self.intermediate_strategy.as_str(), "" | "FULL"),
            "Compile context needs FULL intermediate directories; {} is not qualified",
            self.intermediate_strategy
        );
        let (image, _) = snapshot.executable_artifact(image)?;
        let build_root = Path::new(&snapshot.build_root);
        let source_root = Path::new(&snapshot.source_root);
        let mut target_ids = BTreeSet::from([image.id.clone()]);
        let mut issues = Vec::new();
        let mut artifacts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for target in snapshot
            .targets
            .values()
            .filter(|target| matches!(target.kind.as_str(), "STATIC_LIBRARY" | "SHARED_LIBRARY"))
        {
            for artifact in &target.artifacts {
                artifacts
                    .entry(path_key(&build_root.join(&artifact.path)))
                    .or_default()
                    .insert(target.id.clone());
            }
        }
        let mut pending = vec![image.id.clone()];
        while let Some(id) = pending.pop() {
            let current = &snapshot.targets[&id];
            if current.dependencies.iter().any(|dependency| {
                snapshot
                    .targets
                    .get(&dependency.id)
                    .is_some_and(|target| target.kind == "OBJECT_LIBRARY")
            }) {
                if issues.len() < 64 {
                    issues.push(format!("{} has an object-library dependency whose source ownership is not qualified; those files may use inferred flags", current.name));
                }
            }
            let Some(link) = &current.link else { continue };
            let link_directory = if self.generator.ends_with("Makefiles") {
                build_root.join(
                    &current
                        .paths
                        .as_ref()
                        .context("Missing link working directory")?
                        .build,
                )
            } else {
                build_root.to_path_buf()
            };
            for fragment in link
                .command_fragments
                .iter()
                .filter(|fragment| fragment.role == "libraries")
            {
                for token in split_command(&fragment.fragment)? {
                    if token.starts_with('-') {
                        continue;
                    }
                    let candidate = path_key(&link_directory.join(&token));
                    if let Some(matches) = artifacts.get(&candidate) {
                        if matches.len() == 1 {
                            for id in matches {
                                if target_ids.insert(id.clone()) {
                                    pending.push(id.clone());
                                }
                            }
                        } else if issues.len() < 64 {
                            issues.push(format!("Linked artifact {token} belongs to multiple CMake targets; its source context is unavailable"));
                        }
                    } else if issues.len() < 64
                        && candidate.starts_with(&format!("{}/", path_key(build_root)))
                    {
                        issues.push(format!("Linked input {token} has no CMake source context; its files may use inferred flags"));
                    }
                }
            }
        }
        let mut object_roots: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for id in &target_ids {
            if let Ok(root) = object_root(snapshot, &snapshot.targets[id], self.multi_config) {
                object_roots
                    .entry(path_key(&root))
                    .or_default()
                    .push(id.clone());
            }
        }
        let mut rows_by_file: BTreeMap<(String, String), Vec<&Command>> = BTreeMap::new();
        for row in &self.rows {
            let mut matched = BTreeSet::new();
            for output in output_keys(snapshot, row) {
                let mut parent = output.as_str();
                while let Some(separator) = parent.rfind('/') {
                    parent = &parent[..separator];
                    if let Some(ids) = object_roots.get(parent) {
                        if let [id] = ids.as_slice()
                            && matched.insert(id)
                        {
                            rows_by_file
                                .entry((
                                    path_key(&Path::new(&row.directory).join(&row.file)),
                                    id.clone(),
                                ))
                                .or_default()
                                .push(row);
                        }
                        break;
                    }
                }
            }
        }
        let mut files: BTreeMap<String, Vec<(String, String, Result<Command, String>)>> =
            BTreeMap::new();
        for target_id in &target_ids {
            let target = &snapshot.targets[target_id];
            for source in &target.sources {
                let Some(group_index) = source.compile_group_index else {
                    continue;
                };
                let source_path = source_root.join(&source.path);
                let key = path_key(&source_path);
                let candidates = rows_by_file
                    .get(&(key.clone(), target_id.clone()))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let accepted = self.select_row(snapshot, target, group_index, candidates);
                files.entry(key).or_default().push((
                    display_path(&source_path),
                    target.name.clone(),
                    accepted.map_err(|error| format!("{error:#}")),
                ));
            }
        }
        let mut context = ImageContext {
            targets: target_ids
                .iter()
                .map(|id| snapshot.targets[id].name.clone())
                .collect(),
            files: Vec::new(),
            commands: Vec::new(),
            issues,
        };
        for entries in files.into_values() {
            let path = entries[0].0.clone();
            let targets = entries.iter().map(|entry| entry.1.clone()).collect();
            let commands: Vec<_> = entries
                .iter()
                .filter_map(|entry| entry.2.as_ref().ok())
                .collect();
            let state = if let Some(error) = entries.iter().find_map(|entry| entry.2.as_ref().err())
            {
                FileState::Unavailable(error.clone())
            } else if commands
                .iter()
                .skip(1)
                .any(|command| command_identity(command) != command_identity(commands[0]))
            {
                FileState::Ambiguous
            } else {
                let mut command = commands[0].clone();
                command.file = path.clone();
                context.commands.push(command);
                if commands.len() == 1 {
                    FileState::Exact
                } else {
                    FileState::SharedIdentical
                }
            };
            context.files.push(FileContext {
                path,
                targets,
                state,
            });
        }
        Ok(context)
    }

    fn select_row(
        &self,
        snapshot: &crate::cmake::Snapshot,
        target: &crate::cmake::Target,
        group_index: usize,
        candidates: &[&Command],
    ) -> Result<Command> {
        let group = target
            .compile_groups
            .get(group_index)
            .context("Missing compile group")?;
        ensure!(
            group.precompile_headers.is_empty(),
            "Precompiled headers are not qualified for this context"
        );
        ensure!(
            matches!(group.language.as_str(), "C" | "CXX" | "ASM"),
            "Language {} is not qualified",
            group.language
        );
        let compiler = self
            .toolchains
            .iter()
            .find(|toolchain| toolchain.language == group.language)
            .and_then(|toolchain| toolchain.compiler.as_ref())
            .context("Missing compiler identity")?;
        ensure!(
            matches!(compiler.id.as_deref(), Some("GNU" | "Clang" | "AppleClang")),
            "Compiler is not qualified for clangd context"
        );
        let compiler_path =
            Path::new(compiler.path.as_deref().context("Missing compiler path")?).canonicalize()?;
        let object_root = object_root(snapshot, target, self.multi_config)?;
        let object_prefix = format!("{}/", path_key(&object_root));
        let mut accepted = Vec::new();
        let mut failure = "No matching compile row (export may be disabled for this target, or unity compilation is in use)".to_owned();
        for row in candidates {
            if row.output.is_none() {
                failure = "Compile row has no output identity".into();
                continue;
            }
            let outputs = output_keys(snapshot, row);
            if !outputs
                .iter()
                .any(|output| output.starts_with(&object_prefix))
            {
                continue;
            }
            let checked = (|| -> Result<Command> {
                let source_key =
                    display_path(&Path::new(&row.directory).join(&row.file)).to_lowercase();
                ensure!(
                    !(source_key.contains("/cmakefiles/") && source_key.contains("/unity/unity_")),
                    "Unity translation units do not provide exact per-source contexts"
                );
                let arguments = match &row.arguments {
                    Some(arguments) => arguments.clone(),
                    None => split_command(row.command.as_deref().context("Missing command")?)?,
                };
                ensure!(arguments.len() >= 2, "Incomplete compile command");
                ensure!(
                    !arguments.iter().any(|argument| argument.starts_with('@')),
                    "Response-file compile commands need qualified expansion"
                );
                ensure!(
                    !arguments.iter().any(|argument| matches!(
                        argument.as_str(),
                        "&&" | "||" | "|" | ";" | ">" | "<"
                    )),
                    "Shell-wrapped compilation is not qualified"
                );
                ensure!(
                    Path::new(&row.directory)
                        .join(&arguments[0])
                        .canonicalize()?
                        == compiler_path,
                    "Compiler launcher or compiler identity is not qualified"
                );
                let source_argument = arguments
                    .iter()
                    .position(|argument| argument == "-c")
                    .and_then(|index| arguments.get(index + 1))
                    .context("Compile row has no direct -c source")?;
                ensure!(
                    path_key(&Path::new(&row.directory).join(source_argument))
                        == path_key(&Path::new(&row.directory).join(&row.file)),
                    "Compile source contradicts database identity"
                );
                let actual_output =
                    option_value(&arguments, "-o").context("Compile row has no -o output")?;
                let actual_output = Path::new(&row.directory).join(actual_output);
                let actual_output_key = path_key(&actual_output);
                ensure!(
                    actual_output_key.starts_with(&object_prefix)
                        && outputs.contains(&actual_output_key),
                    "Compile output contradicts database identity"
                );
                for define in &group.defines {
                    ensure!(
                        option_values(&arguments, "-D")
                            .iter()
                            .any(|value| *value == define.define),
                        "Compile row is missing definition {}",
                        define.define
                    );
                }
                let mut position = 0;
                for fragment in &group.compile_command_fragments {
                    let fragment = split_command(&fragment.fragment)?;
                    if fragment.is_empty() {
                        continue;
                    }
                    let found = arguments[position..]
                        .windows(fragment.len())
                        .position(|window| window == fragment)
                        .context("Compile flags do not match the selected group")?;
                    position += found + fragment.len();
                }
                let includes = include_arguments(&arguments, Path::new(&row.directory));
                let mut position = 0;
                for include in &group.includes {
                    let key = include_path_key(&Path::new(&row.directory).join(&include.path));
                    let found = includes[position..]
                        .iter()
                        .position(|(path, system)| *path == key && *system == include.is_system)
                        .context("Compile include order does not match the selected group")?;
                    position += found + 1;
                }
                if let Some(sysroot) = &group.sysroot {
                    ensure!(
                        arguments.iter().any(|argument| argument
                            .strip_prefix("--sysroot=")
                            .is_some_and(|path| path_key(&Path::new(&row.directory).join(path))
                                == path_key(Path::new(&sysroot.path)))),
                        "Compile sysroot does not match the selected group"
                    );
                }
                Ok(Command {
                    output: Some(display_path(&actual_output)),
                    arguments: Some(arguments),
                    command: None,
                    ..(*row).clone()
                })
            })();
            match checked {
                Ok(command) => accepted.push(command),
                Err(error) => failure = format!("{error:#}"),
            }
        }
        ensure!(!accepted.is_empty(), "{failure}");
        ensure!(
            accepted
                .iter()
                .skip(1)
                .all(|command| command_identity(command) == command_identity(&accepted[0])),
            "Multiple conflicting rows for this target and source"
        );
        Ok(accepted.remove(0))
    }
}

pub(crate) fn object_root(
    snapshot: &crate::cmake::Snapshot,
    target: &crate::cmake::Target,
    multi_config: bool,
) -> Result<PathBuf> {
    let paths = target.paths.as_ref().context("Missing target paths")?;
    ensure!(
        !target.name.contains(['/', '\\', ':']) && !matches!(target.name.as_str(), "." | ".."),
        "Unsupported target directory spelling"
    );
    let mut root = Path::new(&snapshot.build_root)
        .join(&paths.build)
        .join("CMakeFiles")
        .join(format!("{}.dir", target.name));
    if multi_config {
        root.push(&snapshot.configuration);
    }
    Ok(root)
}

fn output_keys(snapshot: &crate::cmake::Snapshot, row: &Command) -> BTreeSet<String> {
    // CMake's Makefile database can spell `output` relative to the top-level
    // build directory even when `directory` is a subdirectory. Accept that
    // spelling only when it also agrees with the actual compiler's -o argument.
    row.output
        .iter()
        .flat_map(|output| {
            [
                path_key(&Path::new(&row.directory).join(output)),
                path_key(&Path::new(&snapshot.build_root).join(output)),
            ]
        })
        .collect()
}

fn option_values<'a>(arguments: &'a [String], flag: &str) -> Vec<&'a str> {
    let mut values = Vec::new();
    let mut index = 1;
    while index < arguments.len() {
        if arguments[index] == flag {
            index += 1;
            if let Some(value) = arguments.get(index) {
                values.push(value.as_str());
            }
        } else if let Some(value) = arguments[index]
            .strip_prefix(flag)
            .filter(|value| !value.is_empty())
        {
            values.push(value);
        }
        index += 1;
    }
    values
}

fn option_value<'a>(arguments: &'a [String], flag: &str) -> Option<&'a str> {
    option_values(arguments, flag).last().copied()
}

fn include_arguments(arguments: &[String], directory: &Path) -> Vec<(String, bool)> {
    let mut result = Vec::new();
    let mut index = 1;
    while index < arguments.len() {
        for (flag, system) in [("-isystem", true), ("-I", false)] {
            if let Some(value) = arguments[index].strip_prefix(flag) {
                let value = if value.is_empty() {
                    index += 1;
                    arguments.get(index).map(String::as_str).unwrap_or("")
                } else {
                    value
                };
                result.push((include_path_key(&directory.join(value)), system));
                break;
            }
        }
        index += 1;
    }
    result
}

fn include_path_key(path: &Path) -> String {
    // MinGW Makefiles can use Windows short directory names for includes with
    // spaces. Compare existing directories by their resolved filesystem path.
    path_key(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
}

fn command_identity(command: &Command) -> (String, Vec<&str>) {
    let mut values = Vec::new();
    let mut skip = false;
    for argument in command.arguments.as_deref().unwrap_or_default() {
        if skip {
            skip = false;
            continue;
        }
        if matches!(argument.as_str(), "-o" | "-MF" | "-MT" | "-MQ") {
            skip = true;
            continue;
        }
        if matches!(argument.as_str(), "-c" | "-MD" | "-MMD" | "-MP") {
            continue;
        }
        values.push(argument.as_str());
    }
    (path_key(Path::new(&command.directory)), values)
}

fn display_path(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    if let Some(path) = path.strip_prefix("//?/UNC/") {
        format!("//{path}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_owned()
    }
}

fn path_key(path: &Path) -> String {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    let path = display_path(&normalized);
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    }
}

fn split_command(command: &str) -> Result<Vec<String>> {
    if cfg!(windows) {
        split_windows(command)
    } else {
        shlex::split(command).context("Unterminated shell quoting in compile command")
    }
}

fn split_windows(command: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut value = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut characters = command.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' => {
                let mut count = 1;
                while characters.peek() == Some(&'\\') {
                    characters.next();
                    count += 1;
                }
                if characters.peek() == Some(&'"') {
                    characters.next();
                    value.extend(std::iter::repeat_n('\\', count / 2));
                    if count % 2 == 0 {
                        quoted = !quoted;
                    } else {
                        value.push('"');
                    }
                } else {
                    value.extend(std::iter::repeat_n('\\', count));
                }
                started = true;
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            character if character.is_ascii_whitespace() && !quoted => {
                if started {
                    result.push(std::mem::take(&mut value));
                    started = false;
                }
            }
            character => {
                value.push(character);
                started = true;
            }
        }
    }
    ensure!(!quoted, "Unterminated Windows quoting in compile command");
    if started {
        result.push(value);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_quoting_preserves_paths_empty_arguments_and_literal_quotes() -> Result<()> {
        assert_eq!(
            split_windows(
                r#""C:\Tool chain\gcc.exe" -DNAME=\"hello\" "-IC:\Source Ω\include" "" "C:\trailing\\""#
            )?,
            [
                "C:\\Tool chain\\gcc.exe",
                "-DNAME=\"hello\"",
                "-IC:\\Source Ω\\include",
                "",
                "C:\\trailing\\"
            ]
        );
        assert!(split_windows("gcc \"unfinished").is_err());
        Ok(())
    }

    #[test]
    fn database_limits_and_invalid_commands_are_rejected() -> Result<()> {
        let directory = std::env::temp_dir();
        let valid = serde_json::json!({"directory":directory,"file":"main.c","arguments":["cc","-c","main.c"]});
        assert_eq!(
            parse_database(&serde_json::to_vec(std::slice::from_ref(&valid))?)?.len(),
            1
        );
        for field in ["directory", "file", "arguments"] {
            let mut row = valid.clone();
            row.as_object_mut().context("row")?.remove(field);
            assert!(parse_database(&serde_json::to_vec(&[row])?).is_err());
        }
        assert!(parse_database(&vec![b' '; DATABASE_LIMIT + 1]).is_err());
        assert!(parse_database(&serde_json::to_vec(&vec![valid; ROW_LIMIT + 1])?).is_err());
        Ok(())
    }
}

pub fn parse_database(bytes: &[u8]) -> Result<Vec<Command>> {
    ensure!(
        bytes.len() <= DATABASE_LIMIT,
        "Compilation database exceeds 32 MiB"
    );
    let rows: Vec<Command> =
        serde_json::from_slice(bytes).context("Invalid compilation database")?;
    ensure!(
        rows.len() <= ROW_LIMIT,
        "Compilation database exceeds 100000 rows"
    );
    for row in &rows {
        crate::text(&row.directory, "Compile working directory")?;
        crate::text(&row.file, "Compile source")?;
        ensure!(
            Path::new(&row.directory).is_absolute(),
            "Compile working directory must be absolute"
        );
        ensure!(
            row.arguments.is_some() || row.command.is_some(),
            "Compile row has no command"
        );
        if let Some(arguments) = &row.arguments {
            ensure!(
                !arguments.is_empty() && arguments.len() <= 65536,
                "Invalid compile argument count"
            );
            for argument in arguments {
                ensure!(!argument.contains('\0'), "Compile argument contains NUL");
            }
            crate::text(&arguments[0], "Compile executable")?;
        }
        if let Some(command) = &row.command {
            ensure!(
                !command.is_empty() && !command.contains(['\0', '\r', '\n']),
                "Invalid compile command"
            );
        }
        if let Some(output) = &row.output {
            crate::text(output, "Compile output")?;
        }
    }
    Ok(rows)
}
