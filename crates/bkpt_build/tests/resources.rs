// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::resources::{Membership, Sources, folder_membership};
use std::{collections::BTreeMap, fs};

#[test]
fn foreign_os_and_retired_owned_builds_never_become_source_inputs() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    for (name, marker) in [
        ("linux", ".bkpt-external.json"),
        ("old", ".bkpt-build.json"),
        ("recipe", ".bkpt-recipe.json"),
    ] {
        let output = root.path().join("bkpt-build").join(name);
        fs::create_dir_all(output.join("tree"))?;
        fs::write(output.join(marker), "{}")?;
        fs::write(
            output.join("tree/duplicate.c"),
            "// SPDX-License-Identifier: GPL-3.0-or-later\n",
        )?;
        fs::write(
            output.join("tree/CMakeLists.txt"),
            "# SPDX-License-Identifier: GPL-3.0-or-later\nproject(copy)\n",
        )?;
    }
    let sources = Sources {
        folders: vec![".".into()],
        ..Default::default()
    };
    let resources = sources.expand(root.path(), &[])?;
    assert_eq!(
        resources.keys().map(String::as_str).collect::<Vec<_>>(),
        ["main.c"]
    );
    let manifest = bkpt_build::stage::Manifest::read(
        root.path(),
        &[],
        Default::default(),
        &std::sync::atomic::AtomicBool::new(false),
    )?;
    assert!(
        !manifest
            .entries()
            .keys()
            .any(|name| name.ends_with("duplicate.c"))
    );
    assert!(
        bkpt_build::imports::inspect(root.path())?
            .recipes
            .is_empty()
    );
    Ok(())
}

#[test]
fn folder_exclusions_keep_resources_visible_and_allow_specific_inclusions() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::create_dir(root.path().join("board"))?;
    fs::create_dir(root.path().join("build"))?;
    for name in [
        "main.c",
        "board/selected.c",
        "board/other.c",
        "board/api.h",
        "build/generated.c",
    ] {
        fs::write(
            root.path().join(name),
            "// SPDX-License-Identifier: GPL-3.0-or-later\n",
        )?;
    }
    let sources = Sources {
        folders: vec![".".into()],
        rules: BTreeMap::from([("board".into(), false), ("board/selected.c".into(), true)]),
        file_options: BTreeMap::from([("board/selected.c".into(), vec!["-O0".into()])]),
        ..Default::default()
    };
    let resources = sources.expand(root.path(), &[root.path().join("build")])?;
    assert_eq!(resources.len(), 4);
    assert_eq!(resources["main.c"].membership, Membership::Compiled);
    assert_eq!(resources["board/other.c"].membership, Membership::Excluded);
    assert_eq!(
        resources["board/selected.c"].membership,
        Membership::Compiled
    );
    assert_eq!(resources["board/selected.c"].options, ["-O0"]);
    assert_eq!(resources["board/api.h"].rule.as_deref(), Some("board"));
    assert_eq!(
        folder_membership(resources.values().map(|resource| &resource.membership)),
        Membership::Partial
    );
    assert!(root.path().join("board/other.c").exists());
    let mut included = sources;
    included.rules.clear();
    assert_eq!(
        included.expand(root.path(), &[root.path().join("build")])?["board/api.h"].membership,
        Membership::Listed
    );
    Ok(())
}

#[test]
fn mismatched_rules_paths_and_output_inputs_are_explicit_errors() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let mut sources = Sources {
        files: vec!["main.c".into()],
        ..Default::default()
    };
    assert!(
        sources
            .expand(root.path(), &[root.path().to_owned()])
            .is_err()
    );
    sources.rules.insert("../outside".into(), false);
    assert!(sources.expand(root.path(), &[]).is_err());
    sources.rules = BTreeMap::from([("./main.c".into(), true), ("main.c".into(), false)]);
    assert!(sources.expand(root.path(), &[]).is_err());
    sources.rules.clear();
    sources.rules.insert("Main.c".into(), false);
    assert!(sources.expand(root.path(), &[]).is_err());
    sources.rules.clear();
    sources
        .file_options
        .insert("missing.c".into(), vec!["-O0".into()]);
    assert!(sources.expand(root.path(), &[]).is_err());
    Ok(())
}

#[test]
fn excluded_subtree_is_not_walked_and_stale_selections_are_recoverable() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let mut deep = root.path().join("sdk");
    for _ in 0..40 {
        deep = deep.join("d");
    }
    fs::create_dir_all(&deep)?;
    fs::write(
        deep.join("foreign.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let mut sources = Sources {
        folders: vec![".".into()],
        ..Default::default()
    };
    assert!(sources.expand(root.path(), &[]).is_err());
    sources.set_rule("sdk", false)?;
    let inventory = sources.expand(root.path(), &[])?;
    assert_eq!(inventory.len(), 2);
    assert!(inventory["sdk"].is_directory);
    assert_eq!(inventory["sdk"].membership, Membership::Excluded);
    sources.set_rule("main.c", false)?;
    sources.set_rule("main.c", true)?;
    assert!(!sources.rules.contains_key("main.c"));
    sources.rules.insert("removed.c".into(), false);
    sources.files.push("missing.c".into());
    let inspected = sources.inspect(root.path(), &[])?;
    assert_eq!(inspected.stale_rules, ["removed.c"]);
    assert_eq!(inspected.missing_files, ["missing.c"]);
    assert_eq!(
        inspected.resources["main.c"].membership,
        Membership::Compiled
    );
    assert!(sources.expand(root.path(), &[]).is_err());
    fs::write(
        root.path().join("CMakeCache.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    assert!(
        sources
            .inspect(root.path(), &[])
            .expect_err("in-source cache")
            .to_string()
            .contains("CMake build tree")
    );
    Ok(())
}
