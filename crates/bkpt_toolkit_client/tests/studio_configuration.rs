// SPDX-License-Identifier: GPL-3.0-or-later

use bkpt_toolkit_client::configuration::load_project;
use serde_json::json;
use std::fs;

#[test]
fn a_saved_jlink_project_with_a_device_name_opens_without_being_rewritten() -> anyhow::Result<()> {
    use bkpt_debug_runtime::{SessionMode, TraceSettings, trace_setup};
    use bkpt_toolkit_client::configuration::save_setup_if_current;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".bkpt"))?;
    fs::write(root.join("demo.elf"), b"fixture")?;
    let path = root.join(".bkpt/bkpt.json");
    let place = "ap0:0xe000e000";
    for (endpoint, cpuid) in [("default", None), ("default", Some(0x410fc241u32)), (place, Some(0x410fc241))] {
        let settings = json!({"debug": {
            "session": {"schemaVersion": 1, "cores": [{"role": "west", "label": "West",
                "primaryImage": "app", "images": [{"id": "app", "elf": "demo.elf"}]}]},
            "sessionLocal": {"schemaVersion": 1, "hardware": {
                "probeKind": "jlink", "serial": "123456", "device": "fixture"
            }, "cores": {"west": {"endpoint": endpoint, "cpuid": cpuid}}}
        }});
        let original = settings.to_string();
        fs::write(&path, &original)?;
        let setup = load_project(root, std::env::current_exe()?)?;
        let role = &setup.session.cores[0].role;
        for mode in [SessionMode::AttachHalted, SessionMode::Start] {
            let wire = setup.open_config(mode).map_err(anyhow::Error::msg)?;
            assert_eq!(wire.cores.len(), 1);
            assert_eq!(wire.cores[0].id, endpoint);
            assert_eq!(wire.cores[0].cpuid, cpuid.unwrap_or(0));
            assert_eq!((wire.probe.device, wire.probe.speed_khz), (None, None), "Toolkit chooses what nobody set");
        }
        let clocks = TraceSettings { cpu_hz: 80_000_000, trace_hz: 80_000_000, swo_hz: 2_000_000 };
        assert!(trace_setup(&clocks, &setup, None, role).is_ok());
        assert_eq!(fs::read_to_string(&path)?, original);

        let mut edited = setup.clone();
        edited.local.hardware.speed_khz = Some(4000);
        save_setup_if_current(edited, Some(&setup)).map_err(anyhow::Error::msg)?;
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        let hardware = &saved["debug"]["sessionLocal"]["hardware"];
        assert_eq!((&hardware["device"], &hardware["speedKhz"]), (&json!("fixture"), &json!(4000)));
    }
    Ok(())
}

#[test]
fn a_jlink_project_keeps_the_addresses_of_both_cores_when_no_toolkit_runs() -> anyhow::Result<()> {
    use bkpt_debug_runtime::{ProbeFacts, config::Setup};
    use bkpt_toolkit_client::configuration::{load_workspace, save_setup_if_current};
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".bkpt"))?;
    let mut setup = Setup::draft(root.to_owned());
    setup.probes = ProbeFacts::new(vec![serde_json::from_value(json!({"kind":"jlink","architectures":["cortex-m","future-core"]}))?]);
    setup.select_target("cortex-m", "jlink").map_err(anyhow::Error::msg)?;
    setup.local.hardware.serial = "12345".into();
    let mut twin = setup.session.cores[0].clone();
    twin.role = "radio".into();
    setup.session.cores.push(twin);
    for (role, endpoint) in [("application", "ap3:0xe000e000"), ("radio", "ap0:0xe000e000")] {
        setup.local.cores.entry(role.into()).or_default().endpoint = Some(endpoint.into());
    }
    let saved = save_setup_if_current(setup.clone(), None).map_err(anyhow::Error::msg)?;
    assert!(saved.target_choices().iter().any(|choice| choice.architecture == "future-core"), "A save keeps what is known about the probe");
    let loaded = load_workspace(root, None)?;
    assert_eq!(loaded.local.cores, setup.local.cores);
    assert!(!fs::read_to_string(root.join(".bkpt/bkpt.json"))?.contains("future-core"));
    let mut edited = loaded.clone();
    edited.local.hardware.speed_khz = Some(4000);
    let saved = save_setup_if_current(edited, Some(&loaded)).map_err(anyhow::Error::msg)?;
    assert_eq!(saved.local.cores, setup.local.cores);
    Ok(())
}

#[test]
fn prepared_launch_paths_cannot_be_saved_as_manual_firmware() -> anyhow::Result<()> {
    use bkpt_debug_runtime::{config::Setup, launch::{ImageSet, LaunchArtifacts, LaunchImage}};
    use bkpt_debug_model::config::ImageTarget;
    use std::{path::{Path, PathBuf}, sync::{Arc, atomic::AtomicBool}};
    #[derive(Debug)]
    struct Fixture { root: PathBuf, images: Vec<LaunchImage> }
    impl ImageSet for Fixture {
        fn root(&self) -> &Path { &self.root }
        fn label(&self) -> &str { "Test" }
        fn images(&self) -> &[LaunchImage] { &self.images }
        fn verify(&self, _: &AtomicBool) -> Result<(), String> { Ok(()) }
        fn editor_path(&self, _: &Path) -> Option<PathBuf> { None }
        fn compiled_path(&self, _: &ImageTarget, _: &Path) -> Result<Option<PathBuf>, String> { Ok(None) }
    }
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("project");
    fs::create_dir(&root)?;
    let setup = Setup::draft(root.clone());
    let artifacts = LaunchArtifacts::new(Arc::new(Fixture { root: root.clone(), images: vec![LaunchImage {
        source_path: root.join("build/app.elf"), core_label: "Application".into(), image_label: "App".into(),
        target: ImageTarget { core_role: "application".into(), image_id: "app".into() }, path: directory.path().join("launch/image.elf"), security: None,
    }] })).map_err(anyhow::Error::msg)?;
    let launch = artifacts.apply(&setup).map_err(anyhow::Error::msg)?;
    let error = bkpt_toolkit_client::configuration::save_setup(launch).unwrap_err();
    assert!(error.contains("launch-only"));
    assert!(!root.join(".bkpt").exists());
    assert_eq!(fs::read_dir(directory.path())?.count(), 1);
    Ok(())
}

#[test]
fn external_build_references_save_and_load_without_bindings_on_another_machine() -> anyhow::Result<()> {
    use bkpt_debug_runtime::config::Setup;
    use bkpt_toolkit_client::configuration::save_setup;
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("project");
    fs::create_dir(&root)?;
    let mut setup = Setup::draft(root.clone());
    setup.session.cores[0].images[0].elf = "bkpt-build:application/app".into();
    setup.local.cores.entry("application".into()).or_default().image_paths.insert("app".into(), directory.path().join("outside/app.elf").to_string_lossy().into());
    save_setup(setup.clone()).map_err(anyhow::Error::msg)?;
    let restored = load_project(&root, std::env::current_exe()?)?;
    assert_eq!(restored.session.cores, setup.session.cores);
    assert_eq!(restored.local.cores, setup.local.cores);
    let path = root.join(".bkpt/bkpt.json");
    let mut contents: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    contents["debug"].as_object_mut().unwrap().remove("sessionLocal");
    fs::write(path, serde_json::to_vec(&contents)?)?;
    let unbound = load_project(&root, std::env::current_exe()?)?;
    assert!(unbound.effective_config().is_ok());
    assert!(unbound.open_config(bkpt_debug_runtime::SessionMode::Start).unwrap_err().contains("Build Application"));
    save_setup(unbound).map_err(anyhow::Error::msg)?;
    for invalid in ["bkpt-build:other/app", "bkpt-build:application/../app", "D:/outside/app.elf"] {
        setup.session.cores[0].images[0].elf = invalid.into();
        assert!(save_setup(setup.clone()).is_err());
    }
    Ok(())
}

#[test]
fn reads_only_bkpt_json_without_changing_the_project() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".va"))?;
    fs::create_dir(root.join(".bkpt"))?;
    let mut settings = json!({"debug":{"session":{"schemaVersion":1,"cores":[{
        "role":"worker", "label":"Worker", "primaryImage":"app",
        "images":[{"id":"app","elf":"build/app.elf"}]
    }]},"sessionLocal":{"schemaVersion":1,"cores":{"worker":{"endpoint":"opaque-hart"}},
        "hardware":{"probeKind":"ftdi","serial":"shared","architecture":"riscv","board":"example-board"}}}});
    fs::write(root.join(".va/settings.json"), settings.to_string())?;
    for name in ["settings.json", "settings.local.json", "settings.local.win.json", "settings.local.linux.json", "settings.local.mac.json"] {
        fs::write(root.join(".bkpt").join(name), b"invalid obsolete file")?;
    }
    let current = root.join(".bkpt/bkpt.json");
    let local = &mut settings["debug"]["sessionLocal"];
    local["hardware"]["serial"] = json!("selected");
    local["hardware"]["leaveHalted"] = json!(false);
    local["cores"]["worker"]["imagePaths"] = json!({"app":"build/current.elf"});
    let content = settings.to_string();
    fs::write(&current, &content)?;
    let executable = root.join("installed toolkit").join("bkpt");
    let setup = load_project(root, executable.clone())?;
    assert_eq!(setup.app_toolkit, Some(executable));
    assert_eq!(setup.local.hardware.serial, "selected");
    assert_eq!(setup.local.hardware.architecture, "riscv");
    assert_eq!(setup.local.hardware.board, "example-board");
    assert!(!setup.local.hardware.leave_halted);
    assert_eq!(
        setup.effective_config().map_err(anyhow::Error::msg)?.cores[0].images[0].elf,
        "build/current.elf"
    );
    assert_eq!(fs::read_to_string(current)?, content);
    assert!(root.join(".va/settings.json").exists());
    Ok(())
}

#[test]
fn a_generated_graph_initializes_an_empty_project_settings_file() -> anyhow::Result<()> {
    use bkpt_toolkit_client::configuration::{SettingsEntry, load_settings, save_entries};
    let directory = tempfile::tempdir()?;
    let project = directory.path().join("project");
    fs::create_dir(&project)?;
    let root = project.as_path();
    let settings = root.join(".bkpt/bkpt.json");
    fs::create_dir(root.join(".bkpt"))?;
    fs::write(&settings, b"")?;
    assert!(load_settings(root)?.is_empty());
    assert_eq!(fs::metadata(&settings)?.len(), 0);
    let graph = "system-graph/viewalyzer.system.json";
    let entry = SettingsEntry { section: "system", key: "graph", value: Some(graph.into()) };
    save_entries(root, &[entry])?;
    let on_disk: serde_json::Value = serde_json::from_slice(&fs::read(&settings)?)?;
    assert_eq!(on_disk["system"]["graph"], graph);
    assert_eq!(load_settings(root)?["system"]["graph"], graph);
    Ok(())
}

#[test]
fn creates_an_unsaved_draft_but_reports_malformed_and_oversized_settings() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let executable = root.join("bkpt");
    assert_eq!(
        load_project(root, executable.clone())?.session.cores[0]
            .role
            .0,
        "application"
    );
    assert!(!root.join(".bkpt").exists());
    fs::create_dir(root.join(".bkpt"))?;
    let file = root.join(".bkpt/bkpt.json");
    fs::write(&file, b"{broken")?;
    assert!(
        load_project(root, executable.clone())
            .unwrap_err()
            .to_string()
            .contains("Invalid settings object")
    );
    fs::write(file, vec![b' '; 1024 * 1024 + 1])?;
    assert!(
        load_project(root, executable)
            .unwrap_err()
            .to_string()
            .contains("exceeds")
    );
    Ok(())
}

#[test]
fn saving_targets_preserves_other_settings_and_keeps_ide_paths_out() -> anyhow::Result<()> {
    use bkpt_toolkit_client::configuration::{load_workspace, save_setup};
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".bkpt"))?;
    fs::write(
        root.join(".bkpt/bkpt.json"),
        r#"{"editor":{"custom":7},"debug":{"vendorOption":true}}"#,
    )?;
    let mut setup = bkpt_debug_runtime::config::Setup::draft(root.to_owned());
    setup.local.hardware.serial = "local-probe".into();
    setup.session.extra.insert(
        "targetDiscovery".into(),
        json!({"schemaVersion":1,"result":{"marker":"current"}}),
    );
    setup.app_tools.native_directory = Some(root.join("installed-tools"));
    setup.app_tools.arm_gdb = Some(root.join("installed-gdb"));
    save_setup(setup.clone()).map_err(anyhow::Error::msg)?;
    let shared: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(".bkpt/bkpt.json"))?)?;
    assert_eq!(shared["editor"]["custom"], 7);
    assert_eq!(shared["debug"]["vendorOption"], true);
    assert_eq!(shared["debug"]["sessionLocal"]["hardware"]["serial"], "local-probe");
    assert!(!root.join(".bkpt/settings.json").exists());
    assert_eq!(fs::read_dir(root.join(".bkpt"))?.filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json")).count(), 1);
    let loaded = load_workspace(root, None)?;
    assert_eq!(loaded.session, setup.session);
    assert_eq!(loaded.local.hardware.serial, "local-probe");
    assert_eq!(
        loaded.session.extra["targetDiscovery"],
        setup.session.extra["targetDiscovery"]
    );
    let local = fs::read_to_string(root.join(".bkpt/bkpt.json"))?;
    for key in [
        "engine",
        "gdb",
        "installed-tools",
        "installed-gdb",
    ] {
        assert!(
            !local.contains(key),
            "Application paths must not be saved in the project: {key}"
        );
    }
    let before = fs::read(root.join(".bkpt/bkpt.json"))?;
    setup.session.cores[0].images[0].elf = root.join("private.elf").to_string_lossy().into_owned();
    assert!(save_setup(setup).is_err());
    assert_eq!(fs::read(root.join(".bkpt/bkpt.json"))?, before);
    let local_before = shared["debug"]["sessionLocal"].clone();
    let mut oversized = load_workspace(root, None)?;
    oversized.set_recorder_enabled(false);
    oversized.session.extra.insert(
        "targetDiscovery".into(),
        json!({"padding":"x".repeat(1024*1024)}),
    );
    assert!(
        save_setup(oversized)
            .unwrap_err()
            .contains("exceed 1 MiB")
    );
    assert_eq!(fs::read(root.join(".bkpt/bkpt.json"))?, before);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(root.join(".bkpt/bkpt.json"))?)?["debug"]["sessionLocal"],
        local_before
    );
    Ok(())
}

#[test]
fn discovery_save_replaces_whole_observations_instead_of_combining_capabilities()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".bkpt"))?;
    fs::write(
        root.join(".bkpt/bkpt.json"),
        json!({"debug":{"sessionLocal":{
            "schemaVersion":1,"targetDiscovery":{"schemaVersion":1,"result":{"oldFeature":true}}
        }}})
        .to_string(),
    )?;
    let saved = json!({"schemaVersion":1,"result":{"newFeature":true}});
    let mut previous = bkpt_toolkit_client::configuration::load_workspace(root, None)?;
    previous.session.extra.insert("targetDiscovery".into(), saved.clone());
    bkpt_toolkit_client::configuration::save_setup(previous).map_err(anyhow::Error::msg)?;
    let loaded = bkpt_toolkit_client::configuration::load_workspace(root, None)?;
    assert_eq!(loaded.session.extra["targetDiscovery"], saved);
    assert!(!loaded.local.extra.contains_key("targetDiscovery"));
    bkpt_toolkit_client::configuration::save_setup(loaded).map_err(anyhow::Error::msg)?;
    let shared: serde_json::Value = serde_json::from_slice(&fs::read(root.join(".bkpt/bkpt.json"))?)?;
    assert_eq!(shared["debug"]["session"]["targetDiscovery"], saved);
    let local_path = root.join(".bkpt/bkpt.json");
    let local: serde_json::Value = serde_json::from_slice(&fs::read(&local_path)?)?;
    assert!(local["debug"]["sessionLocal"].get("targetDiscovery").is_none());
    let mut portable = local;
    portable["debug"].as_object_mut().unwrap().remove("sessionLocal");
    fs::write(local_path, serde_json::to_vec(&portable)?)?;
    let other_os = bkpt_toolkit_client::configuration::load_workspace(root, None)?;
    assert_eq!(other_os.session.extra["targetDiscovery"], saved);
    Ok(())
}

#[test]
fn simulator_launch_options_can_be_cleared_without_losing_the_selected_simulator() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".bkpt"))?;
    fs::write(
        root.join(".bkpt/bkpt.json"),
        json!({"debug":{"sessionLocal":{"schemaVersion":1,"hardware":{
            "probeKind":"simulator","simulator":"sim-a","simulatorOptions":{"real-time":true}
        }}}})
        .to_string(),
    )?;
    let mut setup = bkpt_toolkit_client::configuration::load_workspace(root, None)?;
    assert!(!setup.local.hardware.simulator_options.is_empty());
    setup.local.hardware.simulator_options.clear();
    bkpt_toolkit_client::configuration::save_setup(setup).map_err(anyhow::Error::msg)?;
    let loaded = bkpt_toolkit_client::configuration::load_workspace(root, None)?;
    assert_eq!(loaded.local.hardware.simulator, "sim-a", "other hardware fields still merge");
    assert!(
        loaded.local.hardware.simulator_options.is_empty(),
        "a cleared choice set must not come back from an older layer"
    );
    // A cleared set is written, so the next load sees it too.
    let written = serde_json::to_value(&loaded.local)?;
    assert_eq!(written["hardware"]["simulatorOptions"], json!({}));
    Ok(())
}

#[test]
fn empty_debug_settings_and_multiple_builds_are_usable_without_handwritten_configuration()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".bkpt"))?;
    fs::write(root.join(".bkpt/bkpt.json"), r#"{"debug":{}}"#)?;
    for name in [
        "build-win/application.elf",
        "build-linux/application.elf",
        "build/safety.axf",
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, b"\x7fELFtest fixture")?;
    }
    fs::write(root.join("invalid.elf"), b"not an ELF")?;
    let setup = bkpt_toolkit_client::configuration::load_workspace(root, None)?;
    assert_eq!(setup.session.cores.len(), 1);
    assert!(
        setup.local.cores.is_empty(),
        "Multiple images must not be assigned to a core by file order"
    );
    let images = bkpt_debug_runtime::config::discover_images(root);
    assert_eq!(images.len(), 3);
    assert!(!images.contains(&root.join("invalid.elf")));
    assert_eq!(
        fs::read_to_string(root.join(".bkpt/bkpt.json"))?,
        r#"{"debug":{}}"#
    );
    Ok(())
}

#[test]
fn firmware_save_and_undo_preserve_other_debug_edits() -> anyhow::Result<()> {
    use bkpt_toolkit_client::configuration::{load_workspace, save_setup, save_setup_if_current};
    let folder = tempfile::tempdir()?;
    let root = folder.path().join("project");
    fs::create_dir(&root)?;
    let original = load_workspace(&root, None)?;
    let role = original.session.cores[0].role.clone();
    let image = original.session.cores[0].primary_image.clone();
    let mut chosen = original.clone();
    chosen.local.cores.entry(role.clone()).or_default().image_paths.insert(image.clone(), "out/application.elf".into());
    let chosen = save_setup_if_current(chosen, Some(&original)).map_err(anyhow::Error::msg)?;
    let mut external = chosen.clone();
    external.session.cores[0].label = "Renamed by another editor".into();
    save_setup(external.clone()).map_err(anyhow::Error::msg)?;
    let error = save_setup_if_current(original, Some(&chosen)).unwrap_err();
    assert!(error.contains("changed on disk"));
    let reloaded = load_workspace(&root, None)?;
    assert_eq!(reloaded.session, external.session);
    assert_eq!(reloaded.local.cores[&role].image_paths[&image], "out/application.elf");
    Ok(())
}

#[test]
fn stale_debug_edits_cannot_restore_a_reset_project() -> anyhow::Result<()> {
    use bkpt_toolkit_client::configuration::{load_workspace, save_setup, save_setup_if_current};
    let folder = tempfile::tempdir()?;
    let root = folder.path().join("project");
    fs::create_dir(&root)?;
    let mut setup = load_workspace(&root, None)?;
    setup.session.cores[0].label = "Before reset".into();
    let original = save_setup(setup).map_err(anyhow::Error::msg)?;
    let mut edit = original.clone();
    edit.session.cores[0].label = "Unsaved".into();
    bkpt_build::storage::WorkspaceSettings::load(&root)?.reset_setup()?;
    let file = root.join(".bkpt/bkpt.json");
    let reset = fs::read(&file)?;
    let error = save_setup_if_current(edit, Some(&original)).unwrap_err();
    assert!(error.contains("changed on disk"));
    assert_eq!(fs::read(file)?, reset);
    Ok(())
}

#[test]
#[cfg(any(unix, windows))]
fn both_readers_reject_linked_settings_directories() -> anyhow::Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().join("project");
    let other = folder.path().join("other");
    fs::create_dir(&root)?;
    fs::create_dir(&other)?;
    fs::write(other.join("bkpt.json"), b"{}")?;
    let link = root.join(".bkpt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, &link)?;
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/D", "/C", "mklink", "/J"])
        .arg(&link).arg(&other).output()?.status.success());
    assert!(bkpt_build::storage::WorkspaceSettings::load(&root).is_err());
    assert!(bkpt_toolkit_client::configuration::load_workspace(&root, None).is_err());
    Ok(())
}

#[test]
fn project_images_are_shared_and_configuration_changes_keep_inactive_choices() -> anyhow::Result<()> {
    use bkpt_toolkit_client::configuration::{load_workspace, save_setup_if_current};
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join(".bkpt"))?;
    let file = root.join(".bkpt/bkpt.json");
    let keys = [("left","app"), ("left","boot"), ("right","app")].map(|(role, id)|
        json!({"coreRole":role, "imageId":id}));
    let configuration = |id: &str, count: usize| json!({
        "id": id, "label":id, "units":[{"id":"unit","label":"Firmware","sourceRoot":".",
            "provider":{"id":"cmake","schemaVersion":2,"settings":{}},"dependsOn":[]}],
        "images":keys.iter().take(count).enumerate().map(|(i,key)|
            json!({"image":key,"unit":"unit","artifact":format!("output{i}")})).collect::<Vec<_>>()
    });
    let mut document = json!({"build":{"project":{
        "schemaVersion":4,"id":"board","label":"Test project",
        "processors":[{"id":"right","label":"Companion","architecture":"arm"},
                      {"id":"left","label":"Application","architecture":"arm"}],
        "images":keys.iter().map(|key| json!({"key":key,"label":key["imageId"]})).collect::<Vec<_>>(),
        "configurations":[configuration("debug",3),configuration("release",1)]
    }}});
    fs::write(&file,serde_json::to_vec(&document)?)?;
    let first = load_workspace(root,None)?;
    assert_eq!(first.session.cores.len(),2);
    assert_eq!(first.session.core(&"left".into()).unwrap().images.len(),2);
    assert!(first.local.cores.is_empty());
    let mut edit = first.clone();
    edit.local.hardware.serial = "fixture".into();
    let saved = save_setup_if_current(edit,Some(&first)).map_err(anyhow::Error::msg)?;
    assert_eq!(saved,load_workspace(root,None)?);
    document = serde_json::from_slice(&fs::read(&file)?)?;
    assert!(document["debug"]["session"].get("cores").is_none());
    document["debug"]["sessionLocal"]["cores"] = json!({
        "right":{"endpoint":"ap3","cpuid":1091551809},
        "left":{"endpoint":"ap1","cpuid":1091551809,"imagePaths":{"boot":"manual/boot.elf"}}
    });
    fs::write(&file,serde_json::to_vec(&document)?)?;
    let debug = load_workspace(root,None)?;
    let left = debug.session.core(&"left".into()).unwrap();
    assert!(bkpt_debug_runtime::launch::follows_build(&left.images[0]));
    assert!(!bkpt_debug_runtime::launch::follows_build(&left.images[1]));
    assert_eq!(debug.effective_config().unwrap().core(&"left".into()).unwrap().images[1].elf,"manual/boot.elf");
    document["build"]["local"]["activeConfiguration"] = "release".into();
    fs::write(&file,serde_json::to_vec(&document)?)?;
    let release = load_workspace(root,None)?;
    assert_eq!(release.session.cores.len(),1);
    assert_eq!(release.session.cores[0].images.len(),1);
    assert_eq!(release.local.cores[&"left".into()].endpoint.as_deref(),Some("ap1"));
    let mut edit = release.clone();
    edit.local.hardware.serial = "updated".into();
    let saved = save_setup_if_current(edit,Some(&release)).map_err(anyhow::Error::msg)?;
    assert_eq!(saved,load_workspace(root,None)?);
    document = serde_json::from_slice(&fs::read(&file)?)?;
    document["build"]["local"]["activeConfiguration"] = "debug".into();
    fs::write(&file,serde_json::to_vec(&document)?)?;
    let restored = load_workspace(root,None)?;
    assert_eq!(restored.local.cores,debug.local.cores);
    assert_eq!(restored.local.hardware.serial,"updated");
    assert_eq!(restored.session.core(&"left".into()),Some(left));

    // The core that a configuration hides keeps its place, also across a simulator.
    document["debug"]["sessionLocal"]["hardware"]["probeKind"] = "jlink".into();
    document["build"]["local"]["activeConfiguration"] = "release".into();
    document["debug"]["sessionLocal"]["cores"] = json!({
        "left":{"endpoint":"ap3:0xe000e000"}, "right":{"endpoint":"ap0:0xe000e000"}
    });
    fs::write(&file,serde_json::to_vec(&document)?)?;
    let release = load_workspace(root,None)?;
    let launch = release.for_core(None).map_err(anyhow::Error::msg)?;
    assert_eq!(launch.local.cores.len(), 1);
    assert_eq!(launch.local.cores[&"left".into()].endpoint.as_deref(), Some("ap3:0xe000e000"));
    save_setup_if_current(release.clone(), Some(&release)).map_err(anyhow::Error::msg)?;
    let mut simulator = release.clone();
    simulator.select_simulator(&bkpt_debug_runtime::app_settings::SimulatorInstance {
        id: "sim".into(), label: "Simulator".into(), provider: "renode".into(),
        executable: std::env::current_exe()?, env: Default::default(),
    }, "cortex-m").map_err(anyhow::Error::msg)?;
    save_setup_if_current(simulator, Some(&release)).map_err(anyhow::Error::msg)?;
    let simulated = load_workspace(root, None)?;
    let mut restored = simulated.clone();
    restored.select_target("cortex-m", "jlink").map_err(anyhow::Error::msg)?;
    save_setup_if_current(restored, Some(&simulated)).map_err(anyhow::Error::msg)?;
    document = serde_json::from_slice(&fs::read(&file)?)?;
    document["build"]["local"]["activeConfiguration"] = "debug".into();
    fs::write(&file,serde_json::to_vec(&document)?)?;
    let restored = load_workspace(root,None)?;
    for (role, place) in [("left", "ap3:0xe000e000"), ("right", "ap0:0xe000e000")] {
        let launch = restored.for_core(Some(&role.into())).map_err(anyhow::Error::msg)?;
        assert_eq!(launch.local.cores[&role.into()].endpoint.as_deref(), Some(place));
    }
    Ok(())
}
