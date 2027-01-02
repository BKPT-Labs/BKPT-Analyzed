// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

impl Report {
    /// Whether a directly affected bundle changed in the design itself.
    pub(in crate::system_graph) fn edge_change(
        &self,
        a: &str,
        b: &str,
        flow: bool,
    ) -> Option<bool> {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        self.pairs.get(a)?.get(b)?[usize::from(flow)]
    }
    #[cfg(test)]
    pub(super) fn strong(&self, a: &str, b: &str, flow: bool) -> bool {
        self.edge_change(a, b, flow).is_some()
    }

    fn mark_edge(&mut self, edge: &Edge, structural: bool) {
        let [a, b] = edge
            .ends
            .each_ref()
            .map(|e| crate::system_graph::model::Endpoint {
                instance: e.instance.clone(),
                contact: e.contact.clone(),
            });
        if edge.kind == "functional_transfer" {
            *self.flow_hops.entry(a).or_default().entry(b).or_default() |= structural;
        } else {
            for end in [a, b] {
                *self.wire_ends.entry(end).or_default() |= structural;
            }
        }
        // Each routed bundle belongs to the first layer where its two endpoints diverge.
        let mut left = Vec::new();
        let mut right = Vec::new();
        for (a, b) in edge.ends[0]
            .instance
            .split('/')
            .zip(edge.ends[1].instance.split('/'))
        {
            left.push(a);
            right.push(b);
            if a != b {
                let (a, b) = if left <= right {
                    (left, right)
                } else {
                    (right, left)
                };
                let kinds = self
                    .pairs
                    .entry(a.join("/"))
                    .or_default()
                    .entry(b.join("/"))
                    .or_default();
                let kind = &mut kinds[usize::from(edge.kind == "functional_transfer")];
                *kind = Some(structural || *kind == Some(true));
                break;
            }
        }
    }

    pub(in crate::system_graph) fn affected_conductors(
        &self,
        topology: &crate::system_graph::topology::Topology,
    ) -> std::collections::HashMap<usize, bool> {
        let mut nets = std::collections::HashMap::new();
        for (end, &structural) in &self.wire_ends {
            if let Some(id) = topology.net(end) {
                *nets.entry(id).or_default() |= structural;
            }
        }
        nets
    }
    pub(in crate::system_graph) fn affected_flows(
        &self,
        topology: &crate::system_graph::topology::Topology,
    ) -> std::collections::HashMap<usize, bool> {
        if self.flow_hops.is_empty() {
            return Default::default();
        }
        topology
            .flow_hops()
            .enumerate()
            .filter_map(|(id, hops)| {
                Some((
                    id,
                    hops.iter()
                        .filter_map(|(a, b)| self.flow_hops.get(a)?.get(b).copied())
                        .max()?,
                ))
            })
            .collect()
    }

    fn changes_for(&mut self, id: &str) -> &mut ModuleChange {
        self.modules.entry(id.to_owned()).or_default()
    }
}

fn review_layout(map: &ReviewMap) -> &ReviewLayout {
    map.layout.get_or_init(|| {
        let mut layers: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
        for edge in &map.edges {
            if edge.kind != "functional_transfer" {
                continue;
            }
            let [a, b] = &edge.ends;
            let mut parent_len = 0;
            for (left, right) in a.instance.split('/').zip(b.instance.split('/')) {
                if left != right {
                    if parent_len > 0 {
                        layers
                            .entry(&a.instance[..parent_len - 1])
                            .or_default()
                            .push((left, right));
                    }
                    break;
                }
                parent_len += left.len() + 1;
            }
        }
        let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut roots = Vec::new();
        for (id, m) in &map.modules {
            if let Some(parent) = m.parent.as_deref() {
                children.entry(parent).or_default().push(id);
            } else {
                roots.push(id.as_str());
            }
        }
        let mut layout = ReviewLayout::default();
        for (parent, ids) in &mut children {
            let Some(module) = map.modules.get(*parent) else {
                continue;
            };
            let display = &module.display;
            let stages = display["stages"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter_map(|(i, s)| Some((s["id"].as_str()?, i)))
                .collect::<BTreeMap<_, _>>();
            let mut by_slot = BTreeMap::new();
            let mut staged = Vec::new();
            for (i, id) in ids.iter().enumerate() {
                let slot = id.rsplit('/').next().unwrap_or(id);
                by_slot.insert(slot, i);
                staged.push(
                    display["stage_of"]
                        .get(slot)
                        .and_then(|v| v.as_str())
                        .and_then(|s| stages.get(s))
                        .copied(),
                );
            }
            let flows = layers
                .get(parent)
                .into_iter()
                .flatten()
                .filter_map(|(a, b)| Some((*by_slot.get(a)?, *by_slot.get(b)?)))
                .collect();
            let (bands, against, cycles) = crate::system_graph::layers::matrix::review_flow_ranks(
                &staged,
                stages.len(),
                &flows,
            );
            layout
                .tangles
                .insert((*parent).to_owned(), (against, cycles));
            ids.sort_by_key(|id| {
                by_slot
                    .get(id.rsplit('/').next().unwrap_or(id))
                    .and_then(|i| bands.get(*i))
                    .copied()
            });
        }
        roots.reverse();
        while let Some(id) = roots.pop() {
            layout.order.push(id.to_owned());
            if let Some(kids) = children.get(id) {
                roots.extend(kids.iter().rev().copied());
            }
        }
        layout
    })
}

pub(super) fn mapped_changes(
    now: &ReviewMap,
    old: &ReviewMap,
    files: BTreeMap<String, FileFact>,
    design_paths: &[String],
    report: Report,
) -> Result<Report> {
    let mut report = Report {
        unmapped: files.keys().cloned().collect(),
        files,
        invalid_links: now.invalid,
        ..report
    };
    let mut definitions: BTreeMap<&[String; 2], Vec<&str>> = BTreeMap::new();
    for (id, module) in &now.modules {
        definitions.entry(&module.definition).or_default().push(id);
    }
    let mut contacts = BTreeSet::new();
    let mut relations = BTreeSet::new();
    let mut memberships = 0;
    let files_deleted: BTreeSet<_> = report
        .files
        .iter()
        .filter(|(_, f)| f.fingerprint == "deleted")
        .map(|(p, _)| p.clone())
        .collect();
    let mut prior_definitions: BTreeMap<&[String; 2], Vec<&str>> = BTreeMap::new();
    for (id, module) in &old.modules {
        prior_definitions
            .entry(&module.definition)
            .or_default()
            .push(id);
    }
    for (link, historical) in now.links.iter().map(|l| (l, false)).chain(
        old.links
            .iter()
            .filter(|l| files_deleted.contains(&l.path))
            .map(|l| (l, true)),
    ) {
        let Some(file) = report.files.get(&link.path) else {
            continue;
        };
        let changed_line = link.line.filter(|line| file.touched_anchors.contains(line));
        let mentioned = link
            .symbol
            .as_ref()
            .is_some_and(|symbol| file.mentioned_symbols.contains(symbol));
        let definitions = if historical {
            &prior_definitions
        } else {
            &definitions
        };
        let instances = link.occurrence.as_deref().into_iter().chain(
            link.definition
                .as_ref()
                .and_then(|d| definitions.get(d))
                .into_iter()
                .flatten()
                .copied(),
        );
        for id in instances {
            let mut owner = id;
            while !now.modules.contains_key(owner) {
                let Some(parent) = old.modules.get(owner).and_then(|m| m.parent.as_deref()) else {
                    break;
                };
                owner = parent;
            }
            if !now.modules.contains_key(owner) {
                continue;
            }
            memberships += 1;
            ensure!(
                memberships <= MAX_MEMBERSHIPS,
                "Too many changed file-to-module links to display"
            );
            let facts = report
                .changes_for(owner)
                .files
                .entry(link.path.clone())
                .or_default();
            facts.insert(link.role.clone());
            if let Some(symbol) = &link.symbol {
                if mentioned {
                    facts.insert(format!("Changed lines mention {symbol}"));
                }
                if let Some(line) = changed_line {
                    facts.insert(format!("Changed anchor for {symbol} (line {line})"));
                }
                facts.insert(match link.line {
                    Some(line) => format!("linked symbol {symbol} (line {line})"),
                    None => format!("linked symbol {symbol}"),
                });
            }
            if let Some(contact) = &link.contact {
                contacts.insert((id, contact.as_str()));
            }
            if let Some(relation) = &link.relation {
                relations.insert((id, relation.as_str()));
            }
            report.unmapped.remove(&link.path);
        }
    }
    let mut structural = BTreeSet::new();
    let mut link_owners = BTreeSet::new();
    let root = now
        .modules
        .iter()
        .find(|(_, m)| m.parent.is_none())
        .map(|(id, _)| id.as_str());
    for (id, module) in &now.modules {
        match old.modules.get(id) {
            None => {
                let change = report.changes_for(id);
                change.added = true;
                change
                    .design
                    .insert(format!("Added module {}", module.label));
                change.signatures.extend([
                    module.contacts.clone(),
                    module.extra_contacts.clone(),
                    module.presentation.clone(),
                ]);
                if module.declared {
                    link_owners.insert(id.as_str());
                } else {
                    structural.insert(id.as_str());
                }
            }
            Some(before) if before != module => {
                let change = report.changes_for(id);
                if before.label != module.label
                    || before.definition != module.definition
                    || before.parent != module.parent
                    || before.declared != module.declared
                {
                    change.design.insert(format!(
                        "Module changed from {} ({}) to {} ({})",
                        before.label,
                        before.definition.join("@"),
                        module.label,
                        module.definition.join("@")
                    ));
                }
                if before.contacts != module.contacts
                    || before.extra_contacts != module.extra_contacts
                {
                    change
                        .design
                        .insert("Changed module contacts or capabilities".into());
                }
                if before.display != module.display || before.presentation != module.presentation {
                    change.design.insert("Changed module presentation".into());
                }
                change.signatures.extend([
                    module.contacts.clone(),
                    module.extra_contacts.clone(),
                    module.presentation.clone(),
                ]);
                if module.declared
                    || before.declared
                    || before.extra_contacts != module.extra_contacts
                {
                    link_owners.insert(id.as_str());
                }
                if !module.declared
                    && (before.label != module.label
                        || before.definition != module.definition
                        || before.contacts != module.contacts
                        || before.presentation != module.presentation
                        || before.display != module.display)
                {
                    structural.insert(id.as_str());
                }
            }
            _ => {}
        }
    }
    let survivor = |id: &str| {
        let mut at = old.modules.get_key_value(id);
        while let Some((id, module)) = at {
            if let Some((id, _)) = now.modules.get_key_value(id) {
                return Some(id.as_str());
            }
            at = module
                .parent
                .as_ref()
                .and_then(|parent| old.modules.get_key_value(parent));
        }
        root
    };
    for (id, module) in &old.modules {
        if !now.modules.contains_key(id)
            && let Some(parent) = survivor(id)
        {
            report
                .changes_for(parent)
                .removed
                .insert(format!("{} ({id})", module.label));
            report
                .changes_for(parent)
                .design
                .insert(format!("Removed module {} ({id})", module.label));
            if module.declared {
                link_owners.insert(parent);
            } else {
                structural.insert(parent);
            }
        }
    }
    let index_edges = |map: &ReviewMap| -> BTreeMap<(String, String), usize> {
        map.edges
            .iter()
            .enumerate()
            .map(|(i, e)| ((e.owner.clone(), e.relation.clone()), i))
            .collect()
    };
    let previous = index_edges(old);
    let current = index_edges(now);
    let mut changed_edges = Vec::new();
    for (edge, removed) in now.edges.iter().map(|e| (e, false)).chain(
        old.edges
            .iter()
            .filter(|e| !current.contains_key(&(e.owner.clone(), e.relation.clone())))
            .map(|e| (e, true)),
    ) {
        let before = previous
            .get(&(edge.owner.clone(), edge.relation.clone()))
            .map(|i| &old.edges[*i]);
        let change = if removed {
            Some("Removed")
        } else if before.is_none() {
            Some("Added")
        } else if before != Some(edge) {
            Some("Changed")
        } else {
            None
        };
        if !removed && change.is_some() {
            changed_edges.push(edge);
        }
        if let Some(action) = change {
            let owner = now
                .modules
                .get_key_value(&edge.owner)
                .map(|(k, _)| k.as_str())
                .or_else(|| survivor(&edge.owner));
            if let Some(id) = owner {
                let [a, b] = &edge.ends;
                if removed {
                    report.changes_for(id).removed.insert(format!(
                        "{} ({} to {})",
                        edge.relation, a.instance, b.instance
                    ));
                }
                report.changes_for(id).design.insert(format!(
                    "{action} {} {} ({}:{} to {}:{})",
                    edge.kind, edge.relation, a.instance, a.contact, b.instance, b.contact
                ));
                report
                    .changes_for(id)
                    .signatures
                    .insert(digest(&serde_json::to_vec(edge)?));
                let other = if removed { now } else { old };
                let disputed = other
                    .disputed_relations
                    .get(&(edge.owner.clone(), edge.relation.clone()));
                if edge.declared || disputed.is_some() {
                    link_owners.insert(id);
                }
                if !edge.declared && disputed.is_none_or(|revision| revision != &edge.metadata) {
                    structural.insert(id);
                    if let Some(revision) = disputed {
                        report.changes_for(id).signatures.insert(revision.clone());
                    }
                }
            }
        }
    }
    let current_links: BTreeSet<_> = now.links.iter().collect();
    let base_links: BTreeSet<_> = old.links.iter().collect();
    for (link, removed) in current_links
        .difference(&base_links)
        .map(|l| (*l, false))
        .chain(base_links.difference(&current_links).map(|l| (*l, true)))
    {
        let definitions = if removed {
            &prior_definitions
        } else {
            &definitions
        };
        for id in link.occurrence.as_deref().into_iter().chain(
            link.definition
                .as_ref()
                .and_then(|d| definitions.get(d))
                .into_iter()
                .flatten()
                .copied(),
        ) {
            let Some(owner) = now
                .modules
                .get_key_value(id)
                .map(|(id, _)| id.as_str())
                .or_else(|| survivor(id))
            else {
                continue;
            };
            memberships += 1;
            ensure!(
                memberships <= MAX_MEMBERSHIPS,
                "Too many changed file-to-module links to display"
            );
            let action = if removed { "Removed" } else { "Added" };
            let subject = link
                .contact
                .as_deref()
                .or(link.relation.as_deref())
                .unwrap_or(id);
            let anchor = link.symbol.as_deref().unwrap_or("");
            report.changes_for(owner).design.insert(
                format!(
                    "{action} {} link on {subject} to {} {anchor} {}",
                    link.role,
                    link.path,
                    link.line.map(|l| l.to_string()).unwrap_or_default()
                )
                .trim_end()
                .to_string(),
            );
            link_owners.insert(owner);
        }
    }
    if design_paths
        .first()
        .is_some_and(|p| !report.files.contains_key(p))
        && design_paths
            .get(1)
            .is_some_and(|p| report.files.contains_key(p))
    {
        link_owners.extend(structural.iter().copied());
    }
    let mut attach = |path: Option<&String>, owners: &BTreeSet<&str>, role: &str| {
        let Some(path) = path.filter(|p| report.files.contains_key(*p)) else {
            return;
        };
        for id in owners {
            report
                .changes_for(id)
                .files
                .entry(path.clone())
                .or_default()
                .insert(role.into());
            report.unmapped.remove(path);
        }
    };
    attach(design_paths.first(), &structural, "system design");
    attach(design_paths.get(1), &link_owners, "system links");
    if !structural.is_empty() || !link_owners.is_empty() {
        let before = &review_layout(old).tangles;
        let current = &review_layout(now).tangles;
        for (id, &(against, cycles)) in current {
            let (prior_against, prior_cycles) = before.get(id).copied().unwrap_or_default();
            if against != prior_against {
                report.changes_for(id).design.insert(format!(
                    "Flows against tier order: {prior_against} to {against}"
                ));
            }
            if cycles != prior_cycles {
                report.changes_for(id).design.insert(format!(
                    "Flow edges breaking cycles: {prior_cycles} to {cycles}"
                ));
            }
        }
    }
    for (id, change) in &mut report.modules {
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(
            &change.files,
            &change.design,
            &change.signatures,
        ))?);
        change.linked_tests_changed = change
            .files
            .values()
            .filter(|roles| roles.contains("tests"))
            .count();
        change.readable = change
            .files
            .keys()
            .all(|path| report.files[path].error.is_none());
        for (path, roles) in &change.files {
            if roles
                .iter()
                .any(|role| role != "system design" && role != "system links")
            {
                hash.update(report.files[path].fingerprint.as_bytes());
            }
        }
        change.fingerprint = format!("{:x}", hash.finalize());
        if let Some(entry) = report.annotations.get(id).filter(|e| {
            change.readable && e.base == report.base && e.fingerprint == change.fingerprint
        }) {
            change.note.clone_from(&entry.note);
            change.reviewed = entry.reviewed;
            report.reviewed += usize::from(entry.reviewed);
        }
    }
    // A wire can have separate reviews for the diagram, relation and endpoint files.
    // Combine their markers only after validating each review against this comparison.
    let pending = |id: &str| !report.modules.get(id).is_some_and(|change| change.reviewed);
    contacts.retain(|(id, _)| pending(id));
    relations.retain(|(id, _)| pending(id));
    changed_edges.retain(|edge| pending(&edge.owner));
    for edge in changed_edges {
        report.mark_edge(edge, true);
    }
    if !contacts.is_empty() || !relations.is_empty() {
        for edge in &now.edges {
            if relations.contains(&(edge.owner.as_str(), edge.relation.as_str()))
                || edge.ends.iter().any(|end| contacts.contains(&(end.instance.as_str(), end.contact.as_str())))
            {
                report.mark_edge(edge, false);
            }
        }
    }
    report.order = review_layout(now)
        .order
        .iter()
        .filter(|id| report.modules.contains_key(*id))
        .cloned()
        .collect();
    Ok(report)
}
