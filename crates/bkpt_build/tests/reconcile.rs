// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::{
    BuildProject,
    imports::{ImportedConfiguration, Recipe},
    reconcile::{Choice, Preview, Status},
};
use serde_json::json;
use std::collections::BTreeMap;

fn recipe() -> Recipe {
    Recipe {
        source_root: ".".into(),
        kind: "eclipse".into(),
        name: "Board".into(),
        configurations: vec![ImportedConfiguration {
            id: "vendor.debug.123".into(),
            name: "Debug".into(),
            route: "eclipse-unresolved".into(),
            hidden: false,
            metadata: json!({}),
            issues: Vec::new(),
        }],
        inputs: BTreeMap::new(),
        metadata: json!({}),
        issues: Vec::new(),
    }
}

fn project(recipe: &Recipe) -> Result<BuildProject> {
    let mut project = bkpt_build::service::new_cmake_project("Test", "riscv")?;
    project.configurations = recipe.configurations()?;
    Ok(project)
}

#[test]
fn route_changes_keep_identity_and_legacy_ids_keep_machine_bindings() -> Result<()> {
    let source = recipe();
    let mut existing = project(&source)?;
    existing.configurations[0].id = "old-route-hashed-id".into();
    let original_id = source.configurations()?[0].id.clone();
    let mut changed = source;
    changed.configurations[0].route = "eclipse-external".into();
    assert_eq!(changed.configurations()?[0].id, original_id);
    let preview = Preview::new(&changed, &existing)?;
    assert_eq!(preview.rows.len(), 1);
    assert_eq!(preview.rows[0].status, Status::RouteChanged);
    let root = tempfile::tempdir()?;
    let next = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([("old-route-hashed-id".into(), Choice::MergeKeep)]),
    )?;
    assert_eq!(next.configurations[0].id, "old-route-hashed-id");
    assert_eq!(
        next.configurations[0].units[0].provider.settings["route"],
        "eclipse-external"
    );
    Ok(())
}

#[test]
fn three_way_merge_keeps_user_fields_and_exposes_real_conflicts() -> Result<()> {
    let source = recipe();
    let mut existing = project(&source)?;
    let id = existing.configurations[0].id.clone();
    existing.configurations[0].label = "My debug".into();
    existing.configurations[0].units[0]
        .provider
        .settings
        .insert("custom".into(), json!("keep"));
    existing.configurations[0].units[0]
        .extra
        .insert("privateChoice".into(), json!(3));
    existing.configurations[0]
        .extra
        .insert("keepMe".into(), json!(true));
    let mut source = source;
    source.configurations[0].name = "Renamed Debug".into();
    source.name = "Renamed board".into();
    let preview = Preview::new(&source, &existing)?;
    assert_eq!(preview.rows[0].conflicts, ["/label"]);
    let root = tempfile::tempdir()?;
    let kept = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([(id.clone(), Choice::MergeKeep)]),
    )?;
    assert_eq!(kept.configurations[0].label, "My debug");
    assert_eq!(kept.configurations[0].units[0].label, "Renamed board");
    assert_eq!(
        kept.configurations[0].units[0].provider.settings["custom"],
        "keep"
    );
    assert_eq!(kept.configurations[0].units[0].extra["privateChoice"], 3);
    assert_eq!(kept.configurations[0].extra["keepMe"], true);
    let replaced = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([(id, Choice::MergeSource)]),
    )?;
    assert_eq!(replaced.configurations[0].label, "Renamed Debug");
    assert_eq!(
        replaced.configurations[0].units[0].provider.settings["custom"],
        "keep"
    );
    assert_eq!(
        Preview::new(&source, &kept)?.rows[0].status,
        Status::Unchanged
    );
    Ok(())
}

#[test]
fn removed_and_hidden_records_are_explicit_and_never_deleted() -> Result<()> {
    let source = recipe();
    let existing = project(&source)?;
    let id = existing.configurations[0].id.clone();
    let mut changed = source;
    changed.configurations[0].hidden = true;
    changed.configurations.push(ImportedConfiguration {
        id: "release".into(),
        name: "Release".into(),
        route: "eclipse-external".into(),
        hidden: false,
        metadata: json!({}),
        issues: Vec::new(),
    });
    let preview = Preview::new(&changed, &existing)?;
    assert_eq!(
        preview
            .rows
            .iter()
            .filter(|row| row.status == Status::Removed)
            .count(),
        1
    );
    let root = tempfile::tempdir()?;
    assert_eq!(
        preview.apply(root.path(), &existing, &BTreeMap::new())?,
        existing
    );
    assert!(
        preview
            .apply(
                root.path(),
                &existing,
                &BTreeMap::from([(id.clone(), Choice::MergeKeep)])
            )
            .is_err()
    );
    let detached = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([(id, Choice::Detach)]),
    )?;
    assert_eq!(detached.configurations.len(), 1);
    assert!(
        !detached.configurations[0]
            .extra
            .contains_key("importOrigin")
    );
    Ok(())
}

#[test]
fn old_baselines_and_replaced_providers_require_an_explicit_conflict_choice() -> Result<()> {
    let source = recipe();
    let mut existing = project(&source)?;
    existing.configurations[0].extra["importOrigin"]
        .as_object_mut()
        .expect("origin")
        .remove("baseline");
    existing.configurations[0].units[0].provider.id = "external-build".into();
    existing.configurations[0].units[0].provider.settings = json!({"command":"my-builder"})
        .as_object()
        .expect("object")
        .clone();
    let preview = Preview::new(&source, &existing)?;
    assert_eq!(preview.rows[0].conflicts.len(), 1);
    let root = tempfile::tempdir()?;
    let choices = BTreeMap::from([(existing.configurations[0].id.clone(), Choice::MergeKeep)]);
    let kept = preview.apply(root.path(), &existing, &choices)?;
    assert_eq!(
        kept.configurations[0].units,
        existing.configurations[0].units
    );
    let mut changed = source;
    changed.configurations[0].route = "eclipse-managed".into();
    let preview = Preview::new(&changed, &kept)?;
    assert_eq!(preview.rows[0].conflicts, ["/unit/provider"]);
    let next = preview.apply(root.path(), &kept, &choices)?;
    assert_eq!(
        next.configurations[0].units[0].provider.id,
        "external-build"
    );
    assert!(
        !next.configurations[0].units[0]
            .provider
            .settings
            .contains_key("route")
    );
    Ok(())
}

#[test]
fn replacing_an_original_builder_keeps_its_source_root_with_its_provider() -> Result<()> {
    let mut source = recipe();
    source.source_root = "core".into();
    let mut existing = project(&source)?;
    existing.configurations[0].units[0].source_root = ".".into();
    existing.configurations[0].units[0].provider.id = "external-build".into();
    source.configurations[0].route = "eclipse-managed".into();
    let preview = Preview::new(&source, &existing)?;
    assert_eq!(preview.rows[0].conflicts, ["/unit"]);
    let root = tempfile::tempdir()?;
    let id = existing.configurations[0].id.clone();
    let restored = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([(id.clone(), Choice::MergeSource)]),
    )?;
    assert_eq!(restored.configurations[0].units[0].provider.id, "eclipse");
    assert_eq!(restored.configurations[0].units[0].source_root, "core");
    let kept = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([(id, Choice::MergeKeep)]),
    )?;
    assert_eq!(
        kept.configurations[0].units[0].provider.id,
        "external-build"
    );
    assert_eq!(kept.configurations[0].units[0].source_root, ".");
    Ok(())
}

#[test]
fn changed_inputs_or_draft_reject_stale_preview_and_unknown_choices() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(
        root.path().join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let source = bkpt_build::imports::inspect(root.path())?.recipes.remove(0);
    let existing = project(&source)?;
    let preview = Preview::new(&source, &existing)?;
    let mut edited = existing.clone();
    edited.label = "Edited".into();
    assert!(
        preview
            .apply(root.path(), &edited, &BTreeMap::new())
            .is_err()
    );
    assert!(
        preview
            .apply(
                root.path(),
                &existing,
                &BTreeMap::from([("unknown".into(), Choice::Keep)])
            )
            .is_err()
    );
    std::fs::write(root.path().join("CMakeUserPresets.json"), "{\"version\":6}")?;
    assert!(
        preview
            .apply(root.path(), &existing, &BTreeMap::new())
            .is_err()
    );
    Ok(())
}

#[test]
fn detached_source_can_return_and_unknown_origin_metadata_survives() -> Result<()> {
    let source = recipe();
    let mut existing = project(&source)?;
    let id = existing.configurations[0].id.clone();
    existing.configurations[0]
        .extra
        .get_mut("importOrigin")
        .expect("origin")["converterHints"] = json!({"retain":true});
    let unchanged = Preview::new(&source, &existing)?;
    assert_eq!(unchanged.rows[0].status, Status::Unchanged);
    let root = tempfile::tempdir()?;
    let merged = unchanged.apply(
        root.path(),
        &existing,
        &BTreeMap::from([(id.clone(), Choice::MergeKeep)]),
    )?;
    assert_eq!(
        merged.configurations[0].extra["importOrigin"]["converterHints"]["retain"],
        true
    );
    let mut hidden = source.clone();
    hidden.configurations[0].hidden = true;
    let preview = Preview::new(&hidden, &merged)?;
    assert_eq!(preview.rows[0].status, Status::Removed);
    let detached = preview.apply(
        root.path(),
        &merged,
        &BTreeMap::from([(id.clone(), Choice::Detach)]),
    )?;
    let restored = Preview::new(&source, &detached)?;
    assert_eq!(restored.rows[0].status, Status::Added);
    assert_ne!(restored.rows[0].id, id);
    let reimported = restored.apply(
        root.path(),
        &detached,
        &BTreeMap::from([(restored.rows[0].id.clone(), Choice::MergeKeep)]),
    )?;
    assert_eq!(reimported.configurations.len(), 2);
    assert_eq!(reimported.configurations[0], detached.configurations[0]);
    Ok(())
}

#[test]
fn namespaces_clones_missing_units_and_metadata_only_updates_are_distinct() -> Result<()> {
    let mut source = recipe();
    source.kind = "cmake".into();
    source.configurations[0].id = "Debug".into();
    source.configurations[0].route = "cmake-configure-preset".into();
    source.configurations[0].metadata = json!({"name":"Debug"});
    let mut build = source.configurations[0].clone();
    build.route = "cmake-build-preset".into();
    build.metadata = json!({"configurePreset":"Debug"});
    source.configurations.push(build);
    let mut existing = project(&source)?;
    assert_ne!(existing.configurations[0].id, existing.configurations[1].id);
    let mut copy = existing.configurations[0].clone();
    copy.id = "my-copy".into();
    copy.label = "My Copy".into();
    existing.configurations.push(copy);
    source.inputs.insert("new-file".into(), "absent".into());
    let preview = Preview::new(&source, &existing)?;
    assert_eq!(preview.rows.len(), 3);
    assert!(
        preview
            .rows
            .iter()
            .all(|row| row.status == Status::InputsChanged)
    );
    let root = tempfile::tempdir()?;
    let updated = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([("my-copy".into(), Choice::MergeKeep)]),
    )?;
    assert_eq!(updated.configurations[2].label, "My Copy");
    existing.configurations[0].units[0].id = "renamed".into();
    source.name = "Renamed source".into();
    let preview = Preview::new(&source, &existing)?;
    assert!(preview.rows[0].conflicts.contains(&"/unit".into()));
    assert!(
        preview
            .apply(
                root.path(),
                &existing,
                &BTreeMap::from([(existing.configurations[0].id.clone(), Choice::MergeSource)])
            )
            .is_err()
    );
    let kept = preview.apply(
        root.path(),
        &existing,
        &BTreeMap::from([(existing.configurations[0].id.clone(), Choice::MergeKeep)]),
    )?;
    assert_eq!(kept.configurations[0].units.len(), 1);
    assert_eq!(kept.configurations[0].units[0].id, "renamed");
    Ok(())
}

#[test]
fn make_to_eclipse_reclassification_invalidates_old_inventory() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(
        root.path().join("Makefile"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nall:\n",
    )?;
    let source = bkpt_build::imports::inspect(root.path())?.recipes.remove(0);
    source.verify_unchanged(root.path())?;
    std::fs::write(root.path().join(".cproject"), "<cproject/>")?;
    assert!(source.verify_unchanged(root.path()).is_err());
    Ok(())
}
