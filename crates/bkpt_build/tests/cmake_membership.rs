// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result};
use bkpt_build::cmake::{Membership, Snapshot};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn replies() -> Result<(Vec<u8>, BTreeMap<String, Vec<u8>>)> {
    let index = json!({"reply":{"client-bkpt":{"codemodel-v2":{"kind":"codemodel","version":{"major":2,"minor":7},"jsonFile":"codemodel.json"}}}});
    let files = [
        ("codemodel.json", json!({"kind":"codemodel","version":{"major":2,"minor":7},"paths":{"source":"C:/Project","build":"C:/Build"},"configurations":[
            {"name":"Factory","targets":[{"id":"m7-id","name":"m7","jsonFile":"m7.json"},{"id":"m4-id","name":"m4","jsonFile":"m4.json"},{"id":"common-id","name":"common","jsonFile":"common.json"}]},
            {"name":"Simulation","targets":[{"id":"host-id","name":"sim","jsonFile":"host.json"}]}
        ]})),
        ("m7.json", json!({"id":"m7-id","name":"m7","type":"EXECUTABLE","artifacts":[{"path":"CM7/control.elf"}],"sources":[{"path":"CM7/main.c","compileGroupIndex":0},{"path":"Common/api.h"}],"compileGroups":[{"language":"C"}],"dependencies":[{"id":"common-id"}]})),
        ("m4.json", json!({"id":"m4-id","name":"m4","type":"EXECUTABLE","artifacts":[{"path":"CM4/acquisition.elf"}],"sources":[{"path":"CM4/main.c","compileGroupIndex":0}],"compileGroups":[{"language":"C"}]})),
        ("common.json", json!({"id":"common-id","name":"common","type":"STATIC_LIBRARY","sources":[{"path":"Common/shared.c","compileGroupIndex":0},{"path":"C:/Build/generated.c","compileGroupIndex":0,"isGenerated":true}],"compileGroups":[{"language":"C"}]})),
        ("host.json", json!({"id":"host-id","name":"sim","type":"EXECUTABLE","artifacts":[{"path":"Simulation/sim.exe"}],"sources":[{"path":"sim/main.c","compileGroupIndex":0}],"compileGroups":[{"language":"C"}]})),
    ].into_iter().map(|(name,value)| Ok((name.to_owned(),serde_json::to_vec(&value)?))).collect::<Result<_>>()?;
    Ok((serde_json::to_vec(&index)?, files))
}

fn read(index: &[u8], files: &BTreeMap<String, Vec<u8>>, configuration: &str) -> Result<Snapshot> {
    Snapshot::read(index, configuration, |name, limit| {
        let bytes = files
            .get(name)
            .with_context(|| format!("missing fixture {name}"))?;
        anyhow::ensure!(bytes.len() <= limit, "fixture exceeds limit");
        Ok(bytes.clone())
    })
}

#[test]
fn two_images_have_distinct_artifacts_and_source_membership() -> Result<()> {
    let (index, files) = replies()?;
    let snapshot = read(&index, &files, "Factory")?;
    assert_eq!(
        snapshot.targets["m7-id"].artifacts[0].path,
        "CM7/control.elf"
    );
    assert_eq!(
        snapshot.targets["m4-id"].artifacts[0].path,
        "CM4/acquisition.elf"
    );
    assert_eq!(
        snapshot.membership("m7-id", "CM7/main.c")?,
        Membership::Compiled
    );
    assert_eq!(
        snapshot.membership("m4-id", "CM7/main.c")?,
        Membership::NotListed
    );
    assert_eq!(
        snapshot.membership("m7-id", "Common/api.h")?,
        Membership::Listed
    );
    assert_eq!(
        snapshot.membership("common-id", "Common/shared.c")?,
        Membership::Compiled
    );
    assert_eq!(
        snapshot.membership("common-id", "C:/Build/generated.c")?,
        Membership::Compiled
    );
    assert_eq!(
        snapshot.membership("m7-id", "unlisted-header.h")?,
        Membership::NotListed
    );
    assert!(snapshot.membership("missing", "CM7/main.c").is_err());
    Ok(())
}

#[test]
fn configuration_selection_is_exact_and_never_falls_back_to_first() -> Result<()> {
    let (index, files) = replies()?;
    let snapshot = read(&index, &files, "Simulation")?;
    assert_eq!(snapshot.configuration_names, ["Factory", "Simulation"]);
    assert_eq!(snapshot.targets.len(), 1);
    assert!(snapshot.targets.contains_key("host-id"));
    assert!(read(&index, &files, "Debug").is_err());
    assert!(read(&index, &files, "").is_err());
    Ok(())
}

#[test]
fn a_client_query_is_required_even_if_some_other_client_has_a_model() -> Result<()> {
    let (_, files) = replies()?;
    let other = br#"{"objects":[{"kind":"codemodel","version":{"major":2},"jsonFile":"codemodel.json"}],"reply":{"client-other":{}}}"#;
    assert!(read(other, &files, "Factory").is_err());
    Ok(())
}

#[test]
fn traversal_references_are_rejected_before_the_loader_runs() -> Result<()> {
    for path in [
        "../outside.json",
        "C:/outside.json",
        "sub\\outside.json",
        "/outside.json",
    ] {
        let index = json!({"reply":{"client-bkpt":{"codemodel-v2":{"kind":"codemodel","version":{"major":2},"jsonFile":path}}}});
        let result = Snapshot::read(&serde_json::to_vec(&index)?, "Factory", |_, _| {
            panic!("loader must not run")
        });
        assert!(result.is_err(), "accepted {path}");
    }
    Ok(())
}

#[test]
fn malformed_replies_do_not_turn_into_empty_success() -> Result<()> {
    for (file, path, value) in [
        ("codemodel.json", "/version/major", json!(3)),
        ("codemodel.json", "/configurations/1/name", json!("Factory")),
        ("m7.json", "/id", json!("wrong-id")),
        ("m7.json", "/sources/0/compileGroupIndex", json!(99)),
        ("m7.json", "/dependencies/0/id", json!("unknown-library")),
    ] {
        let (index, mut files) = replies()?;
        let mut reply: Value = serde_json::from_slice(files.get(file).expect("fixture"))?;
        *reply.pointer_mut(path).expect("fixture pointer") = value;
        files.insert(file.into(), serde_json::to_vec(&reply)?);
        assert!(
            read(&index, &files, "Factory").is_err(),
            "accepted {file}:{path}"
        );
    }
    Ok(())
}

#[test]
fn bounded_objects_and_missing_files_are_errors() -> Result<()> {
    let (index, mut files) = replies()?;
    files.remove("m4.json");
    assert!(read(&index, &files, "Factory").is_err());
    assert!(Snapshot::read(&index, "Factory", |_, limit| Ok(vec![b' '; limit + 1])).is_err());
    Ok(())
}

#[test]
fn executable_artifact_resolution_rejects_libraries_missing_and_ambiguous_outputs() -> Result<()> {
    let (index, files) = replies()?;
    let mut snapshot = read(&index, &files, "Factory")?;
    assert_eq!(
        snapshot.executable_artifact("m7")?.1.path,
        "CM7/control.elf"
    );
    assert!(snapshot.executable_artifact("common").is_err());
    assert!(snapshot.executable_artifact("missing").is_err());
    snapshot
        .targets
        .get_mut("m7-id")
        .expect("target")
        .artifacts
        .push(bkpt_build::cmake::Artifact {
            path: "CM7/ambiguous.elf".into(),
        });
    assert!(snapshot.executable_artifact("m7").is_err());
    snapshot
        .targets
        .get_mut("m7-id")
        .expect("target")
        .artifacts
        .clear();
    assert!(snapshot.executable_artifact("m7").is_err());
    Ok(())
}

#[test]
fn primary_artifact_uses_cmake_role_instead_of_pdb_or_first_output() -> Result<()> {
    let (index, mut files) = replies()?;
    let mut target: Value = serde_json::from_slice(&files["m7.json"])?;
    target["nameOnDisk"] = json!("control.exe");
    target["artifacts"] = json!([{"path":"CM7/control.pdb"},{"path":"CM7/control.exe"}]);
    files.insert("m7.json".into(), serde_json::to_vec(&target)?);
    assert_eq!(
        read(&index, &files, "Factory")?
            .executable_artifact("m7")?
            .1
            .path,
        "CM7/control.exe"
    );
    target["nameOnDisk"] = json!("missing.exe");
    files.insert("m7.json".into(), serde_json::to_vec(&target)?);
    assert!(
        read(&index, &files, "Factory")?
            .executable_artifact("m7")
            .is_err()
    );
    Ok(())
}
