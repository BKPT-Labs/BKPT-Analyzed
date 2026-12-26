// SPDX-License-Identifier: GPL-3.0-or-later
use agent::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};
use agent_client_protocol::v2::schema as acp;
use futures::FutureExt as _;
use gpui::{App, EntityId, SharedString, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Read the system design open in Studio's System Graph (bkpt.system-design.v1, the one format).
/// Use overview for a module, layers for the occurrence tree, contacts, peers, relations and trace
/// for wiring and its evidence, capabilities for pin knowledge, evidence for a citation and
/// context for everything about one module. Read instruments, bindings, test_points and
/// observations for the bench. A test point is a named place a probe lead touches, which can be a
/// typed label the graph does not hold. A binding can identify a reported net while its physical
/// probe tip is unknown. Follow next_cursor for design queries and next_offset for bench pages.
/// Instrument inventory and declared wiring do not certify electrical measurements.
/// When writing a portable design file, use operation schema for the format this Studio reads and
/// operation validate with path (the file, relative to the project folder) to check it. Then use
/// operation open with the same path: it opens the design in System Graph and makes it this
/// workspace's graph, so later queries and bench recordings use it. Open asks the engineer first
/// unless their tool permission settings allow it, and is refused while test point edits are not
/// yet saved. Its reply says workspace_graph false, with the reason,
/// when the design opened but could not be linked. None of these needs a terminal.
/// For a question about a named module, call context first with that module
/// as instance (resolve finds it by its label, id or the engineer's own name). In a System Graph
/// chat, instance defaults to the module the engineer's last message was about. A line in the
/// engineer's message that begins "Selected in System Graph:" names what the engineer has selected,
/// each item with the arguments context takes for it. It is sent when the selection changes and
/// holds until the next such line. It carries no details: call context for a selected item only
/// when the question needs them. When additional
/// rows or evidence are needed, request the relevant section. instance, peer and contact
/// take an id or an exact name (a label, the engineer's name or a group name); for a module the
/// engineer names, the first call is context with that name, and resolved says what it matched.
/// Add peer when the question names two modules. context returns what the module is, what it connects to and where
/// each signal lands inside it, the files and functions linked to it, the engineer's names, groups
/// and hidden items, and the test points inside it with the channels on them. Read the files it
/// lists before searching. A link with state "changed", and coverage_detail, are limits on what
/// the answer proves. Use section with next_cursor for a whole section, and function for a named
/// function of the links file. When you read in a file that it implements, drives, reads,
/// configures, tests or documents a module, propose the link with link_add: instance, optional
/// contact, path (the file, relative to the project folder), optional symbol, role and basis (what
/// you read, with its line). It asks the engineer first unless their tool permission settings
/// allow it, and stays unreviewed and out of context until the engineer accepts it. You cannot
/// accept, edit or remove links. When a source you read shows a module, point or wire the design
/// lacks, or that a recorded wire is not there, propose a hand edit with edit_propose: kind module
/// (instance it goes in, label, optional point), point (instance, label, probe), connect (instance
/// and contact where it starts, peer and peer_contact where it ends, optional meaning) or dispute
/// (instance that owns the recorded wire, relation, reason), always with basis. It asks the
/// engineer first like link_add and stays a proposal, marked Proposed, until the engineer accepts
/// it. You cannot accept, change or remove hand edits. When mapping a workspace, record where code
/// and documents belong with links_import from the document or index they were read in, instead of
/// writing paths into descriptions: source (that file, relative to the project folder) and links,
/// up to 512 entries of instance, optional contact, path, optional symbol, role and locator (where
/// in the source that link is stated). Studio checks every entry, drops the ones it cannot record
/// with the reason, and asks the engineer once for the rest; they stay unreviewed until the
/// engineer accepts them. Badges in replies and in the picture:
/// declared is a person's edit, proposed an agent's edit waiting for review, and a conflict means
/// an imported source says otherwise. A line that begins "System Graph edit mode:" says the
/// engineer is designing in edit mode: the design, the open layer and the open suggestion batches,
/// marking yours. A line that begins "Engineer's System Graph edits:" lists, in order, what the
/// engineer did since you were last told: hand edits, Keep (each kept ref with the occurrence path
/// it became), Discard, Undo, and batches that now need refresh. Each is sent when it changed. To
/// suggest what should exist, use draft_put with draft: one ghost batch {id, revision, summary,
/// items}; Studio fills conversation and, when you leave it out, base. Every item has a kind:
/// module, point, connection, intent or diagram. Items: module (ref, why,
/// parent, label, optional intent, points [{ref, label, optional intent and probe}]), point (ref,
/// why, on, label, optional intent and probe), connection (ref, why, from, to, meaning wire or flow,
/// optional intent) and intent (ref, why, subject {occurrence, optional contact or relation},
/// intent) and diagram (ref, why, subject {occurrence}, diagram_kind state or flow, label,
/// nodes [{id, label, optional role, at}], edges [{id, from, to, optional label, at}], optional
/// replaces). A diagram shows the states or the steps of code that exists. Suggest one only when
/// the engineer asks for it, such as "draw the state machine in this file", and only after you
/// read the file: at is {path, line, optional symbol}, the file relative to the project folder and
/// the line, counted from 1, that holds the state or makes the transition. Give every state and
/// transition its own line, and leave out what you did not find in the code. from and to are node
/// ids. role is initial, final or choice in a state diagram and start, end or decision in a flow.
/// subject is the module that the file is linked to. At most 64 nodes and 128 edges; for more,
/// draw a part of it and say what is left out. To draw a kept diagram again, give its id as
/// replaces. Studio reads the files and says per item what is wrong: fix it and put the batch again.
/// Before you draw, say in one line what the diagram will be called and on which module it goes. The
/// reply has diagrams [{ref, label, module, layer}] as the graph shows them: tell the engineer the
/// name and the place in those words, and that it is in the Diagrams list of the System Graph. One
/// with not_drawn is not in the graph, for the reason said there: fix it and put the batch again.
/// A diagram whose file is not linked is preview_only until the engineer links that file. A place is {"occurrence": path} or {"ref": r}, a point end {"occurrence", "contact"} or
/// {"ref": r}; a ref is unique in its batch and names only items of that batch. At most 64 items
/// (each module point counts), 256 KiB and 4 open batches per graph; why is one line. Nothing is
/// saved: the engineer keeps or discards items, a kept diagram goes in the view file and the other
/// kept items become planned hand edits, and only the engineer marks anything built. Revise with the same id and a higher revision. draft_read with
/// batch returns it with each item's state, draft_list the open batches, and draft_clear with batch
/// and optional items removes suggestions. You may change or clear only your own conversation's
/// batches. An intent item for an element recorded in the design file is previewed but cannot be
/// kept. You cannot keep, undo or mark built. Queries leave planned elements out unless planned is
/// true; suggestions are never in their answers.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// Use changes to list changed modules, then changes with instance for file facts and change_id.
/// Use section "unmapped" with changes to page through changed files needing links.
/// Record what changed and why with change_note, instance, change_id and basis.
pub struct SystemInput {
    pub operation: String,
    /// The token returned by changes for this instance, required for change_note.
    pub change_id: Option<String>,
    /// Only for validate, open and link_add: a file, relative to the project folder.
    pub path: Option<String>,
    /// Only for links_import: the project file the links were read in, relative to the project folder.
    pub source: Option<String>,
    /// Only for links_import: up to 512 links stated in source.
    pub links: Option<Vec<ImportedLink>>,
    pub instance: Option<String>,
    pub contact: Option<String>,
    pub offset: Option<usize>,
    /// Exact label, ID or engineer name lookup with resolve, and citation lookup with evidence.
    pub name: Option<String>,
    /// Only for context: the other module of a question about two.
    pub peer: Option<String>,
    /// Only for context: one of children, peers, links, functions or contacts, paged with cursor.
    pub section: Option<String>,
    /// Only for context: a function id of the links file, instead of instance.
    pub function: Option<String>,
    /// Only for link_add: the function or variable in path that the link is about.
    pub symbol: Option<String>,
    /// Only for link_add: implements, drives, reads, configures, tests, schematic, datasheet, documents or notes.
    pub role: Option<String>,
    /// Only for link_add and edit_propose: what you read that supports it, such as the file and line.
    pub basis: Option<String>,
    /// Only for edit_propose: module, point, connect or dispute.
    pub kind: Option<String>,
    /// Only for edit_propose: the name of the module or point.
    pub label: Option<String>,
    /// Only for edit_propose with kind module: the name of its first point.
    pub point: Option<String>,
    /// Only for edit_propose with kind point: whether a probe lead can touch it.
    pub probe: Option<bool>,
    /// Only for edit_propose with kind connect: the point on peer where the wire ends.
    pub peer_contact: Option<String>,
    /// Only for edit_propose with kind dispute: the recorded wire's relation id.
    pub relation: Option<String>,
    /// Only for edit_propose with kind dispute: why the wire is not there.
    pub reason: Option<String>,
    /// continuity (default) or functional_transfer.
    pub meaning: Option<String>,
    /// Continuation from the preceding page of the same design query.
    pub cursor: Option<String>,
    /// Include unreviewed inferences. Disputed claims are always withheld.
    pub exploratory: Option<bool>,
    /// Design queries only: include planned elements, flagged.
    pub planned: Option<bool>,
    /// Only for draft_put: the ghost batch {id, revision, summary, items, optional base}. An item:
    /// {"kind":"module","ref":"m1","why":"one line","parent":{"occurrence":"root"},"label":"Driver",
    /// "points":[{"ref":"p1","label":"In"}]} or {"kind":"connection","ref":"c1","why":"one line",
    /// "from":{"ref":"p1"},"to":{"occurrence":"root/a","contact":"out"},"meaning":"wire"} or
    /// {"kind":"diagram","ref":"d1","why":"one line","subject":{"occurrence":"root/a"},
    /// "diagram_kind":"state","label":"Charging","nodes":[{"id":"idle","label":"Idle","role":"initial",
    /// "at":{"path":"src/charge.c","line":12}},{"id":"fault","label":"Fault","at":{"path":"src/charge.c",
    /// "line":31}}],"edges":[{"id":"trip","from":"idle","to":"fault","label":"over current",
    /// "at":{"path":"src/charge.c","line":20}}]}.
    pub draft: Option<serde_json::Map<String, serde_json::Value>>,
    /// Only for draft_read and draft_clear: the batch id.
    pub batch: Option<String>,
    /// Only for draft_clear: refs of the items to remove; all of the batch when left out.
    pub items: Option<Vec<String>>,
    pub limit: Option<usize>,
}

/// The suggestion operations. Keep, Undo and marking built are the
/// engineer's and have no operation here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DraftOperation {
    Put,
    Read,
    List,
    Clear,
}

fn draft_operation(operation: &str) -> Option<DraftOperation> {
    match operation {
        "draft_put" => Some(DraftOperation::Put),
        "draft_read" => Some(DraftOperation::Read),
        "draft_list" => Some(DraftOperation::List),
        "draft_clear" => Some(DraftOperation::Clear),
        _ => None,
    }
}

/// One link of links_import.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportedLink {
    /// An instance id bkpt_system reports, or an exact name.
    pub instance: String,
    pub contact: Option<String>,
    /// The linked file, relative to the project folder.
    pub path: String,
    /// The function or variable in path that the link is about.
    pub symbol: Option<String>,
    /// implements, drives, reads, configures, tests, schematic, datasheet, documents or notes.
    pub role: String,
    /// Where in source this link is stated, such as a section, table row or line.
    pub locator: String,
}

pub(crate) struct SystemTool {
    pub project: EntityId,
    pub conversation: String,
}

impl AgentTool for SystemTool {
    type Input = SystemInput;
    type Output = String;
    const NAME: &'static str = "bkpt_system";
    fn kind() -> acp::ToolKind {
        acp::ToolKind::Read
    }
    fn allow_in_restricted_mode() -> bool {
        false
    }
    fn initial_title(
        &self,
        _: Result<Self::Input, serde_json::Value>,
        _: &mut App,
    ) -> SharedString {
        "Read Studio System Graph".into()
    }
    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let i = input.recv().await.map_err(|e| e.to_string())?;
            let context = ToolPermissionContext::new(Self::NAME, permission_values(&i));
            cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            if i.operation == "change_note" {
                let instance = i
                    .instance
                    .as_deref()
                    .ok_or("change_note needs an instance")?;
                let token = i
                    .change_id
                    .as_deref()
                    .ok_or("Read changes for the module to get change_id")?;
                let note = i
                    .basis
                    .as_deref()
                    .ok_or("change_note needs basis explaining what changed and why")?;
                let planned = cx
                    .update(|cx| bkpt_host::agent_plan_change_note(self.project, instance, token, note, cx))
                    .map_err(|e| e.to_string())?;
                let path = planned.relative_path().map_err(|e| e.to_string())?;
                let context = ToolPermissionContext::new(
                    Self::NAME,
                    resolved_permission_values("change_note", &[path]),
                );
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                if cx.update(|cx| crate::asks_first(&context, cx)) {
                    let decision = cx.update(|cx| {
                        event_stream.prompt_for_decision(
                            Some("Record this module change note?".into()),
                            Some(planned.confirmation()),
                            crate::writer_choices(),
                            cx,
                        )
                    });
                    let choice = futures::select! {
                        result = decision.fuse() => result.map_err(|e| e.to_string())?,
                        _ = event_stream.cancelled_by_user().fuse() => return Err("The note request was cancelled".into()),
                    };
                    if choice.0.as_ref() != "allow" {
                        return Err("The engineer declined the note".into());
                    }
                }
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                cx.update(|cx| bkpt_host::agent_write_change_note(self.project, planned, cx))
                    .map_err(|e| e.to_string())?
                    .await
                    .map_err(|e| e.to_string())?;
                return Ok(
                    serde_json::json!({"recorded":true,"instance":instance,"change_id":token}).to_string(),
                );
            }

            if let Some(operation) = draft_operation(&i.operation) {
                return self.run_draft(operation, i, event_stream, cx).await;
            }
            if i.draft.is_some() || i.batch.is_some() || i.items.is_some() {
                return Err("Only draft_put takes draft, only draft_read and draft_clear take batch, and only draft_clear takes items".into());
            }
            if i.operation == "open" {
                let path = i
                    .path
                    .clone()
                    .ok_or("open needs path: the design file, relative to the project folder")?;
                // Refused before the engineer is asked, so an answer is not wasted.
                cx.update(|cx| bkpt_host::agent_open_refusal(self.project, cx)).map_err(|e| format!("{e:#}"))?;
                if cx.update(|cx| crate::asks_first(&context, cx)) {
                    let decision = cx.update(|cx| {
                        event_stream.prompt_for_decision(
                            Some(format!(
                                "Open {path} in System Graph and use it as this workspace's graph?"
                            )),
                            None,
                            crate::writer_choices(),
                            cx,
                        )
                    });
                    let decision = futures::select! {
                        decision = decision.fuse() => decision.map_err(|error| error.to_string())?,
                        _ = event_stream.cancelled_by_user().fuse() => {
                            return Err("The turn was stopped before the engineer answered".into());
                        }
                    };
                    if decision.0.as_ref() != "allow" {
                        return Err("The engineer declined opening the design".into());
                    }
                    cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                }
                let opened = cx
                    .update(|cx| bkpt_host::agent_open_system_design(self.project, &path, cx))
                    .map_err(|e| format!("{e:#}"))?;
                let value = opened.await.map_err(|e| format!("{e:#}"))?;
                return serde_json::to_string(&value).map_err(|e| e.to_string());
            }
            if i.operation == "link_add" {
                let required = |value: Option<String>, what: &str| {
                    value.ok_or_else(|| format!("link_add needs {what}"))
                };
                let request = bkpt_host::SystemLinkRequest {
                    instance: required(i.instance.clone(), "instance: an id bkpt_system reports")?,
                    contact: i.contact.clone(),
                    path: required(i.path.clone(), "path: the file, relative to the project folder")?,
                    symbol: i.symbol.clone(),
                    role: required(i.role.clone(), "role, such as implements")?,
                    basis: required(i.basis.clone(), "basis: what you read that supports the link")?,
                };
                // A link that cannot be written is refused before the engineer is asked.
                let planned = cx
                    .update(|cx| bkpt_host::agent_plan_system_link(self.project, &self.conversation, request, cx))
                    .map_err(|e| format!("{e:#}"))?
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                if cx.update(|cx| crate::asks_first(&context, cx)) {
                    let decision = cx.update(|cx| {
                        // The title is fixed text; what the agent wrote is
                        // shown below it as literal lines, never as Markdown.
                        event_stream.prompt_for_decision(
                            Some(planned.question().to_owned()),
                            Some(planned.details().to_owned()),
                            crate::writer_choices(),
                            cx,
                        )
                    });
                    let decision = futures::select! {
                        decision = decision.fuse() => decision.map_err(|error| error.to_string())?,
                        _ = event_stream.cancelled_by_user().fuse() => {
                            return Err("The turn was stopped before the engineer answered".into());
                        }
                    };
                    if decision.0.as_ref() != "allow" {
                        return Err("The engineer declined recording the link".into());
                    }
                    cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                }
                let added = cx
                    .update(|cx| bkpt_host::agent_add_system_link(self.project, planned, cx))
                    .map_err(|e| format!("{e:#}"))?;
                let value = added.await.map_err(|e| format!("{e:#}"))?;
                return serde_json::to_string(&value).map_err(|e| e.to_string());
            }
            if i.operation == "links_import" {
                let request = bkpt_host::SystemLinksImport {
                    source: i
                        .source
                        .clone()
                        .ok_or("links_import needs source: the file the links were read in, relative to the project folder")?,
                    links: i
                        .links
                        .clone()
                        .ok_or("links_import needs links: the links stated in source")?
                        .into_iter()
                        .map(|link| bkpt_host::SystemImportEntry {
                            instance: link.instance,
                            contact: link.contact,
                            path: link.path,
                            symbol: link.symbol,
                            role: link.role,
                            locator: link.locator,
                        })
                        .collect(),
                };
                // Entries that cannot be written are dropped, and an import
                // with none left is refused, before the engineer is asked.
                let planned = cx
                    .update(|cx| bkpt_host::agent_plan_system_import(self.project, &self.conversation, request, cx))
                    .map_err(|e| format!("{e:#}"))?
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                // A rule is matched again against the paths as the disk
                // resolves them, so a link inside the project cannot dodge it.
                let context = ToolPermissionContext::new(Self::NAME, resolved_permission_values(&i.operation, planned.resolved_paths()));
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                if cx.update(|cx| crate::asks_first(&context, cx)) {
                    let decision = cx.update(|cx| {
                        event_stream.prompt_for_decision(
                            Some(planned.question().to_owned()),
                            Some(planned.details().to_owned()),
                            crate::writer_choices(),
                            cx,
                        )
                    });
                    let decision = futures::select! {
                        decision = decision.fuse() => decision.map_err(|error| error.to_string())?,
                        _ = event_stream.cancelled_by_user().fuse() => {
                            return Err("The turn was stopped before the engineer answered".into());
                        }
                    };
                    if decision.0.as_ref() != "allow" {
                        return Err("The engineer declined recording the imported links".into());
                    }
                    cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                }
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                let added = cx
                    .update(|cx| bkpt_host::agent_add_system_import(self.project, planned, cx))
                    .map_err(|e| format!("{e:#}"))?;
                let value = added.await.map_err(|e| format!("{e:#}"))?;
                return serde_json::to_string(&value).map_err(|e| e.to_string());
            }
            if i.operation == "edit_propose" {
                let request = bkpt_host::SystemEditRequest {
                    kind: i.kind.clone().ok_or("edit_propose needs kind: module, point, connect or dispute")?,
                    instance: i.instance.clone(),
                    contact: i.contact.clone(),
                    label: i.label.clone(),
                    point: i.point.clone(),
                    probe: i.probe,
                    peer: i.peer.clone(),
                    peer_contact: i.peer_contact.clone(),
                    meaning: i.meaning.clone(),
                    relation: i.relation.clone(),
                    reason: i.reason.clone(),
                    basis: i.basis.clone().ok_or("edit_propose needs basis: what you read that supports it")?,
                };
                // An edit that cannot be written is refused before the engineer is asked.
                let planned = cx
                    .update(|cx| bkpt_host::agent_plan_system_edit(self.project, &self.conversation, request, cx))
                    .map_err(|e| format!("{e:#}"))?
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                if cx.update(|cx| crate::asks_first(&context, cx)) {
                    let decision = cx.update(|cx| {
                        event_stream.prompt_for_decision(
                            Some(planned.question().to_owned()),
                            Some(planned.details().to_owned()),
                            crate::writer_choices(),
                            cx,
                        )
                    });
                    let decision = futures::select! {
                        decision = decision.fuse() => decision.map_err(|error| error.to_string())?,
                        _ = event_stream.cancelled_by_user().fuse() => {
                            return Err("The turn was stopped before the engineer answered".into());
                        }
                    };
                    if decision.0.as_ref() != "allow" {
                        return Err("The engineer declined recording the hand edit".into());
                    }
                    cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                }
                let added = cx
                    .update(|cx| bkpt_host::agent_add_system_edit(self.project, planned, cx))
                    .map_err(|e| format!("{e:#}"))?;
                let value = added.await.map_err(|e| format!("{e:#}"))?;
                return serde_json::to_string(&value).map_err(|e| e.to_string());
            }
            let query = cx.update(|cx| {
                if matches!(i.operation.as_str(), "schema" | "validate") {
                    return bkpt_host::agent_system_design(
                        self.project,
                        &i.operation,
                        i.path.as_deref(),
                        cx,
                    )
                    .map_err(|e| format!("{e:#}"));
                }
                if i.path.is_some() {
                    return Err("Only validate, open and link_add take a path".to_owned());
                }
                if i.source.is_some() || i.links.is_some() {
                    return Err("Only links_import takes source and links".to_owned());
                }
                if i.symbol.is_some() || i.role.is_some() || i.basis.is_some() {
                    return Err("Only link_add takes symbol, role and basis".to_owned());
                }
                if i.kind.is_some()
                    || i.label.is_some()
                    || i.point.is_some()
                    || i.probe.is_some()
                    || i.peer_contact.is_some()
                    || i.relation.is_some()
                    || i.reason.is_some()
                {
                    return Err("Only edit_propose takes kind, label, point, probe, peer_contact, relation and reason".to_owned());
                }
                bkpt_host::agent_system_query(
                    self.project,
                    &self.conversation,
                    &i.operation,
                    i.instance.as_deref(),
                    i.contact.as_deref(),
                    i.offset.unwrap_or(0),
                    i.limit.unwrap_or(16),
                    bkpt_host::SystemQueryOptions {
                        name: i.name,
                        meaning: i.meaning,
                        cursor: i.cursor,
                        exploratory: i.exploratory.unwrap_or(false),
                        peer: i.peer,
                        section: i.section,
                        function: i.function,
                        planned: i.planned.unwrap_or(false),
                    },
                    cx,
                )
                .map_err(|e| format!("{e:#}"))
            })?;
            let v = query.await.map_err(|e| format!("{e:#}"))?;
            serde_json::to_string(&v).map_err(|e| e.to_string())
        })
    }
}

impl SystemTool {
    /// The suggestion operations. A write is checked against the open graph
    /// first, then matched by the operation and the design path, and asks
    /// the engineer like edit_propose. None of them writes the project.
    async fn run_draft(
        &self,
        operation: DraftOperation,
        i: SystemInput,
        event_stream: ToolCallEventStream,
        cx: &mut gpui::AsyncApp,
    ) -> Result<String, String> {
        if i.path.is_some() || i.source.is_some() || i.links.is_some() || i.basis.is_some() || i.planned.is_some() {
            return Err("The draft operations take only draft, batch and items".into());
        }
        let reply = match operation {
            DraftOperation::Read | DraftOperation::List => {
                if i.draft.is_some() || i.items.is_some() {
                    return Err("draft_read takes batch, and draft_list takes nothing".into());
                }
                let batch = match operation {
                    DraftOperation::Read => Some(i.batch.clone().ok_or("draft_read needs batch: the batch id")?),
                    _ => None,
                };
                cx.update(|cx| bkpt_host::agent_system_draft_read(self.project, &self.conversation, batch.as_deref(), cx))
                    .map_err(|e| format!("{e:#}"))?
                    .await
                    .map_err(|e| format!("{e:#}"))?
            }
            DraftOperation::Put | DraftOperation::Clear => {
                if operation == DraftOperation::Put && (i.batch.is_some() || i.items.is_some()) {
                    return Err("draft_put takes the batch as draft, with its id inside".into());
                }
                if operation == DraftOperation::Clear && i.draft.is_some() {
                    return Err("draft_clear takes batch and optional items".into());
                }
                let request = bkpt_host::SystemDraftRequest {
                    operation: i.operation.clone(),
                    draft: i.draft.clone().map(serde_json::Value::Object),
                    batch: i.batch.clone(),
                    items: i.items.clone(),
                };
                // A write that cannot be taken is refused before the engineer is asked.
                let planned = cx
                    .update(|cx| bkpt_host::agent_plan_system_draft(self.project, &self.conversation, request, cx))
                    .map_err(|e| format!("{e:#}"))?
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                let context = ToolPermissionContext::new(
                    Self::NAME,
                    resolved_permission_values(&i.operation, &[planned.document().to_owned()]),
                );
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                if cx.update(|cx| crate::asks_first(&context, cx)) {
                    let decision = cx.update(|cx| {
                        event_stream.prompt_for_decision(
                            Some(planned.question().to_owned()),
                            Some(planned.details().to_owned()),
                            crate::writer_choices(),
                            cx,
                        )
                    });
                    let decision = futures::select! {
                        decision = decision.fuse() => decision.map_err(|error| error.to_string())?,
                        _ = event_stream.cancelled_by_user().fuse() => {
                            return Err("The turn was stopped before the engineer answered".into());
                        }
                    };
                    if decision.0.as_ref() != "allow" {
                        return Err(match operation {
                            DraftOperation::Put => "The engineer declined showing the suggestions".into(),
                            _ => "The engineer declined clearing the suggestions".into(),
                        });
                    }
                    cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                }
                cx.update(|cx| bkpt_host::agent_apply_system_draft(self.project, planned, cx))
                    .map_err(|e| format!("{e:#}"))?
                    .await
                    .map_err(|e| format!("{e:#}"))?
            }
        };
        serde_json::to_string(&reply).map_err(|e| e.to_string())
    }
}

/// What a rule is matched against: the operation and, for validate, open
/// and link_add, the file's path; for links_import, the source and every
/// linked file.
fn permission_values(input: &SystemInput) -> Vec<String> {
    let mut values = vec![input.operation.clone()];
    values.extend(input.path.clone());
    values.extend(input.source.clone());
    values.extend(input.links.iter().flatten().map(|link| link.path.clone()));
    values
}

/// What a rule is matched against once an import is planned: the
/// operation and the resolved paths.
fn resolved_permission_values(operation: &str, resolved: &[String]) -> Vec<String> {
    std::iter::once(operation.to_owned()).chain(resolved.iter().cloned()).collect()
}

#[cfg(test)]
mod tests {
    use super::{SystemInput, permission_values, resolved_permission_values};

    #[test]
    fn a_planned_import_is_matched_again_by_its_resolved_paths() {
        assert_eq!(
            resolved_permission_values("links_import", &["docs/a.md".to_owned(), "private/keys.c".to_owned()]),
            ["links_import", "docs/a.md", "private/keys.c"]
        );
    }

    fn input(operation: &str, path: Option<&str>) -> SystemInput {
        SystemInput {
            operation: operation.into(),
            change_id: None,
            path: path.map(str::to_owned),
            source: None,
            links: None,
            instance: None,
            contact: None,
            offset: None,
            name: None,
            meaning: None,
            cursor: None,
            exploratory: None,
            limit: None,
            peer: None,
            section: None,
            function: None,
            symbol: None,
            role: None,
            basis: None,
            kind: None,
            label: None,
            point: None,
            probe: None,
            peer_contact: None,
            relation: None,
            reason: None,
            planned: None,
            draft: None,
            batch: None,
            items: None,
        }
    }

    #[test]
    fn a_rule_matches_a_suggestion_write_by_its_operation_and_its_design_path() {
        let mut put = input("draft_put", None);
        put.draft = serde_json::json!({"id": "b-1", "revision": 1, "summary": "A pump", "items": []}).as_object().cloned();
        assert_eq!(permission_values(&put), ["draft_put"], "before the design is known");
        assert_eq!(
            resolved_permission_values("draft_put", &["system-graph/pump.system.json".to_owned()]),
            ["draft_put", "system-graph/pump.system.json"],
            "once planned, the design it is shown on"
        );
    }

    #[test]
    fn no_operation_name_reaches_keep_undo_or_built() {
        use super::{DraftOperation, draft_operation};
        assert_eq!(draft_operation("draft_put"), Some(DraftOperation::Put));
        assert_eq!(draft_operation("draft_read"), Some(DraftOperation::Read));
        assert_eq!(draft_operation("draft_list"), Some(DraftOperation::List));
        assert_eq!(draft_operation("draft_clear"), Some(DraftOperation::Clear));
        for name in ["draft_keep", "keep", "draft_accept", "accept", "draft_undo", "undo", "draft_discard", "mark_built", "draft_built", "built", "validated"] {
            assert_eq!(draft_operation(name), None, "{name}");
        }
    }

    #[gpui::test]
    async fn a_deny_rule_refuses_a_suggestion_write_before_anything_runs(cx: &mut gpui::TestAppContext) {
        use agent::{AgentTool as _, ToolCallEventStream, ToolInput};
        use agent_settings::AgentSettings;
        use settings::Settings as _;
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            let mut settings = AgentSettings::get_global(cx).clone();
            settings.tool_permissions.default = settings::ToolPermissionMode::Allow;
            let rules = agent_settings::ToolRules {
                always_deny: agent_settings::CompiledRegex::new("^draft_(put|clear)$", false).into_iter().collect(),
                ..Default::default()
            };
            settings.tool_permissions.tools.insert(super::SystemTool::NAME.into(), rules);
            AgentSettings::override_global(settings, cx);
        });
        for operation in ["draft_put", "draft_clear"] {
            let tool = std::sync::Arc::new(super::SystemTool {
                project: gpui::EntityId::from(1u64),
                conversation: "conversation-1".into(),
            });
            let mut write = input(operation, None);
            if operation == "draft_put" {
                write.draft = serde_json::json!({"id": "b-1", "revision": 1, "summary": "A pump", "items": []}).as_object().cloned();
            } else {
                write.batch = Some("b-1".into());
            }
            let (stream, _events) = ToolCallEventStream::test();
            let refused = cx
                .update(|cx| tool.run(ToolInput::resolved(write), stream, cx))
                .await
                .expect_err("denied by the operation rule");
            assert!(!refused.contains("BKPT views"), "{operation}: {refused}");
            assert!(!refused.contains("needs"), "{operation}: {refused}");
        }
    }

    #[test]
    fn a_suggestion_operation_reads_its_own_fields_and_nothing_else() {
        let put: SystemInput = serde_json::from_value(serde_json::json!({
            "operation": "draft_put",
            "draft": {"id": "b-1", "revision": 2, "summary": "A pump", "items": [{"kind": "module", "ref": "pump", "why": "Moves water", "parent": {"occurrence": "root"}, "label": "Pump"}]}
        }))
        .expect("a put");
        assert_eq!(put.draft.as_ref().and_then(|draft| draft.get("revision")), Some(&serde_json::json!(2)));
        let clear: SystemInput = serde_json::from_value(serde_json::json!({"operation": "draft_clear", "batch": "b-1", "items": ["pump"]})).expect("a clear");
        assert_eq!(clear.items.as_deref(), Some(&["pump".to_owned()][..]));
        let query: SystemInput = serde_json::from_value(serde_json::json!({"operation": "context", "instance": "root/pump", "planned": true})).expect("a query");
        assert_eq!(query.planned, Some(true));
        assert!(serde_json::from_value::<SystemInput>(serde_json::json!({"operation": "draft_put", "draft": "b-1"})).is_err(), "a batch is an object");
    }

    #[test]
    fn a_rule_can_match_the_design_path() {
        assert_eq!(
            permission_values(&input("open", Some("system-graph/tank.system.json"))),
            ["open", "system-graph/tank.system.json"]
        );
        assert_eq!(permission_values(&input("overview", None)), ["overview"]);
    }

    #[test]
    fn a_rule_can_match_the_file_a_proposed_link_names() {
        assert_eq!(
            permission_values(&input("link_add", Some("firmware/main.c"))),
            ["link_add", "firmware/main.c"]
        );
        assert_eq!(permission_values(&input("context", None)), ["context"]);
    }

    fn imported(path: &str) -> super::ImportedLink {
        super::ImportedLink {
            instance: "root/controller/mcu".into(),
            contact: None,
            path: path.into(),
            symbol: None,
            role: "implements".into(),
            locator: "Section 3".into(),
        }
    }

    #[test]
    fn a_rule_can_match_the_source_and_every_file_an_import_links() {
        let mut import = input("links_import", None);
        import.source = Some("docs/architecture.md".into());
        import.links = Some(vec![imported("firmware/main.c"), imported("firmware/sounder.c")]);
        assert_eq!(
            permission_values(&import),
            ["links_import", "docs/architecture.md", "firmware/main.c", "firmware/sounder.c"]
        );
    }

    #[test]
    fn an_import_entry_is_read_with_its_locator_and_nothing_else() {
        let read: SystemInput = serde_json::from_value(serde_json::json!({
            "operation": "links_import",
            "source": "docs/architecture.md",
            "links": [{"instance": "root/controller/mcu", "contact": "PD11", "path": "firmware/main.c",
                       "symbol": "sounder_update", "role": "implements", "locator": "Section 3.2"}]
        }))
        .expect("an import");
        let links = read.links.expect("links");
        assert_eq!(links[0].locator, "Section 3.2");
        assert_eq!(links[0].contact.as_deref(), Some("PD11"));
        let unknown = serde_json::from_value::<SystemInput>(serde_json::json!({
            "operation": "links_import", "source": "a.md",
            "links": [{"instance": "root", "path": "a.c", "role": "implements", "locator": "1", "basis": "x"}]
        }));
        assert!(unknown.is_err(), "an entry takes no basis");
        let missing = serde_json::from_value::<SystemInput>(serde_json::json!({
            "operation": "links_import", "source": "a.md",
            "links": [{"instance": "root", "path": "a.c", "role": "implements"}]
        }));
        assert!(missing.is_err(), "every entry says where the source states it");
    }

    #[gpui::test]
    async fn a_path_only_deny_rule_refuses_an_import_before_anything_runs(cx: &mut gpui::TestAppContext) {
        use agent::{AgentTool as _, ToolCallEventStream, ToolInput};
        use agent_settings::AgentSettings;
        use settings::Settings as _;
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            let mut settings = AgentSettings::get_global(cx).clone();
            settings.tool_permissions.default = settings::ToolPermissionMode::Allow;
            let rules = agent_settings::ToolRules {
                always_deny: agent_settings::CompiledRegex::new("^private/", false).into_iter().collect(),
                ..Default::default()
            };
            settings.tool_permissions.tools.insert(super::SystemTool::NAME.into(), rules);
            AgentSettings::override_global(settings, cx);
        });
        let tool = std::sync::Arc::new(super::SystemTool {
            project: gpui::EntityId::from(1u64),
            conversation: "conversation-1".into(),
        });
        let mut import = input("links_import", None);
        import.source = Some("docs/architecture.md".into());
        import.links = Some(vec![imported("firmware/main.c"), imported("private/keys.c")]);
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx
            .update(|cx| tool.run(ToolInput::resolved(import), stream, cx))
            .await
            .expect_err("denied by the path rule");
        assert!(!refused.contains("BKPT views"), "{refused}");
        assert!(!refused.contains("links_import needs"), "{refused}");
    }

    #[gpui::test]
    fn the_agents_file_tools_cannot_write_the_graphs_review_files(cx: &mut gpui::TestAppContext) {
        use agent_settings::AgentSettings;
        use settings::Settings as _;
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            let settings = AgentSettings::get_global(cx);
            for tool in ["edit_file", "write_file", "delete_path", "move_path", "copy_path"] {
                // A sidecar is named from the design's file stem, so the
                // rule covers any design name.
                for path in ["system-graph/tankguard.system.links.json", "board.system.view.json", "board.links.json", "board.view.json", "board.bkpt-changes.json"] {
                    assert!(
                        matches!(agent::decide_permission_for_path(tool, path, settings), agent::ToolPermissionDecision::Deny(_)),
                        "{tool} may write {path}"
                    );
                }
                for design in ["system-graph/tankguard.system.json", "board.json"] {
                    assert!(
                        !matches!(agent::decide_permission_for_path(tool, design, settings), agent::ToolPermissionDecision::Deny(_)),
                        "{tool} must still write the design {design}"
                    );
                }
            }
        });
    }

    #[gpui::test]
    async fn a_path_only_deny_rule_refuses_link_add_before_anything_runs(cx: &mut gpui::TestAppContext) {
        use agent::{AgentTool as _, ToolCallEventStream, ToolInput};
        use agent_settings::AgentSettings;
        use settings::Settings as _;
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            let mut settings = AgentSettings::get_global(cx).clone();
            settings.tool_permissions.default = settings::ToolPermissionMode::Allow;
            let rules = agent_settings::ToolRules {
                always_deny: agent_settings::CompiledRegex::new("^private/", false).into_iter().collect(),
                ..Default::default()
            };
            settings.tool_permissions.tools.insert(super::SystemTool::NAME.into(), rules);
            AgentSettings::override_global(settings, cx);
        });
        let tool = std::sync::Arc::new(super::SystemTool {
            project: gpui::EntityId::from(1u64),
            conversation: "conversation-1".into(),
        });
        let mut proposal = input("link_add", Some("private/keys.c"));
        proposal.instance = Some("root/controller".into());
        proposal.role = Some("implements".into());
        proposal.basis = Some("keys.c:1".into());
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx
            .update(|cx| tool.run(ToolInput::resolved(proposal), stream, cx))
            .await
            .expect_err("denied by the path rule");
        assert!(!refused.contains("BKPT views"), "{refused}");
        assert!(!refused.contains("link_add needs"), "{refused}");
    }

    #[gpui::test]
    async fn a_path_only_deny_rule_refuses_validate_and_open_before_anything_runs(
        cx: &mut gpui::TestAppContext,
    ) {
        use agent::{AgentTool as _, ToolCallEventStream, ToolInput};
        use agent_settings::AgentSettings;
        use settings::Settings as _;
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            let mut settings = AgentSettings::get_global(cx).clone();
            settings.tool_permissions.default = settings::ToolPermissionMode::Allow;
            let rules = agent_settings::ToolRules {
                always_deny: agent_settings::CompiledRegex::new("^private/", false).into_iter().collect(),
                ..Default::default()
            };
            settings.tool_permissions.tools.insert(super::SystemTool::NAME.into(), rules);
            AgentSettings::override_global(settings, cx);
        });
        for operation in ["validate", "open"] {
            let tool = std::sync::Arc::new(super::SystemTool {
                project: gpui::EntityId::from(1u64),
                conversation: "conversation-1".into(),
            });
            let (stream, _events) = ToolCallEventStream::test();
            let refused = cx
                .update(|cx| {
                    tool.run(
                        ToolInput::resolved(input(operation, Some("private/board.system.json"))),
                        stream,
                        cx,
                    )
                })
                .await
                .expect_err("denied by the path rule");
            assert!(!refused.contains("BKPT views"), "{operation}: {refused}");
        }
    }
}
