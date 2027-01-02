// SPDX-License-Identifier: GPL-3.0-or-later
use super::{
    Annotation, FileFact, Key, ModuleChange, Report, ReviewMap, State, WorktreeChangeBase, Write,
    annotations, digest, inside, obsolete_annotations, short_ref,
};
use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn mapped_changes(
    now: &ReviewMap,
    old: &ReviewMap,
    files: BTreeMap<String, FileFact>,
    paths: &[String],
) -> Result<Report> {
    super::mapped_changes(now, old, files, paths, Report::default())
}

fn harness() -> Value {
    let module = |parent: Option<&str>, definition: &str, revision: &str| json!({"parent":parent,"label":definition,"definition":[definition,revision]});
    json!({
        "schema":"bkpt.system-review-map.v1",
        "invalid":0,
        "modules":{
            "root":module(None, "Harness", "1"),
            "root/a":module(Some("root"), "Sensor", "1"),
            "root/b":module(Some("root"), "Sensor", "1"),
            "root/c":module(Some("root"), "Sensor", "2")
        },
        "edges":[
            {"owner":"root","relation":"transfer","kind":"functional_transfer","ends":[
                {"instance":"root/a","contact":"out"},{"instance":"root/b","contact":"in"}]},
            {"owner":"root","relation":"return","kind":"continuity","ends":[
                {"instance":"root/a","contact":"gnd"},{"instance":"root/b","contact":"gnd"}]},
            {"owner":"root","relation":"supply","kind":"continuity","ends":[
                {"instance":"root/b","contact":"power"},{"instance":"root/c","contact":"power"}]}
        ],
        "links":[
            {"definition":["Sensor","1"],"path":"manual.pdf","role":"datasheet"},
            {"occurrence":"root/a","contact":"out","path":"transfer.c","role":"implements","symbol":"send","line":12},
            {"occurrence":"root","relation":"supply","path":"supply.c","role":"implements"}
        ]
    })
}

fn files(rows: &[(&str, &str)]) -> BTreeMap<String, FileFact> {
    rows.iter()
        .map(|(path, content)| {
            (
                path.to_string(),
                FileFact {
                    repo_path: format!("project/{path}"),
                    stats: Some((1, 1)),
                    fingerprint: digest(content.as_bytes()),
                    ..Default::default()
                },
            )
        })
        .collect()
}

#[test]
fn shared_files_keep_revision_and_connection_scope_and_unrelated_edits_keep_review_identity()
-> Result<()> {
    let map: ReviewMap = serde_json::from_value(harness())?;
    let changed = |source: &str, unrelated: &str| {
        mapped_changes(
            &map,
            &map,
            files(&[
                ("manual.pdf", "datasheet"),
                ("transfer.c", source),
                ("supply.c", "power"),
                ("unowned.rs", unrelated),
            ]),
            &[],
        )
    };
    let report = changed("send(one)", "outside")?;
    assert_eq!(report.unmapped, BTreeSet::from(["unowned.rs".to_owned()]));
    assert_eq!(report.modules.len(), 3);
    assert!(report.modules["root/a"].files.contains_key("manual.pdf"));
    assert!(report.modules["root/b"].files.contains_key("manual.pdf"));
    assert!(!report.modules.contains_key("root/c"));
    assert!(
        report.modules["root/a"].files["transfer.c"]
            .iter()
            .any(|s| s.contains("send"))
    );
    assert!(report.strong("root/a", "root/b", true));
    assert!(!report.strong("root/a", "root/b", false));
    assert!(report.strong("root/b", "root/c", false));
    let edited = changed("send(two)", "outside")?;
    assert_ne!(
        report.modules["root/a"].fingerprint,
        edited.modules["root/a"].fingerprint
    );
    assert_eq!(
        report.modules["root/b"].fingerprint,
        edited.modules["root/b"].fingerprint
    );
    let unrelated = changed("send(one)", "another change")?;
    assert_eq!(
        report.modules["root/a"].fingerprint,
        unrelated.modules["root/a"].fingerprint
    );
    Ok(())
}

#[test]
fn reviewed_changes_clear_only_their_own_cards_and_wires_until_the_next_edit() -> Result<()> {
    let map: ReviewMap = serde_json::from_value(harness())?;
    let changed = |source: &str, annotations| {
        let report = Report { base: "head".into(), annotations, ..Default::default() };
        super::mapped_changes(
            &map,
            &map,
            files(&[("manual.pdf", "shared"), ("transfer.c", source), ("supply.c", "power")]),
            &[],
            report,
        )
    };
    let first = changed("one", BTreeMap::new())?;
    let reviews = |ids: &[&str]| -> BTreeMap<String, Annotation> {
        ids.iter().map(|&id| (id.to_owned(), Annotation {
            base: first.base.clone(),
            fingerprint: first.modules[id].fingerprint.clone(),
            note: Some("Checked".into()),
            reviewed: true,
        })).collect()
    };
    let cards = ["root/a", "root/b", "root/c", "root"].map(|id| {
        inside::below(id, &inside::Stop::File { path: "manual.pdf".into() })
    });
    let marks = |report: &Report, stale: &[String]| {
        report.pending_marks(
            |path| if path == "manual.pdf" { &cards } else { &[] },
            stale,
            |id| map.modules[id].parent.clone(),
        )
    };
    let initial = marks(&first, &[]);
    assert!(initial.contains(&cards[0]) && initial.contains(&cards[1]));
    assert!(!initial.contains(&cards[2]) && !initial.contains(&cards[3]));
    let partial = changed("one", reviews(&["root", "root/a"]))?;
    let pending = marks(&partial, &[]);
    assert!(pending.contains("root") && pending.contains("root/b"));
    assert!(!pending.contains("root/a") && !pending.contains(&cards[0]));
    assert!(pending.contains(&cards[1]));
    assert!(!partial.strong("root/a", "root/b", true));
    assert!(!partial.strong("root/b", "root/c", false));

    let all = reviews(&["root", "root/a", "root/b"]);
    let done = changed("one", all.clone())?;
    assert!(marks(&done, &[]).is_empty());
    assert_eq!(done.reviewed, 3);
    assert_eq!(done.order, first.order);
    assert_eq!(done.modules["root/a"].note.as_deref(), Some("Checked"));
    assert!(marks(&done, &cards[..1]).contains("root/a"));

    let again = changed("two", all)?;
    assert_eq!(again.reviewed, 2);
    let pending = marks(&again, &[]);
    assert!(pending.contains("root") && pending.contains("root/a"));
    assert!(!pending.contains("root/b") && !pending.contains(&cards[1]));
    assert!(again.strong("root/a", "root/b", true));
    assert!(!again.strong("root/b", "root/c", false));
    Ok(())
}

#[test]
fn reviewing_a_changed_flow_keeps_a_pending_contact_highlight() -> Result<()> {
    let old = serde_json::from_value(harness())?;
    let mut edited = harness();
    edited["edges"][0]["metadata"] = json!("new revision");
    let now = serde_json::from_value(edited)?;
    let changes = |report| super::mapped_changes(&now, &old, files(&[("transfer.c", "edit")]), &[], report);
    let first = changes(Report::default())?;
    assert_eq!(first.edge_change("root/a", "root/b", true), Some(true));
    let mut report = Report::default();
    report.annotations.insert("root".into(), Annotation {
        fingerprint: first.modules["root"].fingerprint.clone(),
        reviewed: true,
        ..Default::default()
    });
    let partial = changes(report)?;
    assert_eq!(partial.edge_change("root/a", "root/b", true), Some(false));
    let mut report = Report { annotations: partial.annotations, ..Default::default() };
    report.annotations.insert("root/a".into(), Annotation {
        fingerprint: first.modules["root/a"].fingerprint.clone(),
        reviewed: true,
        ..Default::default()
    });
    assert_eq!(changes(report)?.edge_change("root/a", "root/b", true), None);
    Ok(())
}

#[test]
fn removed_modules_and_relations_remain_reviewable_on_a_surviving_parent() -> Result<()> {
    let original = harness();
    let old = serde_json::from_value(original.clone())?;
    let mut current = original;
    let modules = current["modules"]
        .as_object_mut()
        .context("fixture modules")?;
    let removed = modules.remove("root/c").context("fixture module")?;
    modules.insert("root/new".to_owned(), removed);
    current["edges"]
        .as_array_mut()
        .context("fixture edges")?
        .remove(2);
    let now = serde_json::from_value(current)?;
    let path = "graph/harness.system.json";
    let report = mapped_changes(&now, &old, files(&[(path, "design")]), &[path.to_owned()])?;
    assert!(report.unmapped.is_empty());
    assert!(report.modules["root/new"].added);
    let owner = &report.modules["root"];
    assert!(
        owner
            .design
            .iter()
            .any(|row| row.contains("Removed") && row.contains("root/c"))
    );
    assert!(
        owner
            .design
            .iter()
            .any(|row| row.contains("Removed") && row.contains("supply"))
    );
    assert!(owner.files.contains_key(path));
    Ok(())
}

#[test]
fn deleting_a_link_and_its_file_keeps_the_base_ownership_visible() -> Result<()> {
    let original = harness();
    let old = serde_json::from_value(original.clone())?;
    let mut current = original;
    current["links"]
        .as_array_mut()
        .context("fixture links")?
        .retain(|link| link["path"] != "transfer.c");
    let now = serde_json::from_value(current)?;
    let mut changed = files(&[("transfer.c", ""), ("other.rs", "new")]);
    changed
        .get_mut("transfer.c")
        .context("deleted file")?
        .fingerprint = "deleted".into();
    let report = mapped_changes(&now, &old, changed, &[])?;
    assert!(report.modules["root/a"].files.contains_key("transfer.c"));
    assert_eq!(report.unmapped, BTreeSet::from(["other.rs".to_owned()]));
    Ok(())
}

#[test]
fn notes_and_ticks_merge_per_module_and_expire_when_its_fingerprint_changes() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().to_owned();
    let design = root.join("harness.system.json");
    std::fs::write(&design, b"{}")?;
    let key = Key {
        design: design.clone(),
        source: "snapshot".into(),
        projected: None,
        root: root.clone(),
        repo: root.clone(),
        repo_id: 1_u64.into(),
        base: WorktreeChangeBase::Head,
        nested_repos: Vec::new(),
    };
    let write = |id: &str,
                 fingerprint: &str,
                 previous: Option<Annotation>,
                 note: Option<&str>,
                 reviewed| Write {
        key: key.clone(),
        id: id.to_owned(),
        base: "base".into(),
        fingerprint: fingerprint.to_owned(),
        previous,
        obsolete: Default::default(),
        note: note.map(str::to_owned),
        reviewed,
    };
    write("root/a", "v1", None, Some("Explain the calibration"), None).save()?;
    write("root/b", "v1", None, None, Some(true)).save()?;
    let (notes, _) = annotations(&design, &root)?;
    write(
        "root/a",
        "v1",
        notes.modules.get("root/a").cloned(),
        None,
        Some(true),
    )
    .save()?;
    let (notes, _) = annotations(&design, &root)?;
    assert_eq!(
        notes.modules["root/a"].note.as_deref(),
        Some("Explain the calibration")
    );
    assert!(notes.modules["root/a"].reviewed);
    let stale = write(
        "root/a",
        "v1",
        None,
        Some("Overwrite from an older window"),
        None,
    );
    assert!(stale.save().is_err());
    let old_entry = notes.modules.get("root/a").cloned();
    let late_tick = write("root/a", "v1", old_entry.clone(), None, Some(false));
    write("root/a", "v2", old_entry, Some("New calibration"), None).save()?;
    assert!(late_tick.save().is_err());
    assert!(design.with_extension("bkpt-changes.json").is_file());
    let (notes, _) = annotations(&design, &root)?;
    assert_eq!(
        notes.modules["root/a"].note.as_deref(),
        Some("New calibration")
    );
    assert!(!notes.modules["root/a"].reviewed);
    assert!(notes.modules["root/b"].reviewed);
    Ok(())
}

#[test]
fn a_recorded_relation_blocked_by_a_sidecar_dispute_opens_the_changed_sidecar() -> Result<()> {
    let original = harness();
    let old = serde_json::from_value(original.clone())?;
    let mut disputed = original;
    // An accepted sidecar dispute withholds this recorded connection from the
    // accepted projection. The design itself is still byte-for-byte unchanged.
    disputed["edges"]
        .as_array_mut()
        .context("fixture edges")?
        .retain(|edge| edge["relation"] != "transfer");
    disputed["disputed_relations"] = json!([["root", "transfer", ""]]);
    let now = serde_json::from_value(disputed)?;
    let design = "hardware/harness.system.json".to_owned();
    let sidecar = "hardware/harness.system.links.json".to_owned();
    for (current, base) in [(&now, &old), (&old, &now)] {
        let changed = files(&[(&sidecar, "sidecar content")]);
        let report = mapped_changes(current, base, changed, &[design.clone(), sidecar.clone()])?;
        assert!(report.unmapped.is_empty());
        assert!(report.modules["root"].files.contains_key(&sidecar));
        assert!(!report.modules["root"].files.contains_key(&design));
        let changed = files(&[(&sidecar, "sidecar content"), (&design, "formatting edit")]);
        let both = mapped_changes(current, base, changed, &[design.clone(), sidecar.clone()])?;
        assert!(both.modules["root"].files.contains_key(&sidecar));
        assert!(!both.modules["root"].files.contains_key(&design));
    }
    let mut revised = harness();
    revised["edges"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|edge| edge["relation"] == "transfer")
        .unwrap()["metadata"] = json!("edited relation");
    let revised = serde_json::from_value(revised)?;
    for (current, base) in [(&revised, &now), (&now, &revised)] {
        let changed = files(&[(&sidecar, "dispute edit"), (&design, "relation edit")]);
        let report = mapped_changes(current, base, changed, &[design.clone(), sidecar.clone()])?;
        assert!(report.modules["root"].files.contains_key(&sidecar));
        assert!(report.modules["root"].files.contains_key(&design));
    }
    Ok(())
}

#[test]
fn tier_and_cycle_deltas_survive_removal_of_the_last_flow_in_a_layer() -> Result<()> {
    let mut cyclic = harness();
    cyclic["modules"]["root"]["display"] = json!({
        "stages":[{"id":"sample"},{"id":"deliver"}],
        "stage_of":{"a":"sample","b":"deliver"}
    });
    cyclic["edges"]
        .as_array_mut()
        .context("fixture edges")?
        .push(json!({
            "owner":"root", "relation":"feedback", "kind":"functional_transfer",
            "ends":[{"instance":"root/b","contact":"out"},{"instance":"root/a","contact":"in"}]
        }));
    let with_flows = serde_json::from_value(cyclic.clone())?;
    cyclic["edges"]
        .as_array_mut()
        .context("fixture edges")?
        .retain(|edge| edge["kind"] != "functional_transfer");
    let without_flows = serde_json::from_value(cyclic)?;
    for (now, old, expected) in [
        (&with_flows, &without_flows, "0 to 1"),
        (&without_flows, &with_flows, "1 to 0"),
    ] {
        let file = "graph.system.json".to_owned();
        let report = mapped_changes(now, old, files(&[(&file, "design")]), &[file])?;
        let owner = &report.modules["root"];
        assert!(
            owner
                .design
                .iter()
                .any(|s| s.contains("against tier order") && s.contains(expected)),
            "{:?}",
            owner.design
        );
        assert!(
            owner
                .design
                .iter()
                .any(|s| s.contains("breaking cycles") && s.contains(expected)),
            "{:?}",
            owner.design
        );
    }
    Ok(())
}

#[test]
fn editing_one_module_in_a_shared_design_keeps_other_modules_reviewed() -> Result<()> {
    let original = harness();
    let old = serde_json::from_value(original.clone())?;
    let file = "graph.system.json".to_owned();
    let changed = |label: &str| -> Result<Report> {
        let mut edited = original.clone();
        edited["modules"]["root/a"]["label"] = json!("A with calibration");
        edited["modules"]["root/b"]["label"] = json!(label);
        let map = serde_json::from_value(edited)?;
        mapped_changes(
            &map,
            &old,
            files(&[(&file, label)]),
            std::slice::from_ref(&file),
        )
    };
    let first = changed("B measuring")?;
    let second = changed("B stopped")?;
    assert_eq!(
        first.modules["root/a"].fingerprint,
        second.modules["root/a"].fingerprint
    );
    assert_ne!(
        first.modules["root/b"].fingerprint,
        second.modules["root/b"].fingerprint
    );
    Ok(())
}

#[test]
fn changing_only_the_agent_explanation_requires_the_engineer_to_review_it_again() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().to_owned();
    let design = root.join("graph.system.json");
    std::fs::write(&design, b"{}")?;
    let key = Key {
        design: design.clone(),
        source: "design".into(),
        projected: None,
        root: root.clone(),
        repo: root.clone(),
        repo_id: 1_u64.into(),
        base: WorktreeChangeBase::Head,
        nested_repos: Vec::new(),
    };
    let write = |note: Option<&str>, reviewed: Option<bool>| -> Result<()> {
        let (notes, _) = annotations(&design, &root)?;
        Write {
            key: key.clone(),
            id: "root/a".into(),
            base: "unchanged-base".into(),
            fingerprint: "unchanged-code".into(),
            previous: notes.modules.get("root/a").cloned(),
            obsolete: Default::default(),
            note: note.map(str::to_owned),
            reviewed,
        }
        .save()
    };
    write(Some("Original explanation"), None)?;
    write(None, Some(true))?;
    write(Some("Original explanation"), None)?;
    assert!(annotations(&design, &root)?.0.modules["root/a"].reviewed);
    write(Some("Corrected explanation"), None)?;
    let (notes, _) = annotations(&design, &root)?;
    assert_eq!(
        notes.modules["root/a"].note.as_deref(),
        Some("Corrected explanation")
    );
    assert!(!notes.modules["root/a"].reviewed);
    Ok(())
}

#[test]
fn branch_review_preserves_the_head_note_on_the_same_module() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().to_owned();
    let design = root.join("device.system.json");
    std::fs::write(&design, b"{}")?;
    for (comparison, base, note) in [
        (WorktreeChangeBase::Head, "head", "Changed sampling"),
        (
            WorktreeChangeBase::Branch("refs/heads/release".into()),
            "merge-base",
            "Changed dispatch",
        ),
    ] {
        let key = Key {
            design: design.clone(),
            source: "design".into(),
            projected: None,
            root: root.clone(),
            repo: root.clone(),
            repo_id: 1_u64.into(),
            base: comparison,
            nested_repos: Vec::new(),
        };
        Write {
            key,
            id: "root/adc".into(),
            base: base.into(),
            fingerprint: "contents".into(),
            previous: None,
            obsolete: Default::default(),
            note: Some(note.into()),
            reviewed: None,
        }
        .save()?;
    }
    let (notes, _) = annotations(&design, &root)?;
    assert_eq!(
        notes.modules["root/adc"].note.as_deref(),
        Some("Changed sampling")
    );
    assert_eq!(
        notes.branch_modules["root/adc"].note.as_deref(),
        Some("Changed dispatch")
    );
    Ok(())
}

#[test]
fn a_picked_base_branch_applies_only_in_branch_mode_and_its_own_repository() {
    let (here, elsewhere) = (1_u64.into(), 2_u64.into());
    let mut state = State::default();
    assert_eq!(state.comparison_base(here), WorktreeChangeBase::Head);
    state.branch_base = true;
    assert_eq!(
        state.comparison_base(here),
        WorktreeChangeBase::DefaultBranch
    );
    assert_eq!(state.base_branch_in(here), None);
    state.default_branches.insert(here, "origin/main".into());
    assert_eq!(state.base_branch_in(here), Some(&"origin/main".into()));
    assert_eq!(state.base_branch_in(elsewhere), None);
    state
        .base_branches
        .insert(here, "refs/remotes/origin/release".into());
    assert_eq!(
        state.base_branch_in(here),
        Some(&"refs/remotes/origin/release".into())
    );
    state
        .base_branches
        .insert(elsewhere, "refs/heads/develop".into());
    assert_eq!(
        state.comparison_base(elsewhere),
        WorktreeChangeBase::Branch("refs/heads/develop".into())
    );
    assert_eq!(
        state.comparison_base(here),
        WorktreeChangeBase::Branch("refs/remotes/origin/release".into())
    );
    assert_eq!(
        state.comparison_base(here),
        WorktreeChangeBase::Branch("refs/remotes/origin/release".into()),
        "a pick in another repository leaves this one alone"
    );
    state.branch_base = false;
    assert_eq!(state.comparison_base(here), WorktreeChangeBase::Head);
    assert_eq!(short_ref("refs/remotes/origin/release"), "origin/release");
    assert_eq!(short_ref("refs/heads/feature/adc"), "feature/adc");
    assert_eq!(short_ref("origin/main"), "origin/main");
}

#[test]
fn reviewing_against_another_base_branch_keeps_notes_made_against_the_first() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().to_owned();
    let design = root.join("device.system.json");
    std::fs::write(&design, b"{}")?;
    let key = |branch: &str| Key {
        design: design.clone(),
        source: "design".into(),
        projected: None,
        root: root.clone(),
        repo: root.clone(),
        repo_id: 1_u64.into(),
        base: WorktreeChangeBase::Branch(branch.into()),
        nested_repos: Vec::new(),
    };
    let report = |base: &str| -> Result<Report> {
        let (notes, _) = annotations(&design, &root)?;
        Ok(Report {
            base: base.into(),
            modules: ["root/a", "root/b"]
                .map(|id| (id.to_owned(), ModuleChange::default()))
                .into(),
            annotations: notes.for_base(true, base),
            ..Default::default()
        })
    };
    let note = |branch: &str, base: &str, id: &str, text: &str| -> Result<()> {
        let report = report(base)?;
        Write {
            key: key(branch),
            id: id.into(),
            base: base.into(),
            fingerprint: "contents".into(),
            previous: report.annotations.get(id).cloned(),
            obsolete: obsolete_annotations(true, &report),
            note: Some(text.into()),
            reviewed: None,
        }
        .save()
    };
    note("refs/heads/main", "main-base", "root/a", "Sampling against main")?;
    note("refs/heads/main", "main-base", "root/b", "Dispatch against main")?;
    note("refs/heads/release", "release-base", "root/b", "Dispatch against release")?;
    let (notes, _) = annotations(&design, &root)?;
    assert_eq!(
        notes.branch_modules["root/a"].note.as_deref(),
        Some("Sampling against main"),
        "an untouched module keeps the note from the other base branch"
    );
    assert_eq!(notes.branch_modules["root/b"].base, "release-base");

    let mut head = report("head")?;
    head.annotations = notes.modules.clone();
    head.annotations.insert(
        "root/a".into(),
        Annotation {
            base: "older-commit".into(),
            ..Default::default()
        },
    );
    assert!(
        obsolete_annotations(false, &head).contains_key("root/a"),
        "a HEAD note from an earlier commit is still dropped"
    );
    let mut gone = report("main-base")?;
    gone.modules.remove("root/a");
    assert!(
        obsolete_annotations(true, &gone).contains_key("root/a"),
        "a note for the same base whose module no longer changes is dropped"
    );
    Ok(())
}

#[test]
fn changed_modules_follow_their_declared_tiers_in_review() -> Result<()> {
    let mut value = harness();
    value["modules"]["root"]["display"] =
        json!({"stages":[{"id":"first"},{"id":"second"}],"stage_of":{"b":"first","a":"second"}});
    let map = serde_json::from_value(value)?;
    let report = mapped_changes(&map, &map, files(&[("manual.pdf", "updated")]), &[])?;
    assert_eq!(report.order, ["root/b", "root/a"]);
    Ok(())
}
