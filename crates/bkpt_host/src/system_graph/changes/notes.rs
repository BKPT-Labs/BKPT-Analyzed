// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

pub(super) fn annotations(design: &Path, root: &Path) -> Result<(Annotations, Option<String>)> {
    let path = design.with_extension("bkpt-changes.json");
    document::ensure_inside(root, &path)?;
    let Some(bytes) = read_optional(&path)? else {
        return Ok((
            Annotations {
                schema: "bkpt.system-changes.v1".into(),
                ..Default::default()
            },
            None,
        ));
    };
    if let Some(key) = links_file::repeated_key(&bytes) {
        anyhow::bail!("Change notes repeat the key {key}");
    }
    let annotations: Annotations = serde_json::from_slice(&bytes)?;
    ensure!(
        annotations.schema == "bkpt.system-changes.v1",
        "Unsupported review notes in {}",
        path.display()
    );
    Ok((annotations, Some(digest(&bytes))))
}

impl Annotations {
    pub(super) fn for_base(self, branch: bool, base: &str) -> BTreeMap<String, Annotation> {
        let (mut selected, other) = if branch {
            (self.branch_modules, self.modules)
        } else {
            (self.modules, self.branch_modules)
        };
        for (id, entry) in other.into_iter().filter(|(_, entry)| entry.base == base) {
            if selected.get(&id).is_none_or(|e| e.base != base) {
                selected.insert(id, entry);
            }
        }
        selected
    }
}

impl Write {
    pub fn relative_path(&self) -> Result<String> {
        unix(
            self.key
                .design
                .with_extension("bkpt-changes.json")
                .strip_prefix(&self.key.root)?,
        )
    }

    pub fn confirmation(&self) -> String {
        format!(
            "{}\n{}\n\n{}",
            self.id,
            self.base,
            self.note.as_deref().unwrap_or_default()
        )
    }

    pub(super) fn save(self) -> Result<()> {
        save_annotations(&self.key, |notes| {
            notes.edit_module(
                self.key.branch_base(),
                &self.id,
                &self.base,
                &self.fingerprint,
                self.previous.as_ref(),
                |entry| {
                    if let Some(note) = self.note {
                        if entry.note.as_ref() != Some(&note) {
                            entry.reviewed = false;
                        }
                        entry.note = Some(note);
                    }
                    if let Some(reviewed) = self.reviewed {
                        entry.reviewed = reviewed;
                    }
                },
            )?;
            let records = if self.key.branch_base() {
                &mut notes.branch_modules
            } else {
                &mut notes.modules
            };
            records.retain(|id, entry| id == &self.id || self.obsolete.get(id) != Some(entry));
            Ok(())
        })
    }
}

impl Annotations {
    fn edit_module(
        &mut self,
        branch: bool,
        id: &str,
        base: &str,
        fingerprint: &str,
        previous: Option<&Annotation>,
        edit: impl FnOnce(&mut Annotation),
    ) -> Result<()> {
        let (records, other) = if branch {
            (&mut self.branch_modules, &mut self.modules)
        } else {
            (&mut self.modules, &mut self.branch_modules)
        };
        let selected = records.get(id);
        let shared = other.get(id).filter(|entry| entry.base == base);
        let observed = selected
            .filter(|entry| entry.base == base)
            .or(shared)
            .or(selected);
        ensure!(
            observed == previous,
            "Another writer changed this module's review. Refresh before editing it."
        );
        let synchronize = shared.is_some() && shared == previous;
        let mut entry = observed
            .filter(|entry| entry.base == base && entry.fingerprint == fingerprint)
            .cloned()
            .unwrap_or_else(|| Annotation {
                base: base.to_owned(),
                fingerprint: fingerprint.to_owned(),
                ..Default::default()
            });
        edit(&mut entry);
        if synchronize {
            other.insert(id.to_owned(), entry.clone());
        }
        records.insert(id.to_owned(), entry);
        Ok(())
    }
}

pub(super) fn mark_all_reviewed(key: &Key, report: &Report) -> Result<()> {
    save_annotations(key, |notes| {
        links_file::design_unchanged(&key.design, &key.source)?;
        for (id, change) in &report.modules {
            if change.readable && !change.reviewed {
                notes.edit_module(
                    key.branch_base(),
                    id,
                    &report.base,
                    &change.fingerprint,
                    report.annotations.get(id),
                    |entry| entry.reviewed = true,
                )?;
            }
        }
        Ok(())
    })
}

fn save_annotations(key: &Key, edit: impl FnOnce(&mut Annotations) -> Result<()>) -> Result<()> {
    let (mut notes, seen) = annotations(&key.design, &key.root)?;
    edit(&mut notes)?;
    let bytes = serde_json::to_vec_pretty(&notes)?;
    ensure!(
        bytes.len() <= MAP_LIMIT,
        "The review notes file exceeds 1 MiB"
    );
    document::replace_sidecar(
        &key.design.with_extension("bkpt-changes.json"),
        &bytes,
        seen.as_deref(),
        "The review notes changed on disk. Try again.",
    )
}
