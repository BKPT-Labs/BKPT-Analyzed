// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

impl MapCache {
    fn file(&mut self, root: &Path, path: &Path) -> Result<(String, Option<u64>)> {
        let metadata = std::fs::symlink_metadata(path).ok();
        let stamp = metadata
            .as_ref()
            .filter(|m| m.is_file())
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        if let (Some((modified, length)), Some(old)) = (stamp, self.1.get(path))
            && (old.modified, old.length) == (modified, length)
        {
            return Ok(old.digest.clone());
        }
        let result = file_digest(root, path)?;
        if let Some((modified, length)) = stamp {
            self.1.insert(
                path.to_owned(),
                CachedFile {
                    modified,
                    length,
                    digest: result.clone(),
                    symbols: None,
                },
            );
        }
        Ok(result)
    }
}

impl MapCache {
    async fn read(&mut self, design: &[u8], links: Option<&[u8]>) -> Result<Arc<ReviewMap>> {
        let key = format!(
            "{}:{}",
            digest(design),
            links.map(digest).unwrap_or_default()
        );
        if let Some((_, map)) = self.0.iter().find(|(hash, _)| *hash == key) {
            return Ok(map.clone());
        }
        let mut args = vec!["review-map".to_string()];
        let temporary = if let Some(bytes) = links {
            let mut sidecar = tempfile::NamedTempFile::new()?;
            sidecar.write_all(bytes)?;
            args.push(format!("--links={}", sidecar.path().display()));
            Some(sidecar)
        } else {
            None
        };
        let source = std::str::from_utf8(design)?;
        let mut offset = 0;
        let mut map = ReviewMap::default();
        let design_hash = digest(design);
        let links_hash = links.map(digest);
        loop {
            let mut page_args = args.clone();
            page_args.push(format!("--offset={offset}"));
            let bytes = crate::system_graph::system_engine(&page_args, source).await?;
            let page: ReviewMap = serde_json::from_slice(&bytes)?;
            ensure!(
                page.schema == "bkpt.system-review-map.v1"
                    && page.snapshot == design_hash
                    && page.links_snapshot == links_hash,
                "Change map snapshot mismatch"
            );
            let size = page.modules.len()
                + page.edges.len()
                + page.links.len()
                + page.disputed_relations.len();
            map.invalid = page.invalid;
            map.modules.extend(page.modules);
            map.edges.extend(page.edges);
            map.disputed_relations.extend(page.disputed_relations);
            map.links.extend(page.links);
            let Some(next) = page.next_offset else {
                break;
            };
            ensure!(size > 0 && next == offset + size, "Invalid change map page");
            offset = next;
        }
        drop(temporary);
        let map = Arc::new(map);
        if self.0.len() >= 2 {
            self.0.remove(0);
        }
        self.0.push((key, map.clone()));
        Ok(map)
    }
}

fn file_digest(root: &Path, path: &Path) -> Result<(String, Option<u64>)> {
    let metadata = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(("deleted".into(), Some(0)));
        }
        result => result?,
    };
    if metadata.is_symlink() {
        return Ok((digest(unix(&std::fs::read_link(path)?)?.as_bytes()), None));
    }
    document::ensure_inside(root, path)?;
    ensure!(
        metadata.is_file(),
        "Cannot fingerprint non-file {}",
        path.display()
    );
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    let (mut lines, mut last, mut binary) = (0u64, None, false);
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        lines += buffer[..n].iter().filter(|b| **b == b'\n').count() as u64;
        binary |= buffer[..n].contains(&0);
        last = Some(buffer[n - 1]);
    }
    Ok((
        finish_file_hash(hash, &metadata),
        (!binary).then_some(lines + u64::from(last.is_some_and(|b| b != b'\n'))),
    ))
}

fn finish_file_hash(hash: Sha256, _metadata: &std::fs::Metadata) -> String {
    #[cfg(unix)]
    let hash = {
        use std::os::unix::fs::PermissionsExt;
        hash.chain_update((_metadata.permissions().mode() & 0o111).to_le_bytes())
    };
    format!("{:x}", hash.finalize())
}

fn matches_fingerprint(path: &Path, bytes: Option<&[u8]>, fingerprint: &str) -> bool {
    match bytes {
        None => fingerprint == "deleted",
        Some(bytes) => std::fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.is_file()
                && finish_file_hash(Sha256::new().chain_update(bytes), &metadata) == fingerprint
        }),
    }
}

pub(super) async fn collect(
    key: Key,
    source: Arc<str>,
    git: Arc<dyn GitRepository>,
    mut cache: MapCache,
    outlines: outlines::Reader,
) -> Result<(Report, MapCache)> {
    let WorktreeLineChanges {
        base,
        reference,
        files: tracked,
        untracked,
    } = git.worktree_line_changes(key.base.clone()).await?;
    let links_path = links_file::links_path(&key.design);
    let notes_path = key.design.with_extension("bkpt-changes.json");
    let git_path = |path: &Path| -> Result<String> { unix(path.strip_prefix(&key.repo)?) };
    let revisions = vec![
        format!("{base}:{}", git_path(&key.design)?),
        format!("{base}:{}", git_path(&links_path)?),
    ];
    document::ensure_inside(&key.root, &links_path)?;
    let saved = read_optional(&key.design)?.context("The open design no longer exists on disk")?;
    ensure!(
        digest(&saved) == key.source,
        "The design on disk differs from this graph. Reopen the design if automatic reload has not finished."
    );
    let links = read_optional(&links_path)?;
    let now = cache.read(source.as_bytes(), links.as_deref()).await?;
    let historical = async {
        let revisions = git.load_revisions_bounded(revisions, MAP_LIMIT).await?;
        match revisions.as_slice() {
            [Some(design), links] => cache.read(design, links.as_deref()).await,
            [None, _] => Ok(Arc::default()),
            _ => anyhow::bail!("Missing design revision result"),
        }
    }
    .await;
    let (old, coverage_warning) = match historical {
        Ok(map) => (map, None),
        Err(error) => (
            now.clone(),
            Some(format!(
                "The base graph could not be read. File ownership uses the current map only. Design changes are unavailable ({error:#})."
            )),
        ),
    };
    let design_paths = [
        unix(key.design.strip_prefix(&key.root)?)?,
        unix(links_path.strip_prefix(&key.root)?)?,
    ];
    let linked: HashSet<&str> = now
        .links
        .iter()
        .chain(&old.links)
        .map(|l| l.path.as_str())
        .chain(design_paths.iter().map(String::as_str))
        .collect();
    let mut changed: BTreeMap<_, _> = tracked.into_iter().map(|(p, s)| (p, (s, false))).collect();
    for path in untracked {
        changed.entry(path).or_insert((None, true));
    }
    let mut anchors: BTreeMap<&str, (BTreeSet<u64>, BTreeSet<&str>)> = BTreeMap::new();
    for link in now.links.iter().chain(&old.links) {
        let entry = anchors.entry(link.path.as_str()).or_default();
        if let Some(symbol) = link.symbol.as_deref() {
            entry.1.insert(symbol);
            entry.0.extend(link.line);
        }
    }
    cache.1.retain(|p, _| {
        p.strip_prefix(&key.repo)
            .ok()
            .and_then(|p| unix(p).ok())
            .is_some_and(|p| changed.contains_key(&p))
    });
    let mut files = BTreeMap::new();
    for (repo_path, (mut stats, untracked)) in changed {
        let absolute = key.repo.join(&repo_path);
        if absolute == notes_path {
            continue;
        }
        let Ok(relative) = absolute.strip_prefix(&key.root) else {
            continue;
        };
        let path = unix(relative)?;
        let mut fingerprint = String::new();
        let mut error = None;
        let mut symlink = false;
        if linked.contains(path.as_str()) {
            match cache.file(&key.root, &absolute) {
                Ok((hash, lines)) => {
                    fingerprint = hash;
                    if untracked {
                        stats = lines.map(|count| (count, 0));
                    }
                }
                Err(e) => {
                    error = Some(format!("Unreadable file ({e})"));
                    stats = None;
                }
            }
            symlink = std::fs::symlink_metadata(&absolute).is_ok_and(|m| m.is_symlink());
        }
        files.insert(
            path,
            FileFact {
                repo_path,
                stats,
                fingerprint,
                untracked,
                symlink,
                mentioned_symbols: Default::default(),
                changed_symbols: Default::default(),
                symbols_checked: false,
                error,
                touched_anchors: Default::default(),
            },
        );
    }
    let anchor_key = format!(
        "{base}:{}:{}",
        key.source,
        links.as_deref().map(digest).unwrap_or_default()
    );
    annotate_symbols(
        &key.repo,
        &base,
        &anchor_key,
        git.as_ref(),
        &anchors,
        &outlines,
        &mut files,
        &mut cache,
    )
    .await;
    let mut report = mapped_changes(&now, &old, files, &design_paths)?;
    report.coverage_warning = coverage_warning;
    report.outside_repository = linked
        .iter()
        .filter(|p| {
            let abs = key.root.join(p);
            !abs.starts_with(&key.repo) || key.nested_repos.iter().any(|r| abs.starts_with(r))
        })
        .count();
    report.base = base;
    report.reference = reference;
    match annotations(&key.design, &key.root) {
        Ok((notes, _)) => {
            report.annotations = notes.for_base(key.branch_base(), &report.base);
        }
        Err(error) => report.notes_error = Some(format!("Cannot read change notes: {error:#}")),
    }
    for (id, change) in &mut report.modules {
        if let Some(entry) = report.annotations.get(id).filter(|e| {
            change.readable && e.base == report.base && e.fingerprint == change.fingerprint
        }) {
            change.note.clone_from(&entry.note);
            change.reviewed = entry.reviewed;
            report.reviewed += usize::from(entry.reviewed);
        }
    }
    Ok((report, cache))
}

/// Read at most sixteen bounded base blobs at once. Isolate an oversized or missing
/// object so the other linked files keep their symbol evidence.
async fn annotate_symbols(
    repo: &Path,
    base: &str,
    anchor_key: &str,
    git: &dyn GitRepository,
    anchors: &BTreeMap<&str, (BTreeSet<u64>, BTreeSet<&str>)>,
    outlines: &outlines::Reader,
    files: &mut BTreeMap<String, FileFact>,
    cache: &mut MapCache,
) {
    let mut candidates = Vec::new();
    for (path, file) in files.iter_mut() {
        if !anchors.contains_key(path.as_str()) || file.symlink || file.stats.is_none() {
            continue;
        }
        let absolute = repo.join(&file.repo_path);
        if anchors[path.as_str()].1.is_empty() && !outlines.supports(&absolute) {
            continue;
        }
        if let Some(saved) = cache
            .1
            .get(&absolute)
            .and_then(|entry| entry.symbols.as_ref())
            && saved.key == anchor_key
        {
            file.touched_anchors.clone_from(&saved.anchors);
            file.mentioned_symbols.clone_from(&saved.mentions);
            file.changed_symbols.clone_from(&saved.names);
            file.symbols_checked = saved.checked;
        } else if std::fs::metadata(&absolute).is_ok_and(|m| m.len() > MAP_LIMIT as u64) {
            continue;
        } else {
            candidates.push(path.clone());
        }
    }
    // Keep the number of child processes and the peak byte buffers bounded together.
    let mut batches: Vec<_> = candidates.chunks(16).collect();
    while let Some(batch) = batches.pop() {
        let revisions = batch
            .iter()
            .map(|p| format!("{base}:{}", files[p].repo_path))
            .collect();
        let bases = match git.load_revisions_bounded(revisions, MAP_LIMIT).await {
            Ok(blobs) => blobs,
            Err(_) if batch.len() > 1 => {
                let (left, right) = batch.split_at(batch.len() / 2);
                batches.extend([right, left]);
                continue;
            }
            Err(_) => continue,
        };
        for (path, old) in batch.iter().zip(bases) {
            let Some(file) = files.get_mut(path) else {
                continue;
            };
            let absolute = repo.join(&file.repo_path);
            let Some((lines, symbols)) = anchors.get(path.as_str()) else {
                continue;
            };
            if (!absolute.exists() || document::ensure_inside(repo, &absolute).is_ok())
                && let Ok(saved) = read_optional(&absolute)
                && matches_fingerprint(&absolute, saved.as_deref(), &file.fingerprint)
                && let Ok(new) = std::str::from_utf8(saved.as_deref().unwrap_or_default())
                && let Ok(old) = std::str::from_utf8(old.as_deref().unwrap_or_default())
            {
                let (old, new, hunks) = normalized_changes(old, new);
                if !symbols.is_empty() {
                    (file.touched_anchors, file.mentioned_symbols) =
                        symbol_evidence(&old, &new, lines, symbols, &hunks);
                }
                if outlines.supports(&absolute)
                    && let Some(names) = outlines.symbols(&absolute, &old, &new, &hunks).await
                {
                    file.changed_symbols = names;
                    file.symbols_checked = true;
                }
                if let Some(entry) = cache.1.get_mut(&absolute) {
                    entry.symbols = Some(CachedSymbols {
                        key: anchor_key.to_owned(),
                        anchors: file.touched_anchors.clone(),
                        mentions: file.mentioned_symbols.clone(),
                        names: file.changed_symbols.clone(),
                        checked: file.symbols_checked,
                    });
                }
            }
        }
    }
}

fn normalized_changes<'a>(
    old: &'a str,
    new: &'a str,
) -> (
    std::borrow::Cow<'a, str>,
    std::borrow::Cow<'a, str>,
    Vec<(std::ops::Range<u32>, std::ops::Range<u32>)>,
) {
    let old = language::LineEnding::normalize_cow(old.into());
    let new = language::LineEnding::normalize_cow(new.into());
    let hunks = language::line_diff(&old, &new);
    (old, new, hunks)
}

#[cfg(test)]
mod tests {
    use super::{normalized_changes, symbol_evidence};
    use std::collections::BTreeSet;

    #[test]
    fn crlf_checkout_preserves_untouched_symbol_anchors() {
        let (before, after, hunks) =
            normalized_changes("first(0)\nsecond(0)\n", "first(1)\r\nsecond(0)\r\n");
        let facts = symbol_evidence(
            &before,
            &after,
            &BTreeSet::from([1, 2]),
            &BTreeSet::from(["first", "second"]),
            &hunks,
        );
        assert_eq!(
            facts,
            (BTreeSet::from([1]), BTreeSet::from(["first".into()]))
        );
    }
}

// Record only evidence visible on changed lines. A symbol link alone can name an entire file.
fn symbol_evidence(
    old: &str,
    new: &str,
    anchors: &BTreeSet<u64>,
    symbols: &BTreeSet<&str>,
    hunks: &[(std::ops::Range<u32>, std::ops::Range<u32>)],
) -> (BTreeSet<u64>, BTreeSet<String>) {
    let old_lines: Vec<_> = old.lines().collect();
    let new_lines: Vec<_> = new.lines().collect();
    let mut touched = BTreeSet::new();
    let mut mentioned = BTreeSet::new();
    for (before, after) in hunks {
        touched.extend(
            anchors
                .range((u64::from(after.start) + 1)..(u64::from(after.end) + 1))
                .copied(),
        );
        for (text, rows) in [(&old_lines, before), (&new_lines, after)] {
            for line in text
                .get(rows.start as usize..rows.end as usize)
                .into_iter()
                .flatten()
            {
                for word in line
                    .split(|c: char| c != '_' && !c.is_alphanumeric())
                    .filter(|s| !s.is_empty())
                {
                    if symbols.contains(word) {
                        mentioned.insert(word.to_owned());
                    }
                }
            }
        }
    }
    (touched, mentioned)
}
