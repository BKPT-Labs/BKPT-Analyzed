// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::imports::inspect;
use std::fs;

#[test]
fn regeneration_detects_added_presets_and_skips_eclipse_outputs() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let inventory = inspect(root.path())?;
    inventory.recipes[0].verify_unchanged(root.path())?;
    fs::write(
        root.path().join("CMakeUserPresets.json"),
        r#"{"version":6}"#,
    )?;
    assert!(inventory.recipes[0].verify_unchanged(root.path()).is_err());
    fs::write(
        root.path().join(".project"),
        "<projectDescription><name>Fixture</name></projectDescription>",
    )?;
    fs::write(
        root.path().join(".cproject"),
        "<cproject><cconfiguration id='debug'><storageModule moduleId='org.eclipse.cdt.core.settings' name='Debug &amp; test'/><builder managedBuildOn='true'/></cconfiguration><cconfiguration id='release'><storageModule moduleId='org.eclipse.cdt.core.settings' name='Release'/><builder managedBuildOn='true'/></cconfiguration></cproject>",
    )?;
    fs::create_dir(root.path().join("Debug"))?;
    fs::write(
        root.path().join("Debug/makefile"),
        "# Automatically-generated file. Do not edit!\n",
    )?;
    fs::create_dir(root.path().join("custom"))?;
    fs::write(root.path().join("custom/Makefile"), "all:\n")?;
    let next = inspect(root.path())?;
    assert!(
        !next
            .recipes
            .iter()
            .any(|recipe| recipe.source_root == "Debug")
    );
    assert!(
        next.recipes
            .iter()
            .any(|recipe| recipe.source_root == "custom")
    );
    let eclipse = next
        .recipes
        .iter()
        .find(|recipe| recipe.kind == "eclipse")
        .expect("CDT");
    assert_eq!(eclipse.configurations.len(), 2);
    assert_eq!(eclipse.configurations[0].name, "Debug & test");
    fs::write(
        root.path().join(".cproject"),
        "<cproject><cconfiguration id='same'><storageModule moduleId='org.eclipse.cdt.core.settings' name='A'/></cconfiguration><cconfiguration id='same'><storageModule moduleId='org.eclipse.cdt.core.settings' name='B'/></cconfiguration></cproject>",
    )?;
    assert!(
        inspect(root.path())?
            .issues
            .iter()
            .any(|issue| issue.contains("Duplicate CDT"))
    );
    Ok(())
}

#[test]
fn imported_configuration_ids_survive_order_changes_and_preserve_build_preset_identity()
-> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let presets = serde_json::json!({"version":6,"configurePresets":[{"name":"Debug"},{"name":"Release"}],"buildPresets":[{"name":"base","hidden":true,"configurePreset":"Release"},{"name":"Factory images","inherits":"base","targets":["cm4","cm7"]}]});
    fs::write(
        root.path().join("CMakePresets.json"),
        serde_json::to_vec(&presets)?,
    )?;
    let recipe = inspect(root.path())?.recipes.remove(0);
    let configurations = recipe.configurations()?;
    assert_eq!(configurations.len(), 3);
    let factory = configurations
        .iter()
        .find(|configuration| configuration.label == "Build · Factory images")
        .expect("factory");
    assert_eq!(
        factory.units[0].provider.settings["buildPreset"],
        "Factory images"
    );
    assert_eq!(
        factory.units[0].provider.settings["configurePreset"],
        "Release"
    );
    assert_eq!(factory.units[0].provider.schema_version, 2);
    let mut reordered = recipe.clone();
    reordered.configurations.reverse();
    let second = reordered.configurations()?;
    assert!(second.iter().any(|configuration| configuration == factory));
    let mut cyclic = recipe;
    cyclic
        .configurations
        .iter_mut()
        .find(|configuration| configuration.id == "base")
        .expect("base")
        .metadata = serde_json::json!({"inherits":"Factory images"});
    let unresolved = cyclic.configurations()?;
    assert_eq!(unresolved.len(), 3);
    let unresolved = unresolved
        .iter()
        .find(|configuration| configuration.label == "Build · Factory images")
        .expect("unresolved preset retained");
    assert!(unresolved.units[0].provider.settings["configurePreset"].is_null());
    Ok(())
}

#[test]
fn imports_real_configuration_records_and_preserves_unknown_vendor_options_without_writing()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let project = r#"<?xml version="1.0"?><projectDescription><name>USB &amp; UART</name><linkedResources><link><name>bsp</name><type>2</type><locationURI>PARENT-1-PROJECT_LOC/bsp</locationURI></link></linkedResources></projectDescription>"#;
    let cproject = r#"<?xml version="1.0"?><cproject><storageModule moduleId="org.eclipse.cdt.core.settings"><cconfiguration id="vendor.actual"><storageModule moduleId="org.eclipse.cdt.core.settings" name="obj"/><storageModule moduleId="cdtBuildSystem"><configuration name="obj" parent="vendor.template.Release"><folderInfo resourcePath=""><toolChain superClass="vendor.riscv"><builder managedBuildOn="false" command="${vendor_make}"/><tool><option superClass="vendor.flag" value="KEEP_ME"/></tool></toolChain></folderInfo><sourceEntries><entry excluding="simulation|other_board" kind="sourcePath" name=""/></sourceEntries></configuration></storageModule></cconfiguration></storageModule><storageModule moduleId="scanner"><configuration name="Debug"/><configuration name="Release"/></storageModule></cproject>"#;
    fs::write(root.path().join(".project"), project)?;
    fs::write(root.path().join(".cproject"), cproject)?;
    fs::write(
        root.path().join("board.ioc"),
        "# User generator settings\nMcu.Name=test\n",
    )?;
    let inventory = inspect(root.path())?;
    assert_eq!(inventory.recipes.len(), 1);
    let recipe = &inventory.recipes[0];
    assert_eq!(recipe.name, "USB & UART");
    assert_eq!(recipe.configurations.len(), 1);
    let configuration = &recipe.configurations[0];
    assert_eq!(configuration.name, "obj");
    assert_eq!(configuration.route, "eclipse-external");
    let preserved = serde_json::to_string(&configuration.metadata)?;
    assert!(preserved.contains("KEEP_ME") && preserved.contains("simulation|other_board"));
    assert!(serde_json::to_string(&recipe.metadata)?.contains("PARENT-1-PROJECT_LOC"));
    assert_eq!(inventory.generators, ["board.ioc"]);
    recipe.verify_unchanged(root.path())?;
    assert_eq!(fs::read_to_string(root.path().join(".cproject"))?, cproject);
    assert_eq!(fs::read_dir(root.path())?.count(), 3);
    fs::write(root.path().join(".project"), project.replace("UART", "SPI"))?;
    assert!(recipe.verify_unchanged(root.path()).is_err());
    Ok(())
}

#[test]
fn cmake_inventory_keeps_configure_and_build_presets_and_explains_unresolved_macros() -> Result<()>
{
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\ncmake_minimum_required(VERSION 3.31)\n",
    )?;
    fs::write(
        root.path().join("CMakePresets.json"),
        r#"{"version":9,"include":["base.json","$penv{SDK}/presets.json"],"configurePresets":[{"name":"Factory","inherits":"base"}],"buildPresets":[{"name":"Factory images","configurePreset":"Factory","targets":["cm4","cm7"],"environment":{"KEEP":"yes"}}]}"#,
    )?;
    fs::write(
        root.path().join("base.json"),
        r#"{"version":9,"configurePresets":[{"name":"base","hidden":true,"generator":"Ninja"}]}"#,
    )?;
    let inventory = inspect(root.path())?;
    let recipe = &inventory.recipes[0];
    assert_eq!(recipe.configurations.len(), 3);
    assert!(
        recipe
            .configurations
            .iter()
            .any(|configuration| configuration.id == "base" && configuration.hidden)
    );
    let build = recipe
        .configurations
        .iter()
        .find(|configuration| configuration.route == "cmake-build-preset")
        .expect("build preset");
    assert_eq!(build.metadata["targets"][1], "cm7");
    assert_eq!(build.metadata["environment"]["KEEP"], "yes");
    assert!(
        recipe
            .issues
            .iter()
            .any(|issue| issue.contains("incomplete"))
    );
    assert!(!root.path().join(".bkpt").exists());
    Ok(())
}

#[test]
fn eclipse_entities_and_conflicting_builder_modes_never_enable_a_guessed_build() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join(".project"),
        "<!DOCTYPE projectDescription [<!ENTITY secret SYSTEM 'file:///private'>]><projectDescription><name>&secret;</name></projectDescription>",
    )?;
    fs::write(
        root.path().join(".cproject"),
        "<cproject><cconfiguration id='c'><storageModule moduleId='org.eclipse.cdt.core.settings' name='Factory'/><builder managedBuildOn='true'/><builder managedBuildOn='false'/></cconfiguration></cproject>",
    )?;
    let rejected = inspect(root.path())?;
    assert!(rejected.recipes.is_empty());
    assert!(
        rejected
            .issues
            .iter()
            .any(|issue| issue.contains("entities"))
    );
    fs::write(
        root.path().join(".project"),
        "<projectDescription><name>Factory</name></projectDescription>",
    )?;
    let unresolved = inspect(root.path())?;
    assert_eq!(
        unresolved.recipes[0].configurations[0].route,
        "eclipse-unresolved"
    );
    Ok(())
}
