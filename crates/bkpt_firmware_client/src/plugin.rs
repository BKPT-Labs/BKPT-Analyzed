// SPDX-License-Identifier: GPL-3.0-or-later

//! Installs the bundle's Claude Code skills and agents into a project, for
//! engineers who use Claude Code with their own subscription instead of the
//! native agent. Claude Code then owns the model loop and permissions; the
//! skill only tells it how to use `bkpt-fw`.
//!
//! The bundle ships these as a Claude Code plugin. A project's `.claude`
//! folder holds the same files without the plugin's namespace, so the one
//! change made on the way in is removing that prefix from skill references.

use anyhow::{Context as _, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// What an installation did, as paths relative to the project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Installed {
    pub written: Vec<PathBuf>,
    /// Files already present with different content. They are the engineer's
    /// and are left alone.
    pub kept: Vec<PathBuf>,
}

fn read(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path).with_context(|| format!("Open {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_FILE_BYTES,
        "Not a plain text file: {}",
        path.display()
    );
    fs::read_to_string(path).with_context(|| format!("Read {}", path.display()))
}

/// Every file below `directory`, relative to it, in a stable order.
fn files_below(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let current = directory.join(&relative);
        if !current.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let child = relative.join(entry.file_name());
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.is_dir() {
                pending.push(child);
            } else if metadata.is_file() {
                found.push(child);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Removes the plugin namespace from the leading settings block of an agent
/// or skill file, where other skills are referred to by name.
fn without_namespace(text: &str, namespace: &str) -> String {
    let prefix = format!("{namespace}:");
    let mut inside = false;
    let mut ended = false;
    let mut result = String::with_capacity(text.len());
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let marker = line.trim_end() == "---";
        if index == 0 && marker {
            inside = true;
        } else if inside && marker {
            inside = false;
            ended = true;
        }
        if inside && !ended {
            result.push_str(&line.replace(&prefix, ""));
        } else {
            result.push_str(line);
        }
    }
    result
}

/// Copies the plugin's skills and agents into `project_root/.claude`. A file
/// that already exists with other content is never overwritten.
pub fn install_into_project(plugin_directory: &Path, project_root: &Path) -> Result<Installed> {
    let manifest: Value = serde_json::from_str(&read(
        &plugin_directory.join(".claude-plugin").join("plugin.json"),
    )?)
    .context("Read the plugin description")?;
    let namespace = manifest["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .context("The plugin has no name")?;
    ensure!(project_root.is_dir(), "Open a project folder first");
    ensure!(
        !files_below(&plugin_directory.join("skills"))?.is_empty(),
        "The plugin contains no skills"
    );
    let mut installed = Installed::default();
    for kind in ["skills", "agents"] {
        for relative in files_below(&plugin_directory.join(kind))? {
            let text = without_namespace(&read(&plugin_directory.join(kind).join(&relative))?, namespace);
            let target = Path::new(".claude").join(kind).join(&relative);
            let destination = project_root.join(&target);
            match fs::read_to_string(&destination) {
                Ok(existing) if existing == text => {}
                Ok(_) => installed.kept.push(target),
                Err(_) => {
                    ensure!(
                        fs::symlink_metadata(&destination).is_err(),
                        "Cannot replace {}",
                        destination.display()
                    );
                    let parent = destination.parent().context("Destination folder")?;
                    fs::create_dir_all(parent)
                        .with_context(|| format!("Create {}", parent.display()))?;
                    fs::write(&destination, text)
                        .with_context(|| format!("Write {}", destination.display()))?;
                    installed.written.push(target);
                }
            }
        }
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(directory: &Path) {
        for (path, text) in [
            (".claude-plugin/plugin.json", r#"{"name":"vendor"}"#),
            ("skills/tools/SKILL.md", "---\nname: tools\n---\nRun vendor: tool.\n"),
            (
                "agents/builder.md",
                "---\nname: builder\nskills:\n  - vendor:tools\n---\nUse vendor:tools as written.\n",
            ),
        ] {
            let path = directory.join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            fs::write(path, text).expect("file");
        }
    }

    #[test]
    fn skills_and_agents_land_in_the_project_without_the_plugin_prefix() {
        let (bundle, project) = (tempfile::tempdir().expect("bundle"), tempfile::tempdir().expect("project"));
        plugin(bundle.path());
        let installed = install_into_project(bundle.path(), project.path()).expect("install");
        assert_eq!(installed.written.len(), 2);
        assert!(installed.kept.is_empty());
        let agent = fs::read_to_string(project.path().join(".claude/agents/builder.md")).expect("agent");
        // The reference in the settings block loses its prefix; prose is untouched.
        assert!(agent.contains("  - tools\n"));
        assert!(agent.contains("Use vendor:tools as written."));
        let skill = fs::read_to_string(project.path().join(".claude/skills/tools/SKILL.md")).expect("skill");
        assert!(skill.contains("Run vendor: tool."));

        // Installing again changes nothing; an edited file is kept.
        assert_eq!(
            install_into_project(bundle.path(), project.path()).expect("again"),
            Installed::default()
        );
        fs::write(project.path().join(".claude/agents/builder.md"), "mine").expect("edit");
        let third = install_into_project(bundle.path(), project.path()).expect("third");
        assert_eq!(third.kept, vec![Path::new(".claude").join("agents").join("builder.md")]);
        assert_eq!(
            fs::read_to_string(project.path().join(".claude/agents/builder.md")).expect("kept"),
            "mine"
        );
    }

    #[test]
    fn a_folder_that_is_not_a_plugin_is_refused() {
        let (bundle, project) = (tempfile::tempdir().expect("bundle"), tempfile::tempdir().expect("project"));
        assert!(install_into_project(bundle.path(), project.path()).is_err());
        fs::create_dir_all(bundle.path().join(".claude-plugin")).expect("folder");
        fs::write(bundle.path().join(".claude-plugin/plugin.json"), r#"{"name":"vendor"}"#).expect("manifest");
        assert!(install_into_project(bundle.path(), project.path()).is_err());
    }
}
