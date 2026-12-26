// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// The operations Studio answers itself: the bench and the engineer's view.
/// Everything about the structure of the design goes to the design engine.
pub(crate) const BENCH_OPERATIONS: [&str; 4] = ["instruments", "bindings", "test_points", "observations"];

impl SystemGraphView {
    pub(crate) fn query(&self, operation: &str, offset: usize, limit: usize, cx: &App) -> Result<Value> {
        ensure!(
            (1..=64).contains(&limit),
            "Choose a page size between 1 and 64"
        );
        match operation {
            "observations" => self.bench.read(cx).state().observation_page(offset, limit),
            "test_points" => self.test_point_page(offset, limit),
            "instruments" => super::bench::instrument_page(
                self.bench.read(cx).state().devices(),
                json!({"scope": "workspace_bench"}),
                &super::bench::saved_instruments(&self.document.view),
                offset,
                limit,
            ),
            "bindings" => {
                let bindings = self.bindings();
                let rows = bindings
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(binding_description)
                    .collect();
                page(json!({"scope": "workspace_bench"}), rows, bindings.len(), offset)
            }
            _ => anyhow::bail!("Unknown bench query. Ask the design engine about the structure."),
        }
    }
}

pub(crate) fn page(
    mut result: Value,
    rows: Vec<Value>,
    total: usize,
    offset: usize,
) -> Result<Value> {
    result["rows"] = json!(rows);
    result["total"] = json!(total);
    result["next_offset"] = json!(offset.checked_add(rows.len()).filter(|end| *end < total));
    ensure!(
        serde_json::to_vec(&result)?.len() <= 32000,
        "Response exceeds 32 KB. Reduce the page size."
    );
    Ok(result)
}

impl SystemGraphView {
    /// A view node the agent or automation names, as the recorded
    /// occurrence it sits in. Recorded ids come back unchanged.
    pub(crate) fn recorded_instance<'a>(&'a self, id: &'a str) -> &'a str {
        self.topology.latest().recorded_occurrence(id)
    }

    /// The sidecar, its write state and what of it applies to the graph.
    /// Only the hidden automation hook asks for it.
    #[cfg(feature = "automation")]
    pub(crate) fn view_overlay_report(&self) -> Result<Value> {
        let assembly = self
            .assembly
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No assembly loaded"))?;
        let state = if !self.document.view_writable() {
            "off"
        } else if self.document.view_conflict {
            "conflict"
        } else {
            "writable"
        };
        let mut report = view_report_json(&self.document.view, assembly);
        report["path"] = json!(self.document.view_path());
        report["state"] = json!(state);
        Ok(report)
    }
}

#[cfg(feature = "automation")]
fn view_report_json(view: &view_file::ViewFile, assembly: &Assembly) -> Value {
    let resolved = view_file::resolve(view, assembly);
    let mut hidden: Vec<&String> = resolved.hidden.iter().collect();
    hidden.sort();
    json!({
        "aliases": resolved.aliases.iter().map(|(id, name)| json!({"occurrence": id, "name": name})).collect::<Vec<_>>(),
        "groups": resolved.groups.iter().map(|group| json!({
            "id": view_file::group_node(&group.key),
            "name": group.name,
            "in": group.parent,
            "members": group.members,
        })).collect::<Vec<_>>(),
        "hidden": hidden,
        "diagrams": view_file::diagrams(view, assembly).0.iter().map(|diagram| json!({
            "id": diagram.id,
            "label": diagram.label,
            "subject": diagram.subject,
            "files": diagram.sources.iter().map(|source| &source.path).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "issues": resolved.issues.iter().map(|issue| json!({
            "section": format!("{:?}", issue.entry.section).to_lowercase(),
            "index": issue.entry.index,
            "member": issue.entry.member,
            "text": issue.text,
        })).collect::<Vec<_>>(),
    })
}

/// The most a reply to the agent holds, as `page` enforces for Studio's own pages.
const REPLY_LIMIT: usize = 32000;
/// Test points listed in a context reply; the rest are counted.
const CONTEXT_TEST_POINTS: usize = 16;
pub(crate) const NO_DESIGN: &str =
    "No system design is open. Open one with bkpt_system operation open, or with Open design in System Graph.";

/// What Studio adds to the design engine's answer: the engineer's view file
/// and the recorded graph it resolves against, as they were when the query
/// started.
#[derive(Clone)]
pub(crate) struct ViewAnnotation {
    view: Arc<view_file::ViewFile>,
    assembly: Option<Arc<Assembly>>,
}

/// A link the agent proposes, checked against the open design, with what
/// the engineer is asked and the design and project folder it was checked
/// in. Its target is checked on disk by `links_file::planned_target`
/// before the engineer is asked.
#[derive(Clone, Debug)]
pub(crate) struct PlannedLink {
    pub(crate) request: links_file::LinkRequest,
    pub(crate) basis: String,
    pub(crate) design: std::path::PathBuf,
    pub(crate) design_sha256: String,
    pub(crate) root: std::path::PathBuf,
    /// The approval title: fixed words only, never text the agent wrote.
    pub(crate) question: String,
    /// The stored strings, one per line, shown as literal text.
    pub(crate) details: String,
}

pub(crate) const LINK_QUESTION: &str = "Record this link the agent proposes? It stays unreviewed until you accept it.";
pub(crate) const IMPORT_QUESTION: &str =
    "Record these links the agent read in a project file? They stay unreviewed until you accept them.";
/// Links and dropped entries an import approval lists; the rest are counted.
const APPROVAL_LINES: usize = 12;

/// One link of an import as the agent gives it, before it is checked.
#[derive(Clone, Debug)]
pub(crate) struct ImportEntry {
    pub(crate) instance: String,
    pub(crate) contact: Option<String>,
    pub(crate) path: String,
    pub(crate) symbol: Option<String>,
    pub(crate) role: String,
    pub(crate) locator: String,
}

/// An import checked against the open design on the UI thread, still to
/// be checked against the disk by `plan`.
pub(crate) struct ScreenedImport {
    source: String,
    kept: links_file::Numbered,
    dropped: Vec<links_file::Dropped>,
    /// The engineer's name for each occurrence the kept entries name.
    labels: HashMap<String, String>,
    design: std::path::PathBuf,
    design_sha256: String,
    root: std::path::PathBuf,
}

/// An import checked against the design and the disk, with what the
/// engineer is asked before it is written.
#[derive(Clone, Debug)]
pub(crate) struct PlannedImport {
    pub(crate) plan: links_file::ImportPlan,
    pub(crate) design: std::path::PathBuf,
    pub(crate) design_sha256: String,
    pub(crate) root: std::path::PathBuf,
    /// The approval title: fixed words only, never text the agent wrote.
    pub(crate) question: String,
    /// The source, its digest, the counts and the first entries, shown as
    /// literal text.
    pub(crate) details: String,
}

impl ScreenedImport {
    /// Checks the source, the linked files and the links file. Reads the
    /// disk, so run it off the UI thread. Refused when no entry is left.
    pub(crate) fn plan(self) -> Result<PlannedImport> {
        let plan = links_file::plan_import(&self.design, &self.root, self.source, self.kept, self.dropped)?;
        if plan.items.is_empty() {
            let reasons: Vec<String> = plan
                .dropped
                .iter()
                .take(APPROVAL_LINES)
                .map(|dropped| format!("entry {}: {}", dropped.entry, dropped.reason))
                .collect();
            anyhow::bail!("No link of this import can be recorded. Nothing was asked or written. {}", reasons.join("; "));
        }
        let links = view_file::file_name(&links_file::links_path(&self.design));
        let details = import_details(&plan, &self.labels, &links);
        Ok(PlannedImport {
            plan,
            design: self.design,
            design_sha256: self.design_sha256,
            root: self.root,
            question: IMPORT_QUESTION.to_owned(),
            details,
        })
    }
}

/// The approval body of an import: the source and its digest, how many
/// links and modules, the first links, and what was dropped and why.
pub(crate) fn import_details(plan: &links_file::ImportPlan, labels: &HashMap<String, String>, links_file: &str) -> String {
    let modules: HashSet<&str> = plan.items.iter().map(|(_, item)| item.request.occurrence.as_str()).collect();
    let mut lines: Vec<(String, String)> = vec![
        ("source".into(), plan.source.clone()),
        ("sha256".into(), plan.source_sha256.clone()),
        ("links".into(), format!("{} to record, {} dropped", plan.items.len(), plan.dropped.len())),
        ("modules".into(), modules.len().to_string()),
        ("links file".into(), links_file.to_owned()),
    ];
    // Every entry is counted under its folder, so none is recorded unseen
    // when only the first ones are listed below.
    let mut folders: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (_, item) in &plan.items {
        let folder = item.request.path.rsplit_once('/').map_or("(project folder)", |(folder, _)| folder);
        *folders.entry(folder).or_default() += 1;
    }
    lines.extend(folders.into_iter().map(|(folder, count)| (format!("in {folder}"), count.to_string())));
    for (entry, item) in plan.items.iter().take(APPROVAL_LINES) {
        let request = &item.request;
        let module = match labels.get(&request.occurrence) {
            Some(label) => format!("{label} ({})", request.occurrence),
            None => request.occurrence.clone(),
        };
        let subject = match &request.contact {
            Some(contact) => format!("{module} {contact}"),
            None => module,
        };
        let target = match &request.symbol {
            Some(symbol) => format!("{} {symbol}", request.path),
            None => request.path.clone(),
        };
        lines.push((
            format!("entry {entry}"),
            format!("{subject}: {target}, {}, stated at {}", request.role, item.locator),
        ));
    }
    if plan.items.len() > APPROVAL_LINES {
        lines.push(("more links".into(), format!("{} not listed", plan.items.len() - APPROVAL_LINES)));
    }
    for dropped in plan.dropped.iter().take(APPROVAL_LINES) {
        lines.push((format!("dropped entry {}", dropped.entry), dropped.reason.to_string()));
    }
    if plan.dropped.len() > APPROVAL_LINES {
        lines.push(("more dropped".into(), format!("{} not listed", plan.dropped.len() - APPROVAL_LINES)));
    }
    literal_block(&lines.iter().map(|(field, value)| (field.as_str(), value.as_str())).collect::<Vec<_>>())
}
pub(crate) const EDIT_QUESTION: &str = "Record this hand edit the agent proposes? It stays a proposal until you accept it.";

/// A hand edit the agent proposes, checked against the open design, with
/// what the engineer is asked.
#[derive(Clone, Debug)]
pub(crate) struct PlannedEdit {
    pub(crate) op: super::declared::EditOp,
    pub(crate) basis: String,
    pub(crate) design: std::path::PathBuf,
    pub(crate) design_sha256: String,
    /// The project folder the links file is written in.
    pub(crate) root: std::path::PathBuf,
    pub(crate) graph: super::declared::Graph,
    /// The approval title: fixed words only, never text the agent wrote.
    pub(crate) question: String,
    /// The stored strings, one per line, shown as literal text.
    pub(crate) details: String,
}

/// What the agent asks to add or dispute, before it is checked.
#[derive(Clone, Debug, Default)]
pub(crate) struct EditRequest {
    /// module, point, connect or dispute.
    pub(crate) kind: String,
    pub(crate) instance: Option<String>,
    pub(crate) contact: Option<String>,
    pub(crate) label: Option<String>,
    pub(crate) point: Option<String>,
    pub(crate) probe: Option<bool>,
    pub(crate) peer: Option<String>,
    pub(crate) peer_contact: Option<String>,
    pub(crate) meaning: Option<String>,
    pub(crate) relation: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) basis: String,
}

/// Text shown to the engineer exactly as stored: anything that could break
/// the line or turn the direction of the text is replaced.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() || links_file::is_direction_control(character) {
                '\u{FFFD}'
            } else {
                character
            }
        })
        .collect()
}

/// `field: value` lines in a fenced block, so the approval shows them as
/// literal text and never as Markdown. The fence is longer than any run of
/// backticks in the values.
pub(crate) fn literal_block(lines: &[(&str, &str)]) -> String {
    let body = lines
        .iter()
        .map(|(field, value)| format!("{field}: {}", one_line(value)))
        .collect::<Vec<_>>()
        .join("\n");
    let mut longest = 0;
    let mut run = 0;
    for character in body.chars() {
        run = if character == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}text\n{body}\n{fence}")
}

/// An older engine selected under Setup > Tools > BKPT Tools rejects the context
/// operation or its options. Say what to do about it.
pub(crate) fn engine_without_context(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("invalid value 'context'")
        || message.contains("unexpected argument")
            && ["'--root", "'--links", "'--peer", "'--section", "'--function"]
                .iter()
                .any(|flag| message.contains(flag))
}

/// Why an occurrence the picture draws is not in the engine's answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotBuilt {
    /// Kept or added as planned: answered only when asked with `planned`.
    Planned,
    /// A suggestion of an open batch, held only in Studio's memory.
    Suggested,
}

/// The engine's "unknown occurrence" for an occurrence the picture draws
/// as planned or suggested, said as what it is and how to ask about it.
pub(crate) fn unknown_explained(message: &str, asked: &[(String, NotBuilt)], planned: bool) -> Option<String> {
    let named: Vec<&str> = message
        .split("unknown occurrence ")
        .skip(1)
        .filter_map(|rest| rest.split(|character: char| character.is_whitespace() || character == ',' || character == ';').next())
        .map(|word| word.trim_end_matches(['.', '"', '\'']).trim_start_matches(['"', '\'']))
        .collect();
    let (id, why) = asked.iter().find(|(id, _)| named.contains(&id.as_str()))?;
    Some(match why {
        NotBuilt::Suggested => format!(
            "{id} is a suggestion of an open batch, not saved in the design, so the engine never answers about it. Read its batch with draft_read; it becomes a planned element only when the engineer keeps it."
        ),
        NotBuilt::Planned if planned => return None,
        NotBuilt::Planned => format!(
            "{id} is planned: it does not exist yet, so answers about what exists leave it out. Ask again with planned: true to include planned elements, flagged."
        ),
    })
}

pub(crate) const STILL_OPENING: &str = "The workspace graph is still opening. Try again.";
/// How long an agent query waits for the workspace graph to open.
pub(crate) const OPENING_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// What an agent query does while System Graph opens the
/// workspace graph: until that finishes, a portable design may be about to
/// appear, so no answer about its absence is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Readiness {
    Ready,
    Wait,
    StillOpening,
}

pub(crate) fn readiness(opening_workspace: bool, busy: bool, waited_out: bool) -> Readiness {
    match (opening_workspace || busy, waited_out) {
        (false, _) => Readiness::Ready,
        (true, false) => Readiness::Wait,
        (true, true) => Readiness::StillOpening,
    }
}

/// The engineer's names and groups of the open view, for finding the
/// occurrence a name means without resolving the view each time.
pub(crate) struct EngineerNames {
    aliases: Vec<(String, String)>,
    groups: Vec<(String, String)>,
    occurrences: HashSet<String>,
}

/// Names in a single batch. A name shared by different occurrences stays ambiguous.
#[derive(Default)]
struct ImportNames<'a>(HashMap<String, Option<&'a str>>);

impl<'a> ImportNames<'a> {
    fn insert(&mut self, name: &str, occurrence: &'a str) {
        if !name.is_empty() {
            self.0.entry(name.to_lowercase())
                .and_modify(|found| {
                    if *found != Some(occurrence) {
                        *found = None;
                    }
                })
                .or_insert(Some(occurrence));
        }
    }

    fn recorded(assembly: &'a Assembly) -> Self {
        let scenes: HashMap<_, _> = assembly.scenes.iter().map(|s| (s.id.as_str(), s)).collect();
        let definitions: HashMap<_, _> = assembly.instances.iter()
            .map(|i| (i.id.as_str(), i.definition.as_str())).collect();
        let slots: HashMap<_, _> = assembly.scenes.iter().flat_map(|scene| {
            scene.parts.iter().map(move |part| ((scene.id.as_str(), part.id.as_str()), part.label.as_str()))
        }).collect();
        let mut names = Self::default();
        for instance in &assembly.instances {
            let id = instance.id.as_str();
            names.insert(id, id);
            names.insert(id.rsplit('/').next().unwrap_or(id), id);
            let definition = instance.kind().split_once('@').map_or(instance.kind(), |(id, _)| id);
            names.insert(definition, id);
            let mut label = scenes.get(instance.definition.as_str()).map(|s| s.name.as_str());
            if let Some(mount) = instance.mount.as_deref() {
                names.insert(mount, id);
                if let Some(parent) = instance.parent.as_deref().and_then(|p| definitions.get(p))
                    && let Some(slot_label) = slots.get(&(*parent, mount))
                {
                    label = Some(slot_label);
                }
            }
            if let Some(label) = label {
                names.insert(label, id);
            }
        }
        names
    }
}

impl EngineerNames {
    pub(crate) fn find(&self, given: &str) -> Option<NamedOccurrence> {
        by_engineer_name(given, |id| self.occurrences.contains(id), &self.aliases, &self.groups)
    }
}

/// An occurrence found by a name the engineer gave it in the view file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NamedOccurrence {
    pub(crate) instance: String,
    /// `engineer_name` or `group_name`.
    pub(crate) matched: &'static str,
}

/// The occurrence an agent means by `given` when it is exactly, ignoring
/// case, an engineer's name for one occurrence or the name of a group (a
/// group stands for the occurrence it sits in). An occurrence id stays
/// itself, and anything else goes to the design engine as written.
/// `aliases` are `(occurrence, name)`; `groups` are `(name, parent)`.
pub(crate) fn by_engineer_name(
    given: &str,
    is_occurrence: impl Fn(&str) -> bool,
    aliases: &[(String, String)],
    groups: &[(String, String)],
) -> Option<NamedOccurrence> {
    let wanted = given.trim().to_lowercase();
    if wanted.is_empty() || is_occurrence(given) {
        return None;
    }
    let one = |found: Vec<&String>| -> Option<String> {
        let first = found.first()?;
        found.iter().all(|other| other == first).then(|| (*first).clone())
    };
    let named: Vec<&String> = aliases
        .iter()
        .filter(|(_, name)| name.to_lowercase() == wanted)
        .map(|(occurrence, _)| occurrence)
        .collect();
    if !named.is_empty() {
        // Two occurrences with the same name: the engine's candidates
        // explain it better than a guess.
        return one(named).map(|instance| NamedOccurrence { instance, matched: "engineer_name" });
    }
    let grouped: Vec<&String> = groups
        .iter()
        .filter(|(name, _)| name.to_lowercase() == wanted)
        .map(|(_, parent)| parent)
        .collect();
    one(grouped).map(|instance| NamedOccurrence { instance, matched: "group_name" })
}

pub(crate) const UPDATE_TOOLKIT: &str = "The design engine of the selected BKPT Toolkit has no context operation. Update BKPT Toolkit, or clear the BKPT override under Setup > Tools > BKPT Tools so Studio uses its own engine.";

/// One portable design engine query, prepared from the open design on the
/// UI thread and run off it. The agent's `bkpt_system` and the detail pane
/// both run their queries through it, so they show the same facts.
#[derive(Clone)]
pub(crate) struct EngineQuery {
    args: Vec<String>,
    source: Arc<str>,
    links: Option<std::path::PathBuf>,
    annotation: ViewAnnotation,
    operation: String,
    name: Option<String>,
    first_page: bool,
    /// What Studio matched by an engineer's name before asking the engine.
    resolved: serde_json::Map<String, Value>,
}

impl EngineQuery {
    pub(crate) fn resolved_by_name(&mut self, field: &str, given: &str, named: &NamedOccurrence) {
        self.resolved.insert(
            field.to_owned(),
            json!({"given": given, "matched": named.matched, "instance": named.instance}),
        );
    }

    /// Asks with planned hand edits included, flagged. Only for what Studio
    /// shows; operational answers never include them.
    pub(crate) fn including_planned(mut self) -> Self {
        self.args.push("--planned".into());
        self
    }

    /// Runs the engine and adds the engineer's view. Reads the disk, so
    /// run it on a background thread.
    pub(crate) async fn run(self) -> Result<Value> {
        let mut args = self.args;
        if let Some(links) = self.links.filter(|links| links.is_file()) {
            args.push(format!("--links={}", links.display()));
        }
        let bytes = match super::system_engine(&args, &self.source).await {
            Ok(bytes) => bytes,
            Err(error) if self.operation == "context" && engine_without_context(&format!("{error:#}")) => {
                anyhow::bail!(UPDATE_TOOLKIT)
            }
            Err(error) => return Err(error),
        };
        let mut reply = annotate_reply(
            &self.operation,
            serde_json::from_slice(&bytes)?,
            &self.annotation,
            self.name.as_deref(),
            self.first_page,
        )?;
        if !self.resolved.is_empty() {
            if !reply.get("resolved").is_some_and(Value::is_object) {
                reply["resolved"] = json!({});
            }
            for (field, matched) in self.resolved {
                reply["resolved"][field] = matched;
            }
        }
        Ok(reply)
    }
}

impl SystemGraphView {
    pub(crate) fn engine_query(
        &self,
        source: Arc<str>,
        operation: &str,
        instance: Option<&str>,
        contact: Option<&str>,
        limit: usize,
        options: crate::SystemQueryOptions,
        cx: &App,
    ) -> EngineQuery {
        let peer = options.peer.as_deref().map(|id| self.recorded_instance(id));
        let mut args = vec!["query".into(), operation.into(), format!("--limit={limit}")];
        for (key, value) in [
            ("instance", instance),
            ("contact", contact),
            ("name", options.name.as_deref()),
            ("meaning", options.meaning.as_deref()),
            ("cursor", options.cursor.as_deref()),
            ("peer", peer),
            ("section", options.section.as_deref()),
            ("function", options.function.as_deref()),
        ] {
            if let Some(value) = value {
                args.push(format!("--{key}={value}"));
            }
        }
        if options.exploratory {
            args.push("--exploratory".into());
        }
        if options.planned {
            args.push("--planned".into());
        }
        // The engine reads the design from stdin, so it cannot find the
        // links file beside it on its own. Every query reads it, so the
        // agent sees the hand edits the picture draws. A remote project has
        // no links file on this machine to read.
        let local = self.project.read(cx).is_local();
        let links = self
            .design_identity()
            .filter(|_| local)
            .map(|(design, _)| links_file::links_path(&design));
        let root = if operation == "context" { self.design_root(cx) } else { None };
        if let Some(root) = root {
            args.push(format!("--root={}", root.display()));
        }
        EngineQuery {
            args,
            source,
            links,
            annotation: self.view_annotation(),
            operation: operation.to_owned(),
            name: options.name,
            first_page: options.cursor.is_none(),
            resolved: serde_json::Map::new(),
        }
    }

    /// Whether the picture draws occurrence `id` as planned or as a
    /// suggestion; `None` when it is built or not drawn.
    pub(crate) fn not_built(&self, id: &str) -> Option<NotBuilt> {
        let instance = self.assembly.as_ref()?.instances.iter().find(|instance| instance.id == id)?;
        if instance.draft {
            Some(NotBuilt::Suggested)
        } else if !instance.operational() {
            Some(NotBuilt::Planned)
        } else {
            None
        }
    }

    /// Whether the workspace graph is opening.
    pub(crate) fn graph_opening(&self) -> (bool, bool) {
        (self.document.opening_workspace, self.document.busy())
    }

    /// The occurrence the engineer named `given` in the view file, if any.
    pub(crate) fn named_occurrence(&self, given: &str) -> Option<NamedOccurrence> {
        self.engineer_names()?.find(given)
    }

    /// The engineer's names and groups, resolved once for many lookups.
    pub(crate) fn engineer_names(&self) -> Option<EngineerNames> {
        let assembly = self.assembly.clone()?;
        let resolved = view_file::resolve(&self.document.view, &assembly);
        let groups = resolved
            .groups
            .iter()
            .map(|group| (group.name.clone(), group.parent.clone()))
            .collect();
        let occurrences = assembly.instances.iter().map(|instance| instance.id.clone()).collect();
        Some(EngineerNames { aliases: resolved.aliases, groups, occurrences })
    }

    pub(crate) fn view_annotation(&self) -> ViewAnnotation {
        ViewAnnotation {
            view: self.document.view.clone(),
            assembly: self.assembly.clone(),
        }
    }

    /// The open graph's file and the digest of its saved bytes.
    pub(crate) fn design_identity(&self) -> Option<(std::path::PathBuf, String)> {
        self.document
            .source_identity()
            .map(|(path, hash)| (path.to_path_buf(), hash.to_owned()))
    }

    /// Checks a hand edit the agent proposes against the open design by the
    /// rules the engine applies. Names resolve as for queries.
    pub(crate) fn plan_edit(&self, request: EditRequest, cx: &App) -> Result<PlannedEdit> {
        use super::declared::{Author, EditOp, End, Graph, Kind};
        ensure!(self.portable_source().is_some(), NO_DESIGN);
        if let Some(blocker) = self.links_blocker(cx) {
            anyhow::bail!(blocker);
        }
        let (design, design_sha256) = self.design_identity().ok_or_else(|| anyhow::anyhow!(NO_DESIGN))?;
        let root = self
            .design_root(cx)
            .ok_or_else(|| anyhow::anyhow!(super::OUTSIDE_PROJECT))?;
        let assembly = self
            .assembly
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No design is open"))?;
        let occurrence = |given: Option<&String>, what: &str| -> Result<String> {
            let given = given.ok_or_else(|| anyhow::anyhow!("edit_propose needs {what}"))?;
            Ok(match self.named_occurrence(given) {
                Some(named) => named.instance,
                None => self.recorded_instance(given).to_owned(),
            })
        };
        let text = |value: Option<&String>, what: &str| -> Result<String> {
            value.cloned().ok_or_else(|| anyhow::anyhow!("edit_propose needs {what}"))
        };
        let op = match request.kind.as_str() {
            "module" => EditOp::AddModule {
                parent: occurrence(request.instance.as_ref(), "instance: the module it goes in")?,
                label: text(request.label.as_ref(), "label: the module's name")?,
                point: request.point.clone(),
                planned: false,
                intent: None,
            },
            "point" => EditOp::AddPoint {
                occurrence: occurrence(request.instance.as_ref(), "instance: the module the point is on")?,
                label: text(request.label.as_ref(), "label: the point's name")?,
                probe: request.probe.unwrap_or(false),
                planned: false,
                intent: None,
            },
            "connect" => EditOp::Connect {
                from: End {
                    occurrence: occurrence(request.instance.as_ref(), "instance: where the wire starts")?,
                    contact: text(request.contact.as_ref(), "contact: the point it starts at")?,
                },
                to: End {
                    occurrence: occurrence(request.peer.as_ref(), "peer: where the wire ends")?,
                    contact: text(request.peer_contact.as_ref(), "peer_contact: the point it ends at")?,
                },
                kind: request
                    .meaning
                    .as_deref()
                    .map_or(Some(Kind::Wire), Kind::parse)
                    .ok_or_else(|| anyhow::anyhow!("meaning is continuity or functional_transfer"))?,
                planned: false,
                intent: None,
            },
            "dispute" => EditOp::Dispute {
                owner: occurrence(request.instance.as_ref(), "instance: the module that owns the recorded wire")?,
                relation: text(request.relation.as_ref(), "relation: the recorded wire's id")?,
                reason: text(request.reason.as_ref(), "reason: why the wire is not there")?,
            },
            other => anyhow::bail!("kind must be module, point, connect or dispute, not {other:?}"),
        };
        let graph = Graph::of(assembly);
        let author = Author::Agent { basis: request.basis.clone() };
        super::declared::apply(&links_file::LinksFile::default(), op.clone(), &author, &graph).map_err(anyhow::Error::msg)?;
        let basis = request.basis.trim().to_owned();
        let links = view_file::file_name(&links_file::links_path(&design));
        let mut lines: Vec<(&str, String)> = vec![("kind", request.kind.clone())];
        match &op {
            EditOp::AddModule { parent, label, point, .. } => {
                lines.push(("in", parent.clone()));
                lines.push(("name", label.clone()));
                lines.push(("first point", point.clone().unwrap_or_else(|| "none".into())));
            }
            EditOp::AddPoint { occurrence, label, probe, .. } => {
                lines.push(("on", occurrence.clone()));
                lines.push(("name", label.clone()));
                lines.push(("probe access", if *probe { "yes" } else { "no" }.into()));
            }
            EditOp::Connect { from, to, kind, .. } => {
                lines.push(("from", format!("{} {}", from.occurrence, from.contact)));
                lines.push(("to", format!("{} {}", to.occurrence, to.contact)));
                lines.push(("as", if *kind == Kind::Flow { "signal flow, one way" } else { "wire" }.into()));
            }
            EditOp::Dispute { owner, relation, reason } => {
                lines.push(("recorded wire", format!("{relation} in {owner}")));
                lines.push(("reason", reason.clone()));
            }
            _ => {}
        }
        lines.push(("basis", basis.clone()));
        lines.push(("links file", links));
        let details = literal_block(&lines.iter().map(|(field, value)| (*field, value.as_str())).collect::<Vec<_>>());
        Ok(PlannedEdit {
            op,
            basis,
            design,
            design_sha256,
            root,
            graph,
            question: EDIT_QUESTION.to_owned(),
            details,
        })
    }

    /// Checks a link the agent proposes against the open portable design:
    /// the occurrence (a view group stands for its layer, as for queries),
    /// its contact, and the form of the path, role, symbol and basis. The
    /// design must be saved inside an open local project folder, which is
    /// where its links file is written.
    pub(crate) fn plan_link(
        &self,
        instance: &str,
        contact: Option<String>,
        path: String,
        symbol: Option<String>,
        role: String,
        basis: String,
        cx: &App,
    ) -> Result<PlannedLink> {
        ensure!(self.portable_source().is_some(), NO_DESIGN);
        if let Some(blocker) = self.links_blocker(cx) {
            anyhow::bail!(blocker);
        }
        let (design, design_sha256) = self
            .design_identity()
            .ok_or_else(|| anyhow::anyhow!(NO_DESIGN))?;
        let root = self
            .design_root(cx)
            .ok_or_else(|| anyhow::anyhow!(super::OUTSIDE_PROJECT))?;
        let assembly = self
            .assembly
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No assembly loaded"))?;
        let occurrence = match self.named_occurrence(instance) {
            Some(named) => named.instance,
            None => self.recorded_instance(instance).to_owned(),
        };
        let scene = assembly.scene(&occurrence).ok_or_else(|| {
            anyhow::anyhow!("{instance} is not an occurrence of the open design. Use the instance ids bkpt_system reports.")
        })?;
        if let Some(contact) = &contact {
            ensure!(
                scene.contacts.iter().any(|candidate| candidate.id == *contact),
                "{occurrence} has no contact {contact} in the open design. Use the contact ids bkpt_system reports for it."
            );
        }
        // The engine holds a link to a planned element back without a word,
        // so the link is refused here with the reason instead.
        let instance = assembly.instances.iter().find(|candidate| candidate.id == occurrence);
        ensure!(
            instance.is_none_or(|instance| instance.operational()),
            "{occurrence} is planned or only suggested: it does not exist yet, so no file can be linked to it. The engineer marks it built first."
        );
        if let Some(contact) = &contact {
            let endpoint = Endpoint { instance: occurrence.clone(), contact: contact.clone() };
            ensure!(
                assembly.operational_contact(&endpoint),
                "{occurrence} {contact} is planned or only suggested: it does not exist yet, so no file can be linked to it. The engineer marks it built first."
            );
        }
        let request = links_file::LinkRequest {
            occurrence,
            contact,
            path,
            symbol,
            role,
            sha256: None,
        };
        links_file::checked_proposal(&request, &basis).map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        let basis = basis.trim().to_owned();
        let module = format!(
            "{} ({})",
            self.topology.latest().layer_label(&request.occurrence),
            request.occurrence
        );
        let links = view_file::file_name(&links_file::links_path(&design));
        let details = literal_block(&[
            ("module", &module),
            ("contact", request.contact.as_deref().unwrap_or("none")),
            ("path", &request.path),
            ("symbol", request.symbol.as_deref().unwrap_or("none")),
            ("role", &request.role),
            ("basis", &basis),
            ("links file", &links),
        ]);
        Ok(PlannedLink {
            request,
            basis,
            design,
            design_sha256,
            root,
            question: LINK_QUESTION.to_owned(),
            details,
        })
    }

    /// Checks every link of an import against the open portable design: its
    /// occurrence (names resolve as for queries), its contact, and the form
    /// of its path, role, symbol and locator. An entry that fails is
    /// dropped with its reason; the import itself is refused when it is
    /// empty, too long, or the design cannot have a links file.
    pub(crate) fn screen_import(&self, source: String, entries: Vec<ImportEntry>, cx: &App) -> Result<ScreenedImport> {
        ensure!(self.portable_source().is_some(), NO_DESIGN);
        if let Some(blocker) = self.links_blocker(cx) {
            anyhow::bail!(blocker);
        }
        ensure!(!entries.is_empty(), "links_import needs links: at least one entry");
        ensure!(
            entries.len() <= links_file::MAX_IMPORT,
            "links_import takes at most {} links. Split the import by section of the source.",
            links_file::MAX_IMPORT
        );
        let (design, design_sha256) = self.design_identity().ok_or_else(|| anyhow::anyhow!(NO_DESIGN))?;
        let root = self
            .design_root(cx)
            .ok_or_else(|| anyhow::anyhow!(super::OUTSIDE_PROJECT))?;
        let assembly = self
            .assembly
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No assembly loaded"))?;
        let graph = super::declared::Graph::of(assembly);
        let recorded = ImportNames::recorded(assembly);
        let names = self.engineer_names();
        let mut aliases = ImportNames::default();
        let mut groups = ImportNames::default();
        if let Some(names) = &names {
            for (id, name) in &names.aliases {
                aliases.insert(name, id);
            }
            for (name, parent) in &names.groups {
                groups.insert(name, parent);
            }
        }
        let mut ambiguous = HashSet::new();
        let items = entries
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let direct = self.recorded_instance(&entry.instance);
                let occurrence = if graph.has_occurrence(&entry.instance) {
                    entry.instance.clone()
                } else if direct != entry.instance {
                    direct.to_owned()
                } else {
                    let wanted = entry.instance.trim().to_lowercase();
                    match aliases.0.get(&wanted).or_else(|| groups.0.get(&wanted)).or_else(|| recorded.0.get(&wanted)) {
                        Some(Some(id)) => (*id).to_owned(),
                        Some(None) => {
                            ambiguous.insert(index + 1);
                            entry.instance
                        }
                        None => entry.instance,
                    }
                };
                links_file::ImportItem {
                    request: links_file::LinkRequest {
                        occurrence,
                        contact: entry.contact,
                        path: entry.path,
                        symbol: entry.symbol,
                        role: entry.role,
                        sha256: None,
                    },
                    locator: entry.locator,
                }
            })
            .collect();
        let (kept, mut dropped) = links_file::screen_import(items, &graph);
        for row in &mut dropped {
            if row.reason == links_file::DropReason::Instance && ambiguous.contains(&row.entry) {
                row.reason = links_file::DropReason::AmbiguousInstance;
            }
        }
        let topology = self.topology.latest();
        let labels = kept
            .iter()
            .map(|(_, item)| {
                let occurrence = item.request.occurrence.clone();
                let label = topology.layer_label(&occurrence).to_owned();
                (occurrence, label)
            })
            .collect();
        Ok(ScreenedImport { source, kept, dropped, labels, design, design_sha256, root })
    }
}

/// The engineer's names, groups and hidden items resolved against the graph,
/// with the parent of every occurrence.
struct ViewFacts<'a> {
    resolved: &'a view_file::Resolved,
    aliases: HashMap<&'a str, &'a str>,
    parents: HashMap<&'a str, &'a str>,
}

impl<'a> ViewFacts<'a> {
    fn new(resolved: &'a view_file::Resolved, assembly: &'a Assembly) -> Self {
        Self {
            resolved,
            aliases: resolved
                .aliases
                .iter()
                .map(|(id, name)| (id.as_str(), name.as_str()))
                .collect(),
            parents: assembly
                .instances
                .iter()
                .filter_map(|instance| Some((instance.id.as_str(), instance.parent.as_deref()?)))
                .collect(),
        }
    }

    fn alias(&self, occurrence: &str) -> Option<&'a str> {
        self.aliases.get(occurrence).copied()
    }

    /// Whether `occurrence` is `ancestor` or lies below it.
    fn within(&self, occurrence: &str, ancestor: &str) -> bool {
        let mut at = occurrence;
        for _ in 0..=self.parents.len() {
            if at == ancestor {
                return true;
            }
            match self.parents.get(at) {
                Some(parent) => at = parent,
                None => return false,
            }
        }
        false
    }

    /// A row of one boundary relation (`--section peers` with a peer or a
    /// contact) names the peer it reaches: add the engineer's name for it.
    fn name_peer(&self, row: &mut Value) -> Option<String> {
        let object = row.as_object_mut()?;
        let peer = object.get("peer")?.as_str()?.to_owned();
        if let Some(name) = self.alias(&peer) {
            object.insert("peer_name".into(), json!(name));
        }
        Some(peer)
    }

    /// Adds the engineer's name to a row about one occurrence. A row about
    /// a contact keeps the engine's words only.
    fn name_row(&self, row: &mut Value) -> Option<String> {
        let object = row.as_object_mut()?;
        if object.contains_key("contact") {
            return None;
        }
        let id = object.get("instance")?.as_str()?.to_owned();
        if let Some(name) = self.alias(&id) {
            object.insert("name".into(), json!(name));
        }
        Some(id)
    }
}

fn within_reply_limit(reply: Value) -> Result<Value> {
    ensure!(
        serde_json::to_vec(&reply)?.len() <= REPLY_LIMIT,
        "Response exceeds 32 KB. Reduce the page size."
    );
    Ok(reply)
}

/// Adds the engineer's view to a portable design engine reply: names on
/// `context`, `resolve` and `layers`, the matching view groups, hidden items
/// and test points on `context`, and rows found by an engineer's name on
/// the first page of `resolve`. Other replies pass through.
pub(crate) fn annotate_reply(
    operation: &str,
    reply: Value,
    annotation: &ViewAnnotation,
    name: Option<&str>,
    first_page: bool,
) -> Result<Value> {
    ensure!(reply.is_object(), "The design engine returned an unexpected reply");
    let Some(assembly) = annotation.assembly.as_deref() else {
        return Ok(reply);
    };
    if !matches!(operation, "context" | "resolve" | "layers") {
        return Ok(reply);
    }
    let resolved = view_file::resolve(&annotation.view, assembly);
    let facts = ViewFacts::new(&resolved, assembly);
    match operation {
        "context" => annotate_context(reply, &facts, &annotation.view, assembly),
        "resolve" => annotate_resolve(reply, &facts, assembly, name, first_page),
        _ => annotate_layers(reply, &facts),
    }
}

fn annotate_layers(mut reply: Value, facts: &ViewFacts) -> Result<Value> {
    if let Some(rows) = reply.get_mut("rows").and_then(Value::as_array_mut) {
        for row in rows {
            facts.name_row(row);
        }
    }
    within_reply_limit(reply)
}

fn annotate_resolve(
    mut reply: Value,
    facts: &ViewFacts,
    assembly: &Assembly,
    name: Option<&str>,
    first_page: bool,
) -> Result<Value> {
    let scope = reply
        .get("instance")
        .and_then(Value::as_str)
        .unwrap_or(&assembly.root)
        .to_owned();
    let mut returned = HashSet::new();
    if let Some(rows) = reply.get_mut("rows").and_then(Value::as_array_mut) {
        for row in rows {
            returned.extend(facts.name_row(row));
        }
    }
    // Later pages of the engine's answer never repeat the rows found by name.
    let search = name
        .map(|name| name.trim().to_lowercase())
        .filter(|search| first_page && !search.is_empty());
    if let Some(search) = search {
        let found: Vec<Value> = facts
            .resolved
            .aliases
            .iter()
            .filter(|(id, alias)| {
                alias.to_lowercase() == search && facts.within(id, &scope) && !returned.contains(id)
            })
            .map(|(id, alias)| {
                json!({"instance": id, "label": assembly.scene(id).map(|scene| &scene.name),
                    "name": alias, "matched": "engineer_name"})
            })
            .collect();
        // The engine's total and cursor count its own rows; the rows found
        // by an engineer's name are counted apart, on this page only.
        reply["engineer_name_matches"] = json!(found.len());
        if !found.is_empty() {
            if let Some(rows) = reply.get_mut("rows").and_then(Value::as_array_mut) {
                rows.extend(found);
            } else {
                reply["rows"] = json!(found);
            }
        }
    }
    within_reply_limit(reply)
}

fn test_point_row(
    point: &view_file::TestPoint,
    view: &view_file::ViewFile,
    facts: &ViewFacts,
    assembly: &Assembly,
) -> Value {
    let mut row = json!({
        "id": point.id,
        "label": point.label,
        "place": point.at,
        // As bench placement says it: a place the design no longer has is
        // kept, unresolved, and never a physical binding.
        "resolved": point.at.as_ref().is_some_and(|at| super::test_points::resolves(at, assembly)),
        "stated_to_agent": point.stated_to_agent.is_some(),
        "assignments": view.known_assignments()
            .filter(|assignment| assignment.test_point == point.id)
            .map(|assignment| json!({
                "instrument": assignment.instrument,
                "channel": assignment.channel,
                "reference": assignment.reference,
                "stated_to_agent": assignment.stated_to_agent.is_some(),
            }))
            .collect::<Vec<_>>(),
    });
    if let Some(name) = point.at.as_ref().and_then(|at| facts.alias(&at.occurrence)) {
        row["name"] = json!(name);
    }
    row
}

fn annotate_context(
    mut reply: Value,
    facts: &ViewFacts,
    view: &view_file::ViewFile,
    assembly: &Assembly,
) -> Result<Value> {
    let instance = reply.get("instance").and_then(Value::as_str).map(str::to_owned);
    let mut occurrences: Vec<String> = instance.iter().cloned().collect();
    if let Some(name) = instance.as_deref().and_then(|id| facts.alias(id)) {
        reply["name"] = json!(name);
    }
    for key in ["ancestry", "children", "peers", "rows"] {
        if let Some(rows) = reply.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows {
                let named = facts.name_row(row);
                if key != "ancestry" {
                    occurrences.extend(named);
                    occurrences.extend(facts.name_peer(row));
                }
            }
        }
    }
    let present: HashSet<&str> = occurrences.iter().map(String::as_str).collect();
    let groups: Vec<Value> = facts
        .resolved
        .groups
        .iter()
        .filter_map(|group| {
            let members: Vec<&String> = group
                .members
                .iter()
                .filter(|member| present.contains(member.as_str()))
                .collect();
            (!members.is_empty()).then(|| {
                json!({"id": view_file::group_node(&group.key), "name": group.name, "members": members})
            })
        })
        .collect();
    let mut hidden: Vec<&str> = present
        .iter()
        .copied()
        .filter(|occurrence| facts.resolved.hidden.contains(*occurrence))
        .collect();
    hidden.sort_unstable();
    reply["view"] = json!({"groups": groups, "hidden": hidden});

    // A page of one section is about that section only.
    if reply.get("section").is_some() {
        return within_reply_limit(reply);
    }
    let points: Vec<Value> = match instance.as_deref() {
        Some(root) => view
            .known_test_points()
            .filter(|point| point.at.as_ref().is_some_and(|at| facts.within(&at.occurrence, root)))
            .map(|point| test_point_row(point, view, facts, assembly))
            .collect(),
        None => Vec::new(),
    };
    let total = points.len();
    let mut shown: Vec<Value> = points.into_iter().take(CONTEXT_TEST_POINTS).collect();
    if !reply.get("sections").is_some_and(Value::is_object) {
        reply["sections"] = json!({});
    }
    // The engine's own sections fit its budget; test points give way first.
    loop {
        reply["sections"]["test_points"] = json!({"total": total, "shown": shown.len()});
        reply["test_points"] = json!(shown);
        if serde_json::to_vec(&reply)?.len() <= REPLY_LIMIT || shown.pop().is_none() {
            break;
        }
    }
    within_reply_limit(reply)
}

pub(super) fn binding_description(b: &Binding) -> serde_json::Value {
    json!({"instrument":b.instrument,"channel":b.channel,"tip":(!b.net_only).then_some(&b.tip),"reported_net":b.net_only.then_some(&b.tip),"reference":b.reference,"reference_placement":if b.reference.is_none(){"unknown"}else if b.reference_confirmed{"declared_this_session"}else{"saved_unconfirmed"},
      "provenance":b.provenance,"placement":if b.confirmed{"declared_this_session"}else{"saved_unconfirmed"}})
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in gpui's `test` attribute, which
    // `#[test]` would then expand to without end.
    use super::{CONTEXT_TEST_POINTS, REPLY_LIMIT, ViewAnnotation, annotate_reply};
    use crate::system_graph::{links_file, model::Assembly, view_file};
    use anyhow::Result;
    use serde_json::{Value, json};
    use std::sync::Arc;

    #[test]
    fn an_unknown_planned_or_suggested_occurrence_is_said_as_what_it_is() {
        use super::{NotBuilt, unknown_explained};
        let asked = [("root/pump".to_owned(), NotBuilt::Planned), ("root/horn".to_owned(), NotBuilt::Suggested)];
        let planned = unknown_explained("System design engine: unknown occurrence root/pump", &asked, false).unwrap_or_default();
        assert!(planned.contains("root/pump is planned") && planned.contains("planned: true"), "{planned}");
        assert_eq!(unknown_explained("System design engine: unknown occurrence root/pump", &asked, true), None, "asked with planned: the engine's own words");
        let ghost = unknown_explained("unknown occurrence root/horn.", &asked, true).unwrap_or_default();
        assert!(ghost.contains("root/horn is a suggestion") && ghost.contains("draft_read"), "a suggestion is never answered: {ghost}");
        assert_eq!(unknown_explained("unknown occurrence root/pump-2", &asked, false), None, "another occurrence");
        assert_eq!(unknown_explained("unknown contact root/pump x", &asked, false), None);
    }

    /// The TankGuard shape of the plan's context example.
    fn assembly() -> Result<Assembly> {
        let contact = |id: &str| json!({"id": id, "label": id, "signal": id, "at": [0, 0, 0]});
        let scene = |id: &str, name: &str, contacts: Vec<Value>| {
            json!({"id": id, "name": name, "parts": [], "links": [], "contacts": contacts})
        };
        Assembly::parse(&serde_json::to_vec(&json!({
            "schema": "bkpt.system-assembly.v1", "name": "TankGuard", "basis": "test", "root": "root",
            "instances": [
                {"id": "root", "definition": "tankguard"},
                {"id": "root/controller", "definition": "controller", "parent": "root"},
                {"id": "root/controller/mcu", "definition": "mcu", "parent": "root/controller"},
                {"id": "root/controller/transceiver", "definition": "transceiver", "parent": "root/controller"},
                {"id": "root/controller/regulator", "definition": "regulator", "parent": "root/controller"},
                {"id": "root/panel", "definition": "panel", "parent": "root"},
                {"id": "root/sounder", "definition": "sounder", "parent": "root"}
            ],
            "scenes": [
                scene("tankguard", "TankGuard", vec![]),
                scene("controller", "Controller board", vec![contact("a"), contact("gnd")]),
                scene("mcu", "Microcontroller", vec![contact("PD11"), contact("PC13")]),
                scene("transceiver", "RS485 transceiver", vec![contact("a")]),
                scene("regulator", "Regulator", vec![contact("out")]),
                scene("panel", "Panel link", vec![contact("a")]),
                scene("sounder", "Sounder", vec![contact("in")])
            ]
        }))?)
    }

    #[cfg(feature = "automation")]
    #[test]
    fn a_diagram_that_is_not_shown_is_listed_once() -> Result<()> {
        let of = |id: &str, subject: &str| {
            json!({"id": id, "kind": "state", "label": "Alarm", "subject": subject, "edges": [], "sources": [{"path": "main.c", "sha256": "a".repeat(64)}],
                   "nodes": [{"id": "idle", "label": "Idle", "at": {"path": "main.c", "line": 2}}]})
        };
        let view = json!({"schema": view_file::SCHEMA, "diagrams": [of("alarm", "root/controller/mcu"), of("gone", "root/pump")]});
        let view = view_file::parse(&serde_json::to_vec(&view)?).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let report = super::view_report_json(&view, &assembly()?);
        assert_eq!(report["diagrams"].as_array().map(Vec::len), Some(1));
        let issues = report["issues"].as_array().cloned().unwrap_or_default();
        assert!(matches!(issues.as_slice(), [one] if one["section"] == "diagram" && one["index"] == 1), "{issues:?}");
        let shown = crate::system_graph::topology::Topology::viewed(&assembly()?, &view, false);
        assert_eq!(shown.issues().len(), 1, "what the bar counts and lists");
        Ok(())
    }

    fn view(extra_points: usize) -> Result<view_file::ViewFile> {
        let mut points = vec![
            json!({"id": "tp-1", "label": "SOUNDER_DRV", "at": {"occurrence": "root/controller/mcu", "contact": "PD11"},
                   "stated_to_agent": "The red lead is on PD11"}),
            json!({"id": "tp-2", "label": "GND", "at": {"occurrence": "root/controller", "contact": "gnd"}}),
            json!({"id": "tp-3", "label": "Panel A", "at": {"occurrence": "root/panel", "contact": "a"}}),
            json!({"id": "tp-4", "label": "Loose wire"}),
        ];
        for index in 0..extra_points {
            points.push(json!({"id": format!("tp-x{index}"), "label": format!("X{index}"),
                "at": {"occurrence": "root/controller/mcu", "contact": "PC13"}}));
        }
        view_file::parse(&serde_json::to_vec(&json!({
            "schema": view_file::SCHEMA,
            "aliases": [
                {"target": {"occurrence": "root/controller"}, "name": "Main controller"},
                {"target": {"occurrence": "root/controller/mcu"}, "name": "Brain"},
                {"target": {"occurrence": "root/panel"}, "name": "Front panel"}
            ],
            "groups": [
                {"id": "power", "name": "Power and bus", "in": {"occurrence": "root/controller"},
                 "members": [{"target": {"occurrence": "root/controller/transceiver"}},
                             {"target": {"occurrence": "root/controller/regulator"}}]}
            ],
            "hidden": [{"target": {"occurrence": "root/controller/regulator"}}],
            "test_points": points,
            "assignments": [
                {"instrument": "scope-1", "channel": "1", "test_point": "tp-1", "reference": "tp-2"},
                {"instrument": "scope-1", "channel": "2", "test_point": "tp-1", "stated_to_agent": "Channel 2 is on PD11 too"},
                {"instrument": "scope-1", "channel": "3", "test_point": "tp-3"}
            ]
        }))?)
        .map_err(|error| anyhow::anyhow!("{error:?}"))
    }

    fn annotation(extra_points: usize) -> Result<ViewAnnotation> {
        Ok(ViewAnnotation {
            view: Arc::new(view(extra_points)?),
            assembly: Some(Arc::new(assembly()?)),
        })
    }

    /// The summary reply of `query context --instance root/controller` as
    /// the plan's example shapes it.
    fn context_reply() -> Value {
        serde_json::from_str(CONTEXT_REPLY).unwrap_or_default()
    }

    const CONTEXT_REPLY: &str = r#"{
          "protocol": 1, "snapshot": "d1", "links_snapshot": null,
          "context": "as_designed", "coverage": "partial", "operation": "context", "policy": "accepted",
          "instance": "root/controller", "definition": {"id": "controller", "revision": "1"},
          "label": "Controller board", "description": null, "parent": "root",
          "ancestry": [{"instance": "root", "label": "TankGuard"}],
          "children": [
            {"instance": "root/controller/mcu", "label": "Microcontroller", "definition": "mcu", "contacts": 5, "children": 0, "links": 3},
            {"instance": "root/controller/transceiver", "label": "RS485 transceiver", "definition": "transceiver", "contacts": 4, "children": 0, "links": 0},
            {"instance": "root/controller/regulator", "label": "Regulator", "definition": "regulator", "contacts": 3, "children": 0, "links": 0}
          ],
          "peers": [{"instance": "root/panel", "label": "Panel link",
            "via": [{"relation": "panel_a", "owner": "root", "kind": "continuity", "review": "accepted",
                     "contact": "a", "contact_label": "RS485 A", "peer_contact": "a",
                     "inside": [{"instance": "root/controller/transceiver", "contact": "a", "label": "RS485 A"}],
                     "boundary": null}]}],
          "links": [{"id": "build:app:sounder:PD11", "scope": "descendant",
            "subject": {"instance": "root/controller/mcu", "contact": "PD11"},
            "role": "configures", "binding": "pad_out", "requirement": "sounder", "component": "bkpt_216a660a728fe2e2",
            "target": {"path": "firmware/bkpt_components/bkpt_216a660a728fe2e2.c"},
            "also": ["firmware/bkpt_components/bkpt_216a660a728fe2e2.h"],
            "state": "current", "origin": "build_record", "review": "accepted",
            "why": "Requirement sounder (hal2.play-software-gate) binds pad_out to PD11",
            "evidence": {"source": "firmware/bkpt-project.json", "locator": "architecture.components[instance=bkpt_216a660a728fe2e2]", "sha256": "ab"},
            "uses": [{"path": "firmware/main.c", "line": 85, "text": "sounder_status = bkpt_216a660a728fe2e2_set_trigger(next_trigger);"}]}],
          "functions": [{"id": "alarm", "label": "Alarm tone", "members": 3}],
          "withheld": {"unreviewed_links": 0, "disputed_links": 0},
          "coverage_detail": {
            "links_file": "present", "root": "given",
            "firmware": [{"id": "app", "occurrence": "root/controller/mcu", "project": "firmware",
                          "record": "firmware/bkpt-project.json", "state": "read", "part": "STM32G564RET3",
                          "changed_application_files": ["firmware/main.c"]}],
            "unlinked": ["root/controller/transceiver", "root/controller/regulator"]
          },
          "sections": {"children": {"total": 3, "shown": 3}, "peers": {"total": 1, "shown": 1},
                       "links": {"total": 1, "shown": 1}, "functions": {"total": 1, "shown": 1}},
          "rows": [], "total": 0, "next_cursor": null
        }"#;

    #[test]
    fn the_sample_context_reply_parses() {
        assert!(serde_json::from_str::<Value>(CONTEXT_REPLY).is_ok());
    }

    #[test]
    fn context_gains_the_engineers_names_groups_hidden_items_and_test_points() -> Result<()> {
        let engine = context_reply();
        let reply = annotate_reply("context", engine.clone(), &annotation(0)?, None, true)?;
        assert_eq!(reply["name"], "Main controller");
        assert_eq!(reply["label"], "Controller board");
        assert_eq!(reply["children"][0]["name"], "Brain");
        assert!(reply["children"][1].get("name").is_none());
        assert_eq!(reply["peers"][0]["name"], "Front panel");
        assert!(reply["peers"][0]["via"][0]["inside"][0].get("name").is_none());
        assert!(reply["ancestry"][0].get("name").is_none());
        assert_eq!(
            reply["view"],
            json!({
                "groups": [{"id": "~power", "name": "Power and bus",
                            "members": ["root/controller/transceiver", "root/controller/regulator"]}],
                "hidden": ["root/controller/regulator"]
            })
        );
        assert_eq!(
            reply["test_points"],
            json!([
                {"id": "tp-1", "label": "SOUNDER_DRV", "place": {"occurrence": "root/controller/mcu", "contact": "PD11"},
                 "stated_to_agent": true, "name": "Brain", "resolved": true,
                 "assignments": [
                    {"instrument": "scope-1", "channel": "1", "reference": "tp-2", "stated_to_agent": false},
                    {"instrument": "scope-1", "channel": "2", "reference": null, "stated_to_agent": true}
                 ]},
                {"id": "tp-2", "label": "GND", "place": {"occurrence": "root/controller", "contact": "gnd"},
                 "stated_to_agent": false, "name": "Main controller", "resolved": true, "assignments": []}
            ])
        );
        assert_eq!(reply["sections"]["test_points"], json!({"total": 2, "shown": 2}));
        for key in ["links", "functions", "withheld", "coverage_detail", "snapshot", "rows", "total", "next_cursor"] {
            assert_eq!(reply[key], engine[key], "{key}");
        }
        for key in ["children", "peers", "links", "functions"] {
            assert_eq!(reply["sections"][key], engine["sections"][key], "{key}");
        }
        assert!(serde_json::to_vec(&reply)?.len() <= REPLY_LIMIT);
        Ok(())
    }

    #[test]
    fn context_of_another_module_lists_only_its_own_test_points_and_groups() -> Result<()> {
        let mut engine = context_reply();
        engine["instance"] = json!("root/panel");
        engine["children"] = json!([]);
        engine["peers"] = json!([{"instance": "root/controller", "label": "Controller board", "via": []}]);
        let reply = annotate_reply("context", engine, &annotation(0)?, None, true)?;
        assert_eq!(reply["name"], "Front panel");
        assert_eq!(reply["peers"][0]["name"], "Main controller");
        assert_eq!(reply["view"], json!({"groups": [], "hidden": []}));
        assert_eq!(reply["test_points"][0]["id"], "tp-3");
        assert_eq!(reply["test_points"][0]["assignments"][0]["channel"], "3");
        assert_eq!(reply["sections"]["test_points"], json!({"total": 1, "shown": 1}));
        Ok(())
    }

    #[test]
    fn context_lists_at_most_sixteen_test_points_and_counts_the_rest() -> Result<()> {
        let reply = annotate_reply("context", context_reply(), &annotation(20)?, None, true)?;
        assert_eq!(reply["test_points"].as_array().map(Vec::len), Some(CONTEXT_TEST_POINTS));
        assert_eq!(reply["sections"]["test_points"], json!({"total": 22, "shown": 16}));
        assert_eq!(reply["test_points"][0]["id"], "tp-1");
        Ok(())
    }

    #[test]
    fn a_section_page_names_its_rows_and_adds_a_sections_entry() -> Result<()> {
        let engine = json!({"protocol": 1, "operation": "context", "instance": "root/controller",
            "rows": [{"instance": "root/controller/mcu", "label": "Microcontroller"},
                     {"instance": "root/controller/mcu", "contact": "PD11", "label": "PD11"}],
            "total": 2, "next_cursor": null});
        let reply = annotate_reply("context", engine, &annotation(0)?, None, true)?;
        assert_eq!(reply["rows"][0]["name"], "Brain");
        assert!(reply["rows"][1].get("name").is_none());
        assert_eq!(reply["sections"]["test_points"]["total"], 2);
        Ok(())
    }

    fn resolve_reply(instance: &str, rows: Value) -> Value {
        let total = rows.as_array().map_or(0, Vec::len);
        json!({"protocol": 1, "snapshot": "d1", "context": "as_designed", "coverage": "partial",
               "instance": instance, "operation": "resolve", "policy": "accepted",
               "rows": rows, "total": total, "next_cursor": null})
    }

    #[test]
    fn resolve_finds_an_engineers_name_case_insensitively() -> Result<()> {
        let reply = annotate_reply("resolve", resolve_reply("root", json!([])), &annotation(0)?, Some("  bRAIN "), true)?;
        assert_eq!(
            reply["rows"],
            json!([{"instance": "root/controller/mcu", "label": "Microcontroller", "name": "Brain", "matched": "engineer_name"}])
        );
        // The engine found none; its total stays its own.
        assert_eq!(reply["total"], 0);
        assert_eq!(reply["engineer_name_matches"], 1);
        Ok(())
    }

    #[test]
    fn resolve_does_not_repeat_an_occurrence_the_engine_returned() -> Result<()> {
        let engine = resolve_reply(
            "root",
            json!([
                {"instance": "root/controller/mcu", "definition": "mcu", "revision": "1", "label": "Brain", "parent": "root/controller"},
                {"instance": "root/controller/mcu", "contact": "PD11", "label": "Brain"}
            ]),
        );
        let reply = annotate_reply("resolve", engine, &annotation(0)?, Some("brain"), true)?;
        assert_eq!(reply["total"], 2);
        assert_eq!(reply["rows"].as_array().map(Vec::len), Some(2));
        assert_eq!(reply["rows"][0]["name"], "Brain");
        assert!(reply["rows"][0].get("matched").is_none());
        assert!(reply["rows"][1].get("name").is_none());
        Ok(())
    }

    #[test]
    fn resolve_by_name_stays_inside_the_instance_and_on_the_first_page() -> Result<()> {
        let outside = annotate_reply("resolve", resolve_reply("root/panel", json!([])), &annotation(0)?, Some("brain"), true)?;
        assert_eq!(outside["rows"], json!([]));
        assert_eq!(outside["total"], 0);
        let later = annotate_reply("resolve", resolve_reply("root", json!([])), &annotation(0)?, Some("brain"), false)?;
        assert_eq!(later["rows"], json!([]));
        Ok(())
    }

    #[test]
    fn layers_rows_gain_the_engineers_name_only_where_there_is_one() -> Result<()> {
        let engine = json!({"protocol": 1, "operation": "layers", "instance": "root",
            "rows": [
                {"instance": "root", "definition": "tankguard", "revision": "1", "label": "TankGuard", "parent": null},
                {"instance": "root/controller", "definition": "controller", "revision": "1", "label": "Controller board", "parent": "root"},
                {"instance": "root/panel", "definition": "panel", "revision": "1", "label": "Panel link", "parent": "root"}
            ], "total": 3, "next_cursor": null});
        let reply = annotate_reply("layers", engine.clone(), &annotation(0)?, None, true)?;
        assert!(reply["rows"][0].get("name").is_none());
        assert_eq!(reply["rows"][1]["name"], "Main controller");
        assert_eq!(reply["rows"][2]["name"], "Front panel");
        assert_eq!(reply["rows"][1]["label"], engine["rows"][1]["label"]);
        Ok(())
    }

    #[test]
    fn other_replies_and_graphs_without_an_assembly_pass_through() -> Result<()> {
        let engine = context_reply();
        let none = ViewAnnotation { view: Arc::new(view(0)?), assembly: None };
        assert_eq!(annotate_reply("context", engine.clone(), &none, None, true)?, engine);
        assert_eq!(annotate_reply("trace", engine.clone(), &annotation(0)?, None, true)?, engine);
        assert!(annotate_reply("context", json!([1]), &annotation(0)?, None, true).is_err());
        Ok(())
    }

    #[test]
    fn a_boundary_relation_row_names_its_peer_and_brings_its_groups() -> Result<()> {
        let mut engine = context_reply();
        engine["section"] = json!("peers");
        engine["children"] = json!([]);
        engine["peers"] = json!([]);
        engine["rows"] = json!([
            {"relation": "panel_a", "owner": "root", "kind": "continuity", "review": "accepted",
             "contact": "a", "contact_label": "RS485 A", "peer": "root/panel", "peer_label": "Panel link",
             "peer_contact": "a", "inside": [], "boundary": null},
            {"relation": "bus", "owner": "root", "kind": "continuity", "review": "accepted",
             "contact": "b", "peer": "root/controller/regulator", "peer_contact": "out", "inside": [], "boundary": null}
        ]);
        let reply = annotate_reply("context", engine, &annotation(0)?, None, true)?;
        assert_eq!(reply["rows"][0]["peer_name"], "Front panel");
        assert!(reply["rows"][1].get("peer_name").is_none());
        assert!(reply["rows"][0].get("name").is_none(), "a contact row keeps the engine words");
        assert_eq!(reply["view"]["hidden"], json!(["root/controller/regulator"]));
        assert_eq!(reply["view"]["groups"][0]["members"], json!(["root/controller/regulator"]));
        assert!(reply.get("test_points").is_none(), "a section page has no test points");
        Ok(())
    }

    #[test]
    fn a_test_point_on_a_contact_the_design_no_longer_has_is_unresolved() -> Result<()> {
        let mut engine = context_reply();
        engine["instance"] = json!("root/controller/mcu");
        let mut view = view(0)?;
        let moved = json!({"id": "tp-9", "label": "Old pin", "at": {"occurrence": "root/controller/mcu", "contact": "PA0"}});
        view.test_points.push(view_file::Entry::Known(serde_json::from_value(moved)?));
        let annotation = ViewAnnotation { view: Arc::new(view), assembly: Some(Arc::new(assembly()?)) };
        let reply = annotate_reply("context", engine, &annotation, None, true)?;
        let point = |id: &str| reply["test_points"].as_array().and_then(|points| points.iter().find(|point| point["id"] == id)).cloned();
        assert_eq!(point("tp-1").map(|point| point["resolved"].clone()), Some(json!(true)));
        assert_eq!(point("tp-9").map(|point| point["resolved"].clone()), Some(json!(false)));
        Ok(())
    }

    #[test]
    fn names_found_by_the_engineer_count_apart_from_the_engine_total() -> Result<()> {
        let engine = resolve_reply(
            "root",
            json!([{"instance": "root/panel", "definition": "panel", "revision": "1", "label": "Brain", "parent": "root"}]),
        );
        let reply = annotate_reply("resolve", engine, &annotation(0)?, Some("brain"), true)?;
        assert_eq!(reply["total"], 1);
        assert_eq!(reply["engineer_name_matches"], 1);
        assert_eq!(reply["rows"].as_array().map(Vec::len), Some(2));
        let later = annotate_reply("resolve", resolve_reply("root", json!([])), &annotation(0)?, Some("brain"), false)?;
        assert!(later.get("engineer_name_matches").is_none(), "later pages add nothing");
        Ok(())
    }

    #[test]
    fn the_approval_shows_stored_strings_as_literal_lines() {
        let block = super::literal_block(&[
            ("module", "Brain (root/controller/mcu)"),
            ("basis", "**main.c** line 85 ``calls`` [it](x)"),
            ("path", "a\u{202E}b"),
        ]);
        assert!(block.starts_with("```text\n"));
        assert!(block.ends_with("\n```"));
        assert!(block.contains("basis: **main.c** line 85 ``calls`` [it](x)\n"));
        assert!(block.contains("path: a\u{FFFD}b"));
        assert_eq!(block.lines().count(), 5);
        let fenced = super::literal_block(&[("basis", "a ```` b")]);
        assert!(fenced.starts_with("`````text\n"));
        assert!(fenced.ends_with("\n`````"));
    }

    fn import_item(occurrence: &str, contact: Option<&str>, path: &str, symbol: Option<&str>, role: &str, locator: &str) -> links_file::ImportItem {
        links_file::ImportItem {
            request: links_file::LinkRequest {
                occurrence: occurrence.into(),
                contact: contact.map(str::to_owned),
                path: path.into(),
                symbol: symbol.map(str::to_owned),
                role: role.into(),
                sha256: None,
            },
            locator: locator.into(),
        }
    }

    #[test]
    fn the_approval_of_an_import_names_the_source_its_digest_the_counts_and_each_link() {
        use sha2::{Digest as _, Sha256};
        let plan = links_file::ImportPlan {
            source: "docs/architecture.md".into(),
            source_sha256: format!("{:x}", Sha256::digest(b"# Architecture\n\n## 3.2 Sounder\n")),
            items: vec![
                (1, import_item("root/controller/mcu", Some("PD11"), "firmware/sounder.c", Some("sounder_update"), "implements", "Section 3.2")),
                (2, import_item("root/controller/mcu", None, "firmware/main.c", None, "implements", "Section 3.2")),
                (4, import_item("root/panel", None, "docs/panel.md", None, "documents", "Table 1, row 4")),
            ],
            dropped: vec![links_file::Dropped { entry: 3, reason: links_file::DropReason::Instance }],
            links: None,
            resolved: Vec::new(),
        };
        let labels = std::collections::HashMap::from([
            ("root/controller/mcu".to_owned(), "Microcontroller".to_owned()),
            ("root/panel".to_owned(), "Panel link".to_owned()),
        ]);
        let details = super::import_details(&plan, &labels, "board.system.links.json");
        if std::env::var_os("BKPT_PRINT_IMPORT").is_some() {
            println!("{}\n{details}", super::IMPORT_QUESTION);
        }
        assert_eq!(
            super::IMPORT_QUESTION,
            "Record these links the agent read in a project file? They stay unreviewed until you accept them."
        );
        assert_eq!(
            details,
            format!(
                "```text\n\
             source: docs/architecture.md\n\
             sha256: {}\n\
             links: 3 to record, 1 dropped\n\
             modules: 2\n\
             links file: board.system.links.json\n\
             in docs: 1\n\
             in firmware: 2\n\
             entry 1: Microcontroller (root/controller/mcu) PD11: firmware/sounder.c sounder_update, implements, stated at Section 3.2\n\
             entry 2: Microcontroller (root/controller/mcu): firmware/main.c, implements, stated at Section 3.2\n\
             entry 4: Panel link (root/panel): docs/panel.md, documents, stated at Table 1, row 4\n\
             dropped entry 3: instance is not an occurrence of the open design\n\
             ```",
                plan.source_sha256
            )
        );
    }

    #[test]
    fn the_approval_of_a_long_import_lists_twelve_links_and_twelve_drops_and_counts_the_rest() {
        let items = (1..=20)
            .map(|entry| (entry, import_item("root/panel", None, &format!("docs/{entry}.md"), None, "documents", "Index")))
            .collect();
        let dropped = (21..=40)
            .map(|entry| links_file::Dropped { entry, reason: links_file::DropReason::Locator })
            .collect();
        let plan = links_file::ImportPlan {
            source: "docs/index.md".into(),
            source_sha256: "ab".into(),
            items,
            dropped,
            links: None,
            resolved: Vec::new(),
        };
        let details = super::import_details(&plan, &Default::default(), "board.system.links.json");
        assert!(details.contains("links: 20 to record, 20 dropped"));
        assert!(details.contains("modules: 1"));
        assert!(details.contains("entry 12: root/panel: docs/12.md"));
        assert!(!details.contains("entry 13:"));
        assert!(details.contains("more links: 8 not listed"));
        assert!(details.contains("dropped entry 32:"));
        assert!(!details.contains("dropped entry 33:"));
        assert!(details.contains("more dropped: 8 not listed"));
        assert!(details.contains("in docs: 20"), "every link is counted under its folder");
    }

    #[test]
    fn an_engine_without_context_is_told_apart() {
        assert!(super::engine_without_context(
            "System design engine: error: invalid value 'context' for '<OPERATION>'"
        ));
        assert!(super::engine_without_context(
            "System design engine: error: unexpected argument '--root' found"
        ));
        assert!(!super::engine_without_context("System design engine: unknown occurrence root/x"));
        assert!(!super::engine_without_context("System design engine timed out"));
    }

    #[test]
    fn a_query_waits_while_the_workspace_graph_opens() {
        use super::{Readiness, readiness};
        assert_eq!(readiness(false, false, false), Readiness::Ready);
        assert_eq!(readiness(false, false, true), Readiness::Ready);
        assert_eq!(readiness(true, false, false), Readiness::Wait, "opening_workspace");
        assert_eq!(readiness(false, true, false), Readiness::Wait, "opening");
        assert_eq!(readiness(true, true, true), Readiness::StillOpening);
    }

    #[test]
    fn a_name_the_engineer_gave_finds_its_occurrence() {
        use super::{NamedOccurrence, by_engineer_name};
        let ids = ["root", "root/controller", "root/controller/mcu", "root/sounder"];
        let is_occurrence = |id: &str| ids.contains(&id);
        let aliases = vec![
            ("root/controller".to_owned(), "Main controller".to_owned()),
            // The engineer called the MCU what the sounder is recorded as.
            ("root/controller/mcu".to_owned(), "Piezo sounder".to_owned()),
        ];
        let groups = vec![("Power and bus".to_owned(), "root/controller".to_owned())];
        let found = |given: &str| by_engineer_name(given, is_occurrence, &aliases, &groups);
        assert_eq!(
            found("main CONTROLLER"),
            Some(NamedOccurrence { instance: "root/controller".into(), matched: "engineer_name" })
        );
        assert_eq!(
            found("power and bus"),
            Some(NamedOccurrence { instance: "root/controller".into(), matched: "group_name" })
        );
        assert_eq!(
            found("Piezo sounder"),
            Some(NamedOccurrence { instance: "root/controller/mcu".into(), matched: "engineer_name" }),
            "the engineer's name wins over another occurrence's recorded label"
        );
        assert_eq!(found("controller board"), None, "the engine resolves recorded labels");
        assert_eq!(found("root/sounder"), None, "an id stays an id");
        assert_eq!(found("  "), None);
        let twice = vec![
            ("root/controller".to_owned(), "Board".to_owned()),
            ("root/sounder".to_owned(), "board".to_owned()),
        ];
        assert_eq!(by_engineer_name("board", is_occurrence, &twice, &[]), None, "ambiguous: the engine explains");
    }
}
