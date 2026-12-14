// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::{
    BuildProject, ImageKey, LocalBindings,
    cmake_driver::Operation,
    execution::OutputBuffer,
    handoff::{ImageArchitecture, PreparedImages},
    receipt, service,
    storage::WorkspaceSettings,
};
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

#[test]
fn image_builder_fixture() {
    let Ok(mode) = std::env::var("BKPT_HANDOFF_FIXTURE") else {
        return;
    };
    if let Some(path) = std::env::var_os("BKPT_HANDOFF_GRAPH_SETTINGS") {
        let mut document: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        document["system"]["graph"] = json!("design.bkptgraph");
        fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
    }
    fs::create_dir_all("out").unwrap();
    for (name, machine) in [("arm", 40u16), ("riscv", 243)] {
        let machine = if mode == "wrong-arch" && name == "arm" {
            243
        } else {
            machine
        };
        let mut bytes = vec![0; 52];
        bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[40..42].copy_from_slice(&52u16.to_le_bytes());
        if mode == "bin" {
            bytes[0] = 0;
        }
        bytes.extend_from_slice(
            &std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .to_le_bytes(),
        );
        if mode == "large" {
            bytes.resize(16 * 1024 * 1024, 0);
        }
        fs::write(format!("out/{name}.elf"), bytes).unwrap();
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    root: PathBuf,
    project: BuildProject,
    keys: Vec<ImageKey>,
}
impl Fixture {
    fn new(mode: &str) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        fs::write(
            root.join("main.c"),
            "// SPDX-License-Identifier: GPL-3.0-or-later\n",
        )?;
        let project: BuildProject = serde_json::from_value(json!({
            "schemaVersion":3,"id":"handoff","label":"Two images",
            "processors":[{"id":"cpu","label":"ARM","architecture":"arm"},{"id":"aux","label":"RISC-V","architecture":"riscv"}],
            "images":[{"key":{"coreRole":"cpu","imageId":"app"},"label":"Secure application","securityDomain":"secure"},{"key":{"coreRole":"aux","imageId":"app"},"label":"Companion"}],
            "configurations":[{"id":"production","label":"Production","units":[{"id":"original","label":"Original","sourceRoot":".","provider":{"id":"external-build","schemaVersion":1,"settings":{
                "kind":"make","workingDirectory":".","outputDirectories":["out"],"artifacts":[{"name":"arm","path":"out/arm.elf"},{"name":"riscv","path":"out/riscv.elf"}],
                "arguments":["--exact","image_builder_fixture","--nocapture"],"environment":{"BKPT_HANDOFF_FIXTURE":mode}
            }}}],"images":[{"image":{"coreRole":"cpu","imageId":"app"},"unit":"original","artifact":"arm"},{"image":{"coreRole":"aux","imageId":"app"},"unit":"original","artifact":"riscv"}]}]
        }))?;
        let local: LocalBindings = serde_json::from_value(json!({
            "schemaVersion":1,"projectId":"handoff",
            "tools":{"production/original/builder":std::env::current_exe()?},"buildDirectories":{"production":{"original":temp.path().join("build")}}
        }))?;
        WorkspaceSettings::load(&root)?
            .save_build(&project, &local, None)?;
        let keys = project
            .images
            .iter()
            .map(|image| image.key.clone())
            .collect();
        Ok(Self {
            temp,
            root,
            project,
            keys,
        })
    }
    async fn build(&self, keys: &[ImageKey]) -> Result<service::ProjectOutcome> {
        let operation = Operation {
            worker: PathBuf::from(env!("CARGO_BIN_EXE_bkpt-build-worker")),
            cancelled: Arc::new(AtomicBool::new(false)),
            source_changed: Arc::new(AtomicBool::new(false)),
            output: Arc::new(Mutex::new(OutputBuffer::new(4096)?)),
            timeout: Duration::from_secs(10),
        };
        let result =
            service::run_project(&self.root, "production", keys, true, &operation).await?;
        assert!(result.failure.is_none(), "{:?}", result.failure);
        Ok(result)
    }
    fn prepare(&self, result: &service::ProjectOutcome) -> Result<PreparedImages> {
        PreparedImages::prepare(
            &self.project,
            result,
            &self.keys,
            &self.temp.path().join("launches"),
            &AtomicBool::new(false),
        )
    }
}

#[tokio::test]
async fn graph_link_between_units_and_before_two_core_handoff_keeps_images_valid() -> Result<()> {
    let mut fixture = Fixture::new("elf")?;
    let settings_path = fixture.root.join(".bkpt/bkpt.json");
    let config = &mut fixture.project.configurations[0];
    let mut second = config.units[0].clone();
    second.id = "companion".into();
    second.depends_on.push("original".into());
    config.units[0].provider.settings["environment"]["BKPT_HANDOFF_GRAPH_SETTINGS"] =
        json!(settings_path);
    config.units.push(second);
    config.images[1].unit = "companion".into();
    let load = || WorkspaceSettings::load(&fixture.root);
    let mut local = load()?.resolved.unwrap().local.valid().unwrap().clone();
    local
        .build_directories
        .get_mut("production")
        .unwrap()
        .insert(
            "companion".into(),
            fixture
                .temp
                .path()
                .join("companion-build")
                .display()
                .to_string(),
        );
    local.tools.insert(
        "production/companion/builder".into(),
        std::env::current_exe()?.display().to_string(),
    );
    load()?.save_build(&fixture.project, &local, None)?;
    let mut initial: serde_json::Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    initial["system"]["graph"] = json!("initial.bkptgraph");
    fs::write(&settings_path, serde_json::to_vec(&initial)?)?;

    let result = fixture.build(&fixture.keys).await?;
    assert_eq!(result.units.len(), 2);
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    assert_eq!(doc["system"]["graph"], "design.bkptgraph");
    doc["system"]["graph"] = json!("relinked.bkptgraph");
    fs::write(&settings_path, serde_json::to_vec(&doc)?)?;
    let prepared = fixture.prepare(&result)?;
    assert_eq!(prepared.images().len(), 2);
    doc.as_object_mut().unwrap().remove("system");
    fs::write(&settings_path, serde_json::to_vec_pretty(&doc)?)?;
    prepared.verify(&AtomicBool::new(false))?;

    doc["system"]["graph"] = json!("other.bkptgraph");
    doc["build"]["project"]["label"] = json!("Concurrent build edit");
    fs::write(&settings_path, serde_json::to_vec(&doc)?)?;
    assert!(prepared.verify(&AtomicBool::new(false)).is_err());
    Ok(())
}

#[tokio::test]
async fn studio_hands_off_the_original_outputs_without_creating_launch_files() -> Result<()> {
    let fixture = Fixture::new("elf")?;
    let result = fixture.build(&fixture.keys).await?;
    let cancelled = AtomicBool::new(false);
    let direct = PreparedImages::from_outputs(&fixture.project, &result, &fixture.keys, &cancelled)?;
    assert_eq!(direct.images().len(), 2);
    for (key, artifact) in fixture.keys.iter().zip(["arm", "riscv"]) {
        assert_eq!(direct.images()[key].path, result.units["original"].artifacts[artifact].path);
        assert_eq!(direct.images()[key].source_path, direct.images()[key].path);
    }
    assert!(!fixture.temp.path().join("launches").exists());
    direct.verify(&cancelled)?;
    assert!(direct.verify(&AtomicBool::new(true)).is_err());
    let output = &direct.images()[&fixture.keys[0]].path;
    fs::write(output, b"replacement")?;
    assert!(direct.verify(&cancelled).is_err());
    fs::remove_file(output)?;
    assert!(direct.verify(&cancelled).is_err());
    Ok(())
}

#[tokio::test]
async fn complete_image_set_keeps_identity_frozen_bytes_and_stage_ownership() -> Result<()> {
    let fixture = Fixture::new("elf")?;
    let result = fixture.build(&fixture.keys).await?;
    let prepared = Arc::new(fixture.prepare(&result)?);
    assert_eq!(prepared.configuration(), "production");
    assert_eq!(prepared.images().len(), 2);
    assert_eq!(prepared.stages().len(), 1);
    let source = prepared.stages()["original"].tree.join("main.c");
    let mapping = prepared.editor_source(&source).unwrap();
    assert_eq!(
        mapping.original(),
        fixture.root.canonicalize()?.join("main.c")
    );
    mapping.verify(&AtomicBool::new(false))?;
    for key in &fixture.keys {
        assert_eq!(
            prepared
                .compiled_source(key, mapping.original())
                .unwrap()
                .compiled(),
            source
        );
    }
    assert!(
        prepared
            .editor_source(&source.with_file_name("unknown.c"))
            .is_none()
    );
    assert!(
        prepared
            .editor_source(&source.parent().unwrap().join("../main.c"))
            .is_none()
    );
    assert!(
        prepared
            .compiled_source(&fixture.keys[0], &fixture.temp.path().join("main.c"))
            .is_none()
    );
    assert_eq!(
        prepared.images()[&fixture.keys[0]]
            .image
            .security_domain
            .as_deref(),
        Some("secure")
    );
    assert_eq!(
        prepared.images()[&fixture.keys[0]].architecture,
        ImageArchitecture::Arm32
    );
    assert_eq!(
        prepared.images()[&fixture.keys[1]].architecture,
        ImageArchitecture::Riscv32
    );
    let directory = prepared.directory().to_owned();
    let path = prepared.images()[&fixture.keys[0]].path.clone();
    let before = fs::read(&path)?;
    let settings_path = fixture.root.join(".bkpt/bkpt.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
    settings["debug"] = serde_json::json!({"session":{"savedProbeMapping":"independent"}});
    fs::write(&settings_path, serde_json::to_vec(&settings)?)?;
    prepared.verify(&AtomicBool::new(false))?;
    #[cfg(windows)]
    assert!(fs::write(&path, "tamper").is_err());
    let running_session = prepared.clone();
    drop(prepared);
    let next = fixture.build(&fixture.keys[..1]).await?;
    assert!(fixture.prepare(&next).is_err());
    assert_ne!(
        fs::read(&next.units["original"].artifacts["arm"].path)?,
        before
    );
    assert!(running_session.verify(&AtomicBool::new(false)).is_err());
    assert_eq!(fs::read(&path)?, before);
    assert!(directory.exists());
    drop(running_session);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while directory.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!directory.exists());
    Ok(())
}

#[tokio::test]
async fn handoff_rejects_partial_mixed_failed_modified_and_cancelled_inputs() -> Result<()> {
    let fixture = Fixture::new("elf")?;
    let first = fixture.build(&fixture.keys).await?;
    let mut next = fixture.build(&fixture.keys).await?;
    let old = first.units["original"].artifacts["riscv"].clone();
    next.units
        .get_mut("original")
        .unwrap()
        .artifacts
        .insert("riscv".into(), old);
    assert!(
        fixture
            .prepare(&next)
            .unwrap_err()
            .to_string()
            .contains("one complete")
    );
    let mut result = fixture.build(&fixture.keys).await?;
    result.failure = Some("dependency failed".into());
    assert!(fixture.prepare(&result).is_err());
    result.failure = None;
    let cancel = AtomicBool::new(true);
    let cache = fixture.temp.path().join("cancelled");
    assert!(
        PreparedImages::prepare(&fixture.project, &result, &fixture.keys, &cache, &cancel).is_err()
    );
    assert!(!cache.exists());
    assert!(
        PreparedImages::prepare(
            &fixture.project,
            &result,
            &fixture.keys,
            &fixture.root.join("launches"),
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert!(!fixture.root.join("launches").exists());
    let prepared = fixture.prepare(&result)?;
    let mapping = prepared
        .compiled_source(&fixture.keys[0], &fixture.root.join("main.c"))
        .unwrap();
    fs::write(fixture.root.join("main.c"), "changed source")?;
    assert!(
        mapping
            .verify(&AtomicBool::new(false))
            .unwrap_err()
            .to_string()
            .contains("differs")
    );
    assert!(prepared.verify(&AtomicBool::new(false)).is_err());
    Ok(())
}

#[tokio::test]
async fn debug_handoff_rejects_non_elf_settings_and_output_changes() -> Result<()> {
    let wrong = Fixture::new("wrong-arch")?;
    let result = wrong.build(&wrong.keys).await?;
    assert!(
        wrong
            .prepare(&result)
            .unwrap_err()
            .to_string()
            .contains("architecture")
    );
    let fixture = Fixture::new("bin")?;
    let result = fixture.build(&fixture.keys).await?;
    assert!(
        fixture
            .prepare(&result)
            .unwrap_err()
            .to_string()
            .contains("not ELF")
    );
    let artifacts: Vec<_> = result.units["original"].artifacts.values().collect();
    assert!(receipt::verify_batch(&artifacts, &AtomicBool::new(false), 1).is_err());
    assert!(receipt::verify_batch(&artifacts, &AtomicBool::new(true), 1024).is_err());
    let bytes = receipt::verify_batch(
        &[artifacts[0], artifacts[0]],
        &AtomicBool::new(false),
        fs::metadata(&artifacts[0].path)?.len() as usize,
    )?;
    assert!(Arc::ptr_eq(&bytes[0], &bytes[1]));
    fs::write(&artifacts[0].path, "changed output")?;
    assert!(receipt::verify_batch(&artifacts, &AtomicBool::new(false), 1024).is_err());
    let fixture = Fixture::new("elf")?;
    let result = fixture.build(&fixture.keys).await?;
    for cache in [
        fixture.temp.path().to_owned(),
        fixture.temp.path().join("build/launches"),
    ] {
        assert!(
            PreparedImages::prepare(
                &fixture.project,
                &result,
                &fixture.keys,
                &cache,
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }
    let prepared = fixture.prepare(&result)?;
    let settings = fixture.root.join(".bkpt/bkpt.json");
    let mut bytes = fs::read(&settings)?;
    bytes.push(b'\n');
    fs::write(settings, bytes)?;
    assert!(prepared.verify(&AtomicBool::new(false)).is_err());
    Ok(())
}

#[test]
fn implicit_sharing_of_one_provider_artifact_is_rejected() -> Result<()> {
    let mut fixture = Fixture::new("elf")?;
    fixture.project.configurations[0].images[1].artifact = "arm".into();
    assert!(
        fixture
            .project
            .validate()
            .unwrap_err()
            .to_string()
            .contains("same artifact")
    );
    Ok(())
}

#[tokio::test]
async fn cancellation_after_cache_creation_removes_partial_launch_files() -> Result<()> {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<PreparedImages>();
    let fixture = Fixture::new("large")?;
    let result = fixture.build(&fixture.keys).await?;
    let cache = fixture.temp.path().join("cancel-launches");
    let cancel = Arc::new(AtomicBool::new(false));
    let watcher_flag = cancel.clone();
    let watcher_path = cache.clone();
    let watcher = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if fs::read_dir(&watcher_path).is_ok_and(|mut entries| entries.next().is_some()) {
                watcher_flag.store(true, std::sync::atomic::Ordering::Release);
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    });
    let prepared =
        PreparedImages::prepare(&fixture.project, &result, &fixture.keys, &cache, &cancel);
    assert!(watcher.join().unwrap(), "did not observe launch directory");
    assert!(prepared.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(fs::read_dir(cache)?.count(), 0);
    Ok(())
}
