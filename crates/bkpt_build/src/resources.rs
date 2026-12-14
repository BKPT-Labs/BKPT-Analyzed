// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Membership {
    Compiled,
    Excluded,
    Listed,
    Partial,
    Unknown,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sources {
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub folders: Vec<String>,
    /// Most-specific path wins; a child include can override a folder exclusion.
    #[serde(default)]
    pub rules: BTreeMap<String, bool>,
    #[serde(default)]
    pub file_options: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct Resource {
    pub path: PathBuf,
    pub membership: Membership,
    pub rule: Option<String>,
    pub language: Option<&'static str>,
    pub options: Vec<String>,
    pub is_directory: bool,
}

#[derive(Default, Debug)]
pub struct Inspection {
    pub resources: BTreeMap<String, Resource>,
    pub warnings: Vec<String>,
    pub stale_rules: Vec<String>,
    pub missing_files: Vec<String>,
    pub missing_folders: Vec<String>,
    pub stale_options: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Scan {
    listings: BTreeMap<PathBuf, Arc<Vec<(PathBuf, fs::FileType)>>>,
    entries: usize,
    path_bytes: usize,
}

impl Scan {
    fn list(&mut self, folder: &Path) -> Result<Arc<Vec<(PathBuf, fs::FileType)>>> {
        if let Some(entries) = self.listings.get(folder) {
            return Ok(entries.clone());
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(folder)
            .with_context(|| format!("Cannot list source folder {}", folder.display()))?
        {
            let entry = entry?;
            self.entries += 1;
            self.path_bytes += entry.path().to_string_lossy().len();
            ensure!(
                self.entries <= 100_000 && self.path_bytes <= 16 * 1024 * 1024,
                "Source inventory exceeds its entry/path budget; narrow source folders or exclude a subtree"
            );
            entries.push((entry.path(), entry.file_type()?));
        }
        let entries = Arc::new(entries);
        self.listings.insert(folder.to_owned(), entries.clone());
        Ok(entries)
    }
}

impl Sources {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.files.len() <= 32768
                && self.folders.len() <= 256
                && self.rules.len() <= 4096
                && self.file_options.len() <= 32768,
            "Source selection exceeds its size limit"
        );
        let mut selected = BTreeSet::new();
        for path in self.files.iter().chain(&self.folders) {
            ensure!(
                selected.insert(normalize(path)?),
                "Duplicate source selection {path}"
            );
        }
        for path in self.rules.keys().chain(self.file_options.keys()) {
            normalize(path)?;
        }
        for options in self.file_options.values() {
            ensure!(options.len() <= 256, "Too many per-file compiler options");
            for option in options {
                crate::text(option, "Compiler option")?;
            }
        }
        Ok(())
    }

    pub fn expand(
        &self,
        root: &Path,
        output_folders: &[PathBuf],
    ) -> Result<BTreeMap<String, Resource>> {
        self.expand_with_budget(root, output_folders, &mut Scan::default())
    }

    pub fn inspect(&self, root: &Path, output_folders: &[PathBuf]) -> Result<Inspection> {
        self.scan(root, output_folders, &mut Scan::default(), true)
    }

    pub(crate) fn expand_with_budget(
        &self,
        root: &Path,
        output_folders: &[PathBuf],
        scan: &mut Scan,
    ) -> Result<BTreeMap<String, Resource>> {
        Ok(self.scan(root, output_folders, scan, false)?.resources)
    }

    pub fn set_rule(&mut self, path: &str, included: bool) -> Result<()> {
        let path = normalize(path)?;
        self.rules
            .retain(|key, _| normalize(key).as_ref().is_ok_and(|key| key != &path));
        let rules = self
            .rules
            .iter()
            .map(|(key, value)| Ok((normalize(key)?, *value)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        if selected_by(&rules, &path).0 != included {
            self.rules.insert(path, included);
        }
        Ok(())
    }

    fn scan(
        &self,
        root: &Path,
        output_folders: &[PathBuf],
        scan: &mut Scan,
        preview: bool,
    ) -> Result<Inspection> {
        self.validate()?;
        let root = root.canonicalize()?;
        let outputs = output_folders
            .iter()
            .map(|path| crate::cmake_driver::canonical_future(path))
            .collect::<Result<Vec<_>>>()?;
        let rules = self
            .rules
            .iter()
            .map(|(path, included)| Ok((normalize(path)?, *included)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        ensure!(
            rules.len() == self.rules.len(),
            "Duplicate normalized source rules"
        );
        let mut include_ancestors = BTreeSet::new();
        for (rule, include) in &rules {
            if *include {
                include_ancestors.insert(".".to_owned());
                let mut path = rule.as_str();
                while let Some((parent, _)) = path.rsplit_once('/') {
                    include_ancestors.insert(parent.to_owned());
                    path = parent;
                }
            }
        }
        let option_names = self
            .file_options
            .keys()
            .map(|path| Ok((normalize(path)?, path)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let options = self
            .file_options
            .iter()
            .map(|(path, options)| Ok((normalize(path)?, options)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        ensure!(
            options.len() == self.file_options.len(),
            "Duplicate normalized per-file settings"
        );
        let mut report = Inspection::default();
        let mut files = BTreeMap::<PathBuf, (bool, bool)>::new();
        for file in &self.files {
            if preview && !root.join(file).exists() {
                report
                    .warnings
                    .push(format!("Selected file is missing: {file}"));
                report.missing_files.push(file.clone());
                continue;
            }
            let path = checked_path(&root, file)?;
            ensure!(
                path.is_file(),
                "Source file is unavailable: {}",
                path.display()
            );
            ensure!(
                !outputs.iter().any(|output| path.starts_with(output)),
                "Build output cannot be a source input: {}",
                path.display()
            );
            files.insert(path, (false, false));
        }
        let mut pending = Vec::new();
        for folder in &self.folders {
            if preview && !root.join(folder).exists() {
                report
                    .warnings
                    .push(format!("Selected folder is missing: {folder}"));
                report.missing_folders.push(folder.clone());
                continue;
            }
            let folder = checked_path(&root, folder)?;
            ensure!(
                folder.is_dir(),
                "Source folder is unavailable: {}",
                folder.display()
            );
            pending.push((folder, 0));
        }
        let mut visited = BTreeSet::new();
        let mut collapsed = BTreeSet::new();
        while let Some((folder, depth)) = pending.pop() {
            if outputs.iter().any(|output| folder.starts_with(output))
                || !visited.insert(folder.clone())
            {
                continue;
            }
            let relative = relative(&root, &folder)?;
            if !selected_by(&rules, &relative).0 && !include_ancestors.contains(&relative) {
                collapsed.insert(relative);
                files.insert(folder, (true, false));
                continue;
            }
            if folder.join("CMakeCache.txt").is_file()
                || crate::cmake_driver::is_owned_output_directory(&folder)
            {
                ensure!(
                    depth != 0,
                    "Selected source folder is a CMake build tree: {}; select source subfolders or remove the in-source cache separately",
                    folder.display()
                );
                continue;
            }
            ensure!(
                depth <= 32,
                "Source tree exceeds 32 folder levels; narrow the selection or exclude a subtree"
            );
            for (path, kind) in scan.list(&folder)?.iter() {
                if [".git", ".bkpt", ".va", "CMakeFiles"]
                    .iter()
                    .any(|name| path.file_name().is_some_and(|value| value == *name))
                {
                    continue;
                }
                if kind.is_symlink() {
                    let name = relative_path(&root, path)?;
                    let excluded = !selected_by(&rules, &name).0;
                    ensure!(
                        excluded || preview,
                        "Linked resource {name} requires an explicit local binding or exclusion"
                    );
                    if !excluded {
                        report.warnings.push(format!(
                            "Linked resource requires a local binding or exclusion: {name}"
                        ));
                    }
                    files.insert(path.clone(), (false, !excluded));
                } else if kind.is_dir() {
                    pending.push((path.clone(), depth + 1));
                } else if kind.is_file() {
                    files.insert(path.clone(), (false, false));
                }
                ensure!(
                    files.len() <= 32768,
                    "Source inventory exceeds 32768 resources; narrow source folders or exclude a subtree"
                );
            }
        }
        let mut bytes = 0;
        for (path, (is_directory, unknown)) in files {
            let relative = relative(&root, &path)?;
            bytes += path.to_string_lossy().len() + relative.len();
            ensure!(
                bytes <= 8 * 1024 * 1024,
                "Resource path inventory exceeds 8 MiB; narrow the selection"
            );
            let language = if is_directory || unknown {
                None
            } else {
                language(&path)
            };
            let (included, rule) = selected_by(&rules, &relative);
            let membership = if !included {
                Membership::Excluded
            } else if unknown {
                Membership::Unknown
            } else if language.is_some() {
                Membership::Compiled
            } else {
                Membership::Listed
            };
            report.resources.insert(
                relative.clone(),
                Resource {
                    path,
                    membership,
                    rule,
                    language,
                    is_directory,
                    options: options
                        .get(&relative)
                        .map(|options| (*options).clone())
                        .unwrap_or_default(),
                },
            );
        }
        for file in options.keys() {
            if !report.resources.contains_key(file) && !has_ancestor(&collapsed, file) {
                let message =
                    format!("Per-file options refer to a source outside this selection: {file}");
                ensure!(preview, "{message}");
                report.warnings.push(message);
                report.stale_options.push(option_names[file].clone());
            }
        }
        for (original, _) in &self.rules {
            let rule = normalize(original)?;
            let matched = rule == "."
                || report.resources.contains_key(&rule)
                || report
                    .resources
                    .range(format!("{rule}/")..)
                    .next()
                    .is_some_and(|(path, _)| descendant(path, &rule))
                || has_ancestor(&collapsed, &rule);
            if !matched {
                let message = format!(
                    "Source rule matches no resources (check path spelling and case): {original}"
                );
                ensure!(preview, "{message}");
                report.warnings.push(message);
                report.stale_rules.push(original.clone());
            }
        }
        Ok(report)
    }
}

pub fn folder_membership<'a>(values: impl Iterator<Item = &'a Membership>) -> Membership {
    let mut result = None;
    for value in values {
        if *value == Membership::Unknown {
            return Membership::Unknown;
        }
        if result.is_some_and(|previous| previous != *value) {
            result = Some(Membership::Partial);
        } else if result.is_none() {
            result = Some(*value);
        }
    }
    result.unwrap_or(Membership::Unknown)
}

fn selected_by(rules: &BTreeMap<String, bool>, path: &str) -> (bool, Option<String>) {
    let mut candidate = path;
    loop {
        if let Some(included) = rules.get(candidate) {
            return (*included, Some(candidate.to_owned()));
        }
        if let Some((parent, _)) = candidate.rsplit_once('/') {
            candidate = parent;
        } else {
            break;
        }
    }
    rules
        .get(".")
        .map(|included| (*included, Some(".".into())))
        .unwrap_or((true, None))
}

fn checked_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = root.join(normalize(relative)?);
    let canonical = path
        .canonicalize()
        .with_context(|| format!("Source input is unavailable: {}", path.display()))?;
    ensure!(
        canonical.starts_with(root),
        "External source {} requires an explicit machine-local binding",
        path.display()
    );
    Ok(canonical)
}

fn normalize(path: &str) -> Result<String> {
    crate::portable_path(path)?;
    let parts: Vec<_> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    Ok(if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    })
}

fn descendant(path: &str, folder: &str) -> bool {
    folder == "."
        || path
            .strip_prefix(folder)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn has_ancestor(folders: &BTreeSet<String>, path: &str) -> bool {
    let mut path = path;
    while let Some((parent, _)) = path.rsplit_once('/') {
        if folders.contains(parent) {
            return true;
        }
        path = parent;
    }
    folders.contains(".")
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    let relative = relative_path(root, path)?;
    Ok(if relative.is_empty() {
        ".".into()
    } else {
        relative
    })
}

fn relative_path(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/"))
}

fn language(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()? {
        "c" => Some("C"),
        "cc" | "cpp" | "cxx" | "C" | "CC" | "CPP" | "CXX" | "c++" => Some("CXX"),
        "s" | "S" | "asm" | "ASM" => Some("ASM"),
        _ => None,
    }
}
