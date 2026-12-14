// SPDX-License-Identifier: GPL-3.0-or-later

use super::{normalized_path, path_is_within};
use std::path::{Path, PathBuf};

pub(super) fn settings_event(folder: &Path, event: &fs::PathEvent) -> bool {
    if event.kind == Some(fs::PathEventKind::Rescan) || event.path == folder {
        return true;
    }
    let Ok(relative) = event.path.strip_prefix(folder) else { return false };
    relative == Path::new(bkpt_build::settings::FILE_NAME)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Output,
    Source,
    Recipe,
}

pub(super) fn output_tree(
    path: &Path,
    directory: bool,
    mut has_marker: impl FnMut(&Path) -> bool,
) -> Option<PathBuf> {
    // Markers can be absent from the new snapshot during a clean/reconfigure.
    for ancestor in path.ancestors() {
        if ancestor.file_name().is_some_and(|name| {
            name == "CMakeFiles" || name == "CMakeCache.txt" || name == ".bkpt-build.json"
        }) {
            return ancestor.parent().filter(|parent| !parent.as_os_str().is_empty()).map(Path::to_owned);
        }
    }
    let directory = if directory { path } else { path.parent()? };
    directory.ancestors().take_while(|path| !path.as_os_str().is_empty())
        .find(|path| has_marker(path)).map(Path::to_owned)
}

pub(super) fn classify(
    root: &Path,
    path: &Path,
    directory: bool,
    outputs: &[PathBuf],
    generated: &[PathBuf],
) -> Change {
    let absolute = root.join(path);
    if [".bkpt", ".va", ".git"].iter().any(|folder| path.starts_with(folder))
        || generated.iter().any(|input| normalized_path(input) == normalized_path(path))
        || outputs.iter().any(|output| path_is_within(&absolute, output)
            || (directory && path_is_within(output, &absolute)))
    {
        return Change::Output;
    }
    if !directory && (path.extension().is_some_and(|extension| extension == "cmake")
        || path.file_name().is_some_and(|name| {
            ["CMakeLists.txt", "CMakePresets.json", "CMakeUserPresets.json"]
                .iter().any(|expected| name == *expected)
        }))
    {
        Change::Recipe
    } else {
        Change::Source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_watcher_accepts_atomic_replacements_and_ignores_lock_files() {
        let folder = Path::new("firmware/.bkpt");
        let event = |name| fs::PathEvent {
            path: folder.join(name),
            kind: Some(fs::PathEventKind::Created),
        };
        assert!(settings_event(folder, &event("bkpt.json")));
        assert!(!settings_event(folder, &event("settings.json")));
        assert!(!settings_event(folder, &event("settings.local.win.json")));
        assert!(!settings_event(folder, &event("settings.lock")));
        assert!(!settings_event(folder, &event("bkpt.json.tmp")));
        assert!(!settings_event(folder, &event("old/bkpt.json")));
    }

    #[test]
    fn external_build_trees_are_outputs_without_ignoring_source_folders_named_build() {
        let root = Path::new("project");
        let generated = Path::new("build/default/cmake_install.cmake");
        let output = output_tree(generated, false, |path| path == Path::new("build/default"));
        assert_eq!(output, Some(PathBuf::from("build/default")));
        let outputs = [root.join(output.expect("recognized CMake tree"))];
        assert_eq!(classify(root, generated, false, &outputs, &[]), Change::Output);
        assert_eq!(classify(root, Path::new("build"), true, &outputs, &[]), Change::Output);
        assert_eq!(classify(root, Path::new("build/helpers.cmake"), false, &outputs, &[]), Change::Recipe);
        assert_eq!(classify(root, Path::new("Core/Src/main.c"), false, &outputs, &[]), Change::Source);
        assert_eq!(classify(root, Path::new("cmake/toolchain.cmake"), false, &outputs, &[]), Change::Recipe);
    }

    #[test]
    fn cleaning_a_build_tree_and_mixed_source_batches_do_not_invalidate_tools() {
        let root = Path::new("project");
        let output = output_tree(Path::new("out/fast/CMakeFiles/4.0/CMakeSystem.cmake"), false, |_| false);
        assert_eq!(output, Some(PathBuf::from("out/fast")));
        assert_eq!(output_tree(Path::new("out/fast/CMakeCache.txt"), false, |_| false), output);
        let outputs = [root.join(output.expect("removed output marker"))];
        let changes = ["Core/Src/main.c", "out/fast/CMakeFiles/4.0/CMakeSystem.cmake"]
            .map(|path| classify(root, Path::new(path), false, &outputs, &[]));
        assert!(changes.contains(&Change::Source));
        assert!(!changes.contains(&Change::Recipe));
        assert_eq!(output_tree(Path::new("CMakeCache.txt"), false, |_| true), None);
        assert_eq!(classify(root, Path::new("CMakeLists.txt"), false, &[], &[]), Change::Recipe);
    }
}
