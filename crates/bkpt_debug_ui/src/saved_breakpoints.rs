// SPDX-License-Identifier: GPL-3.0-or-later
//! Persisted gutter intent stays separate from session-owned debugger handles.
use crate::{DebugEvent, DebugWorkspace};
use bkpt_debug_model::{
    config::{CoreRole, ImageTarget, SourceBreakpoint},
    Breakpoint, SourceLocation,
};
use bkpt_debug_runtime::{Command, SourceBreakpointAction, SourceBreakpointRequest, SourceContext};
use gpui::*;
use std::path::{Path, PathBuf};
use util::paths::{normalize_path, SanitizedPath};

pub(crate) const SESSION_ONLY_SOURCE: &str = "Session-only breakpoint request · source cannot be saved relative to this project";

pub(crate) fn source_breakpoint_message(local: Option<&str>, outcome: Option<String>) -> Option<String> {
    match (local, outcome) {
        (Some(SESSION_ONLY_SOURCE), Some(outcome)) => Some(format!("{SESSION_ONLY_SOURCE} · {outcome}")),
        (Some(local), _) => Some(local.to_owned()),
        (None, outcome) => outcome,
    }
}

/// GDB answers a line in a file the image has no line table for with "No
/// source file named": the ELF was built without debug information, or from
/// other sources. Say so and what to do instead of echoing the debugger.
pub(crate) fn bind_failure(source: &str, error: &str) -> String {
    if error.contains("No source file named") {
        return format!("Could not bind · the firmware has no line information for {source}. Build it with debug information (-g), such as a Debug build, or choose the ELF built from this source");
    }
    // GDB can repeat the same refusal for every inlined copy of one source line.
    let error = error.strip_prefix("native_tool_failed: ").unwrap_or(error);
    if error.contains("Cannot insert hardware breakpoint")
        && error.contains("You may have requested too many hardware breakpoints")
    {
        return "Could not bind · Check breakpoint limits".into();
    }
    let mut reasons = error.lines().map(str::trim)
        .filter(|line| !line.is_empty() && *line != "Warning:")
        .collect::<Vec<_>>();
    reasons.dedup();
    if reasons.is_empty() {
        return "Could not bind".into();
    }
    format!("Could not bind · {}", reasons.join(" · "))
}

pub(crate) struct SavedPointRow {
    pub id: String,
    pub target: ImageTarget,
    pub requested: SourceLocation,
    pub source: SourceLocation,
    pub point: Option<Breakpoint>,
    pub message: String,
}

impl SavedPointRow {
    pub(crate) fn bind_failed(&self) -> bool {
        self.message.starts_with("Could not bind")
    }
}

impl DebugWorkspace {
    pub fn prepare_agent_breakpoint_edit(
        &mut self,
        runtime: &std::sync::Arc<bkpt_debug_runtime::Runtime>,
        conversation: &str,
        role: &CoreRole,
        edit: &bkpt_debug_runtime::AgentBreakpointEdit,
        expected: &bkpt_debug_runtime::Snapshot,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<(), String>>, String> {
        if self.live.runtime.as_ref().is_none_or(|current| !std::sync::Arc::ptr_eq(current, runtime)) {
            return Err("context_changed: Debug workspace changed before breakpoint removal".into());
        }
        let snapshots = runtime.snapshots();
        let snapshot = snapshots.borrow();
        if !snapshot.control.owned_by(conversation)
            || snapshot.control.revocation != runtime.control_changes().borrow().generation
            || snapshot.session_epoch != expected.session_epoch
            || snapshot.control.generation != expected.control.generation
            || snapshot.connection.as_ref().map(|connection|
                (connection.session_id(), connection.incarnation(), connection.cores()))
                != expected.connection.as_ref().map(|connection|
                    (connection.session_id(), connection.incarnation(), connection.cores()))
        {
            return Err("context_changed: Request a fresh grant before removing a breakpoint".into());
        }
        if snapshot.busy.is_some() || snapshot.needs_refresh
            || snapshot.connection.as_ref().is_none_or(|connection| !connection.synchronized())
            || snapshot.controls.cores.get(role).is_none_or(|core| core.needs_refresh || core.pending.is_some())
        {
            return Err("busy: Wait for debugger operations and reconcile the current core first".into());
        }
        self.can_edit_saved_breakpoints(role)?;
        // inputs() also creates a form for read-only Targets presentation.
        if self.live.editing {
            return Err("busy: Finish editing Setup before the agent changes saved breakpoints".into());
        }
        let setup = self.live.setup.as_ref().ok_or("Open a project first")?;
        let Some(setup) = edit_bound_saved_breakpoint(setup, &snapshot, role, edit)? else {
            return Ok(Task::ready(Ok(())));
        };
        drop(snapshot);
        let (reply, result) = futures::channel::oneshot::channel();
        self.live.agent_breakpoint_save = Some(reply);
        self.live.saving = true;
        self.live.session_saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
        Ok(cx.spawn(async move |_, _| result.await.map_err(|_| "Debug workspace closed during breakpoint persistence".to_owned())?))
    }

    pub(crate) fn saved_point_rows(&self, role: &CoreRole) -> Vec<SavedPointRow> {
        let Some(setup) = &self.live.setup else {
            return vec![];
        };
        setup
            .session
            .breakpoints
            .iter()
            .flat_map(|saved| {
                saved
                    .targets
                    .iter()
                    .filter(|t| &t.core_role == role)
                    .map(move |target| {
                        let result = self.live.snapshot.saved_breakpoints.iter().find(|r| {
                            r.id == saved.id
                                && &r.context.role == role
                                && r.context.image == target.image_id.0
                                && r.context.matches(self.live.snapshot.connection.as_ref())
                        });
                        let point = result.and_then(|r| {
                            let point = r.point.as_ref()?;
                            self.live
                                .snapshot
                                .source_breakpoints
                                .get(role)?
                                .confirmed_point(&r.context, &point.number)
                                .cloned()
                        });
                        let source = point
                            .as_ref()
                            .and_then(|p| p.source.clone())
                            .unwrap_or_else(|| SourceLocation {
                                path: normalize_path(&setup.path(&saved.source)).to_string_lossy().into_owned(),
                                line: saved.line,
                            });
                        let message = result.map_or_else(
                            || "Pending · binds when attached".into(),
                            |r| {
                                if r.point.is_some() && point.is_none() {
                                    return "Pending · previous binding is no longer confirmed"
                                        .into();
                                }
                                if let Some(error) = &r.error {
                                    return bind_failure(&saved.source, error);
                                }
                                if let Some(detail) = crate::inspection::binding_detail(&r.requested, &source) {
                                    return detail;
                                }
                                r.point.as_ref().map_or_else(
                                    || "Pending".into(),
                                    |p| {
                                        p.message.clone().unwrap_or_else(|| {
                                            format!("{:?}", p.status()).to_lowercase()
                                        })
                                    },
                                )
                            },
                        );
                        let waiting = self.live.snapshot.waiting_breakpoints.iter().any(|r|
                            r.saved_id.as_ref() == Some(&saved.id) && r.context.role == *role
                                && r.context.image == target.image_id.0 && r.context.matches(self.live.snapshot.connection.as_ref()));
                        let message = if waiting { "Pending until this core halts".into() } else { message };
                        SavedPointRow {
                            id: saved.id.clone(),
                            target: target.clone(),
                            requested: SourceLocation {
                                path: normalize_path(&setup.path(&saved.source)).to_string_lossy().into_owned(),
                                line: saved.line,
                            },
                            source,
                            point,
                            message,
                        }
                    })
            })
            .collect()
    }

    pub(crate) fn save_source_intent(
        &mut self,
        path: &Path,
        role: &CoreRole,
        image: &str,
        line: u32,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.can_edit_saved_breakpoints(role)?;
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        let Some(source) = portable_source_path(&setup.root, path) else {
            let request = self.session_only_source_request(path, role, image, line)?;
            self.command(Command::SourceBreakpoint(request), cx);
            self.code_sources.marker_messages.insert(role.clone(), SESSION_ONLY_SOURCE.into());
            return Ok(());
        };
        let target = ImageTarget {
            core_role: role.clone(),
            image_id: image.into(),
        };
        let mut serial = 1u64;
        while setup
            .session
            .breakpoints
            .iter()
            .any(|p| p.id == format!("source-{serial}"))
        {
            serial += 1;
        }
        let id = format!("source-{serial}");
        setup.session.breakpoints.push(SourceBreakpoint {
            id: id.clone(),
            source,
            line,
            conditions: Default::default(),
            targets: vec![target],
            extra: Default::default(),
        });
        setup.session.validate()?;
        let context = self.live.snapshot.connection.as_ref().map(|connection| {
            SourceContext::capture(connection, role, image)
                .ok_or("Image identity is unavailable; refresh the session")
        }).transpose()?;
        if let Some(context) = context {
            self.code_sources.next_breakpoint += 1;
            self.code_sources.after_save = Some(Command::SourceBreakpoint(SourceBreakpointRequest {
                ticket: self.code_sources.next_breakpoint,
                saved_id: Some(id),
                context,
                source: SourceLocation { path: path.to_string_lossy().into_owned(), line },
                action: SourceBreakpointAction::Add { condition: None },
            }));
        }
        self.live.saving = true;
        self.code_sources
            .marker_messages
            .insert(role.clone(), "Saving breakpoint…".into());
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        Ok(())
    }

    fn session_only_source_request(&mut self, path: &Path, role: &CoreRole, image: &str, line: u32) -> Result<SourceBreakpointRequest, String> {
        self.can_edit_saved_breakpoints(role)?;
        if !self.live.setup.as_ref().and_then(|setup| setup.session.core(role))
            .is_some_and(|core| core.images.iter().any(|candidate| candidate.id.0 == image)) {
            return Err("Breakpoint image is no longer configured".into());
        }
        let connection = self.live.snapshot.connection.as_ref()
            .ok_or("This source cannot be saved relative to the project. Attach to set a breakpoint for this session only")?;
        let context = SourceContext::capture(connection, role, image)
            .ok_or("Image identity is unavailable; refresh the session")?;
        self.code_sources.next_breakpoint += 1;
        Ok(SourceBreakpointRequest {
            ticket: self.code_sources.next_breakpoint,
            saved_id: None,
            context,
            source: SourceLocation { path: path.to_string_lossy().into_owned(), line },
            action: SourceBreakpointAction::Add { condition: None },
        })
    }

    pub(crate) fn remove_saved_breakpoint(
        &mut self,
        id: &str,
        target: &ImageTarget,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.can_edit_saved_breakpoints(&target.core_role)?;
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        remove_saved_target(&mut setup, id, target)?;
        if let Some(request) = self.live.snapshot.waiting_breakpoints.iter().find(|request|
            request.saved_id.as_deref() == Some(id) && request.context.role == target.core_role
                && request.context.image == target.image_id.0 && request.context.matches(self.live.snapshot.connection.as_ref())) {
            self.code_sources.after_save = Some(Command::CancelWaitingBreakpoint(request.clone()));
        } else if let Some(result) = self.live.snapshot.saved_breakpoints.iter().find(|r| {
            r.id == id
                && r.context.role == target.core_role
                && r.context.image == target.image_id.0
                && r.context.matches(self.live.snapshot.connection.as_ref())
        }) {
            if let Some(point) = &result.point {
                self.code_sources.next_breakpoint += 1;
                self.code_sources.after_save =
                    Some(Command::SourceBreakpoint(SourceBreakpointRequest {
                        ticket: self.code_sources.next_breakpoint,
                        saved_id: Some(id.into()),
                        context: result.context.clone(),
                        source: result.requested.clone(),
                        action: SourceBreakpointAction::Remove {
                            number: point.number.clone(),
                        },
                    }));
            }
        }
        self.live.saving = true;
        self.code_sources.marker_messages.remove(&target.core_role);
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        Ok(())
    }

    pub(crate) fn settle_saved_breakpoints(&mut self) {
        if self.live.saving {
            return;
        }
        for result in &self.live.snapshot.saved_breakpoints {
            if !result
                .context
                .matches(self.live.snapshot.connection.as_ref())
            {
                continue;
            }
            let key = format!(
                "{}:{}:{}:{}:{}",
                result.context.session,
                result.context.incarnation,
                result.context.role.0,
                result.context.image,
                result.id
            );
            let Some(point) = result.point.as_ref().filter(|p| p.verified && !p.pending) else {
                continue;
            };
            let Some(landed) = &point.source else {
                continue;
            };
            let binding = (result.requested.clone(), point.number.clone());
            if self.code_sources.settled_breakpoints.get(&key) == Some(&binding) {
                continue;
            }
            self.code_sources.settled_breakpoints.insert(key, binding);
            if let Some(detail) = crate::inspection::binding_detail(&result.requested, landed) {
                self.code_sources.marker_messages.insert(result.context.role.clone(), detail);
            }
        }
    }

    fn can_edit_saved_breakpoints(&self, role: &CoreRole) -> Result<(), String> {
        if self.recordings.active() { return Err("Close the recording before changing breakpoints".into()); }
        if self.live.snapshot.connection.is_some() && (self.live.snapshot.control.driver != bkpt_debug_runtime::DebugActor::Human
            || self.live.snapshot.control.phase != bkpt_debug_runtime::HandoffPhase::Ready) {
            return Err("Take control before changing breakpoints".into());
        }
        if self.live.saving {
            return Err("Wait for the current breakpoint/settings save".into());
        }
        if matches!(self.live.snapshot.phase, bkpt_debug_runtime::Phase::Opening | bkpt_debug_runtime::Phase::Closing) {
            return Err("Wait for the current connection action before changing breakpoints".into());
        }
        if self.live.snapshot.source_breakpoints.get(role).is_some_and(|state| {
            matches!(state.outcome, Some(bkpt_debug_runtime::SourceBreakpointOutcome::Pending(_)))
        }) {
            return Err("Wait for the current breakpoint request".into());
        }
        Ok(())
    }
}

fn remove_saved_target(setup: &mut bkpt_debug_runtime::config::Setup, id: &str, target: &ImageTarget) -> Result<(), String> {
    let saved = setup.session.breakpoints.iter_mut().find(|point| point.id == id)
        .ok_or("Breakpoint is no longer saved")?;
    saved.targets.retain(|candidate| candidate != target);
    saved.conditions.remove(&format!("{}/{}", target.core_role.0, target.image_id.0));
    setup.session.breakpoints.retain(|point| !point.targets.is_empty());
    Ok(())
}

fn without_bound_saved_breakpoint(
    setup: &bkpt_debug_runtime::config::Setup,
    snapshot: &bkpt_debug_runtime::Snapshot,
    role: &CoreRole,
    number: &str,
) -> Result<Option<bkpt_debug_runtime::config::Setup>, String> {
    edit_bound_saved_breakpoint(setup, snapshot, role, &bkpt_debug_runtime::AgentBreakpointEdit::Remove { number:number.into() })
}

fn edit_bound_saved_breakpoint(
    setup: &bkpt_debug_runtime::config::Setup,
    snapshot: &bkpt_debug_runtime::Snapshot,
    role: &CoreRole,
    edit: &bkpt_debug_runtime::AgentBreakpointEdit,
) -> Result<Option<bkpt_debug_runtime::config::Setup>, String> {
    let number = edit.number();
    let bindings: Vec<_> = snapshot.saved_breakpoints.iter().filter(|binding|
        &binding.context.role == role && binding.context.matches(snapshot.connection.as_ref())
            && binding.point.as_ref().is_some_and(|point| point.number == number)).collect();
    if bindings.is_empty() { return Ok(None); }
    let mut updated = setup.clone();
    for binding in bindings {
        let target = ImageTarget { core_role: role.clone(), image_id: binding.context.image.as_str().into() };
        let Some(saved) = setup.session.breakpoints.iter().find(|point| point.id == binding.id && point.targets.contains(&target)) else { continue };
        if !same_source_location(&binding.requested, &SourceLocation {
            path: setup.path(&saved.source).to_string_lossy().into_owned(), line: saved.line,
        }) {
            return Err("context_changed: Saved breakpoint changed since its live binding".into());
        }
        if !snapshot.source_breakpoints.get(role).is_some_and(|points|
            !points.pending_read && points.error.is_none()
                && points.points.iter().find(|point| point.number == number)
                    .zip(binding.point.as_ref()).is_some_and(|(current, bound)|
                        current.image_id.as_deref() == Some(binding.context.image.as_str())
                            && current.address == bound.address
                            && current.location == bound.location
                            && current.source == bound.source)) {
            return Err("needs_refresh: Refresh breakpoints before removing saved intent".into());
        }
        match edit {
            bkpt_debug_runtime::AgentBreakpointEdit::Remove { .. } => remove_saved_target(&mut updated, &binding.id, &target)?,
            bkpt_debug_runtime::AgentBreakpointEdit::Condition { condition, .. } => {
                let point = updated.session.breakpoints.iter_mut().find(|point| point.id == binding.id).ok_or("Saved breakpoint disappeared")?;
                let key = format!("{}/{}", target.core_role.0, target.image_id.0);
                if let Some(condition) = condition {
                    point.conditions.insert(key, condition.clone());
                } else {
                    point.conditions.remove(&key);
                }
            }
        }
    }
    updated.session.validate()?;
    Ok((updated != *setup).then_some(updated))
}

fn same_source_location(left: &SourceLocation, right: &SourceLocation) -> bool {
    left.line == right.line && crate::source_markers::same_source_path(Path::new(&left.path), Path::new(&right.path))
}

/// Preserve sibling SDK paths without putting machine-specific roots in shared
/// settings. Different drives/shares have no relative representation.
fn portable_source_path(root: &Path, source: &Path) -> Option<String> {
    let root = normalize_path(SanitizedPath::from_arc(root.into()).as_path());
    let source = normalize_path(SanitizedPath::from_arc(source.into()).as_path());
    if !root.is_absolute() || !source.is_absolute() { return None; }
    let root: Vec<_> = root.components().collect();
    let source: Vec<_> = source.components().collect();
    let common = root.iter().zip(&source).take_while(|(left, right)| {
        left == right || cfg!(windows) && left.as_os_str().to_str().zip(right.as_os_str().to_str())
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
    }).count();
    if common == 0 { return None; }
    let mut relative = PathBuf::new();
    for _ in &root[common..] { relative.push(".."); }
    for component in &source[common..] { relative.push(component.as_os_str()); }
    let relative = relative.to_str()?;
    let relative = if cfg!(windows) { relative.replace('\\', "/") } else { relative.to_owned() };
    (!relative.is_empty() && !relative.starts_with(['/', '\\']) && !relative.contains(':')).then_some(relative)
}

#[cfg(test)]
mod tests {
    use gpui::AppContext;
    use super::{bind_failure, portable_source_path, same_source_location, source_breakpoint_message, SESSION_ONLY_SOURCE};
    use crate::DebugWorkspace;
    use bkpt_debug_model::{Breakpoint, CoreState, DebugSession, RunState, SourceLocation};
    use bkpt_debug_runtime::SourceContext;
    use std::path::Path;

    #[test]
    fn agent_removal_matches_saved_binding_and_preserves_other_core_image_targets() {
        use bkpt_debug_runtime::{Snapshot, SourceBreakpoints, SavedBreakpointResult};
        let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
        let mut boot = setup.session.cores[0].images[0].clone();
        boot.id = "boot".into();
        setup.session.cores[0].images.push(boot);
        let mut peer = setup.session.cores[0].clone();
        peer.role = "worker".into();
        setup.session.cores.push(peer);
        setup.session.breakpoints = serde_json::from_value(serde_json::json!([
            {"id":"shared","source":"main.c","line":68,"targets":[
                {"coreRole":"application","imageId":"app"},
                {"coreRole":"application","imageId":"boot"},
                {"coreRole":"worker","imageId":"app"}]}
        ])).unwrap();
        let mut model = DebugSession::new(setup.session.clone()).unwrap();
        model.connect("session".into(), 0, ["application", "worker"].into_iter().map(|role| CoreState {
            role:role.into(), endpoint:role.into(), state:RunState::Halted,
            state_revision:1, stop_id:1, source_revision:1,
            artifacts:[("app".into(), "build".into()), ("boot".into(), "boot-build".into())].into(), capabilities:Default::default(),
        }).collect()).unwrap();
        let context = SourceContext::capture(model.connection().unwrap(), &"application".into(), "app").unwrap();
        let requested = SourceLocation { path:setup.path("main.c").to_string_lossy().into_owned(), line:68 };
        let point = Breakpoint { locations: Vec::new(), number:"2".into(), location:"main.c:68".into(), source:Some(requested.clone()),
            address:Some("0x1000".into()), image_id:Some("app".into()), kind:None,
            enabled:true, verified:true, pending:false, condition:None, message:None };
        let mut snapshot = Snapshot::default();
        snapshot.connection = model.connection().cloned();
        snapshot.saved_breakpoints = vec![SavedBreakpointResult {
            id:"shared".into(), context:context.clone(), requested, point:Some(point.clone()), error:None,
        }];
        snapshot.source_breakpoints.insert("application".into(), SourceBreakpoints {
            context:Some(context), points:vec![point], ..Default::default()
        });
        let updated = super::without_bound_saved_breakpoint(&setup, &snapshot, &"application".into(), "2").unwrap().unwrap();
        assert_eq!(setup.session.breakpoints[0].targets.len(), 3);
        assert_eq!(updated.session.breakpoints[0].targets, setup.session.breakpoints[0].targets[1..]);
        let edit = bkpt_debug_runtime::AgentBreakpointEdit::Condition { number:"2".into(),condition:Some("counter > 4".into()) };
        let conditioned = super::edit_bound_saved_breakpoint(&setup,&snapshot,&"application".into(),&edit).unwrap().unwrap();
        assert_eq!(conditioned.session.breakpoints[0].id,setup.session.breakpoints[0].id);
        assert_eq!(conditioned.session.breakpoints[0].targets,setup.session.breakpoints[0].targets);
        assert_eq!(conditioned.session.breakpoints[0].conditions.len(),1);
        let target = &setup.session.breakpoints[0].targets[0];
        assert_eq!(conditioned.session.breakpoints[0].conditions[&format!("{}/{}",target.core_role.0,target.image_id.0)],"counter > 4");
        let cleared = super::edit_bound_saved_breakpoint(&conditioned,&snapshot,&"application".into(),
            &bkpt_debug_runtime::AgentBreakpointEdit::Condition { number:"2".into(),condition:None }).unwrap().unwrap();
        assert!(cleared.session.breakpoints[0].conditions.is_empty());
        let removed = super::without_bound_saved_breakpoint(&conditioned,&snapshot,&"application".into(),"2").unwrap().unwrap();
        assert!(removed.session.breakpoints[0].conditions.is_empty());
        assert!(super::without_bound_saved_breakpoint(&setup, &snapshot, &"worker".into(), "2").unwrap().is_none());
        assert!(super::without_bound_saved_breakpoint(&setup, &snapshot, &"application".into(), "99").unwrap().is_none());
        let mut changed = setup.clone();
        changed.session.breakpoints[0].line = 70;
        assert!(super::without_bound_saved_breakpoint(&changed, &snapshot, &"application".into(), "2").unwrap_err().contains("context_changed"));
        snapshot.source_breakpoints.clear();
        assert!(super::without_bound_saved_breakpoint(&setup, &snapshot, &"application".into(), "2").unwrap_err().contains("needs_refresh"));
        snapshot.connection = None;
        assert!(super::without_bound_saved_breakpoint(&setup, &snapshot, &"application".into(), "2").unwrap().is_none());
    }

    #[gpui::test]
    fn agent_breakpoint_persistence_completes_only_after_host_save_and_survives_takeover(cx: &mut gpui::TestAppContext) {
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            workspace.live.setup = Some(setup.clone());
            for failure in [true, false] {
                let (reply, mut receiver) = futures::channel::oneshot::channel();
                workspace.live.agent_breakpoint_save = Some(reply);
                workspace.live.saving = true;
                workspace.live.session_saving = true;
                assert!(receiver.try_recv().unwrap().is_none());
                workspace.live.snapshot.control.driver = bkpt_debug_runtime::DebugActor::Human;
                workspace.saved(if failure { Err("disk unavailable".into()) } else { Ok(setup.clone()) }, cx);
                let result = receiver.try_recv().unwrap().unwrap();
                if failure { assert!(result.unwrap_err().contains("not removed")); }
                else { result.unwrap(); }
                assert!(workspace.code_sources.after_save.is_none(), "Persistence must never submit an unfenced human command for the agent");
                assert!(!workspace.live.saving);
                assert_eq!(workspace.live.setup.as_ref(), Some(&setup));
            }
        });
    }

    #[test]
    fn sibling_sdk_source_roundtrips_with_core_and_image_identity() {
        let base = std::env::temp_dir().join("bkpt-portable-source");
        let root = base.join("project");
        let source = base.join("sdk/include/kernel.h");
        let relative = portable_source_path(&root, &source).expect("same volume");
        assert_eq!(relative, "../sdk/include/kernel.h");
        assert_eq!(portable_source_path(&root, &root.join("src/main.c")).as_deref(), Some("src/main.c"));
        let mut setup = bkpt_debug_runtime::config::Setup::draft(root.clone());
        let mut boot = setup.session.cores[0].images[0].clone();
        boot.id = "boot".into(); boot.elf = "build/boot.elf".into();
        setup.session.cores[0].images.push(boot);
        let mut peer = setup.session.cores[0].clone();
        peer.role = "worker".into();
        setup.session.cores.push(peer);
        setup.session.breakpoints = serde_json::from_value(serde_json::json!([
            {"id":"header","source":relative,"line":704,"targets":[
                {"coreRole":"application","imageId":"app"}, {"coreRole":"application","imageId":"boot"},
                {"coreRole":"worker","imageId":"app"}]}
        ])).unwrap();
        setup.session.validate().unwrap();
        // The persisted configuration retains portable text, while loaded rows
        // resolve to the opened header for gutter matching/removal and rebinding.
        setup.session = serde_json::from_value(serde_json::to_value(&setup.session).unwrap()).unwrap();
        let mut workspace = DebugWorkspace::new();
        workspace.live.setup = Some(setup.clone());
        let rows = workspace.saved_point_rows(&"application".into());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().map(|row| row.target.image_id.0.as_str()).collect::<Vec<_>>(), vec!["app", "boot"]);
        for row in rows.iter().chain(workspace.saved_point_rows(&"worker".into()).iter()) {
            assert_eq!(Path::new(&row.requested.path), source);
            assert_eq!(Path::new(&row.source.path), source);
            assert_eq!(row.id, "header");
            assert_eq!(row.requested.line, 704);
            assert!(same_source_location(&row.requested, &SourceLocation { path:root.join(&relative).to_string_lossy().into_owned(), line:704 }));
        }
        assert_eq!(setup.session.breakpoints[0].source, "../sdk/include/kernel.h");
    }

    #[cfg(windows)]
    #[test]
    fn windows_external_sources_use_relative_paths_only_on_the_same_drive_or_share() {
        let project = Path::new("D:/Projects/example/firmware/zephyr/demo");
        assert_eq!(portable_source_path(project, Path::new("D:/Projects/zephyr-va-4.4.2/zephyr/include/zephyr/kernel.h")).as_deref(),
            Some("../../../../zephyr-va-4.4.2/zephyr/include/zephyr/kernel.h"));
        assert_eq!(portable_source_path(Path::new("d:/Projects/App"), Path::new(r"\\?\D:\projects\SDK\kernel.h")).as_deref(), Some("../SDK/kernel.h"));
        assert_eq!(portable_source_path(Path::new(r"\\server\share\app"), Path::new(r"\\?\UNC\server\share\sdk\kernel.h")).as_deref(), Some("../sdk/kernel.h"));
        assert!(portable_source_path(project, Path::new("C:/SDK/kernel.h")).is_none());
        assert!(portable_source_path(Path::new(r"\\server\share\app"), Path::new(r"\\server\other\kernel.h")).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_saved_header_aliases_match_gutter_candidates_and_original_intent() {
        for (root, opened) in [
            ("d:/Projects/App", r"\\?\D:\projects\SDK\kernel.h"),
            (r"\\server\share\Projects\App", r"\\?\UNC\SERVER\SHARE\projects\SDK\kernel.h"),
        ] {
            let opened = Path::new(opened);
            let mut setup = bkpt_debug_runtime::config::Setup::draft(root.into());
            let relative = portable_source_path(&setup.root, opened).unwrap();
            setup.session.breakpoints = serde_json::from_value(serde_json::json!([
                {"id":"header","source":relative,"line":704,"targets":[{"coreRole":"application","imageId":"app"}]}
            ])).unwrap();
            setup.session = serde_json::from_value(serde_json::to_value(&setup.session).unwrap()).unwrap();
            let mut workspace = DebugWorkspace::new();
            workspace.live.setup = Some(setup);
            let role = "application".into();
            // These are the same candidate and path checks used by the gutter
            // toggle and marker renderer, including original-line disambiguation.
            let mut candidates = workspace.saved_points_where(&role, opened, Some("app"), |line| line == 704);
            assert_eq!(candidates.len(), 1);
            assert!(workspace.source_matches(&candidates[0].source.path, opened));
            assert!(same_source_location(&candidates[0].requested, &SourceLocation { path:opened.to_string_lossy().into_owned(), line:704 }));
            assert!(workspace.saved_points_where(&role, opened, Some("other"), |line| line == 704).is_empty());
            assert!(workspace.saved_points_where(&role, opened, Some("app"), |line| line == 705).is_empty());
            let mut converged = workspace.saved_point_rows(&role).remove(0);
            converged.id = "other-original".into();
            converged.requested.line = 703;
            candidates.push(converged);
            assert_eq!(crate::source_markers::choose_saved_point(&candidates, opened, 704).unwrap().unwrap().id, "header");
        }
    }

    #[test]
    fn session_only_source_request_keeps_identity_and_does_not_persist_a_substitute_path() {
        let mut workspace = DebugWorkspace::new();
        let setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
        workspace.live.setup = Some(setup.clone());
        let path = std::env::temp_dir().join("external-sdk/kernel.h");
        assert!(workspace.session_only_source_request(&path, &"application".into(), "app", 704).unwrap_err().contains("Attach"));
        let mut model = DebugSession::new(setup.session.clone()).unwrap();
        model.connect("session".into(), 0, vec![CoreState {
            role:"application".into(), endpoint:"ap0".into(), state:RunState::Halted,
            state_revision:1, stop_id:1, source_revision:1,
            artifacts:[("app".into(), "build".into())].into(), capabilities:Default::default(),
        }]).unwrap();
        workspace.live.snapshot.connection = model.connection().cloned();
        let request = workspace.session_only_source_request(&path, &"application".into(), "app", 704).unwrap();
        assert!(request.saved_id.is_none());
        assert_eq!(request.context.role.0, "application");
        assert_eq!(request.context.image, "app");
        assert_eq!(Path::new(&request.source.path), path);
        assert_eq!(request.source.line, 704);
        assert_eq!(workspace.live.setup.as_ref(), Some(&setup));
        assert!(!workspace.live.saving && workspace.code_sources.after_save.is_none());
        assert!(workspace.session_only_source_request(&path, &"application".into(), "missing", 704).is_err());
        workspace.live.saving = true;
        assert!(workspace.session_only_source_request(&path, &"application".into(), "app", 704).unwrap_err().contains("Wait"));
        for outcome in [None, Some("Breakpoint request pending".into()), Some("No hardware resources available".into())] {
            let message = source_breakpoint_message(Some(SESSION_ONLY_SOURCE), outcome.clone()).unwrap();
            assert!(message.contains(SESSION_ONLY_SOURCE));
            if let Some(outcome) = outcome { assert!(message.contains(&outcome)); }
        }
    }

    #[test]
    fn relocation_and_detach_preserve_original_saved_lines() {
        let mut workspace = DebugWorkspace::new();
        let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
        setup.session.breakpoints = serde_json::from_value(serde_json::json!([
            {"id":"a","source":"main.c","line":215,"targets":[{"coreRole":"application","imageId":"app"}]},
            {"id":"b","source":"main.c","line":217,"targets":[{"coreRole":"application","imageId":"app"}]}
        ])).expect("valid saved points");
        let mut model = DebugSession::new(setup.session.clone()).expect("configuration");
        model.connect("session".into(), 0, vec![CoreState {
            role: "application".into(), endpoint: "core".into(), state: RunState::Halted,
            state_revision: 1, stop_id: 1, source_revision: 1,
            artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
        }]).expect("connection");
        workspace.live.snapshot.connection = model.connection().cloned();
        let context = SourceContext::capture(model.connection().expect("connected"), &"application".into(), "app").expect("context");
        workspace.live.snapshot.saved_breakpoints = setup.session.breakpoints.iter().map(|saved| {
            bkpt_debug_runtime::SavedBreakpointResult {
                id: saved.id.clone(), context: context.clone(),
                requested: SourceLocation { path: setup.path("main.c").to_string_lossy().into_owned(), line: saved.line },
                point: None, error: None,
            }
        }).collect();
        workspace.live.setup = Some(setup.clone());
        workspace.settle_saved_breakpoints();
        assert!(workspace.code_sources.settled_breakpoints.is_empty(), "pending results must not consume confirmation");
        for saved in &mut workspace.live.snapshot.saved_breakpoints {
            saved.point = Some(Breakpoint { locations: Vec::new(),
                number: saved.id.clone(), location: format!("{}:{}", saved.requested.path, saved.requested.line),
                source: Some(SourceLocation { path: saved.requested.path.clone(), line: 219 }),
                address: Some("0x1000".into()), image_id: Some("app".into()), kind: None,
                enabled: true, verified: true, pending: false, condition: None, message: None,
            });
        }
        workspace.settle_saved_breakpoints();
        assert_eq!(workspace.live.setup.as_ref(), Some(&setup));
        assert!(workspace.code_sources.marker_messages[&"application".into()].contains("217"));
        workspace.live.snapshot.connection = None;
        workspace.live.snapshot.saved_breakpoints.clear();
        workspace.live.snapshot.source_breakpoints.clear();
        let rows = workspace.saved_point_rows(&"application".into());
        assert_eq!(rows.iter().map(|row| row.source.line).collect::<Vec<_>>(), vec![215, 217]);
        assert!(rows.iter().all(|row| row.point.is_none() && row.message.contains("Pending")));
    }

    #[test]
    fn source_spelling_does_not_report_a_move_on_the_same_line() {
        let left = SourceLocation { path: "src/main.c".into(), line: 219 };
        let right = SourceLocation { path: "src/./main.c".into(), line: 219 };
        assert!(same_source_location(&left, &right));
        assert!(!same_source_location(&left, &SourceLocation { path: "../src/main.c".into(), line: 219 }));
        #[cfg(windows)]
        assert!(same_source_location(&left, &SourceLocation { path: "src\\main.c".into(), line: 219 }));
    }

    #[test]
    fn inlined_breakpoint_failure_shows_the_reason_once() {
        let mut error = String::from("native_tool_failed: Warning:\r\n");
        error.push_str(&"Cannot insert hardware breakpoint 4.\r\n".repeat(80));
        error.push_str("Could not insert hardware breakpoints:\r\nYou may have requested too many hardware breakpoints/watchpoints.\r\n");
        assert_eq!(
            bind_failure("cmsis_gcc_m.h", &error),
            "Could not bind · Check breakpoint limits"
        );
    }

    #[test]
    fn other_bind_failures_keep_distinct_details_on_one_line() {
        let error = "native_tool_failed: Warning:\nTarget refused the request.\nTarget refused the request.\nAccess denied.\n";
        assert_eq!(
            bind_failure("main.c", error),
            "Could not bind · Target refused the request. · Access denied."
        );
    }

    #[test]
    fn a_source_missing_from_the_image_names_the_build_fix() {
        let missing = bind_failure("Core/Src/main.c", "No source file named /work/Core/Src/main.c.");
        assert!(missing.starts_with("Could not bind · "));
        assert!(missing.contains("Core/Src/main.c") && missing.contains("debug information (-g)"));
        assert!(!missing.contains("/work/"), "the project path is enough; the debugger's spelling stays out");
        assert_eq!(bind_failure("main.c", "No hardware breakpoint left"), "Could not bind · No hardware breakpoint left");
    }
}
